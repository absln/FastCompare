# fcmp

跨平台文件对比工具，开源 + 自用。Rust 引擎负责解析与差分，Tauri 2 + Vue 3 + TypeScript 负责界面。

> 本项目全部功能自研，不反编译、不复制任何商业软件（如 Beyond Compare）的代码、资源与界面，也不读取其私有格式。

## 当前状态（M0）

| 能力 | 状态 |
| --- | --- |
| 文本逐行对比、忽略空白 / 大小写 / 空行 | ✅ |
| 编码探测：UTF-8、UTF-8 BOM、GBK / GB18030、UTF-16 LE·BE | ✅ |
| 换行符归一（CRLF / LF / CR） | ✅ |
| 二进制比较：首个差异偏移、差异字节与块数 | ✅ |
| 大文件 mmap + 行索引 | ✅ |
| CLI（文本 / JSON 报告 / 退出码） | ✅ |
| Tauri + Vue 3 双栏界面：虚拟滚动、两侧行号对齐、跳到首处差异 | ✅ |
| 行内字符级高亮（改动行内精确标出变了哪些字） | ✅ |
| 目录比较：文件夹 ↔ 文件夹、文件夹 ↔ 归档、归档 ↔ 归档 | ✅ |
| 归档当目录：zip / jar / war / apk（含 docx / xlsx / pptx）、rar、7z | ✅ |
| 目录视图：双栏对齐树、大小 / 修改时间、四态着色、次要差异（仅时间不同） | ✅ |
| 查看模式：全部 / 差异（含 10 种筛选项）/ 相同 / 结构 / 次要 | ✅ |
| 名称过滤（`-*.pyc`、`-node_modules`、`*.rs`）、展开 / 折叠、双击打开文件对 | ✅ |
| 目录同步 | 计划中（M5） |
| Word(.docx)、Excel(.xlsx)、图片对比视图 | 计划中（M2–M4） |
| 三方合并 | 计划中（M6） |
| 文件管理器右键菜单 | 计划中（M7） |

`.doc` / `.xls` 等旧格式与任意二进制文件一律走二进制比较，不做结构解析。

## 构建

```bash
cargo test --workspace          # 引擎测试
cargo build --release -p fcmp   # CLI
```

界面：

```bash
cd fc-gui
pnpm install
pnpm build        # vue-tsc 类型检查 + vite 打包
pnpm tauri dev    # 开发运行（需要 WebView2 / 系统 WebView）
```

打成可独立运行的 exe（不依赖 dev server）：

```powershell
pnpm --dir fc-gui build
cargo build --release --features custom-protocol `
  --manifest-path fc-gui/src-tauri/Cargo.toml
# 产物：fc-gui/src-tauri/target/release/fcmp-gui.exe
```

`--features custom-protocol` 不能省：缺了它二进制仍指向 `http://localhost:1420`，启动后只会显示「localhost refused to connect」的空页面。

也可以直接带上两个文件路径启动，省去手动选择：

```powershell
fcmp-gui.exe corpus\demo_a.txt corpus\demo_b.txt
```

## CLI

```
fcmp <left> <right> [--mode auto|text|bin]
                    [--whitespace none|trailing|all]
                    [--ignore-case] [--ignore-blank]
                    [--context N] [--json] [--stats-only]

fcmp <left> <right> --dir [--json] [--stats-only]
```

退出码：`0` 一致、`1` 有差异、`2` 出错，可直接用于 CI。

```bash
fcmp a.txt b.txt --context 2
fcmp a.txt b.txt --json > report.json
fcmp a.dat b.dat --mode bin
fcmp ./old ./new --dir
fcmp ./old ./new.zip --dir          # 归档被当作目录展开比较
```

JSON 报告字段：`mode`、`left`/`right`（路径、大小、行数、编码、换行符）、`stats`（added / removed / changed / hunks）、`hunks`（每块的 `tag` 与左右起止）。

## 界面

工具栏从左到右：视图切换（文件 / 目录）、查看模式、名称过滤、全部展开 / 折叠、交换左右、重新比较、深浅主题。

目录视图的查看模式与「差异」下拉里的筛选项：

