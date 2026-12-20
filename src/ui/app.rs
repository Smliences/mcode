//! TUI 核心状态定义、可见列表筛选与会话串归类算法。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Local;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::ListState;
use tokio::sync::mpsc;

use super::theme::ThemeMode;
use crate::account::{all_groups, Account};
use crate::cli::FilterArgs;
use crate::config::Config;
use crate::engine::{Engine, EngineEvent, IdleStatus};
use crate::imap::sync::FolderCursor;
use crate::mail::{FolderInfo, FolderKind, Mail};
use crate::modes::list::Query;
use crate::smtp::OutgoingMail;
use crate::store::SavedDraft;

/// 邮件唯一标识：(account, folder_raw, uid)
pub type MailKey = (String, String, u32);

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
    /// 单封或批量删除
    Delete { items: Vec<(String, String, u32, String)> },
    /// 批量标已读
    MarkAllRead { items: Vec<MailKey> },
}

#[derive(Debug, Clone)]
pub struct FolderChoice {
    pub label: String,
    pub view: FolderView,
}

#[derive(Debug, Clone)]
pub struct VisibleRow {
    pub account: Arc<str>,
    pub index: usize,
    /// 会话串模式下的树形前缀（平铺模式为空串）
    pub thread_prefix: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewCacheKey {
    pub mail_key: MailKey,
    pub inner_w: usize,
    pub show_raw_headers: bool,
    pub code_candidate_idx: usize,
    pub flagged: bool,
    pub truncated: bool,
    pub body_len: usize,
    pub theme: ThemeMode,
}

#[derive(Debug, Clone)]
pub struct PreviewCache {
    pub key: PreviewCacheKey,
    pub lines: Vec<Line<'static>>,
    pub wrapped_rows: usize,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PaneAreas {
    pub sidebar: Option<Rect>,
    pub list: Option<Rect>,
    pub preview: Option<Rect>,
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
    pub theme: ThemeMode,
    pub pane_areas: PaneAreas,

    pub mails_by_account: HashMap<String, Vec<Mail>>,
    pub max_uids: HashMap<String, HashMap<String, u32>>,
    pub cursors: HashMap<String, HashMap<String, FolderCursor>>,
    pub folders_by_account: HashMap<String, Vec<FolderInfo>>,
    pub statuses: HashMap<String, AccountStatus>,
    pub idle_states: HashMap<String, IdleStatus>,
    pub(super) synced_once: HashSet<String>,
    pub(super) idle_started: HashSet<String>,
    pub(super) idle_handles: Vec<tokio::task::JoinHandle<()>>,

    /// 缓存排序/线程化后的可见邮件行
    visible_cache: Vec<VisibleRow>,
    visible_dirty: bool,
    /// 多选批量操作已勾选邮件集合
    pub selected_keys: HashSet<MailKey>,

    pub active_filter: SidebarItem,
    pub folder_view: FolderView,
    pub unread_only: bool,
    pub code_only: bool,
    pub threaded: bool,
    pub search_input: String,
    pub searching: bool,
    pub cli_filter: FilterArgs,

    pub list_idx: usize,
    pub list_scroll_offset: usize,
    pub list_state: ListState,
    pub preview_scroll: u16,
    pub preview_max_scroll: u16,
    pub preview_cache: Option<PreviewCache>,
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
    pub last_idle_full_refresh: Instant,
    pub fetch_num: Option<u32>,
    pub conn_timeout: Duration,

    pub toast: Option<(String, Instant)>,
    pub temp_files: Vec<PathBuf>,

    pub(super) engine: Arc<Engine>,
    pub(super) ev_tx: mpsc::UnboundedSender<EngineEvent>,
    pub(super) ev_rx: mpsc::UnboundedReceiver<EngineEvent>,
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
        let theme = ThemeMode::parse(&cfg.theme);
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
            theme,
            pane_areas: PaneAreas::default(),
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
            selected_keys: HashSet::new(),
            active_filter: SidebarItem::All,
            folder_view: FolderView::DefaultInboxSpam,
            unread_only: false,
            code_only: false,
            threaded: false,
            search_input: String::new(),
            searching: false,
            cli_filter,
            list_idx: 0,
            list_scroll_offset: 0,
            list_state: ListState::default(),
            preview_scroll: 0,
            preview_max_scroll: 0,
            preview_cache: None,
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
            last_idle_full_refresh: Instant::now(),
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
        // 非会话串模式预先把排序键（时间）取出来，避免排序比较函数里反复查 HashMap + 取 Vec 元素；
        // 每个账号只分配一次 Arc<str>，可见列表里按邮件共享引用。
        let mut flat: Vec<(Arc<str>, usize)> = Vec::new();
        let mut keyed: Vec<(chrono::DateTime<Local>, Arc<str>, usize)> = Vec::new();
        for a in &self.accounts {
            if !self.account_in_active_filter(a) {
                continue;
            }
            if let Some(ms) = self.mails_by_account.get(&a.id) {
                let acct_id: Arc<str> = Arc::from(a.id.as_str());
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
                    if !q.matches(m) {
                        continue;
                    }
                    if self.threaded {
                        flat.push((Arc::clone(&acct_id), i));
                    } else {
                        keyed.push((m.date, Arc::clone(&acct_id), i));
                    }
                }
            }
        }

