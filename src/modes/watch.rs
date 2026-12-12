//! -w 等待新码模式：先记录各账号最新 UID，每 poll_secs 轮询，出现新验证码/验证链接立即复制、响铃、通知。

use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};

use super::code::{deliver_match, PickKind};
use crate::account::Account;
use crate::cli::FilterArgs;
use crate::config::Config;
use crate::engine::Engine;
use crate::imap::sync::FetchOptions;
use crate::sys;

#[allow(clippy::too_many_arguments)]
pub async fn run(
    cfg: &Config,
    accounts: &[Account],
    engine: &Arc<Engine>,
    filter: &FilterArgs,
    num: Option<u32>,
    watch_timeout: Duration,
    keep: bool,
    any_mail: bool,
    json: bool,
    script_plain: bool,
) -> Result<i32> {
    if accounts.is_empty() {
        bail!("没有启用的账号");
    }

    let conn_timeout = Duration::from_secs(cfg.timeout_secs);
    let poll_interval = Duration::from_secs(cfg.poll_secs.max(1));
    let deadline = Instant::now() + watch_timeout;

    // 1. 首次拉取：记录每个账号各文件夹当前最大 UID（基线）
    if !json && !script_plain {
        eprint!("正在建立基线（{} 个账号）...", accounts.len());
        let _ = io::stderr().flush();
    }
    let init_opts = FetchOptions {
        inbox_limit: num.unwrap_or(3).min(5),
        junk_limit: if cfg.fetch_junk > 0 { 2 } else { 0 },
        timeout: conn_timeout,
        ..Default::default()
    };
    let init = engine.sync_collect(accounts, &init_opts, None).await;
    if init.ok.is_empty() && !init.failed.is_empty() {
        if !json && !script_plain {
            eprintln!(" 全部失败");
            for (id, e) in &init.failed {
                eprintln!("  ✗ {id}: {}", e.short);
            }
        }
        return Ok(2);
    }

    let mut watermarks: HashMap<String, HashMap<String, u32>> = init.max_uids;
    let active: Vec<Account> = accounts.iter().filter(|a| init.ok.contains(&a.id)).cloned().collect();

    if !json && !script_plain {
        eprintln!(
            " 就绪（{}/{} 个账号，每 {}s 轮询，最长等待 {}s，Ctrl-C 取消）",
            active.len(),
            accounts.len(),
            poll_interval.as_secs(),
            watch_timeout.as_secs()
        );
        for (id, e) in &init.failed {
            eprintln!("  ⚠ 跳过 {id}: {}", e.short);
        }
    }

    let mut rounds = 0u64;
    loop {
        if Instant::now() >= deadline {
            if !json && !script_plain {
                eprintln!("\n等待超时（{}s），未收到新验证码", watch_timeout.as_secs());
            } else if json {
                println!("{}", serde_json::to_string(&serde_json::json!({"found": false, "timeout": true}))?);
            }
            return Ok(1);
        }

        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                if !json && !script_plain {
                    eprintln!("\n已取消");
                }
                return Ok(130);
            }
            _ = tokio::time::sleep(poll_interval) => {}
        }

        rounds += 1;
        let remain = deadline.saturating_duration_since(Instant::now()).as_secs();
        if !json && !script_plain {
            eprint!("\r等待新验证码... 第 {rounds} 次检查（剩余 {remain:>3}s）   ");
            let _ = io::stderr().flush();
        }

        let poll_opts = FetchOptions {
            inbox_limit: 5,
            junk_limit: if cfg.fetch_junk > 0 { 3 } else { 0 },
            timeout: conn_timeout,
            ..Default::default()
        };
        let res = engine.sync_collect(&active, &poll_opts, Some(&watermarks)).await;

        // 更新水位线
        for (acct, folders) in res.max_uids {
            let entry = watermarks.entry(acct).or_default();
            for (f, uid) in folders {
                let cur = entry.entry(f).or_insert(0);
                if uid > *cur {
                    *cur = uid;
                }
            }
        }

        for mail in &res.mails {
            if !mail.matches_filter(filter.from.as_deref(), filter.to.as_deref(), filter.subject.as_deref()) {
                continue;
            }
            let has_code = mail.top_code().is_some();
            let has_link = mail.verify_link.is_some();
            if !any_mail && !has_code && !has_link {
                continue;
            }
            if !json && !script_plain {
                eprintln!();
                sys::ring_bell();
            }
            if has_code {
                deliver_match(mail, &PickKind::Code, cfg, json, script_plain)?;
            } else if has_link {
                deliver_match(mail, &PickKind::Link { open: false }, cfg, json, script_plain)?;
            } else {
                // --any 模式命中普通新邮件
                if json {
                    println!("{}", serde_json::to_string_pretty(mail)?);
                } else {
                    println!(
                        "新邮件  {} · {} · {} · {}",
                        mail.account,
                        mail.display_sender(),
                        mail.date.format("%H:%M:%S"),
                        mail.subject
                    );
                }
                if cfg.notify && !script_plain {
                    sys::notify(&format!("mcode · {}", mail.display_sender()), &mail.subject);
                }
            }
            if !keep {
                return Ok(0);
            }
        }
    }
}
