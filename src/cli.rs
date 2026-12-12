//! 命令行定义

use clap::{Args, Parser, Subcommand};

use crate::account::Selector;

#[derive(Parser, Debug)]
#[command(name = "mcode", version, about = "多邮箱并发看信与验证码提取", disable_help_subcommand = true)]
pub struct Cli {
    #[command(flatten)]
    pub sel: SelArgs,

    /// 取最新的验证码，复制后退出
    #[arg(short = 'c', long = "code", conflicts_with_all = ["link", "watch"])]
    pub code: bool,

    /// 取最新的验证链接，复制后退出
    #[arg(short = 'l', long = "link", conflicts_with = "watch")]
    pub link: bool,

    /// 等新的验证码/验证链接
    #[arg(short = 'w', long = "watch")]
    pub watch: bool,

    #[command(flatten)]
    pub filter: FilterArgs,

    /// -l 时直接用浏览器打开链接
    #[arg(long)]
    pub open: bool,

    /// -w 时连续监听，不在拿到第一个码后退出
    #[arg(long)]
    pub keep: bool,

    /// -w 时监听任意新邮件（不限于验证码/验证链接）
    #[arg(long)]
    pub any: bool,

    /// 输出 JSON
    #[arg(long, global = true)]
    pub json: bool,

    /// 覆盖每个文件夹拉取数量
    #[arg(short = 'n', long = "num", global = true)]
    pub num: Option<u32>,

    /// 超时，如 30s / 5m（-w 为最长等待时间，其它为单账号连接超时）
    #[arg(long, global = true, value_parser = parse_duration)]
    pub timeout: Option<std::time::Duration>,

    /// 临时启用代理（不带值使用配置里的默认代理，或传 socks5://127.0.0.1:7890）
    #[arg(long, global = true, num_args = 0..=1, default_missing_value = "default", conflicts_with = "no_proxy")]
    pub proxy: Option<String>,

    /// 临时禁用代理（全部账号强制直连）
    #[arg(long = "no-proxy", global = true)]
    pub no_proxy: bool,

    /// 调试日志写到 ~/.local/state/mcode/mcode.log
    #[arg(short = 'v', long, global = true)]
    pub verbose: bool,

    #[command(subcommand)]
    pub cmd: Option<Cmd>,
}

#[derive(Args, Debug, Default, Clone)]
pub struct SelArgs {
    /// 选择账号：id 或邮箱，逗号分隔、可重复、支持 * 通配
    #[arg(short = 'a', long = "account", global = true)]
    pub accounts: Vec<String>,
    /// 选择分组
    #[arg(short = 'g', long = "group", global = true)]
    pub groups: Vec<String>,
    /// 排除账号
    #[arg(short = 'x', long = "exclude", global = true)]
    pub exclude: Vec<String>,
}

impl SelArgs {
    pub fn selector(&self) -> Selector {
        Selector { ids: self.accounts.clone(), groups: self.groups.clone(), exclude: self.exclude.clone(), include_disabled: false }
    }
}

