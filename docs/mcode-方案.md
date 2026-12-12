# mcode 方案 v2：任意数量邮箱的并发看信与验证码工具（Rust）

> 状态：v2 已确认（2026-12-12），开发中
> v1 → v2 的变化：账号数量不再固定为 6 个，可以随时增删；功能从"只拿验证码"扩展为"看信 + 验证码 + 链接 + 搜索 + 轻量管理"；暂不加 iCloud。
> 目标：几十个邮箱也能在 2 秒内看到最新邮件；验证码和验证链接自动识别，一键复制或打开。

---

## 1. 定位与边界

| 做 | 不做 |
|---|---|
| 账号数量不限，支持增删改、分组、启用/停用、批量导入 | 写信、回复、转发、草稿（继续交给 `aerc`） |
| 并发拉取 INBOX，**以及垃圾箱/Spam**（验证码常被分到这里） | 富文本/图片渲染（HTML 转成纯文本显示，需要时用浏览器打开原文） |
| 自动识别验证码和验证/登录/重置链接，一键复制或打开 | 日历、通讯录 |
| TUI 浏览、搜索、按账号/分组/发件人/收件人筛选 | 自己实现 OAuth 应用审核（OAuth 只作为可选功能，见 §3.4） |
| 等新码模式（IMAP IDLE 推送 + 轮询兜底）、macOS 通知 | |
| 本地缓存（SQLite），启动即显示、离线搜索 | |
| 轻量操作：标记已读/未读、删除、移到收件箱、存附件 | |
| JSON 输出，方便脚本和其它 agent 调用 | |

---

## 2. 多账号模型

### 2.1 账号字段

```toml
[[account]]
id       = "g-95"                  # 唯一短名，命令行和界面里用它
email    = "alice95@gmail.com"
provider = "gmail"                 # 预设名；写了就不用填 host/port/proxy
password = "env:GMAIL_95_APP_PASSWORD"
groups   = ["gmail", "注册号"]      # 可以属于多个分组
enabled  = true
# 下面这些不写就用预设值，写了就覆盖
# login   = "alice95@gmail.com"    # 登录名和邮箱不一样时填
# host    = "imap.gmail.com"
# port    = 993
# tls     = "implicit"             # implicit | starttls
# proxy   = "default"              # default | none | "socks5://127.0.0.1:7891"
# imap_id = false
# folders = ["INBOX", "[Gmail]/Spam"]
# color   = "magenta"
```

### 2.2 服务商预设（内置，不用手填服务器）

只写 `email` 时，按域名自动套用预设：

| provider | 域名 | IMAP | 默认代理 | IMAP ID | 默认文件夹 | 凭据 |
|---|---|---|---|---|---|---|
| `qq` | qq.com、foxmail.com | imap.qq.com:993 | 直连 | 发 | INBOX、垃圾箱 | 授权码 |
| `exmail` | 腾讯企业邮 | imap.exmail.qq.com:993 | 直连 | 发 | INBOX、垃圾箱 | 客户端专用密码 |
| `163` | 163.com | imap.163.com:993 | 直连 | **必须发** | INBOX、垃圾邮件 | 授权码 |
| `126` | 126.com | imap.126.com:993 | 直连 | **必须发** | INBOX、垃圾邮件 | 授权码 |
| `yeah` | yeah.net | imap.yeah.net:993 | 直连 | **必须发** | INBOX、垃圾邮件 | 授权码 |
| `sina` | sina.com、sina.cn | imap.sina.com:993 | 直连 | 发 | INBOX、垃圾邮件 | 授权码 |
| `sohu` | sohu.com | imap.sohu.com:993 | 直连 | 发 | INBOX | 独立密码 |
| `aliyun` | aliyun.com | imap.aliyun.com:993 | 直连 | 发 | INBOX | 密码 |
| `139` | 139.com | imap.139.com:993 | 直连 | 发 | INBOX | 授权码 |
| `gmail` | gmail.com、googlemail.com | imap.gmail.com:993 | 代理 | 不发 | INBOX、[Gmail]/Spam | 应用专用密码 / OAuth |
| `outlook` | outlook.com、hotmail.com、live.com | outlook.office365.com:993 | 代理 | 不发 | INBOX、Junk | **只能 OAuth**（微软已关闭密码登录） |
| `yahoo` | yahoo.com | imap.mail.yahoo.com:993 | 代理 | 不发 | INBOX、Bulk | 应用专用密码 |
| `proton` | 经 Proton Bridge | 127.0.0.1:1143 STARTTLS | 直连 | 不发 | INBOX、Spam | Bridge 密码 |
| `custom` | 其它（自建/企业邮） | 手填 | 手填 | 手填 | 手填 | 手填 |

