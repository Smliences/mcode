//! 验证码候选提取与打分算法。

use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;

use crate::mail::{Mail, Scored};

const MIN_SCORE: i32 = 40;

struct Candidate {
    raw: String,
    normalized: String,
    start: usize,
    end: usize,
    is_pure_digits: bool,
    is_alnum_mix: bool,
}

pub fn extract(mail: &Mail) -> Vec<Scored<String>> {
    let mut best: HashMap<String, i32> = HashMap::new();

    if let Some(code) = super::rules::match_service_rule(mail) {
        best.insert(code, 120);
    }

    let known_svc = super::service::is_known(mail.service.as_deref());
    let body_head: String = mail.body.chars().take(2500).collect();

    score_text(&mail.subject, true, &mail.emphasis, known_svc, &mut best);
    score_text(&body_head, false, &mail.emphasis, known_svc, &mut best);

    let mut out: Vec<Scored<String>> = best
        .into_iter()
        .filter(|(_, s)| *s >= MIN_SCORE)
        .map(|(value, score)| Scored { value, score })
        .collect();
    out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| b.value.len().cmp(&a.value.len())));
    out.truncate(5);
    out
}

fn score_text(text: &str, in_subject: bool, emphasis: &[String], known_svc: bool, best: &mut HashMap<String, i32>) {
    if text.is_empty() {
        return;
    }
    let footer_pos = find_footer_offset(text);
    let cands = find_candidates(text);

    for c in cands {
        if is_excluded(text, &c) {
            continue;
        }
        let mut score = 0i32;

        // 关键词窗口：前后约 50 字符
        let (before, after) = context_window(text, c.start, c.end, 55);
        let ctx = format!("{before} {after}");
        let has_kw = has_keyword(&ctx);
        let has_strong_before = has_strong_prefix(before);
        if has_strong_before {
            score += 55;
        } else if has_kw {
            score += 45;
        }

        if in_subject {
            score += 20;
        }
        if is_standalone_line(text, c.start, c.end) {
            score += 18;
        }
        if emphasis.iter().any(|e| {
            let et = e.trim();
            et == c.raw || et == c.normalized || (et.len() <= 14 && et.contains(&c.raw))
        }) {
            score += 18;
        }
        if c.is_pure_digits && c.normalized.len() == 6 {
            score += 12;
        } else if c.is_pure_digits && (c.normalized.len() == 4 || c.normalized.len() == 5) {
            score += 5;
        }
        if known_svc && (has_kw || is_standalone_line(text, c.start, c.end)) {
            score += 10;
        }

        // 无任何验证码关键词时，不靠「出现在主题/加粗」把型号或普通数字推过门槛
        if !has_kw && !is_standalone_line(text, c.start, c.end) {
            score -= 25;
        }
        // 字母数字混合没有关键词也没有单独成行/强调时，极易误判为哈希或 ID
        if c.is_alnum_mix && !has_kw && !is_standalone_line(text, c.start, c.end) {
            score -= 25;
        }
        // 纯 4 位必须有验证码关键词（否则极易误判为型号 RTX 4090 / 门牌 / 年份）
        if c.normalized.len() == 4 && !has_kw {
            score -= 30;
        }

        if let Some(fp) = footer_pos {
            if c.start >= fp {
                score -= 45;
            }
        }

        // 在明显 URL 路径或查询参数里，大幅减分
        if inside_url(text, c.start, c.end) {
            score -= 60;
        }

        let entry = best.entry(c.normalized).or_insert(i32::MIN);
        if score > *entry {
            *entry = score;
        }
    }
}

