//! IMAP 批量写操作、按需拉取完整正文/附件、APPEND 已发送与服务端 SEARCH。

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use async_imap::types::Flag;
use chrono::Local;
use futures::TryStreamExt;
use mail_parser::{MessageParser, MimeHeaders};

use super::conn::{connect, ImapSession};
use super::sync::FETCH_QUERY;
use crate::account::Account;
use crate::mail::{parse::parse_raw, FolderKind, Mail};

fn join_uids(uids: &[u32]) -> String {
    uids.iter().map(|u| u.to_string()).collect::<Vec<_>>().join(",")
}

/// 批量标记已读 / 未读
pub async fn set_seen(acct: &Account, password: &str, folder: &str, uids: &[u32], seen: bool, timeout: Duration) -> Result<()> {
    if uids.is_empty() {
        return Ok(());
    }
    let fut = async {
        let mut session = connect(acct, password).await?;
        session.select(folder).await.with_context(|| format!("SELECT {folder}"))?;
        let seq = join_uids(uids);
        let op = if seen { "+FLAGS.SILENT (\\Seen)" } else { "-FLAGS.SILENT (\\Seen)" };
        let stream = session.uid_store(&seq, op).await.context("UID STORE \\Seen")?;
        let _: Vec<_> = stream.try_collect().await?;
        let _ = session.logout().await;
        Ok::<(), anyhow::Error>(())
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r,
        Err(_) => bail!("标记已读/未读超时"),
    }
}

/// 批量标记 / 取消标星（\Flagged）
pub async fn set_flagged_batch(acct: &Account, password: &str, folder: &str, uids: &[u32], flagged: bool, timeout: Duration) -> Result<()> {
    if uids.is_empty() {
        return Ok(());
    }
    let fut = async {
        let mut session = connect(acct, password).await?;
        session.select(folder).await.with_context(|| format!("SELECT {folder}"))?;
        let seq = join_uids(uids);
        let op = if flagged { "+FLAGS.SILENT (\\Flagged)" } else { "-FLAGS.SILENT (\\Flagged)" };
        let stream = session.uid_store(&seq, op).await.context("UID STORE \\Flagged")?;
        let _: Vec<_> = stream.try_collect().await?;
        let _ = session.logout().await;
        Ok::<(), anyhow::Error>(())
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r,
        Err(_) => bail!("标星超时"),
    }
}

/// 批量移动邮件到目标文件夹（优先 UID MOVE，服务器不支持时回退 COPY + \Deleted + EXPUNGE）
pub async fn move_mails(acct: &Account, password: &str, folder: &str, uids: &[u32], dest: &str, timeout: Duration) -> Result<()> {
    if uids.is_empty() {
        return Ok(());
    }
    let fut = async {
        let mut session = connect(acct, password).await?;
        session.select(folder).await.with_context(|| format!("SELECT {folder}"))?;
        move_in_session(&mut session, &join_uids(uids), dest).await?;
        let _ = session.logout().await;
        Ok::<(), anyhow::Error>(())
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r,
        Err(_) => bail!("移动邮件超时"),
    }
}

async fn move_in_session(session: &mut ImapSession, uid_set: &str, dest: &str) -> Result<()> {
    if session.uid_mv(uid_set, dest).await.is_ok() {
        return Ok(());
    }
    session.uid_copy(uid_set, dest).await.with_context(|| format!("UID COPY 到 {dest} 失败"))?;
    {
        let stream = session.uid_store(uid_set, "+FLAGS.SILENT (\\Deleted)").await?;
        let _: Vec<_> = stream.try_collect().await?;
    }
    {
        let stream = session.expunge().await?;
        let _: Vec<_> = stream.try_collect().await?;
    }
    Ok(())
}