- 文件夹名不硬编码：登录后用 `LIST` 读文件夹的 `\Junk` 特殊用途标记来找垃圾箱；服务器没标记时才按预设名匹配。
- 预设放在代码里的一个表中，加新服务商只需要加一行。

### 2.3 分组与选择

所有命令都能用同一套选择语法：

```text
-a g-95            # 单个账号
-a g-95,g-96,qq    # 多个账号
-g gmail           # 一个分组
-g 注册号 -x g-sm  # 分组里排除某个账号
-a 'g-9*'          # 通配符
```

TUI 左侧有账号栏，按分组折叠显示，每个账号旁边显示状态（✓ / ✗ / 拉取中 / 未读数）。

### 2.4 账号管理命令

```text
mcode account list                    # 表格：id、邮箱、分组、状态、上次成功时间
mcode account add                     # 交互式：输入邮箱 → 自动识别服务商 → 选凭据来源 → 立即测试登录 → 写入配置
mcode account add x@163.com --password env:X_AUTH --group 注册号     # 非交互
mcode account test [选择器]           # 并发测试登录，输出每个账号的耗时和错误
mcode account edit g-95               # 用 $EDITOR 打开配置并跳到这个账号
mcode account rm g-95
mcode account enable|disable g-95
mcode account import aerc             # 从 ~/.config/aerc/accounts.conf 导入（首次直接导入现有 6 个邮箱）
mcode account import csv accounts.csv # 批量导入：email,password_ref,groups
mcode account export --format csv     # 导出（只导出凭据引用，不导出密码本身）
```

### 2.5 多账号下的性能和限流

- 全局并发上限 `max_concurrency = 16`，同一服务器再单独限制 `per_host = 6`，避免几十个 Gmail 同时从一个代理 IP 登录被风控。
- 连接复用：TUI 运行期间每个账号保留一条已登录连接，刷新时直接 `NOOP` + 增量拉取，不重复握手。
- 增量同步：缓存里记下每个文件夹的 `UIDVALIDITY` 和最大 UID，刷新时只拉 `UID FETCH (max+1):*`，第二次刷新通常只需几百毫秒。
- 失败退避：连续登录失败的账号按 30s → 2m → 10m 退避，避免授权码失效时反复登录导致封号；界面标红并显示原因。
- 预估：50 个账号首次全量（每个 20 封）约 3~5 秒，之后增量刷新约 1 秒。

---

## 3. 凭据

### 3.1 凭据引用（配置文件里不写明文）

| 写法 | 来源 | 说明 |
|---|---|---|
| `env:QQ_MAIL_AUTH_CODE` | `env_file`（默认 `~/.config/mcode/.env`），再找进程环境变量 | 独立管理邮箱授权码 |
| `op://Private/qq.com (10001@qq.com)/imap_auth_code` | 1Password CLI `op read` | 一次启动内只解锁一次 |
| `keychain:mcode/g-95` | macOS 钥匙串（`security find-generic-password`） | `mcode account add` 可以直接存进去 |
| `cmd:pass show mail/g-95` | 执行任意命令取标准输出 | 兜底 |
| `oauth:g-95` | 本地 OAuth token 文件（见 §3.4） | Gmail/Outlook 可选 |

### 3.2 规则

- 密码只在内存里用，不写日志、不出现在错误信息里；`Debug` 输出时打码。
- `config.toml`、缓存库、token 文件都设 600 权限，权限太宽时启动给出警告。
- 凭据按需解析：只有被选中的账号才去读密码，`op` 只在用到时才调用。

### 3.3 和现有环境的对接

现有 6 个邮箱用 `mcode account import aerc` 一次导入，密码引用自动对应 `~/.config/mcode/.env` 里已有的变量：

