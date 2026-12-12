//! 凭据引用解析：env: / op:// / keychain: / cmd:

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use anyhow::{anyhow, bail, Context, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretRef {
    Env(String),
    Op(String),
    Keychain { service: String, account: String },
    Cmd(String),
    OAuth2,
}

impl SecretRef {
    pub fn parse(s: &str) -> Result<SecretRef> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("oauth2") {
            return Ok(SecretRef::OAuth2);
        }
        if let Some(v) = s.strip_prefix("env:") {
            if v.is_empty() {
                bail!("env: 后面需要变量名");
            }
            return Ok(SecretRef::Env(v.to_string()));
        }
        if s.starts_with("op://") {
            return Ok(SecretRef::Op(s.to_string()));
        }
        if let Some(v) = s.strip_prefix("keychain:") {
            let (service, account) = v.split_once('/').ok_or_else(|| anyhow!("keychain: 格式应为 keychain:服务名/账户名"))?;
            return Ok(SecretRef::Keychain { service: service.into(), account: account.into() });
        }
        if let Some(v) = s.strip_prefix("cmd:") {
            if v.trim().is_empty() {
                bail!("cmd: 后面需要命令");
            }
            return Ok(SecretRef::Cmd(v.trim().to_string()));
        }
        bail!("不支持明文密码，请写成 env:变量名 / op://... / keychain:服务/账户 / cmd:命令")
    }

    pub fn describe(&self) -> String {
        match self {
            SecretRef::Env(v) => format!("env:{v}"),
            SecretRef::Op(v) => v.clone(),
            SecretRef::Keychain { service, account } => format!("keychain:{service}/{account}"),
            SecretRef::Cmd(c) => format!("cmd:{c}"),
            SecretRef::OAuth2 => "oauth2".into(),
        }
    }
}

/// 进程内凭据解析器，带缓存。密码只存在内存里。
pub struct Resolver {
    env_file: PathBuf,
    env_cache: Mutex<Option<HashMap<String, String>>>,
    cache: Mutex<HashMap<String, String>>,
}

impl Resolver {
    pub fn new(env_file: PathBuf) -> Self {
        Resolver { env_file, env_cache: Mutex::new(None), cache: Mutex::new(HashMap::new()) }
    }

    pub fn env_file(&self) -> &Path {
        &self.env_file
    }

    pub fn env_map(&self) -> HashMap<String, String> {
        let mut g = self.env_cache.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            *g = Some(read_env_file(&self.env_file).unwrap_or_default());
        }
        g.as_ref().cloned().unwrap_or_default()
    }

    pub fn resolve(&self, r: &SecretRef) -> Result<String> {
        if matches!(r, SecretRef::OAuth2) {
            bail!("该账号使用 OAuth2 认证，请先运行 mcode account auth <id>");
        }
        let key = r.describe();
        if let Some(v) = self.cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return Ok(v.clone());
        }
        let v = match r {
            SecretRef::Env(name) => {
                let map = self.env_map();
                match map.get(name) {
                    Some(v) => v.clone(),
                    None => std::env::var(name).map_err(|_| anyhow!("{} 和环境变量里都没有 {}", self.env_file.display(), name))?,
                }
            }
            SecretRef::Op(uri) => run_capture(Command::new("op").args(["read", "--no-newline", uri])).context("1Password op read 失败（op 已登录吗？）")?,
            SecretRef::Keychain { service, account } => {
                #[cfg(target_os = "macos")]
                {
                    run_capture(Command::new("security").args(["find-generic-password", "-s", service, "-a", account, "-w"]))
                        .with_context(|| format!("钥匙串里没有 {service}/{account}"))?
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = (service, account);
                    bail!("keychain: 仅支持 macOS，请改用 env: 或 cmd:");
                }
            }
            SecretRef::Cmd(c) => {
                #[cfg(target_os = "windows")]
                let mut cmd = {
                    let mut x = Command::new("cmd");
                    x.args(["/C", c]);
                    x
                };
                #[cfg(not(target_os = "windows"))]
                let mut cmd = {
                    let mut x = Command::new("sh");
                    x.args(["-c", c]);
                    x
                };
                run_capture(&mut cmd).context("cmd: 凭据命令执行失败")?
            }
            SecretRef::OAuth2 => unreachable!(),
        };
        let v = v.trim_end_matches(['\n', '\r']).to_string();
        if v.is_empty() {
            bail!("{} 解析结果为空", key);
        }
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).insert(key, v.clone());
        Ok(v)
    }
}

fn run_capture(cmd: &mut Command) -> Result<String> {
    let out = cmd.output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("{}", err.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// 解析 KEY=VALUE 格式，兼容 export 前缀、引号和注释
pub fn read_env_file(path: &Path) -> Result<HashMap<String, String>> {
    let text = std::fs::read_to_string(path)?;
    Ok(parse_env(&text))
}

pub fn parse_env(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
        let Some((k, v)) = line.split_once('=') else { continue };
        let k = k.trim();
        if k.is_empty() || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let v = v.trim();
        let v = if (v.starts_with('"') && v.ends_with('"') && v.len() >= 2) || (v.starts_with('\'') && v.ends_with('\'') && v.len() >= 2) {
            v[1..v.len() - 1].to_string()
        } else {
            // 去掉行尾注释
            match v.find(" #") {
                Some(i) => v[..i].trim().to_string(),
                None => v.to_string(),
            }
        };
        map.insert(k.to_string(), v);
    }
    map
}

/// 写入钥匙串（account add 用）
pub fn keychain_store(service: &str, account: &str, secret: &str) -> Result<()> {
    let st = Command::new("security")
        .args(["add-generic-password", "-U", "-s", service, "-a", account, "-w", secret])
        .status()?;
    if !st.success() {
        bail!("写入钥匙串失败");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_refs() {
        assert_eq!(SecretRef::parse("env:QQ").unwrap(), SecretRef::Env("QQ".into()));
        assert!(matches!(SecretRef::parse("op://a/b/c").unwrap(), SecretRef::Op(_)));
        assert_eq!(
            SecretRef::parse("keychain:mcode/g-95").unwrap(),
            SecretRef::Keychain { service: "mcode".into(), account: "g-95".into() }
        );
        assert!(SecretRef::parse("plain").is_err());
    }

    #[test]
    fn env_parsing() {
        let m = parse_env("# c\nexport A=1\nB=\"two words\"\nC='x'\nD=val # note\nbad line\n");
        assert_eq!(m["A"], "1");
        assert_eq!(m["B"], "two words");
        assert_eq!(m["C"], "x");
        assert_eq!(m["D"], "val");
        assert_eq!(m.len(), 4);
    }
}
