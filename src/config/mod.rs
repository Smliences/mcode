//! 配置文件读取与校验。路径：$MCODE_CONFIG 或 ~/.config/mcode/config.toml

pub mod edit;
pub mod import;

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Deserialize;

pub const DEFAULT_TEMPLATE: &str = r#"# mcode 配置文件
# 账号密码不写明文，写凭据引用：
#   env:VAR_NAME          从 env_file（默认 ~/.config/mcode/.env）或环境变量读取
#   op://Vault/Item/field 从 1Password CLI 读取
#   keychain:service/acct 从 macOS 钥匙串读取
#   cmd:任意命令          取命令的标准输出

env_file = "~/.config/mcode/.env"
fetch_per_folder = 15        # 每个文件夹拉最近 N 封
fetch_junk = 5               # 垃圾箱拉最近 N 封，0 表示不拉垃圾箱
timeout_secs = 30            # 单个账号的连接/拉取超时
code_max_age_mins = 15       # 取码时只认最近 N 分钟的邮件
max_concurrency = 16         # 全局同时连接数
per_host = 6                 # 同一服务器同时连接数
refresh_secs = 60            # TUI 自动刷新间隔，0 关闭
watch_timeout_secs = 300     # -w 默认最长等待
poll_secs = 3                # -w 轮询间隔
clipboard_clear_secs = 60    # 复制验证码后多少秒清空剪贴板，0 不清
notify = true                # -w 拿到码时发 macOS 通知
allow_write = false          # 允许标记已读/删除/移动等写操作（TUI 内按 W 也可临时开关）
cache = true                 # SQLite 本地缓存与 FTS5 搜索（~/.local/share/mcode/cache.db）
cache_max_per_account = 300  # 每个账号缓存最多保留 N 封
cache_days = 60              # 缓存自动清理超过 N 天的邮件
idle = true                  # 支持 IDLE 的邮箱（Gmail/QQ）启用实时推送
mouse = true                 # TUI 鼠标滚轮与点击支持（终端拖选复制时按住 Option/Shift）
append_sent = false          # SMTP 发信后通过 IMAP APPEND 写入已发送箱（自建邮局可开）
theme = "islands-light"      # TUI 主题：islands-light（Winc 浅色三浮岛）/ islands-dark / terminal（TUI 内按 K 实时切换）

[proxy]
enabled = false                      # 是否启用代理（国内直连 Gmail/Yahoo/Outlook 不通时改为 true）
default = "socks5://127.0.0.1:7890"  # 支持 socks5:// 和 http://

# [[account]]
# id = "g-95"
# email = "someone@gmail.com"
# password = "env:GMAIL_95_APP_PASSWORD"
# groups = ["gmail"]
"#;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    pub env_file: String,
    pub fetch_per_folder: u32,
    pub fetch_junk: u32,
    pub timeout_secs: u64,
    pub code_max_age_mins: i64,
    pub max_concurrency: usize,
    pub per_host: usize,
    pub refresh_secs: u64,
    pub watch_timeout_secs: u64,
    pub poll_secs: u64,
    pub clipboard_clear_secs: u64,
    pub notify: bool,
    pub allow_write: bool,
    pub cache: bool,
    pub cache_max_per_account: usize,
    pub cache_days: i64,
    pub idle: bool,
    pub mouse: bool,
    pub append_sent: bool,
    pub theme: String,
    pub proxy: ProxyCfg,
    #[serde(rename = "account")]
    pub accounts: Vec<AccountCfg>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            env_file: "~/.config/mcode/.env".into(),
            fetch_per_folder: 15,
            fetch_junk: 5,
            timeout_secs: 30,
            code_max_age_mins: 15,
            max_concurrency: 16,
            per_host: 6,
            refresh_secs: 60,
            watch_timeout_secs: 300,
            poll_secs: 3,
            clipboard_clear_secs: 60,
            notify: true,
            allow_write: false,
            cache: true,
            cache_max_per_account: 300,
            cache_days: 60,
            idle: true,
            mouse: true,
            append_sent: false,
            theme: "islands-light".into(),
            proxy: ProxyCfg::default(),
            accounts: vec![],
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ProxyCfg {
    pub enabled: bool,
    pub default: String,
}

