//! 异步 SMTP 发信客户端（复用直连/SOCKS5/HTTP 代理与 TLS/STARTTLS）、RFC 5322 MIME 构建与草稿模板解析。

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use chrono::Local;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::account::provider::Tls;
use crate::account::{Account, AuthMode};
use crate::imap::conn::{base64_bytes, tcp_connect_to, tls_wrap, Stream};
use crate::mail::Mail;

#[derive(Debug, Clone, Default)]
pub struct OutgoingMail {
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub body: String,
    pub attachments: Vec<PathBuf>,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
}

impl OutgoingMail {
    pub fn all_recipients(&self) -> Vec<String> {
        self.to
            .iter()
            .chain(self.cc.iter())
            .chain(self.bcc.iter())
            .filter_map(|s| extract_addr(s))
            .collect()
    }

    pub fn validate(&self) -> Result<()> {
        if self.all_recipients().is_empty() {
            bail!("收件人（To）不能为空");
        }
        for r in self.all_recipients() {
            if !r.contains('@') {
                bail!("无效收件人地址：{r}");
            }
        }
        for p in &self.attachments {
            if !p.exists() {
                bail!("附件不存在：{}", p.display());
            }
        }
        Ok(())
    }

    /// 构造回复草稿
    pub fn reply_to(orig: &Mail) -> Self {
        let subj = if orig.subject.to_ascii_lowercase().starts_with("re:") {
            orig.subject.clone()
        } else {
            format!("Re: {}", orig.subject)
        };
        let mut quoted = format!(
            "\n\n--- {} 写道 ({}) ---\n",
            orig.from.display(),
            orig.date.format("%Y-%m-%d %H:%M")
        );
        for l in orig.body.lines().take(60) {
            quoted.push_str("> ");
            quoted.push_str(l);
            quoted.push('\n');
        }
        let mid = orig.message_id.as_ref().map(|m| {
            let trimmed = m.trim_matches(['<', '>']);
            format!("<{trimmed}>")
        });
        let mut refs: Vec<String> = orig
            .references
            .iter()
            .map(|r| format!("<{}>", r.trim_matches(['<', '>'])))
            .collect();
        if let Some(m) = &mid {
            if !refs.contains(m) {
                refs.push(m.clone());
            }
        }
        let references = if refs.is_empty() { None } else { Some(refs.join(" ")) };
        OutgoingMail {
            to: vec![orig.from.email.clone()],
            cc: vec![],
            bcc: vec![],
            subject: subj,
            body: quoted,
            attachments: vec![],
            in_reply_to: mid,
            references,
        }
    }

    /// 构造转发草稿
    pub fn forward_of(orig: &Mail) -> Self {
        let subj = if orig.subject.to_ascii_lowercase().starts_with("fwd:") || orig.subject.starts_with("转发:") {
            orig.subject.clone()
        } else {
            format!("Fwd: {}", orig.subject)
        };
        let to_s = orig.to.iter().map(|a| a.display()).collect::<Vec<_>>().join(", ");
        let body = format!(
            "\n\n---------- 转发的邮件 ----------\n发件人: {}\n日期: {}\n主题: {}\n收件人: {}\n\n{}\n",
            orig.from.display(),
            orig.date.format("%Y-%m-%d %H:%M:%S"),
            orig.subject,
            to_s,
            orig.body
        );
        OutgoingMail {
            to: vec![],
            cc: vec![],
            bcc: vec![],
            subject: subj,
            body,
            attachments: vec![],
            in_reply_to: None,
            references: None,
        }
    }
}

/// 生成供 `$EDITOR` 编辑的纯文本邮件模板
pub fn format_draft(from: &Account, mail: &OutgoingMail) -> String {
    format_draft_with_hints(from, mail, &[])
}

