//! 服务商预设表：只写邮箱时按域名自动套用。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tls {
    Implicit,
    StartTls,
    None,
}

impl Tls {
    pub fn parse(s: &str) -> Option<Tls> {
        match s.to_ascii_lowercase().as_str() {
            "implicit" | "tls" | "ssl" => Some(Tls::Implicit),
            "starttls" => Some(Tls::StartTls),
            "none" | "plain" => Some(Tls::None),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Provider {
    pub name: &'static str,
    pub domains: &'static [&'static str],
    pub host: &'static str,
    pub port: u16,
    pub tls: Tls,
    pub smtp_host: &'static str,
    pub smtp_port: u16,
    pub smtp_tls: Tls,
    /// 是否默认走代理（境外服务）
    pub proxy: bool,
    /// 登录后是否发送 IMAP ID（网易系必须）
    pub imap_id: bool,
    /// 服务器没有 \Junk 标记时用来匹配垃圾箱的名字
    pub junk_names: &'static [&'static str],
    /// 凭据说明，用于 account add 提示
    pub credential_hint: &'static str,
}

const CN_JUNK: &[&str] = &["垃圾箱", "垃圾邮件", "Junk", "Spam", "&V4NXPpCuTvY-", "&V4NXPnux-"];

pub const PROVIDERS: &[Provider] = &[
    Provider { name: "qq", domains: &["qq.com", "foxmail.com", "vip.qq.com"], host: "imap.qq.com", port: 993, tls: Tls::Implicit, smtp_host: "smtp.qq.com", smtp_port: 465, smtp_tls: Tls::Implicit, proxy: false, imap_id: true, junk_names: CN_JUNK, credential_hint: "QQ 邮箱设置 → 账户 → 开启 IMAP 后生成的授权码" },
    Provider { name: "exmail", domains: &[], host: "imap.exmail.qq.com", port: 993, tls: Tls::Implicit, smtp_host: "smtp.exmail.qq.com", smtp_port: 465, smtp_tls: Tls::Implicit, proxy: false, imap_id: true, junk_names: CN_JUNK, credential_hint: "腾讯企业邮客户端专用密码" },
    Provider { name: "163", domains: &["163.com", "vip.163.com"], host: "imap.163.com", port: 993, tls: Tls::Implicit, smtp_host: "smtp.163.com", smtp_port: 465, smtp_tls: Tls::Implicit, proxy: false, imap_id: true, junk_names: CN_JUNK, credential_hint: "网易邮箱设置 → POP3/SMTP/IMAP → 授权码" },
    Provider { name: "126", domains: &["126.com", "vip.126.com"], host: "imap.126.com", port: 993, tls: Tls::Implicit, smtp_host: "smtp.126.com", smtp_port: 465, smtp_tls: Tls::Implicit, proxy: false, imap_id: true, junk_names: CN_JUNK, credential_hint: "网易邮箱授权码" },
    Provider { name: "yeah", domains: &["yeah.net"], host: "imap.yeah.net", port: 993, tls: Tls::Implicit, smtp_host: "smtp.yeah.net", smtp_port: 465, smtp_tls: Tls::Implicit, proxy: false, imap_id: true, junk_names: CN_JUNK, credential_hint: "网易邮箱授权码" },
    Provider { name: "sina", domains: &["sina.com", "sina.cn", "vip.sina.com"], host: "imap.sina.com", port: 993, tls: Tls::Implicit, smtp_host: "smtp.sina.com", smtp_port: 465, smtp_tls: Tls::Implicit, proxy: false, imap_id: true, junk_names: CN_JUNK, credential_hint: "新浪邮箱授权码" },
    Provider { name: "sohu", domains: &["sohu.com"], host: "imap.sohu.com", port: 993, tls: Tls::Implicit, smtp_host: "smtp.sohu.com", smtp_port: 465, smtp_tls: Tls::Implicit, proxy: false, imap_id: true, junk_names: CN_JUNK, credential_hint: "搜狐邮箱独立密码" },
    Provider { name: "aliyun", domains: &["aliyun.com"], host: "imap.aliyun.com", port: 993, tls: Tls::Implicit, smtp_host: "smtp.aliyun.com", smtp_port: 465, smtp_tls: Tls::Implicit, proxy: false, imap_id: true, junk_names: CN_JUNK, credential_hint: "阿里邮箱密码" },
    Provider { name: "139", domains: &["139.com"], host: "imap.139.com", port: 993, tls: Tls::Implicit, smtp_host: "smtp.139.com", smtp_port: 465, smtp_tls: Tls::Implicit, proxy: false, imap_id: true, junk_names: CN_JUNK, credential_hint: "139 邮箱授权码" },
    Provider { name: "gmail", domains: &["gmail.com", "googlemail.com"], host: "imap.gmail.com", port: 993, tls: Tls::Implicit, smtp_host: "smtp.gmail.com", smtp_port: 465, smtp_tls: Tls::Implicit, proxy: true, imap_id: false, junk_names: &["[Gmail]/Spam", "[Gmail]/垃圾邮件", "Spam"], credential_hint: "Google 账号 → 安全性 → 应用专用密码（需开两步验证）" },
    Provider { name: "outlook", domains: &["outlook.com", "hotmail.com", "live.com", "msn.com"], host: "outlook.office365.com", port: 993, tls: Tls::Implicit, smtp_host: "smtp.office365.com", smtp_port: 587, smtp_tls: Tls::StartTls, proxy: true, imap_id: false, junk_names: &["Junk", "Junk Email"], credential_hint: "微软已关闭密码登录，需要 OAuth（v0.3）" },
    Provider { name: "yahoo", domains: &["yahoo.com", "ymail.com"], host: "imap.mail.yahoo.com", port: 993, tls: Tls::Implicit, smtp_host: "smtp.mail.yahoo.com", smtp_port: 465, smtp_tls: Tls::Implicit, proxy: true, imap_id: false, junk_names: &["Bulk", "Bulk Mail", "Spam"], credential_hint: "Yahoo 应用专用密码" },
    Provider { name: "proton", domains: &["proton.me", "protonmail.com", "pm.me"], host: "127.0.0.1", port: 1143, tls: Tls::StartTls, smtp_host: "127.0.0.1", smtp_port: 1025, smtp_tls: Tls::StartTls, proxy: false, imap_id: false, junk_names: &["Spam"], credential_hint: "Proton Bridge 显示的 IMAP 密码" },
];

pub fn by_name(name: &str) -> Option<&'static Provider> {
    let n = name.to_ascii_lowercase();
    PROVIDERS.iter().find(|p| p.name == n)
}

pub fn by_email(email: &str) -> Option<&'static Provider> {
    let domain = email.rsplit('@').next()?.to_ascii_lowercase();
    PROVIDERS.iter().find(|p| p.domains.iter().any(|d| *d == domain))
}

pub fn by_host(host: &str) -> Option<&'static Provider> {
    let h = host.to_ascii_lowercase();
    PROVIDERS.iter().find(|p| p.host == h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_by_domain() {
        assert_eq!(by_email("a@qq.com").unwrap().name, "qq");
        assert_eq!(by_email("a@FoxMail.com").unwrap().name, "qq");
        assert_eq!(by_email("a@163.com").unwrap().name, "163");
        assert_eq!(by_email("x@gmail.com").unwrap().name, "gmail");
        assert!(by_email("x@example.org").is_none());
    }
}