#[derive(Args, Debug, Default, Clone)]
pub struct FilterArgs {
    /// 按发件人过滤（地址或名字包含）
    #[arg(long, global = true)]
    pub from: Option<String>,
    /// 按收件地址过滤（含 + 时精确匹配别名）
    #[arg(long, global = true)]
    pub to: Option<String>,
    /// 按主题包含过滤
    #[arg(long, global = true)]
    pub subject: Option<String>,
    /// 只看最近 N 分钟（取码默认用配置里的 code_max_age_mins）
    #[arg(long, global = true)]
    pub since: Option<i64>,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// 非交互列出邮件
    List {
        /// 搜索条件，如 from:github has:code is:spam
        query: Vec<String>,
    },
    /// 发送邮件（支持 --to / --subject / --body / 管道输入 / $EDITOR 交互撰写）
    Send {
        /// 额外收件人地址（可重复或逗号分隔，也可用 --to）
        #[arg(long = "rcpt")]
        rcpt: Vec<String>,
        /// 抄送地址
        #[arg(long)]
        cc: Vec<String>,
        /// 密送地址
        #[arg(long)]
        bcc: Vec<String>,
        /// 邮件主题（也可用 --subject）
        #[arg(short = 's', long = "title")]
        title: Option<String>,
        /// 邮件正文（不传且无管道输入则打开 $EDITOR）
        #[arg(short = 'b', long)]
        body: Option<String>,
        /// 附件路径（可重复）
        #[arg(long)]
        attach: Vec<String>,
        /// 跳过发送前确认
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// 脚本用：等一个验证码并只输出码本身
    Code,
    /// 生成 +tag 别名地址并复制
    Alias {
        /// 账号 id
        id: String,
        /// 后缀，不写则随机
        tag: Option<String>,
    },
    /// 附件按需下载保存
    Attach {
        /// 邮件 UID
        uid: u32,
        /// 所在文件夹（默认 INBOX）
        #[arg(long, default_value = "INBOX")]
        folder: String,
        /// 输出目录（默认 ~/Downloads）
        #[arg(short = 'o', long)]
        out: Option<String>,
    },
    /// 本地 SQLite 缓存管理
    #[command(subcommand)]
    Cache(CacheCmd),
    /// 从本地缓存查询常用联系人地址
    Contacts {
        /// 过滤关键词（邮箱或姓名）
        query: Option<String>,
        /// 最多显示条数
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
    /// 账号管理
    #[command(subcommand)]
    Account(AccountCmd),
    /// 检查配置、凭据、代理和登录
    Doctor,
    /// 配置文件
    #[command(subcommand)]
    Config(ConfigCmd),
    /// 生成 shell 补全脚本
    Completions {
        /// zsh / bash / fish
        shell: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum AccountCmd {
    /// 列出账号
    #[command(alias = "ls")]
    List,
    /// 添加账号（不带参数为交互式）
    Add {
        email: Option<String>,
        /// 账号 id，不写则自动生成
        #[arg(long)]
        id: Option<String>,
        /// 凭据引用：env:VAR / op://... / keychain:svc/acct / cmd:...
        #[arg(long)]
        password: Option<String>,
        /// 分组，可重复
        #[arg(long = "to-group")]
        group: Vec<String>,
        /// 服务商预设名
        #[arg(long)]
        provider: Option<String>,
        /// 自定义 IMAP 服务器
        #[arg(long)]
        host: Option<String>,
        #[arg(long)]
        port: Option<u16>,
        /// 不测试登录直接写入
        #[arg(long)]
        no_test: bool,
    },
    /// 测试登录
    Test,
    /// 用 $EDITOR 编辑某个账号
    Edit { id: String },
    /// 删除账号
    #[command(alias = "remove")]
    Rm { id: String },
    /// 启用账号
    Enable { id: String },
    /// 停用账号
    Disable { id: String },
    /// 导入账号（目前支持 aerc）
    Import {
        /// 来源：aerc
        source: String,
        /// 来源文件路径，不写则自动查找
        path: Option<String>,
    },
    /// 为 OAuth2 账号执行交互式授权（Outlook / Office 365 设备码登录）
    Auth {
        /// 账号 id
        id: String,
    },
    /// 列出支持的服务商预设
    Providers,
}

#[derive(Subcommand, Debug)]
pub enum CacheCmd {
    /// 查看缓存统计
    Stats,
    /// 清理过期和超额缓存
    Prune,
    /// 清空全部邮件缓存
    Clear,
}

#[derive(Subcommand, Debug)]
pub enum ConfigCmd {
    /// 显示配置文件路径
    Path,
    /// 用 $EDITOR 打开配置
    Edit,
    /// 校验配置
    Check,
}

pub fn parse_duration(s: &str) -> Result<std::time::Duration, String> {
    let s = s.trim();
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: u64 = num.parse().map_err(|_| format!("无效时长：{s}"))?;
    let secs = match unit {
        "" | "s" => n,
        "m" => n * 60,
        "h" => n * 3600,
        _ => return Err(format!("无效时长单位：{s}（用 s / m / h）")),
    };
    Ok(std::time::Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("90").unwrap().as_secs(), 90);
        assert_eq!(parse_duration("5m").unwrap().as_secs(), 300);
        assert!(parse_duration("5x").is_err());
    }
}