| id | 邮箱 | 凭据引用 |
|---|---|---|
| `qq` | 10001@qq.com | `env:QQ_MAIL_AUTH_CODE` |
| `163` | demo@163.com | `env:NETEASE_163_MAIL_AUTH_CODE` |
| `g-sm` | alice@gmail.com | `env:GMAIL_MAIN_APP_PASSWORD` |
| `g-94` | alice94@gmail.com | `env:GMAIL_94_APP_PASSWORD` |
| `g-95` | alice95@gmail.com | `env:GMAIL_95_APP_PASSWORD` |
| `g-96` | alice96@gmail.com | `env:GMAIL_96_APP_PASSWORD` |

### 3.4 OAuth2（可选，放在后面的里程碑）

- 用 XOAUTH2 方式登录 IMAP，用于 Outlook（只能这样登录）和不想开应用专用密码的 Gmail。
- `mcode account oauth g-xx`：本地起回调端口，浏览器授权后把 refresh token 存到钥匙串，access token 过期自动刷新。
- 需要你自己在 Google Cloud / Azure 建一个桌面应用的 client_id，写进配置。没有 Outlook 邮箱的话这一项可以一直不做。

---

## 4. 功能清单

### 4.1 看信

- 多账号合并时间线（默认）或按账号分开看，`Tab` 切换。
- 每个账号拉 INBOX + 垃圾箱，来自垃圾箱的邮件带 `[spam]` 标签。
- 正文解码：multipart、Base64、QP、GBK/GB18030/Big5/ISO-2022-JP，HTML 转成保留段落的纯文本。
- 只读模式：默认用 `EXAMINE` + `BODY.PEEK[]`，看过的邮件不会变成已读，不影响手机和 aerc。
- 正文里的链接编号显示 `[1] [2]…`，按数字打开对应链接。
- `o` 在浏览器里打开 HTML 原文（存到临时文件，退出时删除）。
- `s` 显示原始邮件头，排查用。
- 附件列表，`a` 保存到 `~/Downloads`。

### 4.2 验证码与验证链接

- **验证码**：规则打分识别（§6），主题和正文都找，一封邮件有多个候选时取最高分，其余作为备选，可以 `Tab` 切换。
- **验证链接**：识别"验证邮箱 / 登录 / 重置密码 / magic link"一类按钮链接（按锚文本和 URL 路径关键词打分，排除退订、隐私政策、社交链接），`l` 复制、`L` 直接打开。
- **服务识别**：从发件人域名推出服务名（OpenAI、GitHub、Google、腾讯云……），列表里显示服务名而不只是邮箱地址。
- **验证码历史**：最近识别出的验证码单独一个视图（`H`），按时间排列，方便回头找。
- **过期标记**：超过 `code_max_age_mins`（默认 15 分钟）的验证码变灰。
- **复制后自动清剪贴板**：可选，默认 60 秒后清空，只在剪贴板内容仍是这个码时才清。

### 4.3 等新码（watch）

- `mcode -w`：先记下各账号当前最大 UID，然后等新邮件。
- 支持 IDLE 的服务器（Gmail、QQ 等）用 **IMAP IDLE** 推送，新邮件 1 秒内到达；不支持的（163 系）每 3 秒轮询一次。
- 账号多时 IDLE 连接会多，所以 `-w` 默认只监听最近 30 分钟有过活动的账号 + 你指定的账号；`-w --all` 才全部监听。
- 收到带验证码/验证链接的新邮件：复制 → 响铃 → macOS 通知（`osascript`，显示服务名和验证码） → 打印 → 退出。
- 过滤条件可叠加：`--from openai`、`--to xxx+tag@gmail.com`、`--subject 验证`。
- `--keep`：不退出，一直监听，每来一个码都复制并通知（适合连续注册多个号）。
- 默认最长等 5 分钟，`--timeout 10m` 改。

### 4.4 别名地址匹配（多账号注册场景）

- Gmail 的 `+后缀` 和点号变体（`ali.ce95@` = `alice95@`）、QQ 的 `@foxmail.com` 别名都会归一化到对应账号。
- `--to` 按实际收件地址精确匹配：同一个主邮箱用不同 `+tag` 注册多个服务时，只取发给这个别名的码。
- `mcode alias g-95 [tag]`：生成一个 `alice95+tag@gmail.com`（tag 不写就随机），复制到剪贴板，注册表单直接粘贴。

