//! 将 mcode 搜索语法转换为服务器 IMAP SEARCH 查询语句。

use chrono::Datelike;

use crate::modes::list::Query;

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

fn quote_imap(s: &str) -> String {
    let clean = s.replace('\\', "\\\\").replace('"', "\\\"").replace(['\r', '\n'], " ");
    format!("\"{clean}\"")
}

/// 生成 RFC 3501 IMAP SEARCH 语句（若含非 ASCII 字符则加 CHARSET UTF-8）
pub fn to_imap_search(q: &Query) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();

    for f in &q.from {
        parts.push(format!("FROM {}", quote_imap(f)));
    }
    for t in &q.to {
        parts.push(format!("TO {}", quote_imap(t)));
    }
    for s in &q.subject {
        parts.push(format!("SUBJECT {}", quote_imap(s)));
    }
    if q.is_unread {
        parts.push("UNSEEN".into());
    }
    if let Some(d) = q.after {
        let mon = MONTHS[(d.month().saturating_sub(1) as usize).min(11)];
        parts.push(format!("SINCE {:02}-{mon}-{}", d.day(), d.year()));
    }
    for kw in &q.keywords {
        parts.push(format!("TEXT {}", quote_imap(kw)));
    }

    if parts.is_empty() {
        return None;
    }

    let joined = parts.join(" ");
    if joined.is_ascii() {
        Some(joined)
    } else {
        Some(format!("CHARSET UTF-8 {joined}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_imap_search() {
        let q = Query::parse("from:openai after:2026-12-01 is:unread invoice");
        let s = to_imap_search(&q).unwrap();
        assert_eq!(s, "FROM \"openai\" UNSEEN SINCE 01-Dec-2026 TEXT \"invoice\"");

        let q_cn = Query::parse("验证码");
        let s_cn = to_imap_search(&q_cn).unwrap();
        assert!(s_cn.starts_with("CHARSET UTF-8 "));
    }
}
