//! 连接层：TCP（直连 / SOCKS5 / HTTP CONNECT）→ TLS / STARTTLS → 登录 → IMAP ID

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use async_imap::{Client, Session};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use crate::account::provider::Tls;
use crate::account::{Account, AuthMode, Proxy, ProxyKind};

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send + fmt::Debug {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + fmt::Debug> Io for T {}

pub type Stream = Box<dyn Io>;
pub type ImapSession = Session<Stream>;

/// 面向用户的错误分类
#[derive(Debug, Clone)]
pub struct FriendlyError {
    pub short: String,
    pub detail: String,
}

impl fmt::Display for FriendlyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.detail.is_empty() || self.detail == self.short {
            write!(f, "{}", self.short)
        } else {
            write!(f, "{}（{}）", self.short, self.detail)
        }
    }
}

pub fn friendly(acct: &Account, err: &anyhow::Error) -> FriendlyError {
    let detail = format!("{err:#}");
    let low = detail.to_ascii_lowercase();
    let short = if low.contains("unsafe login") {
        "网易拒绝登录：没有发送 IMAP ID 或授权码不对".to_string()
    } else if low.contains("authenticationfailed") || low.contains("login failed") || low.contains("invalid credentials") || low.contains("authentication failed") || low.contains("login fail") || low.contains("password error") || low.contains("[auth]") {
        if acct.auth == AuthMode::OAuth2 {
            "OAuth2 认证失败：请重新运行 mcode account auth <id>".into()
        } else {
            match acct.provider_name() {
                "gmail" => "认证失败：应用专用密码失效或未开两步验证".into(),
                "outlook" => "认证失败：Outlook 请设 auth = \"oauth2\" 并运行 mcode account auth".into(),
                "qq" | "163" | "126" | "yeah" => "认证失败：授权码不对或 IMAP 未开启".into(),
                _ => "认证失败：用户名或密码不对".into(),
            }
        }
    } else if low.contains("凭据") || low.contains(".env") || low.contains("环境变量里都没有") || low.contains("钥匙串") || low.contains("1password") || low.contains("cmd: 凭据") {
        format!("凭据读取失败：{}", err.root_cause())
    } else if low.contains("proxy") || low.contains("代理") {
        match &acct.proxy {
            Some(p) => format!("代理 {} 连不上（代理客户端开着吗？）", p.display()),
            None => "代理连接失败".into(),
        }
    } else if low.contains("timed out") || low.contains("超时") || low.contains("deadline") {
        "超时".into()
    } else if low.contains("dns") || low.contains("lookup") || low.contains("nodename") {
        "域名解析失败".into()
    } else if low.contains("connection refused") {
        "连接被拒绝".into()
    } else if low.contains("tls") || low.contains("certificate") || low.contains("handshake") {
        "TLS 握手失败".into()
    } else {
        err.root_cause().to_string()
    };
    FriendlyError { short, detail }
}

pub(crate) async fn tcp_connect_to(proxy: Option<&Proxy>, host: &str, port: u16) -> Result<Stream> {
    match proxy {
        None => {
            let s = TcpStream::connect((host, port))
                .await
                .with_context(|| format!("连接 {host}:{port}"))?;
            s.set_nodelay(true).ok();
            Ok(Box::new(s))
        }
        Some(p) => proxy_connect(p, host, port).await,
    }
}

async fn tcp_connect(acct: &Account) -> Result<Stream> {
    tcp_connect_to(acct.proxy.as_ref(), &acct.host, acct.port).await
}