### 4.5 搜索与筛选

- `/` 搜索：先搜本地缓存（即时），回车后可以用 `Ctrl-s` 把同样条件发到服务器做 IMAP `SEARCH`（可以找到很久以前的邮件）。
- 搜索语法：`from:github to:+reg subject:验证 has:code has:link is:unread is:spam acct:g-95 group:注册号 after:2026-12-01 关键词`。
- 快捷筛选：`u` 只看未读，`C` 只看带验证码的，`1-9` 切到第 N 个分组，`0` 全部。

### 4.6 轻量操作（写操作，默认关闭）

配置里 `allow_write = true` 后才能用，避免误操作：

| 键 | 操作 | IMAP |
|---|---|---|
| `m` | 标记已读/未读 | `UID STORE ±FLAGS (\Seen)` |
| `d` | 删除（移到已删除文件夹，带确认） | `UID MOVE` 到 `\Trash`，不支持 MOVE 时用 COPY + 删除 |
| `i` | 从垃圾箱移回收件箱 | `UID MOVE INBOX` |
| `M` | 全部标记已读（当前筛选结果） | 批量 `STORE`，带确认 |

### 4.7 本地缓存

- SQLite 文件 `~/.local/share/mcode/cache.db`（600 权限），存邮件头、纯文本正文、识别结果、每个文件夹的同步进度。
- 启动先显示缓存（几十毫秒），后台增量同步，有新邮件再插入列表。
- 每个账号默认保留最近 200 封、30 天，`mcode cache prune` / `mcode cache clear` 手动清理。
- `cache = false` 可以完全关掉，回到 v1 的"每次实时拉、不存盘"模式。

### 4.8 脚本与集成

- `mcode -c --json`：`{"account":"g-95","service":"OpenAI","code":"482913","link":null,"from":"...","subject":"...","date":"..."}`。
- `mcode list --json [选择器] [搜索条件]`：输出邮件列表。
- `mcode code --from openai --to x+reg@gmail.com --timeout 2m`：脚本里等一个码，拿到后输出码本身，方便 `$(...)` 直接用。
- 退出码：`0` 拿到，`1` 没找到/超时，`2` 所有账号连接失败，`3` 配置错误。
- 以后可以加一个 `mcode mcp` 子命令作为 MCP server，让 agent 直接取验证码（不在本期范围）。

### 4.9 诊断

- `mcode doctor`：检查配置格式、凭据能否解析、代理端口通不通、每个账号能否登录，以及缓存库和文件权限。
- `mcode -v` / `MCODE_LOG=debug`：日志写到 `~/.local/state/mcode/mcode.log`，凭据自动打码。
- 常见错误转成中文提示：`163 Unsafe Login → 没发 IMAP ID`，`Gmail AUTHENTICATIONFAILED → 应用专用密码失效或没开两步验证`，`proxy refused → 本地代理未开启`。

---

## 5. 命令行总览

```text
mcode                          打开 TUI（全部已启用账号）
mcode [-a 选择器] [-g 分组]     只打开选中的账号
mcode -c, --code               取最新的验证码，复制后退出
mcode -l, --link               取最新的验证链接，复制后退出（--open 直接打开）
mcode -w, --watch              等新的验证码/链接
    --from --to --subject      过滤
    --keep                     连续监听不退出
    --timeout 5m
mcode list [条件] [--json]     非交互列出邮件
mcode code [条件] [--json]     脚本用：等一个码并输出
mcode alias ID [tag]           生成 +tag 别名并复制
mcode account ...              账号管理（§2.4）
mcode cache prune|clear|stats
mcode doctor
mcode config path|edit|check
```

---

## 6. TUI 设计

