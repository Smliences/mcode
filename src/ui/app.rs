//! TUI 状态与事件驱动主循环：SQLite 秒开、IDLE 推送、全文件夹、写操作、附件保存、服务端搜索、草稿箱。

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Local;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::backend::CrosstermBackend;
use ratatui::widgets::ListState;
use ratatui::Terminal;
use tokio::sync::mpsc;

use crate::account::{all_groups, Account};
use crate::cli::FilterArgs;
use crate::config::Config;
use crate::engine::{Engine, EngineEvent, IdleStatus};
use crate::imap::sync::{FetchOptions, FolderCursor};
use crate::mail::{FolderInfo, FolderKind, Mail};
use crate::modes::list::Query;
use crate::smtp::OutgoingMail;
use crate::store::SavedDraft;
use crate::sys;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Sidebar,
    List,
    Preview,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountStatus {
    Idle,
    Syncing,
    Ok { elapsed_ms: u128, count: usize },
    Err { short: String, detail: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SidebarItem {
    All,
    Group(String),
    Account { id: String, group: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderView {
    /// 默认视图：INBOX + 垃圾箱
    DefaultInboxSpam,
    /// 按标准类别查看（全部账号的已发送/草稿箱/废纸篓/归档等）
    Kind(FolderKind),
    /// 单个账号的指定文件夹
    Specific { account: String, folder: FolderInfo },
}

impl FolderView {
    pub fn label(&self) -> String {
        match self {
            FolderView::DefaultInboxSpam => "收件箱".into(),
            FolderView::Kind(k) => k.label().to_string(),
            FolderView::Specific { account, folder } => format!("{account}/{}", folder.display_name),
        }
    }

    pub fn matches_mail(&self, m: &Mail) -> bool {
        match self {
            FolderView::DefaultInboxSpam => matches!(m.folder, FolderKind::Inbox | FolderKind::Spam),
            FolderView::Kind(k) => &m.folder == k,
            FolderView::Specific { account, folder } => m.account == *account && m.folder_raw == folder.raw_name,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ConfirmSend {
    pub account_idx: usize,
    pub mail: OutgoingMail,
    pub draft_id: Option<i64>,
}

#[derive(Debug, Clone)]
pub enum ConfirmAction {
    Delete { account: String, folder_raw: String, uid: u32, subject: String },
    MarkAllRead { items: Vec<(String, String, u32)> },
}

#[derive(Debug, Clone)]
pub struct FolderChoice {
    pub label: String,
    pub view: FolderView,
}

pub struct App {
    pub cfg: Config,
    pub accounts: Vec<Account>,
    pub groups: Vec<String>,
    pub collapsed_groups: HashSet<String>,
    pub sidebar_items: Vec<SidebarItem>,
    pub sidebar_idx: usize,
    pub sidebar_state: ListState,
    pub show_sidebar: bool,
    pub focus: Focus,

    pub mails_by_account: HashMap<String, Vec<Mail>>,
    pub max_uids: HashMap<String, HashMap<String, u32>>,
    pub cursors: HashMap<String, HashMap<String, FolderCursor>>,
    pub folders_by_account: HashMap<String, Vec<FolderInfo>>,
    pub statuses: HashMap<String, AccountStatus>,
    pub idle_states: HashMap<String, IdleStatus>,
    synced_once: HashSet<String>,
    idle_started: HashSet<String>,
    idle_handles: Vec<tokio::task::JoinHandle<()>>,

    /// 缓存排序筛选后的可见邮件索引 (account_id, index_in_vec)
    visible_cache: Vec<(String, usize)>,
    visible_dirty: bool,

    pub active_filter: SidebarItem,
    pub folder_view: FolderView,
    pub unread_only: bool,
    pub code_only: bool,
    pub search_input: String,
    pub searching: bool,
    pub cli_filter: FilterArgs,

    pub list_idx: usize,
    pub list_state: ListState,
    pub preview_scroll: u16,
    pub preview_max_scroll: u16,
    pub preview_zoom: bool,
    pub show_raw_headers: bool,
    pub show_help: bool,
    pub code_candidate_idx: usize,

    pub write_enabled: bool,
    pub showing_cached: bool,
    pub loading_more_pending: usize,
    pub sending_pending: usize,
    pub op_pending: usize,
    pub searching_server: bool,

    pub confirm_send: Option<ConfirmSend>,
    pub confirm_action: Option<ConfirmAction>,
    pub folder_picker: Option<(Vec<FolderChoice>, usize)>,
    pub drafts_picker: Option<(Vec<SavedDraft>, usize)>,
    pub pending_editor: Option<(usize, OutgoingMail, Option<i64>)>,
    pub spinner_frame: usize,

    pub watching: bool,
    pub watch_last_poll: Instant,
    pub last_sync_elapsed: Option<Duration>,
    pub sync_started_at: Option<Instant>,
    pub last_auto_refresh: Instant,
    pub fetch_num: Option<u32>,
    pub conn_timeout: Duration,

    pub toast: Option<(String, Instant)>,
    pub temp_files: Vec<PathBuf>,

    engine: Arc<Engine>,
    ev_tx: mpsc::UnboundedSender<EngineEvent>,
    ev_rx: mpsc::UnboundedReceiver<EngineEvent>,
}

impl App {
    pub fn new(
        cfg: Config,
        accounts: Vec<Account>,
        engine: Arc<Engine>,
        cli_filter: FilterArgs,
        fetch_num: Option<u32>,
        conn_timeout: Duration,
    ) -> Self {
        let groups = all_groups(&accounts);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let mut statuses = HashMap::new();
        let mut mails_by_account = HashMap::new();
        let mut max_uids: HashMap<String, HashMap<String, u32>> = HashMap::new();
        let mut cursors: HashMap<String, HashMap<String, FolderCursor>> = HashMap::new();
        let mut folders_by_account = HashMap::new();
        let mut loaded_any = false;

        for a in &accounts {
            statuses.insert(a.id.clone(), AccountStatus::Idle);
            if let Some(db) = engine.cache() {
                if let Ok(ms) = db.load_mails(&a.id, None, 100) {
                    if !ms.is_empty() {
                        loaded_any = true;
                        mails_by_account.insert(a.id.clone(), ms);
                    }
                }
                if let Ok(fs) = db.load_folders(&a.id) {
                    if !fs.is_empty() {
                        folders_by_account.insert(a.id.clone(), fs);
                    }
                }
                if let Ok(sts) = db.load_sync_states(&a.id) {
                    let mut c_map = HashMap::new();
                    let mut u_map = HashMap::new();
                    for (f, st) in sts {
                        if st.max_uid > 0 {
                            u_map.insert(f.clone(), st.max_uid);
                        }
                        c_map.insert(
                            f,
                            FolderCursor {
                                uidvalidity: st.uidvalidity,
                                exists: st.exists_count,
                                min_seq: st.min_seq,
                                max_uid: st.max_uid,
                            },
                        );
                    }
                    if !u_map.is_empty() {
                        max_uids.insert(a.id.clone(), u_map);
                    }
                    if !c_map.is_empty() {
                        cursors.insert(a.id.clone(), c_map);
                    }
                }
            }
        }

        let write_enabled = cfg.allow_write;
        let mut app = App {
            cfg,
            accounts,
            groups,
            collapsed_groups: HashSet::new(),
            sidebar_items: vec![],
            sidebar_idx: 0,
            sidebar_state: ListState::default(),
            show_sidebar: true,
            focus: Focus::List,
            mails_by_account,
            max_uids,
            cursors,
            folders_by_account,
            statuses,
            idle_states: HashMap::new(),
            synced_once: HashSet::new(),
            idle_started: HashSet::new(),
            idle_handles: vec![],
            visible_cache: vec![],
            visible_dirty: true,
            active_filter: SidebarItem::All,
            folder_view: FolderView::DefaultInboxSpam,
            unread_only: false,
            code_only: false,
            search_input: String::new(),
            searching: false,
            cli_filter,
            list_idx: 0,
            list_state: ListState::default(),
            preview_scroll: 0,
            preview_max_scroll: 0,
            preview_zoom: false,
            show_raw_headers: false,
            show_help: false,
            code_candidate_idx: 0,
            write_enabled,
            showing_cached: loaded_any,
            loading_more_pending: 0,
            sending_pending: 0,
            op_pending: 0,
            searching_server: false,
            confirm_send: None,
            confirm_action: None,
            folder_picker: None,
            drafts_picker: None,
            pending_editor: None,
            spinner_frame: 0,
            watching: false,
            watch_last_poll: Instant::now(),
            last_sync_elapsed: None,
            sync_started_at: None,
            last_auto_refresh: Instant::now(),
            fetch_num,
            conn_timeout,
            toast: None,
            temp_files: vec![],
            engine,
            ev_tx,
            ev_rx,
        };
        app.rebuild_sidebar();
        app
    }

    pub fn mark_visible_dirty(&mut self) {
        self.visible_dirty = true;
    }

    pub fn ensure_visible_fresh(&mut self) {
        if !self.visible_dirty {
            return;
        }
        let q = Query::parse(&self.search_input);
        let mut rows: Vec<(String, usize, chrono::DateTime<Local>)> = Vec::new();
        for a in &self.accounts {
            if !self.account_in_active_filter(a) {
                continue;
            }
            if let Some(ms) = self.mails_by_account.get(&a.id) {
                for (i, m) in ms.iter().enumerate() {
                    if !self.folder_view.matches_mail(m) {
                        continue;
                    }
                    if self.unread_only && !m.unread {
                        continue;
                    }
                    if self.code_only && m.top_code().is_none() {
                        continue;
                    }
                    if !m.matches_filter(
                        self.cli_filter.from.as_deref(),
                        self.cli_filter.to.as_deref(),
                        self.cli_filter.subject.as_deref(),
                    ) {
                        continue;
                    }
                    if !q.is_empty() && !q.matches(m) {
                        continue;
                    }
                    rows.push((a.id.clone(), i, m.date));
                }
            }
        }
        rows.sort_by(|a, b| b.2.cmp(&a.2));
        self.visible_cache = rows.into_iter().map(|(id, i, _)| (id, i)).collect();
        self.visible_dirty = false;

        let len = self.visible_cache.len();
        if len == 0 {
            self.list_idx = 0;
            self.list_state.select(None);
        } else {
            if self.list_idx >= len {
                self.list_idx = len - 1;
            }
            self.list_state.select(Some(self.list_idx));
        }
    }

    pub fn account_in_active_filter(&self, a: &Account) -> bool {
        match &self.active_filter {
            SidebarItem::All => true,
            SidebarItem::Group(g) => a.groups.contains(g),
            SidebarItem::Account { id, .. } => a.id == *id,
        }
    }

    pub fn visible_len(&self) -> usize {
        self.visible_cache.len()
    }

    pub fn visible_mail_at(&self, idx: usize) -> Option<&Mail> {
        let (id, i) = self.visible_cache.get(idx)?;
        self.mails_by_account.get(id)?.get(*i)
    }

    pub fn selected_mail(&self) -> Option<&Mail> {
        if self.visible_cache.is_empty() {
            return None;
        }
        let idx = self.list_idx.min(self.visible_cache.len() - 1);
        self.visible_mail_at(idx)
    }

    fn selected_mail_mut(&mut self) -> Option<&mut Mail> {
        if self.visible_cache.is_empty() {
            return None;
        }
        let idx = self.list_idx.min(self.visible_cache.len() - 1);
        let (id, i) = self.visible_cache.get(idx)?.clone();
        self.mails_by_account.get_mut(&id)?.get_mut(i)
    }

    pub fn more_available_accounts(&self) -> usize {
        self.accounts
            .iter()
            .filter(|a| self.account_in_active_filter(a))
            .filter(|a| {
                self.cursors
                    .get(&a.id)
                    .and_then(|m| m.get("INBOX"))
                    .map(|c| c.has_more())
                    .unwrap_or(false)
            })
            .count()
    }

    pub fn rebuild_sidebar(&mut self) {
        let mut items = vec![SidebarItem::All];
        let mut placed: HashSet<String> = HashSet::new();

        for g in &self.groups {
            items.push(SidebarItem::Group(g.clone()));
            if !self.collapsed_groups.contains(g) {
                for a in &self.accounts {
                    if a.groups.contains(g) {
                        items.push(SidebarItem::Account { id: a.id.clone(), group: Some(g.clone()) });
                        placed.insert(a.id.clone());
                    }
                }
            } else {
                for a in &self.accounts {
                    if a.groups.contains(g) {
                        placed.insert(a.id.clone());
                    }
                }
            }
        }
        for a in &self.accounts {
            if !placed.contains(&a.id) {
                items.push(SidebarItem::Account { id: a.id.clone(), group: None });
            }
        }
        self.sidebar_items = items;
        if self.sidebar_idx >= self.sidebar_items.len() {
            self.sidebar_idx = self.sidebar_items.len().saturating_sub(1);
        }
        self.sidebar_state.select(Some(self.sidebar_idx));
    }

    pub fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now() + Duration::from_millis(2800)));
    }

    pub fn current_toast(&self) -> Option<&str> {
        self.toast.as_ref().and_then(|(m, until)| if Instant::now() < *until { Some(m.as_str()) } else { None })
    }

    pub fn spinner_char(&self) -> &'static str {
        const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        FRAMES[self.spinner_frame % FRAMES.len()]
    }

    /// `force = true` 时跳过缓存增量、强制全量刷新全部账号并清空退避
    pub fn trigger_sync(&mut self, force: bool) {
        if force {
            self.engine.reset_all_backoff();
        }
        self.sync_started_at = Some(Instant::now());
        self.last_auto_refresh = Instant::now();
        let accounts = self.accounts.clone();
        let opts = FetchOptions {
            inbox_limit: self.fetch_num.unwrap_or(self.cfg.fetch_per_folder),
            junk_limit: self.cfg.fetch_junk,
            timeout: self.conn_timeout,
            ..Default::default()
        };
        let engine = Arc::clone(&self.engine);
        let tx = self.ev_tx.clone();
        tokio::spawn(async move {
            engine.sync_accounts(&accounts, &opts, None, !force, !force, tx).await;
        });
    }

    /// IDLE 推送触发单个账号增量同步
    fn trigger_single_account_sync(&mut self, acct_id: &str) {
        let Some(acct) = self.accounts.iter().find(|a| a.id == acct_id).cloned() else { return };
        let opts = FetchOptions {
            inbox_limit: self.fetch_num.unwrap_or(self.cfg.fetch_per_folder),
            junk_limit: 0,
            timeout: self.conn_timeout,
            ..Default::default()
        };
        let engine = Arc::clone(&self.engine);
        let tx = self.ev_tx.clone();
        tokio::spawn(async move {
            engine.sync_accounts(&[acct], &opts, None, false, true, tx).await;
        });
    }

    pub fn trigger_load_more(&mut self) {
        if self.loading_more_pending > 0 {
            return;
        }
        let mut target_accounts = Vec::new();
        let mut before_by_account: HashMap<String, HashMap<String, u32>> = HashMap::new();

        for a in &self.accounts {
            if !self.account_in_active_filter(a) {
                continue;
            }
            if let Some(c) = self.cursors.get(&a.id).and_then(|m| m.get("INBOX")) {
                if c.has_more() {
                    let mut fm = HashMap::new();
                    fm.insert("INBOX".to_string(), c.min_seq);
                    before_by_account.insert(a.id.clone(), fm);
                    target_accounts.push(a.clone());
                }
            }
        }

        if target_accounts.is_empty() {
            self.set_toast("已经是全部邮件，没有更早的了");
            return;
        }

        self.loading_more_pending = target_accounts.len();
        let batch = self.fetch_num.unwrap_or(self.cfg.fetch_per_folder).max(10);
        self.set_toast(format!("正在加载 {} 个账号的更早邮件（每账号 +{batch} 封）...", target_accounts.len()));
        let engine = Arc::clone(&self.engine);
        let tx = self.ev_tx.clone();
        let timeout = self.conn_timeout;
        tokio::spawn(async move {
            engine.load_more_accounts(&target_accounts, batch, timeout, before_by_account, tx).await;
        });
    }

    fn trigger_watch_poll(&mut self) {
        self.watch_last_poll = Instant::now();
        let accounts = self.accounts.clone();
        let watermarks = self.max_uids.clone();
        let opts = FetchOptions {
            inbox_limit: 5,
            junk_limit: if self.cfg.fetch_junk > 0 { 3 } else { 0 },
            timeout: self.conn_timeout,
            ..Default::default()
        };
        let engine = Arc::clone(&self.engine);
        let tx = self.ev_tx.clone();
        tokio::spawn(async move {
            engine.sync_accounts(&accounts, &opts, Some(&watermarks), true, false, tx).await;
        });
    }

    pub fn unread_count_for(&self, account_id: &str) -> usize {
        self.mails_by_account
            .get(account_id)
            .map(|ms| ms.iter().filter(|m| m.unread && self.folder_view.matches_mail(m)).count())
            .unwrap_or(0)
    }

    pub fn unread_count_group(&self, group: &str) -> usize {
        self.accounts
            .iter()
            .filter(|a| a.groups.iter().any(|g| g == group))
            .map(|a| self.unread_count_for(&a.id))
            .sum()
    }

    pub fn summary_counts(&self) -> (usize, usize, usize) {
        let total = self.accounts.len();
        let ok = self.statuses.values().filter(|s| matches!(s, AccountStatus::Ok { .. })).count();
        let syncing = self.statuses.values().filter(|s| matches!(s, AccountStatus::Syncing)).count();
        (ok, total, syncing)
    }

    pub fn idle_active_count(&self) -> usize {
        self.idle_states.values().filter(|&&s| s == IdleStatus::Active).count()
    }

    fn ensure_idle_started(&mut self, account_id: &str) {
        if !self.cfg.idle || self.idle_started.contains(account_id) || self.idle_started.len() >= 8 {
            return;
        }
        let Some(acct) = self.accounts.iter().find(|a| a.id == account_id).cloned() else { return };
        self.idle_started.insert(account_id.to_string());
        let handle = self.engine.spawn_idle_watcher_for(acct, self.conn_timeout, self.ev_tx.clone());
        self.idle_handles.push(handle);
    }

    pub fn is_code_expired(&self, mail: &Mail) -> bool {
        let cutoff = Local::now() - chrono::Duration::minutes(self.cfg.code_max_age_mins);
        mail.date < cutoff
    }

    fn apply_engine_event(&mut self, ev: EngineEvent) {
        match ev {
            EngineEvent::SyncStarted(id) => {
                self.statuses.insert(id, AccountStatus::Syncing);
            }
            EngineEvent::MailsArrived { account, mails, max_uids, cursors, folders, flag_updates, merge_mode } => {
                if !folders.is_empty() {
                    self.folders_by_account.insert(account.clone(), folders);
                }

                let prev_uids = self.max_uids.get(&account).cloned().unwrap_or_default();
                let was_watching = self.watching && !prev_uids.is_empty();
                let notify_ready = self.synced_once.contains(&account);

                let entry = self.mails_by_account.entry(account.clone()).or_default();
                let mut new_code_mail: Option<Mail> = None;
                let mut newly_arrived: Vec<Mail> = Vec::new();

                if merge_mode || !entry.is_empty() {
                    for m in mails {
                        if let Some(pos) = entry.iter().position(|x| x.folder_raw == m.folder_raw && x.uid == m.uid) {
                            entry[pos] = m;
                        } else {
                            let is_newer = prev_uids
                                .get(&m.folder_raw)
                                .map(|&prev| m.uid > prev)
                                .unwrap_or(m.folder == FolderKind::Inbox && m.uid > 0);
                            if notify_ready && is_newer {
                                newly_arrived.push(m.clone());
                            }
                            if was_watching && new_code_mail.is_none() && m.top_code().is_some() {
                                new_code_mail = Some(m.clone());
                            }
                            entry.push(m);
                        }
                    }
                    // 应用服务端同步回来的 FLAGS 变化
                    for (fraw, uid, unread, flagged) in flag_updates {
                        if let Some(m) = entry.iter_mut().find(|x| x.folder_raw == fraw && x.uid == uid) {
                            m.unread = unread;
                            m.flagged = flagged;
                        }
                    }
                    entry.sort_by(|a, b| b.date.cmp(&a.date));
                } else {
                    *entry = mails;
                }
                self.mark_visible_dirty();

                if let Some(m) = new_code_mail {
                    if let Some(code) = m.top_code() {
                        let _ = sys::copy_clipboard(code);
                        sys::schedule_clipboard_clear(code.to_string(), self.cfg.clipboard_clear_secs);
                        sys::ring_bell();
                        if self.cfg.notify {
                            sys::notify_full(
                                &format!("mcode · {}", m.account),
                                Some(m.display_sender()),
                                &format!("新验证码：{code}（已复制）"),
                                Some("Glass"),
                            );
                        }
                        self.set_toast(format!("收到新码 {code}（{}）已复制", m.display_sender()));
                        self.watching = false;
                    }
                } else if !newly_arrived.is_empty() {
                    newly_arrived.sort_by(|a, b| b.date.cmp(&a.date));
                    let latest = &newly_arrived[0];
                    let sender = latest.display_sender();
                    let subj_short: String = latest.subject.chars().take(32).collect();
                    let code_hint = latest.top_code().map(|c| format!(" [{c}]")).unwrap_or_default();
                    let toast_msg = if newly_arrived.len() == 1 {
                        format!("新邮件 [{account}] {sender}：{subj_short}{code_hint}")
                    } else {
                        format!("收到 {} 封新邮件 · [{account}] {sender}：{subj_short}{code_hint}", newly_arrived.len())
                    };
                    self.set_toast(toast_msg);
                    if self.cfg.notify {
                        let (sub, body) = if newly_arrived.len() == 1 {
                            (sender.to_string(), format!("{subj_short}{code_hint}"))
                        } else {
                            (
                                format!("收到 {} 封新邮件", newly_arrived.len()),
                                format!("{sender}：{subj_short}{code_hint}"),
                            )
                        };
                        sys::notify_full(&format!("mcode · {account}"), Some(&sub), &body, Some("Glass"));
                    }
                }

                let cur_map = self.cursors.entry(account.clone()).or_default();
                for (f, c) in cursors {
                    cur_map
                        .entry(f)
                        .and_modify(|old| {
                            if old.uidvalidity == c.uidvalidity {
                                old.min_seq = old.min_seq.min(c.min_seq);
                                old.exists = c.exists;
                                old.max_uid = old.max_uid.max(c.max_uid);
                            } else {
                                *old = c;
                            }
                        })
                        .or_insert(c);
                }

                let u_map = self.max_uids.entry(account).or_default();
                for (f, u) in max_uids {
                    let cur = u_map.entry(f).or_insert(0);
                    if u > *cur {
                        *cur = u;
                    }
                }
            }
            EngineEvent::SyncDone { account, elapsed, count, append_older } => {
                if append_older {
                    self.loading_more_pending = self.loading_more_pending.saturating_sub(1);
                    if self.loading_more_pending == 0 {
                        self.set_toast("加载完成");
                    }
                } else {
                    self.showing_cached = false;
                    self.synced_once.insert(account.clone());
                    self.ensure_idle_started(&account);
                    self.statuses.insert(account, AccountStatus::Ok { elapsed_ms: elapsed.as_millis(), count });
                    if self.summary_counts().2 == 0 {
                        if let Some(st) = self.sync_started_at.take() {
                            self.last_sync_elapsed = Some(st.elapsed());
                        }
                    }
                }
            }
            EngineEvent::SyncFailed { account, error, append_older, .. } => {
                if append_older {
                    self.loading_more_pending = self.loading_more_pending.saturating_sub(1);
                    self.set_toast(format!("{account} 加载失败：{}", error.short));
                } else {
                    self.statuses.insert(account, AccountStatus::Err { short: error.short, detail: error.detail });
                    if self.summary_counts().2 == 0 {
                        if let Some(st) = self.sync_started_at.take() {
                            self.last_sync_elapsed = Some(st.elapsed());
                        }
                    }
                }
            }
            EngineEvent::SearchResults { account, mails } => {
                self.searching_server = false;
                let n = mails.len();
                let entry = self.mails_by_account.entry(account.clone()).or_default();
                for m in mails {
                    if !entry.iter().any(|x| x.folder_raw == m.folder_raw && x.uid == m.uid) {
                        entry.push(m);
                    }
                }
                entry.sort_by(|a, b| b.date.cmp(&a.date));
                self.mark_visible_dirty();
                if n > 0 {
                    self.set_toast(format!("服务端搜索：{account} 命中 {n} 封历史邮件"));
                }
            }
            EngineEvent::SearchFailed { account, error } => {
                self.searching_server = false;
                self.set_toast(format!("{account} 服务端搜索失败：{}", error.short));
            }
            EngineEvent::OpDone { account, message } => {
                self.op_pending = self.op_pending.saturating_sub(1);
                self.set_toast(format!("✓ {account}：{message}"));
            }
            EngineEvent::OpFailed { account, error } => {
                self.op_pending = self.op_pending.saturating_sub(1);
                self.set_toast(format!("✗ {account} 操作失败：{}", error.short));
            }
            EngineEvent::AttachmentsSaved { account, files } => {
                self.op_pending = self.op_pending.saturating_sub(1);
                if files.is_empty() {
                    self.set_toast(format!("{account}：这封邮件没有附件"));
                } else {
                    let dir = files[0].parent().map(|p| p.display().to_string()).unwrap_or_default();
                    self.set_toast(format!("✓ 已保存 {} 个附件到 {dir}", files.len()));
                }
            }
            EngineEvent::MailSent { account, to } => {
                self.sending_pending = self.sending_pending.saturating_sub(1);
                self.set_toast(format!("✓ 已发送（{account} → {to}）"));
            }
            EngineEvent::MailSendFailed { account, error } => {
                self.sending_pending = self.sending_pending.saturating_sub(1);
                self.set_toast(format!("✗ {account} 发送失败：{}", error.short));
            }
            EngineEvent::IdlePoke(account) => {
                self.trigger_single_account_sync(&account);
            }
            EngineEvent::IdleStatusChanged { account, status } => {
                self.idle_states.insert(account, status);
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release {
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return true;
        }

        if self.show_help {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q')) {
                self.show_help = false;
            }
            return false;
        }
        if self.confirm_send.is_some() {
            self.handle_confirm_send_key(key.code);
            return false;
        }
        if self.confirm_action.is_some() {
            self.handle_confirm_action_key(key.code);
            return false;
        }
        if self.folder_picker.is_some() {
            self.handle_folder_picker_key(key.code);
            return false;
        }
        if self.drafts_picker.is_some() {
            self.handle_drafts_picker_key(key.code);
            return false;
        }

        // Ctrl-s：任何时候只要有搜索词就触发服务端 IMAP SEARCH
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
            self.searching = false;
            self.trigger_server_search();
            return false;
        }

        if self.searching {
            match key.code {
                KeyCode::Esc => {
                    self.searching = false;
                    self.search_input.clear();
                    self.list_idx = 0;
                    self.mark_visible_dirty();
                }
                KeyCode::Enter => {
                    self.searching = false;
                    self.list_idx = 0;
                    self.pull_fts_matches();
                    self.mark_visible_dirty();
                }
                KeyCode::Backspace => {
                    self.search_input.pop();
                    self.list_idx = 0;
                    self.mark_visible_dirty();
                }
                KeyCode::Char(c) => {
                    self.search_input.push(c);
                    self.list_idx = 0;
                    self.mark_visible_dirty();
                }
                _ => {}
            }
            return false;
        }

        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('d') => {
                    self.scroll_preview_by(10);
                    return false;
                }
                KeyCode::Char('u') => {
                    self.preview_scroll = self.preview_scroll.saturating_sub(10);
                    return false;
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Char('q') => return true,
            KeyCode::Esc => {
                if self.preview_zoom {
                    self.preview_zoom = false;
                } else if self.focus == Focus::Preview {
                    self.focus = Focus::List;
                } else if !self.search_input.is_empty() {
                    self.search_input.clear();
                    self.list_idx = 0;
                    self.mark_visible_dirty();
                } else if self.folder_view != FolderView::DefaultInboxSpam {
                    self.folder_view = FolderView::DefaultInboxSpam;
                    self.list_idx = 0;
                    self.mark_visible_dirty();
                    self.set_toast("已返回收件箱");
                } else if self.watching {
                    self.watching = false;
                    self.set_toast("已停止等待新码");
                } else {
                    return true;
                }
            }
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Char('\\') => {
                self.show_sidebar = !self.show_sidebar;
                if !self.show_sidebar && self.focus == Focus::Sidebar {
                    self.focus = Focus::List;
                }
            }
            KeyCode::Char('z') => {
                if self.selected_mail().is_some() {
                    self.preview_zoom = !self.preview_zoom;
                    self.focus = if self.preview_zoom { Focus::Preview } else { Focus::List };
                }
            }
            KeyCode::Char('/') => {
                self.preview_zoom = false;
                self.searching = true;
                self.focus = Focus::List;
            }
            KeyCode::Char('h') | KeyCode::Left => match self.focus {
                Focus::Preview => {
                    self.preview_zoom = false;
                    self.focus = Focus::List;
                }
                Focus::List if self.show_sidebar => {
                    self.focus = Focus::Sidebar;
                }
                _ => {}
            },
            KeyCode::Char('l') | KeyCode::Right => match self.focus {
                Focus::Sidebar => {
                    self.apply_sidebar_selection(true);
                }
                Focus::List => {
                    if self.selected_mail().is_some() {
                        self.focus = Focus::Preview;
                    }
                }
                Focus::Preview => {}
            },
            KeyCode::Char('+') | KeyCode::Char('=') => self.trigger_load_more(),
            KeyCode::Char('r') => {
                self.set_toast("正在增量刷新...");
                self.trigger_sync(false);
            }
            KeyCode::Char('R') => {
                self.set_toast("强制全量刷新...");
                self.trigger_sync(true);
            }
            KeyCode::Char('w') => {
                self.watching = !self.watching;
                if self.watching {
                    self.watch_last_poll = Instant::now();
                    self.set_toast(format!("等待新码中（每 {}s 轮询，再按 w 或 Esc 取消）", self.cfg.poll_secs));
                } else {
                    self.set_toast("已停止等待新码");
                }
            }
            KeyCode::Char('W') => {
                self.write_enabled = !self.write_enabled;
                self.set_toast(if self.write_enabled {
                    "已开启写操作（t 标已读、* 标星、d 删除、A 归档、I 移回收件箱）"
                } else {
                    "已关闭写操作（只读保护）"
                });
            }
            KeyCode::Char('u') => {
                self.unread_only = !self.unread_only;
                self.list_idx = 0;
                self.mark_visible_dirty();
                self.set_toast(if self.unread_only { "筛选：仅未读" } else { "筛选：全部" });
            }
            KeyCode::Char('C') => {
                self.code_only = !self.code_only;
                self.list_idx = 0;
                self.mark_visible_dirty();
                self.set_toast(if self.code_only { "筛选：仅含验证码" } else { "筛选：全部" });
            }
            KeyCode::Char('s') => {
                self.show_raw_headers = !self.show_raw_headers;
                self.preview_scroll = 0;
            }
            KeyCode::Char('F') => self.open_folder_picker(),
            KeyCode::Char('D') => self.open_drafts_picker(),
            KeyCode::Char('S') => self.trigger_save_attachments(),
            KeyCode::Char('t') => self.op_toggle_seen(),
            KeyCode::Char('*') => self.op_toggle_flagged(),
            KeyCode::Char('d') => self.op_prompt_delete(),
            KeyCode::Char('A') => self.op_archive(),
            KeyCode::Char('I') => self.op_move_to_inbox(),
            KeyCode::Char('M') => self.op_prompt_mark_all_read(),
            KeyCode::Char('v') => self.copy_verify_link(),
            KeyCode::Char('V') => self.open_verify_link(),
            KeyCode::Char('y') => self.copy_body(),
            KeyCode::Char('o') => self.open_html(),
            KeyCode::Char('m') => self.start_compose(),
            KeyCode::Char('a') => self.start_reply(),
            KeyCode::Char('f') => self.start_forward(),
            KeyCode::Char('0') if self.focus != Focus::Preview => {
                self.active_filter = SidebarItem::All;
                self.list_idx = 0;
                self.preview_scroll = 0;
                self.mark_visible_dirty();
                self.set_toast("显示全部账号");
            }
            KeyCode::Char(d @ '1'..='9') => {
                let idx = (d as u8 - b'1') as usize;
                if self.focus == Focus::Preview {
                    let url = self.selected_mail().and_then(|m| m.links.get(idx).map(|l| l.url.clone()));
                    match url {
                        Some(u) => {
                            if sys::open_url(&u).is_ok() {
                                self.set_toast(format!("已打开链接 [{}]", idx + 1));
                            }
                        }
                        None => self.set_toast(format!("没有链接 [{}]", idx + 1)),
                    }
                } else if let Some(g) = self.groups.get(idx).cloned() {
                    self.active_filter = SidebarItem::Group(g.clone());
                    self.list_idx = 0;
                    self.preview_scroll = 0;
                    self.mark_visible_dirty();
                    self.set_toast(format!("分组：{g}"));
                } else if let Some(id) = self.accounts.get(idx).map(|a| a.id.clone()) {
                    self.active_filter = SidebarItem::Account { id: id.clone(), group: None };
                    self.list_idx = 0;
                    self.preview_scroll = 0;
                    self.mark_visible_dirty();
                    self.set_toast(format!("账号：{id}"));
                }
            }
            KeyCode::PageDown => self.scroll_preview_by(12),
            KeyCode::PageUp => self.preview_scroll = self.preview_scroll.saturating_sub(12),
            _ => match self.focus {
                Focus::Sidebar => self.handle_sidebar_key(key.code),
                Focus::List => self.handle_list_key(key.code),
                Focus::Preview => self.handle_preview_key(key.code),
            },
        }
        false
    }

    // ─── SQLite FTS5 & 服务端搜索 ────────────────────────────────────────────
    fn pull_fts_matches(&mut self) {
        let Some(db) = self.engine.cache() else { return };
        if self.search_input.trim().is_empty() {
            return;
        }
        let ids: Vec<String> = self.accounts.iter().filter(|a| self.account_in_active_filter(a)).map(|a| a.id.clone()).collect();
        if let Ok(hits) = db.search_fts(&ids, &self.search_input, 100) {
            for m in hits {
                let entry = self.mails_by_account.entry(m.account.clone()).or_default();
                if !entry.iter().any(|x| x.folder_raw == m.folder_raw && x.uid == m.uid) {
                    entry.push(m);
                }
            }
        }
    }

    fn trigger_server_search(&mut self) {
        let q = Query::parse(&self.search_input);
        let Some(imap_q) = crate::store::query::to_imap_search(&q) else {
            self.set_toast("先按 / 输入搜索词，再按 Ctrl-s 搜服务器历史邮件");
            return;
        };
        let target: Vec<Account> = self.accounts.iter().filter(|a| self.account_in_active_filter(a)).cloned().collect();
        if target.is_empty() {
            return;
        }
        self.searching_server = true;
        self.set_toast(format!("正在服务器搜索（{} 个账号）...", target.len()));
        self.engine.server_search_async(target, imap_q, 25, self.conn_timeout, self.ev_tx.clone());
    }

    // ─── 文件夹选择器 ────────────────────────────────────────────────────────
    fn open_folder_picker(&mut self) {
        let mut choices = vec![
            FolderChoice { label: "收件箱 + 垃圾箱（默认）".into(), view: FolderView::DefaultInboxSpam },
            FolderChoice { label: "仅收件箱 (INBOX)".into(), view: FolderView::Kind(FolderKind::Inbox) },
            FolderChoice { label: "已发送 (Sent)".into(), view: FolderView::Kind(FolderKind::Sent) },
            FolderChoice { label: "草稿箱 (Drafts)".into(), view: FolderView::Kind(FolderKind::Drafts) },
            FolderChoice { label: "垃圾箱 (Spam)".into(), view: FolderView::Kind(FolderKind::Spam) },
            FolderChoice { label: "废纸篓 (Trash)".into(), view: FolderView::Kind(FolderKind::Trash) },
            FolderChoice { label: "归档 / 全部邮件 (Archive)".into(), view: FolderView::Kind(FolderKind::Archive) },
        ];

        // 如果当前选中了单个账号或某封邮件，顺便列出该账号的自定义文件夹
        let focus_acct = match &self.active_filter {
            SidebarItem::Account { id, .. } => Some(id.clone()),
            _ => self.selected_mail().map(|m| m.account.clone()),
        };
        if let Some(aid) = focus_acct {
            if let Some(fs) = self.folders_by_account.get(&aid) {
                for f in fs {
                    if matches!(f.kind, FolderKind::Other(_)) {
                        choices.push(FolderChoice {
                            label: format!("{aid} / {}", f.display_name),
                            view: FolderView::Specific { account: aid.clone(), folder: f.clone() },
                        });
                    }
                }
            }
        }
        self.folder_picker = Some((choices, 0));
    }

    fn handle_folder_picker_key(&mut self, code: KeyCode) {
        let Some((choices, idx)) = &mut self.folder_picker else { return };
        let len = choices.len();
        match code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.folder_picker = None;
            }
            KeyCode::Char('j') | KeyCode::Down => {
                *idx = (*idx + 1).min(len.saturating_sub(1));
            }
            KeyCode::Char('k') | KeyCode::Up => {
                *idx = idx.saturating_sub(1);
            }
            KeyCode::Enter => {
                let picked = choices[*idx].clone();
                self.folder_picker = None;
                self.switch_folder_view(picked.view);
            }
            _ => {}
        }
    }

    fn switch_folder_view(&mut self, view: FolderView) {
        self.folder_view = view.clone();
        self.list_idx = 0;
        self.preview_scroll = 0;
        self.mark_visible_dirty();

        let limit = self.fetch_num.unwrap_or(self.cfg.fetch_per_folder);
        match view {
            FolderView::DefaultInboxSpam | FolderView::Kind(FolderKind::Inbox) | FolderView::Kind(FolderKind::Spam) => {
                self.set_toast(format!("已切换到：{}", self.folder_view.label()));
            }
            FolderView::Kind(kind) => {
                let mut launched = 0usize;
                let targets: Vec<Account> = self.accounts.iter().filter(|a| self.account_in_active_filter(a)).cloned().collect();
                for acct in targets {
                    if let Some(f) = self.folders_by_account.get(&acct.id).and_then(|fs| fs.iter().find(|x| x.kind == kind)).cloned() {
                        // 先加载 SQLite 缓存
                        if let Some(db) = self.engine.cache() {
                            if let Ok(ms) = db.load_mails(&acct.id, Some(&f.raw_name), 60) {
                                let entry = self.mails_by_account.entry(acct.id.clone()).or_default();
                                for m in ms {
                                    if !entry.iter().any(|x| x.folder_raw == m.folder_raw && x.uid == m.uid) {
                                        entry.push(m);
                                    }
                                }
                            }
                        }
                        self.loading_more_pending += 1;
                        self.engine.fetch_folder_async(acct, f.raw_name, f.kind, limit, self.conn_timeout, self.ev_tx.clone());
                        launched += 1;
                    }
                }
                self.mark_visible_dirty();
                if launched > 0 {
                    self.set_toast(format!("正在拉取 {}（{launched} 个账号）...", kind.label()));
                } else {
                    self.set_toast(format!("未发现 {} 文件夹（可按 R 重新扫描）", kind.label()));
                }
            }
            FolderView::Specific { account, folder } => {
                if let Some(acct) = self.accounts.iter().find(|a| a.id == account).cloned() {
                    if let Some(db) = self.engine.cache() {
                        if let Ok(ms) = db.load_mails(&acct.id, Some(&folder.raw_name), 60) {
                            let entry = self.mails_by_account.entry(acct.id.clone()).or_default();
                            for m in ms {
                                if !entry.iter().any(|x| x.folder_raw == m.folder_raw && x.uid == m.uid) {
                                    entry.push(m);
                                }
                            }
                        }
                    }
                    self.mark_visible_dirty();
                    self.loading_more_pending += 1;
                    self.set_toast(format!("正在拉取 {} / {}...", acct.id, folder.display_name));
                    self.engine.fetch_folder_async(acct, folder.raw_name, folder.kind, limit, self.conn_timeout, self.ev_tx.clone());
                }
            }
        }
    }

    // ─── 本地草稿箱 ──────────────────────────────────────────────────────────
    fn open_drafts_picker(&mut self) {
        let Some(db) = self.engine.cache() else {
            self.set_toast("缓存未开启，无法使用本地草稿箱（需 cache = true）");
            return;
        };
        match db.list_drafts() {
            Ok(list) if list.is_empty() => self.set_toast("本地草稿箱为空（写信确认页按 p 可暂存草稿）"),
            Ok(list) => self.drafts_picker = Some((list, 0)),
            Err(e) => self.set_toast(format!("读取草稿箱失败：{e}")),
        }
    }

    fn handle_drafts_picker_key(&mut self, code: KeyCode) {
        let Some((drafts, idx)) = &mut self.drafts_picker else { return };
        if drafts.is_empty() {
            self.drafts_picker = None;
            return;
        }
        match code {
            KeyCode::Esc | KeyCode::Char('q') => self.drafts_picker = None,
            KeyCode::Char('j') | KeyCode::Down => *idx = (*idx + 1).min(drafts.len() - 1),
            KeyCode::Char('k') | KeyCode::Up => *idx = idx.saturating_sub(1),
            KeyCode::Char('d') => {
                let d = drafts.remove(*idx);
                if let Some(db) = self.engine.cache() {
                    let _ = db.delete_draft(d.id);
                }
                if drafts.is_empty() {
                    self.drafts_picker = None;
                    self.set_toast("已删除草稿");
                } else {
                    *idx = (*idx).min(drafts.len() - 1);
                }
            }
            KeyCode::Enter => {
                let d = drafts[*idx].clone();
                self.drafts_picker = None;
                let acct_idx = self.accounts.iter().position(|a| a.id == d.account).unwrap_or(0);
                self.pending_editor = Some((acct_idx, d.mail, Some(d.id)));
            }
            _ => {}
        }
    }

    // ─── 附件保存 ────────────────────────────────────────────────────────────
    fn trigger_save_attachments(&mut self) {
        let Some(m) = self.selected_mail().cloned() else { return };
        let Some(acct) = self.accounts.iter().find(|a| a.id == m.account).cloned() else { return };
        let out_dir = dirs::download_dir().unwrap_or_else(|| crate::config::expand_tilde("~/Downloads"));
        self.op_pending += 1;
        self.set_toast(format!("正在下载 {} 附件到 ~/Downloads...", m.account));
        self.engine.op_download_attachments_async(acct, m.folder_raw, m.uid, out_dir, self.conn_timeout, self.ev_tx.clone());
    }

    // ─── 写操作（allow_write 保护）──────────────────────────────────────────
    fn check_write_guard(&mut self) -> bool {
        if !self.write_enabled {
            self.set_toast("写操作已关闭：按 W 临时开启，或在 config.toml 设 allow_write = true");
            return false;
        }
        true
    }

    fn op_toggle_seen(&mut self) {
        if !self.check_write_guard() {
            return;
        }
        let Some((account, folder, uid, new_unread)) = self.selected_mail_mut().map(|m| {
            m.unread = !m.unread;
            (m.account.clone(), m.folder_raw.clone(), m.uid, m.unread)
        }) else {
            return;
        };
        let Some(acct) = self.accounts.iter().find(|a| a.id == account).cloned() else { return };
        self.op_pending += 1;
        self.mark_visible_dirty();
        self.engine.op_set_seen_async(acct, folder, vec![uid], !new_unread, self.conn_timeout, self.ev_tx.clone());
    }

    fn op_toggle_flagged(&mut self) {
        if !self.check_write_guard() {
            return;
        }
        let Some((account, folder, uid, new_flagged)) = self.selected_mail_mut().map(|m| {
            m.flagged = !m.flagged;
            (m.account.clone(), m.folder_raw.clone(), m.uid, m.flagged)
        }) else {
            return;
        };
        let Some(acct) = self.accounts.iter().find(|a| a.id == account).cloned() else { return };
        self.op_pending += 1;
        self.engine.op_set_flagged_async(acct, folder, uid, new_flagged, self.conn_timeout, self.ev_tx.clone());
    }

    fn op_prompt_delete(&mut self) {
        if !self.check_write_guard() {
            return;
        }
        let Some(m) = self.selected_mail().cloned() else { return };
        self.confirm_action = Some(ConfirmAction::Delete {
            account: m.account,
            folder_raw: m.folder_raw,
            uid: m.uid,
            subject: m.subject,
        });
    }

    fn op_prompt_mark_all_read(&mut self) {
        if !self.check_write_guard() {
            return;
        }
        let mut items = Vec::new();
        for i in 0..self.visible_len() {
            if let Some(m) = self.visible_mail_at(i) {
                if m.unread {
                    items.push((m.account.clone(), m.folder_raw.clone(), m.uid));
                }
            }
        }
        if items.is_empty() {
            self.set_toast("当前列表没有未读邮件");
            return;
        }
        self.confirm_action = Some(ConfirmAction::MarkAllRead { items });
    }

    fn handle_confirm_action_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => {
                self.confirm_action = None;
                self.set_toast("已取消");
            }
            KeyCode::Enter | KeyCode::Char('y') => {
                let Some(act) = self.confirm_action.take() else { return };
                match act {
                    ConfirmAction::Delete { account, folder_raw, uid, .. } => {
                        let Some(acct) = self.accounts.iter().find(|a| a.id == account).cloned() else { return };
                        let trash = self
                            .folders_by_account
                            .get(&account)
                            .and_then(|fs| fs.iter().find(|f| f.kind == FolderKind::Trash))
                            .map(|f| f.raw_name.clone());
                        if let Some(ms) = self.mails_by_account.get_mut(&account) {
                            ms.retain(|m| !(m.folder_raw == folder_raw && m.uid == uid));
                        }
                        self.mark_visible_dirty();
                        self.op_pending += 1;
                        self.set_toast("正在删除...");
                        self.engine.op_delete_async(acct, folder_raw, uid, trash, self.conn_timeout, self.ev_tx.clone());
                    }
                    ConfirmAction::MarkAllRead { items } => {
                        let mut grouped: HashMap<(String, String), Vec<u32>> = HashMap::new();
                        for (a, f, u) in items {
                            if let Some(ms) = self.mails_by_account.get_mut(&a) {
                                if let Some(m) = ms.iter_mut().find(|x| x.folder_raw == f && x.uid == u) {
                                    m.unread = false;
                                }
                            }
                            grouped.entry((a, f)).or_default().push(u);
                        }
                        self.mark_visible_dirty();
                        for ((a, f), uids) in grouped {
                            if let Some(acct) = self.accounts.iter().find(|x| x.id == a).cloned() {
                                self.op_pending += 1;
                                self.engine.op_set_seen_async(acct, f, uids, true, self.conn_timeout, self.ev_tx.clone());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn op_move_to_inbox(&mut self) {
        if !self.check_write_guard() {
            return;
        }
        let Some(m) = self.selected_mail().cloned() else { return };
        if m.folder == FolderKind::Inbox {
            self.set_toast("这封邮件已经在收件箱里了");
            return;
        }
        let Some(acct) = self.accounts.iter().find(|a| a.id == m.account).cloned() else { return };
        if let Some(ms) = self.mails_by_account.get_mut(&m.account) {
            ms.retain(|x| !(x.folder_raw == m.folder_raw && x.uid == m.uid));
        }
        self.mark_visible_dirty();
        self.op_pending += 1;
        self.engine.op_move_async(acct, m.folder_raw, m.uid, "INBOX".into(), "已移回收件箱".into(), self.conn_timeout, self.ev_tx.clone());
    }

    fn op_archive(&mut self) {
        if !self.check_write_guard() {
            return;
        }
        let Some(m) = self.selected_mail().cloned() else { return };
        let Some(acct) = self.accounts.iter().find(|a| a.id == m.account).cloned() else { return };
        let Some(dest) = self
            .folders_by_account
            .get(&m.account)
            .and_then(|fs| fs.iter().find(|f| f.kind == FolderKind::Archive))
            .map(|f| f.raw_name.clone())
        else {
            self.set_toast("该账号没有发现归档文件夹");
            return;
        };
        if let Some(ms) = self.mails_by_account.get_mut(&m.account) {
            ms.retain(|x| !(x.folder_raw == m.folder_raw && x.uid == m.uid));
        }
        self.mark_visible_dirty();
        self.op_pending += 1;
        self.engine.op_move_async(acct, m.folder_raw, m.uid, dest, "已归档".into(), self.conn_timeout, self.ev_tx.clone());
    }

    // ─── 写信 / 回复 / 转发 ──────────────────────────────────────────────────
    fn default_compose_account_idx(&self) -> usize {
        if let SidebarItem::Account { id, .. } = &self.active_filter {
            if let Some(i) = self.accounts.iter().position(|a| &a.id == id) {
                return i;
            }
        }
        if let Some(m) = self.selected_mail() {
            if let Some(i) = self.accounts.iter().position(|a| a.id == m.account) {
                return i;
            }
        }
        0
    }

    fn start_compose(&mut self) {
        if self.accounts.is_empty() {
            return;
        }
        let idx = self.default_compose_account_idx();
        self.pending_editor = Some((idx, OutgoingMail::default(), None));
    }

    fn start_reply(&mut self) {
        let Some(orig) = self.selected_mail().cloned() else {
            self.set_toast("请先选中一封要回复的邮件");
            return;
        };
        let idx = self.accounts.iter().position(|a| a.id == orig.account).unwrap_or(0);
        self.pending_editor = Some((idx, OutgoingMail::reply_to(&orig), None));
    }

    fn start_forward(&mut self) {
        let Some(orig) = self.selected_mail().cloned() else {
            self.set_toast("请先选中一封要转发的邮件");
            return;
        };
        let idx = self.accounts.iter().position(|a| a.id == orig.account).unwrap_or(0);
        self.pending_editor = Some((idx, OutgoingMail::forward_of(&orig), None));
    }

    fn handle_confirm_send_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => {
                self.confirm_send = None;
                self.set_toast("已取消发送");
            }
            KeyCode::Tab => {
                if let Some(cs) = &mut self.confirm_send {
                    if !self.accounts.is_empty() {
                        cs.account_idx = (cs.account_idx + 1) % self.accounts.len();
                    }
                }
            }
            KeyCode::Char('e') => {
                if let Some(cs) = self.confirm_send.take() {
                    self.pending_editor = Some((cs.account_idx, cs.mail, cs.draft_id));
                }
            }
            KeyCode::Char('p') => {
                if let Some(cs) = self.confirm_send.take() {
                    let acct = &self.accounts[cs.account_idx];
                    if let Some(db) = self.engine.cache() {
                        match db.save_draft(cs.draft_id, &acct.id, &cs.mail) {
                            Ok(_) => self.set_toast("已暂存到本地草稿箱（按 D 随时续写）"),
                            Err(e) => self.set_toast(format!("保存草稿失败：{e}")),
                        }
                    } else {
                        self.set_toast("缓存未开启，无法暂存草稿");
                    }
                }
            }
            KeyCode::Enter | KeyCode::Char('y') => {
                if let Some(cs) = self.confirm_send.take() {
                    if let Err(e) = cs.mail.validate() {
                        self.set_toast(format!("无法发送：{e}"));
                        self.confirm_send = Some(cs);
                        return;
                    }
                    if let (Some(did), Some(db)) = (cs.draft_id, self.engine.cache()) {
                        let _ = db.delete_draft(did);
                    }
                    let acct = self.accounts[cs.account_idx].clone();
                    self.sending_pending += 1;
                    self.set_toast(format!("正在通过 {} 发送...", acct.id));
                    self.engine.send_async(acct, cs.mail, self.conn_timeout, self.ev_tx.clone());
                }
            }
            _ => {}
        }
    }

    fn scroll_preview_by(&mut self, delta: u16) {
        self.preview_scroll = self.preview_scroll.saturating_add(delta).min(self.preview_max_scroll);
    }

    fn copy_active_code(&mut self) {
        let picked = self.selected_mail().and_then(|m| {
            m.codes
                .get(self.code_candidate_idx)
                .or_else(|| m.codes.first())
                .map(|c| (true, c.value.clone()))
                .or_else(|| m.verify_link.as_ref().map(|l| (false, l.value.url.clone())))
        });
        match picked {
            Some((true, val)) => {
                if sys::copy_clipboard(&val).is_ok() {
                    let secs = self.cfg.clipboard_clear_secs;
                    sys::schedule_clipboard_clear(val.clone(), secs);
                    if secs > 0 {
                        self.set_toast(format!("已复制 {val}（{secs}s 后清空）"));
                    } else {
                        self.set_toast(format!("已复制 {val}"));
                    }
                }
            }
            Some((false, url)) => {
                if sys::copy_clipboard(&url).is_ok() {
                    self.set_toast("无验证码，已复制验证链接");
                }
            }
            None => self.set_toast("这封邮件未识别出验证码或验证链接"),
        }
    }

    fn copy_verify_link(&mut self) {
        let url = self.selected_mail().and_then(|m| m.verify_link.as_ref().map(|l| l.value.url.clone()));
        match url {
            Some(u) => {
                if sys::copy_clipboard(&u).is_ok() {
                    self.set_toast("已复制验证链接");
                }
            }
            None => self.set_toast("未识别出验证链接"),
        }
    }

    fn open_verify_link(&mut self) {
        let url = self.selected_mail().and_then(|m| m.verify_link.as_ref().map(|l| l.value.url.clone()));
        match url {
            Some(u) => {
                if sys::open_url(&u).is_ok() {
                    self.set_toast("已在浏览器打开验证链接");
                }
            }
            None => self.set_toast("未识别出验证链接"),
        }
    }

    fn copy_body(&mut self) {
        if let Some(body) = self.selected_mail().map(|m| m.body.clone()) {
            if sys::copy_clipboard(&body).is_ok() {
                self.set_toast("已复制邮件正文");
            }
        }
    }

    fn open_html(&mut self) {
        let html = self.selected_mail().and_then(|m| m.raw_html.clone());
        match html {
            Some(h) => match sys::open_html_preview(&h) {
                Ok(p) => {
                    self.temp_files.push(p);
                    self.set_toast("已在浏览器打开 HTML 原文");
                }
                Err(e) => self.set_toast(format!("打开失败：{e}")),
            },
            None => self.set_toast("这封邮件没有 HTML 正文"),
        }
    }

    fn cycle_code_candidate(&mut self) {
        let count = self.selected_mail().map(|m| m.codes.len()).unwrap_or(0);
        if count > 1 {
            self.code_candidate_idx = (self.code_candidate_idx + 1) % count;
            if let Some(c) = self.selected_mail().and_then(|m| m.codes.get(self.code_candidate_idx)) {
                self.set_toast(format!("候选验证码 {}/{count}: {}", self.code_candidate_idx + 1, c.value));
            }
        }
    }

    fn handle_preview_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('j') | KeyCode::Down => self.scroll_preview_by(1),
            KeyCode::Char('k') | KeyCode::Up => self.preview_scroll = self.preview_scroll.saturating_sub(1),
            KeyCode::Char(' ') => self.scroll_preview_by(12),
            KeyCode::Char('g') => self.preview_scroll = 0,
            KeyCode::Char('G') => self.preview_scroll = self.preview_max_scroll,
            KeyCode::Tab => self.cycle_code_candidate(),
            KeyCode::Enter | KeyCode::Char('c') => self.copy_active_code(),
            _ => {}
        }
    }

    fn handle_sidebar_key(&mut self, code: KeyCode) {
        let len = self.sidebar_items.len();
        if len == 0 {
            return;
        }
        match code {
            KeyCode::Char('j') | KeyCode::Down => {
                self.sidebar_idx = (self.sidebar_idx + 1).min(len - 1);
                self.sidebar_state.select(Some(self.sidebar_idx));
                self.apply_sidebar_selection(false);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.sidebar_idx = self.sidebar_idx.saturating_sub(1);
                self.sidebar_state.select(Some(self.sidebar_idx));
                self.apply_sidebar_selection(false);
            }
            KeyCode::Char('g') => {
                self.sidebar_idx = 0;
                self.sidebar_state.select(Some(0));
                self.apply_sidebar_selection(false);
            }
            KeyCode::Char('G') => {
                self.sidebar_idx = len - 1;
                self.sidebar_state.select(Some(self.sidebar_idx));
                self.apply_sidebar_selection(false);
            }
            KeyCode::Char(' ') => {
                if let Some(SidebarItem::Group(g)) = self.sidebar_items.get(self.sidebar_idx).cloned() {
                    if !self.collapsed_groups.remove(&g) {
                        self.collapsed_groups.insert(g);
                    }
                    self.rebuild_sidebar();
                }
            }
            KeyCode::Enter => self.apply_sidebar_selection(true),
            _ => {}
        }
    }

    fn apply_sidebar_selection(&mut self, focus_list: bool) {
        if let Some(item) = self.sidebar_items.get(self.sidebar_idx).cloned() {
            if self.active_filter != item {
                self.active_filter = item;
                self.list_idx = 0;
                self.preview_scroll = 0;
                self.code_candidate_idx = 0;
                self.mark_visible_dirty();
            }
            if focus_list {
                self.focus = Focus::List;
            }
        }
    }

    fn handle_list_key(&mut self, code: KeyCode) {
        let len = self.visible_len();
        match code {
            KeyCode::Char('j') | KeyCode::Down => {
                if len > 0 {
                    if self.list_idx + 1 < len {
                        self.list_idx += 1;
                        self.list_state.select(Some(self.list_idx));
                        self.preview_scroll = 0;
                        self.code_candidate_idx = 0;
                    }
                    if self.folder_view == FolderView::DefaultInboxSpam
                        && self.list_idx + 2 >= len
                        && self.loading_more_pending == 0
                        && self.more_available_accounts() > 0
                    {
                        self.trigger_load_more();
                    }
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if self.list_idx > 0 {
                    self.list_idx -= 1;
                    self.list_state.select(Some(self.list_idx));
                    self.preview_scroll = 0;
                    self.code_candidate_idx = 0;
                }
            }
            KeyCode::Char('g') => {
                self.list_idx = 0;
                if len > 0 {
                    self.list_state.select(Some(0));
                }
                self.preview_scroll = 0;
                self.code_candidate_idx = 0;
            }
            KeyCode::Char('G') => {
                if len > 0 {
                    self.list_idx = len - 1;
                    self.list_state.select(Some(self.list_idx));
                    self.preview_scroll = 0;
                    self.code_candidate_idx = 0;
                    if self.folder_view == FolderView::DefaultInboxSpam
                        && self.loading_more_pending == 0
                        && self.more_available_accounts() > 0
                    {
                        self.trigger_load_more();
                    }
                }
            }
            KeyCode::Tab => self.cycle_code_candidate(),
            KeyCode::Enter | KeyCode::Char('c') => self.copy_active_code(),
            _ => {}
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        for p in &self.temp_files {
            let _ = std::fs::remove_file(p);
        }
    }
}

pub async fn run(
    cfg: Config,
    accounts: Vec<Account>,
    engine: Arc<Engine>,
    cli_filter: FilterArgs,
    fetch_num: Option<u32>,
    conn_timeout: Duration,
) -> Result<i32> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut app = App::new(cfg, accounts, engine, cli_filter, fetch_num, conn_timeout);
    app.trigger_sync(false);

    let (in_tx, in_rx) = mpsc::unbounded_channel::<Event>();
    let paused = Arc::new(AtomicBool::new(false));
    let in_poll = Arc::new(AtomicBool::new(false));
    {
        let paused = Arc::clone(&paused);
        let in_poll = Arc::clone(&in_poll);
        std::thread::spawn(move || loop {
            if paused.load(Ordering::Acquire) {
                in_poll.store(false, Ordering::Release);
                std::thread::sleep(Duration::from_millis(15));
                continue;
            }
            in_poll.store(true, Ordering::Release);
            match event::poll(Duration::from_millis(40)) {
                Ok(true) => {
                    if let Ok(ev) = event::read() {
                        if in_tx.send(ev).is_err() {
                            break;
                        }
                    }
                }
                Ok(false) => {}
                Err(_) => break,
            }
        });
    }

    let res = event_loop(&mut terminal, &mut app, in_rx, &paused, &in_poll).await;

    for h in app.idle_handles.drain(..) {
        h.abort();
    }
    if let Some(db) = app.engine.cache() {
        let _ = db.prune(app.cfg.cache_max_per_account, app.cfg.cache_days);
    }

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    res?;
    Ok(0)
}

async fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
    mut in_rx: mpsc::UnboundedReceiver<Event>,
    paused: &AtomicBool,
    in_poll: &AtomicBool,
) -> Result<()> {
    let mut tick = tokio::time::interval(Duration::from_millis(150));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    app.ensure_visible_fresh();
    terminal.draw(|f| super::render::draw(f, app))?;

    loop {
        if let Some((acct_idx, draft, draft_id)) = app.pending_editor.take() {
            paused.store(true, Ordering::Release);
            for _ in 0..10 {
                if !in_poll.load(Ordering::Acquire) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            disable_raw_mode()?;
            execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
            terminal.show_cursor()?;

            let acct = app.accounts[acct_idx].clone();
            let edit_res = crate::modes::send::edit_draft_in_editor(&acct, &draft);

            enable_raw_mode()?;
            execute!(terminal.backend_mut(), EnterAlternateScreen)?;
            terminal.clear()?;
            while in_rx.try_recv().is_ok() {}
            paused.store(false, Ordering::Release);

            match edit_res {
                Ok(mail) => {
                    if mail.to.is_empty() && mail.body.trim().is_empty() {
                        app.set_toast("内容为空，已取消写信");
                    } else {
                        app.confirm_send = Some(ConfirmSend { account_idx: acct_idx, mail, draft_id });
                    }
                }
                Err(e) => {
                    app.set_toast(format!("编辑草稿失败：{e}"));
                }
            }
            app.ensure_visible_fresh();
            terminal.draw(|f| super::render::draw(f, app))?;
            continue;
        }

        let mut need_draw = false;

        tokio::select! {
            biased;

            Some(ev) = in_rx.recv() => {
                if process_term_event(app, ev) {
                    return Ok(());
                }
                while app.pending_editor.is_none() {
                    let Ok(ev) = in_rx.try_recv() else { break };
                    if process_term_event(app, ev) {
                        return Ok(());
                    }
                }
                need_draw = true;
            }

            Some(ev) = app.ev_rx.recv() => {
                app.apply_engine_event(ev);
                while let Ok(ev) = app.ev_rx.try_recv() {
                    app.apply_engine_event(ev);
                }
                need_draw = true;
            }

            _ = tick.tick() => {
                if let Some((_, until)) = app.toast {
                    if Instant::now() >= until {
                        app.toast = None;
                        need_draw = true;
                    }
                }
                if app.summary_counts().2 > 0
                    || app.loading_more_pending > 0
                    || app.sending_pending > 0
                    || app.op_pending > 0
                    || app.searching_server
                {
                    app.spinner_frame = app.spinner_frame.wrapping_add(1);
                    need_draw = true;
                }
                if app.watching && app.watch_last_poll.elapsed() >= Duration::from_secs(app.cfg.poll_secs.max(1)) {
                    if app.summary_counts().2 == 0 {
                        app.trigger_watch_poll();
                        need_draw = true;
                    }
                }
                if !app.watching && app.cfg.refresh_secs > 0 && app.last_auto_refresh.elapsed() >= Duration::from_secs(app.cfg.refresh_secs) {
                    if app.summary_counts().2 == 0 {
                        app.trigger_sync(false);
                        need_draw = true;
                    }
                }
            }
        }

        if need_draw && app.pending_editor.is_none() {
            app.ensure_visible_fresh();
            terminal.draw(|f| super::render::draw(f, app))?;
        }
    }
}

fn process_term_event(app: &mut App, ev: Event) -> bool {
    match ev {
        Event::Key(key) => app.handle_key(key),
        Event::Resize(_, _) => false,
        _ => false,
    }
}