/// 生成供 `$EDITOR` 编辑的纯文本邮件模板（自动附带账号签名与常用联系人提示）
pub fn format_draft_with_hints(from: &Account, mail: &OutgoingMail, contacts: &[String]) -> String {
    let mut s = String::new();
    s.push_str(&format!("# 发件人: {} ({})\n", from.id, from.email));
    s.push_str("# 编辑完成后保存退出；把 To 留空则取消发送。多个地址用英文逗号分隔。\n");
    s.push_str("# 如需添加附件，可填写或追加多行 Attach: /path/to/file\n");
    if !contacts.is_empty() {
        let preview: Vec<&str> = contacts.iter().take(6).map(|c| c.as_str()).collect();
        s.push_str(&format!("# 常用联系人: {}\n", preview.join(", ")));
    }
    s.push_str(&format!("To: {}\n", mail.to.join(", ")));
    s.push_str(&format!("Cc: {}\n", mail.cc.join(", ")));
    s.push_str(&format!("Bcc: {}\n", mail.bcc.join(", ")));
    s.push_str(&format!("Subject: {}\n", mail.subject));
    if mail.attachments.is_empty() {
        s.push_str("Attach: \n");
    } else {
        for p in &mail.attachments {
            s.push_str(&format!("Attach: {}\n", p.display()));
        }
    }
    if let Some(irt) = &mail.in_reply_to {
        s.push_str(&format!("In-Reply-To: {irt}\n"));
    }
    s.push('\n');
    let mut body = mail.body.clone();
    if let Some(sig) = from.signature.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
        if !body.contains(sig) {
            if body.trim().is_empty() {
                body = format!("\n\n-- \n{sig}\n");
            } else {
                body.push_str(&format!("\n\n-- \n{sig}\n"));
            }
        }
    }
    s.push_str(&body);
    if !s.ends_with('\n') {
        s.push('\n');
    }
    s
}

/// 解析 `$EDITOR` 编辑后的草稿文本
pub fn parse_draft(text: &str) -> Result<OutgoingMail> {
    let mut mail = OutgoingMail::default();
    let mut lines = text.lines();
    let mut body_lines: Vec<&str> = Vec::new();
    let mut in_body = false;

    for line in &mut lines {
        if in_body {
            body_lines.push(line);
            continue;
        }
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        if trimmed.is_empty() {
            in_body = true;
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let v = v.trim();
            match k.trim().to_ascii_lowercase().as_str() {
                "to" => mail.to.extend(split_addrs(v)),
                "cc" => mail.cc.extend(split_addrs(v)),
                "bcc" => mail.bcc.extend(split_addrs(v)),
                "subject" => mail.subject = v.to_string(),
                "attach" | "attachment" => {
                    if !v.is_empty() {
                        mail.attachments.push(crate::config::expand_tilde(v));
                    }
                }
                "in-reply-to" => {
                    if !v.is_empty() {
                        mail.in_reply_to = Some(v.to_string());
                        mail.references = Some(v.to_string());
                    }
                }
                _ => {
                    // 未知行当作正文开始
                    in_body = true;
                    body_lines.push(line);
                }
            }
        } else {
            in_body = true;
            body_lines.push(line);
        }
    }
    mail.body = body_lines.join("\n").trim_end_matches('\n').to_string();
    Ok(mail)
}

fn split_addrs(s: &str) -> Vec<String> {
    s.split([',', ';', '，', '；'])
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

pub fn extract_addr(s: &str) -> Option<String> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let (Some(i), Some(j)) = (s.find('<'), s.find('>')) {
        if j > i {
            return Some(s[i + 1..j].trim().to_string());
        }
    }
    Some(s.to_string())
}

