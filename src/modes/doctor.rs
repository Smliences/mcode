//! `mcode doctor` 与 `mcode config path|edit|check`

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::net::TcpStream;

use crate::account::{Account, Proxy};
use crate::cli::ConfigCmd;
use crate::config::{self, Config};
use crate::engine::Engine;
use crate::secret::Resolver;

pub fn run_config(cmd: ConfigCmd, cfg_path: &Path) -> Result<i32> {
    match cmd {
        ConfigCmd::Path => {
            println!("{}", cfg_path.display());
            Ok(0)
        }
        ConfigCmd::Edit => {
            config::ensure_exists(cfg_path)?;
            super::account::open_editor(cfg_path, None)?;
            config::load(cfg_path)?;
            println!("配置校验通过");
            Ok(0)
        }
        ConfigCmd::Check => {
            let cfg = config::load(cfg_path)?;
            let accts = crate::account::load_all(&cfg)?;
            if let Some(w) = config::perm_warning(cfg_path) {
                eprintln!("⚠ {w}");
            }
            let enabled = accts.iter().filter(|a| a.enabled).count();
            println!("配置正常：共 {} 个账号（{} 个启用），路径 {}", accts.len(), enabled, cfg_path.display());
            Ok(0)
        }
    }
}

pub async fn run_doctor(cfg_path: &Path, timeout: Duration, proxy_cli: Option<&str>, no_proxy: bool) -> Result<i32> {
    let mut problems = 0usize;

    // 1. 配置文件
    println!("1. 配置文件");
    if !cfg_path.exists() {
        println!("  \x1b[31m✗\x1b[0m 不存在：{}", cfg_path.display());
        println!("    运行 mcode account import aerc 或 mcode account add 初始化");
        return Ok(3);
    }
    let mut cfg: Config = match config::load(cfg_path) {
        Ok(c) => {
            println!("  \x1b[32m✓\x1b[0m {}（格式有效）", cfg_path.display());
            c
        }
        Err(e) => {
            println!("  \x1b[31m✗\x1b[0m 配置解析失败：{e:#}");
            return Ok(3);
        }
    };
    if no_proxy {
        cfg.proxy.enabled = false;
        for a in &mut cfg.accounts {
            a.proxy = Some("none".into());
        }
    } else if let Some(p) = proxy_cli {
        cfg.proxy.enabled = true;
        if p != "default" && !p.is_empty() {
            cfg.proxy.default = p.to_string();
        }
    }
    if let Some(w) = config::perm_warning(cfg_path) {
        println!("  \x1b[33m!\x1b[0m {w}");
        problems += 1;
    }

    // 2. env_file
    println!("\n2. 凭据文件");
    let env_path = config::expand_tilde(&cfg.env_file);
    if env_path.exists() {
        println!("  \x1b[32m✓\x1b[0m {}", env_path.display());
        if let Some(w) = config::perm_warning(&env_path) {
            println!("  \x1b[33m!\x1b[0m {w}");
            problems += 1;
        }
    } else {
        println!("  \x1b[33m!\x1b[0m {} 不存在（若使用钥匙串/1Password 可忽略）", env_path.display());
    }

    // 3. 代理端口连通性
    println!("\n3. 代理设置");
    if !cfg.proxy.enabled {
        println!("  - 代理未启用（直连模式；如需代理请在 [proxy] 设 enabled = true 或传 --proxy）");
    } else if cfg.proxy.default.is_empty() {
        println!("  \x1b[33m!\x1b[0m proxy.enabled = true 但 default 为空");
        problems += 1;
    } else {
        match Proxy::parse(&cfg.proxy.default) {
            Ok(p) => {
                let ok = tokio::time::timeout(Duration::from_secs(2), TcpStream::connect((p.host.as_str(), p.port))).await;
                match ok {
                    Ok(Ok(_)) => println!("  \x1b[32m✓\x1b[0m {} 可达", p.display()),
                    _ => {
                        println!("  \x1b[31m✗\x1b[0m {} 连不上（代理客户端开着吗？）", p.display());
                        problems += 1;
                    }
                }
            }
            Err(e) => {
                println!("  \x1b[31m✗\x1b[0m 代理格式错误：{e}");
                problems += 1;
            }
        }
    }

    // 4. 账号凭据与 IMAP 登录
    println!("\n4. 账号登录测试");
    let accounts: Vec<Account> = crate::account::load_all(&cfg)?;
    if accounts.is_empty() {
        println!("  \x1b[33m!\x1b[0m 还没有配置账号");
        return Ok(1);
    }

    let resolver = Arc::new(Resolver::new(env_path));
    for a in &accounts {
        if !a.enabled {
            println!("  - {:<12} {:<26} （已停用）", a.id, a.email);
            continue;
        }
        if a.auth == crate::account::AuthMode::OAuth2 {
            if let Err(e) = crate::oauth::load_token(&a.id) {
                println!("  \x1b[31m✗\x1b[0m {:<12} OAuth2 未授权：{}", a.id, e);
                problems += 1;
            }
        } else if let Err(e) = resolver.resolve(&a.password) {
            println!("  \x1b[31m✗\x1b[0m {:<12} 凭据无法解析：{}", a.id, e);
            problems += 1;
        }
    }

    let enabled: Vec<Account> = accounts.into_iter().filter(|a| a.enabled).collect();
    let engine = Arc::new(Engine::new(cfg.max_concurrency, cfg.per_host, resolver));
    let outcomes = engine.test_accounts(&enabled, timeout).await;
    for o in &outcomes {
        match &o.result {
            Ok(n) => println!(
                "  \x1b[32m✓\x1b[0m {:<12} {:<26} INBOX {:>5} 封  ({}ms)",
                o.account,
                o.email,
                n,
                o.elapsed.as_millis()
            ),
            Err(e) => {
                problems += 1;
                println!(
                    "  \x1b[31m✗\x1b[0m {:<12} {:<26} {}  ({}ms)",
                    o.account,
                    o.email,
                    e.short,
                    o.elapsed.as_millis()
                );
            }
        }
    }

    println!();
    if problems == 0 {
        println!("\x1b[32m全部检查通过。\x1b[0m");
        Ok(0)
    } else {
        println!("\x1b[33m发现 {problems} 项问题。\x1b[0m");
        Ok(1)
    }
}