| 模式 | 含义 |
| --- | --- |
| 全部 | 整棵树 |
| 差异 | 一切有差异的项，含只在单侧存在的孤立项 |
| 差异（不含孤立项） | 两侧都存在但内容不同 / 类型不同 |
| 孤立项 | 只在左侧或只在右侧 |
| 左侧较新 / 右侧较新 | 内容相同，时间戳不同，并指明哪边更新 |
| 左侧较新 + 左侧孤立 等 | 上述两类合并 |
| 相同 | 内容与时间都一致 |
| 结构 | 只看目录骨架，不含文件 |
| 次要 | 仅时间戳不同（内容一致） |

过滤框按项目名匹配，空格分隔多个条件：`*.rs` 是包含，前缀 `-` 是排除，支持 `*` / `?` 通配。排除一个文件夹会连同整棵子树一起隐藏，例如 `-node_modules -*.pyc`。

键盘：上下键移动选中行，回车折叠 / 展开目录；双击两侧都存在的文件会切到文件视图直接比对。

## 性能基准

```powershell
cargo build --release -p fcmp
powershell -File scripts/bench.ps1 -SizeMB 200
```

脚本会生成一对日志文件（右侧在开头插入一行，导致后续所有行位移）并测量耗时与峰值内存。这是最坏情况：一行插入让整份文件的每一行都移位。

实测（本机，release，日志文本每行约 150 字节）：

| 场景 | 耗时 | 峰值内存 |
| --- | --- | --- |
| 文本对比 255 MB / 160 万行 | 0.75 s | 750 MB |
| 文本对比 1 GB / 660 万行（首行插入） | 2.7 s | 2.4 GB |
| 二进制对比 1 GB | 1.3 s | — |

## 目录结构

```
crates/fc-core     引擎：编码探测、行索引、差分、二进制比较、目录/归档比较
crates/fc-cli      fcmp 命令行
fc-gui             Tauri 2 外壳 + Vue 3 前端
fc-gui/src-tauri   命令层（compare_files / get_rows / compare_dirs / take_pending_pair）
scripts            语料生成与基准脚本
corpus             测试样本
```

## 设计要点

- **前端不加载整份文件**：正文与差异都留在 Rust 侧，界面按可视窗口取行（`get_viewport`）。这是大文件仍能滚动的关键。
- **单一表示**：所有文本先归一为 UTF-8 字节，行索引基于字节偏移，界面与差分只面对一种编码。
- **二进制兜底**：含 NUL 或解析失败即进二进制视图，不弹解析错误。
- 归档即目录：目录比较先各自扫描成扁平清单（`rel`、类型、大小、修改时间），再做差分。文件夹、zip、rar、7z 走同一条路径，所以「文件夹 ↔ zip」「zip ↔ rar」不需要特例；新增格式只要实现一个 `Source`。
- **时间只当参考，不当判定**：内容相同但时间戳差 2 秒以上才标「次要差异」，避免复制文件产生的毫秒噪声把整棵树染成紫色。rar / 7z 解包后时间信息丢失，这两列的修改时间留空，也永不参与判定。
- **相同子树折叠**：内容完全一致的子目录在构建时就折叠成一行并记录条目数，大目录下界面行数不会爆炸。

## 已知限制（M1 / M4）

- 差分内存仍是短板：去掉归一化键的快速路径后，1 GB 文件峰值从 3.0 GB 降到 2.4 GB，但离「1 GB ≤ 300 MB」还很远。下一步要换成 xdiff 式「哈希锚点 + 只对变化区间做 Myers」，才可能压到文件大小量级。
- 界面目前只有文本、目录两种视图；Word、Excel、图片的专用视图在后续里程碑补。
- 归档当目录支持：zip 系（zip / jar / war / apk，以及同为 zip 容器的 docx / xlsx / pptx）、RAR（1.5–5，含多卷与自解压）、7z。`.tar`、`.gz`、`.bz2`、`.xz` 暂不支持，会明确报错。
- 加密归档只报「可能已加密」，不做解密。
- rar / 7z 走「解包到临时目录再比较」：磁盘占用约等于解压后大小，比较结束后临时目录自动删除；超大归档请留足空间。
- 修改时间只有本地文件夹和 zip 才有（zip 用本地时区还原 DOS 时间，2 秒精度）；rar / 7z 解包后时间丢失，界面上留空，也不参与「较新 / 次要」判定。
- 目录比较是单线程 I/O，10 万文件以上的大目录会偏慢；条目上限 20 万，超过会截断并标记。
- 未做增量刷新：外部修改文件后需重新比较。

## 许可

MIT。见 [LICENSE](LICENSE)。
