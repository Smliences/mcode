//! MIME 解码、HTML 转纯文本、加粗/强调片段提取、链接提取。

use std::sync::OnceLock;

use chrono::{DateTime, Local, TimeZone};
use mail_parser::{MessageParser, MimeHeaders};
use regex::Regex;

use super::model::{Address, AttachmentMeta, FolderKind, Link, Mail};

#[allow(clippy::too_many_arguments)] // 底层解析入口，参数即 IMAP 侧已知的邮件元数据
pub fn parse_raw(
    account: &str,
    folder: FolderKind,
    folder_raw: &str,
    uid: u32,
    uidvalidity: u32,
    unread: bool,
    flagged: bool,
    internal_date: Option<DateTime<Local>>,
    raw: &[u8],
) -> Mail {
    let parser = MessageParser::default();
    let raw_headers = extract_raw_headers(raw);
    let truncated = raw.len() >= crate::imap::sync::PARTIAL_FETCH_LIMIT;

    let Some(msg) = parser.parse(raw) else {
        return Mail {
            account: account.to_string(),
            folder,
            folder_raw: folder_raw.to_string(),
            uid,
            uidvalidity,
            message_id: None,
            in_reply_to: None,
            references: vec![],
            date: internal_date.unwrap_or_else(Local::now),
            from: Address::default(),
            to: vec![],
            subject: "(无法解析邮件)".into(),
            body: String::from_utf8_lossy(raw).chars().take(4000).collect(),
            truncated,
            emphasis: vec![],
            raw_html: None,
            has_html: false,
            raw_headers,
            links: vec![],
            attachments: vec![],
            unread,
            flagged,
            service: None,
            codes: vec![],
            verify_link: None,
        };
    };

    let from = msg
        .from()
        .and_then(|a| a.first())
        .map(|a| Address {
            name: a.name().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            email: a.address().unwrap_or("").trim().to_string(),
        })
        .unwrap_or_default();

    let to = msg
        .to()
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    let email = x.address()?.trim().to_string();
                    if email.is_empty() {
                        return None;
                    }
                    Some(Address { name: x.name().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()), email })
                })
                .collect()
        })
        .unwrap_or_default();

    let subject = msg.subject().unwrap_or("(无主题)").trim().replace(['\r', '\n'], " ");

    let date = internal_date.unwrap_or_else(|| {
        msg.date()
            .and_then(|d| Local.timestamp_opt(d.to_timestamp(), 0).single())
            .unwrap_or_else(Local::now)
    });

    // 收集纯文本与 HTML 正文（直接拼入单个缓冲区，避免 Vec<String> + join 的二次拷贝）
    let mut text_buf = String::new();
    for i in 0..msg.text_body_count() {
        if let Some(t) = msg.body_text(i) {
            let trimmed = t.trim();
            if !trimmed.is_empty() {
                if !text_buf.is_empty() {
                    text_buf.push_str("\n\n");
                }
                text_buf.push_str(trimmed);
            }
        }
    }
    let mut html_buf = String::new();
    for i in 0..msg.html_body_count() {
        if let Some(h) = msg.body_html(i) {
            let trimmed = h.trim();
            if !trimmed.is_empty() {
                if !html_buf.is_empty() {
                    html_buf.push('\n');
                }
                html_buf.push_str(trimmed);
            }
        }
    }

    let raw_html = if html_buf.is_empty() { None } else { Some(html_buf) };
    let has_html = raw_html.is_some();
    let emphasis = raw_html.as_deref().map(extract_html_emphasis).unwrap_or_default();

    let body = if !text_buf.is_empty() {
        clean_text(&text_buf)
    } else if let Some(html) = &raw_html {
        clean_text(&html_to_text(html))
    } else {
        String::new()
    };

    let mut links = Vec::new();
    if let Some(html) = &raw_html {
        links.extend(extract_html_links(html));
    }
    for url in extract_plain_urls(&body) {
        if !links.iter().any(|l| l.url == url) {
            links.push(Link { text: String::new(), url });
        }
    }

    let attachments = msg
        .attachments()
        .map(|p| {
            let filename = p.attachment_name().unwrap_or("attachment").to_string();
            let content_type = p
                .content_type()
                .map(|ct| match ct.subtype() {
                    Some(st) => format!("{}/{st}", ct.ctype()),
                    None => ct.ctype().to_string(),
                })
                .unwrap_or_else(|| "application/octet-stream".into());
            AttachmentMeta { filename, content_type, size: p.contents().len() }
        })
        .collect();

    let message_id = msg.message_id().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let in_reply_to = header_ids(msg.in_reply_to()).into_iter().next();
    let references = header_ids(msg.references());

    let mut mail = Mail {
        account: account.to_string(),
        folder,
        folder_raw: folder_raw.to_string(),
        uid,
        uidvalidity,
        message_id,
        in_reply_to,
        references,
        date,
        from,
        to,
        subject,
        body,
        truncated,
        emphasis,
        raw_html,
        has_html,
        raw_headers,
        links,
        attachments,
        unread,
        flagged,
        service: None,
        codes: vec![],
        verify_link: None,
    };

    crate::detect::analyze(&mut mail);
    mail
}

fn extract_raw_headers(raw: &[u8]) -> String {
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .or_else(|| raw.windows(2).position(|w| w == b"\n\n"))
        .unwrap_or_else(|| raw.len().min(4096));
    String::from_utf8_lossy(&raw[..end]).into_owned()
}