```text
┌ mcode ─ 47/48 ok ─ 0.9s ─ 缓存 ────────────────────────────────────────────────────────────┐
│ 分组            │ 时间   账号    服务        主题                       码        │ From: OpenAI <noreply@tm.openai.com>
│ ▾ 全部     48   │●18:42 g-95    OpenAI      Your ChatGPT code          482913    │ To:   alice95+reg1@gmail.com
│ ▾ gmail    40 3 │●18:41 g-12    GitHub      [GitHub] Verify your email  🔗        │ Date: 2026-12-12 18:42  [INBOX]
│   g-sm     ✓    │ 18:30 qq      腾讯云      验证码通知                 739102    │
│   g-94     ✓ 1  │ 18:22 g-31    Google      Security alert   [spam]              │ Your ChatGPT code is  ▌482913▐
│   g-95     ✓ 2  │ 17:05 163     网易        安全提醒                             │
│   g-96     ✗    │ ...                                                          │ [1] https://openai.com/...
│ ▾ 国内      2   │                                                              │ [2] https://help.openai.com
│   qq       ✓    │                                                              │
│   163      ✓    │                                                              │
├─────────────────┴──────────────────────────────────────────────────────────────┴────────────────────
│ 已复制 482913（60s 后清空）           j/k 移动  c 复制码  l 复制链接  / 搜索  w 等新码  ? 帮助  q 退出
└─────────────────────────────────────────────────────────────────────────────────────────────────────
```

- 三栏：分组/账号栏（`h/l` 切换焦点，可以 `\` 隐藏）、邮件列表、正文预览；终端窄时自动变成两栏或单栏。
- 顶栏：成功账号数/总数、本次同步耗时、显示的是缓存还是实时数据。
- 按键全部用 Vim 风格，`?` 显示完整键位帮助；键位可以在配置里改。
- 颜色：每个账号或分组有固定颜色；验证码黄色，链接青色，垃圾箱邮件暗色；跟随终端配色，不设背景色。
- 后台自动刷新：默认每 60 秒增量同步一次，`r` 立即刷新，`R` 全量重拉。

---

## 7. 验证码识别算法

对每封邮件在 **主题 → 正文（HTML 转文本前先给 `<b>/<strong>/大字号` 位置做标记）** 中提取候选，打分取最高：

1. **候选**
   - 纯数字 4~8 位，左右不能紧挨数字或 `-`
   - 字母数字混合 6~8 位，必须同时有字母和数字（如 `AB12CD`），去掉 `G-` 这类前缀
   - 带分隔的数字：`482 913`、`482-913`，复制时去掉分隔符
2. **加分**
   - 前后 40 个字符内有关键词：`验证码|校验码|动态码|确认码|安全码|code|verification|verify|OTP|one-time|passcode|PIN|security code|登录码` → +50
   - 在主题里 → +20
   - 加粗、大字号或独占一行 → +15
   - 6 位纯数字 → +10
   - 发件人属于已知服务（内置 OpenAI、GitHub、Google、Apple、微软、腾讯、阿里、字节、Telegram、Discord 等几十个）→ +10
3. **排除 / 减分**
   - 年份（19xx/20xx 且附近有日期）、11 位手机号、金额（`¥ $ ￥ 元`）、时间（`18:42`）、订单号/发票号上下文（`订单|order|invoice|#|No.`）→ 排除
   - 在退订、版权、页脚段落里 → -40
4. 得分 ≥ 40 才算验证码。
5. **按服务的专用规则**：给常见服务写精确规则（比如某服务码固定在主题末尾），命中时直接采用，不走打分；规则放在单独的表里，方便补充。
6. 单元测试用真实邮件样本（脱敏后存在 `tests/fixtures/*.eml`），目标覆盖 50 个以上常见服务模板，中英文都有。

**验证链接识别**：锚文本或 URL 路径包含 `verify|confirm|activate|magic|login|sign in|reset|验证|确认|激活|登录|重置` 加分；`unsubscribe|privacy|terms|facebook|twitter|退订` 排除；跟踪跳转链接（如 `click.xxx.com/...`）保留原样，不自动展开（自动展开可能触发一次性链接）。

---

## 8. 技术选型

