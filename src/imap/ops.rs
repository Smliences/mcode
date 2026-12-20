//! IMAP 批量写操作、按需拉取完整正文/附件、APPEND 已发送与服务端 SEARCH（全部支持 60s 短连接池复用）。

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use async_imap::types::Flag;
use chrono::Local;
use futures::TryStreamExt;
use mail_parser::{MessageParser, MimeHeaders};

use super::conn::{connect, ImapSession, SessionPool};
use super::sync::FETCH_QUERY;
use crate::account::Account;
use crate::mail::{parse::parse_raw, FolderKind, Mail};

/// IMAP 单封原始拉取结果：(uid, unread, flagged, INTERNALDATE, 原始邮件字节)
pub type RawMailFetch = (u32, bool, bool, Option<chrono::DateTime<Local>>, Vec<u8>);

/// 将 UID 集合压缩为 RFC 3501 sequence-set（如 `[1,2,3,5,7,8]` -> `"1:3,5,7:8"`），
/// 既避免为每个 UID 分配临时 String，也缩短大批量操作时的 IMAP 命令行长度。
fn join_uids(uids: &[u32]) -> String {
    if uids.is_empty() {
        return String::new();
    }
    let mut sorted = uids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut out = String::with_capacity(sorted.len() * 4);
    let mut start = sorted[0];
    let mut end = sorted[0];
    for &u in &sorted[1..] {
        if u == end.saturating_add(1) {
            end = u;
        } else {
            push_uid_range(&mut out, start, end);
            start = u;
            end = u;
        }
    }
    push_uid_range(&mut out, start, end);
    out
}

fn push_uid_range(out: &mut String, start: u32, end: u32) {
    if !out.is_empty() {
        out.push(',');
    }
    if start == end {
        let _ = write!(out, "{start}");
    } else {
        let _ = write!(out, "{start}:{end}");
    }
}

async fn delete_and_expunge(session: &mut ImapSession, uid_set: &str) -> Result<()> {
    {
        let stream = session.uid_store(uid_set, "+FLAGS.SILENT (\\Deleted)").await?;
        stream.try_for_each(|_| async { Ok(()) }).await?;
    }
    {
        let stream = session.expunge().await?;
        stream.try_for_each(|_| async { Ok(()) }).await?;
    }
    Ok(())
}

async fn acquire_session(pool: Option<&SessionPool>, acct: &Account, password: &str, timeout: Duration) -> Result<ImapSession> {
    match pool {
        Some(p) => p.checkout(acct, password, timeout).await,
        None => connect(acct, password).await,
    }
}

async fn release_session(pool: Option<&SessionPool>, account_id: &str, mut session: ImapSession, ok: bool) {
    if ok {
        if let Some(p) = pool {
            p.checkin(account_id, session);
            return;
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), session.logout()).await;
}

/// 批量标记已读 / 未读
pub async fn set_seen(
    pool: Option<&SessionPool>,
    acct: &Account,
    password: &str,
    folder: &str,
    uids: &[u32],
    seen: bool,
    timeout: Duration,
) -> Result<()> {
    if uids.is_empty() {
        return Ok(());
    }
    let fut = async {
        let mut session = acquire_session(pool, acct, password, timeout).await?;
        let res: Result<()> = async {
            session.select(folder).await.with_context(|| format!("SELECT {folder}"))?;
            let seq = join_uids(uids);
            let op = if seen { "+FLAGS.SILENT (\\Seen)" } else { "-FLAGS.SILENT (\\Seen)" };
            let stream = session.uid_store(&seq, op).await.context("UID STORE \\Seen")?;
            stream.try_for_each(|_| async { Ok(()) }).await?;
            Ok(())
        }
        .await;
        release_session(pool, &acct.id, session, res.is_ok()).await;
        res
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r,
        Err(_) => bail!("标记已读/未读超时"),
    }
}

/// 批量标记 / 取消标星（\Flagged）
pub async fn set_flagged_batch(
    pool: Option<&SessionPool>,
    acct: &Account,
    password: &str,
    folder: &str,
    uids: &[u32],
    flagged: bool,
    timeout: Duration,
) -> Result<()> {
    if uids.is_empty() {
        return Ok(());
    }
    let fut = async {
        let mut session = acquire_session(pool, acct, password, timeout).await?;
        let res: Result<()> = async {
            session.select(folder).await.with_context(|| format!("SELECT {folder}"))?;
            let seq = join_uids(uids);
            let op = if flagged { "+FLAGS.SILENT (\\Flagged)" } else { "-FLAGS.SILENT (\\Flagged)" };
            let stream = session.uid_store(&seq, op).await.context("UID STORE \\Flagged")?;
            stream.try_for_each(|_| async { Ok(()) }).await?;
            Ok(())
        }
        .await;
        release_session(pool, &acct.id, session, res.is_ok()).await;
        res
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r,
        Err(_) => bail!("标星超时"),
    }
}

