//! 文件夹发现（含 Modified UTF-7 解码）、增量只读拉取（EXAMINE + BODY.PEEK[]<0.131072>）与按需单文件夹拉取。

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use async_imap::types::{Flag, NameAttribute};
use chrono::Local;
use futures::TryStreamExt;

use super::conn::{connect, ImapSession, SessionPool};
use super::ops::RawMailFetch;
use crate::account::Account;
use crate::mail::{decode_imap_utf7, parse::parse_raw, FolderInfo, FolderKind, Mail};
use crate::store::SyncStateRow;

/// 单遍提取 `(unread, flagged)`，避免对每封邮件的 FLAGS 集合扫描两次。
pub(crate) fn extract_flags<'a>(flags: impl Iterator<Item = Flag<'a>>) -> (bool, bool) {
    let mut seen = false;
    let mut flagged = false;
    for fl in flags {
        match fl {
            Flag::Seen => seen = true,
            Flag::Flagged => flagged = true,
            _ => {}
        }
    }
    (!seen, flagged)
}

/// 单封邮件列表拉取截断上限（128KB，含完整邮件头与正文，不被大附件拖慢超时）
pub const PARTIAL_FETCH_LIMIT: usize = 131_072;
pub(crate) const FETCH_QUERY: &str = "(UID FLAGS INTERNALDATE BODY.PEEK[]<0.131072>)";
const JUNK_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone)]
pub struct FolderTarget {
    pub raw_name: String,
    pub kind: FolderKind,
    pub limit: u32,
}

#[derive(Debug, Clone)]
pub struct FetchOptions {
    pub inbox_limit: u32,
    pub junk_limit: u32,
    pub timeout: Duration,
    /// 可选：按文件夹原名只拉 UID > after_uid 的邮件（watch 模式用）
    pub after_uid: HashMap<String, u32>,
    /// 可选：按文件夹原名只拉序列号 < before_seq 的更早邮件（下拉加载更多用）
    pub before_seq: HashMap<String, u32>,
    /// 可选：来自 SQLite 缓存的同步状态（uidvalidity 一致时走极速增量同步）
    pub cached_states: HashMap<String, SyncStateRow>,
    /// 可选：已缓存的文件夹列表（跳过重复 LIST）
    pub cached_folders: Vec<FolderInfo>,
}

