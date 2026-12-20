//! 处理后台引擎推送的 EngineEvent（新邮件通知、全文加载、IDLE 状态与操作回报）。

use std::collections::HashMap;

use chrono::Local;

use super::app::{AccountStatus, App};
use crate::engine::EngineEvent;
use crate::mail::{FolderKind, Mail};
use crate::sys;

/// 新到邮件的轻量摘要：通知与剪贴板只需要这几个字段，
/// 不再为了发通知去 clone 整封邮件（body / raw_html 单封可达上百 KB）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMailBrief {
    pub account: String,
    pub date: chrono::DateTime<Local>,
    pub sender: String,
    /// 已截断到 32 个字符
    pub subject: String,
    pub code: Option<String>,
}

#[derive(Debug, Default)]
pub struct MergeOutcome {
    pub appended: usize,
    pub replaced: usize,
    /// 仅在 notify_ready（该账号已同步过）时收集
    pub new_mails: Vec<NewMailBrief>,
    /// 仅在 was_watching 时记录第一封带验证码的新邮件
    pub code_mail: Option<NewMailBrief>,
}

fn brief(m: &Mail, account: &str) -> NewMailBrief {
    NewMailBrief {
        account: account.to_string(),
        date: m.date,
        sender: m.display_sender().to_string(),
        subject: m.subject.chars().take(32).collect(),
        code: m.top_code().map(|c| c.to_string()),
    }
}

/// 把一批新拉取的邮件并入已有序列表。
///
/// 关键点：先用「文件夹 → uid → 下标」索引定位同封邮件，
/// 避免原来对每封新邮件都线性扫一遍全部邮件（O(n·m)）；
/// 只有真正追加了新邮件时才重排整表，纯标志更新不必排序。
pub fn merge_incoming(
    entry: &mut Vec<Mail>,
    incoming: Vec<Mail>,
    prev_uids: &HashMap<String, u32>,
    account: &str,
    notify_ready: bool,
    was_watching: bool,
    merge_mode: bool,
) -> MergeOutcome {
    let mut out = MergeOutcome::default();
    if incoming.is_empty() {
        return out;
    }
    if !merge_mode && entry.is_empty() {
        out.appended = incoming.len();
        *entry = incoming;
        return out;
    }

    // 索引键是自有的文件夹名：只有出现新文件夹时才 clone 一次，
    // 已存在的文件夹直接复用（不能写成 index.entry(m.folder_raw.clone())，
    // 那样实参会对每封邮件都求值一次）
    let mut index: HashMap<String, HashMap<u32, usize>> = HashMap::new();
    for (i, m) in entry.iter().enumerate() {
        match index.get_mut(&m.folder_raw) {
            Some(fmap) => {
                fmap.insert(m.uid, i);
            }
            None => {
                index.insert(m.folder_raw.clone(), HashMap::from([(m.uid, i)]));
            }
        }
    }

    for m in incoming {
        if let Some(&pos) = index.get(&m.folder_raw).and_then(|f| f.get(&m.uid)) {
            entry[pos] = m;
            out.replaced += 1;
            continue;
        }
        let is_newer = prev_uids
            .get(&m.folder_raw)
            .map(|&prev| m.uid > prev)
            .unwrap_or(m.folder == FolderKind::Inbox && m.uid > 0);
        if notify_ready && is_newer {
            out.new_mails.push(brief(&m, account));
        }
        if was_watching && out.code_mail.is_none() && m.top_code().is_some() {
            out.code_mail = Some(brief(&m, account));
        }
        let pos = entry.len();
        match index.get_mut(&m.folder_raw) {
            Some(fmap) => {
                fmap.insert(m.uid, pos);
            }
            None => {
                index.insert(m.folder_raw.clone(), HashMap::from([(m.uid, pos)]));
            }
        }
        entry.push(m);
        out.appended += 1;
    }

    if out.appended > 0 {
        entry.sort_by_key(|a| std::cmp::Reverse(a.date));
    }
    out
}

