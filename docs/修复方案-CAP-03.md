# CAP-03 tar / tar.gz 修复方案

面向 `CAP-03` 验收退回项（`F-CAP03-1`–`F-CAP03-6`）。目标：消除写入路径崩溃与空归档误判，统一写回口径和文档，并补齐边界与测试。除明确列出的改动外，保持现有行为不退化：

- `.tar` / `.tar.gz` / `.tgz` 仍按目录树读取，`.tar.gz` 解压到临时文件后随机访问；
- 写回仍走同目录临时文件，成功后原子替换、失败回滚原容器，不改动 zip / rar / 7z 路径；
- 读取仍保留未改动成员的名字、大小、时间和权限；符号链接、硬链接、设备、FIFO 不入树。

代码位置均以当前工作区为准：`crates/fc-core/src/tarsource.rs`、`crates/fc-core/src/archive.rs`、`crates/fc-core/src/dirdiff.rs`、`crates/fc-core/tests/tar.rs`。

## 一、S1：长非 ASCII 成员名写回 panic（F-CAP03-1，必须先修）

**根因**

- `split_name` 超过 ustar 上限且无法按 `/` 拆分时返回 `("", "")`；
- `write_header` 用 `name.chars().take(100)` 生成长名占位串，按**字符数**截断，不是按字节数；
- `write_ustar` 直接执行 `block[0..short.len()].copy_from_slice(short.as_bytes())`。中文等 UTF-8 字符每个占 3–4 字节，100 个字符可超过 100 字节，切片越界 panic。
- `write_ustar` 的 `prefix` 拷贝同样无长度保护，只是当前 `split_name` 恰好限制了 `index <= 155`。

**做法**

1. 加按字节安全截断、且不切在 UTF-8 字符中间的工具：

```rust
fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
```

2. `write_header` 的超长分支改为：

```rust
write_long_name(writer, name)?;
let placeholder = truncate_utf8(name, 100);
return write_ustar(writer, placeholder, "", size, mtime, mode, is_dir);
```

真实成员名由前面的 GNU `L` 头承载；占位名只用于兼容不解析 `L` 头的旧工具。`L` 载荷已按 `name.len() + 1` 带 NUL 结束，保持不变。

3. `write_ustar` 入口加不变量校验，越界返回明确错误，不再让任何调用方触发越界：

```rust
if short.len() > 100 || prefix.len() > 155 {
    return Err(invalid("tar 头名称超出 ustar 字段上限"));
}
let short_bytes = short.as_bytes();
let prefix_bytes = prefix.as_bytes();
// 后续拷贝全部基于这两个已校验的字节切片
```

4. 单独检查 `block[0..short.len()]` 与 `block[345..345 + prefix.len()]` 两处都必须使用校验后的字节长度。

**验收**

- 长中文 basename（>100 字节）、纯中文长名、混合目录 + 长中文 basename、恰好 100/101 字节边界都能写回并读回原样，进程不 panic；
- 中文路径在可拆分为 `prefix<=155` 字节、`name<=100` 字节时走普通 ustar 字段，仍能被系统 `tar -tf` 识别；
- 系统 `tar` 不可用时互操作测试跳过，其余断言照常执行。

## 二、S2：空 `.tar.gz` 被误拒（F-CAP03-2）

**根因**

`TarSource::build` 把「`entries` 为空」直接等同于「不是 tar」；`entries.is_empty() && is_gzip(path)` 一律报「这是单个 gzip 文件，不是 tar 归档」。合法的空归档（gzip 包住 1024 字节零块）因此无法打开。与此同时 `walk_tar` 完全不做 tar 头校验：不验校验和，也不区分「合法空归档」「截断损坏」「非 tar 的 gzip 载荷」，导致误判只能靠猜。

**做法**

1. `walk_tar` 增加头部有效性校验：
   - 读取非全零块后，校验头校验和：将 `block[148..156]` 视为空格求字节和，与头部原值（解析八进制或 base-256）比较，不等则返回 `InvalidData`（消息如 `tar 头校验失败`）；
   - 校验和通过即接受，兼容 V7 tar（magic 为空）与 ustar/GNU/pax（`ustar` magic）；不要只认 `ustar` magic，否则会误拒老归档；
   - 返回摘要信息 `WalkSummary { saw_indicator: bool }`：遇到全零块并正常结束时 `saw_indicator = true`，空流入结束（0 字节）时为 false。

2. `TarSource::build` 按「是否合法 tar」而不是「是否零成员」分类：

   | 情况 | 结果 |
   | --- | --- |
   | `walk_tar` 返回 `Ok`，有成员 | 正常树 |
   | `walk_tar` 返回 `Ok`，零成员且 `saw_indicator`（空 tar / 空 tar.gz） | 接受为空树 |
   | `walk_tar` 返回 `Ok`，零成员且非零块（gzip 包住 0 字节载荷） | 拒绝，非 tar |
   | `walk_tar` 返回 `Err`，已有成员或已见合法头 | 原样返回损坏/截断错误，不改报「单个 gzip 文件」 |
   | `walk_tar` 返回 `Err`，零成员、gzip 且首个头即非法/不足 512 字节 | 报「这是单个 gzip 文件，不是 tar 归档」 |

   实现上可在 `walk_tar` 内部或调用侧记录「已见合法头」，避免把「损坏的 tar」误诊为单个 gzip。

