//! 常见服务的精确验证码规则（命中直接采用高分，不走模糊打分）。

use std::sync::OnceLock;

use regex::Regex;

use crate::mail::Mail;

struct ServiceRule {
    service: &'static str,
    pattern: &'static str,
}

const RULES: &[ServiceRule] = &[
    // Google: "G-482913 is your Google verification code"
    ServiceRule { service: "Google", pattern: r"\bG-(\d{6})\b" },
    // OpenAI: "Your ChatGPT code is 482913" / "Your verification code is 482913"
    ServiceRule { service: "OpenAI", pattern: r"(?i)(?:code\s+is|enter\s+this\s+code)[:\s]+(\d{6})\b" },
    // GitHub: "Verification code: 482913" 或 8 位数字
    ServiceRule { service: "GitHub", pattern: r"(?i)(?:verification|launch|device)\s+code[:\s]+([0-9A-Z-]{6,9})\b" },
    // Steam Guard: 5 位大写字母数字混合（如 K7P2M）
    ServiceRule { service: "Steam", pattern: r"(?m)^\s*([A-Z0-9]{5})\s*$" },
    // Apple: 6 位数字验证码
    ServiceRule { service: "Apple", pattern: r"(?i)(?:verification code|验证码)[：:\s]+(\d{6})\b" },
    // Anthropic / Claude
    ServiceRule { service: "Anthropic", pattern: r"(?i)(?:sign-in|verification|login)\s+code[:\s]+(\d{6})\b" },
];

fn compiled() -> &'static Vec<(&'static str, Regex)> {
    static RE: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    RE.get_or_init(|| RULES.iter().map(|r| (r.service, Regex::new(r.pattern).unwrap())).collect())
}

pub fn match_service_rule(mail: &Mail) -> Option<String> {
    let svc = mail.service.as_deref()?;
    let head: String = mail.body.chars().take(2000).collect();
    for (s, re) in compiled() {
        if *s != svc {
            continue;
        }
        for hay in [mail.subject.as_str(), head.as_str()] {
            if let Some(cap) = re.captures(hay) {
                if let Some(m) = cap.get(1) {
                    let raw = m.as_str();
                    // Steam 5 位至少包含一个数字或大写字母，排除纯英文常见词
                    if svc == "Steam" && raw.chars().all(|c| c.is_ascii_alphabetic()) {
                        continue;
                    }
                    let cleaned = raw.replace([' ', '-'], "");
                    if (4..=8).contains(&cleaned.len()) {
                        return Some(cleaned);
                    }
                }
            }
        }
    }
    None
}