/// 构造完整 RFC 5322 MIME 字节流，返回 (Message-ID, 原始字节)
pub fn build_mime(acct: &Account, mail: &OutgoingMail) -> Result<(String, Vec<u8>)> {
    let now = Local::now();
    let domain = acct.email.rsplit('@').next().unwrap_or("mcode.local");
    let nonce = (now.timestamp_nanos_opt().unwrap_or(0) as u64) ^ ((std::process::id() as u64) << 16);
    let msg_id = format!("<mcode.{}.{nonce:x}@{domain}>", now.timestamp_millis());

    let from_hdr = match &acct.from_name {
        Some(name) if !name.trim().is_empty() => format!("{} <{}>", encode_header_value(name.trim()), acct.email),
        _ => acct.email.clone(),
    };

    let mut out = String::new();
    out.push_str(&format!("From: {from_hdr}\r\n"));
    out.push_str(&format!("To: {}\r\n", mail.to.join(", ")));
    if !mail.cc.is_empty() {
        out.push_str(&format!("Cc: {}\r\n", mail.cc.join(", ")));
    }
    out.push_str(&format!("Subject: {}\r\n", encode_header_value(&mail.subject)));
    out.push_str(&format!("Date: {}\r\n", now.to_rfc2822()));
    out.push_str(&format!("Message-ID: {msg_id}\r\n"));
    if let Some(irt) = &mail.in_reply_to {
        out.push_str(&format!("In-Reply-To: {irt}\r\n"));
    }
    if let Some(rf) = &mail.references {
        out.push_str(&format!("References: {rf}\r\n"));
    }
    out.push_str("MIME-Version: 1.0\r\n");
    out.push_str(&format!("User-Agent: mcode/{}\r\n", env!("CARGO_PKG_VERSION")));

    let body_crlf = mail.body.replace("\r\n", "\n").replace('\n', "\r\n");
    let body_b64 = wrap_base64(body_crlf.as_bytes());

    if mail.attachments.is_empty() {
        out.push_str("Content-Type: text/plain; charset=\"utf-8\"\r\n");
        out.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
        out.push_str(&body_b64);
    } else {
        let boundary = format!("----=_mcode_{nonce:x}");
        out.push_str(&format!("Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n"));
        out.push_str(&format!("--{boundary}\r\n"));
        out.push_str("Content-Type: text/plain; charset=\"utf-8\"\r\n");
        out.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
        out.push_str(&body_b64);
        out.push_str("\r\n");

        for path in &mail.attachments {
            let bytes = std::fs::read(path).with_context(|| format!("读取附件 {}", path.display()))?;
            let filename = path.file_name().and_then(|s| s.to_str()).unwrap_or("attachment");
            let enc_name = encode_header_value(filename);
            let mime = guess_mime(path);
            out.push_str(&format!("--{boundary}\r\n"));
            out.push_str(&format!("Content-Type: {mime}; name=\"{enc_name}\"\r\n"));
            out.push_str("Content-Transfer-Encoding: base64\r\n");
            out.push_str(&format!("Content-Disposition: attachment; filename=\"{enc_name}\"\r\n\r\n"));
            out.push_str(&wrap_base64(&bytes));
            out.push_str("\r\n");
        }
        out.push_str(&format!("--{boundary}--\r\n"));
    }

    Ok((msg_id, out.into_bytes()))
}

fn encode_header_value(s: &str) -> String {
    if s.is_ascii() && !s.contains(['\r', '\n']) {
        return s.to_string();
    }
    let clean = s.replace(['\r', '\n'], " ");
    format!("=?UTF-8?B?{}?=", base64_bytes(clean.as_bytes()))
}

fn wrap_base64(bytes: &[u8]) -> String {
    let raw = base64_bytes(bytes);
    let mut out = String::with_capacity(raw.len() + raw.len() / 76 * 2 + 2);
    for chunk in raw.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push_str("\r\n");
    }
    out
}

fn guess_mime(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("txt" | "md" | "log" | "csv") => "text/plain; charset=utf-8",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("json") => "application/json",
        Some("pdf") => "application/pdf",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("zip") => "application/zip",
        Some("gz" | "tgz") => "application/gzip",
        _ => "application/octet-stream",
    }
}

/// SMTP DATA 透明点填充（RFC 5321 §4.5.2）
fn dot_stuff(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + 32);
    let mut at_line_start = true;
    for &b in raw {
        if at_line_start && b == b'.' {
            out.push(b'.');
        }
        out.push(b);
        at_line_start = b == b'\n';
    }
    if !out.ends_with(b"\r\n") {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b".\r\n");
    out
}