impl Default for ProxyCfg {
    fn default() -> Self {
        ProxyCfg { enabled: false, default: "socks5://127.0.0.1:7890".into() }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct AccountCfg {
    pub id: String,
    pub email: String,
    pub provider: Option<String>,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub groups: Vec<String>,
    pub enabled: Option<bool>,
    pub login: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub tls: Option<String>,
    pub smtp_host: Option<String>,
    pub smtp_port: Option<u16>,
    pub smtp_tls: Option<String>,
    pub from_name: Option<String>,
    pub proxy: Option<String>,
    pub imap_id: Option<bool>,
    pub folders: Option<Vec<String>>,
    pub color: Option<String>,
    pub signature: Option<String>,
    pub append_sent: Option<bool>,
    pub auth: Option<String>,
    pub oauth_client_id: Option<String>,
    pub oauth_tenant: Option<String>,
}

pub fn expand_tilde(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(p)
}

pub fn config_path() -> PathBuf {
    if let Ok(p) = std::env::var("MCODE_CONFIG") {
        return expand_tilde(&p);
    }
    dirs::home_dir().unwrap_or_default().join(".config/mcode/config.toml")
}

pub fn data_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_default().join(".local/share/mcode")
}

pub fn state_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_default().join(".local/state/mcode")
}

/// 文件权限设为 600（Unix 生效，非 Unix 静默跳过）
#[cfg(unix)]
pub fn chmod600(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
pub fn chmod600(_path: &Path) {}

/// 权限比 600 宽时返回提示
#[cfg(unix)]
pub fn perm_warning(path: &Path) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let meta = std::fs::metadata(path).ok()?;
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        Some(format!("{} 权限为 {:o}，建议 chmod 600", path.display(), mode))
    } else {
        None
    }
}

#[cfg(not(unix))]
pub fn perm_warning(_path: &Path) -> Option<String> {
    None
}

/// 写出默认配置（不存在时）。返回是否新建。
pub fn ensure_exists(path: &Path) -> Result<bool> {
    if path.exists() {
        return Ok(false);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("创建目录 {}", dir.display()))?;
    }
    std::fs::write(path, DEFAULT_TEMPLATE).with_context(|| format!("写入 {}", path.display()))?;
    chmod600(path);
    Ok(true)
}

pub fn load(path: &Path) -> Result<Config> {
    let text = std::fs::read_to_string(path).with_context(|| format!("读取配置 {}", path.display()))?;
    parse(&text).with_context(|| format!("解析配置 {}", path.display()))
}

pub fn parse(text: &str) -> Result<Config> {
    let cfg: Config = toml::from_str(text)?;
    validate(&cfg)?;
    Ok(cfg)
}

pub fn validate(cfg: &Config) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for a in &cfg.accounts {
        if a.id.trim().is_empty() {
            bail!("有账号缺少 id（email = {}）", a.email);
        }
        if a.id.contains(',') || a.id.contains(' ') {
            bail!("账号 id 不能包含逗号或空格：{}", a.id);
        }
        if !seen.insert(a.id.clone()) {
            bail!("账号 id 重复：{}", a.id);
        }
        if !a.email.contains('@') {
            bail!("账号 {} 的 email 无效：{}", a.id, a.email);
        }
        let is_oauth = a.auth.as_deref().map(|s| s.eq_ignore_ascii_case("oauth2")).unwrap_or(false)
            || a.password.trim().eq_ignore_ascii_case("oauth2");
        if let Some(auth) = &a.auth {
            if !auth.eq_ignore_ascii_case("password") && !auth.eq_ignore_ascii_case("oauth2") {
                bail!("账号 {} 的 auth 只能是 password 或 oauth2", a.id);
            }
        }
        if !is_oauth {
            crate::secret::SecretRef::parse(&a.password).with_context(|| format!("账号 {} 的 password", a.id))?;
        }
        if let Some(t) = &a.tls {
            if crate::account::provider::Tls::parse(t).is_none() {
                bail!("账号 {} 的 tls 只能是 implicit / starttls / none", a.id);
            }
        }
        if let Some(t) = &a.smtp_tls {
            if crate::account::provider::Tls::parse(t).is_none() {
                bail!("账号 {} 的 smtp_tls 只能是 implicit / starttls / none", a.id);
            }
        }
    }
    if cfg.max_concurrency == 0 || cfg.per_host == 0 {
        bail!("max_concurrency 和 per_host 必须大于 0");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_parses() {
        let c = parse(DEFAULT_TEMPLATE).unwrap();
        assert!(c.accounts.is_empty());
        assert_eq!(c.poll_secs, 3);
    }

    #[test]
    fn rejects_duplicate() {
        let t = r#"
[[account]]
id = "a"
email = "a@qq.com"
password = "env:A"
[[account]]
id = "a"
email = "b@qq.com"
password = "env:B"
"#;
        assert!(parse(t).is_err());
    }

    #[test]
    fn rejects_plain_password() {
        let t = r#"
[[account]]
id = "a"
email = "a@qq.com"
password = "hunter2"
"#;
        assert!(parse(t).is_err());
    }
}