        if self.threaded {
            self.visible_cache = build_threaded_rows(&flat, &self.mails_by_account);
        } else {
            // 稳定排序：同一秒到达的多封邮件保持原有（账号顺序, 下标）次序，避免列表抖动
            keyed.sort_by_key(|t| std::cmp::Reverse(t.0));
            self.visible_cache = keyed
                .into_iter()
                .map(|(_, account, index)| VisibleRow { account, index, thread_prefix: String::new() })
                .collect();
        }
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

    pub fn account_in_active_filter(&self, acct: &Account) -> bool {
        match &self.active_filter {
            SidebarItem::All => true,
            SidebarItem::Group(g) => acct.groups.iter().any(|x| x == g),
            SidebarItem::Account { id, .. } => &acct.id == id,
        }
    }

    pub fn visible_len(&self) -> usize {
        self.visible_cache.len()
    }

    pub fn visible_row_at(&self, idx: usize) -> Option<&VisibleRow> {
        self.visible_cache.get(idx)
    }

    pub fn visible_mail_at(&self, idx: usize) -> Option<&Mail> {
        let row = self.visible_cache.get(idx)?;
        self.mails_by_account.get(row.account.as_ref())?.get(row.index)
    }

    pub fn selected_mail(&self) -> Option<&Mail> {
        if self.visible_cache.is_empty() {
            return None;
        }
        let idx = self.list_idx.min(self.visible_cache.len() - 1);
        self.visible_mail_at(idx)
    }

    pub fn mail_key(m: &Mail) -> MailKey {
        (m.account.clone(), m.folder_raw.clone(), m.uid)
    }

    pub fn is_checked(&self, m: &Mail) -> bool {
        self.selected_keys.contains(&Self::mail_key(m))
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
        self.toast = Some((msg.into(), Instant::now() + Duration::from_millis(3200)));
    }

    pub fn current_toast(&self) -> Option<&str> {
        self.toast.as_ref().and_then(|(m, until)| if Instant::now() < *until { Some(m.as_str()) } else { None })
    }

    pub fn spinner_char(&self) -> &'static str {
        const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        FRAMES[self.spinner_frame % FRAMES.len()]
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

    pub fn is_code_expired(&self, mail: &Mail) -> bool {
        let cutoff = Local::now() - chrono::Duration::minutes(self.cfg.code_max_age_mins);
        mail.date < cutoff
    }