/// 异步 SMTP 发送，带总超时；返回生成的 Message-ID
pub async fn send_mail(acct: &Account, password: &str, mail: &OutgoingMail, timeout: Duration) -> Result<String> {
    let (msg_id, _) = send_mail_with_raw(acct, password, mail, timeout).await?;
    Ok(msg_id)
}

/// 异步 SMTP 发送，返回 `(Message-ID, 原始 RFC 5322 字节)`（供可选 IMAP APPEND 到已发送箱）
pub async fn send_mail_with_raw(acct: &Account, password: &str, mail: &OutgoingMail, timeout: Duration) -> Result<(String, Vec<u8>)> {
    mail.validate()?;
    match tokio::time::timeout(timeout, send_mail_inner(acct, password, mail)).await {
        Ok(r) => r,
        Err(_) => bail!("SMTP 发信超时（{}s）", timeout.as_secs()),
    }
}

async fn send_mail_inner(acct: &Account, password: &str, mail: &OutgoingMail) -> Result<(String, Vec<u8>)> {
    let (msg_id, raw_mime) = build_mime(acct, mail)?;
    let tcp = tcp_connect_to(acct.proxy.as_ref(), &acct.smtp_host, acct.smtp_port).await?;

    let stream: Stream = match acct.smtp_tls {
        Tls::Implicit => tls_wrap(tcp, &acct.smtp_host).await?,
        Tls::StartTls => {
            let mut r = BufReader::new(tcp);
            let (code, resp) = read_smtp_reply(&mut r).await?;
            if code != 220 {
                bail!("SMTP 服务器问候异常（{code}）：{resp}");
            }
            send_cmd(&mut r, "EHLO mcode.local", &[250]).await?;
            send_cmd(&mut r, "STARTTLS", &[220]).await?;
            let inner = r.into_inner();
            tls_wrap(inner, &acct.smtp_host).await?
        }
        Tls::None => tcp,
    };

    let mut r = BufReader::new(stream);
    if acct.smtp_tls != Tls::StartTls {
        let (code, resp) = read_smtp_reply(&mut r).await?;
        if code != 220 {
            bail!("SMTP 服务器问候异常（{code}）：{resp}");
        }
    }

    let ehlo = send_cmd(&mut r, "EHLO mcode.local", &[250]).await?;
    let ehlo_up = ehlo.to_ascii_uppercase();

    // 认证：OAuth2 走 AUTH XOAUTH2；密码账号优先 AUTH PLAIN，否则 AUTH LOGIN
    if acct.auth == AuthMode::OAuth2 {
        let b64 = crate::oauth::xoauth2_b64(&acct.login, password);
        send_cmd(&mut r, &format!("AUTH XOAUTH2 {b64}"), &[235])
            .await
            .context("SMTP AUTH XOAUTH2 认证失败")?;
    } else if ehlo_up.contains("AUTH") && ehlo_up.contains("PLAIN") {
        let mut token = Vec::with_capacity(acct.login.len() + password.len() + 2);
        token.push(0);
        token.extend_from_slice(acct.login.as_bytes());
        token.push(0);
        token.extend_from_slice(password.as_bytes());
        let cmd = format!("AUTH PLAIN {}", base64_bytes(&token));
        send_cmd(&mut r, &cmd, &[235]).await.context("SMTP AUTH PLAIN 认证失败")?;
    } else if ehlo_up.contains("AUTH") {
        send_cmd(&mut r, "AUTH LOGIN", &[334]).await.context("SMTP AUTH LOGIN 启动失败")?;
        send_cmd(&mut r, &base64_bytes(acct.login.as_bytes()), &[334]).await.context("SMTP 用户名认证失败")?;
        send_cmd(&mut r, &base64_bytes(password.as_bytes()), &[235]).await.context("SMTP 密码/授权码认证失败")?;
    }

    send_cmd(&mut r, &format!("MAIL FROM:<{}>", acct.email), &[250]).await.context("MAIL FROM 失败")?;
    for rcpt in mail.all_recipients() {
        send_cmd(&mut r, &format!("RCPT TO:<{rcpt}>"), &[250, 251])
            .await
            .with_context(|| format!("RCPT TO <{rcpt}> 失败"))?;
    }

    send_cmd(&mut r, "DATA", &[354]).await.context("SMTP DATA 启动失败")?;
    let stuffed = dot_stuff(&raw_mime);
    r.get_mut().write_all(&stuffed).await?;
    r.get_mut().flush().await?;
    let (code, resp) = read_smtp_reply(&mut r).await?;
    if code != 250 {
        bail!("SMTP 邮件体被拒绝（{code}）：{resp}");
    }

    let _ = send_cmd(&mut r, "QUIT", &[221, 250]).await;
    Ok((msg_id, raw_mime))
}