fn find_candidates(text: &str) -> Vec<Candidate> {
    static RE_SEP: OnceLock<Regex> = OnceLock::new();
    static RE_PREFIX: OnceLock<Regex> = OnceLock::new();
    static RE_DIGITS: OnceLock<Regex> = OnceLock::new();
    static RE_ALNUM: OnceLock<Regex> = OnceLock::new();

    let re_sep = RE_SEP.get_or_init(|| Regex::new(r"\b(\d{3})[ -](\d{3})\b").unwrap());
    let re_prefix = RE_PREFIX.get_or_init(|| Regex::new(r"\b[A-Z]-(\d{5,8})\b").unwrap());
    let re_digits = RE_DIGITS.get_or_init(|| Regex::new(r"\d{4,8}").unwrap());
    let re_alnum = RE_ALNUM.get_or_init(|| Regex::new(r"\b([A-Z0-9]{6,8})\b").unwrap());

    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut covered: Vec<(usize, usize)> = Vec::new();

    // 1. G-482913 这类单字母前缀
    for cap in re_prefix.captures_iter(text) {
        let full = cap.get(0).unwrap();
        let code = cap.get(1).unwrap();
        out.push(Candidate {
            raw: full.as_str().to_string(),
            normalized: code.as_str().to_string(),
            start: full.start(),
            end: full.end(),
            is_pure_digits: true,
            is_alnum_mix: false,
        });
        covered.push((full.start(), full.end()));
    }

    // 2. 带分隔的 6 位数字：482 913 / 482-913
    for cap in re_sep.captures_iter(text) {
        let m = cap.get(0).unwrap();
        if boundary_bad(bytes, m.start(), m.end()) {
            continue;
        }
        // 避免匹配日期片段如 2026-12-12 不会命中 3-3，但电话如 400-800-1234 要避开
        if m.end() < bytes.len() && bytes[m.end()] == b'-' {
            continue;
        }
        if m.start() > 0 && bytes[m.start() - 1] == b'-' {
            continue;
        }
        let norm = format!("{}{}", &cap[1], &cap[2]);
        out.push(Candidate {
            raw: m.as_str().to_string(),
            normalized: norm,
            start: m.start(),
            end: m.end(),
            is_pure_digits: true,
            is_alnum_mix: false,
        });
        covered.push((m.start(), m.end()));
    }

    // 3. 纯数字 4~8 位（手写边界：左右不能紧挨数字、字母或 - .）
    for m in re_digits.find_iter(text) {
        if covered.iter().any(|&(s, e)| m.start() >= s && m.end() <= e) {
            continue;
        }
        if boundary_bad(bytes, m.start(), m.end()) {
            continue;
        }
        out.push(Candidate {
            raw: m.as_str().to_string(),
            normalized: m.as_str().to_string(),
            start: m.start(),
            end: m.end(),
            is_pure_digits: true,
            is_alnum_mix: false,
        });
        covered.push((m.start(), m.end()));
    }

    // 4. 字母数字混合 6~8 位（必须同时含大写字母和数字）
    for cap in re_alnum.captures_iter(text) {
        let m = cap.get(1).unwrap();
        if covered.iter().any(|&(s, e)| m.start() >= s && m.end() <= e) {
            continue;
        }
        let s = m.as_str();
        let has_alpha = s.chars().any(|c| c.is_ascii_uppercase());
        let has_digit = s.chars().any(|c| c.is_ascii_digit());
        if !has_alpha || !has_digit {
            continue;
        }
        if boundary_bad(bytes, m.start(), m.end()) {
            continue;
        }
        out.push(Candidate {
            raw: s.to_string(),
            normalized: s.to_string(),
            start: m.start(),
            end: m.end(),
            is_pure_digits: false,
            is_alnum_mix: true,
        });
    }

    out
}

fn boundary_bad(bytes: &[u8], start: usize, end: usize) -> bool {
    if start > 0 {
        let b = bytes[start - 1];
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'/' | b'@') {
            return true;
        }
        // 小数/IP/版本号：前面是 '.' 且更前面是数字（如 1.2345 或 127.0.0.1）
        if b == b'.' && start >= 2 && bytes[start - 2].is_ascii_digit() {
            return true;
        }
    }
    if end < bytes.len() {
        let b = bytes[end];
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'/' | b'@') {
            return true;
        }
        // 小数/IP/版本号：后面是 '.' 且再后面是数字（如 1234.56）；句末句号如 "194827." 允许
        if b == b'.' && end + 1 < bytes.len() && bytes[end + 1].is_ascii_digit() {
            return true;
        }
    }
    false
}