impl Default for FetchOptions {
    fn default() -> Self {
        FetchOptions {
            inbox_limit: 15,
            junk_limit: 5,
            timeout: Duration::from_secs(30),
            after_uid: HashMap::new(),
            before_seq: HashMap::new(),
            cached_states: HashMap::new(),
            cached_folders: vec![],
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FolderCursor {
    pub uidvalidity: u32,
    pub exists: u32,
    pub min_seq: u32,
    pub max_uid: u32,
}

impl FolderCursor {
    pub fn has_more(&self) -> bool {
        self.min_seq > 1
    }
}

#[derive(Debug, Clone)]
pub struct FetchOutput {
    pub mails: Vec<Mail>,
    /// 每个文件夹观测到的最大 UID
    pub max_uids: HashMap<String, u32>,
    /// 每个文件夹的游标与 uidvalidity
    pub cursors: HashMap<String, FolderCursor>,
    /// 该账号发现的全部文件夹
    pub folders: Vec<FolderInfo>,
    /// 本次增量同步顺手更新的已读/标星标志 (folder_raw, uid, unread, flagged)
    pub flag_updates: Vec<(String, u32, bool, bool)>,
    pub folders_checked: Vec<String>,
}

/// 连接账号、发现文件夹、拉取目标文件夹、退出登录。
/// 连接与收件箱各自按 opts.timeout 限时；垃圾箱独立限时 8s，超时只跳过垃圾箱，绝不丢弃已拉回的 INBOX。
pub async fn fetch_account(acct: &Account, password: &str, opts: &FetchOptions) -> Result<FetchOutput> {
    let mut session = match tokio::time::timeout(opts.timeout, connect(acct, password)).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return Err(e),
        Err(_) => bail!("连接登录超时（{}s）", opts.timeout.as_secs()),
    };

    let folders = if !opts.cached_folders.is_empty() {
        opts.cached_folders.clone()
    } else if opts.junk_limit == 0 && !opts.before_seq.is_empty() {
        vec![]
    } else {
        tokio::time::timeout(JUNK_TIMEOUT, list_all_folders(&mut session, acct))
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or_default()
    };

    let targets = build_targets(acct, opts, &folders);

    let mut mails = Vec::new();
    let mut max_uids = HashMap::new();
    let mut cursors = HashMap::new();
    let mut flag_updates = Vec::new();
    let mut folders_checked = Vec::new();

    for t in &targets {
        if t.limit == 0 {
            continue;
        }
        let after = opts.after_uid.get(&t.raw_name).copied();
        let before = opts.before_seq.get(&t.raw_name).copied();
        if !opts.before_seq.is_empty() && before.is_none() {
            continue;
        }
        let cached = opts.cached_states.get(&t.raw_name);
        let step_timeout = if t.kind == FolderKind::Inbox { opts.timeout } else { JUNK_TIMEOUT.min(opts.timeout) };
        let res = match tokio::time::timeout(step_timeout, fetch_folder(&mut session, &acct.id, t, after, before, cached)).await {
            Ok(r) => r,
            Err(_) => Err(anyhow::anyhow!("拉取 {} 超时（{}s）", t.raw_name, step_timeout.as_secs())),
        };
        match res {
            Ok((mut ms, cursor, mut fl)) => {
                folders_checked.push(t.raw_name.clone());
                if cursor.max_uid > 0 {
                    max_uids.insert(t.raw_name.clone(), cursor.max_uid);
                }
                cursors.insert(t.raw_name.clone(), cursor);
                mails.append(&mut ms);
                flag_updates.append(&mut fl);
            }
            Err(e) => {
                if t.kind == FolderKind::Inbox {
                    let _ = tokio::time::timeout(Duration::from_secs(2), session.logout()).await;
                    return Err(e).with_context(|| format!("拉取 {}", t.raw_name));
                }
                tracing::debug!(account = %acct.id, folder = %t.raw_name, err = %e, "跳过非收件箱文件夹");
                if format!("{e:#}").contains("超时") {
                    break;
                }
            }
        }
    }

    let _ = tokio::time::timeout(Duration::from_secs(2), session.logout()).await;
    mails.sort_by_key(|a| std::cmp::Reverse(a.date));
    Ok(FetchOutput { mails, max_uids, cursors, folders, flag_updates, folders_checked })
}

/// 按需拉取任意单个文件夹（切到已发送/草稿箱/废纸篓/自定义文件夹时用；支持复用短连接池）
pub async fn fetch_single_folder(
    acct: &Account,
    password: &str,
    folder_raw: &str,
    kind: FolderKind,
    limit: u32,
    timeout: Duration,
) -> Result<(Vec<Mail>, FolderCursor)> {
    fetch_single_folder_pooled(None, acct, password, folder_raw, kind, limit, timeout).await
}

pub async fn fetch_single_folder_pooled(
    pool: Option<&SessionPool>,
    acct: &Account,
    password: &str,
    folder_raw: &str,
    kind: FolderKind,
    limit: u32,
    timeout: Duration,
) -> Result<(Vec<Mail>, FolderCursor)> {
    let mut session = match pool {
        Some(p) => p.checkout(acct, password, timeout).await?,
        None => match tokio::time::timeout(timeout, connect(acct, password)).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return Err(e),
            Err(_) => bail!("连接登录超时（{}s）", timeout.as_secs()),
        },
    };
    let target = FolderTarget { raw_name: folder_raw.to_string(), kind, limit };
    let res = match tokio::time::timeout(timeout, fetch_folder(&mut session, &acct.id, &target, None, None, None)).await {
        Ok(r) => r,
        Err(_) => Err(anyhow::anyhow!("拉取 {} 超时（{}s）", folder_raw, timeout.as_secs())),
    };
    match res {
        Ok((mut mails, cursor, _)) => {
            if let Some(p) = pool {
                p.checkin(&acct.id, session);
            } else {
                let _ = tokio::time::timeout(Duration::from_secs(2), session.logout()).await;
            }
            mails.sort_by_key(|a| std::cmp::Reverse(a.date));
            Ok((mails, cursor))
        }
        Err(e) => {
            let _ = tokio::time::timeout(Duration::from_secs(2), session.logout()).await;
            Err(e)
        }
    }
}

/// 列出账号全部可选文件夹，并识别 RFC 6154 特殊用途 + Modified UTF-7 中文名解码
pub async fn list_all_folders(session: &mut ImapSession, acct: &Account) -> Result<Vec<FolderInfo>> {
    let stream = session.list(Some(""), Some("*")).await.context("LIST 文件夹失败")?;
    let names: Vec<_> = stream.try_collect().await.context("读取 LIST 响应")?;
    let mut out = Vec::new();

    for n in &names {
        let attrs = n.attributes();
        if attrs.iter().any(|a| matches!(a, NameAttribute::NoSelect)) {
            continue;
        }
        let raw = n.name().to_string();
        let display = decode_imap_utf7(&raw);
        let kind = classify_folder_attrs(&raw, &display, attrs, acct.junk_names());
        out.push(FolderInfo { raw_name: raw, display_name: display, kind });
    }

    // 排序：Inbox → Sent → Drafts → Spam → Trash → Archive → Other
    out.sort_by_key(|f| match f.kind {
        FolderKind::Inbox => 0,
        FolderKind::Sent => 1,
        FolderKind::Drafts => 2,
        FolderKind::Spam => 3,
        FolderKind::Trash => 4,
        FolderKind::Archive => 5,
        FolderKind::Other(_) => 6,
    });
    Ok(out)
}

fn classify_folder_attrs(raw: &str, display: &str, attrs: &[NameAttribute<'_>], junk_names: &[&str]) -> FolderKind {
    if raw.eq_ignore_ascii_case("INBOX") {
        return FolderKind::Inbox;
    }
    for a in attrs {
        match a {
            NameAttribute::Sent => return FolderKind::Sent,
            NameAttribute::Drafts => return FolderKind::Drafts,
            NameAttribute::Junk => return FolderKind::Spam,
            NameAttribute::Trash => return FolderKind::Trash,
            NameAttribute::Archive | NameAttribute::All => return FolderKind::Archive,
            _ => {}
        }
    }
    let last = display.rsplit('/').next().unwrap_or(display);
    let low = last.to_ascii_lowercase();
    if junk_names.iter().any(|j| raw.eq_ignore_ascii_case(j) || last.eq_ignore_ascii_case(j))
        || matches!(low.as_str(), "spam" | "junk" | "bulk" | "junk email" | "垃圾邮件" | "垃圾箱")
    {
        return FolderKind::Spam;
    }
    if matches!(low.as_str(), "sent" | "sent messages" | "sent items" | "sent mail" | "已发送" | "发件箱") {
        return FolderKind::Sent;
    }
    if matches!(low.as_str(), "drafts" | "draft" | "草稿箱" | "草稿") {
        return FolderKind::Drafts;
    }
    if matches!(low.as_str(), "trash" | "deleted" | "deleted messages" | "deleted items" | "已删除" | "废纸篓") {
        return FolderKind::Trash;
    }
    if matches!(low.as_str(), "archive" | "all mail" | "归档" | "所有邮件") {
        return FolderKind::Archive;
    }
    FolderKind::Other(last.to_string())
}

fn build_targets(acct: &Account, opts: &FetchOptions, folders: &[FolderInfo]) -> Vec<FolderTarget> {
    if let Some(custom) = &acct.folders {
        return custom
            .iter()
            .map(|name| {
                let display = decode_imap_utf7(name);
                let kind = classify_folder_attrs(name, &display, &[], acct.junk_names());
                let limit = if kind.is_spam() { opts.junk_limit } else { opts.inbox_limit };
                FolderTarget { raw_name: name.clone(), kind, limit }
            })
            .collect();
    }

    let mut out = vec![FolderTarget { raw_name: "INBOX".into(), kind: FolderKind::Inbox, limit: opts.inbox_limit }];
    if opts.junk_limit > 0 {
        if let Some(junk) = folders.iter().find(|f| f.kind == FolderKind::Spam) {
            if !junk.raw_name.eq_ignore_ascii_case("INBOX") {
                out.push(FolderTarget { raw_name: junk.raw_name.clone(), kind: FolderKind::Spam, limit: opts.junk_limit });
            }
        }
    }
    out
}

pub(crate) async fn fetch_folder(
    session: &mut ImapSession,
    account_id: &str,
    target: &FolderTarget,
    after_uid: Option<u32>,
    before_seq: Option<u32>,
    cached: Option<&SyncStateRow>,
) -> Result<(Vec<Mail>, FolderCursor, Vec<(String, u32, bool, bool)>)> {
    let mailbox = session.examine(&target.raw_name).await.with_context(|| format!("EXAMINE {}", target.raw_name))?;
    let uidvalidity = mailbox.uid_validity.unwrap_or(0);
    let exists = mailbox.exists;
    let uid_next = mailbox.uid_next;
    if exists == 0 {
        return Ok((
            vec![],
            FolderCursor { uidvalidity, exists: 0, min_seq: 1, max_uid: after_uid.unwrap_or(0) },
            vec![],
        ));
    }

    let mut raw_batch: Vec<RawMailFetch> = Vec::new();
    let mut flag_updates = Vec::new();
    let mut max_uid = after_uid.unwrap_or(0);
    let min_seq;

    if let Some(last) = after_uid {
        let skip_fetch = uid_next.is_some_and(|n| n <= last.saturating_add(1));
        min_seq = exists;
        if !skip_fetch {
            let seq = format!("{}:*", last.saturating_add(1));
            let stream = session.uid_fetch(&seq, FETCH_QUERY).await.context("UID FETCH")?;
            let fetches: Vec<_> = stream.try_collect().await.context("读取 UID FETCH 流")?;
            for f in fetches {
                let uid = f.uid.unwrap_or(0);
                if uid <= last {
                    continue;
                }
                if uid > max_uid {
                    max_uid = uid;
                }
                if let Some(raw) = f.body() {
                    let (unread, flagged) = extract_flags(f.flags());
                    let date = f.internal_date().map(|d| d.with_timezone(&Local));
                    raw_batch.push((uid, unread, flagged, date, raw.to_vec()));
                }
            }
        }
    } else if let Some(before) = before_seq {
        if before <= 1 {
            return Ok((vec![], FolderCursor { uidvalidity, exists, min_seq: 1, max_uid }, vec![]));
        }
        let end = (before - 1).min(exists);
        let start = end.saturating_sub(target.limit).saturating_add(1).max(1);
        min_seq = start;
        let seq = format!("{start}:{end}");
        let stream = session.fetch(&seq, FETCH_QUERY).await.context("FETCH older")?;
        let fetches: Vec<_> = stream.try_collect().await.context("读取更早邮件 FETCH 流")?;
        for f in fetches {
            let uid = f.uid.unwrap_or(0);
            if uid > max_uid {
                max_uid = uid;
            }
            if let Some(raw) = f.body() {
                let (unread, flagged) = extract_flags(f.flags());
                let date = f.internal_date().map(|d| d.with_timezone(&Local));
                raw_batch.push((uid, unread, flagged, date, raw.to_vec()));
            }
        }
    } else if let Some(st) = cached.filter(|s| s.uidvalidity == uidvalidity && s.max_uid > 0 && uidvalidity > 0) {
        // 缓存命中且 UIDVALIDITY 一致：极速增量同步！若 UIDNEXT 未涨则直接跳过 UID FETCH 省一次 RTT
        max_uid = st.max_uid;
        let delta = exists.saturating_sub(st.exists_count);
        min_seq = st.min_seq.saturating_add(delta).min(exists).max(1);

        let no_new_mail = uid_next.is_some_and(|n| n <= st.max_uid.saturating_add(1)) && exists <= st.exists_count;
        if !no_new_mail {
            let seq = format!("{}:*", st.max_uid.saturating_add(1));
            match session.uid_fetch(&seq, FETCH_QUERY).await {
                Ok(stream) => match stream.try_collect::<Vec<_>>().await {
                    Ok(fetches) => {
                        for f in fetches {
                            let uid = f.uid.unwrap_or(0);
                            if uid <= st.max_uid {
                                continue;
                            }
                            if uid > max_uid {
                                max_uid = uid;
                            }
                            if let Some(raw) = f.body() {
                                let (unread, flagged) = extract_flags(f.flags());
                                let date = f.internal_date().map(|d| d.with_timezone(&Local));
                                raw_batch.push((uid, unread, flagged, date, raw.to_vec()));
                            }
                        }
                    }
                    Err(e) => tracing::warn!(account = %account_id, folder = %target.raw_name, err = %e, "增量 UID FETCH 读取失败"),
                },
                Err(e) => tracing::warn!(account = %account_id, folder = %target.raw_name, err = %e, "增量 UID FETCH 失败"),
            }
        }

        // 2) 轻量同步最近 target.limit 封的 FLAGS（几百字节）
        let flag_start = exists.saturating_sub(target.limit).saturating_add(1).max(1);
        let flag_seq = format!("{flag_start}:{exists}");
        match session.fetch(&flag_seq, "(UID FLAGS)").await {
            Ok(stream) => match stream.try_collect::<Vec<_>>().await {
                Ok(fetches) => {
                    for f in fetches {
                        if let Some(uid) = f.uid {
                            let (unread, flagged) = extract_flags(f.flags());
                            flag_updates.push((target.raw_name.clone(), uid, unread, flagged));
                        }
                    }
                }
                Err(e) => tracing::warn!(account = %account_id, folder = %target.raw_name, err = %e, "增量 FLAGS 读取失败"),
            },
            Err(e) => tracing::warn!(account = %account_id, folder = %target.raw_name, err = %e, "增量 FLAGS 拉取失败"),
        }
    } else {
        let start = exists.saturating_sub(target.limit).saturating_add(1).max(1);
        min_seq = start;
        let seq = format!("{start}:{exists}");
        let stream = session.fetch(&seq, FETCH_QUERY).await.context("FETCH")?;
        let fetches: Vec<_> = stream.try_collect().await.context("读取 FETCH 流")?;
        for f in fetches {
            let uid = f.uid.unwrap_or(0);
            if uid > max_uid {
                max_uid = uid;
            }
            if let Some(raw) = f.body() {
                let (unread, flagged) = extract_flags(f.flags());
                let date = f.internal_date().map(|d| d.with_timezone(&Local));
                raw_batch.push((uid, unread, flagged, date, raw.to_vec()));
            }
        }
    }

    // 把 CPU 密集型的 MIME + HTML 转纯文本 + OTP 识别挪到 blocking 线程池，不阻塞 tokio 网络与 TUI 事件循环
    let mails = if raw_batch.is_empty() {
        Vec::new()
    } else {
        let acct_owned = account_id.to_string();
        let kind_owned = target.kind.clone();
        let folder_owned = target.raw_name.clone();
        tokio::task::spawn_blocking(move || {
            raw_batch
                .into_iter()
                .map(|(uid, unread, flagged, date, raw)| {
                    parse_raw(&acct_owned, kind_owned.clone(), &folder_owned, uid, uidvalidity, unread, flagged, date, &raw)
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default()
    };

    Ok((mails, FolderCursor { uidvalidity, exists, min_seq, max_uid }, flag_updates))
}

/// 仅测试登录与 INBOX 可读，返回 INBOX 邮件总数
pub async fn test_login(acct: &Account, password: &str, timeout: Duration) -> Result<u32> {
    let fut = async {
        let mut session = connect(acct, password).await?;
        let mb = session.examine("INBOX").await.context("EXAMINE INBOX 失败")?;
        let exists = mb.exists;
        let _ = session.logout().await;
        Ok::<u32, anyhow::Error>(exists)
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r,
        Err(_) => bail!("测试超时（{}s）", timeout.as_secs()),
    }
}