async fn send_cmd(r: &mut BufReader<Stream>, cmd: &str, expect: &[u16]) -> Result<String> {
    r.get_mut().write_all(cmd.as_bytes()).await?;
    r.get_mut().write_all(b"\r\n").await?;
    r.get_mut().flush().await?;
    let (code, resp) = read_smtp_reply(r).await?;
    if !expect.contains(&code) {
        bail!("SMTP 错误 {code}：{resp}");
    }
    Ok(resp)
}

/// 从 SMTP 响应行提取 3 位状态码。
///
/// 用 `get(..3)` 而不是 `[..3]`：服务端若返回非 ASCII 文本，
/// 第 3 个字节可能落在字符中间，直接切片会 panic（release 是 abort）。
fn parse_reply_code(line: &str) -> Option<u16> {
    line.get(..3)?.parse().ok()
}

async fn read_smtp_reply(r: &mut BufReader<Stream>) -> Result<(u16, String)> {
    let mut full = String::new();
    let mut code = 0u16;
    loop {
        let mut line = String::new();
        let n = r.read_line(&mut line).await?;
        if n == 0 {
            return Err(anyhow!("SMTP 连接意外关闭"));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some(c) = parse_reply_code(trimmed) {
            code = c;
        }
        if !full.is_empty() {
            full.push('\n');
        }
        full.push_str(trimmed);
        // 多行响应为 "250-..."，最后一行是 "250 ..." 或仅 3 位数字
        if trimmed.len() < 4 || trimmed.as_bytes()[3] != b'-' {
            break;
        }
    }
    Ok((code, full))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_roundtrip() {
        let text = "# comment\nTo: a@b.com, c@d.com\nCc: e@f.com\nBcc:\nSubject: 你好世界\nAttach:\n\n第一行\n第二行\n";
        let m = parse_draft(text).unwrap();
        assert_eq!(m.to, vec!["a@b.com", "c@d.com"]);
        assert_eq!(m.cc, vec!["e@f.com"]);
        assert!(m.bcc.is_empty());
        assert_eq!(m.subject, "你好世界");
        assert_eq!(m.body, "第一行\n第二行");
    }

    #[test]
    fn dot_stuffing() {
        let r = dot_stuff(b"hello\r\n.dot\r\nworld");
        assert_eq!(r, b"hello\r\n..dot\r\nworld\r\n.\r\n");
    }

    #[test]
    fn header_encoding() {
        assert_eq!(encode_header_value("Hello"), "Hello");
        assert!(encode_header_value("测试主题").starts_with("=?UTF-8?B?"));
    }

    #[test]
    fn reply_code_handles_non_ascii_prefix() {
        assert_eq!(parse_reply_code("250 OK"), Some(250));
        assert_eq!(parse_reply_code("220-mx.example.com"), Some(220));
        // 服务端若直接返回中文错误，第 3 个字节可能不是字符边界，不能 panic
        assert_eq!(parse_reply_code("认证失败"), None);
        assert_eq!(parse_reply_code("a认证"), None);
        assert_eq!(parse_reply_code("5"), None);
        assert_eq!(parse_reply_code(""), None);
    }
}
