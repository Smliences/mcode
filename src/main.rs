//! mcode 入口

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;

use mcode::account;
use mcode::cli::{Cli, Cmd};
use mcode::config;
use mcode::engine::Engine;
use mcode::modes::{self, code::PickKind};
use mcode::secret::Resolver;
use mcode::ui;

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    init_logging(cli.verbose);

    let code = match run(cli).await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("\x1b[31m错误:\x1b[0m {e:#}");
            1
        }
    };
    std::process::exit(code);
}

async fn run(cli: Cli) -> Result<i32> {
    let cfg_path = config::config_path();

    // 不依赖已加载配置的命令
    if let Some(Cmd::Config(c)) = cli.cmd {
        return modes::doctor::run_config(c, &cfg_path);
    }
    if let Some(Cmd::Doctor) = cli.cmd {
        let timeout = cli.timeout.unwrap_or(Duration::from_secs(30));
        return modes::doctor::run_doctor(&cfg_path, timeout, cli.proxy.as_deref(), cli.no_proxy).await;
    }
    if let Some(Cmd::Completions { shell }) = cli.cmd {
        print_completions(&shell)?;
        return Ok(0);
    }

    // 确保配置文件存在
    if config::ensure_exists(&cfg_path)? {
        eprintln!("已创建默认配置：{}", cfg_path.display());
    }
    if let Some(w) = config::perm_warning(&cfg_path) {
        eprintln!("⚠ {w}");
    }

    let mut cfg = config::load(&cfg_path)?;
    apply_proxy_cli(&mut cfg, cli.proxy.as_deref(), cli.no_proxy);
    if let Some(Cmd::Cache(cc)) = cli.cmd {
        return modes::cache::run_cache(cc, &cfg);
    }
    if let Some(Cmd::Contacts { query, limit }) = cli.cmd {
        return modes::cache::run_contacts(query.as_deref(), limit, cli.json);
    }

    let all_accounts = account::load_all(&cfg)?;
    let conn_timeout = cli.timeout.unwrap_or(Duration::from_secs(cfg.timeout_secs));
    let sel = cli.sel.selector();

    if let Some(Cmd::Account(ac)) = cli.cmd {
        return modes::account::run(ac, &cfg_path, &cfg, &all_accounts, &sel, conn_timeout, cli.json).await;
    }
    if let Some(Cmd::Alias { id, tag }) = cli.cmd {
        return modes::code::run_alias(&all_accounts, &id, tag, cli.json);
    }

    let selected = sel.apply(&all_accounts)?;
    if selected.is_empty() {
        eprintln!("还没有启用的账号。你可以先运行：");
        eprintln!("  mcode account import aerc   # 从 aerc 导入现有邮箱");
        eprintln!("  mcode account add           # 添加新账号");
        return Ok(3);
    }

    let resolver = Arc::new(Resolver::new(config::expand_tilde(&cfg.env_file)));
    let cache = if cfg.cache {
        match mcode::store::CacheDb::open_default() {
            Ok(db) => Some(Arc::new(db)),
            Err(e) => {
                tracing::warn!("打开本地缓存失败，降级为纯内存模式：{e}");
                None
            }
        }
    } else {
        None
    };
    let engine = Arc::new(Engine::with_cache(cfg.max_concurrency, cfg.per_host, Arc::clone(&resolver), cache));

    if let Some(Cmd::List { query }) = cli.cmd {
        return modes::list::run(&cfg, &selected, &engine, &cli.filter, &query, cli.num, conn_timeout, cli.json).await;
    }
    if let Some(Cmd::Send { rcpt, cc, bcc, title, body, attach, yes }) = cli.cmd {
        return modes::send::run(&selected, &engine, &cli.filter, rcpt, cc, bcc, title, body, attach, yes, conn_timeout, cli.json).await;
    }
    if let Some(Cmd::Attach { uid, folder, out }) = cli.cmd {
        return modes::cache::run_attach(&selected, &engine, uid, &folder, out, conn_timeout).await;
    }
    if let Some(Cmd::Code) = cli.cmd {
        let watch_timeout = cli.timeout.unwrap_or(Duration::from_secs(cfg.watch_timeout_secs));
        return modes::code::run_script_code(&cfg, &selected, &engine, &cli.filter, cli.num, watch_timeout, cli.json).await;
    }

    if cli.watch {
        let watch_timeout = cli.timeout.unwrap_or(Duration::from_secs(cfg.watch_timeout_secs));
        return modes::watch::run(&cfg, &selected, &engine, &cli.filter, cli.num, watch_timeout, cli.keep, cli.any, cli.json, false).await;
    }
    if cli.code {
        return modes::code::run_pick(PickKind::Code, &cfg, &selected, &engine, &cli.filter, cli.num, conn_timeout, cli.json, false).await;
    }
    if cli.link {
        return modes::code::run_pick(PickKind::Link { open: cli.open }, &cfg, &selected, &engine, &cli.filter, cli.num, conn_timeout, cli.json, false).await;
    }

    ui::run(cfg, selected, engine, cli.filter, cli.num, conn_timeout).await
}