/// 批量删除邮件：移到废纸篓；如果已在废纸篓或没有废纸篓则彻底删除
pub async fn delete_mails(
    acct: &Account,
    password: &str,
    folder: &str,
    uids: &[u32],
    trash_folder: Option<&str>,
    timeout: Duration,
) -> Result<()> {
    if uids.is_empty() {
        return Ok(());
    }
    let fut = async {
        let mut session = connect(acct, password).await?;
        session.select(folder).await.with_context(|| format!("SELECT {folder}"))?;
        let seq = join_uids(uids);
        if let Some(trash) = trash_folder.filter(|t| !t.eq_ignore_ascii_case(folder)) {
            move_in_session(&mut session, &seq, trash).await?;
        } else {
            {
                let stream = session.uid_store(&seq, "+FLAGS.SILENT (\\Deleted)").await?;
                let _: Vec<_> = stream.try_collect().await?;
            }
            {
                let stream = session.expunge().await?;
                let _: Vec<_> = stream.try_collect().await?;
            }
        }
        let _ = session.logout().await;
        Ok::<(), anyhow::Error>(())
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r,
        Err(_) => bail!("删除邮件超时"),
    }
}

/// 将已发送邮件通过 IMAP APPEND 写入服务器「已发送」文件夹（用于不会自动存 Sent 的自建/企业邮局）
pub async fn append_to_sent(
    acct: &Account,
    password: &str,
    sent_folder: Option<&str>,
    raw_mime: &[u8],
    timeout: Duration,
) -> Result<String> {
    let fut = async {
        let mut session = connect(acct, password).await?;
        let target = match sent_folder {
            Some(f) if !f.is_empty() => f.to_string(),
            _ => {
                let folders = super::sync::list_all_folders(&mut session, acct).await.unwrap_or_default();
                folders
                    .into_iter()
                    .find(|f| f.kind == FolderKind::Sent)
                    .map(|f| f.raw_name)
                    .unwrap_or_else(|| "Sent".to_string())
            }
        };
        session
            .append(&target, Some("(\\Seen)"), None, raw_mime)
            .await
            .with_context(|| format!("IMAP APPEND 到 {target} 失败"))?;
        let _ = session.logout().await;
        Ok::<String, anyhow::Error>(target)
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r,
        Err(_) => bail!("写入已发送箱超时"),
    }
}

/// 按需拉取单封完整邮件（不限 128KB，解除 truncated 截断标记）
pub async fn fetch_full_mail(
    acct: &Account,
    password: &str,
    folder: &str,
    kind: FolderKind,
    uid: u32,
    timeout: Duration,
) -> Result<Mail> {
    let fut = async {
        let mut session = connect(acct, password).await?;
        let mb = session.examine(folder).await.with_context(|| format!("EXAMINE {folder}"))?;
        let uidvalidity = mb.uid_validity.unwrap_or(0);
        let stream = session
            .uid_fetch(uid.to_string(), "(UID FLAGS INTERNALDATE BODY.PEEK[])")
            .await
            .context("拉取完整邮件失败")?;
        let fetches: Vec<_> = stream.try_collect().await?;
        let _ = session.logout().await;
        let f = fetches.first().ok_or_else(|| anyhow::anyhow!("服务器未返回邮件（UID {uid}）"))?;
        let raw = f.body().ok_or_else(|| anyhow::anyhow!("邮件正文为空（UID {uid}）"))?;
        let unread = !f.flags().any(|fl| matches!(fl, Flag::Seen));
        let flagged = f.flags().any(|fl| matches!(fl, Flag::Flagged));
        let date = f.internal_date().map(|d| d.with_timezone(&Local));
        let mut mail = parse_raw(&acct.id, kind, folder, uid, uidvalidity, unread, flagged, date, raw);
        mail.truncated = false;
        Ok::<Mail, anyhow::Error>(mail)
    };
    match tokio::time::timeout(timeout.max(Duration::from_secs(60)), fut).await {
        Ok(r) => r,
        Err(_) => bail!("拉取完整正文超时"),
    }
}

