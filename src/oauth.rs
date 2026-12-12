//! OAuth2 Device Code Flow 与 Token 自动刷新（用于 Outlook / Office 365 等要求 XOAUTH2 的邮箱）。
//! 零额外 HTTP crate 依赖：直接复用 `imap::conn` 的 TCP/SOCKS5/HTTP 代理与 TLS 通道。

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::account::{Account, Proxy};
use crate::imap::conn::{base64_bytes, tcp_connect_to, tls_wrap};

/// 默认公开原生客户端 ID（用户也可在 [[account]] 里通过 oauth_client_id 覆盖）
const DEFAULT_MS_CLIENT_ID: &str = "9e5f94bc-e8a4-4e73-b8be-63364c29d753";
const DEFAULT_MS_TENANT: &str = "common";
const DEFAULT_MS_SCOPE: &str = "offline_access https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Unix 秒级过期时间戳
    pub expires_at: u64,
    pub token_type: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DeviceCodeResp {
    device_code: String,
    user_code: String,
    verification_uri: String,
    #[serde(default = "default_interval")]
    interval: u64,
    #[serde(default = "default_expires")]
    expires_in: u64,
    message: Option<String>,
}

fn default_interval() -> u64 {
    5
}
fn default_expires() -> u64 {
    900
}

#[derive(Debug, Deserialize)]
struct TokenResp {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
    token_type: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

pub fn token_path(account_id: &str) -> PathBuf {
    let dir = crate::config::config_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".config/mcode"))
        .join("tokens");
    dir.join(format!("{account_id}.json"))
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 构造 RFC 7628 / Google / Microsoft XOAUTH2 认证串（未 base64 编码）
pub fn xoauth2_raw(user: &str, access_token: &str) -> String {
    format!("user={user}\x01auth=Bearer {access_token}\x01\x01")
}

/// 构造已 base64 编码的 XOAUTH2 字符串（供 SMTP AUTH XOAUTH2 使用）
pub fn xoauth2_b64(user: &str, access_token: &str) -> String {
    base64_bytes(xoauth2_raw(user, access_token).as_bytes())
}

pub fn load_token(account_id: &str) -> Result<StoredToken> {
    let path = token_path(account_id);
    let text = std::fs::read_to_string(&path).with_context(|| {
        format!(
            "账号 {account_id} 尚未完成 OAuth2 授权（缺少 {}），请先运行：mcode account auth {account_id}",
            path.display()
        )
    })?;
    serde_json::from_str(&text).with_context(|| format!("解析 OAuth2 令牌失败：{}", path.display()))
}

pub fn save_token(account_id: &str, tok: &StoredToken) -> Result<PathBuf> {
    let path = token_path(account_id);
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    let json = serde_json::to_string_pretty(tok)?;
    std::fs::write(&path, json)?;
    crate::config::chmod600(&path);
    Ok(path)
}

/// 获取当前有效的 access_token；若即将过期（< 120s）则自动用 refresh_token 静默续期。
pub async fn get_valid_access_token(acct: &Account, timeout: Duration) -> Result<String> {
    let tok = load_token(&acct.id)?;
    if tok.expires_at > now_unix().saturating_add(120) && !tok.access_token.is_empty() {
        return Ok(tok.access_token);
    }
    let refresh = tok.refresh_token.as_deref().ok_or_else(|| {
        anyhow!("账号 {} 的 OAuth2 令牌已过期且无 refresh_token，请重新运行：mcode account auth {}", acct.id, acct.id)
    })?;
    let renewed = refresh_ms_token(acct, refresh, timeout).await?;
    save_token(&acct.id, &renewed)?;
    Ok(renewed.access_token)
}

/// 交互式执行 Microsoft OAuth2 Device Code Flow，完成后保存令牌到本地
pub async fn authorize_device_flow(acct: &Account, timeout: Duration) -> Result<PathBuf> {
    let client_id = acct.oauth_client_id.as_deref().unwrap_or(DEFAULT_MS_CLIENT_ID);
    let tenant = acct.oauth_tenant.as_deref().unwrap_or(DEFAULT_MS_TENANT);
    let host = "login.microsoftonline.com";

    let dc_path = format!("/{tenant}/oauth2/v2.0/devicecode");
    let form = encode_form(&[("client_id", client_id), ("scope", DEFAULT_MS_SCOPE)]);
    let raw = https_post_form(acct.proxy.as_ref(), host, &dc_path, &form, timeout).await?;
    let dc: DeviceCodeResp = serde_json::from_str(&raw).with_context(|| format!("解析设备码响应失败：{raw}"))?;

    if let Some(msg) = &dc.message {
        eprintln!("\n{msg}\n");
    } else {
        eprintln!("\n请在浏览器打开：{}", dc.verification_uri);
        eprintln!("并输入授权码：{}\n", dc.user_code);
    }
    let _ = crate::sys::copy_clipboard(&dc.user_code);
    eprintln!("（授权码 {} 已复制到剪贴板，等待浏览器确认中...）", dc.user_code);

    let tok_path = format!("/{tenant}/oauth2/v2.0/token");
    let poll_interval = Duration::from_secs(dc.interval.max(3));
    let deadline = now_unix().saturating_add(dc.expires_in.min(900));

    loop {
        if now_unix() >= deadline {
            bail!("设备码授权超时，请重新执行 mcode account auth {}", acct.id);
        }
        tokio::time::sleep(poll_interval).await;
        let poll_form = encode_form(&[
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("client_id", client_id),
            ("device_code", &dc.device_code),
        ]);
        let body = https_post_form(acct.proxy.as_ref(), host, &tok_path, &poll_form, timeout).await?;
        let tr: TokenResp = serde_json::from_str(&body).with_context(|| format!("解析令牌响应失败：{body}"))?;
        if let Some(at) = tr.access_token {
            let stored = StoredToken {
                access_token: at,
                refresh_token: tr.refresh_token,
                expires_at: now_unix().saturating_add(tr.expires_in.unwrap_or(3600)),
                token_type: tr.token_type,
            };
            return save_token(&acct.id, &stored);
        }
        match tr.error.as_deref() {
            Some("authorization_pending") | Some("slow_down") => continue,
            Some(err) => {
                let desc = tr.error_description.unwrap_or_default();
                bail!("OAuth2 授权失败（{err}）：{desc}");
            }
            None => bail!("OAuth2 返回异常：{body}"),
        }
    }
}

