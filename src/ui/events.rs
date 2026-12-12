//! 处理后台引擎推送的 EngineEvent（新邮件通知、全文加载、IDLE 状态与操作回报）。

use super::app::{AccountStatus, App};
use crate::engine::EngineEvent;
use crate::mail::{FolderKind, Mail};
use crate::sys;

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
                    for (fraw, uid, unread, flagged) in flag_updates {
                        if let Some(m) = entry.iter_mut().find(|x| x.folder_raw == fraw && x.uid == uid) {
                            m.unread = unread;
                            m.flagged = flagged;
                        }
                    }
                    entry.sort_by_key(|a| std::cmp::Reverse(a.date));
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
                    newly_arrived.sort_by_key(|a| std::cmp::Reverse(a.date));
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
                entry.sort_by_key(|a| std::cmp::Reverse(a.date));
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