/// 按需下载完整邮件（不限 128KB）并把全部附件保存到 out_dir
pub async fn download_attachments(
    acct: &Account,
    password: &str,
    folder: &str,
    uid: u32,
    out_dir: &Path,
    timeout: Duration,
) -> Result<Vec<PathBuf>> {
    let fut = async {
        let mut session = connect(acct, password).await?;
        session.examine(folder).await.with_context(|| format!("EXAMINE {folder}"))?;
        let stream = session.uid_fetch(uid.to_string(), "(UID BODY.PEEK[])").await.context("拉取完整邮件失败")?;
        let fetches: Vec<_> = stream.try_collect().await?;
        let _ = session.logout().await;
        let raw = fetches
            .first()
            .and_then(|f| f.body())
            .ok_or_else(|| anyhow::anyhow!("服务器未返回邮件内容（UID {uid}）"))?;

        let msg = MessageParser::default().parse(raw).ok_or_else(|| anyhow::anyhow!("MIME 解析失败"))?;
        std::fs::create_dir_all(out_dir)?;
        let mut saved = Vec::new();
        for (idx, part) in msg.attachments().enumerate() {
            let orig_name = part.attachment_name().unwrap_or("attachment");
            let safe = orig_name.replace(['/', '\\', '\0'], "_");
            let mut dest = out_dir.join(&safe);
            if dest.exists() {
                let stem = dest.file_stem().and_then(|s| s.to_str()).unwrap_or("attachment").to_string();
                let ext = dest.extension().and_then(|s| s.to_str()).map(|e| format!(".{e}")).unwrap_or_default();
                let mut n = idx + 1;
                while dest.exists() {
                    dest = out_dir.join(format!("{stem}_{n}{ext}"));
                    n += 1;
                }
            }
            std::fs::write(&dest, part.contents()).with_context(|| format!("保存附件 {}", dest.display()))?;
            saved.push(dest);
        }
        Ok::<Vec<PathBuf>, anyhow::Error>(saved)
    };
    match tokio::time::timeout(timeout.max(Duration::from_secs(60)), fut).await {
        Ok(r) => r,
        Err(_) => bail!("下载附件超时"),
    }
}

/// 服务端 IMAP UID SEARCH，按时间拉回最新最多 limit 封命中邮件
pub async fn server_search(
    acct: &Account,
    password: &str,
    folder: &str,
    kind: FolderKind,
    imap_criteria: &str,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<Mail>> {
    let fut = async {
        let mut session = connect(acct, password).await?;
        let mb = session.examine(folder).await.with_context(|| format!("EXAMINE {folder}"))?;
        let uidvalidity = mb.uid_validity.unwrap_or(0);

        let uid_set = match session.uid_search(imap_criteria).await {
            Ok(s) => s,
            Err(_) if imap_criteria.starts_with("CHARSET UTF-8 ") => {
                let stripped = imap_criteria.trim_start_matches("CHARSET UTF-8 ");
                session.uid_search(stripped).await.context("IMAP UID SEARCH 失败")?
            }
            Err(e) => return Err(e.into()),
        };

        if uid_set.is_empty() {
            let _ = session.logout().await;
            return Ok(vec![]);
        }

        let mut uids: Vec<u32> = uid_set.into_iter().collect();
        uids.sort_unstable();
        let take_start = uids.len().saturating_sub(limit);
        let picked = &uids[take_start..];
        let seq = join_uids(picked);

        let stream = session.uid_fetch(&seq, FETCH_QUERY).await.context("UID FETCH 搜索结果失败")?;
        let fetches: Vec<_> = stream.try_collect().await?;
        let _ = session.logout().await;

        let mut mails = Vec::new();
        for f in fetches {
            let uid = f.uid.unwrap_or(0);
            if let Some(raw) = f.body() {
                let unread = !f.flags().any(|fl| matches!(fl, Flag::Seen));
                let flagged = f.flags().any(|fl| matches!(fl, Flag::Flagged));
                let date = f.internal_date().map(|d| d.with_timezone(&Local));
                mails.push(parse_raw(&acct.id, kind.clone(), folder, uid, uidvalidity, unread, flagged, date, raw));
            }
        }
        mails.sort_by(|a, b| b.date.cmp(&a.date));
        Ok::<Vec<Mail>, anyhow::Error>(mails)
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r,
        Err(_) => bail!("服务端搜索超时（{}s）", timeout.as_secs()),
    }
}
