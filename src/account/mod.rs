//! 账号：把配置解析成可连接的账号，处理选择器和分组。

pub mod alias;
pub mod provider;

use anyhow::{anyhow, bail, Result};

use crate::config::{AccountCfg, Config};
use crate::secret::SecretRef;
use provider::Tls;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyKind {
    Socks5,
    Http,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proxy {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    pub auth: Option<(String, String)>,
}

impl Proxy {
    pub fn parse(s: &str) -> Result<Proxy> {
        let (kind, rest) = if let Some(r) = s.strip_prefix("socks5://").or_else(|| s.strip_prefix("socks5h://")) {
            (ProxyKind::Socks5, r)
        } else if let Some(r) = s.strip_prefix("http://") {
            (ProxyKind::Http, r)
        } else {
            bail!("代理地址需要以 socks5:// 或 http:// 开头：{s}");
        };
        let rest = rest.trim_end_matches('/');
        let (auth, hostport) = match rest.rsplit_once('@') {
            Some((a, h)) => {
                let (u, p) = a.split_once(':').unwrap_or((a, ""));
                (Some((u.to_string(), p.to_string())), h)
            }
            None => (None, rest),
        };
        let (host, port) = hostport.rsplit_once(':').ok_or_else(|| anyhow!("代理地址缺少端口：{s}"))?;
        let port: u16 = port.parse().map_err(|_| anyhow!("代理端口无效：{s}"))?;
        Ok(Proxy { kind, host: host.to_string(), port, auth })
    }

    pub fn display(&self) -> String {
        let scheme = match self.kind {
            ProxyKind::Socks5 => "socks5",
            ProxyKind::Http => "http",
        };
        format!("{scheme}://{}:{}", self.host, self.port)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    Password,
    OAuth2,
}

#[derive(Debug, Clone)]
pub struct Account {
    pub id: String,
    pub email: String,
    pub login: String,
    pub provider: Option<&'static provider::Provider>,
    pub host: String,
    pub port: u16,
    pub tls: Tls,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_tls: Tls,
    pub from_name: Option<String>,
    pub proxy: Option<Proxy>,
    pub imap_id: bool,
    /// None 表示自动：INBOX + 垃圾箱
    pub folders: Option<Vec<String>>,
    pub password: SecretRef,
    pub auth: AuthMode,
    pub oauth_client_id: Option<String>,
    pub oauth_tenant: Option<String>,
    pub signature: Option<String>,
    pub append_sent: bool,
    pub groups: Vec<String>,
    pub enabled: bool,
    pub color: Option<String>,
}

impl Account {
    pub fn from_cfg(c: &AccountCfg, cfg: &Config) -> Result<Account> {
        let prov = match &c.provider {
            Some(name) => Some(provider::by_name(name).ok_or_else(|| anyhow!("账号 {} 的 provider 未知：{}", c.id, name))?),
            None => provider::by_email(&c.email).or_else(|| c.host.as_deref().and_then(provider::by_host)),
        };
        let host = match (&c.host, prov) {
            (Some(h), _) => h.clone(),
            (None, Some(p)) => p.host.to_string(),
            (None, None) => bail!("账号 {} 无法识别服务商，请填写 host 或 provider", c.id),
        };
        let tls = match &c.tls {
            Some(t) => Tls::parse(t).ok_or_else(|| anyhow!("账号 {} 的 tls 无效：{t}", c.id))?,
            None => prov.map(|p| p.tls).unwrap_or(Tls::Implicit),
        };
        let port = c.port.or(prov.map(|p| p.port)).unwrap_or(match tls {
            Tls::Implicit => 993,
            _ => 143,
        });
        let smtp_host = match (&c.smtp_host, prov) {
            (Some(h), _) => h.clone(),
            (None, Some(p)) => p.smtp_host.to_string(),
            (None, None) => {
                if let Some(rest) = host.strip_prefix("imap.") {
                    format!("smtp.{rest}")
                } else {
                    host.clone()
                }
            }
        };
        let smtp_tls = match &c.smtp_tls {
            Some(t) => Tls::parse(t).ok_or_else(|| anyhow!("账号 {} 的 smtp_tls 无效：{t}", c.id))?,
            None => prov.map(|p| p.smtp_tls).unwrap_or(Tls::Implicit),
        };
        let smtp_port = c.smtp_port.or(prov.map(|p| p.smtp_port)).unwrap_or(match smtp_tls {
            Tls::Implicit => 465,
            Tls::StartTls => 587,
            Tls::None => 25,
        });
        let wants_proxy = cfg.proxy.enabled && prov.map(|p| p.proxy).unwrap_or(false);
        let proxy = match c.proxy.as_deref() {
            None | Some("default") => {
                if wants_proxy && !cfg.proxy.default.is_empty() {
                    Some(Proxy::parse(&cfg.proxy.default)?)
                } else {
                    None
                }
            }
            Some("none") | Some("off") | Some("") => None,
            Some("on") | Some("yes") => {
                if cfg.proxy.default.is_empty() {
                    bail!("账号 {} 开启了代理，但 [proxy].default 为空", c.id);
                }
                Some(Proxy::parse(&cfg.proxy.default)?)
            }
            Some(url) => Some(Proxy::parse(url)?),
        };
        let auth = if c.auth.as_deref().map(|s| s.eq_ignore_ascii_case("oauth2")).unwrap_or(false)
            || c.password.trim().eq_ignore_ascii_case("oauth2")
        {
            AuthMode::OAuth2
        } else {
            AuthMode::Password
        };
        let password = if auth == AuthMode::OAuth2 && c.password.trim().is_empty() {
            SecretRef::OAuth2
        } else {
            SecretRef::parse(&c.password)?
        };
        Ok(Account {
            id: c.id.clone(),
            email: c.email.clone(),
            login: c.login.clone().unwrap_or_else(|| c.email.clone()),
            provider: prov,
            host,
            port,
            tls,
            smtp_host,
            smtp_port,
            smtp_tls,
            from_name: c.from_name.clone(),
            proxy,
            imap_id: c.imap_id.or(prov.map(|p| p.imap_id)).unwrap_or(false),
            folders: c.folders.clone(),
            password,
            auth,
            oauth_client_id: c.oauth_client_id.clone(),
            oauth_tenant: c.oauth_tenant.clone(),
            signature: c.signature.clone(),
            append_sent: c.append_sent.unwrap_or(cfg.append_sent),
            groups: c.groups.clone(),
            enabled: c.enabled.unwrap_or(true),
            color: c.color.clone(),
        })
    }

    pub fn junk_names(&self) -> &'static [&'static str] {
        self.provider.map(|p| p.junk_names).unwrap_or(&["Junk", "Spam", "垃圾邮件", "垃圾箱"])
    }

    pub fn provider_name(&self) -> &str {
        self.provider.map(|p| p.name).unwrap_or("custom")
    }
}

pub fn load_all(cfg: &Config) -> Result<Vec<Account>> {
    cfg.accounts.iter().map(|c| Account::from_cfg(c, cfg)).collect()
}

/// 账号选择：-a 列表（逗号分隔、可重复、支持 * 通配）、-g 分组、-x 排除
#[derive(Debug, Default, Clone)]
pub struct Selector {
    pub ids: Vec<String>,
    pub groups: Vec<String>,
    pub exclude: Vec<String>,
    /// 为 true 时停用的账号也算
    pub include_disabled: bool,
}

fn split_list(v: &[String]) -> Vec<String> {
    v.iter().flat_map(|s| s.split(',')).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}

pub fn wildcard(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti, mut star, mut mark) = (0usize, 0usize, None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

impl Selector {
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty() && self.groups.is_empty()
    }

    pub fn apply(&self, accounts: &[Account]) -> Result<Vec<Account>> {
        let ids = split_list(&self.ids);
        let groups = split_list(&self.groups);
        let exclude = split_list(&self.exclude);
        for id in &ids {
            if !id.contains('*') && !id.contains('?') && !accounts.iter().any(|a| &a.id == id || a.email.eq_ignore_ascii_case(id)) {
                bail!("没有账号 {id}（mcode account list 查看）");
            }
        }
        for g in &groups {
            if !accounts.iter().any(|a| a.groups.iter().any(|x| x == g)) {
                bail!("没有分组 {g}");
            }
        }
        let out: Vec<Account> = accounts
            .iter()
            .filter(|a| {
                let exact_id = ids.iter().any(|p| !p.contains('*') && !p.contains('?') && (p == &a.id || a.email.eq_ignore_ascii_case(p)));
                let by_id = ids.iter().any(|p| wildcard(p, &a.id) || a.email.eq_ignore_ascii_case(p));
                let by_group = groups.iter().any(|g| a.groups.iter().any(|x| x == g));
                let selected = if self.is_empty() { true } else { by_id || by_group };
                // 明确点名的账号即使停用也选上；通配符和分组不选停用账号
                let enabled_ok = a.enabled || self.include_disabled || exact_id;
                selected && enabled_ok && !exclude.iter().any(|p| wildcard(p, &a.id))
            })
            .cloned()
            .collect();
        Ok(out)
    }
}

/// 所有分组（按出现顺序），用于 TUI 侧栏
pub fn all_groups(accounts: &[Account]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for a in accounts {
        for g in &a.groups {
            if !out.contains(g) {
                out.push(g.clone());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(t: &str) -> Config {
        crate::config::parse(t).unwrap()
    }

    const T: &str = r#"
[proxy]
enabled = true
default = "socks5://127.0.0.1:7890"

[[account]]
id = "qq"
email = "1@qq.com"
password = "env:A"
groups = ["cn"]
[[account]]
id = "g-94"
email = "x94@gmail.com"
password = "env:B"
groups = ["gmail"]
[[account]]
id = "g-95"
email = "x95@gmail.com"
password = "env:C"
groups = ["gmail"]
enabled = false
[[account]]
id = "self"
email = "me@example.org"
host = "mail.example.org"
password = "env:D"
proxy = "none"
"#;

    #[test]
    fn resolve_presets() {
        let c = cfg(T);
        let a = load_all(&c).unwrap();
        assert_eq!(a[0].host, "imap.qq.com");
        assert!(a[0].imap_id);
        assert!(a[0].proxy.is_none());
        assert_eq!(a[1].host, "imap.gmail.com");
        assert_eq!(a[1].proxy.as_ref().unwrap().port, 7890);
        assert_eq!(a[3].port, 993);
        assert!(a[3].proxy.is_none());
    }

    #[test]
    fn selectors() {
        let c = cfg(T);
        let a = load_all(&c).unwrap();
        let all = Selector::default().apply(&a).unwrap();
        assert_eq!(all.len(), 3); // g-95 停用
        let s = Selector { ids: vec!["g-9*".into()], ..Default::default() };
        assert_eq!(s.apply(&a).unwrap().len(), 1);
        let s = Selector { ids: vec!["g-95".into()], ..Default::default() };
        assert_eq!(s.apply(&a).unwrap().len(), 1); // 点名可选停用账号
        let s = Selector { groups: vec!["gmail".into()], include_disabled: true, exclude: vec!["g-94".into()], ..Default::default() };
        assert_eq!(s.apply(&a).unwrap()[0].id, "g-95");
        let s = Selector { ids: vec!["nope".into()], ..Default::default() };
        assert!(s.apply(&a).is_err());
    }

    #[test]
    fn proxy_parse() {
        let p = Proxy::parse("socks5://u:p@127.0.0.1:1080").unwrap();
        assert_eq!(p.auth, Some(("u".into(), "p".into())));
        assert_eq!(Proxy::parse("http://127.0.0.1:7890").unwrap().kind, ProxyKind::Http);
        assert!(Proxy::parse("127.0.0.1:7890").is_err());
    }

    #[test]
    fn wildcards() {
        assert!(wildcard("g-*", "g-95"));
        assert!(wildcard("*", "x"));
        assert!(wildcard("g-9?", "g-95"));
        assert!(!wildcard("g-9?", "g-951"));
    }
}