/// 批量移动邮件到目标文件夹（优先 UID MOVE，服务器不支持时回退 COPY + \Deleted + EXPUNGE）
pub async fn move_mails(
    pool: Option<&SessionPool>,
    acct: &Account,
    password: &str,
    folder: &str,
    uids: &[u32],
    dest: &str,
    timeout: Duration,
) -> Result<()> {
    if uids.is_empty() {
        return Ok(());
    }
    let fut = async {
        let mut session = acquire_session(pool, acct, password, timeout).await?;
        let res: Result<()> = async {
            session.select(folder).await.with_context(|| format!("SELECT {folder}"))?;
            move_in_session(&mut session, &join_uids(uids), dest).await
        }
        .await;
        release_session(pool, &acct.id, session, res.is_ok()).await;
        res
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
    delete_and_expunge(session, uid_set).await
}

/// 批量删除邮件：移到废纸篓；如果已在废纸篓或没有废纸篓则彻底删除
pub async fn delete_mails(
    pool: Option<&SessionPool>,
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
        let mut session = acquire_session(pool, acct, password, timeout).await?;
        let res: Result<()> = async {
            session.select(folder).await.with_context(|| format!("SELECT {folder}"))?;
            let seq = join_uids(uids);
            if let Some(trash) = trash_folder.filter(|t| !t.eq_ignore_ascii_case(folder)) {
                move_in_session(&mut session, &seq, trash).await?;
            } else {
                delete_and_expunge(&mut session, &seq).await?;
            }
            Ok(())
        }
        .await;
        release_session(pool, &acct.id, session, res.is_ok()).await;
        res
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r,
        Err(_) => bail!("删除邮件超时"),
    }
}

/// 将已发送邮件通过 IMAP APPEND 写入服务器「已发送」文件夹
pub async fn append_to_sent(
    pool: Option<&SessionPool>,
    acct: &Account,
    password: &str,
    sent_folder: Option<&str>,
    raw_mime: &[u8],
    timeout: Duration,
) -> Result<String> {
    let fut = async {
        let mut session = acquire_session(pool, acct, password, timeout).await?;
        let res: Result<String> = async {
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
            Ok(target)
        }
        .await;
        release_session(pool, &acct.id, session, res.is_ok()).await;
        res
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r,
        Err(_) => bail!("写入已发送箱超时"),
    }
}

/// 按需拉取单封完整邮件（不限 128KB，解除 truncated 截断标记）
pub async fn fetch_full_mail(
    pool: Option<&SessionPool>,
    acct: &Account,
    password: &str,
    folder: &str,
    kind: FolderKind,
    uid: u32,
    timeout: Duration,
) -> Result<Mail> {
    let fut = async {
        let mut session = acquire_session(pool, acct, password, timeout).await?;
        let res: Result<RawMailFetch> = async {
            let mb = session.examine(folder).await.with_context(|| format!("EXAMINE {folder}"))?;
            let uidvalidity = mb.uid_validity.unwrap_or(0);
            let stream = session
                .uid_fetch(uid.to_string(), "(UID FLAGS INTERNALDATE BODY.PEEK[])")
                .await
                .context("拉取完整邮件失败")?;
            let fetches: Vec<_> = stream.try_collect().await?;
            let f = fetches.first().ok_or_else(|| anyhow::anyhow!("服务器未返回邮件（UID {uid}）"))?;
            let raw = f.body().ok_or_else(|| anyhow::anyhow!("邮件正文为空（UID {uid}）"))?;
            let unread = !f.flags().any(|fl| matches!(fl, Flag::Seen));
            let flagged = f.flags().any(|fl| matches!(fl, Flag::Flagged));
            let date = f.internal_date().map(|d| d.with_timezone(&Local));
            Ok((uidvalidity, unread, flagged, date, raw.to_vec()))
        }
        .await;
        release_session(pool, &acct.id, session, res.is_ok()).await;
        let (uidvalidity, unread, flagged, date, raw) = res?;
        let acct_id = acct.id.clone();
        let folder_owned = folder.to_string();
        let mut mail = tokio::task::spawn_blocking(move || {
            parse_raw(&acct_id, kind, &folder_owned, uid, uidvalidity, unread, flagged, date, &raw)
        })
        .await
        .context("解析完整邮件失败")?;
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
    pool: Option<&SessionPool>,
    acct: &Account,
    password: &str,
    folder: &str,
    uid: u32,
    out_dir: &Path,
    timeout: Duration,
) -> Result<Vec<PathBuf>> {
    let fut = async {
        let mut session = acquire_session(pool, acct, password, timeout).await?;
        let res: Result<Vec<u8>> = async {
            session.examine(folder).await.with_context(|| format!("EXAMINE {folder}"))?;
            let stream = session.uid_fetch(uid.to_string(), "(UID BODY.PEEK[])").await.context("拉取完整邮件失败")?;
            let fetches: Vec<_> = stream.try_collect().await?;
            let raw = fetches
                .first()
                .and_then(|f| f.body())
                .ok_or_else(|| anyhow::anyhow!("服务器未返回邮件内容（UID {uid}）"))?;
            Ok(raw.to_vec())
        }
        .await;
        release_session(pool, &acct.id, session, res.is_ok()).await;
        let raw = res?;
        let out_dir = out_dir.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let msg = MessageParser::default().parse(&raw).ok_or_else(|| anyhow::anyhow!("MIME 解析失败"))?;
            std::fs::create_dir_all(&out_dir)?;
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
        })
        .await
        .context("写入附件失败")?
    };
    match tokio::time::timeout(timeout.max(Duration::from_secs(60)), fut).await {
        Ok(r) => r,
        Err(_) => bail!("下载附件超时"),
    }
}