async fn refresh_ms_token(acct: &Account, refresh_token: &str, timeout: Duration) -> Result<StoredToken> {
    let client_id = acct.oauth_client_id.as_deref().unwrap_or(DEFAULT_MS_CLIENT_ID);
    let tenant = acct.oauth_tenant.as_deref().unwrap_or(DEFAULT_MS_TENANT);
    let path = format!("/{tenant}/oauth2/v2.0/token");
    let form = encode_form(&[
        ("grant_type", "refresh_token"),
        ("client_id", client_id),
        ("refresh_token", refresh_token),
        ("scope", DEFAULT_MS_SCOPE),
    ]);
    let body = https_post_form(acct.proxy.as_ref(), "login.microsoftonline.com", &path, &form, timeout).await?;
    let tr: TokenResp = serde_json::from_str(&body).with_context(|| format!("刷新 OAuth2 令牌响应解析失败：{body}"))?;
    if let Some(at) = tr.access_token {
        Ok(StoredToken {
            access_token: at,
            refresh_token: tr.refresh_token.or_else(|| Some(refresh_token.to_string())),
            expires_at: now_unix().saturating_add(tr.expires_in.unwrap_or(3600)),
            token_type: tr.token_type,
        })
    } else {
        let err = tr.error.unwrap_or_else(|| "unknown".into());
        let desc = tr.error_description.unwrap_or_default();
        bail!("刷新 OAuth2 令牌失败（{err}）：{desc}；请重新运行 mcode account auth {}", acct.id);
    }
}

fn encode_form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                utf8_percent_encode(k, NON_ALPHANUMERIC),
                utf8_percent_encode(v, NON_ALPHANUMERIC)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

async fn https_post_form(proxy: Option<&Proxy>, host: &str, path: &str, form_body: &str, timeout: Duration) -> Result<String> {
    let fut = async {
        let tcp = tcp_connect_to(proxy, host, 443).await?;
        let mut tls = tls_wrap(tcp, host).await?;
        let req = format!(
            "POST {path} HTTP/1.1\r\n\
             Host: {host}\r\n\
             User-Agent: mcode/{}\r\n\
             Content-Type: application/x-www-form-urlencoded\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n\
             {form_body}",
            env!("CARGO_PKG_VERSION"),
            form_body.len()
        );
        tls.write_all(req.as_bytes()).await?;
        tls.flush().await?;
        let mut resp = Vec::with_capacity(4096);
        tls.read_to_end(&mut resp).await?;
        parse_http_body(&resp)
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r,
        Err(_) => bail!("OAuth2 HTTPS 请求超时（{}s）", timeout.as_secs()),
    }
}

fn parse_http_body(raw: &[u8]) -> Result<String> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("无效 HTTP 响应"))?;
    let head = String::from_utf8_lossy(&raw[..split]).to_ascii_lowercase();
    let body = &raw[split + 4..];
    if head.contains("transfer-encoding: chunked") {
        let decoded = decode_chunked(body)?;
        Ok(String::from_utf8_lossy(&decoded).into_owned())
    } else {
        Ok(String::from_utf8_lossy(body).into_owned())
    }
}

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let Some(pos) = data.windows(2).position(|w| w == b"\r\n") else { break };
        let len_hex = std::str::from_utf8(&data[..pos])?.split(';').next().unwrap_or("").trim();
        let len = usize::from_str_radix(len_hex, 16).unwrap_or(0);
        data = &data[pos + 2..];
        if len == 0 || data.len() < len {
            break;
        }
        out.extend_from_slice(&data[..len]);
        data = &data[len..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xoauth2_encoding() {
        let raw = xoauth2_raw("alice@outlook.com", "tok123");
        assert_eq!(raw, "user=alice@outlook.com\x01auth=Bearer tok123\x01\x01");
        let b64 = xoauth2_b64("alice@outlook.com", "tok123");
        assert!(!b64.is_empty());
    }

    #[test]
    fn parses_chunked_http() {
        let resp = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        assert_eq!(parse_http_body(resp).unwrap(), "hello world");
    }
}
