//! 键盘与鼠标事件分发。

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use super::app::{App, Focus, FolderView, SidebarItem};
use crate::sys;

fn in_rect(r: Rect, col: u16, row: u16) -> bool {
    col >= r.x && col < r.x.saturating_add(r.width) && row >= r.y && row < r.y.saturating_add(r.height)
}

impl App {
    pub(super) fn handle_mouse(&mut self, ev: MouseEvent) {
        if self.show_help
            || self.confirm_send.is_some()
            || self.confirm_action.is_some()
            || self.folder_picker.is_some()
            || self.drafts_picker.is_some()
            || self.searching
        {
            return;
        }

        let col = ev.column;
        let row = ev.row;
        let areas = self.pane_areas;

        match ev.kind {
            MouseEventKind::ScrollDown => {
                if areas.preview.is_some_and(|r| in_rect(r, col, row)) {
                    self.scroll_preview_by(3);
                } else if areas.sidebar.is_some_and(|r| in_rect(r, col, row)) {
                    self.move_sidebar(1);
                } else if areas.list.is_some_and(|r| in_rect(r, col, row)) {
                    self.move_list(2);
                }
            }
            MouseEventKind::ScrollUp => {
                if areas.preview.is_some_and(|r| in_rect(r, col, row)) {
                    self.preview_scroll = self.preview_scroll.saturating_sub(3);
                } else if areas.sidebar.is_some_and(|r| in_rect(r, col, row)) {
                    self.move_sidebar(-1);
                } else if areas.list.is_some_and(|r| in_rect(r, col, row)) {
                    self.move_list(-2);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(r) = areas.sidebar {
                    if in_rect(r, col, row) {
                        self.focus = Focus::Sidebar;
                        let rel = (row - r.y) as usize;
                        let target = self.sidebar_state.offset() + rel;
                        if target < self.sidebar_items.len() {
                            self.sidebar_idx = target;
                            self.sidebar_state.select(Some(target));
                            self.apply_sidebar_selection(false);
                        }
                        return;
                    }
                }
                if let Some(r) = areas.list {
                    if in_rect(r, col, row) {
                        self.focus = Focus::List;
                        let rel = (row - r.y) as usize;
                        let target = self.list_scroll_offset + rel;
                        if target < self.visible_len() {
                            self.list_idx = target;
                            self.list_state.select(Some(target));
                            self.preview_scroll = 0;
                            self.code_candidate_idx = 0;
                        }
                        return;
                    }
                }
                if let Some(r) = areas.preview {
                    if in_rect(r, col, row) && self.selected_mail().is_some() {
                        self.focus = Focus::Preview;
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> bool {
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

        if self.searching {
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('s') {
                self.searching = false;
                self.trigger_server_search();
                return false;
            }
            match key.code {
                KeyCode::Esc => {
                    self.searching = false;
                    self.search_input.clear();
                    self.list_idx = 0;
                    self.mark_visible_dirty();
                }
                KeyCode::Enter => {
                    self.searching = false;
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
                    self.scroll_preview_by(12);
                    return false;
                }
                KeyCode::Char('u') => {
                    self.preview_scroll = self.preview_scroll.saturating_sub(12);
                    return false;
                }
                KeyCode::Char('s') => {
                    self.trigger_server_search();
                    return false;
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Char('q') => {
                if self.preview_zoom {
                    self.preview_zoom = false;
                    self.focus = Focus::List;
                } else {
                    return true;
                }
            }
            KeyCode::Esc => {
                if self.preview_zoom {
                    self.preview_zoom = false;
                    self.focus = Focus::List;
                } else if self.focus == Focus::Preview {
                    self.focus = Focus::List;
                } else if !self.selected_keys.is_empty() {
                    self.selected_keys.clear();
                    self.set_toast("已清空多选");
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
                Focus::Sidebar => self.apply_sidebar_selection(true),
                Focus::List => {
                    if self.selected_mail().is_some() {
                        self.focus = Focus::Preview;
                    }
                }
                Focus::Preview => {}
            },
            KeyCode::Char('+') | KeyCode::Char('=') => self.trigger_load_more(),
            KeyCode::Char('L') => self.trigger_load_full_mail(),
            KeyCode::Char('T') => {
                self.threaded = !self.threaded;
                self.list_idx = 0;
                self.preview_scroll = 0;
                self.mark_visible_dirty();
                self.set_toast(if self.threaded { "视图：会话串模式" } else { "视图：时间平铺模式" });
            }
            KeyCode::Char('K') => {
                self.theme = self.theme.next();
                self.preview_cache = None;
                self.set_toast(format!("主题：{}", self.theme.label()));
            }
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
                    "已开启写操作（Space 多选、t 已读、* 标星、d 删除、A 归档、I 收件箱）"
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

    fn handle_folder_picker_key(&mut self, code: KeyCode) {
        let Some((choices, idx)) = &mut self.folder_picker else { return };
        let len = choices.len();
        match code {
            KeyCode::Esc | KeyCode::Char('q') => self.folder_picker = None,
            KeyCode::Char('j') | KeyCode::Down => *idx = (*idx + 1).min(len.saturating_sub(1)),
            KeyCode::Char('k') | KeyCode::Up => *idx = idx.saturating_sub(1),
            KeyCode::Enter => {
                let picked = choices[*idx].clone();
                self.folder_picker = None;
                self.switch_folder_view(picked.view);
            }
            _ => {}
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
                    if let Err(e) = db.delete_draft(d.id) {
                        tracing::warn!(err = %e, "删除草稿失败");
                    }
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

    fn handle_confirm_action_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => {
                self.confirm_action = None;
                self.set_toast("已取消");
            }
            KeyCode::Enter | KeyCode::Char('y') => {
                if let Some(act) = self.confirm_action.take() {
                    self.execute_confirm_action(act);
                }
            }
            _ => {}
        }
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
                    let Some(acct) = self.accounts.get(cs.account_idx) else {
                        self.set_toast("账号已不存在，无法暂存草稿");
                        return;
                    };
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
                        if let Err(e) = db.delete_draft(did) {
                            tracing::warn!(err = %e, "删除草稿失败");
                        }
                    }
                    let Some(acct) = self.accounts.get(cs.account_idx).cloned() else {
                        self.set_toast("账号已不存在，无法发送");
                        return;
                    };
                    let sent_folder = self.sent_folder_for(&acct.id);
                    self.sending_pending += 1;
                    self.set_toast(format!("正在通过 {} 发送...", acct.id));
                    self.engine.send_async(acct, cs.mail, sent_folder, self.conn_timeout, self.ev_tx.clone());
                }
            }
            _ => {}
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

    fn move_sidebar(&mut self, delta: isize) {
        let len = self.sidebar_items.len();
        if len == 0 {
            return;
        }
        let next = (self.sidebar_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
        if next != self.sidebar_idx {
            self.sidebar_idx = next;
            self.sidebar_state.select(Some(next));
            self.apply_sidebar_selection(false);
        }
    }

    fn handle_sidebar_key(&mut self, code: KeyCode) {
        let len = self.sidebar_items.len();
        if len == 0 {
            return;
        }
        match code {
            KeyCode::Char('j') | KeyCode::Down => self.move_sidebar(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_sidebar(-1),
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

    pub(super) fn apply_sidebar_selection(&mut self, focus_list: bool) {
        if let Some(item) = self.sidebar_items.get(self.sidebar_idx).cloned() {
            if self.active_filter != item {
                self.active_filter = item;
                self.selected_keys.clear();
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

    fn move_list(&mut self, delta: isize) {
        let len = self.visible_len();
        if len == 0 {
            return;
        }
        let next = (self.list_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
        if next != self.list_idx {
            self.list_idx = next;
            self.list_state.select(Some(next));
            self.preview_scroll = 0;
            self.code_candidate_idx = 0;
        }
        if delta > 0
            && self.folder_view == FolderView::DefaultInboxSpam
            && self.list_idx + 2 >= len
            && self.loading_more_pending == 0
            && self.more_available_accounts() > 0
        {
            self.trigger_load_more();
        }
    }

    fn handle_list_key(&mut self, code: KeyCode) {
        let len = self.visible_len();
        match code {
            KeyCode::Char('j') | KeyCode::Down => self.move_list(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_list(-1),
            KeyCode::Char(' ') => self.toggle_check_current(),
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
