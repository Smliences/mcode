//! IMAP IDLE 实时推送监听（支持 IDLE 的服务器 <1s 感知新邮件，不支持的返回 Unsupported 交由轮询兜底）。

use std::time::Duration;

use anyhow::Result;
use async_imap::extensions::idle::IdleResponse;

use super::conn::connect;
use crate::account::Account;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleOutcome {
    /// 服务器推送了邮箱变更（如新邮件 EXISTS）
    Changed,
    /// 本轮 IDLE 超时（正常保活续期）
    Timeout,
    /// 服务器不支持 IDLE，改用轮询
    Unsupported,
}

/// 建立一条独立 IDLE 连接等待最多 `wait_for`（建议 ≤ 10 分钟保活）。
/// 当服务器确认进入 IDLE 监听状态后会立刻触发 `on_active` 回调。
pub async fn wait_idle_once<F>(
    acct: &Account,
    password: &str,
    conn_timeout: Duration,
    wait_for: Duration,
    on_active: F,
) -> Result<IdleOutcome>
where
    F: FnOnce(),
{
    let mut session = match tokio::time::timeout(conn_timeout, connect(acct, password)).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return Err(e),
        Err(_) => anyhow::bail!("IDLE 连接超时"),
    };

    let caps = session.capabilities().await?;
    if !caps.has_str("IDLE") {
        let _ = session.logout().await;
        return Ok(IdleOutcome::Unsupported);
    }

    session.examine("INBOX").await?;
    let mut handle = session.idle();
    handle.init().await?;
    on_active();
    let (fut, _stop) = handle.wait_with_timeout(wait_for);
    let resp = fut.await?;
    let mut session = handle.done().await?;
    let _ = tokio::time::timeout(Duration::from_secs(2), session.logout()).await;

    match resp {
        IdleResponse::NewData(_) => Ok(IdleOutcome::Changed),
        IdleResponse::Timeout | IdleResponse::ManualInterrupt => Ok(IdleOutcome::Timeout),
    }
}
