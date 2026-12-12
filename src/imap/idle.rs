//! IMAP IDLE 实时推送长连接复用：
//! 1. 建立一条独立连接并 EXAMINE INBOX；
//! 2. 收到服务器推送（NewData）时原地 DONE → **直接在同一条连接上增量拉取新邮件与 FLAGS**（省去代理+TLS+LOGIN 握手，~200ms 送达）→ 继续 IDLE；
//! 3. 300s 静默到期时原地 DONE → NOOP 探活 → 仍健康则继续同一条连接 IDLE，彻底免去无谓重连。

use std::time::Duration;

use anyhow::Result;
use async_imap::extensions::idle::IdleResponse;

use super::conn::connect;
use super::sync::{fetch_folder, FolderCursor, FolderTarget};
use crate::account::Account;
use crate::mail::{FolderKind, Mail};
use crate::store::SyncStateRow;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleLoopExit {
    /// 服务器不支持 IDLE，改由定时刷新兜底
    Unsupported,
    /// 调用方要求停止（如 TUI 退出）
    Stopped,
}

#[derive(Debug)]
pub struct IdleFetchBatch {
    pub mails: Vec<Mail>,
    pub cursor: FolderCursor,
    pub flag_updates: Vec<(String, u32, bool, bool)>,
}

/// 在单条持久 IMAP 连接上循环运行 IDLE，并在唤醒时原地拉取 INBOX 增量。
/// `on_fetched` 返回 `false` 表示接收端已关闭，立即优雅退出。
#[allow(clippy::too_many_arguments)]
pub async fn run_idle_session_loop<FActive, FFetched>(
    acct: &Account,
    password: &str,
    conn_timeout: Duration,
    wait_for: Duration,
    inbox_limit: u32,
    mut cached_state: Option<SyncStateRow>,
    mut on_active: FActive,
    mut on_fetched: FFetched,
) -> Result<IdleLoopExit>
where
    FActive: FnMut(),
    FFetched: FnMut(IdleFetchBatch) -> bool,
{
    let mut session = match tokio::time::timeout(conn_timeout, connect(acct, password)).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return Err(e),
        Err(_) => anyhow::bail!("IDLE 连接超时"),
    };

    let caps = session.capabilities().await?;
    if !caps.has_str("IDLE") {
        let _ = tokio::time::timeout(Duration::from_secs(2), session.logout()).await;
        return Ok(IdleLoopExit::Unsupported);
    }

    session.examine("INBOX").await?;
    let target = FolderTarget { raw_name: "INBOX".into(), kind: FolderKind::Inbox, limit: inbox_limit };

    loop {
        let mut handle = session.idle();
        handle.init().await?;
        on_active();
        let (fut, _stop) = handle.wait_with_timeout(wait_for);
        let resp = fut.await?;
        session = handle.done().await?;

        match resp {
            IdleResponse::NewData(_) => {
                // 原地复用同一条已登录连接直接拉取新邮件与最新 FLAGS（无需重新握手！）
                let fetch_res = tokio::time::timeout(
                    conn_timeout,
                    fetch_folder(&mut session, &acct.id, &target, None, None, cached_state.as_ref()),
                )
                .await;
                let (mails, cursor, flag_updates) = match fetch_res {
                    Ok(Ok(v)) => v,
                    Ok(Err(e)) => {
                        let _ = tokio::time::timeout(Duration::from_secs(2), session.logout()).await;
                        return Err(e);
                    }
                    Err(_) => {
                        let _ = tokio::time::timeout(Duration::from_secs(2), session.logout()).await;
                        anyhow::bail!("IDLE 原地拉信超时");
                    }
                };
                cached_state = Some(SyncStateRow {
                    uidvalidity: cursor.uidvalidity,
                    min_seq: cursor.min_seq,
                    max_uid: cursor.max_uid,
                    exists_count: cursor.exists,
                });
                if !on_fetched(IdleFetchBatch { mails, cursor, flag_updates }) {
                    let _ = tokio::time::timeout(Duration::from_secs(2), session.logout()).await;
                    return Ok(IdleLoopExit::Stopped);
                }
            }
            IdleResponse::Timeout | IdleResponse::ManualInterrupt => {
                // 保活探活：如果网络已半开断连，noop 会立刻报错触发外层重连
                match tokio::time::timeout(Duration::from_secs(10), session.noop()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => return Err(e.into()),
                    Err(_) => anyhow::bail!("IDLE 保活探活超时"),
                }
            }
        }
    }
}