3. gzip 解压失败已在 `TarSource::open` 的 `io::copy` 映射为「gzip 解压失败（文件可能已损坏）」，保留该消息；不要在后续逻辑中把它改写成「单个 gzip 文件」。

4. 空归档写回：`update_entries_with_dirs` 对空 tar.gz 走 `rebuild`，`walk_tar` 零成员正常结束，追加写入成员并补两个零块；完成后仍为 gzip 容器。

**验收**

- 空 `.tar.gz`：`open` 成功、`scan()` 为空、可与空文件夹比较且不报错、写入成员后可读回；
- gzip 包 0 字节、gzip 包普通文本、gzip 包随机 1024 字节：均报「不是 tar 归档」，不 panic、不误识别；
- 截断 gzip、截断 tar、校验和错误的 tar：报损坏或截断错误，原容器字节不变。

## 三、S2：`.bak` 口径统一（F-CAP03-3）

**结论：不改写回代码，改验收与竞品文档口径。**

`archive.rs::persist_temp` 的成功路径是「原文件改名到隐藏备份 → 临时文件改名到目标 → 删除隐藏备份」，备份只作为替换期间的失败回滚保证，成功后删除；这与 zip / rar / 7z 一致。O2 验收原文「写回留 `.bak`」与实际行为相反，也容易让用户以为每次写回都多一个文件。

**同步修改**

- `docs/竞品对标.md` 第 116–121 行 O2：
  - 「写回先留 `.bak` 再重建」改为「同目录临时文件原子替换，替换期间保留隐藏回滚备份，成功后删除，不在用户目录留 `.bak`；界面写回仍可由撤销栈找回」；
  - 「验收」句里的「写回留 `.bak`」同步改为上述口径；
  - 第 20 行「写回前留 `.bak`」一句改为「写回原子替换、失败回滚」。
- `docs/开发任务清单.md` 的 CAP-03 已列「二选一并统一」，按本节选择落地。
- 测试追加「成功写回后目标目录不残留 `.<name>.fcmp-bak-*`」「失败后原容器字节不变」。

> 若产品坚持落盘 `.bak`，则必须改 `persist_temp` 为全局行为，会同时改变 zip / rar / 7z 的用户目录产物并影响大批测试，不推荐本轮做。

## 四、S2：用户文档与功能文档同步（F-CAP03-4）

1. 根 `README.md`
   - 状态表：归档当目录与归档写入两行加入 tar / tar.gz / tgz；
   - CLI `--dir` 示例补 `.tar.gz` 用例；
   - 「已知限制」目前写「`.tar`、`.gz`、`.bz2`、`.xz` 暂不支持，会明确报错」——删除 `.tar`/`.gz` 部分，改为：
     - 支持 `.tar`（ustar / V7 / GNU longname / pax `path`、`mtime`、`size`）与 `.tar.gz` / `.tgz`；
     - 不支持 `.bz2`、`.xz`；
     - 符号链接、硬链接、设备节点、FIFO 跳过不入树；
     - pax 的 `xattr`、ACL、稀疏文件不支持；
     - 写回会重新生成 gzip 容器，不保留原 gzip 头的文件名、注释、压缩级别等元数据；
     - 单个 `.gz` 不是 tar 归档，会报明确错误；
     - 写回为原子替换、失败回滚，不留 `.bak`。
   - 目录结构说明中 `fc-core/src` 列表补 `tarsource.rs` 的 tar/tar.gz 说明（如仓库结构清单已有归档条目则并入）。

2. `docs/功能/功能实现.md` E07
   - 实现范围加入 `.tar` / `.tar.gz` / `.tgz` 的 `TarSource`：手写 ustar + GNU `L` + pax 子集，纯 Rust `flate2`；
   - 代码位置补 `fc-core/src/tarsource.rs`；
   - 取舍写明上述限制、无 `.bak` 的原子替换语义、`.gz` 非 tar 的报错行为；
   - 补充对应测试文件 `crates/fc-core/tests/tar.rs`。

3. `docs/竞品对标.md` O2 状态中的证据列表同步测试数量与新增用例名称，不再只写 7 例。

## 五、S3：路径、目录大小与 pax size 加固（F-CAP03-6）

