# `feat/opencode` 分支代码审核问题清单

- **审核基线**：`main (2839675)` → `feat/opencode (4f083b7)`，共 6 个提交
- **验证状态**：`cargo clippy --all-targets -j 2` 0 警告；`cargo test -j 2` 全部通过（42 单元 + 7 集成测试）；隐私扫描无泄露

---

## P1（中等，建议合入 `main` 前修复）

### 1. `merge_incoming` 与 `apply_incoming_flags` 存在空包空转、每封邮件重复 clone 及小批量退化

- **位置**：`src/ui/events.rs:49-130`
- **现状与问题**：
  1. **空输入未短路**（`src/ui/events.rs:58-69`）：`merge_incoming` 未在入口判断 `if incoming.is_empty() { return out; }`。IDLE 推送或定时增量刷新时最常见的是 0 封新邮件（仅有 `flag_updates` 或全空），当前仍会遍历整份 `entry` 重建两层 `HashMap`。
  2. **注释与实现不符，每封邮件都在 clone**（`src/ui/events.rs:65-69`）：
     ```rust
     // 文件夹数量很少，索引里每个文件夹名只 clone 一次
     let mut index: HashMap<String, HashMap<u32, usize>> = HashMap::new();
     for (i, m) in entry.iter().enumerate() {
         index.entry(m.folder_raw.clone()).or_default().insert(m.uid, i);
     }
     ```
     Rust 会先求值 `entry(...)` 的实参，实际对 `entry` 中**每一封邮件**都执行了一次 `m.folder_raw.clone()`，而非每个文件夹只 clone 一次。
  3. **`apply_incoming_flags` 两遍遍历且小批量更慢**（`src/ui/events.rs:107-130`）：
     - 为避免重复 clone，先扫一遍 `entry` 插空 `HashMap`，再扫第二遍插 `(uid, i)`，完全可以合并成单遍。
     - 当 `flag_updates.len()` 很小（例如 `<= 8`）而 `entry` 有上千封时，建整张嵌套 `HashMap` 的内存分配与哈希开销反大于直接线性扫描。
- **修改建议**：
  - `merge_incoming` 开头增加 `if incoming.is_empty() { return out; }`。
  - 建索引改为先查 `get_mut(&m.folder_raw)`，缺失时再 `insert(m.folder_raw.clone(), ...)`，实现真正的「每文件夹仅 clone 一次」。
  - `apply_incoming_flags`：当 `entry.is_empty()` 直接返回；当 `flag_updates.len() <= 8` 直接线性查找更新；否则单遍构建索引再更新。
  - 补充单测：覆盖 `incoming` 为空、`apply_incoming_flags` 小批量与大批量路径。

---

### 2. 缓存写库失败时仍会推进同步游标并剥离内存中的 `raw_html` / `raw_headers`

- **位置**：`src/engine.rs:193-290`
- **现状与问题**：
  - `4f083b7` 将原先 `let _ = ...` 静默忽略改为 `tracing::warn!`（且日志写入文件而非 stderr，不会破坏 TUI），但失败后的状态一致性没有保护：
    1. 在 `persist_fetch_async`（`src/engine.rs:210-228`）和 `spawn_persist_bg`（`src/engine.rs:265-283`）中，如果 `db.upsert_mails` 失败，后续仍会继续调用 `db.save_sync_state` 推进 `max_uid`。一旦游标前移，这批未成功落盘的邮件在后续增量同步中会被永久跳过。
    2. `persist_fetch_async` 随后仍无条件清空内存里的 `m.raw_html = None; m.raw_headers.clear();`（`src/engine.rs:240-246`），导致用户在 UI 按 `o` / `s` 尝试从 SQLite 按需回读时拿到空内容。
- **修改建议**：
  - 在 `persist_fetch_async` 中让 `spawn_blocking` 返回 `upsert_ok: bool`（且 join 失败时视为 `false`）：
    - `upsert_mails` 失败时跳过 `save_sync_state`；
    - 仅在 `upsert_ok == true` 时剥离内存中的 `raw_html` / `raw_headers` / `emphasis`。
  - 在 `spawn_persist_bg` 中同样在 `upsert_mails` 失败时跳过 `save_sync_state`。

---

## P2（轻度，建议顺手修掉）

### 3. `rebuild_visible_cache` 改用不稳定排序，同秒邮件顺序可能抖动

- **位置**：`src/ui/app.rs:395`
- **现状与问题**：
  - 原先 `flat.sort_by(...)` 为稳定排序，相同时间戳邮件会稳定保持 `(账号顺序, 原下标)`。
  - 改为 `keyed.sort_unstable_by_key(|t| std::cmp::Reverse(t.0))` 后，由于 IMAP `Date` 头精度为秒级，同一秒内到达的多封邮件（如批量通知）在列表重建时相对顺序不具确定性，可能发生跳动。
