//! 并发调度引擎：全局与同主机限流、失败退避、SQLite 缓存集成、写操作、服务端搜索、附件下载与 IDLE 实时推送。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinSet;

use crate::account::Account;
use crate::imap::conn::{friendly, FriendlyError};
use crate::imap::idle::{wait_idle_once, IdleOutcome};
use crate::imap::ops;
use crate::imap::sync::{fetch_account, fetch_single_folder, test_login, FetchOptions, FolderCursor};
use crate::mail::{FolderInfo, FolderKind, Mail};
use crate::secret::Resolver;
use crate::store::{CacheDb, SyncStateRow};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleStatus {
    /// 已连接服务器并处于 IDLE 实时推送监听中
    Active,
    /// 未连上或断线重连中
    Inactive,
    /// 服务器不支持 IDLE（走定时刷新）
    Unsupported,
}

#[derive(Debug, Clone)]
pub enum EngineEvent {
    SyncStarted(String),
    MailsArrived {
        account: String,
        mails: Vec<Mail>,
        max_uids: HashMap<String, u32>,
        cursors: HashMap<String, FolderCursor>,
        folders: Vec<FolderInfo>,
        flag_updates: Vec<(String, u32, bool, bool)>,
        /// true 表示下拉加载的更早邮件或按需切换的文件夹（应合并而非清空其他邮件）
        merge_mode: bool,
    },
    SyncDone {
        account: String,
        elapsed: Duration,
        count: usize,
        append_older: bool,
    },
    SyncFailed {
        account: String,
        error: FriendlyError,
        retry_at: Option<Instant>,
        append_older: bool,
    },
    SearchResults {
        account: String,
        mails: Vec<Mail>,
    },
    SearchFailed {
        account: String,
        error: FriendlyError,
    },
    OpDone {
        account: String,
        message: String,
    },
    OpFailed {
        account: String,
        error: FriendlyError,
    },
    AttachmentsSaved {
        account: String,
        files: Vec<PathBuf>,
    },
    MailSent {
        account: String,
        to: String,
    },
    MailSendFailed {
        account: String,
        error: FriendlyError,
    },
    /// IDLE 推送检测到某账号有新邮件，通知 TUI 立刻增量拉取该账号
    IdlePoke(String),
    /// IDLE 连接状态变化（用于侧边栏实时显示 ⚡ 状态）
    IdleStatusChanged {
        account: String,
        status: IdleStatus,
    },
}

#[derive(Debug, Clone)]
pub struct TestOutcome {
    pub account: String,
    pub email: String,
    pub host: String,
    pub proxy: Option<String>,
    pub elapsed: Duration,
    pub result: Result<u32, FriendlyError>,
}

#[derive(Debug, Default)]
struct BackoffEntry {
    failures: u32,
    next_try: Option<Instant>,
}

pub struct Engine {
    global_sem: Arc<Semaphore>,
    per_host_limit: usize,
    host_sems: Mutex<HashMap<String, Arc<Semaphore>>>,
    backoff: Mutex<HashMap<String, BackoffEntry>>,
    resolver: Arc<Resolver>,
    cache: Option<Arc<CacheDb>>,
}

impl Engine {
    pub fn new(max_concurrency: usize, per_host: usize, resolver: Arc<Resolver>) -> Self {
        Self::with_cache(max_concurrency, per_host, resolver, None)
    }

    pub fn with_cache(max_concurrency: usize, per_host: usize, resolver: Arc<Resolver>, cache: Option<Arc<CacheDb>>) -> Self {
        Engine {
            global_sem: Arc::new(Semaphore::new(max_concurrency.max(1))),
            per_host_limit: per_host.max(1),
            host_sems: Mutex::new(HashMap::new()),
            backoff: Mutex::new(HashMap::new()),
            resolver,
            cache,
        }
    }

    pub fn cache(&self) -> Option<&Arc<CacheDb>> {
        self.cache.as_ref()
    }

    fn host_sem(&self, host: &str) -> Arc<Semaphore> {
        let mut g = self.host_sems.lock().unwrap();
        g.entry(host.to_ascii_lowercase())
            .or_insert_with(|| Arc::new(Semaphore::new(self.per_host_limit)))
            .clone()
    }

    fn backoff_duration(failures: u32) -> Duration {
        match failures {
            0 => Duration::from_secs(0),
            1 => Duration::from_secs(30),
            2 => Duration::from_secs(120),
            _ => Duration::from_secs(600),
        }
    }

