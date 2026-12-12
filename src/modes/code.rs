//! -c（取验证码）、-l（取验证链接）、code（脚本取码）、alias（生成 +tag 别名）

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use chrono::Local;

use crate::account::{alias, Account};
use crate::cli::FilterArgs;
use crate::config::Config;
use crate::engine::Engine;
use crate::imap::sync::FetchOptions;
use crate::mail::Mail;
use crate::sys;

pub enum PickKind {
    Code,
    Link { open: bool },
}

#[allow(clippy::too_many_arguments)] // CLI 入口，参数直接对应命令行开关
pub async fn run_pick(
    kind: PickKind,
    cfg: &Config,
    accounts: &[Account],
    engine: &Arc<Engine>,
    filter: &FilterArgs,
    num: Option<u32>,
    timeout: Duration,
    json: bool,
    script_plain: bool,
) -> Result<i32> {
    if accounts.is_empty() {
        bail!("没有启用的账号（先运行 mcode account import aerc 或 mcode account add）");
    }

    let opts = FetchOptions {
        inbox_limit: num.unwrap_or(cfg.fetch_per_folder),
        junk_limit: cfg.fetch_junk,
        timeout,
        ..Default::default()
    };

    let summary = engine.sync_collect(accounts, &opts, None).await;
    if summary.ok.is_empty() && !summary.failed.is_empty() {
        if !json {
            for (id, e) in &summary.failed {
                eprintln!("✗ {id}: {}", e.short);
            }
        } else {
            let errs: Vec<_> = summary.failed.iter().map(|(id, e)| serde_json::json!({"account": id, "error": e.short})).collect();
            println!("{}", serde_json::to_string_pretty(&serde_json::json!({"error": "all_accounts_failed", "failures": errs}))?);
        }
        return Ok(2);
    }

    let max_age_mins = filter.since.unwrap_or(cfg.code_max_age_mins);
    let cutoff = Local::now() - chrono::Duration::minutes(max_age_mins);

    let matched = summary.mails.iter().find(|m| {
        if m.date < cutoff {
            return false;
        }
        if !m.matches_filter(filter.from.as_deref(), filter.to.as_deref(), filter.subject.as_deref()) {
            return false;
        }
        match kind {
            PickKind::Code => m.top_code().is_some(),
            PickKind::Link { .. } => m.verify_link.is_some(),
        }
    });

    let Some(mail) = matched else {
        if json {
            println!("{}", serde_json::to_string_pretty(&serde_json::json!({"found": false}))?);
        } else if !script_plain {
            let what = match kind {
                PickKind::Code => "验证码",
                PickKind::Link { .. } => "验证链接",
            };
            eprintln!("最近 {max_age_mins} 分钟内没有找到{what}（已检查 {}/{} 个账号）", summary.ok.len(), accounts.len());
            for (id, e) in &summary.failed {
                eprintln!("  ⚠ {id}: {}", e.short);
            }
        }
        return Ok(1);
    };

    deliver_match(mail, &kind, cfg, json, script_plain)?;
    Ok(0)
}

/// 脚本专用 `mcode code`：先查最近邮件，如果没有就自动轮询等待直到超时，只输出验证码本身
pub async fn run_script_code(
    cfg: &Config,
    accounts: &[Account],
    engine: &Arc<Engine>,
    filter: &FilterArgs,
    num: Option<u32>,
    watch_timeout: Duration,
    json: bool,
) -> Result<i32> {
    let conn_timeout = Duration::from_secs(cfg.timeout_secs);
    let code = run_pick(PickKind::Code, cfg, accounts, engine, filter, num, conn_timeout, json, true).await?;
    if code == 0 || code == 2 {
        return Ok(code);
    }
    // 没找到则进入等待
    super::watch::run(cfg, accounts, engine, filter, num, watch_timeout, false, false, json, true).await
}

pub fn deliver_match(mail: &Mail, kind: &PickKind, cfg: &Config, json: bool, script_plain: bool) -> Result<()> {
    let svc = mail.display_sender();
    match kind {
        PickKind::Code => {
            let code = mail.top_code().unwrap_or("");
            let _ = sys::copy_clipboard(code);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "found": true,
                        "account": mail.account,
                        "folder": mail.folder.label(),
                        "service": svc,
                        "code": code,
                        "link": mail.verify_link.as_ref().map(|l| &l.value.url),
                        "from": mail.from.display(),
                        "to": mail.to.iter().map(|a| &a.email).collect::<Vec<_>>(),
                        "subject": mail.subject,
                        "date": mail.date.to_rfc3339(),
                    }))?
                );
            } else if script_plain {
                println!("{code}");
            } else {
                let spam = if mail.folder.is_spam() { " [spam]" } else { "" };
                println!(
                    "\x1b[1;33m{code}\x1b[0m  ← 已复制  ({} · {}{} · {} · {})",
                    mail.account,
                    svc,
                    spam,
                    mail.date.format("%H:%M:%S"),
                    mail.subject
                );
            }
            if cfg.notify && !script_plain {
                sys::notify(&format!("mcode · {svc}"), &format!("验证码：{code}（已复制）"));
            }
        }
        PickKind::Link { open } => {
            let link = mail.verify_link.as_ref().ok_or_else(|| anyhow!("无验证链接"))?;
            let _ = sys::copy_clipboard(&link.value.url);
            if *open {
                let _ = sys::open_url(&link.value.url);
            }
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "found": true,
                        "account": mail.account,
                        "service": svc,
                        "link": link.value.url,
                        "link_text": link.value.text,
                        "subject": mail.subject,
                        "date": mail.date.to_rfc3339(),
                    }))?
                );
            } else if script_plain {
                println!("{}", link.value.url);
            } else {
                let action = if *open { "已复制并打开" } else { "已复制" };
                println!(
                    "\x1b[36m{}\x1b[0m\n  ↑ {action}  ({} · {} · {})",
                    link.value.url,
                    mail.account,
                    svc,
                    mail.date.format("%H:%M:%S")
                );
            }
        }
    }
    Ok(())
}

/// `mcode alias <id> [tag]`
pub fn run_alias(accounts: &[Account], id: &str, tag: Option<String>, json: bool) -> Result<i32> {
    let acct = accounts
        .iter()
        .find(|a| a.id == id || a.email.eq_ignore_ascii_case(id))
        .ok_or_else(|| anyhow!("没有账号 {id}"))?;
    let tag = tag.unwrap_or_else(|| {
        let now = Instant::now().elapsed().subsec_nanos() ^ (Local::now().timestamp_millis() as u32);
        let mut x = now ^ (std::process::id().wrapping_mul(2654435761));
        const CHARS: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
        let mut s = String::with_capacity(6);
        for _ in 0..6 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            s.push(CHARS[(x as usize) % CHARS.len()] as char);
        }
        s
    });
    let addr = alias::make_alias(&acct.email, &tag);
    let _ = sys::copy_clipboard(&addr);
    if json {
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({"account": acct.id, "alias": addr}))?);
    } else {
        println!("{addr}  ← 已复制");
    }
    Ok(0)
}