fn is_excluded(text: &str, c: &Candidate) -> bool {
    let bytes = text.as_bytes();
    let (before, after) = context_window(text, c.start, c.end, 24);
    let before_trim = before.trim_end();
    let after_trim = after.trim_start();

    // 金额：前有 ¥ ￥ $ € £ 或 USD/CNY/RMB，后有 元/美元/USD
    if before_trim.ends_with(['¥', '￥', '$', '€', '£']) || after_trim.starts_with(['元', '块', '%']) {
        return true;
    }
    let before_low = before.to_ascii_lowercase();
    let after_low = after.to_ascii_lowercase();
    if before_low.trim_end().ends_with("usd") || before_low.trim_end().ends_with("cny") || before_low.trim_end().ends_with("rmb") {
        return true;
    }

    // 时间：前后紧挨冒号如 18:42
    if (c.start > 0 && bytes[c.start - 1] == b':') && after_trim.starts_with(|ch: char| ch.is_ascii_digit()) {
        return true;
    }
    if c.end < bytes.len() && bytes[c.end] == b':' && c.normalized.len() <= 2 {
        return true;
    }

    // 年份：1900..=2099 且附近有日期字样或版权字样
    if c.is_pure_digits && c.normalized.len() == 4 {
        if let Ok(y) = c.normalized.parse::<u32>() {
            if (1900..=2099).contains(&y) {
                let near = format!("{before_low} {after_low}");
                if near.contains('年')
                    || near.contains("©")
                    || near.contains("copyright")
                    || near.contains("版权")
                    || near.contains("jan")
                    || near.contains("feb")
                    || near.contains("mar")
                    || near.contains("apr")
                    || near.contains("may")
                    || near.contains("jun")
                    || near.contains("jul")
                    || near.contains("aug")
                    || near.contains("sep")
                    || near.contains("oct")
                    || near.contains("nov")
                    || near.contains("dec")
                    || near.contains("utc")
                    || near.contains("gmt")
                {
                    return true;
                }
            }
        }
    }

    // 端口/IP/CSS 颜色/HTML 实体
    if before_trim.ends_with('#') || before_trim.ends_with("&#") {
        return true;
    }

    // 订单号 / 发票号 / 运单号 / 编号 / 邮编 / 电话
    static RE_BAD_CTX: OnceLock<Regex> = OnceLock::new();
    let re_bad = RE_BAD_CTX.get_or_init(|| {
        Regex::new(r"(?i)(?:订单号?|运单号?|发票号?|账单|交易号|工单|编号|邮编|电话|客服|热线|传真|order\s*(?:id|no|number|#)|invoice\s*(?:id|no|#)|ticket\s*#|zip\s*code|postal|tel|phone|call\s+us|case\s*#|ref\s*#|id\s*#)\s*[:：#]?\s*$").unwrap()
    });
    if re_bad.is_match(before_trim) {
        return true;
    }

    // 连续 0 或相同数字超过 5 位如 000000（除非明确前缀）
    if c.is_pure_digits
        && c.normalized.len() >= 6
        && c.normalized.bytes().all(|b| b == c.normalized.as_bytes()[0])
        && !has_strong_prefix(before)
    {
        return true;
    }

    // 常见 HTTP 状态码或非验证码词（如 UTF8 / BASE64 / SHA256 / COVID19）
    if matches!(c.normalized.as_str(), "BASE64" | "SHA256" | "SHA512" | "UTF8MB4" | "OAUTH2" | "TLS12" | "TLS13" | "HTTP11" | "HTTP20") {
        return true;
    }

    // 有效时长误判：紧跟 分钟/小时/秒/minutes/hours/seconds
    if after_trim.starts_with("分钟")
        || after_trim.starts_with("小时")
        || after_trim.starts_with("秒")
        || after_low.trim_start().starts_with("min")
        || after_low.trim_start().starts_with("hour")
        || after_low.trim_start().starts_with("sec")
        || after_low.trim_start().starts_with("day")
    {
        return true;
    }

    false
}

fn context_window(text: &str, start: usize, end: usize, chars: usize) -> (&str, &str) {
    let b_start = text[..start]
        .char_indices()
        .rev()
        .nth(chars)
        .map(|(i, _)| i)
        .unwrap_or(0);
    let a_end = text[end..]
        .char_indices()
        .nth(chars)
        .map(|(i, _)| end + i)
        .unwrap_or(text.len());
    (&text[b_start..start], &text[end..a_end])
}

fn has_keyword(ctx: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?i)(?:验证码|校验码|动态码|确认码|安全码|登录码|注册码|口令|一次性密码|code|verification|verify|otp|one[- ]time|passcode|pin\b|security\s*code|auth\s*code|login\s*code|sign[- ]in\s*code|confirm|2fa|mfa|token)").unwrap()
    });
    re.is_match(ctx)
}

fn has_strong_prefix(before: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?i)(?:验证码|校验码|动态码|确认码|安全码|登录码|verification\s*code|security\s*code|login\s*code|sign[- ]in\s*code|one[- ]time\s*(?:code|passcode|password)|passcode|otp|code\s+is|code)\s*(?:为|是|：|:|is)?\s*[【\[\(\*`「“]?\s*$").unwrap()
    });
    re.is_match(before)
}

fn is_standalone_line(text: &str, start: usize, end: usize) -> bool {
    let line_start = text[..start].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end = text[end..].find('\n').map(|i| end + i).unwrap_or(text.len());
    let before = text[line_start..start].trim();
    let after = text[end..line_end].trim();
    let ok = |s: &str| s.chars().all(|c| matches!(c, '*' | '`' | '[' | ']' | '【' | '】' | '|' | '-' | ' ' | '\t'));
    ok(before) && ok(after)
}

fn find_footer_offset(text: &str) -> Option<usize> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?im)(?:unsubscribe|退订|取消订阅|©\s*20\d\d|copyright\s*©|all\s+rights\s+reserved|版权所有)").unwrap()
    });
    re.find(text).map(|m| m.start())
}

fn inside_url(text: &str, start: usize, end: usize) -> bool {
    let line_start = text[..start].rfind(['\n', ' ', '\t', '<', '(', '"', '\'']).map(|i| i + 1).unwrap_or(0);
    let line_end = text[end..].find(['\n', ' ', '\t', '>', ')', '"', '\'']).map(|i| end + i).unwrap_or(text.len());
    let token = &text[line_start..line_end];
    token.starts_with("http://") || token.starts_with("https://")
}