    pub fn should_skip_backoff(&self, account_id: &str) -> Option<Instant> {
        let g = self.backoff.lock().unwrap();
        let entry = g.get(account_id)?;
        let next = entry.next_try?;
        if Instant::now() < next { Some(next) } else { None }
    }

    pub fn reset_backoff(&self, account_id: &str) {
        self.backoff.lock().unwrap().remove(account_id);
    }

    pub fn reset_all_backoff(&self) {
        self.backoff.lock().unwrap().clear();
    }

    fn record_failure(&self, account_id: &str) -> Instant {
        let mut g = self.backoff.lock().unwrap();
        let entry = g.entry(account_id.to_string()).or_default();
        entry.failures = entry.failures.saturating_add(1);
        let next = Instant::now() + Self::backoff_duration(entry.failures);
        entry.next_try = Some(next);
        next
    }

    fn persist_fetch(&self, account_id: &str, mails: &[Mail], cursors: &HashMap<String, FolderCursor>, folders: &[FolderInfo], flag_updates: &[(String, u32, bool, bool)]) {
        let Some(db) = &self.cache else { return };
        if !folders.is_empty() {
            let _ = db.save_folders(account_id, folders);
        }
        if !mails.is_empty() {
            let _ = db.upsert_mails(mails);
        }
        for (f, c) in cursors {
            let _ = db.save_sync_state(
                account_id,
                f,
                &SyncStateRow {
                    uidvalidity: c.uidvalidity,
                    min_seq: c.min_seq,
                    max_uid: c.max_uid,
                    exists_count: c.exists,
                },
            );
        }
        for (f, uid, unread, flagged) in flag_updates {
            let _ = db.update_flags(account_id, f, *uid, Some(*unread), Some(*flagged));
        }
    }

    /// 并发拉取一批账号。`use_cache_incremental = true` 且缓存存在时走增量同步（只拉新邮件 + FLAGS）。
    pub async fn sync_accounts(
        self: &Arc<Self>,
        accounts: &[Account],
        opts: &FetchOptions,
        per_account_after: Option<&HashMap<String, HashMap<String, u32>>>,
        respect_backoff: bool,
        use_cache_incremental: bool,
        tx: mpsc::UnboundedSender<EngineEvent>,
    ) {
        let mut set = JoinSet::new();
        for acct in accounts {
            if respect_backoff {
                if let Some(retry_at) = self.should_skip_backoff(&acct.id) {
                    let _ = tx.send(EngineEvent::SyncFailed {
                        account: acct.id.clone(),
                        error: FriendlyError { short: "退避等待中".into(), detail: "上次失败，等待重试（按 R 强制刷新）".into() },
                        retry_at: Some(retry_at),
                        append_older: false,
                    });
                    continue;
                }
            }
            let engine = Arc::clone(self);
            let acct = acct.clone();
            let mut acct_opts = opts.clone();
            if let Some(map) = per_account_after.and_then(|m| m.get(&acct.id)) {
                acct_opts.after_uid = map.clone();
            } else if use_cache_incremental {
                if let Some(db) = &engine.cache {
                    if let Ok(states) = db.load_sync_states(&acct.id) {
                        acct_opts.cached_states = states;
                    }
                    if let Ok(folders) = db.load_folders(&acct.id) {
                        acct_opts.cached_folders = folders;
                    }
                }
            }
            let is_incremental = !acct_opts.cached_states.is_empty() || !acct_opts.after_uid.is_empty();
            let tx = tx.clone();
            set.spawn(async move {
                let _global = engine.global_sem.acquire().await.expect("semaphore");
                let host_sem = engine.host_sem(&acct.host);
                let _host = host_sem.acquire().await.expect("host semaphore");

                let _ = tx.send(EngineEvent::SyncStarted(acct.id.clone()));
                let started = Instant::now();

                let password = match engine.resolver.resolve(&acct.password) {
                    Ok(p) => p,
                    Err(e) => {
                        let retry_at = engine.record_failure(&acct.id);
                        let _ = tx.send(EngineEvent::SyncFailed {
                            account: acct.id.clone(),
                            error: friendly(&acct, &e),
                            retry_at: Some(retry_at),
                            append_older: false,
                        });
                        return;
                    }
                };

                match fetch_account(&acct, &password, &acct_opts).await {
                    Ok(out) => {
                        engine.reset_backoff(&acct.id);
                        engine.persist_fetch(&acct.id, &out.mails, &out.cursors, &out.folders, &out.flag_updates);
                        let count = out.mails.len();
                        let _ = tx.send(EngineEvent::MailsArrived {
                            account: acct.id.clone(),
                            mails: out.mails,
                            max_uids: out.max_uids,
                            cursors: out.cursors,
                            folders: out.folders,
                            flag_updates: out.flag_updates,
                            merge_mode: is_incremental,
                        });
                        let _ = tx.send(EngineEvent::SyncDone {
                            account: acct.id.clone(),
                            elapsed: started.elapsed(),
                            count,
                            append_older: false,
                        });
                    }
                    Err(e) => {
                        let retry_at = engine.record_failure(&acct.id);
                        let _ = tx.send(EngineEvent::SyncFailed {
                            account: acct.id.clone(),
                            error: friendly(&acct, &e),
                            retry_at: Some(retry_at),
                            append_older: false,
                        });
                    }
                }
            });
        }
        while set.join_next().await.is_some() {}
    }

