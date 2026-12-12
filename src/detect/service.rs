//! 从发件人域名/名称推出常见服务名。

struct ServiceDef {
    name: &'static str,
    domains: &'static [&'static str],
}

const SERVICES: &[ServiceDef] = &[
    ServiceDef { name: "OpenAI", domains: &["openai.com", "chatgpt.com"] },
    ServiceDef { name: "Anthropic", domains: &["anthropic.com", "claude.ai"] },
    ServiceDef { name: "GitHub", domains: &["github.com"] },
    ServiceDef { name: "GitLab", domains: &["gitlab.com"] },
    ServiceDef { name: "Google", domains: &["google.com", "accounts.google.com", "youtube.com"] },
    ServiceDef { name: "Apple", domains: &["apple.com", "icloud.com"] },
    ServiceDef { name: "Microsoft", domains: &["microsoft.com", "accountprotection.microsoft.com", "live.com", "office365.com"] },
    ServiceDef { name: "AWS", domains: &["amazonaws.com", "aws.amazon.com", "amazon.com"] },
    ServiceDef { name: "Cloudflare", domains: &["cloudflare.com"] },
    ServiceDef { name: "Vercel", domains: &["vercel.com"] },
    ServiceDef { name: "Cursor", domains: &["cursor.sh", "cursor.com"] },
    ServiceDef { name: "Linear", domains: &["linear.app"] },
    ServiceDef { name: "Notion", domains: &["notion.so", "makenotion.com"] },
    ServiceDef { name: "Figma", domains: &["figma.com"] },
    ServiceDef { name: "Stripe", domains: &["stripe.com"] },
    ServiceDef { name: "Discord", domains: &["discord.com", "discordapp.com"] },
    ServiceDef { name: "Slack", domains: &["slack.com"] },
    ServiceDef { name: "X/Twitter", domains: &["x.com", "twitter.com"] },
    ServiceDef { name: "Telegram", domains: &["telegram.org"] },
    ServiceDef { name: "Reddit", domains: &["reddit.com", "redditmail.com"] },
    ServiceDef { name: "Steam", domains: &["steampowered.com", "valvesoftware.com"] },
    ServiceDef { name: "Epic", domains: &["epicgames.com"] },
    ServiceDef { name: "PayPal", domains: &["paypal.com"] },
    ServiceDef { name: "Binance", domains: &["binance.com", "ses.binance.com"] },
    ServiceDef { name: "OKX", domains: &["okx.com"] },
    ServiceDef { name: "1Password", domains: &["1password.com"] },
    ServiceDef { name: "Bitwarden", domains: &["bitwarden.com"] },
    ServiceDef { name: "Tailscale", domains: &["tailscale.com"] },
    ServiceDef { name: "Supabase", domains: &["supabase.io", "supabase.com"] },
    ServiceDef { name: "HuggingFace", domains: &["huggingface.co"] },
    ServiceDef { name: "NVIDIA", domains: &["nvidia.com"] },
    ServiceDef { name: "Oracle", domains: &["oracle.com"] },
    ServiceDef { name: "DigitalOcean", domains: &["digitalocean.com"] },
    ServiceDef { name: "Vultr", domains: &["vultr.com"] },
    ServiceDef { name: "Hetzner", domains: &["hetzner.com", "hetzner.de"] },
    ServiceDef { name: "腾讯云", domains: &["tencentcloud.com", "qcloud.com", "cloud.tencent.com"] },
    ServiceDef { name: "腾讯", domains: &["tencent.com", "qq.com"] },
    ServiceDef { name: "阿里云", domains: &["aliyun.com", "alibabacloud.com", "alibaba-inc.com"] },
    ServiceDef { name: "支付宝", domains: &["alipay.com"] },
    ServiceDef { name: "网易", domains: &["163.com", "126.com", "netease.com"] },
    ServiceDef { name: "字节/火山", domains: &["bytedance.com", "volcengine.com", "feishu.cn", "larksuite.com"] },
    ServiceDef { name: "华为云", domains: &["huaweicloud.com", "huawei.com"] },
    ServiceDef { name: "百度", domains: &["baidu.com"] },
    ServiceDef { name: "京东", domains: &["jd.com"] },
    ServiceDef { name: "哔哩哔哩", domains: &["bilibili.com"] },
    ServiceDef { name: "知乎", domains: &["zhihu.com"] },
    ServiceDef { name: "小红书", domains: &["xiaohongshu.com"] },
    ServiceDef { name: "智谱", domains: &["zhipuai.cn", "bigmodel.cn"] },
    ServiceDef { name: "硅基流动", domains: &["siliconflow.cn", "siliconflow.com"] },
    ServiceDef { name: "DeepSeek", domains: &["deepseek.com"] },
    ServiceDef { name: "月之暗面", domains: &["moonshot.cn", "kimi.ai"] },
    ServiceDef { name: "NodeSeek", domains: &["nodeseek.com"] },
    ServiceDef { name: "Linux.do", domains: &["linux.do"] },
];

pub fn detect(from_email: &str, from_name: Option<&str>, _subject: &str) -> Option<String> {
    let domain = from_email.rsplit('@').next()?.trim().to_ascii_lowercase();
    for s in SERVICES {
        if s.domains.iter().any(|&d| domain == d || domain.ends_with(&format!(".{d}"))) {
            return Some(s.name.to_string());
        }
    }
    if let Some(name) = from_name {
        let n = name.trim();
        if !n.is_empty() && !n.contains('@') && n.chars().count() <= 20 {
            return Some(n.to_string());
        }
    }
    None
}

pub fn is_known(service: Option<&str>) -> bool {
    let Some(name) = service else { return false };
    SERVICES.iter().any(|s| s.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_subdomains() {
        assert_eq!(detect("noreply@tm.openai.com", None, "").as_deref(), Some("OpenAI"));
        assert_eq!(detect("noreply@notice.aliyun.com", None, "").as_deref(), Some("阿里云"));
        assert_eq!(detect("noreply@mail.cloud.tencent.com", None, "").as_deref(), Some("腾讯云"));
        assert_eq!(detect("a@unknown.xyz", Some("MyApp"), "").as_deref(), Some("MyApp"));
    }
}
