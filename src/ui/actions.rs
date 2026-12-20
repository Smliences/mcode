//! TUI 业务动作：同步、按需拉完整正文、单封/批量写操作、文件夹切换、草稿、发信、剪贴板与链接。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::app::{App, ConfirmAction, FolderChoice, FolderView, MailKey, SidebarItem};
use crate::account::Account;
use crate::engine::IdleStatus;
use crate::imap::sync::FetchOptions;
use crate::mail::{FolderKind, Mail};
use crate::modes::list::Query;
use crate::smtp::OutgoingMail;
use crate::sys;

impl App {
    /// `force = true` 时跳过缓存增量、强制全量刷新全部账号并清空退避
    pub fn trigger_sync(&mut self, force: bool) {
        if force {
            self.engine.reset_all_backoff();
        }
        self.sync_started_at = Some(Instant::now());
        self.last_auto_refresh = Instant::now();
        self.last_idle_full_refresh = Instant::now();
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

    /// 智能定时自动刷新：IDLE 在线的账号跳过每 60s 重复握手，仅每 5 分钟顺手全刷一次垃圾箱与兜底
    pub(super) fn trigger_auto_refresh(&mut self) {
        self.last_auto_refresh = Instant::now();
        let full_sweep_interval = Duration::from_secs((self.cfg.refresh_secs * 5).max(300));
        let do_full_sweep = self.last_idle_full_refresh.elapsed() >= full_sweep_interval;

        let targets: Vec<Account> = if do_full_sweep {
            self.last_idle_full_refresh = Instant::now();
            self.accounts.clone()
        } else {
            self.accounts
                .iter()
                .filter(|a| self.idle_states.get(&a.id) != Some(&IdleStatus::Active))
                .cloned()
                .collect()
        };

        if targets.is_empty() {
            return;
        }

        self.sync_started_at = Some(Instant::now());
        let opts = FetchOptions {
            inbox_limit: self.fetch_num.unwrap_or(self.cfg.fetch_per_folder),
            junk_limit: self.cfg.fetch_junk,
            timeout: self.conn_timeout,
            ..Default::default()
        };
        let engine = Arc::clone(&self.engine);
        let tx = self.ev_tx.clone();
        tokio::spawn(async move {
            engine.sync_accounts(&targets, &opts, None, true, true, tx).await;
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

    pub(super) fn trigger_watch_poll(&mut self) {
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

    // ─── SQLite FTS5 & 服务端搜索 ────────────────────────────────────────────
    pub(super) fn pull_fts_matches(&mut self) {
        let Some(db) = self.engine.cache() else { return };
        if self.search_input.trim().is_empty() {
            return;
        }
        let ids: Vec<String> = self.accounts.iter().filter(|a| self.account_in_active_filter(a)).map(|a| a.id.clone()).collect();
        if let Ok(hits) = db.search_fts(&ids, &self.search_input, 100) {
            if hits.is_empty() {
                return;
            }
            // 对命中的账号构建一次性 (folder_raw -> uid 集合) 索引，避免 O(hits * entry_len) 扫描
            let mut seen_by_acct: HashMap<String, HashMap<String, std::collections::HashSet<u32>>> = HashMap::new();
            for m in hits {
                let entry = self.mails_by_account.entry(m.account.clone()).or_default();
                let seen = if let Some(s) = seen_by_acct.get_mut(&m.account) {
                    s
                } else {
                    let mut s: HashMap<String, std::collections::HashSet<u32>> = HashMap::new();
                    for existing in entry.iter() {
                        if let Some(uids) = s.get_mut(&existing.folder_raw) {
                            uids.insert(existing.uid);
                        } else {
                            let mut uids = std::collections::HashSet::new();
                            uids.insert(existing.uid);
                            s.insert(existing.folder_raw.clone(), uids);
                        }
                    }
                    seen_by_acct.entry(m.account.clone()).or_insert(s)
                };
                let is_new = if let Some(uids) = seen.get_mut(&m.folder_raw) {
                    uids.insert(m.uid)
                } else {
                    let mut uids = std::collections::HashSet::new();
                    uids.insert(m.uid);
                    seen.insert(m.folder_raw.clone(), uids);
                    true
                };
                if is_new {
                    entry.push(m);
                }
            }
        }
    }

    pub(super) fn trigger_server_search(&mut self) {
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
    pub(super) fn open_folder_picker(&mut self) {
        let mut choices = vec![
            FolderChoice { label: "收件箱 + 垃圾箱（默认）".into(), view: FolderView::DefaultInboxSpam },
            FolderChoice { label: "仅收件箱 (INBOX)".into(), view: FolderView::Kind(FolderKind::Inbox) },
            FolderChoice { label: "已发送 (Sent)".into(), view: FolderView::Kind(FolderKind::Sent) },
            FolderChoice { label: "草稿箱 (Drafts)".into(), view: FolderView::Kind(FolderKind::Drafts) },
            FolderChoice { label: "垃圾箱 (Spam)".into(), view: FolderView::Kind(FolderKind::Spam) },
            FolderChoice { label: "废纸篓 (Trash)".into(), view: FolderView::Kind(FolderKind::Trash) },
            FolderChoice { label: "归档 / 全部邮件 (Archive)".into(), view: FolderView::Kind(FolderKind::Archive) },
        ];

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

    pub(super) fn switch_folder_view(&mut self, view: FolderView) {
        self.folder_view = view.clone();
        self.selected_keys.clear();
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
    pub(super) fn open_drafts_picker(&mut self) {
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

    // ─── 附件下载 & 按需拉取完整正文 ─────────────────────────────────────────
    pub(super) fn trigger_save_attachments(&mut self) {
        let Some(m) = self.selected_mail().cloned() else { return };
        let Some(acct) = self.accounts.iter().find(|a| a.id == m.account).cloned() else { return };
        let out_dir = dirs::download_dir().unwrap_or_else(|| crate::config::expand_tilde("~/Downloads"));
        self.op_pending += 1;
        self.set_toast(format!("正在下载 {} 附件到 {}...", m.account, out_dir.display()));
        self.engine.op_download_attachments_async(acct, m.folder_raw, m.uid, out_dir, self.conn_timeout, self.ev_tx.clone());
    }

    pub(super) fn trigger_load_full_mail(&mut self) {
        let Some(m) = self.selected_mail().cloned() else { return };
        let Some(acct) = self.accounts.iter().find(|a| a.id == m.account).cloned() else { return };
        self.op_pending += 1;
        self.set_toast(format!("正在拉取 {} 完整正文...", m.account));
        self.engine.op_fetch_full_mail_async(acct, m.folder_raw, m.folder, m.uid, self.conn_timeout, self.ev_tx.clone());
    }

    // ─── 多选集合辅助 ────────────────────────────────────────────────────────
    pub(super) fn toggle_check_current(&mut self) {
        let Some(key) = self.selected_mail().map(Self::mail_key) else { return };
        if !self.selected_keys.remove(&key) {
            self.selected_keys.insert(key);
        }
        let n = self.selected_keys.len();
        if n > 0 {
            self.set_toast(format!("已勾选 {n} 封（t 已读 / * 标星 / A 归档 / I 收件箱 / d 删除 / Esc 清空）"));
        } else {
            self.set_toast("已清空多选");
        }
    }

    /// 返回当前动作目标邮件：存在多选时返回全部已勾选邮件，否则返回当前光标邮件
    fn target_mails(&self) -> Vec<Mail> {
        if self.selected_keys.is_empty() {
            return self.selected_mail().cloned().into_iter().collect();
        }
        let mut out = Vec::new();
        for i in 0..self.visible_len() {
            if let Some(m) = self.visible_mail_at(i) {
                if self.selected_keys.contains(&Self::mail_key(m)) {
                    out.push(m.clone());
                }
            }
        }
        out
    }

    // ─── 写操作（单封 / 批量，带 allow_write 保护）──────────────────────────
    fn check_write_guard(&mut self) -> bool {
        if !self.write_enabled {
            self.set_toast("写操作已关闭：按 W 临时开启，或在 config.toml 设 allow_write = true");
            return false;
        }
        true
    }

    pub(super) fn op_toggle_seen(&mut self) {
        if !self.check_write_guard() {
            return;
        }
        let targets = self.target_mails();
        if targets.is_empty() {
            return;
        }
        // 多选时：只要有任意未读就统一标已读，全部已读则统一标未读
        let mark_seen = targets.iter().any(|m| m.unread);
        let mut grouped: HashMap<(String, String), Vec<u32>> = HashMap::new();
        for m in &targets {
            if let Some(ms) = self.mails_by_account.get_mut(&m.account) {
                if let Some(x) = ms.iter_mut().find(|x| x.folder_raw == m.folder_raw && x.uid == m.uid) {
                    x.unread = !mark_seen;
                }
            }
            grouped.entry((m.account.clone(), m.folder_raw.clone())).or_default().push(m.uid);
        }
        self.selected_keys.clear();
        self.mark_visible_dirty();
        for ((a, f), uids) in grouped {
            if let Some(acct) = self.accounts.iter().find(|x| x.id == a).cloned() {
                self.op_pending += 1;
                self.engine.op_set_seen_async(acct, f, uids, mark_seen, self.conn_timeout, self.ev_tx.clone());
            }
        }
    }

    pub(super) fn op_toggle_flagged(&mut self) {
        if !self.check_write_guard() {
            return;
        }
        let targets = self.target_mails();
        if targets.is_empty() {
            return;
        }
        let mark_flagged = targets.iter().any(|m| !m.flagged);
        let mut grouped: HashMap<(String, String), Vec<u32>> = HashMap::new();
        for m in &targets {
            if let Some(ms) = self.mails_by_account.get_mut(&m.account) {
                if let Some(x) = ms.iter_mut().find(|x| x.folder_raw == m.folder_raw && x.uid == m.uid) {
                    x.flagged = mark_flagged;
                }
            }
            grouped.entry((m.account.clone(), m.folder_raw.clone())).or_default().push(m.uid);
        }
        self.selected_keys.clear();
        for ((a, f), uids) in grouped {
            if let Some(acct) = self.accounts.iter().find(|x| x.id == a).cloned() {
                self.op_pending += 1;
                self.engine.op_set_flagged_async(acct, f, uids, mark_flagged, self.conn_timeout, self.ev_tx.clone());
            }
        }
    }

    pub(super) fn op_prompt_delete(&mut self) {
        if !self.check_write_guard() {
            return;
        }
        let targets = self.target_mails();
        if targets.is_empty() {
            return;
        }
        let items = targets
            .into_iter()
            .map(|m| (m.account, m.folder_raw, m.uid, m.subject))
            .collect();
        self.confirm_action = Some(ConfirmAction::Delete { items });
    }

    pub(super) fn op_prompt_mark_all_read(&mut self) {
        if !self.check_write_guard() {
            return;
        }
        let mut items: Vec<MailKey> = Vec::new();
        for i in 0..self.visible_len() {
            if let Some(m) = self.visible_mail_at(i) {
                if m.unread {
                    items.push(Self::mail_key(m));
                }
            }
        }
        if items.is_empty() {
            self.set_toast("当前列表没有未读邮件");
            return;
        }
        self.confirm_action = Some(ConfirmAction::MarkAllRead { items });
    }

    pub(super) fn execute_confirm_action(&mut self, act: ConfirmAction) {
        match act {
            ConfirmAction::Delete { items } => {
                let mut grouped: HashMap<(String, String), Vec<u32>> = HashMap::new();
                for (account, folder_raw, uid, _) in items {
                    if let Some(ms) = self.mails_by_account.get_mut(&account) {
                        ms.retain(|m| !(m.folder_raw == folder_raw && m.uid == uid));
                    }
                    self.selected_keys.remove(&(account.clone(), folder_raw.clone(), uid));
                    grouped.entry((account, folder_raw)).or_default().push(uid);
                }
                self.mark_visible_dirty();
                self.set_toast("正在删除...");
                for ((account, folder_raw), uids) in grouped {
                    let Some(acct) = self.accounts.iter().find(|a| a.id == account).cloned() else { continue };
                    let trash = self
                        .folders_by_account
                        .get(&account)
                        .and_then(|fs| fs.iter().find(|f| f.kind == FolderKind::Trash))
                        .map(|f| f.raw_name.clone());
                    self.op_pending += 1;
                    self.engine.op_delete_async(acct, folder_raw, uids, trash, self.conn_timeout, self.ev_tx.clone());
                }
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

    pub(super) fn op_move_to_inbox(&mut self) {
        if !self.check_write_guard() {
            return;
        }
        let targets: Vec<Mail> = self.target_mails().into_iter().filter(|m| m.folder != FolderKind::Inbox).collect();
        if targets.is_empty() {
            self.set_toast("选中的邮件已经在收件箱里了");
            return;
        }
        let mut grouped: HashMap<(String, String), Vec<u32>> = HashMap::new();
        for m in targets {
            if let Some(ms) = self.mails_by_account.get_mut(&m.account) {
                ms.retain(|x| !(x.folder_raw == m.folder_raw && x.uid == m.uid));
            }
            self.selected_keys.remove(&Self::mail_key(&m));
            grouped.entry((m.account, m.folder_raw)).or_default().push(m.uid);
        }
        self.mark_visible_dirty();
        for ((a, f), uids) in grouped {
            if let Some(acct) = self.accounts.iter().find(|x| x.id == a).cloned() {
                self.op_pending += 1;
                self.engine.op_move_async(acct, f, uids, "INBOX".into(), "已移回收件箱".into(), self.conn_timeout, self.ev_tx.clone());
            }
        }
    }

    pub(super) fn op_archive(&mut self) {
        if !self.check_write_guard() {
            return;
        }
        let targets = self.target_mails();
        if targets.is_empty() {
            return;
        }
        let mut grouped: HashMap<(String, String), (String, Vec<u32>)> = HashMap::new();
        let mut skipped = 0usize;
        for m in targets {
            let Some(dest) = self
                .folders_by_account
                .get(&m.account)
                .and_then(|fs| fs.iter().find(|f| f.kind == FolderKind::Archive))
                .map(|f| f.raw_name.clone())
            else {
                skipped += 1;
                continue;
            };
            if let Some(ms) = self.mails_by_account.get_mut(&m.account) {
                ms.retain(|x| !(x.folder_raw == m.folder_raw && x.uid == m.uid));
            }
            self.selected_keys.remove(&Self::mail_key(&m));
            grouped
                .entry((m.account, m.folder_raw))
                .or_insert_with(|| (dest, Vec::new()))
                .1
                .push(m.uid);
        }
        if grouped.is_empty() {
            self.set_toast("选中的账号没有发现归档文件夹");
            return;
        }
        self.mark_visible_dirty();
        if skipped > 0 {
            self.set_toast(format!("部分账号无归档箱（已跳过 {skipped} 封）"));
        }
        for ((a, f), (dest, uids)) in grouped {
            if let Some(acct) = self.accounts.iter().find(|x| x.id == a).cloned() {
                self.op_pending += 1;
                self.engine.op_move_async(acct, f, uids, dest, "已归档".into(), self.conn_timeout, self.ev_tx.clone());
            }
        }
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

    pub(super) fn start_compose(&mut self) {
        if self.accounts.is_empty() {
            return;
        }
        let idx = self.default_compose_account_idx();
        self.pending_editor = Some((idx, OutgoingMail::default(), None));
    }

    pub(super) fn start_reply(&mut self) {
        let Some(orig) = self.selected_mail().cloned() else {
            self.set_toast("请先选中一封要回复的邮件");
            return;
        };
        let idx = self.accounts.iter().position(|a| a.id == orig.account).unwrap_or(0);
        self.pending_editor = Some((idx, OutgoingMail::reply_to(&orig), None));
    }

    pub(super) fn start_forward(&mut self) {
        let Some(orig) = self.selected_mail().cloned() else {
            self.set_toast("请先选中一封要转发的邮件");
            return;
        };
        let idx = self.accounts.iter().position(|a| a.id == orig.account).unwrap_or(0);
        self.pending_editor = Some((idx, OutgoingMail::forward_of(&orig), None));
    }

    pub(super) fn sent_folder_for(&self, account_id: &str) -> Option<String> {
        self.folders_by_account
            .get(account_id)
            .and_then(|fs| fs.iter().find(|f| f.kind == FolderKind::Sent))
            .map(|f| f.raw_name.clone())
    }

    // ─── 剪贴板 / 链接 / 正文辅助 ────────────────────────────────────────────
    pub(super) fn scroll_preview_by(&mut self, delta: u16) {
        self.preview_scroll = self.preview_scroll.saturating_add(delta).min(self.preview_max_scroll);
    }

    pub(super) fn copy_active_code(&mut self) {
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

    pub(super) fn copy_verify_link(&mut self) {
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

    pub(super) fn open_verify_link(&mut self) {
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

    pub(super) fn copy_body(&mut self) {
        if let Some(body) = self.selected_mail().map(|m| m.body.clone()) {
            if sys::copy_clipboard(&body).is_ok() {
                self.set_toast("已复制邮件正文");
            }
        }
    }

    pub(super) fn open_html(&mut self) {
        let html = self.selected_mail().and_then(|m| self.load_html_for(m));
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

    pub(super) fn cycle_code_candidate(&mut self) {
        let count = self.selected_mail().map(|m| m.codes.len()).unwrap_or(0);
        if count > 1 {
            self.code_candidate_idx = (self.code_candidate_idx + 1) % count;
            if let Some(c) = self.selected_mail().and_then(|m| m.codes.get(self.code_candidate_idx)) {
                self.set_toast(format!("候选验证码 {}/{count}: {}", self.code_candidate_idx + 1, c.value));
            }
        }
    }
}
