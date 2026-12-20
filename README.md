# mcode

[![Rust](https://img.shields.io/badge/Rust-2021-orange.svg)](https://www.rust-lang.org/)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Release](https://img.shields.io/github/v/release/Smliences/mcode)](https://github.com/Smliences/mcode/releases)

**用 Rust 写的多邮箱极速终端客户端（TUI + CLI）** —— 合并看所有邮箱、自动识别验证码与验证链接、一键复制、实时推送、完整收发邮件与附件管理。单文件自带 SQLite（FTS5），零运行时依赖。

```text
 mcode ─ 6/6 ok ─ 1.8s ─ [缓存]
┏ ▶ 账号 ━━━━━━━━━━━━┓┌ 邮件 (69) ───────────────────────────────────────────┐┌ 正文 ──────────────────────────────────┐
┃▾ 全部 (6) 4        ┃│● g-95  18:42 OpenAI     Your ChatGPT code   482913  ││From: OpenAI <noreply@tm.openai.com>   │
┃▾ gmail 4 3         ┃│● g-94  18:41 GitHub     Verify your email        🔗  ││To:   alice95+reg1@gmail.com           │
┃  ✓ g-main          ┃│  qq    18:30 腾讯云      验证码通知           739102  ││Subj: Your ChatGPT code                │
┃  ✓ g-94 1          ┃│★ g-96  18:22 AWS        [spam] Verify email      🔗  ││Date: 2026-12-12 18:42:05 [g-95·收件箱] │
┃  ✓ g-95 2          ┃│  163   17:05 Apple      收据通知               📎    ││Code:  482913                          │
┃▾ 国内 2 1          ┃│  ...                                                ││───────────────────────────────────────│
┃  ✓ qq              ┃│  ↓ 继续下拉或按 + 加载更早邮件                        ││Your ChatGPT code is  482913           │
┃  ✓ 163 1           ┃│                                                     ││[1] https://openai.com/...             │
┗━━━━━━━━━━━━━━━━━━━━┛└─────────────────────────────────────────────────────┘└───────────────────────────────────────┘
 h/l 切窗  F 文件夹  D 草稿  m/a/f 写/回/转  S 附件  t/*/d 管信(W开写)  / 本地搜 Ctrl-s 服务器搜  ? 帮助
```

---

## 核心特性

- **不限账号数量，合并时间线**：内置 13 家服务商预设（QQ、腾讯企业邮、163、126、yeah、新浪、搜狐、阿里、139、Gmail、Outlook、Yahoo、Proton），只填邮箱即可自动识别 IMAP/SMTP 与代理策略；支持自定义分组、通配选择、并发限流与失败指数退避。
- **验证码 & 验证链接自动识别**：内置常见服务专用规则与中英文打分算法，自动拉取收件箱与垃圾箱（`[spam]`），识别 4~8 位数字/字母数字验证码与验证/激活/登录链接，一键复制或浏览器打开。
- **内置 SQLite (WAL + FTS5) 毫秒级秒开**：静态编入 SQLite，零外部依赖；启动 < 30ms 秒显缓存，后台增量同步（`UIDVALIDITY` + `max_uid`），Gmail/QQ 自动挂 **IMAP IDLE 长连接复用**（唤醒后原地拉信，省去重新握手，侧边栏 `⚡` 标识在线，新邮件自动弹 Toast 与系统通知）。
- **完整日常邮件能力**：
  - **收发回复转发与签名**：CLI `mcode send` 与 TUI `m` / `a` / `f`（调用 `$EDITOR` 编辑草稿，支持抄送 `Cc`、密送 `Bcc`、多附件、账号签名 `signature`、常用联系人提示、可选 IMAP `APPEND` 同步到已发送箱）。
  - **多选批量 & 会话串视图**：按 `Space` 勾选多封邮件批量标已读/标星/归档/删除；按 `T` 切换时间平铺与会话串（Threading）模式；支持鼠标滚轮与点击操作。
  - **全文件夹切换**：自动解码 IMAP Modified UTF-7 中文文件夹名，按 `F` 切换收件箱 / 已发送 / 草稿箱 / 垃圾箱 / 废纸篓 / 归档 / 自定义文件夹。
  - **按需拉取完整正文与附件**：平时每封仅拉前 128 KB 防卡顿；超长邮件按 `L` 一键拉取完整正文，按 `S` 或 `mcode attach` 按需下载全部附件到 `~/Downloads`。
  - **本地瞬搜 + 服务端搜旧信**：`/` 即时搜本地与 FTS5 索引；`Ctrl-s` 发 IMAP `UID SEARCH` 搜几年前的服务器历史邮件。
  - **本地草稿箱防丢**：写信确认页按 `p` 暂存草稿，主界面按 `D` 随时续写或删除。
- **凭据安全 & OAuth2**：配置文件绝不存明文密码，仅写凭据引用：`env:VAR`（默认读 `~/.config/mcode/.env`）、`keychain:service/account`（macOS 钥匙串）、`op://...`（1Password CLI）、`cmd:...`；Outlook / Office 365 原生支持 **OAuth2 Device Code Flow**（`auth = "oauth2"` + `mcode account auth <id>`，令牌自动刷新）。

---

## 前置条件与环境准备（必看）

### 1. 运行环境

- **系统**：原生支持 **macOS / Linux / Windows**（macOS 使用 `pbcopy`/`osascript`/`open`；Linux 自动适配 `wl-copy`/`xclip`/`xsel` + `notify-send` + `xdg-open`；Windows 使用 `clip`/PowerShell Toast/`start`）。
- **编辑器**：写信/回复/转发与 `mcode config edit` 会调用环境变量 `$VISUAL` 或 `$EDITOR`（默认回退到 `vi`，建议在 shell 配置 `export EDITOR=hx` 或 `vim`）。
- **网络与代理（按需）**：
  - 默认直连（`[proxy] enabled = false`）。
  - 如果你的网络无法直连 Gmail / Yahoo 等境外邮局，需要准备本地 SOCKS5 或 HTTP 代理，并在配置里打开 `[proxy] enabled = true`（或在命令行临时加 `--proxy`）；国内邮箱（QQ / 163 / 126 / 阿里等）即使开启全局代理也默认走**直连**。

### 2. 开启邮箱 IMAP/SMTP 并获取「授权码 / 应用专用密码」

> **重要**：绝大多数邮箱**不能使用网页登录密码**直连 IMAP/SMTP，必须先在邮箱网页端开启 IMAP/SMTP 服务并生成**授权码**或**应用专用密码**（同一串授权码同时用于收信 IMAP 和发信 SMTP）。

| 邮箱服务商 | 开启步骤与凭据获取 | 备注 |
|---|---|---|
| **QQ / Foxmail** | 登录网页版 QQ 邮箱 → **设置** → **账户** → 下滑到「POP3/IMAP/SMTP/Exchange/CardDAV/CalDAV 服务」→ 开启 **IMAP/SMTP 服务** → 短信验证后获取 **16 位授权码** | 直连，支持 IDLE |
| **网易 163 / 126 / yeah** | 登录网页版网易邮箱 → **设置** → **POP3/SMTP/IMAP** → 开启 **IMAP/SMTP 服务** → 按提示新增授权密码并保存 **授权码** | 直连；mcode 已自动发 IMAP ID，不会报 `Unsafe Login` |
| **Gmail** | 1. 打开 [Google 账号安全性](https://myaccount.google.com/security)，**必须先开启「两步验证（2-Step Verification）」**<br>2. 在同一页面顶部搜索 **「应用专用密码」（App passwords）** → 新建应用名（如 `mcode`）→ 复制生成的 **16 位密码**（去空格或保留均可）<br>3. 在 Gmail 网页版设置 → 转发和 POP/IMAP 中确认已启用 IMAP | 国内网络需在配置开启 `[proxy] enabled = true` |
| **腾讯企业邮** | 网页版设置 → 微信绑定/安全设置 → 开启安全登录后生成 **客户端专用密码** | 账号配置写 `provider = "exmail"` |
| **Yahoo** | Yahoo 账号安全页 → **Generate app password** 生成应用专用密码 | 需代理时开启 `[proxy]` |
| **新浪 / 搜狐 / 阿里 / 139** | 各自网页版邮箱设置 → 开启 IMAP/SMTP → 使用授权码或独立客户端密码 | 均内置预设，直连 |
| **Proton Mail** | 需本机运行官方 [Proton Mail Bridge](https://proton.me/mail/bridge)，使用 Bridge 给出的本地密码 | 自动走 `127.0.0.1:1143/1025` STARTTLS |
| **Outlook / Hotmail** | 在账号配置写 `auth = "oauth2"`，运行 `mcode account auth <id>` 按提示打开浏览器输入设备码完成微软 OAuth2 授权 | 令牌自动续期，保存在 `~/.config/mcode/tokens/`（权限 600） |
| **自建 / 其他企业邮** | 在 `[[account]]` 中手动指定 `host`、`port`、`smtp_host`、`smtp_port` | `proxy` 可单独设 `"none"` 或代理 URL |

---

## 安装

### 方式一：下载预编译二进制（推荐）

前往 [GitHub Releases](https://github.com/Smliences/mcode/releases) 下载对应平台压缩包，解压后放入 `PATH` 目录：

```bash
tar -xzf mcode-v0.3.1-x86_64-apple-darwin.tar.gz
chmod +x mcode
mv mcode /usr/local/bin/mcode   # 或 ~/software/bin/mcode
```

### 方式二：源码编译（Rust 1.80+）

```bash
git clone https://github.com/Smliences/mcode.git
cd mcode
cargo build --release
cp target/release/mcode ~/.local/bin/mcode
```

> 单文件二进制已静态内置 SQLite 3（含 FTS5），无需额外安装系统依赖。

---

## 配置与快速上手

### 1. 准备凭据（任选其一，禁止在 `config.toml` 写明文密码）

- **方式 A：独立 `.env` 文件（默认，跨平台最省心）**
  新建 `~/.config/mcode/.env` 并设为 `600` 权限，填入你刚申请的授权码/应用专用密码：
  ```bash
  mkdir -p ~/.config/mcode
  cat > ~/.config/mcode/.env <<'EOF'
  QQ_MAIL_AUTH_CODE=你的QQ16位授权码
  NETEASE_163_MAIL_AUTH_CODE=你的163授权码
  GMAIL_MAIN_APP_PASSWORD=你的Gmail16位应用专用密码
  EOF
  chmod 600 ~/.config/mcode/.env
  ```
- **方式 B：macOS 钥匙串**（交互式 `mcode account add` 选 1 即可自动写入 `keychain:mcode/<id>`）
- **方式 C：1Password CLI**（写 `op://Private/条目名/字段名`，需本机已登录 `op`）
- **方式 D：自定义命令**（写 `cmd:pass show mail/qq`，取标准输出）

### 2. 添加账号并体检

```bash
# 交互式添加账号（自动识别服务商 + 选凭据来源 + 现场测登录 + 写入配置）
mcode account add

# 如果本机已有 aerc 配置，也可一键导入全部账号：
mcode account import aerc

# 一键体检（检查配置格式、文件权限、代理端口与全部账号登录）
mcode doctor

# 启动 TUI
mcode
```

### 3. 配置文件参考（`~/.config/mcode/config.toml`，权限 `600`）

首次运行会自动生成默认模板：

```toml
env_file = "~/.config/mcode/.env"
fetch_per_folder = 15        # 每个文件夹拉取最近 N 封
fetch_junk = 5               # 垃圾箱拉取数量，0 表示不拉垃圾箱
timeout_secs = 30            # 单个账号的连接/拉取超时
code_max_age_mins = 15       # -c 取码时只认最近 N 分钟的邮件
max_concurrency = 16         # 全局并发上限
per_host = 6                 # 同一邮局服务器并发上限
refresh_secs = 60            # TUI 自动增量刷新间隔，0 关闭
watch_timeout_secs = 300     # -w 默认最长等待秒数
poll_secs = 3                # -w 轮询间隔秒数
clipboard_clear_secs = 60    # 复制验证码后自动清空剪贴板秒数，0 不清
notify = true                # -w 拿到码时发 macOS 通知
allow_write = false          # 默认只读；设为 true 或 TUI 按 W 开启写操作
cache = true                 # SQLite 本地缓存（~/.local/share/mcode/cache.db）
cache_max_per_account = 300
cache_days = 60
idle = true                  # 支持 IDLE 的邮箱启用同连接复用实时推送
mouse = true                 # TUI 鼠标滚轮与点击支持（终端拖选复制按住 Option/Shift）
append_sent = false          # SMTP 发信后通过 IMAP APPEND 写入已发送箱（自建邮局可开）
theme = "islands-light"      # TUI 主题：islands-light（Winc 浅色三浮岛）/ islands-dark / terminal（TUI 内按 K 实时切换）

[proxy]
enabled = false                      # 是否启用代理（连 Gmail/Yahoo 需要代理时改为 true）
default = "socks5://127.0.0.1:7890"  # 支持 socks5:// 和 http://

[[account]]
id = "qq"
email = "10001@qq.com"
password = "env:QQ_MAIL_AUTH_CODE"
groups = ["国内"]

[[account]]
id = "g-main"
email = "alice@gmail.com"
password = "env:GMAIL_MAIN_APP_PASSWORD"
groups = ["gmail"]
# 可选字段：from_name / signature / append_sent / color / auth ("oauth2") / oauth_client_id / oauth_tenant / proxy ("none"|"on"|"socks5://...")
```

---

## CLI 命令速查

### 看信、取码与代理开关

```bash
mcode                                 # 启动 TUI（全部已启用账号）
mcode --proxy                         # 临时启用配置里的默认代理
mcode --proxy socks5://127.0.0.1:7891 # 临时指定代理地址
mcode --no-proxy                      # 临时禁用代理（全部账号强制直连）

mcode -a g-95,qq                      # 选择指定账号（支持通配符 -a 'g-9*'）
mcode -g gmail -x g-main              # 选择分组并排除某个账号
mcode -c                              # 取最近 15 分钟最新验证码，复制并退出
mcode -c --from openai --since 60     # 按发件人与时间窗过滤取码
mcode -l --open                       # 取最新验证链接，复制并直接用浏览器打开
mcode -w                              # 等待新验证码/链接：自动复制、响铃、弹通知并退出
mcode -w -a g-95 --keep               # 持续监听不退出（适合连续注册多个账号）
mcode -w --any                        # 监听任意新邮件（不限于验证码）
mcode code --from github              # 脚本模式：只打印纯验证码，没有则等到超时
mcode list has:code is:unread --json  # 非交互搜索并输出 JSON
mcode alias g-95 reg1                 # 生成 +tag 别名（alice95+reg1@gmail.com）并复制
```

### 发信与附件

```bash
# 命令行直接发信（默认发送前确认，加 -y 跳过）
mcode send -a qq --to friend@example.com --subject "你好" --body "这是一封测试邮件"

# 抄送、密送、附件与管道正文
echo "详见附件" | mcode send -a g-main --to a@b.com --cc c@d.com --bcc e@f.com --attach ~/report.pdf -y

# 不传 --body 时自动打开 $EDITOR 编辑草稿模板
mcode send -a g-main --to a@b.com

# 按需下载指定 UID 邮件的全部附件到 ~/Downloads
mcode attach -a qq 12345
```

### 账号、缓存与诊断

```bash
mcode account list                    # 查看全部账号、分组与凭据引用
mcode account add                     # 交互式添加账号
mcode account test                    # 并发测试全部账号登录
mcode account edit <id>               # 编辑配置并跳转到该账号
mcode account enable|disable <id>     # 启用 / 停用账号
mcode account rm <id>                 # 删除账号
mcode account auth <id>               # 为 Outlook / Office 365 等 OAuth2 账号交互授权
mcode account providers               # 查看内置 13 家服务商 IMAP/SMTP 预设

mcode contacts [关键词]                # 查看本地缓存自动积累的常用联系人
mcode cache stats|prune|clear         # 查看 / 清理 / 清空本地 SQLite 缓存
mcode doctor                          # 检查配置、权限、代理与账号登录
mcode config path|edit|check          # 查看 / 编辑 / 校验配置文件
mcode completions zsh|fish            # 生成 Shell 补全脚本
```

---

## TUI 快捷键

| 分类 | 按键 | 说明 |
|---|---|---|
| **导航与窗口** | `h` / `l` / `←` / `→` | 三栏切换焦点：侧栏 ↔ 邮件列表 ↔ 正文 |
| | `j` / `k` / `↑` / `↓` | 上下移动 / 正文逐行滚动 |
| | `g` / `G` | 跳到顶部 / 底部（列表底部自动触发加载更早邮件） |
| | `\` / `z` / `T` / `K` | 隐藏左岛 / 正文全屏 / 会话串视图 / 切换三浮岛主题（浅/深/原生） |
| | `Ctrl-d` / `Ctrl-u` | 正文下翻页 / 上翻页（亦支持鼠标滚轮与单击切栏/选信） |
| | `F` | 切换文件夹（收件箱 / 已发送 / 草稿箱 / 垃圾箱 / 废纸篓 / 归档 / 自定义） |
| **取码与预览** | `Enter` / `c` | 复制验证码（无码时复制验证链接）；多候选按 `Tab` 切换 |
| | `v` / `V` | 复制 / 浏览器打开验证链接 |
| | `1`-`9` | 列表焦点：快捷切分组；正文焦点：打开编号链接 `[1]`–`[9]` |
| | `y` / `o` / `s` | 复制纯文本正文 / 浏览器看 HTML 原文 / 切换原始邮件头 |
| | `L` / `S` | 按需拉取超过 128KB 的完整正文 / 下载全部附件到 `~/Downloads` |
| **写信与草稿** | `m` / `a` / `f` | 写新邮件 / 回复当前邮件 / 转发当前邮件（`$EDITOR`，自动带签名与联系人提示） |
| | `p`（确认页） / `D` | 暂存到本地草稿箱 / 打开本地草稿箱续写或删除 |
| **邮件管理** | `W` / `Space` | 开关写权限 / 勾选或取消勾选当前邮件（`Esc` 清空多选） |
| | `t` / `*` | 切换已读未读 / 标星 `★`（支持多选批量） |
| | `d` / `A` / `I` / `M` | 删除到废纸篓 / 归档 / 移回收件箱（均支持多选批量） / 全部标已读 |
| **搜索与同步** | `/` + `Ctrl-s` | `/` 本地与 FTS5 即时搜；`Ctrl-s` 发 IMAP `SEARCH` 搜服务器旧邮件 |
| | `下拉到底` / `+` | 加载更早一批邮件 |
| | `u` / `C` / `w` | 仅未读 / 仅验证码 / 等待新码 |
| | `r` / `R` / `?` / `q` | 增量刷新 / 强制全量刷新 / 快捷键帮助 / 退出 |

> `/` 搜索支持组合语法：`from:github to:+reg subject:验证 acct:g-95 has:code has:link is:unread is:spam after:2026-12-01 关键词`。

---

## 退出码（便于脚本集成）

- `0`：成功（取码模式下找到并已复制）
- `1`：未找到匹配项 / 等待超时 / 用户取消
- `2`：全部目标账号连接失败
- `3`：配置错误或没有启用账号

---

## 许可证

[MIT](LICENSE)