async fn proxy_connect(p: &Proxy, host: &str, port: u16) -> Result<Stream> {
    let proxy_addr = (p.host.as_str(), p.port);
    match p.kind {
        ProxyKind::Socks5 => {
            let s = match &p.auth {
                None => tokio_socks::tcp::Socks5Stream::connect(proxy_addr, (host, port)).await,
                Some((u, pw)) => tokio_socks::tcp::Socks5Stream::connect_with_password(proxy_addr, (host, port), u, pw).await,
            }
            .map_err(|e| anyhow!("SOCKS5 代理 {} 失败：{e}", p.display()))?;
            Ok(Box::new(s))
        }
        ProxyKind::Http => {
            let mut s = TcpStream::connect(proxy_addr).await.map_err(|e| anyhow!("HTTP 代理 {} 连接失败：{e}", p.display()))?;
            let mut req = format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n");
            if let Some((u, pw)) = &p.auth {
                req.push_str(&format!("Proxy-Authorization: Basic {}\r\n", base64(&format!("{u}:{pw}"))));
            }
            req.push_str("\r\n");
            s.write_all(req.as_bytes()).await?;
            // 读响应头直到空行
            let mut buf = Vec::with_capacity(256);
            let mut byte = [0u8; 1];
            loop {
                let n = s.read(&mut byte).await?;
                if n == 0 {
                    bail!("HTTP 代理提前关闭连接");
                }
                buf.push(byte[0]);
                if buf.ends_with(b"\r\n\r\n") || buf.len() > 8192 {
                    break;
                }
            }
            let head = String::from_utf8_lossy(&buf);
            let status = head.split_whitespace().nth(1).unwrap_or("");
            if status != "200" {
                bail!("HTTP 代理拒绝 CONNECT：{}", head.lines().next().unwrap_or(""));
            }
            Ok(Box::new(s))
        }
    }
}

pub(crate) fn base64_bytes(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(b.len().div_ceil(3) * 4);
    for chunk in b.chunks(3) {
        let n = match chunk.len() {
            3 => (chunk[0] as u32) << 16 | (chunk[1] as u32) << 8 | chunk[2] as u32,
            2 => (chunk[0] as u32) << 16 | (chunk[1] as u32) << 8,
            _ => (chunk[0] as u32) << 16,
        };
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

fn base64(s: &str) -> String {
    base64_bytes(s.as_bytes())
}

static TLS_CONNECTOR: OnceLock<tokio_native_tls::TlsConnector> = OnceLock::new();

fn shared_tls_connector() -> Result<&'static tokio_native_tls::TlsConnector> {
    if let Some(c) = TLS_CONNECTOR.get() {
        return Ok(c);
    }
    let raw = tokio_native_tls::native_tls::TlsConnector::builder().build().context("初始化 TLS")?;
    let c = tokio_native_tls::TlsConnector::from(raw);
    let _ = TLS_CONNECTOR.set(c);
    TLS_CONNECTOR.get().ok_or_else(|| anyhow!("初始化全局 TLS Connector 失败"))
}

pub(crate) async fn tls_wrap(stream: Stream, host: &str) -> Result<Stream> {
    let connector = shared_tls_connector()?;
    let tls = connector.connect(host, stream).await.map_err(|e| anyhow!("TLS 握手失败：{e}"))?;
    Ok(Box::new(tls))
}

/// 轻量 IMAP 短连接池（每账号最多保活 1 条空闲连接，TTL 60 秒；写操作/切文件夹/拉全文免去重复握手）
#[derive(Default)]
pub struct SessionPool {
    idle: Mutex<HashMap<String, (ImapSession, Instant)>>,
}

impl SessionPool {
    const TTL: Duration = Duration::from_secs(60);

    pub fn new() -> Self {
        Self::default()
    }

    fn take(&self, account_id: &str) -> Option<ImapSession> {
        let mut g = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        let (sess, saved_at) = g.remove(account_id)?;
        if saved_at.elapsed() < Self::TTL {
            Some(sess)
        } else {
            None
        }
    }

    /// 借出一条已验证健康的 IMAP 连接；若池空或连接已失效则自动新建连接
    pub async fn checkout(&self, acct: &Account, password: &str, timeout: Duration) -> Result<ImapSession> {
        if let Some(mut sess) = self.take(&acct.id) {
            if matches!(tokio::time::timeout(Duration::from_secs(3), sess.noop()).await, Ok(Ok(()))) {
                return Ok(sess);
            }
        }
        connect_timeout(acct, password, timeout).await
    }

    /// 归还一条健康连接供后续 60 秒内复用
    pub fn checkin(&self, account_id: &str, sess: ImapSession) {
        let mut g = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|_, (_, t)| t.elapsed() < Self::TTL);
        g.insert(account_id.to_string(), (sess, Instant::now()));
    }
}