- **修改建议**：
  - 改用 `keyed.sort_by_key(|t| std::cmp::Reverse(t.0))` 保持稳定排序；若坚持 `sort_unstable_by_key`，则在 key 中加入确定性次级键（如原始收集序号）。

---

### 4. 批量标志更新未过滤未变化行，且双标志更新会触发两次 FTS5 重建

- **位置**：`src/store/db.rs:109-114`、`src/store/db.rs:378-442`
- **现状与问题**：
  - `mails` 表定义了 `AFTER UPDATE` 触发器 `mails_au`，任意行被 `UPDATE` 都会触发一次 `mails_fts` 删除 + 重新分词索引整封邮件正文。
  - `apply_flag_updates`（`src/store/db.rs:433-435`）缺少 `AND (unread != ?1 OR flagged != ?2)`，增量同步带回未变化的标志时会无意义重建 FTS5 索引。
  - `update_flags_batch`（`src/store/db.rs:385-400`）在 `unread` 和 `flagged` 同时为 `Some` 时执行两条独立 `UPDATE`，会对同一批邮件触发两次 `mails_au`；同样缺少 `!=` 过滤条件。
  - 顺带：`update_flags` 和 `delete_cached_mail` 在生产代码中已无调用点（仅测试调用），可直接内部委托给 `update_flags_batch` / `delete_mails_batch` 消除重复实现。
- **修改建议**：
  - `apply_flag_updates` SQL 加上 `AND (unread != ?1 OR flagged != ?2)`。
  - `update_flags_batch` 按 `(unread, flagged)` 组合生成单条 `UPDATE` 并加上对应的 `!=` 条件。
  - `update_flags` / `delete_cached_mail` 委托给单元素 slice 的 `*_batch`。

---

### 5. `as_chunks::<2>()` 隐性抬高最低 Rust 版本（MSRV）至 1.88 + 注释错别字

- **位置**：
  - `src/mail/model.rs:130`
  - `src/mail/parse.rs:11`
- **现状与问题**：
  - `raw.as_chunks::<2>()` 于 Rust 1.88.0 才稳定。若用户在旧版 Rust（如 1.80~1.87）环境从源码编译会失败；且 `Cargo.toml` 中未声明 `rust-version`。
  - `src/mail/parse.rs:11` 注释 `// 低的解析入口` 存在错别字。
- **修改建议**：
  - 在 `Cargo.toml` 显式声明 `rust-version = "1.88"`，或改回 `raw.chunks_exact(2)` 保持更宽松的 MSRV 兼容。
  - 将 `src/mail/parse.rs:11` 注释修正为 `// 底层解析入口，参数即 IMAP 侧已知的邮件元数据`。

---

## 验收命令

修改完成后执行以下检查确认全部通过：

```bash
cargo clippy --all-targets -j 2 -- -D warnings
cargo test -j 2
```

---

## 第二轮复审增量（基线：`4f083b7` → `5428b40`）

- **上轮 5 项状态**：
  - [x] #1 `events.rs` 空包短路、去多余 clone、线性/索引分流及 4 项单测（`ef40589`）
  - [x] #2 `engine.rs` 写库失败不推进游标且保留内存 `raw_html`/`raw_headers`（`ef40589`）
  - [x] #3 `app.rs` 恢复 `sort_by_key` 稳定排序（`bfba1ec`）
  - [x] #4 `db.rs` 合并单条 SQL + `!=` 过滤 + 单行 API 委托 + `mails_au` 限定列（`bfba1ec`）
  - [x] #5 `model.rs` 恢复 `chunks_exact(2)` + `parse.rs` 修正错别字（`bfba1ec`）
- **验证状态**：`cargo clippy --all-targets -j 2 -- -D warnings` 0 警告；`cargo test -j 2` 53 项全通过。

### 6. [P1] `CacheDb::open` 每次启动无条件执行 `DROP TRIGGER` + `CREATE TRIGGER`，存在多进程竞态与启动写锁