    /// 下拉加载更早邮件
    pub async fn load_more_accounts(
        self: &Arc<Self>,
        accounts: &[Account],
        batch_size: u32,
        timeout: Duration,
        before_by_account: HashMap<String, HashMap<String, u32>>,
        tx: mpsc::UnboundedSender<EngineEvent>,
    ) {
        let mut set = JoinSet::new();
        for acct in accounts {
            let Some(before_seq) = before_by_account.get(&acct.id).cloned() else { continue };
            if before_seq.values().all(|&v| v <= 1) {
                continue;
            }
            let engine = Arc::clone(self);
            let acct = acct.clone();
            let tx = tx.clone();
            set.spawn(async move {
                let _global = engine.global_sem.acquire().await.expect("semaphore");
                let host_sem = engine.host_sem(&acct.host);
                let _host = host_sem.acquire().await.expect("host semaphore");

                let started = Instant::now();
                let password = match engine.resolver.resolve(&acct.password) {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = tx.send(EngineEvent::SyncFailed {
                            account: acct.id.clone(),
                            error: friendly(&acct, &e),
                            retry_at: None,
                            append_older: true,
                        });
                        return;
                    }
                };
                let opts = FetchOptions {
                    inbox_limit: batch_size,
                    junk_limit: 0,
                    timeout,
                    before_seq,
                    ..Default::default()
                };
                match fetch_account(&acct, &password, &opts).await {
                    Ok(out) => {
                        engine.persist_fetch(&acct.id, &out.mails, &out.cursors, &[], &[]);
                        let count = out.mails.len();
                        let _ = tx.send(EngineEvent::MailsArrived {
                            account: acct.id.clone(),
                            mails: out.mails,
                            max_uids: out.max_uids,
                            cursors: out.cursors,
                            folders: vec![],
                            flag_updates: vec![],
                            merge_mode: true,
                        });
                        let _ = tx.send(EngineEvent::SyncDone {
                            account: acct.id.clone(),
                            elapsed: started.elapsed(),
                            count,
                            append_older: true,
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(EngineEvent::SyncFailed {
                            account: acct.id.clone(),
                            error: friendly(&acct, &e),
                            retry_at: None,
                            append_older: true,
                        });
                    }
                }
            });
        }
        while set.join_next().await.is_some() {}
    }

    /// 按需拉取任意指定文件夹（切到已发送/草稿箱/废纸篓/归档/自定义文件夹时用）
    pub fn fetch_folder_async(
        self: &Arc<Self>,
        acct: Account,
        folder_raw: String,
        kind: FolderKind,
        limit: u32,
        timeout: Duration,
        tx: mpsc::UnboundedSender<EngineEvent>,
    ) {
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let _global = engine.global_sem.acquire().await.expect("semaphore");
            let host_sem = engine.host_sem(&acct.host);
            let _host = host_sem.acquire().await.expect("host semaphore");
            let started = Instant::now();
            let pw = match engine.resolver.resolve(&acct.password) {
                Ok(p) => p,
                Err(e) => {
                    let _ = tx.send(EngineEvent::OpFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                    return;
                }
            };
            match fetch_single_folder(&acct, &pw, &folder_raw, kind, limit, timeout).await {
                Ok((mails, cursor)) => {
                    let mut cursors = HashMap::new();
                    cursors.insert(folder_raw.clone(), cursor);
                    engine.persist_fetch(&acct.id, &mails, &cursors, &[], &[]);
                    let count = mails.len();
                    let _ = tx.send(EngineEvent::MailsArrived {
                        account: acct.id.clone(),
                        mails,
                        max_uids: HashMap::new(),
                        cursors,
                        folders: vec![],
                        flag_updates: vec![],
                        merge_mode: true,
                    });
                    let _ = tx.send(EngineEvent::SyncDone {
                        account: acct.id.clone(),
                        elapsed: started.elapsed(),
                        count,
                        append_older: true,
                    });
                }
                Err(e) => {
                    let _ = tx.send(EngineEvent::OpFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                }
            }
        });
    }

    /// 服务端 IMAP UID SEARCH（搜几年内的历史旧邮件）
    pub fn server_search_async(
        self: &Arc<Self>,
        accounts: Vec<Account>,
        imap_query: String,
        limit_per_account: usize,
        timeout: Duration,
        tx: mpsc::UnboundedSender<EngineEvent>,
    ) {
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let mut set = JoinSet::new();
            for acct in accounts {
                let engine = Arc::clone(&engine);
                let q = imap_query.clone();
                let tx = tx.clone();
                set.spawn(async move {
                    let _global = engine.global_sem.acquire().await.expect("semaphore");
                    let host_sem = engine.host_sem(&acct.host);
                    let _host = host_sem.acquire().await.expect("host semaphore");
                    let pw = match engine.resolver.resolve(&acct.password) {
                        Ok(p) => p,
                        Err(e) => {
                            let _ = tx.send(EngineEvent::SearchFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                            return;
                        }
                    };
                    match ops::server_search(&acct, &pw, "INBOX", FolderKind::Inbox, &q, limit_per_account, timeout).await {
                        Ok(mails) => {
                            if let Some(db) = &engine.cache {
                                let _ = db.upsert_mails(&mails);
                            }
                            let _ = tx.send(EngineEvent::SearchResults { account: acct.id, mails });
                        }
                        Err(e) => {
                            let _ = tx.send(EngineEvent::SearchFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                        }
                    }
                });
            }
            while set.join_next().await.is_some() {}
        });
    }

    /// 后台写操作：已读/未读
    pub fn op_set_seen_async(
        self: &Arc<Self>,
        acct: Account,
        folder: String,
        uids: Vec<u32>,
        seen: bool,
        timeout: Duration,
        tx: mpsc::UnboundedSender<EngineEvent>,
    ) {
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let pw = match engine.resolver.resolve(&acct.password) {
                Ok(p) => p,
                Err(e) => {
                    let _ = tx.send(EngineEvent::OpFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                    return;
                }
            };
            match ops::set_seen(&acct, &pw, &folder, &uids, seen, timeout).await {
                Ok(()) => {
                    if let Some(db) = &engine.cache {
                        for &u in &uids {
                            let _ = db.update_flags(&acct.id, &folder, u, Some(!seen), None);
                        }
                    }
                    let label = if seen { "已标为已读" } else { "已标为未读" };
                    let _ = tx.send(EngineEvent::OpDone { account: acct.id, message: format!("{label}（{} 封）", uids.len()) });
                }
                Err(e) => {
                    let _ = tx.send(EngineEvent::OpFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                }
            }
        });
    }

    /// 后台写操作：标星/取消标星
    pub fn op_set_flagged_async(
        self: &Arc<Self>,
        acct: Account,
        folder: String,
        uid: u32,
        flagged: bool,
        timeout: Duration,
        tx: mpsc::UnboundedSender<EngineEvent>,
    ) {
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let pw = match engine.resolver.resolve(&acct.password) {
                Ok(p) => p,
                Err(e) => {
                    let _ = tx.send(EngineEvent::OpFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                    return;
                }
            };
            match ops::set_flagged(&acct, &pw, &folder, uid, flagged, timeout).await {
                Ok(()) => {
                    if let Some(db) = &engine.cache {
                        let _ = db.update_flags(&acct.id, &folder, uid, None, Some(flagged));
                    }
                    let _ = tx.send(EngineEvent::OpDone {
                        account: acct.id,
                        message: if flagged { "已标星 ★".into() } else { "已取消标星".into() },
                    });
                }
                Err(e) => {
                    let _ = tx.send(EngineEvent::OpFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                }
            }
        });
    }

    /// 后台写操作：删除邮件（移到废纸篓或彻底删除）
    pub fn op_delete_async(
        self: &Arc<Self>,
        acct: Account,
        folder: String,
        uid: u32,
        trash_folder: Option<String>,
        timeout: Duration,
        tx: mpsc::UnboundedSender<EngineEvent>,
    ) {
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let pw = match engine.resolver.resolve(&acct.password) {
                Ok(p) => p,
                Err(e) => {
                    let _ = tx.send(EngineEvent::OpFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                    return;
                }
            };
            match ops::delete_mail(&acct, &pw, &folder, uid, trash_folder.as_deref(), timeout).await {
                Ok(()) => {
                    if let Some(db) = &engine.cache {
                        let _ = db.delete_cached_mail(&acct.id, &folder, uid);
                    }
                    let _ = tx.send(EngineEvent::OpDone { account: acct.id, message: "已删除邮件".into() });
                }
                Err(e) => {
                    let _ = tx.send(EngineEvent::OpFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                }
            }
        });
    }

    /// 后台写操作：移动邮件（移回收件箱 / 归档）
    pub fn op_move_async(
        self: &Arc<Self>,
        acct: Account,
        folder: String,
        uid: u32,
        dest: String,
        label: String,
        timeout: Duration,
        tx: mpsc::UnboundedSender<EngineEvent>,
    ) {
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let pw = match engine.resolver.resolve(&acct.password) {
                Ok(p) => p,
                Err(e) => {
                    let _ = tx.send(EngineEvent::OpFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                    return;
                }
            };
            match ops::move_mail(&acct, &pw, &folder, uid, &dest, timeout).await {
                Ok(()) => {
                    if let Some(db) = &engine.cache {
                        let _ = db.delete_cached_mail(&acct.id, &folder, uid);
                    }
                    let _ = tx.send(EngineEvent::OpDone { account: acct.id, message: label });
                }
                Err(e) => {
                    let _ = tx.send(EngineEvent::OpFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                }
            }
        });
    }

    /// 后台下载完整邮件附件到 ~/Downloads
    pub fn op_download_attachments_async(
        self: &Arc<Self>,
        acct: Account,
        folder: String,
        uid: u32,
        out_dir: PathBuf,
        timeout: Duration,
        tx: mpsc::UnboundedSender<EngineEvent>,
    ) {
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let pw = match engine.resolver.resolve(&acct.password) {
                Ok(p) => p,
                Err(e) => {
                    let _ = tx.send(EngineEvent::OpFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                    return;
                }
            };
            match ops::download_attachments(&acct, &pw, &folder, uid, &out_dir, timeout).await {
                Ok(files) => {
                    let _ = tx.send(EngineEvent::AttachmentsSaved { account: acct.id, files });
                }
                Err(e) => {
                    let _ = tx.send(EngineEvent::OpFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                }
            }
        });
    }

    /// 后台发送邮件并通过事件流回报结果
    pub fn send_async(
        self: &Arc<Self>,
        acct: Account,
        mail: crate::smtp::OutgoingMail,
        timeout: Duration,
        tx: mpsc::UnboundedSender<EngineEvent>,
    ) {
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let pw = match engine.resolver.resolve(&acct.password) {
                Ok(p) => p,
                Err(e) => {
                    let _ = tx.send(EngineEvent::MailSendFailed {
                        account: acct.id.clone(),
                        error: friendly(&acct, &e),
                    });
                    return;
                }
            };
            let to_str = mail.to.join(", ");
            match crate::smtp::send_mail(&acct, &pw, &mail, timeout).await {
                Ok(_) => {
                    let _ = tx.send(EngineEvent::MailSent { account: acct.id, to: to_str });
                }
                Err(e) => {
                    let _ = tx.send(EngineEvent::MailSendFailed {
                        account: acct.id.clone(),
                        error: friendly(&acct, &e),
                    });
                }
            }
        });
    }

    /// 为单个账号立刻启动后台 IMAP IDLE 实时推送监听（不再硬等待；首屏同步完成后调用）
    pub fn spawn_idle_watcher_for(
        self: &Arc<Self>,
        acct: Account,
        conn_timeout: Duration,
        tx: mpsc::UnboundedSender<EngineEvent>,
    ) -> tokio::task::JoinHandle<()> {
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let mut retry_delay = Duration::from_secs(10);
            loop {
                let Ok(pw) = engine.resolver.resolve(&acct.password) else { break };
                let tx_on = tx.clone();
                let acct_id = acct.id.clone();
                let res = wait_idle_once(&acct, &pw, conn_timeout, Duration::from_secs(300), move || {
                    let _ = tx_on.send(EngineEvent::IdleStatusChanged {
                        account: acct_id,
                        status: IdleStatus::Active,
                    });
                })
                .await;
                match res {
                    Ok(IdleOutcome::Changed) => {
                        retry_delay = Duration::from_secs(10);
                        if tx.send(EngineEvent::IdlePoke(acct.id.clone())).is_err() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                    Ok(IdleOutcome::Timeout) => {
                        retry_delay = Duration::from_secs(10);
                    }
                    Ok(IdleOutcome::Unsupported) => {
                        let _ = tx.send(EngineEvent::IdleStatusChanged {
                            account: acct.id.clone(),
                            status: IdleStatus::Unsupported,
                        });
                        break;
                    }
                    Err(_) => {
                        let _ = tx.send(EngineEvent::IdleStatusChanged {
                            account: acct.id.clone(),
                            status: IdleStatus::Inactive,
                        });
                        tokio::time::sleep(retry_delay).await;
                        retry_delay = (retry_delay * 2).min(Duration::from_secs(300));
                    }
                }
            }
        })
    }

    /// 一次性同步并汇总结果（供 -c / -l / list / watch 使用）
    pub async fn sync_collect(
        self: &Arc<Self>,
        accounts: &[Account],
        opts: &FetchOptions,
        per_account_after: Option<&HashMap<String, HashMap<String, u32>>>,
    ) -> SyncSummary {
        let (tx, mut rx) = mpsc::unbounded_channel();
        self.sync_accounts(accounts, opts, per_account_after, false, false, tx).await;
        let mut summary = SyncSummary::default();
        while let Ok(ev) = rx.try_recv() {
            match ev {
                EngineEvent::MailsArrived { account, mut mails, max_uids, .. } => {
                    summary.mails.append(&mut mails);
                    summary.max_uids.insert(account, max_uids);
                }
                EngineEvent::SyncDone { account, .. } => {
                    summary.ok.push(account);
                }
                EngineEvent::SyncFailed { account, error, .. } => {
                    summary.failed.push((account, error));
                }
                _ => {}
            }
        }
        summary.mails.sort_by(|a, b| b.date.cmp(&a.date));
        summary
    }

    /// 并发测试登录
    pub async fn test_accounts(self: &Arc<Self>, accounts: &[Account], timeout: Duration) -> Vec<TestOutcome> {
        let mut set = JoinSet::new();
        for (idx, acct) in accounts.iter().enumerate() {
            let engine = Arc::clone(self);
            let acct = acct.clone();
            set.spawn(async move {
                let _global = engine.global_sem.acquire().await.expect("semaphore");
                let host_sem = engine.host_sem(&acct.host);
                let _host = host_sem.acquire().await.expect("host semaphore");
                let started = Instant::now();
                let res = match engine.resolver.resolve(&acct.password) {
                    Ok(pw) => test_login(&acct, &pw, timeout).await.map_err(|e| friendly(&acct, &e)),
                    Err(e) => Err(friendly(&acct, &e)),
                };
                (
                    idx,
                    TestOutcome {
                        account: acct.id,
                        email: acct.email,
                        host: format!("{}:{}", acct.host, acct.port),
                        proxy: acct.proxy.map(|p| p.display()),
                        elapsed: started.elapsed(),
                        result: res,
                    },
                )
            });
        }
        let mut rows = Vec::with_capacity(accounts.len());
        while let Some(Ok(item)) = set.join_next().await {
            rows.push(item);
        }
        rows.sort_by_key(|(idx, _)| *idx);
        rows.into_iter().map(|(_, o)| o).collect()
    }
}

#[derive(Debug, Default)]
pub struct SyncSummary {
    pub mails: Vec<Mail>,
    pub ok: Vec<String>,
    pub failed: Vec<(String, FriendlyError)>,
    pub max_uids: HashMap<String, HashMap<String, u32>>,
}
