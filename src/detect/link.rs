//! 验证/登录/激活/重置密码链接识别。

use std::sync::OnceLock;

use regex::Regex;

use crate::mail::{Link, Mail, Scored};

const MIN_SCORE: i32 = 35;

pub fn extract(mail: &Mail) -> Option<Scored<Link>> {
    let mut best: Option<Scored<Link>> = None;
    for link in &mail.links {
        let score = score_link(link, &mail.subject);
        if score >= MIN_SCORE {
            if best.as_ref().map(|b| score > b.score).unwrap_or(true) {
                best = Some(Scored { value: link.clone(), score });
            }
        }
    }
    best
}

fn score_link(link: &Link, subject: &str) -> i32 {
    static RE_BAD_TEXT: OnceLock<Regex> = OnceLock::new();
    static RE_BAD_URL: OnceLock<Regex> = OnceLock::new();
    static RE_GOOD_TEXT: OnceLock<Regex> = OnceLock::new();
    static RE_GOOD_URL: OnceLock<Regex> = OnceLock::new();
    static RE_SUBJ: OnceLock<Regex> = OnceLock::new();

    let re_bad_text = RE_BAD_TEXT.get_or_init(|| {
        Regex::new(r"(?i)(?:unsubscribe|privacy|terms|policy|help\s*center|support|contact\s*us|twitter|facebook|instagram|linkedin|youtube|github\.com/status|退订|取消订阅|隐私|条款|帮助中心|联系我们)").unwrap()
    });
    let re_bad_url = RE_BAD_URL.get_or_init(|| {
        Regex::new(r"(?i)(?:unsubscribe|optout|opt-out|privacy|terms|legal|twitter\.com|x\.com|facebook\.com|instagram\.com|linkedin\.com|youtube\.com|mailto:|\.(?:png|jpg|jpeg|gif|svg|css|ico)(?:\?|$))").unwrap()
    });
    let re_good_text = RE_GOOD_TEXT.get_or_init(|| {
        Regex::new(r"(?i)(?:verify|confirm|activate|sign\s*in|log\s*in|magic\s*link|reset\s*(?:your\s*)?password|accept\s*invite|complete\s*registration|验证|确认|激活|立即登录|点击登录|重置密码|接受邀请)").unwrap()
    });
    let re_good_url = RE_GOOD_URL.get_or_init(|| {
        Regex::new(r"(?i)(?:/verify|/confirm|/activate|/magic|/auth|/login|/signin|/sign-in|/reset|/password|/invite|/email-confirm|[?&](?:token|code|oobcode|sig|key|ticket)=)").unwrap()
    });
    let re_subj = RE_SUBJ.get_or_init(|| {
        Regex::new(r"(?i)(?:verify|confirm|activate|sign\s*in|log\s*in|magic|reset|password|invite|验证|确认|激活|登录|重置|邀请)").unwrap()
    });

    if re_bad_text.is_match(&link.text) || re_bad_url.is_match(&link.url) {
        return -100;
    }

    let mut score = 0;
    if !link.text.is_empty() && re_good_text.is_match(&link.text) {
        score += 50;
    }
    if re_good_url.is_match(&link.url) {
        score += 35;
    }
    // 带较长 token 参数的链接常见于一次性验证链接
    if link.url.contains('?') && link.url.len() >= 60 {
        score += 10;
    }
    if re_subj.is_match(subject) && score > 0 {
        score += 10;
    }
    // 裸根域名（如 https://openai.com/）不是验证链接
    let after_scheme = link.url.split("://").nth(1).unwrap_or("");
    let path = after_scheme.split_once('/').map(|x| x.1).unwrap_or("");
    if path.is_empty() {
        score -= 50;
    }
    score
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_verify_not_unsubscribe() {
        let links = vec![
            Link { text: "Unsubscribe".into(), url: "https://example.com/unsubscribe?id=123456789012345678901234567890".into() },
            Link { text: "Verify my email".into(), url: "https://example.com/verify?token=abcdef1234567890abcdef".into() },
            Link { text: "Home".into(), url: "https://example.com/".into() },
        ];
        assert!(score_link(&links[0], "Verify your email") < 0);
        assert!(score_link(&links[1], "Verify your email") >= 80);
        assert!(score_link(&links[2], "Verify your email") < 0);
    }
}
