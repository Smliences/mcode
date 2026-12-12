//! `mcode cache stats|prune|clear` 与 `mcode attach` 附件下载子命令。

use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Result};

use crate::account::Account;
use crate::cli::CacheCmd;
use crate::config::Config;
use crate::imap::conn::friendly;
use crate::imap::ops;
use crate::secret::Resolver;
use crate::store::CacheDb;

pub fn run_cache(cmd: CacheCmd, cfg: &Config) -> Result<i32> {
    let db = CacheDb::open_default()?;
    match cmd {
        CacheCmd::Stats => {
            let st = db.stats()?;
            println!("缓存文件：{} ({:.1} KB)", st.path.display(), st.bytes as f64 / 1024.0);
            println!("缓存邮件：{} 封 | 本地草稿：{} 份", st.total_mails, st.drafts);
            for (acct, cnt) in st.per_account {
                println!("  {:<14} {} 封", acct, cnt);
            }
            Ok(0)
        }
        CacheCmd::Prune => {
            let n = db.prune(cfg.cache_max_per_account, cfg.cache_days)?;
            println!("已清理 {n} 封过期/超额缓存邮件");
            Ok(0)
        }
        CacheCmd::Clear => {
            db.clear_all()?;
            println!("已清空全部邮件缓存（本地草稿保留）");
            Ok(0)
        }
    }
}

pub async fn run_attach(
    accounts: &[Account],
    resolver: &Arc<Resolver>,
    uid: u32,
    folder: &str,
    out: Option<String>,
    timeout: Duration,
) -> Result<i32> {
    if accounts.is_empty() {
        bail!("请用 -a 指定账号");
    }
    let acct = &accounts[0];
    let pw = resolver.resolve(&acct.password)?;
    let out_dir = match out {
        Some(p) => crate::config::expand_tilde(&p),
        None => dirs::download_dir().unwrap_or_else(|| crate::config::expand_tilde("~/Downloads")),
    };
    match ops::download_attachments(acct, &pw, folder, uid, &out_dir, timeout).await {
        Ok(files) if files.is_empty() => {
            println!("这封邮件没有附件");
            Ok(1)
        }
        Ok(files) => {
            for f in &files {
                println!("  ✓ {}", f.display());
            }
            println!("已保存 {} 个附件到 {}", files.len(), out_dir.display());
            Ok(0)
        }
        Err(e) => {
            eprintln!("✗ 下载附件失败：{}", friendly(acct, &e));
            Ok(1)
        }
    }
}