    /// 延迟按需加载 HTML 原文（内存无时直接 0.05ms 查 SQLite）
    pub fn load_html_for(&self, mail: &Mail) -> Option<String> {
        if let Some(h) = &mail.raw_html {
            return Some(h.clone());
        }
        if !mail.has_html {
            return None;
        }
        self.engine
            .cache()
            .and_then(|db| db.load_raw_html(&mail.account, &mail.folder_raw, mail.uid).ok())
            .flatten()
    }

    /// 延迟按需加载原始邮件头（内存为空时直接 0.05ms 查 SQLite）
    pub fn load_headers_for(&self, mail: &Mail) -> String {
        if !mail.raw_headers.is_empty() {
            return mail.raw_headers.clone();
        }
        self.engine
            .cache()
            .and_then(|db| db.load_raw_headers(&mail.account, &mail.folder_raw, mail.uid).ok())
            .flatten()
            .unwrap_or_default()
    }

    pub fn has_active_spinner(&self) -> bool {
        self.summary_counts().2 > 0
            || self.loading_more_pending > 0
            || self.sending_pending > 0
            || self.op_pending > 0
            || self.searching_server
    }
}

impl Drop for App {
    fn drop(&mut self) {
        for p in &self.temp_files {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// 会话串归类算法：按 Message-ID / In-Reply-To / References 优先合并，无引用头时按规范化主题兜底。
pub fn build_threaded_rows(flat: &[(Arc<str>, usize)], mails_by_account: &HashMap<String, Vec<Mail>>) -> Vec<VisibleRow> {
    let n = flat.len();
    if n == 0 {
        return vec![];
    }

    let mails: Vec<&Mail> = flat
        .iter()
        .filter_map(|(a, i)| mails_by_account.get(a.as_ref()).and_then(|v| v.get(*i)))
        .collect();
    if mails.len() != n {
        return flat
            .iter()
            .map(|(a, i)| VisibleRow { account: Arc::clone(a), index: *i, thread_prefix: String::new() })
            .collect();
    }

    let mut parent: Vec<usize> = (0..n).collect();
    fn find(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    fn union(p: &mut [usize], a: usize, b: usize) {
        let ra = find(p, a);
        let rb = find(p, b);
        if ra != rb {
            p[rb] = ra;
        }
    }

    // 1. 按 Message-ID / In-Reply-To / References 关联
    let mut id_owner: HashMap<String, usize> = HashMap::new();
    for (idx, m) in mails.iter().enumerate() {
        let mut keys: Vec<String> = Vec::new();
        if let Some(mid) = &m.message_id {
            keys.push(mid.trim_matches(['<', '>']).to_ascii_lowercase());
        }
        if let Some(irt) = &m.in_reply_to {
            keys.push(irt.trim_matches(['<', '>']).to_ascii_lowercase());
        }
        for rf in &m.references {
            keys.push(rf.trim_matches(['<', '>']).to_ascii_lowercase());
        }
        for k in keys {
            if k.is_empty() {
                continue;
            }
            if let Some(&other) = id_owner.get(&k) {
                union(&mut parent, other, idx);
            } else {
                id_owner.insert(k, idx);
            }
        }
    }

    // 2. 同账号、规范化主题相同且相距 ≤ 30 天兜底归类
    let mut subj_owner: HashMap<(String, String), (usize, i64)> = HashMap::new();
    for (idx, m) in mails.iter().enumerate() {
        let norm = normalize_subject(&m.subject);
        if norm.chars().count() < 2 {
            continue;
        }
        let key = (m.account.clone(), norm);
        let ts = m.date.timestamp();
        if let Some(&(other, other_ts)) = subj_owner.get(&key) {
            if (ts - other_ts).abs() <= 30 * 86400 {
                union(&mut parent, other, idx);
            }
        } else {
            subj_owner.insert(key, (idx, ts));
        }
    }

    // 3. 按会话分组，会话间按最新回复时间降序，会话内按时间升序展开
    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..n {
        let r = find(&mut parent, i);
        groups.entry(r).or_default().push(i);
    }

    let mut threads: Vec<(i64, Vec<usize>)> = groups
        .into_values()
        .map(|mut members| {
            members.sort_by_key(|&i| mails[i].date.timestamp());
            let latest_ts = members.last().map(|&i| mails[i].date.timestamp()).unwrap_or(0);
            (latest_ts, members)
        })
        .collect();
    threads.sort_by_key(|t| std::cmp::Reverse(t.0));

    let mut out = Vec::with_capacity(n);
    for (_, members) in threads {
        let len = members.len();
        for (pos, idx) in members.into_iter().enumerate() {
            let prefix = if len == 1 {
                String::new()
            } else if pos == 0 {
                format!("[{len}] ")
            } else if pos + 1 == len {
                "└─ ".to_string()
            } else {
                "├─ ".to_string()
            };
            let (acct, mi) = &flat[idx];
            out.push(VisibleRow { account: Arc::clone(acct), index: *mi, thread_prefix: prefix });
        }
    }
    out
}

pub fn normalize_subject(s: &str) -> String {
    let mut cur = s.trim();
    loop {
        let low = cur.to_ascii_lowercase();
        let stripped = if low.starts_with("re:") {
            Some(&cur[3..])
        } else if low.starts_with("fwd:") {
            Some(&cur[4..])
        } else if low.starts_with("fw:") {
            Some(&cur[3..])
        } else if let Some(r) = cur.strip_prefix("回复:").or_else(|| cur.strip_prefix("回复：")) {
            Some(r)
        } else { cur.strip_prefix("转发:").or_else(|| cur.strip_prefix("转发：")) };
        match stripped {
            Some(rest) => cur = rest.trim(),
            None => break,
        }
    }
    cur.to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mail::parse::parse_raw;
    use chrono::TimeZone;

    #[test]
    fn threading_groups_by_references_and_subject() {
        let t1 = Local.timestamp_opt(1_700_000_000, 0).single();
        let t2 = Local.timestamp_opt(1_700_000_600, 0).single();
        let t3 = Local.timestamp_opt(1_700_000_300, 0).single();

        let m1 = parse_raw(
            "qq",
            FolderKind::Inbox,
            "INBOX",
            1,
            1,
            false,
            false,
            t1,
            b"From: a@x.com\r\nMessage-ID: <id-1@x.com>\r\nSubject: Project Alpha\r\n\r\nHi",
        );
        let m2 = parse_raw(
            "qq",
            FolderKind::Inbox,
            "INBOX",
            2,
            1,
            true,
            false,
            t2,
            b"From: b@x.com\r\nMessage-ID: <id-2@x.com>\r\nIn-Reply-To: <id-1@x.com>\r\nSubject: Re: Project Alpha\r\n\r\nDone",
        );
        let m3 = parse_raw(
            "qq",
            FolderKind::Inbox,
            "INBOX",
            3,
            1,
            true,
            false,
            t3,
            b"From: c@x.com\r\nMessage-ID: <id-3@x.com>\r\nSubject: Unrelated\r\n\r\nOther",
        );

        let mut map = HashMap::new();
        map.insert("qq".to_string(), vec![m1, m2, m3]);
        let flat = vec![("qq".into(), 0), ("qq".into(), 1), ("qq".into(), 2)];
        let rows = build_threaded_rows(&flat, &map);
        assert_eq!(rows.len(), 3);
        // Project Alpha 最新时间是 t2 (600) > Unrelated (300)，排前面
        assert_eq!(rows[0].index, 0);
        assert_eq!(rows[0].thread_prefix, "[2] ");
        assert_eq!(rows[1].index, 1);
        assert_eq!(rows[1].thread_prefix, "└─ ");
        assert_eq!(rows[2].index, 2);
        assert_eq!(rows[2].thread_prefix, "");
    }
}
