//! 账号管理子命令：list / add / test / edit / rm / enable / disable / import / providers

use std::io::{self, Write};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};

use crate::account::{provider, Account, Selector};
use crate::cli::AccountCmd;
use crate::config::{edit, import, AccountCfg, Config};
use crate::engine::Engine;
use crate::imap::conn::friendly;
use crate::imap::sync::test_login;
use crate::secret::{keychain_store, Resolver, SecretRef};

pub async fn run(
    cmd: AccountCmd,
    cfg_path: &Path,
    cfg: &Config,
    accounts: &[Account],
    sel: &Selector,
    timeout: Duration,
    json: bool,
) -> Result<i32> {
    match cmd {
        AccountCmd::List => {
            if json {
                let rows: Vec<serde_json::Value> = accounts
                    .iter()
                    .map(|a| {
                        serde_json::json!({
                            "id": a.id,
                            "email": a.email,
                            "provider": a.provider_name(),
                            "host": format!("{}:{}", a.host, a.port),
                            "proxy": a.proxy.as_ref().map(|p| p.display()),
                            "groups": a.groups,
                            "enabled": a.enabled,
                            "password": a.password.describe(),
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else if accounts.is_empty() {
                println!("还没有账号。你可以运行：");
                println!("  mcode account import aerc   # 从 aerc 一键导入");
                println!("  mcode account add           # 交互式添加账号");
            } else {
                println!(
                    "{:<12} {:<28} {:<10} {:<16} {:<8} {}",
                    "ID", "邮箱", "服务商", "分组", "状态", "凭据"
                );
                println!("{}", "-".repeat(90));
                for a in accounts {
                    let st = if a.enabled { "启用" } else { "停用" };
                    let groups = if a.groups.is_empty() { "-".to_string() } else { a.groups.join(",") };
                    println!(
                        "{:<12} {:<28} {:<10} {:<16} {:<8} {}",
                        a.id,
                        a.email,
                        a.provider_name(),
                        groups,
                        st,
                        a.password.describe()
                    );
                }
            }
            Ok(0)
        }
        AccountCmd::Auth { id } => {
            let acct = accounts
                .iter()
                .find(|a| a.id == id)
                .ok_or_else(|| anyhow!("找不到账号 {id}"))?;
            let path = crate::oauth::authorize_device_flow(acct, timeout).await?;
            println!("✓ 账号 {id} OAuth2 授权完成，令牌已保存到 {}（权限 600）", path.display());
            println!("  请确保 config.toml 中该账号已配置 auth = \"oauth2\"，然后运行 mcode doctor 验证。");
            Ok(0)
        }
        AccountCmd::Providers => {
            println!("{:<10} {:<28} {:<8} {:<8} {}", "预设名", "IMAP", "代理", "IMAP ID", "域名");
            println!("{}", "-".repeat(88));
            for p in provider::PROVIDERS {
                println!(
                    "{:<10} {:<28} {:<8} {:<8} {}",
                    p.name,
                    format!("{}:{}", p.host, p.port),
                    if p.proxy { "默认" } else { "直连" },
                    if p.imap_id { "发送" } else { "-" },
                    p.domains.join(", ")
                );
            }
            Ok(0)
        }
        AccountCmd::Test => {
            let selected = sel.apply(accounts)?;
            if selected.is_empty() {
                bail!("没有匹配到任何启用的账号");
            }
            let resolver = Arc::new(Resolver::new(crate::config::expand_tilde(&cfg.env_file)));
            let engine = Arc::new(Engine::new(cfg.max_concurrency, cfg.per_host, resolver));
            let outcomes = engine.test_accounts(&selected, timeout).await;
            let mut failed = 0usize;
            if json {
                let rows: Vec<_> = outcomes
                    .iter()
                    .map(|o| match &o.result {
                        Ok(n) => serde_json::json!({
                            "id": o.account, "email": o.email, "ok": true, "inbox_count": n, "ms": o.elapsed.as_millis()
                        }),
                        Err(e) => serde_json::json!({
                            "id": o.account, "email": o.email, "ok": false, "error": e.short, "detail": e.detail, "ms": o.elapsed.as_millis()
                        }),
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&rows)?);
                failed = outcomes.iter().filter(|o| o.result.is_err()).count();
            } else {
                for o in &outcomes {
                    match &o.result {
                        Ok(n) => {
                            let via = o.proxy.as_deref().map(|p| format!(" via {p}")).unwrap_or_default();
                            println!(
                                "  \x1b[32m✓\x1b[0m {:<12} {:<26} INBOX {:>5} 封  {:>4}ms{}",
                                o.account,
                                o.email,
                                n,
                                o.elapsed.as_millis(),
                                via
                            );
                        }
                        Err(e) => {
                            failed += 1;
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
                let ok = outcomes.len() - failed;
                println!("\n共 {} 个账号：{} 成功，{} 失败", outcomes.len(), ok, failed);
            }
            if failed == outcomes.len() {
                Ok(2)
            } else if failed > 0 {
                Ok(1)
            } else {
                Ok(0)
            }
        }
        AccountCmd::Add { email, id, password, group, provider: prov_arg, host, port, no_test } => {
            add_account(cfg_path, cfg, accounts, email, id, password, group, prov_arg, host, port, no_test, timeout).await
        }
        AccountCmd::Edit { id } => {
            let text = std::fs::read_to_string(cfg_path)?;
            let line = edit::account_line(&text, &id).ok_or_else(|| anyhow!("配置里没有账号 {id}"))?;
            open_editor(cfg_path, Some(line))?;
            // 编辑后校验一次
            crate::config::load(cfg_path).context("编辑后配置校验失败")?;
            println!("配置校验通过");
            Ok(0)
        }
        AccountCmd::Rm { id } => {
            let mut doc = edit::load_doc(cfg_path)?;
            edit::remove_account(&mut doc, &id)?;
            edit::save_doc(cfg_path, &doc)?;
            println!("已删除账号 {id}");
            Ok(0)
        }
        AccountCmd::Enable { id } => {
            let mut doc = edit::load_doc(cfg_path)?;
            edit::set_enabled(&mut doc, &id, true)?;
            edit::save_doc(cfg_path, &doc)?;
            println!("已启用账号 {id}");
            Ok(0)
        }
        AccountCmd::Disable { id } => {
            let mut doc = edit::load_doc(cfg_path)?;
            edit::set_enabled(&mut doc, &id, false)?;
            edit::save_doc(cfg_path, &doc)?;
            println!("已停用账号 {id}");
            Ok(0)
        }
        AccountCmd::Import { source, path } => {
            if !source.eq_ignore_ascii_case("aerc") {
                bail!("v0.1 仅支持从 aerc 导入：mcode account import aerc");
            }
            let src_path = match path {
                Some(p) => crate::config::expand_tilde(&p),
                None => import::find_aerc().ok_or_else(|| anyhow!("找不到 aerc accounts.conf，请显式传入路径"))?,
            };
            let resolver = Resolver::new(crate::config::expand_tilde(&cfg.env_file));
            let env_map = resolver.env_map();
            let existing: Vec<String> = accounts.iter().map(|a| a.email.clone()).collect();
            let imported = import::from_aerc(&src_path, &env_map, &existing)?;
            if imported.is_empty() {
                println!("没有发现新账号（来自 {}）", src_path.display());
                return Ok(0);
            }
            let mut doc = edit::load_doc(cfg_path)?;
            let mut added = 0usize;
            for mut item in imported {
                // 处理 id 冲突
                let base_id = item.cfg.id.clone();
                let mut suffix = 2;
                while accounts.iter().any(|a| a.id == item.cfg.id) {
                    item.cfg.id = format!("{base_id}-{suffix}");
                    suffix += 1;
                }
                if let Some(secret) = &item.keychain_secret {
                    keychain_store("mcode", &item.cfg.id, secret)?;
                }
                edit::add_account(&mut doc, &item.cfg)?;
                println!("  + {:<12} {:<26} ({})", item.cfg.id, item.cfg.email, item.note);
                added += 1;
            }
            edit::save_doc(cfg_path, &doc)?;
            println!("\n已导入 {added} 个账号到 {}", cfg_path.display());
            Ok(0)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn add_account(
    cfg_path: &Path,
    cfg: &Config,
    existing: &[Account],
    email: Option<String>,
    id: Option<String>,
    password: Option<String>,
    mut groups: Vec<String>,
    prov_arg: Option<String>,
    mut host: Option<String>,
    mut port: Option<u16>,
    no_test: bool,
    timeout: Duration,
) -> Result<i32> {
    let interactive = email.is_none();
    let email = match email {
        Some(e) => e,
        None => prompt("邮箱地址: ")?,
    };
    if !email.contains('@') {
        bail!("邮箱地址无效：{email}");
    }

    let prov = match &prov_arg {
        Some(p) => Some(provider::by_name(p).ok_or_else(|| anyhow!("未知服务商预设：{p}"))?),
        None => provider::by_email(&email),
    };

    if interactive {
        if let Some(p) = prov {
            println!("已识别服务商：{} ({}:{})", p.name, p.host, p.port);
            println!("凭据说明：{}", p.credential_hint);
        } else {
            println!("未识别的服务商，请填写 IMAP 服务器");
            if host.is_none() {
                host = Some(prompt("IMAP host: ")?);
            }
            if port.is_none() {
                let p_str = prompt("IMAP 端口 [993]: ")?;
                if !p_str.is_empty() {
                    port = Some(p_str.parse().context("端口无效")?);
                }
            }
        }
    }

    let default_id = suggest_id(&email, prov, existing);
    let id = match id {
        Some(x) => x,
        None if interactive => {
            let s = prompt(&format!("账号 ID [{default_id}]: "))?;
            if s.is_empty() { default_id } else { s }
        }
        None => default_id,
    };

    if groups.is_empty() {
        let def_g = import::default_groups(prov);
        if interactive {
            let def_s = def_g.join(",");
            let s = prompt(&format!("分组（逗号分隔）[{def_s}]: "))?;
            let chosen = if s.is_empty() { def_s } else { s };
            groups = chosen.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect();
        } else {
            groups = def_g;
        }
    }

    let password_ref = match password {
        Some(p) => p,
        None => {
            println!("凭据来源：");
            println!("  1) 存入 macOS 钥匙串（keychain:mcode/{id}）");
            println!("  2) 已有环境变量（env:VAR_NAME，读自 {}）", cfg.env_file);
            println!("  3) 1Password（op://...）或命令（cmd:...）");
            let choice = prompt("选择 [1]: ")?;
            match choice.as_str() {
                "" | "1" => {
                    let secret = prompt("输入授权码/应用专用密码: ")?;
                    if secret.is_empty() {
                        bail!("密码不能为空");
                    }
                    keychain_store("mcode", &id, &secret)?;
                    format!("keychain:mcode/{id}")
                }
                "2" => {
                    let var = prompt("环境变量名（如 QQ_MAIL_AUTH_CODE）: ")?;
                    format!("env:{}", var.trim_start_matches("env:"))
                }
                "3" => prompt("输入 op://... 或 cmd:... : ")?,
                _ => bail!("无效选项"),
            }
        }
    };
    SecretRef::parse(&password_ref)?;

    let acct_cfg = AccountCfg {
        id: id.clone(),
        email: email.clone(),
        provider: prov_arg,
        password: password_ref,
        groups,
        host,
        port,
        ..Default::default()
    };

    let acct = Account::from_cfg(&acct_cfg, cfg)?;
    if !no_test {
        print!("正在测试登录 {} ({}:{}) ... ", acct.email, acct.host, acct.port);
        let _ = io::stdout().flush();
        let resolver = Resolver::new(crate::config::expand_tilde(&cfg.env_file));
        let pw = resolver.resolve(&acct.password)?;
        match test_login(&acct, &pw, timeout).await {
            Ok(n) => println!("\x1b[32m成功\x1b[0m（INBOX {n} 封）"),
            Err(e) => {
                let fe = friendly(&acct, &e);
                println!("\x1b[31m失败\x1b[0m：{}", fe.short);
                if interactive {
                    let cont = prompt("登录测试未通过，仍然写入配置吗？[y/N]: ")?;
                    if !cont.eq_ignore_ascii_case("y") {
                        return Ok(1);
                    }
                } else {
                    bail!("登录测试失败：{}（加 --no-test 可跳过测试）", fe.short);
                }
            }
        }
    }

    let mut doc = edit::load_doc(cfg_path)?;
    edit::add_account(&mut doc, &acct_cfg)?;
    edit::save_doc(cfg_path, &doc)?;
    println!("已添加账号 {id} 到 {}", cfg_path.display());
    Ok(0)
}

fn suggest_id(email: &str, prov: Option<&provider::Provider>, existing: &[Account]) -> String {
    let local = email.split('@').next().unwrap_or("acct").to_ascii_lowercase();
    let base = match prov.map(|p| p.name) {
        Some("gmail") => {
            let short: String = local.chars().take(10).collect();
            format!("g-{short}")
        }
        Some(p) if !existing.iter().any(|a| a.id == p) => p.to_string(),
        _ => local.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(12).collect(),
    };
    let mut cand = base.clone();
    let mut n = 2;
    while existing.iter().any(|a| a.id == cand) {
        cand = format!("{base}-{n}");
        n += 1;
    }
    cand
}

fn prompt(msg: &str) -> Result<String> {
    print!("{msg}");
    io::stdout().flush()?;
    let mut s = String::new();
    io::stdin().read_line(&mut s)?;
    Ok(s.trim().to_string())
}

pub fn open_editor(path: &Path, line: Option<usize>) -> Result<()> {
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vi".into());
    let mut cmd = Command::new(&editor);
    if let Some(l) = line {
        // vi / vim / nvim / hx / nano 都支持 +行号 或 path:行号
        if editor.ends_with("hx") || editor.ends_with("helix") {
            cmd.arg(format!("{}:{l}", path.display()));
        } else {
            cmd.arg(format!("+{l}")).arg(path);
        }
    } else {
        cmd.arg(path);
    }
    let st = cmd.status().with_context(|| format!("无法启动编辑器 {editor}"))?;
    if !st.success() {
        bail!("编辑器异常退出");
    }
    Ok(())
}
