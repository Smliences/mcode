//! SQLite 本地缓存（WAL + FTS5）：存邮件、同步游标、文件夹列表与本地草稿。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use chrono::{Local, TimeZone};
use rusqlite::{params, Connection, OptionalExtension};

use crate::mail::{Address, AttachmentMeta, FolderInfo, FolderKind, Link, Mail, Scored};
use crate::smtp::OutgoingMail;

#[derive(Debug, Clone, Default)]
pub struct SyncStateRow {
    pub uidvalidity: u32,
    pub min_seq: u32,
    pub max_uid: u32,
    pub exists_count: u32,
}

#[derive(Debug, Clone)]
pub struct SavedDraft {
    pub id: i64,
    pub account: String,
    pub mail: OutgoingMail,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default)]
pub struct CacheStats {
    pub path: PathBuf,
    pub bytes: u64,
    pub total_mails: usize,
    pub drafts: usize,
    pub per_account: Vec<(String, usize)>,
}

pub struct CacheDb {
    path: PathBuf,
    conn: Mutex<Connection>,
}

impl CacheDb {
    pub fn open_default() -> Result<Self> {
        let dir = crate::config::data_dir();
        std::fs::create_dir_all(&dir).with_context(|| format!("创建缓存目录 {}", dir.display()))?;
        Self::open(&dir.join("cache.db"))
    }