| 用途 | Crate | 说明 |
|---|---|---|
| 异步运行时 | `tokio` | `JoinSet` + `Semaphore` 控并发 |
| IMAP | `async-imap` | 支持 EXAMINE、UID FETCH、IDLE、MOVE、原始命令（发 ID） |
| TLS | `tokio-native-tls` | 用 macOS 系统 TLS，不依赖 OpenSSL |
| SOCKS5/HTTP 代理 | `tokio-socks` | 账号级代理 |
| MIME | `mail-parser` | 自带中文等字符集解码 |
| HTML 转文本 | `html2text` | |
| 缓存 | `rusqlite`（bundled） | 自带 SQLite，不依赖系统库；FTS5 做全文搜索 |
| TUI | `ratatui` + `crossterm` | |
| 正则 | `regex` | 边界判断写在代码里 |
| 配置 | `serde` + `toml` + `toml_edit` | `toml_edit` 用于 `account add/rm` 时保留注释和格式 |
| 命令行 | `clap`（derive） | 带 shell 补全生成（zsh/fish） |
| 时间 | `chrono` | |
| 日志 | `tracing` + `tracing-appender` | |
| 错误 | `anyhow` + `thiserror` | |
| 剪贴板/通知/打开链接 | 系统命令 `pbcopy`、`osascript`、`open` | 零依赖 |
| 钥匙串 | `security-framework` | |
| OAuth（后期） | `oauth2` | |

编译配置：

```toml
[profile.release]
opt-level = 3
lto = "fat"
codegen-units = 1
strip = true
panic = "abort"
```

预估：单文件二进制约 8~10 MB（多了 SQLite），冷启动 < 30 ms。

---

## 9. 代码结构

```text
mcode/
├── Cargo.toml
├── README.md
├── docs/mcode-方案.md
├── tests/
│   ├── fixtures/*.eml             # 脱敏的真实验证码邮件
│   └── otp_fixtures.rs
└── src/
    ├── main.rs                    # 入口、子命令分发
    ├── cli.rs                     # clap 定义、选择器语法
    ├── config/
    │   ├── mod.rs                 # 读取/校验/默认配置
    │   ├── edit.rs                # toml_edit 增删改账号
    │   └── import.rs              # 从 aerc / CSV 导入
    ├── account/
    │   ├── mod.rs                 # Account 结构、选择器匹配、分组
    │   ├── provider.rs            # 服务商预设表、域名识别
    │   └── alias.rs               # +tag / 点号 / foxmail 归一化
    ├── secret/
    │   ├── mod.rs                 # 凭据引用解析分发
    │   ├── envfile.rs
    │   ├── onepassword.rs
    │   ├── keychain.rs
    │   └── oauth.rs               # 后期
    ├── imap/
    │   ├── conn.rs                # TCP/代理/TLS/STARTTLS、登录、ID
    │   ├── pool.rs                # 每账号连接复用、退避
    │   ├── sync.rs                # 文件夹发现、增量同步
    │   ├── idle.rs                # IDLE 与轮询兜底
    │   └── ops.rs                 # 标记/删除/移动
    ├── mail/
    │   ├── parse.rs               # MIME 解码、HTML 转文本、链接提取
    │   └── model.rs               # Mail、Folder、SyncState
    ├── detect/
    │   ├── otp.rs                 # 验证码打分
    │   ├── link.rs                # 验证链接打分
    │   ├── service.rs             # 发件人 → 服务名
    │   └── rules.rs               # 按服务的专用规则
    ├── store/
    │   ├── db.rs                  # SQLite 建表、迁移、FTS5
    │   └── query.rs               # 搜索语法解析 → SQL / IMAP SEARCH
    ├── engine.rs                  # 调度：并发、限流、事件广播给 UI
    ├── modes/
    │   ├── code.rs                # -c / -l / code
    │   ├── watch.rs               # -w
    │   ├── list.rs                # list --json
    │   └── doctor.rs
    ├── ui/
    │   ├── app.rs                 # 状态与事件循环
    │   ├── layout.rs
    │   ├── sidebar.rs
    │   ├── list.rs
    │   ├── preview.rs
    │   ├── search.rs
    │   ├── keymap.rs
    │   └── theme.rs
    └── sys.rs                     # pbcopy / osascript / open、剪贴板定时清理
```

预估规模约 **5000~6000 行**（含测试），是 v1 的 7~8 倍。所以按下面的里程碑分阶段交付，每一阶段结束时都是能用的版本。

核心数据结构：

