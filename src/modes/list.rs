//! `mcode list [query] [--json]` 以及可复用的搜索条件解析器（TUI `/` 搜索也用它）。

use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Result};
use chrono::NaiveDate;

use crate::account::{alias, Account};
use crate::cli::FilterArgs;
use crate::config::Config;
use crate::engine::Engine;
use crate::imap::sync::FetchOptions;
use crate::mail::Mail;

/// 解析形如 `from:github to:+reg subject:验证 has:code has:link is:unread is:spam acct:g-95 after:2026-12-01 关键词`
#[derive(Debug, Default, Clone)]
pub struct Query {
    pub from: Vec<String>,
    pub to: Vec<String>,
    pub subject: Vec<String>,
    pub acct: Vec<String>,
    pub has_code: bool,
    pub has_link: bool,
    pub is_unread: bool,
    pub is_spam: bool,
    pub after: Option<NaiveDate>,
    pub keywords: Vec<String>,
}

impl Query {
    pub fn parse(input: &str) -> Query {
        let mut q = Query::default();
        for tok in input.split_whitespace() {
            if let Some((k, v)) = tok.split_once(':') {
                let v = v.trim_matches(['"', '\'']);
                if v.is_empty() {
                    continue;
                }
                match k.to_ascii_lowercase().as_str() {
                    "from" => q.from.push(v.to_ascii_lowercase()),
                    "to" => q.to.push(v.to_string()),
                    "subject" | "subj" => q.subject.push(v.to_ascii_lowercase()),
                    "acct" | "account" => q.acct.push(v.to_ascii_lowercase()),
                    "has" => match v.to_ascii_lowercase().as_str() {
                        "code" | "otp" => q.has_code = true,
                        "link" => q.has_link = true,
                        _ => q.keywords.push(tok.to_ascii_lowercase()),
                    },
                    "is" => match v.to_ascii_lowercase().as_str() {
                        "unread" => q.is_unread = true,
                        "spam" | "junk" => q.is_spam = true,
                        _ => q.keywords.push(tok.to_ascii_lowercase()),
                    },
                    "after" => {
                        if let Ok(d) = NaiveDate::parse_from_str(v, "%Y-%m-%d") {
                            q.after = Some(d);
                        }
                    }
                    _ => q.keywords.push(tok.to_ascii_lowercase()),
                }
            } else {
                q.keywords.push(tok.to_ascii_lowercase());
            }
        }
        q
    }

    pub fn is_empty(&self) -> bool {
        self.from.is_empty()
            && self.to.is_empty()
            && self.subject.is_empty()
            && self.acct.is_empty()
            && !self.has_code
            && !self.has_link
            && !self.is_unread
            && !self.is_spam
            && self.after.is_none()
            && self.keywords.is_empty()
    }

    pub fn matches(&self, m: &Mail) -> bool {
        if self.has_code && m.top_code().is_none() {
            return false;
        }
        if self.has_link && m.verify_link.is_none() {
            return false;
        }
        if self.is_unread && !m.unread {
            return false;
        }
        if self.is_spam && !m.folder.is_spam() {
            return false;
        }
        if let Some(d) = self.after {
            if m.date.date_naive() < d {
                return false;
            }
        }
        for f in &self.from {
            let hit = m.from.email.to_ascii_lowercase().contains(f)
                || m.from.name.as_deref().unwrap_or("").to_ascii_lowercase().contains(f)
                || m.service.as_deref().unwrap_or("").to_ascii_lowercase().contains(f);
            if !hit {
                return false;
            }
        }
        for t in &self.to {
            if !m.to.iter().any(|a| alias::to_matches(t, &a.email)) {
                return false;
            }
        }
        for s in &self.subject {
            if !m.subject.to_ascii_lowercase().contains(s) {
                return false;
            }
        }
        for a in &self.acct {
            if !m.account.to_ascii_lowercase().contains(a) {
                return false;
            }
        }
        for kw in &self.keywords {
            let hit = m.subject.to_ascii_lowercase().contains(kw)
                || m.from.email.to_ascii_lowercase().contains(kw)
                || m.from.name.as_deref().unwrap_or("").to_ascii_lowercase().contains(kw)
                || m.service.as_deref().unwrap_or("").to_ascii_lowercase().contains(kw)
                || m.account.to_ascii_lowercase().contains(kw)
                || m.top_code().map(|c| c.to_ascii_lowercase().contains(kw)).unwrap_or(false)
                || m.body.to_ascii_lowercase().contains(kw);
            if !hit {
                return false;
            }
        }
        true
    }
}

#[allow(clippy::too_many_arguments)] // CLI 入口，参数直接对应命令行开关
pub async fn run(
    cfg: &Config,
    accounts: &[Account],
    engine: &Arc<Engine>,
    filter: &FilterArgs,
    query_terms: &[String],
    num: Option<u32>,
    timeout: Duration,
    json: bool,
) -> Result<i32> {
    if accounts.is_empty() {
        bail!("没有启用的账号");
    }
    let opts = FetchOptions {
        inbox_limit: num.unwrap_or(cfg.fetch_per_folder),
        junk_limit: cfg.fetch_junk,
        timeout,
        ..Default::default()
    };
    let summary = engine.sync_collect(accounts, &opts, None).await;
    if summary.ok.is_empty() && !summary.failed.is_empty() {
        for (id, e) in &summary.failed {
            eprintln!("✗ {id}: {}", e.short);
        }
        return Ok(2);
    }

    let q = Query::parse(&query_terms.join(" "));
    let cutoff = filter.since.map(|mins| chrono::Local::now() - chrono::Duration::minutes(mins));
    let mails: Vec<&Mail> = summary
        .mails
        .iter()
        .filter(|m| {
            if let Some(c) = cutoff {
                if m.date < c {
                    return false;
                }
            }
            m.matches_filter(filter.from.as_deref(), filter.to.as_deref(), filter.subject.as_deref()) && q.matches(m)
        })
        .collect();

    if json {
        println!("{}", serde_json::to_string_pretty(&mails)?);
    } else {
        for m in &mails {
            let dot = if m.unread { "●" } else { " " };
            let code = m.top_code().unwrap_or("");
            let link_mark = if code.is_empty() && m.verify_link.is_some() { "🔗" } else { "" };
            let spam = if m.folder.is_spam() { "[spam] " } else { "" };
            let subj: String = m.subject.chars().take(42).collect();
            let sender: String = m.display_sender().chars().take(14).collect();
            println!(
                "{dot} {:<11} {} {:<14} {}{:<42} \x1b[33m{code}\x1b[0m{link_mark}",
                m.account,
                m.date.format("%m-%d %H:%M"),
                sender,
                spam,
                subj
            );
        }
        for (id, e) in &summary.failed {
            eprintln!("  ⚠ {id}: {}", e.short);
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_query_tokens() {
        let q = Query::parse("from:openai to:+reg has:code is:unread after:2026-12-01 chatgpt");
        assert_eq!(q.from, vec!["openai"]);
        assert_eq!(q.to, vec!["+reg"]);
        assert!(q.has_code);
        assert!(q.is_unread);
        assert_eq!(q.after, NaiveDate::from_ymd_opt(2026, 12, 1));
        assert_eq!(q.keywords, vec!["chatgpt"]);
    }
}
