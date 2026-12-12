//! 从 aerc accounts.conf 导入账号。
//! 密码：先在 env_file 里找相同的值 → env:变量名；找不到就存进钥匙串 → keychain:mcode/<id>

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use percent_encoding::percent_decode_str;

use super::AccountCfg;
use crate::account::provider;

#[derive(Debug, Clone)]
pub struct Imported {
    pub cfg: AccountCfg,
    /// 需要写入钥匙串的明文（只在内存里）
    pub keychain_secret: Option<String>,
    pub note: String,
}

pub fn aerc_paths() -> Vec<PathBuf> {
    let home = dirs::home_dir().unwrap_or_default();
    vec![home.join(".config/aerc/accounts.conf"), home.join("Library/Preferences/aerc/accounts.conf")]
}

pub fn find_aerc() -> Option<PathBuf> {
    aerc_paths().into_iter().find(|p| p.exists())
}

fn parse_ini(text: &str) -> Vec<(String, HashMap<String, String>)> {
    let mut out: Vec<(String, HashMap<String, String>)> = vec![];
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') || l.starts_with(';') {
            continue;
        }
        if l.starts_with('[') && l.ends_with(']') {
            out.push((l[1..l.len() - 1].trim().to_string(), HashMap::new()));
            continue;
        }
        if let (Some((k, v)), Some(last)) = (l.split_once('='), out.last_mut()) {
            last.1.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    out
}

struct SourceUrl {
    scheme: String,
    user: String,
    pass: Option<String>,
    host: String,
    port: Option<u16>,
}

fn parse_source(s: &str) -> Option<SourceUrl> {
    let (scheme, rest) = s.split_once("://")?;
    let (cred, hostport) = rest.rsplit_once('@')?;
    let (user, pass) = match cred.split_once(':') {
        Some((u, p)) => (u, Some(p)),
        None => (cred, None),
    };
    let hostport = hostport.trim_end_matches('/');
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().ok()),
        None => (hostport, None),
    };
    let dec = |x: &str| percent_decode_str(x).decode_utf8_lossy().into_owned();
    Some(SourceUrl { scheme: scheme.to_string(), user: dec(user), pass: pass.map(dec), host: host.to_string(), port })
}

pub fn make_id(section: &str) -> String {
    let s = section.trim().to_ascii_lowercase().replace([' ', ','], "-");
    if let Some(rest) = s.strip_prefix("gmail-") {
        return format!("g-{rest}");
    }
    s
}

pub fn default_groups(prov: Option<&provider::Provider>) -> Vec<String> {
    match prov {
        Some(p) if p.proxy => vec![p.name.to_string()],
        Some(_) => vec!["国内".to_string()],
        None => vec![],
    }
}

/// existing_emails：已在配置里的邮箱（跳过）；env：env_file 内容
pub fn from_aerc(path: &Path, env: &HashMap<String, String>, existing_emails: &[String]) -> Result<Vec<Imported>> {
    let text = std::fs::read_to_string(path).with_context(|| format!("读取 {}", path.display()))?;
    let mut out = vec![];
    for (section, kv) in parse_ini(&text) {
        let Some(src) = kv.get("source").and_then(|s| parse_source(s)) else { continue };
        if !src.scheme.starts_with("imap") {
            continue;
        }
        let email = kv
            .get("from")
            .map(|f| {
                // "Name <a@b>" 或 "a@b"
                match (f.find('<'), f.find('>')) {
                    (Some(i), Some(j)) if j > i => f[i + 1..j].to_string(),
                    _ => f.clone(),
                }
            })
            .filter(|e| e.contains('@'))
            .unwrap_or_else(|| src.user.clone());
        if existing_emails.iter().any(|e| e.eq_ignore_ascii_case(&email)) {
            continue;
        }
        let id = make_id(&section);
        let prov = provider::by_email(&email).or_else(|| provider::by_host(&src.host));
        let mut cfg = AccountCfg { id: id.clone(), email: email.clone(), groups: default_groups(prov), ..Default::default() };
        if prov.is_none() || prov.map(|p| p.host) != Some(src.host.as_str()) {
            cfg.host = Some(src.host.clone());
            cfg.port = src.port;
        }
        if !src.user.eq_ignore_ascii_case(&email) {
            cfg.login = Some(src.user.clone());
        }
        if src.scheme == "imap" {
            cfg.tls = Some("starttls".into());
        } else if src.scheme == "imap+insecure" {
            cfg.tls = Some("none".into());
        }
        let aerc_proxy = kv.get("proxy").cloned();
        let prov_proxy = prov.map(|p| p.proxy).unwrap_or(false);
        match (&aerc_proxy, prov_proxy) {
            (Some(p), false) => cfg.proxy = Some(p.clone()),
            (None, true) => cfg.proxy = Some("none".into()),
            _ => {}
        }
        let mut keychain_secret = None;
        let note;
        match src.pass {
            Some(pass) if !pass.is_empty() => {
                let mut names: Vec<&String> = env.iter().filter(|(_, v)| **v == pass).map(|(k, _)| k).collect();
                names.sort();
                if let Some(name) = names.first() {
                    cfg.password = format!("env:{name}");
                    note = format!("密码对应 env:{name}");
                } else {
                    cfg.password = format!("keychain:mcode/{id}");
                    keychain_secret = Some(pass);
                    note = format!("密码存入钥匙串 mcode/{id}");
                }
            }
            _ => {
                if let Some(cmd) = kv.get("source-cred-cmd") {
                    cfg.password = format!("cmd:{cmd}");
                    note = "密码来自 source-cred-cmd".into();
                } else {
                    cfg.password = format!("keychain:mcode/{id}");
                    note = format!("aerc 里没有密码，需要手动执行：security add-generic-password -s mcode -a {id} -w");
                }
            }
        }
        out.push(Imported { cfg, keychain_secret, note });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_aerc() {
        let dir = std::env::temp_dir().join(format!("mcode-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("accounts.conf");
        std::fs::write(
            &p,
            "[QQ]\nsource = imaps://10001%40qq.com:abc%2Fd@imap.qq.com:993\nfrom = 10001@qq.com\n\n[Gmail-94]\nsource = imaps://x94%40gmail.com:pw94@imap.gmail.com:993\nfrom = Me <x94@gmail.com>\nproxy = socks5://127.0.0.1:7890\n",
        )
        .unwrap();
        let mut env = HashMap::new();
        env.insert("QQ_CODE".to_string(), "abc/d".to_string());
        let r = from_aerc(&p, &env, &[]).unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].cfg.id, "qq");
        assert_eq!(r[0].cfg.password, "env:QQ_CODE");
        assert!(r[0].cfg.host.is_none());
        assert_eq!(r[1].cfg.id, "g-94");
        assert_eq!(r[1].cfg.email, "x94@gmail.com");
        assert_eq!(r[1].cfg.password, "keychain:mcode/g-94");
        assert_eq!(r[1].keychain_secret.as_deref(), Some("pw94"));
        assert!(r[1].cfg.proxy.is_none());
        let r = from_aerc(&p, &env, &["x94@gmail.com".into()]).unwrap();
        assert_eq!(r.len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }
}