- **位置**：`src/store/db.rs:109-117`
- **引入提交**：`bfba1ec`
- **现状与问题**：
  ```sql
  DROP TRIGGER IF EXISTS mails_au;
  CREATE TRIGGER mails_au AFTER UPDATE OF subject, body, from_email, from_name, service ON mails BEGIN
  ```
  1. **多进程竞态导致打开缓存失败**：`execute_batch` 逐条自动提交，且 `CREATE TRIGGER` 去掉了 `IF NOT EXISTS`。当 TUI 运行的同时执行 `mcode list` / `mcode -c` 等 CLI 命令，两个进程并发 `open` 时可能交错执行 `A: DROP` → `B: CREATE` → `A: CREATE`，抛出 `trigger mails_au already exists`，使 `CacheDb::open_default()` 失败并降级为纯内存模式。
  2. **每次启动都做 DDL 写入**：即使是只读命令（`mcode list`、`mcode cache stats`）每次启动也会修改 `sqlite_master`、申请写锁并递增 `schema_version`，导致正在运行的 TUI 中 `prepare_cached` 语句缓存失效重编译。
- **修改建议**：
  - 在 `CacheDb::open` 初始化建表后，先查 `sqlite_master`：
    ```sql
    SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'mails_au'
    ```
  - 仅当触发器不存在，或其定义不包含 `AFTER UPDATE OF` 时，才在一个事务（`BEGIN IMMEDIATE ... COMMIT`）内执行：
    ```sql
    DROP TRIGGER IF EXISTS mails_au;
    CREATE TRIGGER IF NOT EXISTS mails_au AFTER UPDATE OF subject, body, from_email, from_name, service ON mails BEGIN
        INSERT INTO mails_fts(mails_fts, rowid, subject, body, from_email, from_name, service)
        VALUES ('delete', old.rowid_id, old.subject, old.body, old.from_email, COALESCE(old.from_name,''), COALESCE(old.service,''));
        INSERT INTO mails_fts(rowid, subject, body, from_email, from_name, service)
        VALUES (new.rowid_id, new.subject, new.body, new.from_email, COALESCE(new.from_name,''), COALESCE(new.service,''));
    END;
    ```
  - 补充单测：
    1. 模拟旧版无 `OF` 列的 `mails_au` 触发器，验证重新 `CacheDb::open` 后自动迁移成功；
    2. 并发多次 `CacheDb::open` 同一个数据库文件不报错，且 `UPDATE mails SET unread = ...` 不触发 FTS 重建（或 `schema_version` 二次打开不再增长）。

- **修复状态**：已在 `42d6e5b` 按上述方案修复。建表批次改用 `CREATE TRIGGER IF NOT EXISTS`；平时只做一次 `sqlite_master` 只读查询，仅当旧触发器缺少 `AFTER UPDATE OF` 时用 `BEGIN IMMEDIATE` + 事务内二次确认迁移。已补 3 个测试：旧触发器自动迁移且 FTS 仍可搜到正文、重复打开 `schema_version` 不增长、8 线程并发 open 不报错。

### 7. [合入前清理] 临时审核文档是否保留

- **位置**：`prob/feat-opencode-review.md`（提交 `5428b40`）
- **说明**：合入公开仓库 `main` 分支前，确认是否删除 `prob/` 目录，避免过程性审核笔记进入主干。
- **结论**：保留。用户明确要求把审核记录随分支入库，可作为这轮性能/健壮性改造的决策依据；若后续不希望主干携带过程文档，再单独删除即可。

---

## 第三轮收尾（原优化清单 ④、⑥）

### 4. 落盘前整份 clone

- **位置**：`src/engine.rs` `persist_fetch_async`
- **处理**：不再 `let to_store = mails.clone()`。直接把 `Vec<Mail>` 移进 `spawn_blocking`，写库成功后原地剥离 `raw_html` / `raw_headers` / `emphasis` 并交回 UI，省掉每轮同步对全部邮件正文的一次完整复制。
- **边界**：`JoinError` 只在任务被取消或运行时关闭时出现（release 为 `panic = "abort"`），此时记录 warn 并返回空列表。

### 6. `unwrap` / `panic` 审计（非测试区）

- 静态正则的 `Regex::new(..).unwrap()`、`captures_iter().get(0/1).unwrap()`：由常量正则保证，且被现有测试与 `tests/malformed_mail.rs` 的 fuzz 覆盖，保持原样。
- `engine.rs` 的 `semaphore.acquire().await.expect(..)`：仅当信号量被 `close()` 时失败，当前无任何 `close()` 调用点，保持原样。
- **可被外部输入触发的一处已修**：`smtp.rs` 原用 `trimmed[..3]` 解析响应码，服务端返回非 ASCII 文本时可能切在字符中间导致 panic → 改为 `get(..3)`，抽出 `parse_reply_code` 并补测试。
- **防御性降级**：`config/edit.rs` 的下标 `unwrap` 改为显式错误；确认发送、暂存草稿、外部编辑器续写三处的账号下标越界改为 toast 提示而不是 panic。