fn header_ids(hv: &mail_parser::HeaderValue<'_>) -> Vec<String> {
    match hv {
        mail_parser::HeaderValue::Text(t) => t
            .split_whitespace()
            .map(|s| s.trim_matches(['<', '>', ',', ';']).to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        mail_parser::HeaderValue::TextList(list) => list
            .iter()
            .flat_map(|t| t.split_whitespace())
            .map(|s| s.trim_matches(['<', '>', ',', ';']).to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        _ => vec![],
    }
}

fn html_to_text(html: &str) -> String {
    // 使用宽列减少无意义的强制折行，避免拆断验证码和 URL
    let stripped = strip_style_script(html);
    html2text::from_read(stripped.as_bytes(), 100)
}

fn strip_style_script(html: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?is)<(style|script|head)\b[^>]*>.*?</(style|script|head)>").unwrap());
    re.replace_all(html, " ").into_owned()
}

fn clean_text(s: &str) -> String {
    // 规范换行，折叠超过 2 个的连续空行，去掉不可见零宽字符
    let s = s.replace("\r\n", "\n").replace('\r', "\n");
    let s: String = s
        .chars()
        .filter(|&c| !matches!(c, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\u{00AD}'))
        .collect();
    let mut out = String::with_capacity(s.len());
    let mut blanks = 0usize;
    for line in s.lines() {
        let trimmed = line.trim_end();
        if trimmed.trim().is_empty() {
            blanks += 1;
            if blanks <= 1 && !out.is_empty() {
                out.push('\n');
            }
        } else {
            blanks = 0;
            out.push_str(trimmed);
            out.push('\n');
        }
    }
    out.trim().to_string()
}

/// 提取 HTML 中的 <b> / <strong> / <h1>~<h3> / font-size >= 18px 片段
pub fn extract_html_emphasis(html: &str) -> Vec<String> {
    static RE_TAG: OnceLock<Regex> = OnceLock::new();
    static RE_STYLE: OnceLock<Regex> = OnceLock::new();
    static RE_STRIP: OnceLock<Regex> = OnceLock::new();
    let re_tag = RE_TAG.get_or_init(|| Regex::new(r"(?is)<(?:b|strong|h[1-3]|code)\b[^>]*>(.*?)</(?:b|strong|h[1-3]|code)>").unwrap());
    let re_style = RE_STYLE.get_or_init(|| {
        Regex::new(r#"(?is)<(?:td|div|span|p)\b[^>]*style\s*=\s*["'][^"']*(?:font-size\s*:\s*(?:[2-9]\d|1[89])px|font-weight\s*:\s*(?:bold|[6-9]00))[^"']*["'][^>]*>(.*?)</(?:td|div|span|p)>"#).unwrap()
    });
    let re_strip = RE_STRIP.get_or_init(|| Regex::new(r"(?s)<[^>]+>").unwrap());

    let mut out = Vec::new();
    for cap in re_tag.captures_iter(html).chain(re_style.captures_iter(html)) {
        let inner = re_strip.replace_all(&cap[1], " ");
        let text = decode_entities(inner.trim());
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !text.is_empty() && text.len() <= 80 && !out.contains(&text) {
            out.push(text);
        }
    }
    out
}

/// 从 HTML 提取 `<a href="...">text</a>`
pub fn extract_html_links(html: &str) -> Vec<Link> {
    static RE_A: OnceLock<Regex> = OnceLock::new();
    static RE_STRIP: OnceLock<Regex> = OnceLock::new();
    let re_a = RE_A.get_or_init(|| Regex::new(r#"(?is)<a\b[^>]*\bhref\s*=\s*(?:"([^"]+)"|'([^']+)'|([^\s>]+))[^>]*>(.*?)</a>"#).unwrap());
    let re_strip = RE_STRIP.get_or_init(|| Regex::new(r"(?s)<[^>]+>").unwrap());

    let mut out = Vec::new();
    for cap in re_a.captures_iter(html) {
        let raw_url = cap.get(1).or(cap.get(2)).or(cap.get(3)).map(|m| m.as_str()).unwrap_or("");
        let url = decode_entities(raw_url.trim());
        if !url.starts_with("http://") && !url.starts_with("https://") {
            continue;
        }
        let inner = re_strip.replace_all(&cap[4], " ");
        let text = decode_entities(inner.trim()).split_whitespace().collect::<Vec<_>>().join(" ");
        if !out.iter().any(|l: &Link| l.url == url) {
            out.push(Link { text, url });
        }
    }
    out
}

pub fn extract_plain_urls(text: &str) -> Vec<String> {
    static RE_URL: OnceLock<Regex> = OnceLock::new();
    let re = RE_URL.get_or_init(|| Regex::new(r#"https?://[^\s<>"'\)\]]+"#).unwrap());
    let mut out = Vec::new();
    for m in re.find_iter(text) {
        let url = m.as_str().trim_end_matches(['.', ',', ';', '!', '?', ')', ']']).to_string();
        if !out.contains(&url) {
            out.push(url);
        }
    }
    out
}

fn decode_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_links_and_emphasis() {
        let html = r#"<p>Your code: <strong>482913</strong></p><a href="https://example.com/verify?t=1&amp;a=2">Verify Email</a>"#;
        let emp = extract_html_emphasis(html);
        assert!(emp.contains(&"482913".to_string()));
        let links = extract_html_links(html);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].url, "https://example.com/verify?t=1&a=2");
        assert_eq!(links[0].text, "Verify Email");
    }
}
