//! 并发调度引擎：全局与同主机限流、失败退避、SQLite 缓存集成、写操作、服务端搜索、附件下载与 IDLE 实时推送。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinSet;

use crate::account::{Account, AuthMode};
use crate::imap::conn::{friendly, FriendlyError, SessionPool};
use crate::imap::idle::{run_idle_session_loop, IdleLoopExit};
use crate::imap::ops;
use crate::imap::sync::{fetch_account, fetch_single_folder_pooled, test_login, FetchOptions, FolderCursor};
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
#[allow(clippy::large_enum_variant)] // 事件在 mpsc 中按值传递，装箱反而多一次堆分配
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
    /// 按需拉取完整邮件正文成功（超过 128KB 截断的邮件）
    FullMailLoaded {
        account: String,
        mail: Mail,
    },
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

const FOLDERS_TTL: Duration = Duration::from_secs(24 * 3600);

pub struct Engine {
    global_sem: Arc<Semaphore>,
    per_host_limit: usize,
    host_sems: Mutex<HashMap<String, Arc<Semaphore>>>,
    backoff: Mutex<HashMap<String, BackoffEntry>>,
    folders_refreshed_at: Mutex<HashMap<String, Instant>>,
    pool: SessionPool,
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
            folders_refreshed_at: Mutex::new(HashMap::new()),
            pool: SessionPool::new(),
            resolver,
            cache,
        }
    }

    fn folders_are_fresh(&self, account_id: &str) -> bool {
        let g = self.folders_refreshed_at.lock().unwrap_or_else(|e| e.into_inner());
        g.get(account_id).is_some_and(|t| t.elapsed() < FOLDERS_TTL)
    }

    fn mark_folders_refreshed(&self, account_id: &str) {
        let mut g = self.folders_refreshed_at.lock().unwrap_or_else(|e| e.into_inner());
        g.insert(account_id.to_string(), Instant::now());
    }

    pub fn cache(&self) -> Option<&Arc<CacheDb>> {
        self.cache.as_ref()
    }

    /// 统一解析账号认证凭据：密码账号走 Resolver，OAuth2 账号走 Token 读取与自动续期
    pub async fn resolve_credential(&self, acct: &Account, timeout: Duration) -> anyhow::Result<String> {
        match acct.auth {
            AuthMode::Password => self.resolver.resolve(&acct.password),
            AuthMode::OAuth2 => crate::oauth::get_valid_access_token(acct, timeout).await,
        }
    }

    fn host_sem(&self, host: &str) -> Arc<Semaphore> {
        let mut g = self.host_sems.lock().unwrap_or_else(|e| e.into_inner());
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
        let g = self.backoff.lock().unwrap_or_else(|e| e.into_inner());
        let entry = g.get(account_id)?;
        let next = entry.next_try?;
        if Instant::now() < next { Some(next) } else { None }
    }

    pub fn reset_backoff(&self, account_id: &str) {
        self.backoff.lock().unwrap_or_else(|e| e.into_inner()).remove(account_id);
    }

    pub fn reset_all_backoff(&self) {
        self.backoff.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    fn record_failure(&self, account_id: &str) -> Instant {
        let mut g = self.backoff.lock().unwrap_or_else(|e| e.into_inner());
        let entry = g.entry(account_id.to_string()).or_default();
        entry.failures = entry.failures.saturating_add(1);
        let next = Instant::now() + Self::backoff_duration(entry.failures);
        entry.next_try = Some(next);
        next
    }

    /// 在 blocking 线程池异步落盘 SQLite，不阻塞 tokio 网络与 TUI 渲染线程。
    /// 若开启了缓存，落盘的同时会返回一份剥离了 raw_html / raw_headers 的轻量列表供 UI 常驻内存。
    async fn persist_fetch_async(
        &self,
        account_id: &str,
        mails: Vec<Mail>,
        cursors: HashMap<String, FolderCursor>,
        folders: Vec<FolderInfo>,
        flag_updates: Vec<(String, u32, bool, bool)>,
    ) -> Vec<Mail> {
        let Some(db) = self.cache.clone() else { return mails };
        let acct = account_id.to_string();
        // 落盘结果决定两件后续动作是否安全：
        // 1) 是否推进同步游标（写失败还推进会导致这批邮件以后被永久跳过）
        // 2) 是否可以从内存里剥离 raw_html / raw_headers（否则按 o / s 回读会拿到空内容）
        //
        // 这里直接把 mails 移进 blocking 任务、写完后原样交回，避免为了写库
        // 再 clone 一份完整正文（单封 body + raw_html 可达上百 KB）。
        let handle = tokio::task::spawn_blocking(move || {
            let mut mails = mails;
            let mut stored_ok = true;
            if !folders.is_empty() {
                if let Err(e) = db.save_folders(&acct, &folders) {
                    tracing::warn!(account = %acct, err = %e, "缓存文件夹列表失败");
                }
            }
            if !mails.is_empty() {
                if let Err(e) = db.upsert_mails(&mails) {
                    tracing::warn!(account = %acct, count = mails.len(), err = %e, "写入邮件缓存失败");
                    stored_ok = false;
                }
            }
            if stored_ok {
                for (f, c) in &cursors {
                    if let Err(e) = db.save_sync_state(
                        &acct,
                        f,
                        &SyncStateRow {
                            uidvalidity: c.uidvalidity,
                            min_seq: c.min_seq,
                            max_uid: c.max_uid,
                            exists_count: c.exists,
                        },
                    ) {
                        tracing::warn!(account = %acct, folder = %f, err = %e, "写入同步游标失败");
                    }
                }
            }
            if !flag_updates.is_empty() {
                if let Err(e) = db.apply_flag_updates(&acct, &flag_updates) {
                    tracing::warn!(account = %acct, err = %e, "写入标志变更失败");
                }
            }
            if stored_ok {
                // 已确认落盘，才从常驻内存剥离大体积字段（按 o / s 时 0.05ms 按需读取）
                for m in &mut mails {
                    m.raw_html = None;
                    m.raw_headers.clear();
                    m.raw_headers.shrink_to_fit();
                    m.emphasis.clear();
                    m.emphasis.shrink_to_fit();
                }
            }
            mails
        });
        match handle.await {
            Ok(mails) => mails,
            Err(e) => {
                // release 使用 panic = "abort"，正常不会走到这里；
                // 仅在任务被取消 / 运行时关闭时发生，此时同步流程本身也在退出。
                tracing::warn!(account = %account_id, err = %e, "缓存落盘任务异常中止");
                Vec::new()
            }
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
            let load_from_cache = per_account_after.is_none() && use_cache_incremental;
            if let Some(map) = per_account_after.and_then(|m| m.get(&acct.id)) {
                acct_opts.after_uid = map.clone();
            }
            let tx = tx.clone();
            set.spawn(async move {
                if load_from_cache {
                    if let Some(db) = engine.cache.clone() {
                        let aid = acct.id.clone();
                        let need_folders = !engine.folders_are_fresh(&acct.id);
                        if let Ok((states, folders)) = tokio::task::spawn_blocking(move || {
                            let states = db.load_sync_states(&aid).ok();
                            let folders = if need_folders { None } else { db.load_folders(&aid).ok() };
                            (states, folders)
                        })
                        .await
                        {
                            if let Some(states) = states {
                                acct_opts.cached_states = states;
                            }
                            if let Some(folders) = folders {
                                acct_opts.cached_folders = folders;
                            }
                        }
                    }
                }
                let is_incremental = !acct_opts.cached_states.is_empty() || !acct_opts.after_uid.is_empty();
                let _global = engine.global_sem.acquire().await.expect("semaphore");
                let host_sem = engine.host_sem(&acct.host);
                let _host = host_sem.acquire().await.expect("host semaphore");

                let _ = tx.send(EngineEvent::SyncStarted(acct.id.clone()));
                let started = Instant::now();

                let password = match engine.resolve_credential(&acct, acct_opts.timeout).await {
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
                        if !out.folders.is_empty() {
                            engine.mark_folders_refreshed(&acct.id);
                        }
                        let mails = engine
                            .persist_fetch_async(
                                &acct.id,
                                out.mails,
                                out.cursors.clone(),
                                out.folders.clone(),
                                out.flag_updates.clone(),
                            )
                            .await;
                        let count = mails.len();
                        let _ = tx.send(EngineEvent::MailsArrived {
                            account: acct.id.clone(),
                            mails,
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
                let password = match engine.resolve_credential(&acct, timeout).await {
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
                        let mails = engine
                            .persist_fetch_async(&acct.id, out.mails, out.cursors.clone(), vec![], vec![])
                            .await;
                        let count = mails.len();
                        let _ = tx.send(EngineEvent::MailsArrived {
                            account: acct.id.clone(),
                            mails,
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
            let pw = match engine.resolve_credential(&acct, timeout).await {
                Ok(p) => p,
                Err(e) => {
                    let _ = tx.send(EngineEvent::OpFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                    return;
                }
            };
            match fetch_single_folder_pooled(Some(&engine.pool), &acct, &pw, &folder_raw, kind, limit, timeout).await {
                Ok((mails, cursor)) => {
                    let mut cursors = HashMap::new();
                    cursors.insert(folder_raw.clone(), cursor);
                    let mails = engine
                        .persist_fetch_async(&acct.id, mails, cursors.clone(), vec![], vec![])
                        .await;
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
                    let pw = match engine.resolve_credential(&acct, timeout).await {
                        Ok(p) => p,
                        Err(e) => {
                            let _ = tx.send(EngineEvent::SearchFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                            return;
                        }
                    };
                    match ops::server_search(Some(&engine.pool), &acct, &pw, "INBOX", FolderKind::Inbox, &q, limit_per_account, timeout).await {
                        Ok(mails) => {
                            let mails = engine
                                .persist_fetch_async(&acct.id, mails, HashMap::new(), vec![], vec![])
                                .await;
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

    /// 统一收口 IMAP 写操作/附件操作的并发信号量、凭据解析与失败事件上报
    fn spawn_acct_op<F, Fut>(
        self: &Arc<Self>,
        acct: Account,
        timeout: Duration,
        tx: mpsc::UnboundedSender<EngineEvent>,
        f: F,
    ) where
        F: FnOnce(Arc<Engine>, Account, String, mpsc::UnboundedSender<EngineEvent>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let global_sem = Arc::clone(&engine.global_sem);
            let _global = global_sem.acquire().await.expect("semaphore");
            let host_sem = engine.host_sem(&acct.host);
            let _host = host_sem.acquire().await.expect("host semaphore");
            let pw = match engine.resolve_credential(&acct, timeout).await {
                Ok(p) => p,
                Err(e) => {
                    let _ = tx.send(EngineEvent::OpFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                    return;
                }
            };
            f(engine, acct, pw, tx).await;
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
        self.spawn_acct_op(acct, timeout, tx, move |engine, acct, pw, tx| async move {
            match ops::set_seen(Some(&engine.pool), &acct, &pw, &folder, &uids, seen, timeout).await {
                Ok(()) => {
                    if let Some(db) = engine.cache.clone() {
                        let aid = acct.id.clone();
                        let f = folder.clone();
                        let us = uids.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            if let Err(e) = db.update_flags_batch(&aid, &f, &us, Some(!seen), None) {
                                tracing::warn!(account = %aid, folder = %f, err = %e, "批量更新已读标志失败");
                            }
                        })
                        .await;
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

    /// 后台写操作：批量标星/取消标星
    pub fn op_set_flagged_async(
        self: &Arc<Self>,
        acct: Account,
        folder: String,
        uids: Vec<u32>,
        flagged: bool,
        timeout: Duration,
        tx: mpsc::UnboundedSender<EngineEvent>,
    ) {
        self.spawn_acct_op(acct, timeout, tx, move |engine, acct, pw, tx| async move {
            match ops::set_flagged_batch(Some(&engine.pool), &acct, &pw, &folder, &uids, flagged, timeout).await {
                Ok(()) => {
                    if let Some(db) = engine.cache.clone() {
                        let aid = acct.id.clone();
                        let f = folder.clone();
                        let us = uids.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            if let Err(e) = db.update_flags_batch(&aid, &f, &us, None, Some(flagged)) {
                                tracing::warn!(account = %aid, folder = %f, err = %e, "批量更新标星失败");
                            }
                        })
                        .await;
                    }
                    let msg = if flagged {
                        format!("已标星 ★（{} 封）", uids.len())
                    } else {
                        format!("已取消标星（{} 封）", uids.len())
                    };
                    let _ = tx.send(EngineEvent::OpDone { account: acct.id, message: msg });
                }
                Err(e) => {
                    let _ = tx.send(EngineEvent::OpFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                }
            }
        });
    }

    /// 后台写操作：批量删除邮件（移到废纸篓或彻底删除）
    pub fn op_delete_async(
        self: &Arc<Self>,
        acct: Account,
        folder: String,
        uids: Vec<u32>,
        trash_folder: Option<String>,
        timeout: Duration,
        tx: mpsc::UnboundedSender<EngineEvent>,
    ) {
        self.spawn_acct_op(acct, timeout, tx, move |engine, acct, pw, tx| async move {
            match ops::delete_mails(Some(&engine.pool), &acct, &pw, &folder, &uids, trash_folder.as_deref(), timeout).await {
                Ok(()) => {
                    if let Some(db) = engine.cache.clone() {
                        let aid = acct.id.clone();
                        let f = folder.clone();
                        let us = uids.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            if let Err(e) = db.delete_mails_batch(&aid, &f, &us) {
                                tracing::warn!(account = %aid, folder = %f, err = %e, "批量删除缓存失败");
                            }
                        })
                        .await;
                    }
                    let _ = tx.send(EngineEvent::OpDone {
                        account: acct.id,
                        message: format!("已删除 {} 封邮件", uids.len()),
                    });
                }
                Err(e) => {
                    let _ = tx.send(EngineEvent::OpFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                }
            }
        });
    }

    /// 后台写操作：批量移动邮件（移回收件箱 / 归档）
    #[allow(clippy::too_many_arguments)] // 账号/文件夹/UID 集合/目标/人类可读标签本就是一组
    pub fn op_move_async(
        self: &Arc<Self>,
        acct: Account,
        folder: String,
        uids: Vec<u32>,
        dest: String,
        label: String,
        timeout: Duration,
        tx: mpsc::UnboundedSender<EngineEvent>,
    ) {
        self.spawn_acct_op(acct, timeout, tx, move |engine, acct, pw, tx| async move {
            match ops::move_mails(Some(&engine.pool), &acct, &pw, &folder, &uids, &dest, timeout).await {
                Ok(()) => {
                    if let Some(db) = engine.cache.clone() {
                        let aid = acct.id.clone();
                        let f = folder.clone();
                        let us = uids.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            if let Err(e) = db.delete_mails_batch(&aid, &f, &us) {
                                tracing::warn!(account = %aid, folder = %f, err = %e, "批量清理已移动缓存失败");
                            }
                        })
                        .await;
                    }
                    let _ = tx.send(EngineEvent::OpDone {
                        account: acct.id,
                        message: format!("{label}（{} 封）", uids.len()),
                    });
                }
                Err(e) => {
                    let _ = tx.send(EngineEvent::OpFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                }
            }
        });
    }

    /// 按需拉取单封完整正文（超过 128KB 被截断的邮件）
    pub fn op_fetch_full_mail_async(
        self: &Arc<Self>,
        acct: Account,
        folder: String,
        kind: FolderKind,
        uid: u32,
        timeout: Duration,
        tx: mpsc::UnboundedSender<EngineEvent>,
    ) {
        self.spawn_acct_op(acct, timeout, tx, move |engine, acct, pw, tx| async move {
            match ops::fetch_full_mail(Some(&engine.pool), &acct, &pw, &folder, kind, uid, timeout).await {
                Ok(mail) => {
                    let ui_mail = if let Some(db) = engine.cache.clone() {
                        let aid = acct.id.clone();
                        match tokio::task::spawn_blocking(move || {
                            let mut mail = mail;
                            let stored_ok = match db.upsert_mails(std::slice::from_ref(&mail)) {
                                Ok(()) => true,
                                Err(e) => {
                                    tracing::warn!(account = %aid, err = %e, "写入完整正文缓存失败");
                                    false
                                }
                            };
                            if stored_ok {
                                mail.raw_html = None;
                                mail.raw_headers.clear();
                                mail.raw_headers.shrink_to_fit();
                                mail.emphasis.clear();
                                mail.emphasis.shrink_to_fit();
                            }
                            mail
                        })
                        .await
                        {
                            Ok(m) => m,
                            Err(e) => {
                                tracing::warn!(account = %acct.id, err = %e, "完整正文落盘任务异常中止");
                                return;
                            }
                        }
                    } else {
                        mail
                    };
                    let _ = tx.send(EngineEvent::FullMailLoaded { account: acct.id, mail: ui_mail });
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
        self.spawn_acct_op(acct, timeout, tx, move |engine, acct, pw, tx| async move {
            match ops::download_attachments(Some(&engine.pool), &acct, &pw, &folder, uid, &out_dir, timeout).await {
                Ok(files) => {
                    let _ = tx.send(EngineEvent::AttachmentsSaved { account: acct.id, files });
                }
                Err(e) => {
                    let _ = tx.send(EngineEvent::OpFailed { account: acct.id.clone(), error: friendly(&acct, &e) });
                }
            }
        });
    }

    /// 后台发送邮件并通过事件流回报结果（开启 append_sent 时自动 IMAP APPEND 写入已发送箱）
    pub fn send_async(
        self: &Arc<Self>,
        acct: Account,
        mail: crate::smtp::OutgoingMail,
        sent_folder: Option<String>,
        timeout: Duration,
        tx: mpsc::UnboundedSender<EngineEvent>,
    ) {
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let pw = match engine.resolve_credential(&acct, timeout).await {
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
            match crate::smtp::send_mail_with_raw(&acct, &pw, &mail, timeout).await {
                Ok((_, raw_mime)) => {
                    if acct.append_sent {
                        if let Err(e) = ops::append_to_sent(Some(&engine.pool), &acct, &pw, sent_folder.as_deref(), &raw_mime, timeout).await {
                            tracing::warn!(account = %acct.id, err = %e, "已发送邮件写入已发送箱（APPEND）失败");
                        }
                    }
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

    /// 为单个账号启动同连接复用 IMAP IDLE 实时推送监听（唤醒后原地拉信并落库，省去重新握手）
    pub fn spawn_idle_watcher_for(
        self: &Arc<Self>,
        acct: Account,
        inbox_limit: u32,
        conn_timeout: Duration,
        tx: mpsc::UnboundedSender<EngineEvent>,
    ) -> tokio::task::JoinHandle<()> {
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            let mut retry_delay = Duration::from_secs(10);
            loop {
                let pw = match engine.resolve_credential(&acct, conn_timeout).await {
                    Ok(pw) => pw,
                    Err(e) => {
                        tracing::warn!(account = %acct.id, err = %e, retry_secs = retry_delay.as_secs(), "IDLE 解析凭据失败，稍后重试");
                        let _ = tx.send(EngineEvent::IdleStatusChanged {
                            account: acct.id.clone(),
                            status: IdleStatus::Inactive,
                        });
                        tokio::time::sleep(retry_delay).await;
                        retry_delay = (retry_delay * 2).min(Duration::from_secs(300));
                        continue;
                    }
                };
                let cached_inbox = if let Some(db) = engine.cache.clone() {
                    let aid = acct.id.clone();
                    tokio::task::spawn_blocking(move || db.load_sync_states(&aid).ok().and_then(|mut m| m.remove("INBOX")))
                        .await
                        .ok()
                        .flatten()
                } else {
                    None
                };

                let tx_active = tx.clone();
                let acct_id_active = acct.id.clone();
                let tx_fetch = tx.clone();
                let acct_id_fetch = acct.id.clone();
                let eng_fetch = Arc::clone(&engine);

                let res = run_idle_session_loop(
                    &acct,
                    &pw,
                    conn_timeout,
                    Duration::from_secs(300),
                    inbox_limit,
                    cached_inbox,
                    move || {
                        let _ = tx_active.send(EngineEvent::IdleStatusChanged {
                            account: acct_id_active.clone(),
                            status: IdleStatus::Active,
                        });
                    },
                    move |batch| {
                        if tx_fetch.is_closed() {
                            return false;
                        }
                        let eng = Arc::clone(&eng_fetch);
                        let tx_ev = tx_fetch.clone();
                        let aid = acct_id_fetch.clone();
                        // 先确认落盘成功再剥离大字段并推送给 UI，避免写库竞态与整份 clone
                        tokio::spawn(async move {
                            let mut cursors = HashMap::new();
                            let mut max_uids = HashMap::new();
                            if batch.cursor.max_uid > 0 {
                                max_uids.insert("INBOX".to_string(), batch.cursor.max_uid);
                            }
                            cursors.insert("INBOX".to_string(), batch.cursor);
                            let mails = eng
                                .persist_fetch_async(&aid, batch.mails, cursors.clone(), vec![], batch.flag_updates.clone())
                                .await;
                            let _ = tx_ev.send(EngineEvent::MailsArrived {
                                account: aid,
                                mails,
                                max_uids,
                                cursors,
                                folders: vec![],
                                flag_updates: batch.flag_updates,
                                merge_mode: true,
                            });
                        });
                        true
                    },
                )
                .await;

                match res {
                    Ok(IdleLoopExit::Unsupported) => {
                        let _ = tx.send(EngineEvent::IdleStatusChanged {
                            account: acct.id.clone(),
                            status: IdleStatus::Unsupported,
                        });
                        break;
                    }
                    Ok(IdleLoopExit::Stopped) => break,
                    Err(e) => {
                        tracing::warn!(account = %acct.id, err = %e, retry_secs = retry_delay.as_secs(), "IDLE 连接断开，稍后重连");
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
        summary.mails.sort_by_key(|a| std::cmp::Reverse(a.date));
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
                let res = match engine.resolve_credential(&acct, timeout).await {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mail::parse::parse_raw;

    fn mk_engine(cache: Option<Arc<CacheDb>>) -> Engine {
        Engine::with_cache(4, 2, Arc::new(Resolver::new(PathBuf::new())), cache)
    }

    #[test]
    fn backoff_escalates_and_resets() {
        let eng = mk_engine(None);
        assert!(eng.should_skip_backoff("qq").is_none());

        assert_eq!(Engine::backoff_duration(0), Duration::from_secs(0));
        assert_eq!(Engine::backoff_duration(1), Duration::from_secs(30));
        assert_eq!(Engine::backoff_duration(2), Duration::from_secs(120));
        assert_eq!(Engine::backoff_duration(3), Duration::from_secs(600));
        assert_eq!(Engine::backoff_duration(10), Duration::from_secs(600));

        let _ = eng.record_failure("qq");
        assert!(eng.should_skip_backoff("qq").is_some());
        assert!(eng.should_skip_backoff("gmail").is_none());

        eng.reset_backoff("qq");
        assert!(eng.should_skip_backoff("qq").is_none());

        let _ = eng.record_failure("a");
        let _ = eng.record_failure("b");
        eng.reset_all_backoff();
        assert!(eng.should_skip_backoff("a").is_none());
        assert!(eng.should_skip_backoff("b").is_none());
    }

    #[test]
    fn folders_ttl_tracks_freshness_per_account() {
        let eng = mk_engine(None);
        assert!(!eng.folders_are_fresh("qq"));
        eng.mark_folders_refreshed("qq");
        assert!(eng.folders_are_fresh("qq"));
        assert!(!eng.folders_are_fresh("gmail"));

        eng.folders_refreshed_at
            .lock()
            .unwrap()
            .insert("qq".into(), Instant::now() - FOLDERS_TTL - Duration::from_secs(1));
        assert!(!eng.folders_are_fresh("qq"));
    }

    #[tokio::test]
    async fn persist_fetch_strips_large_fields_only_on_success() {
        let path = std::env::temp_dir().join(format!("mcode-engine-persist-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Arc::new(CacheDb::open(&path).unwrap());
        let eng = mk_engine(Some(Arc::clone(&db)));

        let eml = b"From: a@x.com\r\nTo: u@x.com\r\nSubject: hi\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<b>hello</b>";
        let m = parse_raw("qq", FolderKind::Inbox, "INBOX", 7, 1, true, false, None, eml);
        assert!(m.raw_html.is_some() && !m.raw_headers.is_empty());

        let mut cursors = HashMap::new();
        cursors.insert("INBOX".into(), FolderCursor { uidvalidity: 1, exists: 1, min_seq: 1, max_uid: 7 });

        let out = eng.persist_fetch_async("qq", vec![m], cursors, vec![], vec![]).await;
        assert_eq!(out.len(), 1);
        assert!(out[0].raw_html.is_none(), "写库成功后应从内存剥离 raw_html");
        assert!(out[0].raw_headers.is_empty(), "写库成功后应从内存剥离 raw_headers");
        assert!(db.load_raw_html("qq", "INBOX", 7).unwrap().is_some());
        assert_eq!(db.load_sync_states("qq").unwrap().get("INBOX").map(|s| s.max_uid), Some(7));

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }
}