fn apply_proxy_cli(cfg: &mut config::Config, proxy: Option<&str>, no_proxy: bool) {
    if no_proxy {
        cfg.proxy.enabled = false;
        for a in &mut cfg.accounts {
            a.proxy = Some("none".into());
        }
    } else if let Some(p) = proxy {
        cfg.proxy.enabled = true;
        if p != "default" && !p.is_empty() {
            cfg.proxy.default = p.to_string();
        }
    }
}

fn init_logging(verbose: bool) {
    if !verbose && std::env::var("MCODE_LOG").is_err() {
        return;
    }
    let dir = config::state_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("mcode.log");
    if let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        config::chmod600(&path);
        let filter = std::env::var("MCODE_LOG").unwrap_or_else(|_| "mcode=debug".into());
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(file)
            .with_ansi(false)
            .try_init();
    }
}

fn print_completions(shell: &str) -> Result<()> {
    match shell.to_ascii_lowercase().as_str() {
        "zsh" => print!(
            r#"#compdef mcode
_mcode() {{
  local -a cmds
  cmds=(
    'list:非交互列出邮件'
    'send:发送邮件'
    'code:脚本取验证码'
    'alias:生成 +tag 别名并复制'
    'account:账号管理 (list/add/test/edit/rm/enable/disable/import/providers)'
    'doctor:检查配置、凭据、代理和登录'
    'config:配置文件 (path/edit/check)'
  )
  _arguments \
    '-a[选择账号]:account:' \
    '-g[选择分组]:group:' \
    '-x[排除账号]:account:' \
    '-c[取最新验证码]' \
    '-l[取最新验证链接]' \
    '-w[等待新验证码]' \
    '--from[按发件人过滤]:from:' \
    '--to[按收件人过滤]:to:' \
    '--subject[按主题过滤]:subject:' \
    '--json[输出 JSON]' \
    '1: :->cmds'
  case $state in
    cmds) _describe 'command' cmds ;;
  esac
}}
_mcode "$@"
"#
        ),
        "fish" => print!(
            r#"complete -c mcode -f
complete -c mcode -s c -l code -d '取最新验证码并复制'
complete -c mcode -s l -l link -d '取最新验证链接并复制'
complete -c mcode -s w -l watch -d '等待新验证码'
complete -c mcode -s a -l account -d '选择账号'
complete -c mcode -s g -l group -d '选择分组'
complete -c mcode -n '__fish_use_subcommand' -a list -d '非交互列出邮件'
complete -c mcode -n '__fish_use_subcommand' -a send -d '发送邮件'
complete -c mcode -n '__fish_use_subcommand' -a code -d '脚本取码'
complete -c mcode -n '__fish_use_subcommand' -a alias -d '生成 +tag 别名'
complete -c mcode -n '__fish_use_subcommand' -a account -d '账号管理'
complete -c mcode -n '__fish_use_subcommand' -a doctor -d '诊断检查'
complete -c mcode -n '__fish_use_subcommand' -a config -d '配置文件'
"#
        ),
        other => anyhow::bail!("不支持的 shell：{other}（支持 zsh / fish）"),
    }
    Ok(())
}
