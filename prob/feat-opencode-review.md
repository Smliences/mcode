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