/// 明文阶段手动完成 STARTTLS（问候 → STARTTLS → OK）
async fn starttls(stream: Stream, host: &str) -> Result<Stream> {
    let mut r = BufReader::new(stream);
    let mut line = String::new();
    r.read_line(&mut line).await?;
    if !line.starts_with("* OK") && !line.starts_with("* PREAUTH") {
        bail!("服务器问候异常：{}", line.trim());
    }
    r.get_mut().write_all(b"m0 STARTTLS\r\n").await?;
    loop {
        line.clear();
        if r.read_line(&mut line).await? == 0 {
            bail!("STARTTLS 过程中连接关闭");
        }
        if line.starts_with("m0 ") {
            if !line.starts_with("m0 OK") {
                bail!("服务器不支持 STARTTLS：{}", line.trim());
            }
            break;
        }
    }
    let stream = r.into_inner();
    tls_wrap(stream, host).await
}

struct XOAuth2Auth {
    payload: String,
}

impl async_imap::Authenticator for XOAuth2Auth {
    type Response = String;

    fn process(&mut self, _challenge: &[u8]) -> Self::Response {
        self.payload.clone()
    }
}

/// 建立已登录会话（不含超时，调用方包 timeout）；OAuth2 账号的 `password` 参数为 access_token。
pub async fn connect(acct: &Account, password: &str) -> Result<ImapSession> {
    let tcp = tcp_connect(acct).await?;
    let (stream, read_greeting) = match acct.tls {
        Tls::Implicit => (tls_wrap(tcp, &acct.host).await?, true),
        Tls::StartTls => (starttls(tcp, &acct.host).await?, false),
        Tls::None => (tcp, true),
    };
    let mut client = Client::new(stream);
    if read_greeting {
        match client.read_response().await {
            Some(Ok(_)) => {}
            Some(Err(e)) => bail!("读取服务器问候失败：{e}"),
            None => bail!("服务器没有发送问候就关闭了连接"),
        }
    }
    let mut session = match acct.auth {
        AuthMode::Password => client.login(&acct.login, password).await.map_err(|(e, _)| anyhow!("登录失败：{e}"))?,
        AuthMode::OAuth2 => {
            let auth = XOAuth2Auth { payload: crate::oauth::xoauth2_raw(&acct.login, password) };
            client
                .authenticate("XOAUTH2", auth)
                .await
                .map_err(|(e, _)| anyhow!("XOAUTH2 登录失败：{e}"))?
        }
    };
    if acct.imap_id {
        session
            .id([("name", Some("mcode")), ("version", Some(env!("CARGO_PKG_VERSION"))), ("vendor", Some("mcode")), ("support-email", Some(acct.email.as_str()))])
            .await
            .context("发送 IMAP ID 失败")?;
    }
    Ok(session)
}

pub async fn connect_timeout(acct: &Account, password: &str, timeout: Duration) -> Result<ImapSession> {
    match tokio::time::timeout(timeout, connect(acct, password)).await {
        Ok(r) => r,
        Err(_) => bail!("连接登录超时（{}s）", timeout.as_secs()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn b64() {
        assert_eq!(super::base64("user:pass"), "dXNlcjpwYXNz");
        assert_eq!(super::base64("a"), "YQ==");
        assert_eq!(super::base64("ab"), "YWI=");
    }
}
