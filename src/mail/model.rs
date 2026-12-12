//! 邮件与识别结果数据结构。

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FolderKind {
    Inbox,
    Sent,
    Drafts,
    Spam,
    Trash,
    Archive,
    Other(String),
}

impl FolderKind {
    pub fn is_spam(&self) -> bool {
        matches!(self, FolderKind::Spam)
    }

    pub fn label(&self) -> &str {
        match self {
            FolderKind::Inbox => "收件箱",
            FolderKind::Sent => "已发送",
            FolderKind::Drafts => "草稿箱",
            FolderKind::Spam => "垃圾箱",
            FolderKind::Trash => "废纸篓",
            FolderKind::Archive => "归档",
            FolderKind::Other(s) => s,
        }
    }

    pub fn short_tag(&self) -> Option<&str> {
        match self {
            FolderKind::Inbox => None,
            FolderKind::Spam => Some("spam"),
            FolderKind::Sent => Some("已发送"),
            FolderKind::Drafts => Some("草稿"),
            FolderKind::Trash => Some("废纸篓"),
            FolderKind::Archive => Some("归档"),
            FolderKind::Other(s) => Some(s.as_str()),
        }
    }

    pub fn to_db_str(&self) -> String {
        match self {
            FolderKind::Inbox => "inbox".into(),
            FolderKind::Sent => "sent".into(),
            FolderKind::Drafts => "drafts".into(),
            FolderKind::Spam => "spam".into(),
            FolderKind::Trash => "trash".into(),
            FolderKind::Archive => "archive".into(),
            FolderKind::Other(s) => format!("other:{s}"),
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s {
            "inbox" => FolderKind::Inbox,
            "sent" => FolderKind::Sent,
            "drafts" => FolderKind::Drafts,
            "spam" => FolderKind::Spam,
            "trash" => FolderKind::Trash,
            "archive" => FolderKind::Archive,
            other => FolderKind::Other(other.strip_prefix("other:").unwrap_or(other).to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderInfo {
    pub raw_name: String,
    pub display_name: String,
    pub kind: FolderKind,
}

/// 解码 IMAP Modified UTF-7 文件夹名（如 QQ/163 的 &XfJT0ZAB- → 已发送、&V4NXPpCuTvY- → 垃圾邮件）
pub fn decode_imap_utf7(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(rel_end) = bytes[i + 1..].iter().position(|&b| b == b'-') {
                if rel_end == 0 {
                    out.push('&');
                } else {
                    let b64 = &input[i + 1..i + 1 + rel_end];
                    if let Some(decoded) = decode_mutf7_chunk(b64) {
                        out.push_str(&decoded);
                    } else {
                        out.push_str(&input[i..=i + 1 + rel_end]);
                    }
                }
                i += rel_end + 2;
                continue;
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn decode_mutf7_chunk(b64: &str) -> Option<String> {
    let mut raw = Vec::new();
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for ch in b64.bytes() {
        let v: u32 = match ch {
            b'A'..=b'Z' => (ch - b'A') as u32,
            b'a'..=b'z' => (ch - b'a' + 26) as u32,
            b'0'..=b'9' => (ch - b'0' + 52) as u32,
            b'+' => 62,
            b',' => 63,
            _ => return None,
        };
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            raw.push(((buf >> bits) & 0xff) as u8);
        }
    }
    if raw.len() % 2 != 0 {
        raw.pop();
    }
    // 用 chunks_exact 而非 as_chunks：后者 Rust 1.88 才稳定，会让从源码编译的最低版本被动抬高
    #[allow(clippy::chunks_exact_to_as_chunks)]
    let u16s: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
    String::from_utf16(&u16s).ok()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Address {
    pub name: Option<String>,
    pub email: String,
}

impl Address {
    pub fn display(&self) -> String {
        match &self.name {
            Some(n) if !n.is_empty() && !n.eq_ignore_ascii_case(&self.email) => format!("{n} <{}>", self.email),
            _ => self.email.clone(),
        }
    }

    pub fn short(&self) -> &str {
        match &self.name {
            Some(n) if !n.is_empty() => n.as_str(),
            _ => self.email.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub text: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentMeta {
    pub filename: String,
    pub content_type: String,
    pub size: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scored<T> {
    pub value: T,
    pub score: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct Mail {
    pub account: String,
    pub folder: FolderKind,
    pub folder_raw: String,
    pub uid: u32,
    pub uidvalidity: u32,
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub date: DateTime<Local>,
    pub from: Address,
    pub to: Vec<Address>,
    pub subject: String,
    pub body: String,
    /// 是否因 128KB 截断拉取而可能不完整（可按 L 拉取完整正文）
    pub truncated: bool,
    /// 从 HTML 中提取的加粗/大字号文本片段（供验证码打分，不序列化）
    #[serde(skip)]
    pub emphasis: Vec<String>,
    /// 原始 HTML（可选，供浏览器打开原文；缓存加载时延迟从 SQLite 读取）
    #[serde(skip)]
    pub raw_html: Option<String>,
    /// 是否有 HTML 正文（用于在未加载 raw_html 到内存时判断）
    #[serde(skip)]
    pub has_html: bool,
    /// 原始邮件头（缓存加载时延迟从 SQLite 读取）
    #[serde(skip)]
    pub raw_headers: String,
    pub links: Vec<Link>,
    pub attachments: Vec<AttachmentMeta>,
    pub unread: bool,
    pub flagged: bool,
    pub service: Option<String>,
    pub codes: Vec<Scored<String>>,
    pub verify_link: Option<Scored<Link>>,
}

impl Mail {
    pub fn top_code(&self) -> Option<&str> {
        self.codes.first().map(|s| s.value.as_str())
    }

    pub fn display_sender(&self) -> &str {
        if let Some(s) = &self.service {
            return s.as_str();
        }
        self.from.short()
    }

    pub fn matches_filter(&self, from: Option<&str>, to: Option<&str>, subject: Option<&str>) -> bool {
        if let Some(f) = from {
            let f = f.to_ascii_lowercase();
            let hit = self.from.email.to_ascii_lowercase().contains(&f)
                || self.from.name.as_deref().unwrap_or("").to_ascii_lowercase().contains(&f)
                || self.service.as_deref().unwrap_or("").to_ascii_lowercase().contains(&f);
            if !hit {
                return false;
            }
        }
        if let Some(t) = to {
            if !self.to.iter().any(|a| crate::account::alias::to_matches(t, &a.email)) {
                return false;
            }
        }
        if let Some(s) = subject {
            let s = s.to_ascii_lowercase();
            if !self.subject.to_ascii_lowercase().contains(&s) {
                return false;
            }
        }
        true
    }
}