/// 把增量同步观测到的标志变化应用到已有序列表
pub fn apply_incoming_flags(entry: &mut [Mail], flag_updates: &[(String, u32, bool, bool)]) {
    if entry.is_empty() || flag_updates.is_empty() {
        return;
    }
    // 少量标志变化时直接线性查找，比在上千封邮件上建整张索引更省
    const INDEX_THRESHOLD: usize = 8;
    if flag_updates.len() <= INDEX_THRESHOLD {
        for (folder_raw, uid, unread, flagged) in flag_updates {
            if let Some(m) = entry.iter_mut().find(|x| &x.folder_raw == folder_raw && x.uid == *uid) {
                m.unread = *unread;
                m.flagged = *flagged;
            }
        }
        return;
    }

    // 索引键使用自有的文件夹名：每个文件夹只 clone 一次，
    // 避免与 entry 的借用冲突（若用 &str 作键就无法同时可变访问 entry）
    let mut index: HashMap<String, HashMap<u32, usize>> = HashMap::new();
    for (i, m) in entry.iter().enumerate() {
        match index.get_mut(&m.folder_raw) {
            Some(fmap) => {
                fmap.insert(m.uid, i);
            }
            None => {
                index.insert(m.folder_raw.clone(), HashMap::from([(m.uid, i)]));
            }
        }
    }
    for (folder_raw, uid, unread, flagged) in flag_updates {
        if let Some(&pos) = index.get(folder_raw.as_str()).and_then(|f| f.get(uid)) {
            entry[pos].unread = *unread;
            entry[pos].flagged = *flagged;
        }
    }
}

/// 向 `seen`（folder_raw -> uid 集合）记录一封邮件；仅在首次见到该文件夹时分配文件夹名。
pub(super) fn insert_seen_uid(
    seen: &mut HashMap<String, std::collections::HashSet<u32>>,
    folder_raw: &str,
    uid: u32,
) -> bool {
    if let Some(uids) = seen.get_mut(folder_raw) {
        uids.insert(uid)
    } else {
        let mut uids = std::collections::HashSet::new();
        uids.insert(uid);
        seen.insert(folder_raw.to_string(), uids);
        true
    }
}

/// 将 `mails` 中尚未存在于 `entry` 的邮件追加进去；返回是否确实新增了邮件。
pub(super) fn dedup_append_mails(entry: &mut Vec<Mail>, mails: Vec<Mail>) -> bool {
    if mails.is_empty() {
        return false;
    }
    let mut seen: HashMap<String, std::collections::HashSet<u32>> = HashMap::new();
    for m in entry.iter() {
        insert_seen_uid(&mut seen, &m.folder_raw, m.uid);
    }
    let mut appended = false;
    for m in mails {
        if insert_seen_uid(&mut seen, &m.folder_raw, m.uid) {
            entry.push(m);
            appended = true;
        }
    }
    appended
}

impl App {
    pub(super) fn ensure_idle_started(&mut self, account_id: &str) {
        if !self.cfg.idle || self.idle_started.contains(account_id) || self.idle_started.len() >= 8 {
            return;
        }
        let Some(acct) = self.accounts.iter().find(|a| a.id == account_id).cloned() else { return };
        self.idle_started.insert(account_id.to_string());
        let limit = self.fetch_num.unwrap_or(self.cfg.fetch_per_folder);
        let handle = self.engine.spawn_idle_watcher_for(acct, limit, self.conn_timeout, self.ev_tx.clone());
        self.idle_handles.push(handle);
    }