```rust
pub struct Mail {
    pub account: AccountId,
    pub folder: FolderKind,          // Inbox | Spam | Other(String)
    pub uid: u32,
    pub uidvalidity: u32,
    pub date: DateTime<Local>,
    pub from: Address,
    pub to: Vec<Address>,
    pub subject: String,
    pub body: String,
    pub links: Vec<Link>,
    pub attachments: Vec<AttachmentMeta>,
    pub unread: bool,
    pub service: Option<String>,
    pub codes: Vec<Scored<String>>,  // 按分数排序
    pub verify_link: Option<Scored<Link>>,
}

pub enum EngineEvent {
    SyncStarted(AccountId),
    MailsArrived(AccountId, Vec<Mail>),
    SyncDone { account: AccountId, elapsed: Duration },
    SyncFailed { account: AccountId, error: FriendlyError, retry_at: Option<Instant> },
    NewCode(Mail),
}
```

engine 只负责产生事件，TUI、`-c`、`-w`、`list` 都只是不同的事件消费者，所以四种模式共用同一套同步逻辑。

---

## 10. 实施里程碑

开发在 `feat/mcode-init` 分支上做，每个里程碑验证通过后提交一次；v0.1 完成并经你确认后合并到 `main`，后面每个版本单独开分支。

### v0.1 核心（先替代 v1 方案的全部能力，但支持任意数量账号）

| # | 内容 | 验收 |
|---|---|---|
| M1 | 项目骨架、配置、服务商预设、`env:` / `keychain:` / `op://` 凭据 | `mcode config check` 通过；`mcode account import aerc` 导入 6 个邮箱 |
| M2 | 连接层：直连/SOCKS5、TLS、IMAP ID、只读拉取 INBOX + 垃圾箱 | `mcode account test` 6 个全绿；断开代理时 Gmail 给出中文错误 |
| M3 | engine：并发、限流、退避、事件流 | 复制出 40 个假账号（指向本地测试 IMAP 服务）并发拉取不卡、不超限 |
| M4 | MIME 解析、验证码 + 链接识别、服务识别、fixture 测试 | 50 个以上模板测试全过 |
| M5 | `-c` / `-l` / `-w`（轮询版）/ `list --json` / `code` | 实发验证码邮件，`-w` 自动复制并弹通知 |
| M6 | TUI：三栏、分组栏、合并时间线、复制、筛选、刷新 | 日常使用一遍无问题 |
| M7 | `account add/rm/edit/enable/disable`、`doctor`、release 构建、安装到 `~/software/bin/mcode` | 任意目录敲 `mcode` 可用 |

### v0.2 速度与搜索

| # | 内容 |
|---|---|
| M8 | SQLite 缓存 + 增量同步 + 连接复用 |
| M9 | 搜索语法、本地 FTS5 搜索 + 服务器搜索 |
| M10 | IMAP IDLE 推送、`--keep`、别名匹配 `--to`、`mcode alias` |
| M11 | 验证码历史视图、剪贴板自动清理、附件保存、浏览器打开原文 |

### v0.3 管理与扩展

| # | 内容 |
|---|---|
| M12 | 写操作：已读/未读、删除、移回收件箱、批量已读 |
| M13 | CSV 导入导出、shell 补全、自定义键位 |
| M14 | OAuth2（Gmail / Outlook），需要时再做 |
| M15 | `mcode mcp`：给 agent 用的 MCP server，需要时再做 |

---

## 11. 安装

```bash
cargo build --release
mkdir -p ~/software/apps/mcode/0.1.0
cp target/release/mcode ~/software/apps/mcode/0.1.0/mcode
ln -sf ~/software/apps/mcode/0.1.0/mcode ~/software/bin/mcode
```

配置 `~/.config/mcode/config.toml`，缓存 `~/.local/share/mcode/`，日志 `~/.local/state/mcode/`。

---

## 12. 已定 / 待定

已定：
- 源码位置：`~/IdeaProjects/github/Smliences/mcode`
- 支持任意数量账号，带分组和账号管理命令
- 暂不加 iCloud（加的话只是预设表里多一行 `imap.mail.me.com`，以后随时能加）

- 命令名：`mcode`
- `-w` 默认最长等 5 分钟，不支持 IDLE 的服务器每 3 秒轮询
- 写操作（§4.6）默认关闭，配置 `allow_write = true` 才启用
- 先交付 v0.1，再做 v0.2 / v0.3