/// 服务端 IMAP UID SEARCH，按时间拉回最新最多 limit 封命中邮件
#[allow(clippy::too_many_arguments)] // 一次服务端搜索的完整上下文
pub async fn server_search(
    pool: Option<&SessionPool>,
    acct: &Account,
    password: &str,
    folder: &str,
    kind: FolderKind,
    imap_criteria: &str,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<Mail>> {
    let fut = async {
        let mut session = acquire_session(pool, acct, password, timeout).await?;
        let res: Result<(u32, Vec<RawMailFetch>)> = async {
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
                return Ok((uidvalidity, vec![]));
            }

            let mut uids: Vec<u32> = uid_set.into_iter().collect();
            uids.sort_unstable();
            let take_start = uids.len().saturating_sub(limit);
            let picked = &uids[take_start..];
            let seq = join_uids(picked);

            let stream = session.uid_fetch(&seq, FETCH_QUERY).await.context("UID FETCH 搜索结果失败")?;
            let fetches: Vec<_> = stream.try_collect().await?;
            let mut batch = Vec::with_capacity(fetches.len());
            for f in fetches {
                let uid = f.uid.unwrap_or(0);
                if let Some(raw) = f.body() {
                    let unread = !f.flags().any(|fl| matches!(fl, Flag::Seen));
                    let flagged = f.flags().any(|fl| matches!(fl, Flag::Flagged));
                    let date = f.internal_date().map(|d| d.with_timezone(&Local));
                    batch.push((uid, unread, flagged, date, raw.to_vec()));
                }
            }
            Ok((uidvalidity, batch))
        }
        .await;
        release_session(pool, &acct.id, session, res.is_ok()).await;
        let (uidvalidity, batch) = res?;
        if batch.is_empty() {
            return Ok(vec![]);
        }
        let acct_id = acct.id.clone();
        let folder_owned = folder.to_string();
        let mut mails = tokio::task::spawn_blocking(move || {
            batch
                .into_iter()
                .map(|(uid, unread, flagged, date, raw)| {
                    parse_raw(&acct_id, kind.clone(), &folder_owned, uid, uidvalidity, unread, flagged, date, &raw)
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        mails.sort_by_key(|a| std::cmp::Reverse(a.date));
        Ok::<Vec<Mail>, anyhow::Error>(mails)
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r,
        Err(_) => bail!("服务端搜索超时（{}s）", timeout.as_secs()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_uids_compresses_ranges_and_dedups() {
        assert_eq!(join_uids(&[]), "");
        assert_eq!(join_uids(&[42]), "42");
        assert_eq!(join_uids(&[5, 3, 1, 2, 4, 3]), "1:5");
        assert_eq!(join_uids(&[10, 12, 13, 14, 20, 21, 100]), "10,12:14,20:21,100");
        assert_eq!(join_uids(&[u32::MAX - 1, u32::MAX]), format!("{}:{}", u32::MAX - 1, u32::MAX));
    }
}