1. **`..` 与绝对路径**：`normalize_rel` 改为按 `/` 分段归一化，`""` 和 `"."` 跳过，`".."` 弹出上一级，弹出失败（越出根）直接返回 `InvalidData`，错误消息带原成员名；先按现有逻辑把 `\` 转 `/`（Windows 安全需要）。绝对路径按现有行为去掉前导 `/` 后作为相对路径，并在文档说明。
   - 读取侧：`walk_tar` 计算 `rel` 时用新函数，越界成员报错拒绝整个归档（比静默丢弃更安全）；
   - 写入侧：`write_header` / `rebuild` 再校验一次，拒绝 `..`、绝对路径和空路径，防止上层把非法相对路径写进容器。

2. **目录成员非零 size**：修复 `rebuild` 写目录时沿用原 `entry.size`、却不写载荷和填充，导致后续头错位的问题。
   - 读取时仍按头部 `size` 消耗并跳过目录载荷（兼容现实中畸形的旧归档）；
   - 暴露给 `RawEntry` 的目录 `size` 一律归零；
   - 重写时统一 `size = 0`，且目录不写载荷与填充。

3. **pax `size`**：`walk_tar` 读取常规成员时，若前置 pax 记录含 `size=`，用其覆盖头部 12 字节里的大小（对超 8 GiB 记录尤其必要）；解析失败按损坏归档报错。扩展头自身的长度仍用头部字段。处理完当前成员后清理 pax 表，避免串到下一个成员。

4. **大尺寸写入**：`write_octal` 目前对超字段容量的数值静默截断。增加 `write_number`：八进制容量内（12 字节字段即 `<= 0o77777777777`）沿用八进制，超出时按 GNU base-256 写入；与 `parse_number` 已有的 base-256 读取对应。至少补 `write_number` 的纯函数边界测试；若暂不实现，必须返回明确错误，不得静默写错大小。

## 六、S3：测试矩阵（F-CAP03-5 / F-CAP03-6）

在 `crates/fc-core/tests/tar.rs` 现有 7 例基础上新增（测试名建议）：

| 测试 | 断言 |
| --- | --- |
| `empty_tar_gz_opens_as_empty_tree` | 空 `.tar.gz` 扫描为空、与空目录一致、可继续写入并读回 |
| `gzip_of_zero_bytes_is_not_an_archive` | 报「不是 tar 归档」 |
| `gzip_of_random_bytes_is_not_an_archive` | 报「不是 tar 归档」 |
| `truncated_gzip_reports_corruption_and_keeps_original` | 写回失败返回错，原文件字节完全不变 |
| `long_non_ascii_names_round_trip` | 长中文 basename、纯非 ASCII、恰好 100/101 字节、可拆 prefix 的中文路径均往返一致 |
| `tgz_is_read_and_rewritten` | `.tgz` 读取、替换成员、读回、仍为 gzip |
| `parent_dir_escape_members_are_rejected` | 手工构造 `../evil`、`a/../../b` 的 tar，打开报路径越界 |
| `directory_with_nonzero_size_rewrites_as_valid_tar` | 手工构造 `size>0` 的目录头，重写后目录 size 为 0，系统 tar 可列出且成员可读 |
| `pax_size_overrides_header_size` | 手工构造 pax `size=` 成员，按 pax 大小读取 |
| `plain_gz_route_reports_clear_error` | `compare_dirs(&single_txt_gz, &folder)`（或 `open_source`）报明确错误，不 panic |
| `successful_rewrite_leaves_no_bak_sidecar` | 写回成功后目录无 `*.fcmp-bak*` 残留 |
| `write_number_uses_base256_past_octal_limit` | 纯函数边界：最大值用八进制、最大值 +1 用 base-256 |

手工 / 集成核验：

- `cargo test -p fc-core --test tar`；
- 用 `fcmp --dir <folder> <archive.tar.gz>` 走目录比较、打开成员、保存后重读；
- 系统 `tar -tzf` 检查写回后的 `.tar.gz`；
- 回归 `cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all --check`。

## 七、提交顺序与完成标准

1. **提交 A（阻断项）**：`truncate_utf8` + `write_ustar` 不变量 + 头部校验与 `WalkSummary` + 空归档分类；配套中文长名、空 tar.gz、非 tar gzip、截断保护测试。→ 关闭 `F-CAP03-1`、`F-CAP03-2`。
2. **提交 B（边界加固）**：`normalize_rel` 越界拒绝、目录 size 归零、pax `size`、`write_number`；配套手工归档测试。→ 关闭 `F-CAP03-6`。
3. **提交 C（口径与文档）**：`.bak` 文案、README、E07、O2 证据与用例列表；补 `.tgz`、`.gz` 路由、无残留备份测试。→ 关闭 `F-CAP03-3`、`F-CAP03-4`、`F-CAP03-5`。

**完成标准**：三类 tar 扩展名均可列出、比较、按需写回；任何成员名和边界输入不再 panic；非法归档产生可读错误且原文件不变；文档描述与实现一致；`fmt` / `clippy` / 全量测试全绿；开发提交后在验收报告中按 `F-CAP03-1`–`6` 逐条回填证据与复验结论。