    pub(super) fn apply_engine_event(&mut self, ev: EngineEvent) {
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
                let outcome = merge_incoming(entry, mails, &prev_uids, &account, notify_ready, was_watching, merge_mode);
                apply_incoming_flags(entry, &flag_updates);
                self.mark_visible_dirty();

                if let Some(m) = outcome.code_mail {
                    if let Some(code) = m.code.as_deref() {
                        let _ = sys::copy_clipboard(code);
                        sys::schedule_clipboard_clear(code.to_string(), self.cfg.clipboard_clear_secs);
                        sys::ring_bell();
                        if self.cfg.notify {
                            sys::notify_full(
                                &format!("mcode · {}", m.account),
                                Some(&m.sender),
                                &format!("新验证码：{code}（已复制）"),
                                Some("Glass"),
                            );
                        }
                        self.set_toast(format!("收到新码 {code}（{}）已复制", m.sender));
                        self.watching = false;
                    }
                } else if !outcome.new_mails.is_empty() {
                    let mut new_mails = outcome.new_mails;
                    new_mails.sort_by_key(|a| std::cmp::Reverse(a.date));
                    let latest = &new_mails[0];
                    let sender = latest.sender.as_str();
                    let subj_short = latest.subject.as_str();
                    let code_hint = latest.code.as_deref().map(|c| format!(" [{c}]")).unwrap_or_default();
                    let count = new_mails.len();
                    let toast_msg = if count == 1 {
                        format!("新邮件 [{account}] {sender}：{subj_short}{code_hint}")
                    } else {
                        format!("收到 {count} 封新邮件 · [{account}] {sender}：{subj_short}{code_hint}")
                    };
                    self.set_toast(toast_msg);
                    if self.cfg.notify {
                        let (sub, body) = if count == 1 {
                            (sender.to_string(), format!("{subj_short}{code_hint}"))
                        } else {
                            (format!("收到 {count} 封新邮件"), format!("{sender}：{subj_short}{code_hint}"))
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
                if n > 0 {
                    let entry = self.mails_by_account.entry(account.clone()).or_default();
                    if dedup_append_mails(entry, mails) {
                        entry.sort_by_key(|a| std::cmp::Reverse(a.date));
                        self.mark_visible_dirty();
                    }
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
            EngineEvent::FullMailLoaded { account, mail } => {
                self.op_pending = self.op_pending.saturating_sub(1);
                let entry = self.mails_by_account.entry(account.clone()).or_default();
                if let Some(pos) = entry.iter().position(|x| x.folder_raw == mail.folder_raw && x.uid == mail.uid) {
                    entry[pos] = mail;
                } else {
                    entry.push(mail);
                }
                self.preview_cache = None;
                self.mark_visible_dirty();
                self.set_toast(format!("✓ {account}：已加载完整正文"));
            }
            EngineEvent::MailSent { account, to } => {
                self.sending_pending = self.sending_pending.saturating_sub(1);
                self.set_toast(format!("✓ 已发送（{account} → {to}）"));
            }
            EngineEvent::MailSendFailed { account, error } => {
                self.sending_pending = self.sending_pending.saturating_sub(1);
                self.set_toast(format!("✗ {account} 发送失败：{}", error.short));
            }
            EngineEvent::IdleStatusChanged { account, status } => {
                self.idle_states.insert(account, status);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mail::parse::parse_raw;
    use chrono::TimeZone;

    fn mk(account: &str, folder: &str, uid: u32, subject: &str, ts: i64) -> Mail {
        let raw = format!("From: Sender {uid} <s{uid}@x.com>\r\nTo: u@x.com\r\nSubject: {subject}\r\n\r\nbody {uid}");
        let date = Local.timestamp_opt(1_700_000_000 + ts, 0).single();
        parse_raw(account, FolderKind::Inbox, folder, uid, 7, true, false, date, raw.as_bytes())
    }

    fn no_flags() -> HashMap<String, u32> {
        HashMap::new()
    }

    #[test]
    fn merge_replaces_same_folder_uid_in_place() {
        let mut entry = vec![mk("qq", "INBOX", 1, "old", 100), mk("qq", "Sent", 1, "sent", 50)];
        let incoming = vec![mk("qq", "INBOX", 1, "updated", 100)];

        let out = merge_incoming(&mut entry, incoming, &no_flags(), "qq", true, false, true);

        assert_eq!((out.appended, out.replaced), (0, 1));
        assert_eq!(entry.len(), 2, "同 uid 应替换而不是追加");
        assert_eq!(entry[0].subject, "updated");
        assert!(out.new_mails.is_empty(), "替换不算新邮件");
    }

    #[test]
    fn merge_appends_new_and_reports_brief_with_code() {
        let mut entry = vec![mk("qq", "INBOX", 1, "old", 100)];
        let mut prev = HashMap::new();
        prev.insert("INBOX".to_string(), 1u32);

        // 让解析层识别出验证码（服务商识别 + 主题里的数字）
        let fresh = parse_raw(
            "qq",
            FolderKind::Inbox,
            "INBOX",
            2,
            7,
            true,
            false,
            Some(Local.timestamp_opt(1_700_000_200, 0).single().unwrap()),
            b"From: OpenAI <no-reply@openai.com>\r\nTo: u@x.com\r\nSubject: Your code is 482913\r\n\r\nUse it to sign in.",
        );
        assert_eq!(fresh.top_code(), Some("482913"), "测试前提：这封邮件应被识别出验证码");

        let out = merge_incoming(&mut entry, vec![fresh], &prev, "qq", true, true, true);

        assert_eq!(out.appended, 1);
        assert_eq!(out.new_mails.len(), 1);
        assert_eq!(out.new_mails[0].code.as_deref(), Some("482913"));
        assert_eq!(out.new_mails[0].sender, "OpenAI", "应使用服务商名作为发件人");
        let code_mail = out.code_mail.expect("watching 时应记录带码邮件");
        assert_eq!(code_mail.code.as_deref(), Some("482913"));
        assert_eq!(entry[0].uid, 2, "新邮件按时间倒序排在最前");
    }

    #[test]
    fn merge_truncates_subject_and_skips_notify_before_first_sync() {
        let mut entry = vec![mk("qq", "INBOX", 1, "old", 100)];
        let long = "a".repeat(80);
        let incoming = vec![mk("qq", "INBOX", 2, &long, 200)];

        let out = merge_incoming(&mut entry, incoming.clone(), &no_flags(), "qq", false, false, true);
        assert!(out.new_mails.is_empty(), "首次同步前不产生新邮件通知");

        let out = merge_incoming(&mut entry, incoming, &no_flags(), "qq", true, false, true);
        assert_eq!(out.new_mails.len(), 0, "第二封已被第一批写入，不应重复通知");

        let mut entry2: Vec<Mail> = vec![];
        let out = merge_incoming(&mut entry2, vec![mk("qq", "INBOX", 3, &long, 300)], &no_flags(), "qq", true, false, true);
        assert_eq!(out.new_mails[0].subject.chars().count(), 32);
    }

    #[test]
    fn merge_does_not_resort_when_only_replacing() {
        // 人为构造非时间倒序的列表，替换操作不应触发重排
        let mut entry = vec![mk("qq", "INBOX", 1, "newer", 300), mk("qq", "INBOX", 2, "older", 100)];
        let out = merge_incoming(
            &mut entry,
            vec![mk("qq", "INBOX", 2, "older-updated", 100)],
            &no_flags(),
            "qq",
            true,
            false,
            true,
        );
        assert_eq!(out.appended, 0);
        assert_eq!(entry[0].uid, 1, "未追加新邮件时保持原顺序");
        assert_eq!(entry[1].subject, "older-updated");
    }

    #[test]
    fn flags_apply_across_folders() {
        let mut entry = vec![
            mk("qq", "INBOX", 1, "inbox", 300),
            mk("qq", "INBOX", 2, "same-folder", 200),
            mk("qq", "Sent", 1, "sent", 100),
        ];
        apply_incoming_flags(
            &mut entry,
            &[("INBOX".to_string(), 1, false, true), ("Sent".to_string(), 1, false, false)],
        );

        assert!(!entry[0].unread && entry[0].flagged);
        assert!(entry[1].unread && !entry[1].flagged, "未列出的行不应变化");
        assert!(!entry[2].unread && !entry[2].flagged, "跨文件夹应生效");
    }

    #[test]
    fn empty_entry_wholesale_assigns_without_notifications() {
        let mut entry: Vec<Mail> = vec![];
        let incoming = vec![mk("qq", "INBOX", 1, "a", 100), mk("qq", "INBOX", 2, "b", 200)];

        let out = merge_incoming(&mut entry, incoming, &no_flags(), "qq", true, true, false);

        assert_eq!(out.appended, 2);
        assert_eq!(entry.len(), 2);
        assert!(out.new_mails.is_empty() && out.code_mail.is_none(), "首次全量不应触发通知");
    }

    #[test]
    fn empty_incoming_is_noop() {
        let mut entry = vec![mk("qq", "INBOX", 1, "a", 100)];
        let out = merge_incoming(&mut entry, vec![], &no_flags(), "qq", true, true, true);

        assert_eq!((out.appended, out.replaced), (0, 0));
        assert_eq!(entry.len(), 1, "空包不应改动已有列表");
        assert!(out.new_mails.is_empty() && out.code_mail.is_none());
    }

    #[test]
    fn flags_small_batch_uses_linear_path() {
        // <= 8 条走线性扫描：结果必须与索引路径一致
        let mut entry: Vec<Mail> = (1..=20)
            .map(|uid| mk("qq", "INBOX", uid, "m", 1000 - uid as i64))
            .collect();
        let updates: Vec<(String, u32, bool, bool)> =
            (1..=5).map(|uid| ("INBOX".to_string(), uid, false, true)).collect();

        apply_incoming_flags(&mut entry, &updates);

        for m in entry.iter().take(5) {
            assert!(!m.unread && m.flagged, "uid={} 应被更新", m.uid);
        }
        assert!(entry[5].unread && !entry[5].flagged, "未列出的行不应变化");
    }

    #[test]
    fn flags_large_batch_uses_index_path() {
        // > 8 条走索引路径，覆盖跨文件夹与不存在 uid
        let mut entry: Vec<Mail> = (1..=30)
            .map(|uid| mk("qq", "INBOX", uid, "m", 1000 - uid as i64))
            .chain((1..=5).map(|uid| mk("qq", "Sent", uid, "s", 500 - uid as i64)))
            .collect();
        let mut updates: Vec<(String, u32, bool, bool)> =
            (1..=10).map(|uid| ("INBOX".to_string(), uid, false, false)).collect();
        updates.push(("Sent".to_string(), 3, true, true));
        updates.push(("Sent".to_string(), 99, true, true)); // 不存在的 uid 不应 panic

        apply_incoming_flags(&mut entry, &updates);

        assert!(!entry[0].unread && !entry[0].flagged);
        assert!(entry[29].unread, "INBOX uid=30 不在更新列表");
        let sent3 = entry.iter().find(|m| m.folder_raw == "Sent" && m.uid == 3).unwrap();
        assert!(sent3.unread && sent3.flagged);
    }

    #[test]
    fn flags_on_empty_entry_is_noop() {
        let mut entry: Vec<Mail> = vec![];
        apply_incoming_flags(&mut entry, &[("INBOX".to_string(), 1, false, true)]);
        assert!(entry.is_empty());
    }

    #[test]
    fn dedup_append_skips_duplicates_and_tracks_folders() {
        let mut entry = vec![mk("qq", "INBOX", 1, "a", 100), mk("qq", "Sent", 1, "s", 90)];
        assert!(!dedup_append_mails(&mut entry, vec![]));

        let appended = dedup_append_mails(
            &mut entry,
            vec![
                mk("qq", "INBOX", 1, "dup", 100),
                mk("qq", "INBOX", 2, "new-inbox", 110),
                mk("qq", "Archive", 1, "new-folder", 120),
            ],
        );
        assert!(appended);
        assert_eq!(entry.len(), 4);
        assert_eq!(entry[0].subject, "a");
        assert!(!dedup_append_mails(&mut entry, vec![mk("qq", "Archive", 1, "dup2", 120)]));
    }
}