    pub fn open(path: &Path) -> Result<Self> {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let mut conn = Connection::open(path).with_context(|| format!("打开 SQLite {}", path.display()))?;
        crate::config::chmod600(path);
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA busy_timeout = 5000;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS mails (
                rowid_id      INTEGER PRIMARY KEY AUTOINCREMENT,
                account       TEXT NOT NULL,
                folder_raw    TEXT NOT NULL,
                folder_kind   TEXT NOT NULL,
                uid           INTEGER NOT NULL,
                uidvalidity   INTEGER NOT NULL,
                message_id    TEXT,
                date_ts       INTEGER NOT NULL,
                from_name     TEXT,
                from_email    TEXT NOT NULL,
                to_json       TEXT NOT NULL,
                subject       TEXT NOT NULL,
                body          TEXT NOT NULL,
                raw_html      TEXT,
                raw_headers   TEXT NOT NULL,
                links_json    TEXT NOT NULL,
                att_json      TEXT NOT NULL,
                unread        INTEGER NOT NULL,
                flagged       INTEGER NOT NULL DEFAULT 0,
                service       TEXT,
                codes_json    TEXT NOT NULL,
                vlink_json    TEXT,
                in_reply_to   TEXT,
                references_json TEXT NOT NULL DEFAULT '[]',
                truncated     INTEGER NOT NULL DEFAULT 0,
                UNIQUE(account, folder_raw, uid)
            );

            CREATE INDEX IF NOT EXISTS idx_mails_acct_date ON mails(account, date_ts DESC);
            CREATE INDEX IF NOT EXISTS idx_mails_acct_kind_date ON mails(account, folder_kind, date_ts DESC);
            CREATE INDEX IF NOT EXISTS idx_mails_folder ON mails(account, folder_raw, uid);

            CREATE VIRTUAL TABLE IF NOT EXISTS mails_fts USING fts5(
                subject, body, from_email, from_name, service,
                content='mails', content_rowid='rowid_id'
            );

            CREATE TRIGGER IF NOT EXISTS mails_ai AFTER INSERT ON mails BEGIN
                INSERT INTO mails_fts(rowid, subject, body, from_email, from_name, service)
                VALUES (new.rowid_id, new.subject, new.body, new.from_email, COALESCE(new.from_name,''), COALESCE(new.service,''));
            END;
            CREATE TRIGGER IF NOT EXISTS mails_ad AFTER DELETE ON mails BEGIN
                INSERT INTO mails_fts(mails_fts, rowid, subject, body, from_email, from_name, service)
                VALUES ('delete', old.rowid_id, old.subject, old.body, old.from_email, COALESCE(old.from_name,''), COALESCE(old.service,''));
            END;
            -- 只对真正参与 FTS 索引的列建触发器，标已读/标星不再重新分词整封正文。
            -- 旧库里已存在的同名触发器由下方 migrate_mails_au_if_needed 一次性迁移。
            CREATE TRIGGER IF NOT EXISTS mails_au AFTER UPDATE OF subject, body, from_email, from_name, service ON mails BEGIN
                INSERT INTO mails_fts(mails_fts, rowid, subject, body, from_email, from_name, service)
                VALUES ('delete', old.rowid_id, old.subject, old.body, old.from_email, COALESCE(old.from_name,''), COALESCE(old.service,''));
                INSERT INTO mails_fts(rowid, subject, body, from_email, from_name, service)
                VALUES (new.rowid_id, new.subject, new.body, new.from_email, COALESCE(new.from_name,''), COALESCE(new.service,''));
            END;

            CREATE TABLE IF NOT EXISTS sync_state (
                account       TEXT NOT NULL,
                folder_raw    TEXT NOT NULL,
                uidvalidity   INTEGER NOT NULL,
                min_seq       INTEGER NOT NULL,
                max_uid       INTEGER NOT NULL,
                exists_count  INTEGER NOT NULL,
                updated_at    INTEGER NOT NULL,
                PRIMARY KEY(account, folder_raw)
            );

            CREATE TABLE IF NOT EXISTS folders (
                account       TEXT NOT NULL,
                raw_name      TEXT NOT NULL,
                display_name  TEXT NOT NULL,
                kind          TEXT NOT NULL,
                PRIMARY KEY(account, raw_name)
            );

            CREATE TABLE IF NOT EXISTS drafts (
                id            INTEGER PRIMARY KEY AUTOINCREMENT,
                account       TEXT NOT NULL,
                to_json       TEXT NOT NULL,
                cc_json       TEXT NOT NULL,
                bcc_json      TEXT NOT NULL,
                subject       TEXT NOT NULL,
                body          TEXT NOT NULL,
                att_json      TEXT NOT NULL,
                in_reply_to   TEXT,
                updated_at    INTEGER NOT NULL
            );
            "#,
        )?;
        // 兼容老版本 cache.db 的增量列迁移
        let _ = conn.execute("ALTER TABLE mails ADD COLUMN in_reply_to TEXT", []);
        let _ = conn.execute("ALTER TABLE mails ADD COLUMN references_json TEXT NOT NULL DEFAULT '[]'", []);
        let _ = conn.execute("ALTER TABLE mails ADD COLUMN truncated INTEGER NOT NULL DEFAULT 0", []);
        // 旧版 mails_au 是「任意 UPDATE 都重建 FTS」，仅在需要时一次性迁移，
        // 避免每次启动都做 DDL 写库（多进程并发打开时还会互相锁）
        migrate_mails_au_if_needed(&mut conn)?;
        Ok(CacheDb { path: path.to_path_buf(), conn: Mutex::new(conn) })
    }

    /// 批量写入/更新邮件
    pub fn upsert_mails(&self, mails: &[Mail]) -> Result<()> {
        if mails.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                r#"
                INSERT INTO mails (
                    account, folder_raw, folder_kind, uid, uidvalidity, message_id,
                    date_ts, from_name, from_email, to_json, subject, body,
                    raw_html, raw_headers, links_json, att_json,
                    unread, flagged, service, codes_json, vlink_json,
                    in_reply_to, references_json, truncated
                ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24)
                ON CONFLICT(account, folder_raw, uid) DO UPDATE SET
                    folder_kind = excluded.folder_kind,
                    uidvalidity = excluded.uidvalidity,
                    unread      = excluded.unread,
                    flagged     = excluded.flagged,
                    subject     = excluded.subject,
                    body        = CASE WHEN length(excluded.body) > 0 THEN excluded.body ELSE mails.body END,
                    raw_html    = COALESCE(excluded.raw_html, mails.raw_html),
                    codes_json  = excluded.codes_json,
                    vlink_json  = excluded.vlink_json,
                    in_reply_to = COALESCE(excluded.in_reply_to, mails.in_reply_to),
                    references_json = CASE WHEN excluded.references_json != '[]' THEN excluded.references_json ELSE mails.references_json END,
                    truncated   = CASE WHEN excluded.truncated = 0 THEN 0 ELSE mails.truncated END
                "#,
            )?;
            for m in mails {
                // 零拷贝截断（按 UTF-8 字符边界），绝大多数邮件远小于上限，无需分配副本
                let body_trim = truncate_bytes(&m.body, 131_072);
                let html_trim = m.raw_html.as_deref().map(|h| truncate_bytes(h, 262_144));
                stmt.execute(params![
                    m.account,
                    m.folder_raw,
                    m.folder.to_db_str(),
                    m.uid,
                    m.uidvalidity,
                    m.message_id,
                    m.date.timestamp(),
                    m.from.name,
                    m.from.email,
                    serde_json::to_string(&m.to)?,
                    m.subject,
                    body_trim,
                    html_trim,
                    m.raw_headers,
                    serde_json::to_string(&m.links)?,
                    serde_json::to_string(&m.attachments)?,
                    m.unread as i32,
                    m.flagged as i32,
                    m.service,
                    serde_json::to_string(&m.codes)?,
                    m.verify_link.as_ref().map(serde_json::to_string).transpose()?,
                    m.in_reply_to,
                    serde_json::to_string(&m.references)?,
                    m.truncated as i32,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// 加载指定账号的缓存邮件（用于 TUI 秒开；raw_html / raw_headers 延迟按需查询，大幅降内存与提速）
    pub fn load_mails(&self, account: &str, folder_filter: Option<&str>, limit: usize) -> Result<Vec<Mail>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        if let Some(fraw) = folder_filter {
            let mut stmt = conn.prepare_cached(
                "SELECT account, folder_raw, folder_kind, uid, uidvalidity, message_id, date_ts,
                        from_name, from_email, to_json, subject, body, (raw_html IS NOT NULL), '',
                        links_json, att_json, unread, flagged, service, codes_json, vlink_json,
                        in_reply_to, references_json, truncated
                 FROM mails WHERE account = ?1 AND folder_raw = ?2
                 ORDER BY date_ts DESC LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![account, fraw, limit as i64], row_to_mail_light)?;
            for m in rows.flatten() {
                out.push(m);
            }
        } else {
            let mut stmt = conn.prepare_cached(
                "SELECT account, folder_raw, folder_kind, uid, uidvalidity, message_id, date_ts,
                        from_name, from_email, to_json, subject, body, (raw_html IS NOT NULL), '',
                        links_json, att_json, unread, flagged, service, codes_json, vlink_json,
                        in_reply_to, references_json, truncated
                 FROM mails WHERE account = ?1 AND folder_kind IN ('inbox','spam')
                 ORDER BY date_ts DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![account, limit as i64], row_to_mail_light)?;
            for m in rows.flatten() {
                out.push(m);
            }
        }
        Ok(out)
    }

    /// 本地全文检索：纯 ASCII 走 FTS5 索引（快且无膨胀）；含非 ASCII（如中文）时退回 LIKE 子串匹配，
    /// 避免 unicode61 分词器把整句中文当成单个词导致漏检。
    pub fn search_fts(&self, accounts: &[String], query: &str, limit: usize) -> Result<Vec<Mail>> {
        let trimmed = query.trim();
        if trimmed.is_empty() || accounts.is_empty() {
            return Ok(vec![]);
        }
        let terms: Vec<&str> = trimmed.split_whitespace().filter(|w| !w.contains(':')).collect();
        if terms.is_empty() {
            return Ok(vec![]);
        }
        let has_non_ascii = terms.iter().any(|t| !t.is_ascii());
        if has_non_ascii {
            return self.search_like(accounts, &terms, limit);
        }
        let q = sanitize_fts5(trimmed);
        if q.is_empty() {
            return Ok(vec![]);
        }
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let placeholders = (0..accounts.len()).map(|i| format!("?{}", i + 2)).collect::<Vec<_>>().join(",");
        let sql = format!(
            "SELECT m.account, m.folder_raw, m.folder_kind, m.uid, m.uidvalidity, m.message_id, m.date_ts,
                    m.from_name, m.from_email, m.to_json, m.subject, m.body, (m.raw_html IS NOT NULL), '',
                    m.links_json, m.att_json, m.unread, m.flagged, m.service, m.codes_json, m.vlink_json,
                    m.in_reply_to, m.references_json, m.truncated
             FROM mails_fts f JOIN mails m ON m.rowid_id = f.rowid
             WHERE mails_fts MATCH ?1 AND m.account IN ({placeholders})
             ORDER BY m.date_ts DESC LIMIT ?{}",
            accounts.len() + 2
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut bind: Vec<rusqlite::types::Value> = Vec::with_capacity(accounts.len() + 2);
        bind.push(rusqlite::types::Value::Text(q));
        for a in accounts {
            bind.push(rusqlite::types::Value::Text(a.clone()));
        }
        bind.push(rusqlite::types::Value::Integer(limit as i64));
        let rows = stmt.query_map(rusqlite::params_from_iter(bind), row_to_mail_light)?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    fn search_like(&self, accounts: &[String], terms: &[&str], limit: usize) -> Result<Vec<Mail>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let acct_placeholders = (0..accounts.len()).map(|i| format!("?{}", i + 1)).collect::<Vec<_>>().join(",");
        let mut conds = Vec::with_capacity(terms.len());
        let mut bind: Vec<rusqlite::types::Value> = Vec::with_capacity(accounts.len() + terms.len() + 1);
        for a in accounts {
            bind.push(rusqlite::types::Value::Text(a.clone()));
        }
        for term in terms {
            let idx = bind.len() + 1;
            let escaped = term.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            bind.push(rusqlite::types::Value::Text(format!("%{escaped}%")));
            conds.push(format!(
                "(subject LIKE ?{idx} ESCAPE '\\' OR body LIKE ?{idx} ESCAPE '\\' OR from_email LIKE ?{idx} ESCAPE '\\' OR COALESCE(from_name,'') LIKE ?{idx} ESCAPE '\\' OR COALESCE(service,'') LIKE ?{idx} ESCAPE '\\')"
            ));
        }
        bind.push(rusqlite::types::Value::Integer(limit as i64));
        let limit_idx = bind.len();
        let sql = format!(
            "SELECT account, folder_raw, folder_kind, uid, uidvalidity, message_id, date_ts,
                    from_name, from_email, to_json, subject, body, (raw_html IS NOT NULL), '',
                    links_json, att_json, unread, flagged, service, codes_json, vlink_json,
                    in_reply_to, references_json, truncated
             FROM mails
             WHERE account IN ({acct_placeholders}) AND {}
             ORDER BY date_ts DESC LIMIT ?{limit_idx}",
            conds.join(" AND ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(bind), row_to_mail_light)?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    /// 按需单条查询 HTML 原文（命中唯一索引 < 0.05ms，避免全量常驻内存）
    pub fn load_raw_html(&self, account: &str, folder_raw: &str, uid: u32) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let html: Option<Option<String>> = conn
            .query_row(
                "SELECT raw_html FROM mails WHERE account = ?1 AND folder_raw = ?2 AND uid = ?3",
                params![account, folder_raw, uid],
                |r| r.get(0),
            )
            .optional()?;
        Ok(html.flatten())
    }

    /// 按需单条查询原始邮件头（命中唯一索引 < 0.05ms）
    pub fn load_raw_headers(&self, account: &str, folder_raw: &str, uid: u32) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let hdr: Option<String> = conn
            .query_row(
                "SELECT raw_headers FROM mails WHERE account = ?1 AND folder_raw = ?2 AND uid = ?3",
                params![account, folder_raw, uid],
                |r| r.get(0),
            )
            .optional()?;
        Ok(hdr.filter(|s| !s.is_empty()))
    }

    /// 更新同步游标
    pub fn save_sync_state(&self, account: &str, folder_raw: &str, st: &SyncStateRow) -> Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO sync_state (account, folder_raw, uidvalidity, min_seq, max_uid, exists_count, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(account, folder_raw) DO UPDATE SET
                uidvalidity = excluded.uidvalidity,
                min_seq = CASE WHEN sync_state.uidvalidity = excluded.uidvalidity THEN MIN(sync_state.min_seq, excluded.min_seq) ELSE excluded.min_seq END,
                max_uid = CASE WHEN sync_state.uidvalidity = excluded.uidvalidity THEN MAX(sync_state.max_uid, excluded.max_uid) ELSE excluded.max_uid END,
                exists_count = excluded.exists_count,
                updated_at = excluded.updated_at",
            params![account, folder_raw, st.uidvalidity, st.min_seq, st.max_uid, st.exists_count, Local::now().timestamp()],
        )?;
        Ok(())
    }

    pub fn load_sync_states(&self, account: &str) -> Result<HashMap<String, SyncStateRow>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare_cached("SELECT folder_raw, uidvalidity, min_seq, max_uid, exists_count FROM sync_state WHERE account = ?1")?;
        let mut out = HashMap::new();
        let rows = stmt.query_map(params![account], |r| {
            Ok((
                r.get::<_, String>(0)?,
                SyncStateRow {
                    uidvalidity: r.get(1)?,
                    min_seq: r.get(2)?,
                    max_uid: r.get(3)?,
                    exists_count: r.get(4)?,
                },
            ))
        })?;
        for r in rows.flatten() {
            out.insert(r.0, r.1);
        }
        Ok(out)
    }

    /// 清空某文件夹的旧缓存（当 UIDVALIDITY 变化时）
    pub fn clear_folder(&self, account: &str, folder_raw: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute("DELETE FROM mails WHERE account = ?1 AND folder_raw = ?2", params![account, folder_raw])?;
        conn.execute("DELETE FROM sync_state WHERE account = ?1 AND folder_raw = ?2", params![account, folder_raw])?;
        Ok(())
    }

    /// 更新缓存中单封邮件的已读/标星标志（单元素委托给批量实现，避免两份 SQL 分叉）
    pub fn update_flags(&self, account: &str, folder_raw: &str, uid: u32, unread: Option<bool>, flagged: Option<bool>) -> Result<()> {
        self.update_flags_batch(account, folder_raw, &[uid], unread, flagged)
    }

    /// 批量更新同一文件夹内多封邮件的已读/标星标志（单事务，避免逐封 fsync）
    pub fn update_flags_batch(&self, account: &str, folder_raw: &str, uids: &[u32], unread: Option<bool>, flagged: Option<bool>) -> Result<()> {
        if uids.is_empty() {
            return Ok(());
        }
        // 两个标志同时给时合成一条 UPDATE：既少一次语句，也少一次触发器/索引开销
        let sql = match (unread, flagged) {
            (Some(_), Some(_)) => {
                "UPDATE mails SET unread = ?1, flagged = ?2 \
                 WHERE account = ?3 AND folder_raw = ?4 AND uid = ?5 AND (unread != ?1 OR flagged != ?2)"
            }
            (Some(_), None) => {
                "UPDATE mails SET unread = ?1 \
                 WHERE account = ?3 AND folder_raw = ?4 AND uid = ?5 AND unread != ?1"
            }
            (None, Some(_)) => {
                "UPDATE mails SET flagged = ?2 \
                 WHERE account = ?3 AND folder_raw = ?4 AND uid = ?5 AND flagged != ?2"
            }
            (None, None) => return Ok(()),
        };
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(sql)?;
            for uid in uids {
                // 未提供的标志以 0 占位，SQL 里不会引用对应参数
                stmt.execute(params![unread.unwrap_or(false) as i32, flagged.unwrap_or(false) as i32, account, folder_raw, uid])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// 批量删除/移走同一文件夹内多封邮件（单事务）
    pub fn delete_mails_batch(&self, account: &str, folder_raw: &str, uids: &[u32]) -> Result<()> {
        if uids.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "DELETE FROM mails WHERE account = ?1 AND folder_raw = ?2 AND uid = ?3",
            )?;
            for uid in uids {
                stmt.execute(params![account, folder_raw, uid])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// 应用增量同步顺带观测到的标志变化（可跨文件夹，单事务）
    pub fn apply_flag_updates(&self, account: &str, updates: &[(String, u32, bool, bool)]) -> Result<()> {
        if updates.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction()?;
        {
            // 只有标志真正变化才更新，否则每封邮件都会触发 mails_au 重建 FTS 索引
            let mut stmt = tx.prepare_cached(
                "UPDATE mails SET unread = ?1, flagged = ?2 \
                 WHERE account = ?3 AND folder_raw = ?4 AND uid = ?5 AND (unread != ?1 OR flagged != ?2)",
            )?;
            for (folder_raw, uid, unread, flagged) in updates {
                stmt.execute(params![*unread as i32, *flagged as i32, account, folder_raw, uid])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// 从缓存移除已删除/已移走的单封邮件（单元素委托给批量实现）
    pub fn delete_cached_mail(&self, account: &str, folder_raw: &str, uid: u32) -> Result<()> {
        self.delete_mails_batch(account, folder_raw, &[uid])
    }

    /// 缓存文件夹列表
    pub fn save_folders(&self, account: &str, folders: &[FolderInfo]) -> Result<()> {
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM folders WHERE account = ?1", params![account])?;
        {
            let mut stmt = tx.prepare_cached("INSERT INTO folders (account, raw_name, display_name, kind) VALUES (?1,?2,?3,?4)")?;
            for f in folders {
                stmt.execute(params![account, f.raw_name, f.display_name, f.kind.to_db_str()])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_folders(&self, account: &str) -> Result<Vec<FolderInfo>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare_cached("SELECT raw_name, display_name, kind FROM folders WHERE account = ?1")?;
        let rows = stmt.query_map(params![account], |r| {
            Ok(FolderInfo {
                raw_name: r.get(0)?,
                display_name: r.get(1)?,
                kind: FolderKind::from_db_str(&r.get::<_, String>(2)?),
            })
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    /// 本地草稿箱 CRUD
    pub fn save_draft(&self, id: Option<i64>, account: &str, mail: &OutgoingMail) -> Result<i64> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let now = Local::now().timestamp();
        let att: Vec<String> = mail.attachments.iter().map(|p| p.display().to_string()).collect();
        if let Some(existing_id) = id {
            conn.execute(
                "UPDATE drafts SET account=?1, to_json=?2, cc_json=?3, bcc_json=?4, subject=?5, body=?6, att_json=?7, in_reply_to=?8, updated_at=?9 WHERE id=?10",
                params![
                    account,
                    serde_json::to_string(&mail.to)?,
                    serde_json::to_string(&mail.cc)?,
                    serde_json::to_string(&mail.bcc)?,
                    mail.subject,
                    mail.body,
                    serde_json::to_string(&att)?,
                    mail.in_reply_to,
                    now,
                    existing_id
                ],
            )?;
            Ok(existing_id)
        } else {
            conn.execute(
                "INSERT INTO drafts (account, to_json, cc_json, bcc_json, subject, body, att_json, in_reply_to, updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![
                    account,
                    serde_json::to_string(&mail.to)?,
                    serde_json::to_string(&mail.cc)?,
                    serde_json::to_string(&mail.bcc)?,
                    mail.subject,
                    mail.body,
                    serde_json::to_string(&att)?,
                    mail.in_reply_to,
                    now
                ],
            )?;
            Ok(conn.last_insert_rowid())
        }
    }

    pub fn list_drafts(&self) -> Result<Vec<SavedDraft>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare_cached(
            "SELECT id, account, to_json, cc_json, bcc_json, subject, body, att_json, in_reply_to, updated_at
             FROM drafts ORDER BY updated_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            let to: Vec<String> = serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default();
            let cc: Vec<String> = serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default();
            let bcc: Vec<String> = serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default();
            let att_s: Vec<String> = serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default();
            let in_reply_to: Option<String> = r.get(8)?;
            Ok(SavedDraft {
                id: r.get(0)?,
                account: r.get(1)?,
                mail: OutgoingMail {
                    to,
                    cc,
                    bcc,
                    subject: r.get(5)?,
                    body: r.get(6)?,
                    attachments: att_s.into_iter().map(PathBuf::from).collect(),
                    in_reply_to: in_reply_to.clone(),
                    references: in_reply_to,
                },
                updated_at: r.get(9)?,
            })
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    pub fn delete_draft(&self, id: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute("DELETE FROM drafts WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// 清理过期和超出配额的缓存邮件
    pub fn prune(&self, max_per_account: usize, max_days: i64) -> Result<usize> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut removed = 0usize;
        if max_days > 0 {
            let cutoff = (Local::now() - chrono::Duration::days(max_days)).timestamp();
            removed += conn.execute("DELETE FROM mails WHERE date_ts < ?1", params![cutoff])?;
        }
        if max_per_account > 0 {
            let mut stmt = conn.prepare_cached("SELECT DISTINCT account FROM mails")?;
            let accts: Vec<String> = stmt.query_map([], |r| r.get(0))?.filter_map(|r| r.ok()).collect();
            for a in accts {
                removed += conn.execute(
                    "DELETE FROM mails WHERE account = ?1 AND rowid_id NOT IN (
                        SELECT rowid_id FROM mails WHERE account = ?1 ORDER BY date_ts DESC LIMIT ?2
                     )",
                    params![a, max_per_account as i64],
                )?;
            }
        }
        let _ = conn.execute_batch("PRAGMA optimize;");
        Ok(removed)
    }

    pub fn clear_all(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute_batch("DELETE FROM mails; DELETE FROM sync_state; DELETE FROM folders; VACUUM;")?;
        Ok(())
    }

    /// 提取历史收发件人作为联系人补全列表（按出现频率与最近时间排序）
    pub fn list_known_contacts(&self, query: Option<&str>, limit: usize) -> Result<Vec<(String, Option<String>, usize)>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut counts: HashMap<String, (Option<String>, usize, i64)> = HashMap::new();
        {
            let mut stmt = conn.prepare_cached("SELECT from_email, from_name, to_json, date_ts FROM mails ORDER BY date_ts DESC LIMIT 2000")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?;
            for row in rows.flatten() {
                let (from_email, from_name, to_json, ts) = row;
                let mut add = |email: String, name: Option<String>| {
                    let key = email.trim().to_ascii_lowercase();
                    if !key.contains('@') || key.contains("noreply") || key.contains("no-reply") {
                        return;
                    }
                    counts
                        .entry(key)
                        .and_modify(|e| {
                            if e.0.is_none() && name.is_some() {
                                e.0 = name.clone();
                            }
                            e.1 += 1;
                            if ts > e.2 {
                                e.2 = ts;
                            }
                        })
                        .or_insert((name, 1, ts));
                };
                add(from_email, from_name);
                if let Ok(tos) = serde_json::from_str::<Vec<Address>>(&to_json) {
                    for a in tos {
                        add(a.email, a.name);
                    }
                }
            }
        }
        let q_low = query.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
        let mut list: Vec<(String, Option<String>, usize, i64)> = counts
            .into_iter()
            .filter(|(email, (name, _, _))| match &q_low {
                None => true,
                Some(q) => email.contains(q) || name.as_deref().unwrap_or("").to_ascii_lowercase().contains(q),
            })
            .map(|(email, (name, cnt, ts))| (email, name, cnt, ts))
            .collect();
        list.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.3.cmp(&a.3)));
        Ok(list.into_iter().take(limit).map(|(e, n, c, _)| (e, n, c)).collect())
    }

    pub fn stats(&self) -> Result<CacheStats> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let total_mails: i64 = conn.query_row("SELECT COUNT(*) FROM mails", [], |r| r.get(0)).optional()?.unwrap_or(0);
        let drafts: i64 = conn.query_row("SELECT COUNT(*) FROM drafts", [], |r| r.get(0)).optional()?.unwrap_or(0);
        let mut stmt = conn.prepare_cached("SELECT account, COUNT(*) FROM mails GROUP BY account ORDER BY COUNT(*) DESC")?;
        let per_account: Vec<(String, usize)> = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize)))?
            .filter_map(|r| r.ok())
            .collect();
        let bytes = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        Ok(CacheStats {
            path: self.path.clone(),
            bytes,
            total_mails: total_mails as usize,
            drafts: drafts as usize,
            per_account,
        })
    }
}

fn row_to_mail_light(r: &rusqlite::Row<'_>) -> rusqlite::Result<Mail> {
    let ts: i64 = r.get(6)?;
    let date = Local.timestamp_opt(ts, 0).single().unwrap_or_else(Local::now);
    let to: Vec<Address> = serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_default();
    let links: Vec<Link> = serde_json::from_str(&r.get::<_, String>(14)?).unwrap_or_default();
    let attachments: Vec<AttachmentMeta> = serde_json::from_str(&r.get::<_, String>(15)?).unwrap_or_default();
    let codes: Vec<Scored<String>> = serde_json::from_str(&r.get::<_, String>(19)?).unwrap_or_default();
    let vlink_s: Option<String> = r.get(20)?;
    let verify_link: Option<Scored<Link>> = vlink_s.and_then(|s| serde_json::from_str(&s).ok());
    let in_reply_to: Option<String> = r.get(21).unwrap_or(None);
    let refs_s: String = r.get(22).unwrap_or_else(|_| "[]".into());
    let references: Vec<String> = serde_json::from_str(&refs_s).unwrap_or_default();
    let truncated: bool = r.get::<_, i32>(23).unwrap_or(0) != 0;
    let has_html: bool = r.get::<_, i32>(12).unwrap_or(0) != 0;
    Ok(Mail {
        account: r.get(0)?,
        folder_raw: r.get(1)?,
        folder: FolderKind::from_db_str(&r.get::<_, String>(2)?),
        uid: r.get(3)?,
        uidvalidity: r.get(4)?,
        message_id: r.get(5)?,
        in_reply_to,
        references,
        date,
        from: Address { name: r.get(7)?, email: r.get(8)? },
        to,
        subject: r.get(10)?,
        body: r.get(11)?,
        truncated,
        emphasis: vec![],
        raw_html: None,
        has_html,
        raw_headers: String::new(),
        links,
        attachments,
        unread: r.get::<_, i32>(16)? != 0,
        flagged: r.get::<_, i32>(17)? != 0,
        service: r.get(18)?,
        codes,
        verify_link,
    })
}

/// 按 UTF-8 字符边界零拷贝截断至不超过 `max_bytes` 字节。
fn truncate_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn sanitize_fts5(input: &str) -> String {
    input
        .split_whitespace()
        .filter(|w| !w.contains(':'))
        .map(|w| {
            let clean = w.replace('"', "");
            format!("\"{clean}\"")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// 判断现有 mails_au 触发器是否需要迁移为「仅索引列变更才重建」的新版本。
/// 新库在建表批次里已用 CREATE TRIGGER IF NOT EXISTS 建好，因此查不到时无需迁移。
fn mails_au_needs_migration(conn: &Connection) -> Result<bool> {
    let sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'mails_au'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    Ok(match sql {
        None => false,
        Some(def) => !def.to_ascii_uppercase().contains("AFTER UPDATE OF"),
    })
}

/// 把旧版 mails_au（AFTER UPDATE，任意列变更都重建 FTS）迁移到新定义。
///
/// 平时只是一次只读查询，不申请写锁；只有确实需要迁移时，
/// 才用 BEGIN IMMEDIATE 拿写锁并在事务内二次确认，避免多进程并发打开
/// 时交错执行 DDL 而报 `trigger mails_au already exists`。
fn migrate_mails_au_if_needed(conn: &mut Connection) -> Result<()> {
    if !mails_au_needs_migration(conn)? {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    // 拿到写锁后重新检查：可能已被另一个进程迁移完成
    if mails_au_needs_migration(&tx)? {
        tx.execute_batch(
            r#"
            DROP TRIGGER IF EXISTS mails_au;
            CREATE TRIGGER IF NOT EXISTS mails_au AFTER UPDATE OF subject, body, from_email, from_name, service ON mails BEGIN
                INSERT INTO mails_fts(mails_fts, rowid, subject, body, from_email, from_name, service)
                VALUES ('delete', old.rowid_id, old.subject, old.body, old.from_email, COALESCE(old.from_name,''), COALESCE(old.service,''));
                INSERT INTO mails_fts(rowid, subject, body, from_email, from_name, service)
                VALUES (new.rowid_id, new.subject, new.body, new.from_email, COALESCE(new.from_name,''), COALESCE(new.service,''));
            END;
            "#,
        )?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mail::parse::parse_raw;

    #[test]
    fn sqlite_cache_fts_and_drafts() {
        let p = std::env::temp_dir().join(format!("mcode-db-{}.db", std::process::id()));
        let db = CacheDb::open(&p).unwrap();

        let eml = b"From: OpenAI <noreply@tm.openai.com>\r\nTo: u@gmail.com\r\nSubject: Your code is 482913\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<b>Use 482913 to sign in.</b>";
        let m = parse_raw("g-95", FolderKind::Inbox, "INBOX", 42, 100, true, false, None, eml);
        db.upsert_mails(&[m]).unwrap();

        let loaded = db.load_mails("g-95", None, 20).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].top_code(), Some("482913"));
        // 轻量加载不把 raw_html / raw_headers 塞进内存，但标记 has_html 并支持 0.05ms 按需读取
        assert!(loaded[0].has_html);
        assert!(loaded[0].raw_html.is_none());
        assert!(loaded[0].raw_headers.is_empty());
        let html = db.load_raw_html("g-95", "INBOX", 42).unwrap();
        assert!(html.as_deref().unwrap_or("").contains("482913"));
        let hdrs = db.load_raw_headers("g-95", "INBOX", 42).unwrap();
        assert!(hdrs.as_deref().unwrap_or("").contains("OpenAI"));

        let hits = db.search_fts(&["g-95".into()], "482913", 10).unwrap();
        assert_eq!(hits.len(), 1);

        db.update_flags("g-95", "INBOX", 42, Some(false), Some(true)).unwrap();
        let loaded = db.load_mails("g-95", None, 20).unwrap();
        assert!(!loaded[0].unread);
        assert!(loaded[0].flagged);

        // 草稿保存与读取
        let did = db
            .save_draft(None, "g-95", &OutgoingMail { to: vec!["a@b.com".into()], subject: "草稿".into(), body: "正文".into(), ..Default::default() })
            .unwrap();
        let drafts = db.list_drafts().unwrap();
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].id, did);
        db.delete_draft(did).unwrap();
        assert!(db.list_drafts().unwrap().is_empty());

        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(p.with_extension("db-wal"));
        let _ = std::fs::remove_file(p.with_extension("db-shm"));
    }

    /// 独立临时库：每个测试用不同文件名，避免并行执行时互相踩库
    fn temp_db(tag: &str) -> (CacheDb, std::path::PathBuf) {
        let p = std::env::temp_dir().join(format!("mcode-db-{}-{}.db", std::process::id(), tag));
        let _ = std::fs::remove_file(&p);
        let db = CacheDb::open(&p).unwrap();
        (db, p)
    }

    fn cleanup(p: &std::path::Path) {
        let _ = std::fs::remove_file(p);
        let _ = std::fs::remove_file(p.with_extension("db-wal"));
        let _ = std::fs::remove_file(p.with_extension("db-shm"));
    }

    fn mk_mail(account: &str, kind: FolderKind, folder: &str, uid: u32, subject: &str, ts: i64) -> Mail {
        let raw = format!("From: a@x.com\r\nTo: u@x.com\r\nSubject: {subject}\r\n\r\nbody {uid}");
        let date = chrono::Local.timestamp_opt(1_700_000_000 + ts, 0).single();
        parse_raw(account, kind, folder, uid, 7, true, false, date, raw.as_bytes())
    }

    /// 删除必须精确命中 (account, folder_raw, uid) 三元组，不能误伤同账号其他文件夹或其他账号
    #[test]
    fn delete_cached_mail_only_touches_target_row() {
        let (db, p) = temp_db("delete-scope");
        db.upsert_mails(&[
            mk_mail("qq", FolderKind::Inbox, "INBOX", 1, "inbox-1", 1),
            mk_mail("qq", FolderKind::Inbox, "INBOX", 2, "inbox-2", 2),
            mk_mail("qq", FolderKind::Sent, "Sent", 1, "sent-1", 3),
            mk_mail("g-95", FolderKind::Inbox, "INBOX", 1, "other-account", 4),
        ])
        .unwrap();

        db.delete_cached_mail("qq", "INBOX", 1).unwrap();

        let qq_inbox = db.load_mails("qq", Some("INBOX"), 100).unwrap();
        assert_eq!(qq_inbox.len(), 1, "INBOX 应只剩 uid=2");
        assert_eq!(qq_inbox[0].uid, 2);
        let qq_sent = db.load_mails("qq", Some("Sent"), 100).unwrap();
        assert_eq!(qq_sent.len(), 1, "Sent 文件夹不应被波及");
        assert_eq!(qq_sent[0].uid, 1);
        let other = db.load_mails("g-95", Some("INBOX"), 100).unwrap();
        assert_eq!(other.len(), 1, "其他账号不应被波及");
        let qq_all = db.load_mails("qq", None, 100).unwrap();
        assert!(qq_all.iter().all(|m| !(m.folder_raw == "INBOX" && m.uid == 1)), "已删除的 uid 不应残留");
        cleanup(&p);
    }

    /// 更新标志同样按三元组隔离；unread / flagged 互不覆盖
    #[test]
    fn update_flags_isolated_by_account_and_folder() {
        let (db, p) = temp_db("flags-scope");
        db.upsert_mails(&[
            mk_mail("qq", FolderKind::Inbox, "INBOX", 1, "target", 1),
            mk_mail("qq", FolderKind::Inbox, "INBOX", 2, "same-folder", 2),
            mk_mail("qq", FolderKind::Sent, "Sent", 1, "other-folder", 3),
        ])
        .unwrap();
        db.update_flags("qq", "INBOX", 1, None, Some(true)).unwrap();

        db.update_flags("qq", "INBOX", 1, Some(false), None).unwrap();
        let inbox = db.load_mails("qq", Some("INBOX"), 100).unwrap();
        let target = inbox.iter().find(|m| m.uid == 1).unwrap();
        let sibling = inbox.iter().find(|m| m.uid == 2).unwrap();
        assert!(!target.unread, "目标行应标为已读");
        assert!(target.flagged, "只改 unread 时 flagged 应保持原值");
        assert!(sibling.unread, "同文件夹其他行不应变化");

        let sent = db.load_mails("qq", Some("Sent"), 100).unwrap();
        assert!(sent[0].unread && !sent[0].flagged, "其他文件夹不应被波及");
        cleanup(&p);
    }

    /// 缓存加载按时间倒序并遵守 limit
    #[test]
    fn load_mails_orders_newest_first_and_respects_limit() {
        let (db, p) = temp_db("order-limit");
        db.upsert_mails(&[
            mk_mail("qq", FolderKind::Inbox, "INBOX", 1, "oldest", 0),
            mk_mail("qq", FolderKind::Inbox, "INBOX", 2, "newest", 200),
            mk_mail("qq", FolderKind::Inbox, "INBOX", 3, "middle", 100),
        ])
        .unwrap();

        let top2 = db.load_mails("qq", Some("INBOX"), 2).unwrap();
        assert_eq!(top2.len(), 2);
        assert_eq!(top2[0].subject, "newest");
        assert_eq!(top2[1].subject, "middle");
        cleanup(&p);
    }

    /// 批量标标志/删除结果需与逐封调用完全一致，且不波及其他文件夹
    #[test]
    fn batch_flags_and_delete_match_single_row_semantics() {
        let (db, p) = temp_db("batch-ops");
        let mut mails: Vec<Mail> = (1..=200)
            .map(|uid| mk_mail("qq", FolderKind::Inbox, "INBOX", uid, &format!("m{uid}"), uid as i64))
            .collect();
        mails.push(mk_mail("qq", FolderKind::Sent, "Sent", 1, "sent", 500));
        db.upsert_mails(&mails).unwrap();

        let uids: Vec<u32> = (1..=200).collect();
        db.update_flags_batch("qq", "INBOX", &uids, Some(false), Some(true)).unwrap();
        let inbox = db.load_mails("qq", Some("INBOX"), 500).unwrap();
        assert_eq!(inbox.len(), 200);
        assert!(inbox.iter().all(|m| !m.unread && m.flagged), "200 行应全部标已读并标星");
        let sent = db.load_mails("qq", Some("Sent"), 10).unwrap();
        assert!(sent[0].unread && !sent[0].flagged, "其他文件夹不应被波及");

        db.delete_mails_batch("qq", "INBOX", &uids).unwrap();
        assert!(db.load_mails("qq", Some("INBOX"), 500).unwrap().is_empty());
        assert_eq!(db.load_mails("qq", Some("Sent"), 10).unwrap().len(), 1);

        // 空列表应为无操作而不是报错
        db.delete_mails_batch("qq", "INBOX", &[]).unwrap();
        db.update_flags_batch("qq", "INBOX", &[], Some(true), None).unwrap();
        cleanup(&p);
    }

    /// 增量同步观测到的标志变更可跨文件夹一次事务写入
    #[test]
    fn apply_flag_updates_crosses_folders() {
        let (db, p) = temp_db("flag-updates");
        db.upsert_mails(&[
            mk_mail("qq", FolderKind::Inbox, "INBOX", 1, "a", 1),
            mk_mail("qq", FolderKind::Inbox, "INBOX", 2, "b", 2),
            mk_mail("qq", FolderKind::Sent, "Sent", 1, "c", 3),
        ])
        .unwrap();

        db.apply_flag_updates(
            "qq",
            &[
                ("INBOX".to_string(), 1, false, true),
                ("Sent".to_string(), 1, false, false),
            ],
        )
        .unwrap();

        let inbox = db.load_mails("qq", Some("INBOX"), 50).unwrap();
        let first = inbox.iter().find(|m| m.uid == 1).unwrap();
        let second = inbox.iter().find(|m| m.uid == 2).unwrap();
        assert!(!first.unread && first.flagged);
        assert!(second.unread && !second.flagged, "未列出的行不应变化");
        let sent = db.load_mails("qq", Some("Sent"), 10).unwrap();
        assert!(!sent[0].unread && !sent[0].flagged, "跨文件夹的更新应生效");
        cleanup(&p);
    }

    fn trigger_sql(db: &CacheDb) -> Option<String> {
        db.conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'mails_au'",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap()
    }

    fn schema_version(path: &std::path::Path) -> i64 {
        let conn = Connection::open(path).unwrap();
        conn.query_row("PRAGMA schema_version", [], |row| row.get(0)).unwrap()
    }

    /// 旧版 mails_au（不带 OF 列）在再次 open 时自动迁移到新定义
    #[test]
    fn migrates_legacy_mails_au_trigger_on_open() {
        let (db, p) = temp_db("au-migrate");
        // 还原成旧版触发器：任意 UPDATE 都会重建 FTS
        db.conn
            .lock()
            .unwrap()
            .execute_batch(
                r#"
                DROP TRIGGER mails_au;
                CREATE TRIGGER mails_au AFTER UPDATE ON mails BEGIN
                    INSERT INTO mails_fts(mails_fts, rowid, subject, body, from_email, from_name, service)
                    VALUES ('delete', old.rowid_id, old.subject, old.body, old.from_email, COALESCE(old.from_name,''), COALESCE(old.service,''));
                    INSERT INTO mails_fts(rowid, subject, body, from_email, from_name, service)
                    VALUES (new.rowid_id, new.subject, new.body, new.from_email, COALESCE(new.from_name,''), COALESCE(new.service,''));
                END;
                "#,
            )
            .unwrap();
        assert!(!trigger_sql(&db).unwrap().to_ascii_uppercase().contains("AFTER UPDATE OF"));
        drop(db);

        let reopened = CacheDb::open(&p).unwrap();
        let def = trigger_sql(&reopened).expect("触发器应存在");
        assert!(
            def.to_ascii_uppercase().contains("AFTER UPDATE OF"),
            "旧触发器应在 open 时被迁移：{def}"
        );
        // 迁移后标已读不应重建 FTS：搜索仍能命中原始正文
        let m = mk_mail("qq", FolderKind::Inbox, "INBOX", 1, "code 482913", 1);
        reopened.upsert_mails(&[m]).unwrap();
        reopened.update_flags("qq", "INBOX", 1, Some(false), None).unwrap();
        let hits = reopened.search_fts(&["qq".to_string()], "482913", 10).unwrap();
        assert_eq!(hits.len(), 1, "标志更新不应破坏 FTS 索引");
        drop(reopened);
        cleanup(&p);
    }

    /// 新库重复打开不做 DDL：schema_version 不再增长
    #[test]
    fn reopen_does_not_bump_schema_version() {
        let (db, p) = temp_db("schema-version");
        drop(db);
        let v1 = schema_version(&p);

        for _ in 0..3 {
            let db = CacheDb::open(&p).unwrap();
            drop(db);
        }
        let v2 = schema_version(&p);
        assert_eq!(v1, v2, "重复打开不应修改 schema（{v1} -> {v2}）");
        cleanup(&p);
    }

    /// 多线程并发打开同一个库不应因触发器重建而报错
    #[test]
    fn concurrent_open_after_legacy_trigger_is_safe() {
        let (db, p) = temp_db("au-concurrent");
        db.conn
            .lock()
            .unwrap()
            .execute_batch(
                r#"
                DROP TRIGGER mails_au;
                CREATE TRIGGER mails_au AFTER UPDATE ON mails BEGIN
                    INSERT INTO mails_fts(mails_fts, rowid, subject, body, from_email, from_name, service)
                    VALUES ('delete', old.rowid_id, old.subject, old.body, old.from_email, COALESCE(old.from_name,''), COALESCE(old.service,''));
                    INSERT INTO mails_fts(rowid, subject, body, from_email, from_name, service)
                    VALUES (new.rowid_id, new.subject, new.body, new.from_email, COALESCE(new.from_name,''), COALESCE(new.service,''));
                END;
                "#,
            )
            .unwrap();
        drop(db);

        let handles: Vec<_> = (0..8)
            .map(|_| {
                let p = p.clone();
                std::thread::spawn(move || CacheDb::open(&p).map(|_| ()))
            })
            .collect();
        for h in handles {
            h.join().unwrap().expect("并发 open 不应失败");
        }
        cleanup(&p);
    }

    #[test]
    fn truncate_bytes_respects_utf8_boundaries() {
        assert_eq!(truncate_bytes("hello", 10), "hello");
        assert_eq!(truncate_bytes("hello", 5), "hello");
        assert_eq!(truncate_bytes("hello", 3), "hel");
        // 每个中文字符占 3 字节，截断位置落在字符中间时应回退到完整字符边界
        assert_eq!(truncate_bytes("你好世界", 6), "你好");
        assert_eq!(truncate_bytes("你好世界", 7), "你好");
        assert_eq!(truncate_bytes("你好世界", 8), "你好");
        assert_eq!(truncate_bytes("你好世界", 2), "");
    }

    #[test]
    fn search_fts_supports_cjk_substrings_and_escapes_wildcards() {
        let (db, p) = temp_db("cjk-search");
        let m1 = parse_raw(
            "qq",
            FolderKind::Inbox,
            "INBOX",
            1,
            7,
            true,
            false,
            None,
            b"From: OpenAI <no-reply@openai.com>\r\nTo: u@qq.com\r\nSubject: login\r\n\r\n\xe6\x82\xa8\xe7\x9a\x84\xe9\xaa\x8c\xe8\xaf\x81\xe7\xa0\x81\xe6\x98\xaf 654321",
        );
        let m2 = parse_raw(
            "qq",
            FolderKind::Inbox,
            "INBOX",
            2,
            7,
            true,
            false,
            None,
            b"From: Bank <no-reply@bank.com>\r\nTo: u@qq.com\r\nSubject: bill\r\n\r\n\xe6\x9c\xac\xe6\x9c\x88\xe8\xb4\xa6\xe5\x8d\x95 100% \xe5\xb7\xb2\xe7\xbb\x93\xe6\xb8\x85",
        );
        db.upsert_mails(&[m1, m2]).unwrap();

        let hits = db.search_fts(&["qq".into()], "验证码", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].uid, 1);

        let hits_multi = db.search_fts(&["qq".into()], "验证码 654321", 10).unwrap();
        assert_eq!(hits_multi.len(), 1);
        assert_eq!(hits_multi[0].uid, 1);

        let hits_ascii = db.search_fts(&["qq".into()], "654321", 10).unwrap();
        assert_eq!(hits_ascii.len(), 1);
        assert_eq!(hits_ascii[0].uid, 1);

        // `%` 不应被当作通配符误匹配全部邮件
        let hits_pct = db.search_fts(&["qq".into()], "账单 100%", 10).unwrap();
        assert_eq!(hits_pct.len(), 1);
        assert_eq!(hits_pct[0].uid, 2);

        cleanup(&p);
    }

    #[test]
    fn acct_kind_date_index_exists() {
        let (db, p) = temp_db("idx-kind-date");
        let exists: i64 = db
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_mails_acct_kind_date'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(exists, 1);
        cleanup(&p);
    }
}
