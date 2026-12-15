# GPUI 界面（fcmp-gpui）

原生 Rust 界面，唯一界面（早期那套 Tauri + Vue 3 界面在 r24 移除，源码留在 git 标签 `tauri-final`），和 CLI 共用 `fc-core` 引擎，不经过 WebView。目标是把「大目录 + 深层目录」这条路径做成不再依赖前端渲染和递归栈的稳定实现。

## 组成

| crate | 二进制 | 作用 |
| --- | --- | --- |
| `crates/fc-core` | — | 扫描、目录比较、文本差分、编码探测（界面与 CLI 共用） |
| `crates/fc-cli` | `fcmp` | 命令行 |
| `crates/fc-app` | `fcmp-gpui` | GPUI 界面 |

`crates/fc-app` 内部刻意分层，方便换渲染器或加测试：

- `src/main.rs`：GPUI 视图、事件、后台任务（薄壳）
- `src/model.rs`：把引擎结果转成界面行（目录树行、逐行差异行），带单元测试
- `src/fileview.rs`：按文件类型挑选视图（文本 / Word / 表格 / 图片 / 十六进制），带单元测试
- `src/ops.rs`：复制 / 移动 / 删除 / 新建 / 重命名与撤销、重做两个栈（删除前先备份到 `%TEMP%\fcmp-undo`，账本落 `%APPDATA%\fcmp\ops-journal.json`），带单元测试
- `src/store.rs`：会话记忆（`%APPDATA%\fcmp\session.json`）
- `src/dpi.rs`：进程级 DPI 感知，避免 200% 缩放下的模糊与坐标错位

## 构建与运行

```bash
cargo build --release -p fcmp-gpui
./target/release/fcmp-gpui.exe <左侧> <右侧> [要直接打开的相对路径]
```

- 两个参数：启动即开始比较。
- 第三个参数：扫描完成后自动展开祖先目录并选中该文件，直接把内容差异摆出来（便于截图和脚本化验收）。
- 不带参数：恢复上一次的两侧路径和选中文件；没有历史就手填。

## 已实现

- 应用图标：`crates/fc-app/assets/fcmp.ico`（16–256 共 9 档）由 `build.rs` 编进 exe 资源，任务栏、Alt-Tab、资源管理器、快捷方式都显示它；源图 `crates/fc-app/assets/app-icon.png` 与它同源（见「应用图标」）
- 标题栏：自绘 32px 标题行（◆ + 「fcmp · 文件与目录比较」+ 最小化 / 最大化 / 关闭），拖动与双击最大化跟原生一致，明色主题下不再有深色系统标题条（见「自绘标题栏」）
- 比较标签页：顶部一行标签，可同时开多个比较（`+` 新建，`×` 或鼠标中键点标签关闭，点标签切换）；标题取两侧目录名，如「a ↔ b」
- 会话管理：右上「会话 N」打开面板，可「保存当前比较」（起个名字，回车即存；同一对路径重复保存视为更新，星标保留），点条目在新标签里重开，`×` 删除；主页的会话列表另有 `★` 置顶与 `✎` 改名；全部存在 `%APPDATA%\fcmp\session.json`，和「上次比较」共用一份文件
- 会话记忆：成功比较后写入 `%APPDATA%\fcmp\session.json`，下次不带参数启动直接回到上次的两侧路径与选中文件
- 顶部标签栏「目录 / 文件」：切换主区域；未选中文件时「文件」灰掉
- 目录视图：左右两栏对齐表格，两侧各有「名称 / 大小 / 修改时间」表头；左侧独有的行右侧留空，反之亦然；行首标记按结论变化（`≠` 差异、`−` 仅左、`+` 仅右、`=` 相同、`~` 细节差异）
- 筛选下拉「筛选：全部 ▾」：全部 / 仅差异 / 仅独有 / 仅左边独有 / 仅右边独有 / 左边最新 / 右边最新 / 仅相同，带 ✓ 标记当前项；旁边是过滤框（gitignore 语法：`*` `?` `**`、行首 `/` 锚定、行尾 `/` 只匹配目录、`!` 取反，空格分隔多条规则，后写覆盖先写；命中行自动保留祖先目录），右侧显示当前行数
- 目录工具栏「展开一层 / 全部折叠 / 刷新 / 交换」：展开把列表里可见的目录各展开一级，折叠清空展开状态，刷新重扫整对目录，交换左右互换后重扫
- 行操作条：`复制 →` `移动 →`（点左半栏）或 `← 复制` `← 移动`（点右半栏），只给一个方向；另有 `删除` `预览` `撤销` `重做`（都显示动作名，`Ctrl+Z` / `Ctrl+Y` 等价，栈存在磁盘上，重启仍在）
- 预览浮层：目录行按选中项直接预览文件内容（二进制显示提示），Esc 关闭
- 文件视图按类型自动分派：
  - 文本（含 `.txt/.md/.json` 等）：整宽左右并排逐行差异，行号 + `+`/`-` + 整行底色，默认分段显示
  - Word（`.docx`）：按段落并排对齐，统计「左 N 行 / 右 M 行 · 删除 / 新增」
  - 表格（`.xlsx`）：按单元格地址逐行列出「左侧值 / 右侧值 / 相同·不同」，合并单元格与公式已计入
  - 图片：左右并排显示原图，附格式、尺寸、字节数
  - 其它二进制：十六进制并排（偏移 + 左右字节 + ASCII），`← 上一段` / `下一段 →` / `跳到下一处差异`
- 分段显示：差异行前后各留 3 行上下文，中间的相同行折成一条「⋯ N 行相同，点击展开」，点一下就地展开；工具栏「分段」可整体关掉，「收起展开的 N 段」复原
- 行内字符级高亮：成对的「删一行 + 增一行」交给 `fc_core::inline` 做字符级差分，改动的那几个字再加一层底色，长行与超长文件自动退回整行标记
- 文件工具栏（文本类视图）：`全部 / 仅差异 / 仅相同` 行过滤并显示当前行数、`分段` 与 `行号` 开关、`↑ 上一处` / `↓ 下一处`（也可 `Ctrl+P` / `Ctrl+N`，在当前列表里跳，滚到视野中央；当前文件再没有差异时自动跳到下一对 / 上一对有差异的文件，落地后滚到首处 / 末处差异）、`整份 → 右` 或 `整份 ← 左`（按选中的那半栏只给一个方向，复用撤销栈，可 Ctrl+Z）、`刷新`、`交换`
- 语法着色：按扩展名判定语言（Rust、C 系、JS/TS、Python、Shell、JSON、TOML、YAML、HTML/XML、CSS、Markdown、SQL），逐行着色关键字 / 字符串 / 注释 / 数字 / 类型 / 宏；状态栏有「着色开 / 着色关」开关，右侧「自动（Rust）▾」下拉可手动指定语言（自动 + 12 种）
- 右键菜单：目录行右键弹出「打开比较 / 预览内容 / 复制到右侧 / 移动到右侧 / 复制到左侧 / 移动到左侧 / 删除（可撤销） / 复制路径 / 在资源管理器中显示 / 选为左侧比较 / 与此比较（新标签）」，`Esc` 或点空白关闭；另可用空格键完成同样的 Compare to 流程
- 归档当目录：路径框 `🗜` 选 zip / rar / 7z（也认 jar / apk / war / docx / xlsx / pptx），归档和目录、归档和归档都能当目录比较；归档内的文本成员可以逐行比较，二进制成员按字节做十六进制并排；归档写操作（成员保存、复制 / 移动 / 删除 / 新建 / 重命名）走容器重写，带进度与取消
- 路径输入（点击进入编辑，Tab 切换左右，Esc 退出编辑，回车比较），每侧另有 `↑` 回到上一层目录（盘根置灰）、`📁` 系统文件夹对话框选目录、`🗜` 选归档（zip / rar / 7z / jar / apk / war / docx / xlsx / pptx）当目录一侧；改完路径且两侧都有值时直接重新比较
- 浅层先出 + 后台全量：先出首层，随后补全统计，界面始终可操作
- 目录按需展开、四态着色、大小与「N 项」提示、选中高亮
- 键盘操作：↑ / ↓ 移动光标，回车展开目录或打开文件，空格 = Compare to（第一次记住当前行，再按空格和另一行开新比较标签；同一行再按一次取消），Esc 依次退出预览 / 编辑 / 文件视图
- 点击：行整行可点（不只是文字），按下即选中；目录行按下展开/收起；同一次物理点击会被去重，避免展开又立刻收起
- 诊断：设置环境变量 `FCMP_DEBUG_EVENTS=1` 后再启动，鼠标事件会追加到 `%TEMP%\fcmp-gpui-events.log`
- 状态行：两侧条目数、耗时、相同 / 不同 / 仅左 / 仅右

目录视图（多标签 + 筛选条 + 过滤框 + 操作条）：

![GPUI 目录视图](images/gpui-dir.png)

文本差异（左右并排逐行）：

![GPUI 文本视图](images/gpui-file.png)

Rust 文件：语法着色 + 行内字符级高亮（右 12 行只有「合计」两个字是新增的）：

![GPUI 语法着色与行内高亮](images/gpui-syntax.png)

文件工具栏：行过滤（全部 / 仅差异 / 仅相同）、行号开关、上一处 / 下一处差异、整份复制到对侧、刷新：

![GPUI 文件工具栏](images/gpui-toolbar.png)

只看差异（行数随之从 20 行变成 6 行）：

![GPUI 仅看差异](images/gpui-toolbar-diff.png)

分段显示（默认）：差异块之间只留 3 行上下文，其余折成「⋯ N 行相同」：

![GPUI 分段显示](images/gpui-sections.png)

目录筛选下拉（8 项，当前项打 ✓）：

![GPUI 筛选下拉](images/gpui-filtermenu.png)

右键菜单：

![GPUI 右键菜单](images/gpui-menu.png)

会话面板（保存 / 重开 / 删除）：

![GPUI 会话面板](images/gpui-sessions.png)

Word 段落对齐：

![GPUI Word 视图](images/gpui-word.png)

表格单元格差异：

![GPUI 表格视图](images/gpui-sheet.png)

图片并排：

![GPUI 图片视图](images/gpui-image.png)

二进制十六进制：

![GPUI 十六进制视图](images/gpui-hex.png)

两个 zip 当目录比较（操作条上带「归档可写」徽标）：

![GPUI 归档当目录](images/gpui-archive.png)

归档里的文本成员逐行比较：

![GPUI 归档内文本比较](images/gpui-archive-file.png)

过滤框的 gitignore 语法（`*.rs !lib.rs` → 只剩 `main.rs`）：

![GPUI gitignore 过滤](images/gpui-filter-gitignore.png)

跨文件跳差异（`note.txt` 里看完后自动跳到下一个有差异的 `pic.png`）：

![GPUI 跨文件跳差异](images/gpui-jumpfile.png)

着色语言下拉（自动 + 12 种，当前项打 ✓）：

![GPUI 语言下拉](images/gpui-langmenu.png)

双栏内联编辑：双击某一侧的行进入编辑，改完 `Enter` 确认、`Esc` 取消，`Ctrl+S` 写回磁盘：

![GPUI 内联编辑](images/gpui-edit.png)

- 编辑中的那一格加蓝色底和 2px 光标块，行号转琥珀色表示「这一行被改过但还没保存」。
- 文件工具栏右侧出现「未保存 N 行 · 保存 Ctrl+S · 放弃」，点「保存」会先备份原文件到 `%TEMP%\fcmp-undo\<时间戳>-<文件名>` 再按原换行符（CRLF/LF）与原文件末尾是否有换行重写回去。
- 行级增删见下一节（插行 / 删行）；归档里的成员一样能编辑保存：`Ctrl+S` 时读出整份成员、套上改动、整份写回容器。

标签页与展开状态：每个开着的比较标签页（两侧路径、选中的文件、展开过的目录）都写进 `%APPDATA%\fcmp\session.json`，不带参数启动时原样摆回来。

![GPUI 重启后恢复标签页](images/gpui-restore-tabs.png)

归档里的二进制成员按字节做十六进制并排，翻页与「跳到下一处差异」同样可用：

![GPUI 归档内二进制并排](images/gpui-archive-hex.png)

三方合并：基准 / 左 / 右三份文件按行合并，冲突块并排显示三栏，逐个选「用左 / 用右 / 用基准 / 留标记」，最后另存为一个新文件。

![GPUI 三方合并](images/gpui-merge.png)

## 目录操作：新建 / 重命名 / 回收站 / 多选

操作条上的「新建」「重命名」与右键菜单里的「在此新建文件夹…」「重命名…」「删除到回收站」都能用；快捷键 `Ctrl+Shift+N` 新建、`F2` 改名，输入框回车确定、`Esc` 取消，`Ctrl+Z` 撤销新建（删掉那个目录）或改名（改回原名）。回收站删除不进撤销栈，因为能在资源管理器里还原。

![GPUI 新建文件夹输入框](images/gpui-newfolder.png)

行多选：`Ctrl` 点逐行加选、`Shift` 点整段选、`Ctrl+A` 选全部文件，操作条右侧显示「已选 N 项 · 最后一个 …」，复制 / 移动 / 删除对整批生效，逐条执行后统一汇报。

![GPUI 多选与批量操作](images/gpui-multi.png)

## 差异行右键：整段写回对侧

文件视图右键任一差异行，菜单会显示「左侧 · 第 N 行」，可以把这一整段差异写到另一侧（行数可变，纯新增 / 纯删除也能搬），也可以只编辑这一行或复制这一段文本。写回前原文件备份到 `%TEMP%\fcmp-undo`，并按原换行符重写。

![GPUI 差异行右键菜单](images/gpui-line-menu.png)

## 外部改动自动重新比较

目录页每 2 秒探一次两侧根目录和选中文件的 size+mtime，外部新增 / 修改 / 删除后自动重扫，展开状态与选中行都保留；正在内联编辑时暂停探测，避免冲掉未保存的行。`FCMP_NO_WATCH=1` 关掉。

![GPUI 外部改动后自动重扫](images/gpui-autorefresh.png)

## 图片：并排 / 叠加 / 热力图

图片视图顶部一排 chip 切换三种看法。叠加把左侧半透明压在右侧上，直接看两版哪里错位；热力图逐像素比较，差异按「蓝 → 黄 → 红」上色、相同处压暗，并报出「N 个像素不同」。尺寸不一致时明确提示而不是硬叠。

![GPUI 图片叠加](images/gpui-overlay.png)

![GPUI 图片差异热力图](images/gpui-heat.png)

## 全部展开与撤销 / 重做

目录工具栏现在有三个展开按钮：「全部展开」沿树广度优先展开，最多 400 个目录（超过时状态行会说明），「展开一层」只展开当前可见的一层，「全部折叠」清空。

![GPUI 全部展开](images/gpui-expand-all.png)

操作条在「撤销 …」后面多一个「重做 …」，两个按钮都带动作名。`Ctrl+Z` 撤销、`Ctrl+Y`（或 `Ctrl+Shift+Z`）重做；新动作会清掉重做分支。两个栈写进 `%APPDATA%\fcmp\ops-journal.json`，**重启以后仍然有效**：上一轮删掉的条目，下次启动照样能撤销回来，撤销完还能再重做——备份留在 `%TEMP%\fcmp-undo`，只有备份被外部清掉时对应的一步才会失效。

![GPUI 重启后撤销与重做](images/gpui-undo-redo.png)

## 归档写入（zip / rar / 7z）

归档不再只读。`crates/fc-app/src/archive_ops.rs` 负责读成员 / 读子树 / 写出子树 / 整份重写，`fc_core::archive::update_archive_entries_with_dirs` 负责真正重建容器（先写临时文件，成功才替换，中途取消或失败原归档不动）。

操作条在归档比较时右侧多一个「归档可写 · l.zip zip + r.zip zip」徽标，写操作按这几条走：

| 操作 | 行为 |
| --- | --- |
| 成员保存 `Ctrl+S` | 读出整份成员 → 套上改过的行 → 整份换回成员；行号、换行风格、末尾换行照旧 |
| 差异段整段写回 | 同一套「读出 → 换掉这一段 → 整份写回」，行数可变 |
| 整份复制（文件工具栏） | 归档 ↔ 归档、归档 ↔ 目录都行；目标是归档就写同名成员，目标是目录就落盘 |
| 复制 / 移动（行） | 目标归档时读来源子树（目录也行）一次性写进去（同名先删）；来源归档时先取出再删；「移动到归档」只有在归档写成功后才删来源目录里的那几项 |
| 删除 / 回收站 | 归档成员直接重写掉（归档没有回收站），可 `Ctrl+Z` 撤销；目录侧照旧走回收站 |
| 新建 / 重命名 `F2` | 容器内建目录头、改整棵子树的名字；重名、父级不是目录都会拦下来 |

每次重写前先把整个容器备份进撤销栈（`%TEMP%\fcmp-undo`），所以归档的写操作和目录一样能 `Ctrl+Z` 撤销、`Ctrl+Y` 重做，撤销栈依旧跨重启（`%APPDATA%\fcmp\ops-journal.json`）。多选批量时同一侧的多行合成一件作业，只重写一次容器。

写入在后台线程里跑，操作条上是一条进度：`归档内新建 进度目录 0/4（0%）· 1.9s` 加一个「取消」。取消后引擎丢掉临时容器，原归档字节不变（`FCMP_DEBUG_ARCHIVE_CANCEL=900` 可复现，SHA256 前后一致）。

![GPUI 归档写入进度](images/gpui-archive-progress.png)

写完立刻重扫，新成员就出现在树里：

![GPUI 归档写入完成](images/gpui-archive-write.png)

三种容器都实测过：zip 用系统里现成的样本；rar 与 7z 用 `cargo run -p fc-core --example archive_fixture -- <目录> rar|7z` 现造一对样本（两边 README.md 与 src/main.rs 不同、docs 下各有独有文件、外加一个空目录 `empty/`），然后在窗口里跑「成员编辑保存」与「新建目录」，再关掉重开确认内容真的进了容器。

顺带修掉两个只有拿真样本跑才会露出来的问题：rar 里的空目录成员原先读不出来（解包时只处理文件，新建的空目录看着像没写进去），7z 重写时会把原有的空目录丢掉（`sevenz-rust` 0.6 写回时把「非反项」位集写反，读回来把目录当成 anti 项过滤了）。

![rar 归档里新建目录](images/gpui-archive-rar.png)

![7z 归档里的文本成员改完保存，重开仍在](images/gpui-archive-7z.png)

## 行级增删（插行 / 删行）

编辑某一行时，除了 `Enter` 确认、`Esc` 取消，还能改行数：

| 按键 / 入口 | 行为 |
| --- | --- |
| `Ctrl+Enter` | 先把这一行改成输入框里的文本，再在它下方插一个空行，光标直接落到空行上接着打字 |
| `Ctrl+Shift+K` | 删掉这一行（输入框里没确认的内容一并丢掉） |
| 行右键「在左侧 / 右侧这一行下方插一行」「删掉左侧 / 右侧这一行」 | 同一件事，不用先进编辑态 |

插行 / 删行立即落盘（原文件先备份到 `%TEMP%\fcmp-undo`），读写盘走的是和「整段写回」同一条路，所以：

- 归档成员照样能插能删：读出整份成员、改行数、整份写回容器，带进度条；
- 其它行上还没保存的改动会跟着挪位（插行后往下错一行、删行后往上错一行），不会写到错行上；
- 写完自动重读，`分段` / `行号` 与展开状态不变。

![GPUI 插行后停在新的空行上](images/gpui-row-insert.png)

![GPUI 删掉一行](images/gpui-row-delete.png)

## 明色主题

顶栏右侧的「明色 / 暗色」按钮整窗换主题，选择写进 `%APPDATA%\fcmp\session.json`，下次启动照旧。

实现上不在每个控件上配色：`crates/fc-app/src/theme.rs` 把整窗颜色统一过一遍——暗色原样返回，明色把 HSL 的亮度翻过来（近黑的底变近白、近白的字变近黑），色相和饱和度不动。所以语法着色的关键字紫、字符串绿、差异行的红绿底都会一起变成白底上的深色版本，不会出现「一块白一块黑」。

![GPUI 明色主题 · 目录比较](images/gpui-theme-light-dir.png)

![GPUI 明色主题 · 文件比较](images/gpui-theme-light-file.png)

## 桌面集成（单实例 + 资源管理器右键）

**单实例**：`crates/fc-app/src/instance.rs` 里第一个窗口绑一个本机端口，端口号写在 `%TEMP%\fcmp-gpui.port`。之后再启动 `fcmp-gpui` 时，它把命令行里的路径通过端口交给已经在跑的那个窗口，自己直接退出——连点几下也只留一个窗口，路径按顺序变成新的比较标签。端口文件过期（上次是崩的）连不上就照常开新窗口，不会卡住。

**资源管理器右键**：顶栏「加右键菜单」一键装 / 卸，只写 `HKCU\Software\Classes\{*,Directory,Drive}\shell`，不需要管理员权限，也不碰系统其它位置。装好以后：

- 「用 fcmp 设为左侧比较项」→ `fcmp-gpui --left "<路径>"`，记下左侧；
- 「与 fcmp 左侧比较项比较」→ `fcmp-gpui --with "<路径>"`，和左侧配对开比较。

第二个动词在没有左侧时没意义，所以默认用 `LegacyDisable` 藏着，埋下左侧（界面里「选为左侧比较」也算）才出现。窗口在跑的时候这两下都变成一次转发，不新开窗口。

![GPUI 右键菜单已装 + 第二个实例把比较递进新标签](images/gpui-desktop-integration.png)

## 应用图标

![fcmp 应用图标](images/fcmp-icon.png)

图标源图 `crates/fc-app/assets/app-icon.png`（深色圆角底，左绿右红两块行条），由它派生 `crates/fc-app/assets/fcmp.ico`（16 / 20 / 24 / 32 / 40 / 48 / 64 / 128 / 256，PNG 压缩条目）与 `fcmp.png`。

编进去的方式是在 `crates/fc-app/build.rs` 里用 `winresource` 加图标资源：

```rust
let mut res = winresource::WindowsResource::new();
res.set_icon("assets/fcmp.ico");
res.compile();
```

选资源而不是运行时设窗口图标，是因为 gpui 的 Windows 后端建窗口类时就用 `LoadImageW(GetModuleHandleW(None), 1, ...)` 取模块里的第一个图标组（`platform/windows/platform.rs` 的 `load_icon`），任务栏与 Alt-Tab 也读窗口类图标。资源在，窗口和任务栏就自动有图标，不用额外代码。`build.rs` 里编译失败只打一条 `cargo:warning`，不会让构建整体挂掉（没有 rc.exe 的机器仍能出无图标的 exe）。

标题栏里那个 ◆ 是刻意留的文字标记，和图标里的双面板不是同一套图形：32px 高的标题行里塞位图要么模糊要么占位，◆ 用强调色反而更干净。

## 自绘标题栏

系统标题栏的颜色由 DWM 按系统外观来画，跟窗口里的明色 / 暗色无关，所以在明色主题下顶上始终压着一条深色标题条。解决方式是不让系统画它：

- `main()` 里 `TitlebarOptions { appears_transparent: true, .. }`，Windows 建窗时就不带 `WS_CAPTION`；
- `Fcmp::title_bar` 自己画一条 32px 高的标题行：左侧 ◆（强调色）+「fcmp · 文件与目录比较」，右侧最小化 / 最大化 / 关闭三个 46px 宽的按钮，颜色统一走 `rgb()`，因此跟着主题一起翻；
- 左边整块是拖动区，挂 `WindowControlArea::Drag` + `start_window_move`；三个按钮挂 `WindowControlArea::Min/Max/Close` 交给系统处理——双击标题区最大化、任务栏预览、Aero Snap 都跟原生一致；
- 按钮另外留了客户端 `on_mouse_down` 兜底（`minimize_window` / `zoom_window` / `remove_window`），万一某处控制区没生效，点下去照样能用；
- 关闭按钮的 hover 用固定红 `#e81123` + 白字，不参与明色翻转，保持「关窗」的通用语义。

窗口比原来矮了 28px（原来那条系统标题栏），内容区尺寸不变。

![GPUI 明色主题 · 自绘标题栏](images/gpui-titlebar-light.png)

## 工具栏（按比较对象换按钮组）

参照 Beyond Compare 4 的做法：**顶部只有一条工具栏**，左边是"当前比什么"，右边是"对这个比较能做什么"，按钮组随比较对象切换，而不是把所有按钮平铺出来。

窗口从上到下的行序固定为：

| 行 | 高 | 内容 |
| --- | --- | --- |
| 标题栏 | 32 | ◆ + 标题 + 最小化 / 最大化 / 关闭 |
| 标签栏 | 30 | 多个比较会话，`+` 新建 |
| 路径行 | 约 40 | 左右两个路径框 + 上一层 / 选文件夹 / 选归档 + 「比较」+ 交换 |
| 工具栏 | 42 | 视图切换 ｜ 按视图变化的按钮组 ｜ 右端状态文字 |
| 内容 | 剩余 | 目录树 / 文件双栏 / 合并三栏 |

工具栏最左是三个视图按钮（目录 / 文件 / 三方合并），后面才是该视图的动作：

- **目录比较**：显示范围下拉（全部 / 仅差异 / 仅相同 …，带漏斗图标）→ 名称过滤框 → 全部展开 / 全部折叠 / 重新比较 / 交换 → **只朝一个方向的复制 / 移动** → 新建文件夹 / 重命名 / 删除到回收站 / 预览 → 撤销 / 重做；归档当目录比较时补一个「归档可写 · 左侧」徽标，后台写归档时同一行显示进度。
- **文件比较**：文件名 + 类型徽标 → 上一处 / 下一处 → 全部 / 仅差 / 仅同（这三项是模式名，保留文字）→ 分段 / 行号 / 语法着色三个开关（按下时底色变亮）→ 语言下拉 → N 段收起 → 整份复制 / 重新读取 / 交换 → 有未保存编辑时补「未保存 N 行」+ 保存 / 放弃。
- **三方合并**：一行说明文字 + 「开始合并」图标。

**复制 / 移动只出一个方向**：看当前选中行在哪一侧、以及它是否存在——选中的是左栏就只出「向右复制 / 向右移动」，选中的是右栏就只出向左的两个按钮，行只在一侧存在时也只出可行的那一个方向。这样不会像原来那样并排摆两个箭头却总有一个是灰的。

**图标**：`crates/fc-app/assets/icons/` 里 27 个 16×16 SVG（folder、file、merge、refresh、swap、expand、collapse、copy-left/right、move-left/right、plus、pencil、trash、eye、undo、redo、prev、next、sections、numbers、syntax、filter、save、close、up、archive），由 `src/icons.rs` 用 `include_bytes!` 编进 exe，`Application::new().with_assets(icons::Icons)` 注册。gpui 只取 SVG 的 alpha 当遮罩、颜色继承所在元素的文字色，所以一套图标在明 / 暗主题下都能直接反色。

一个 gpui 0.2.2 的坑：`svg()` 元素的绘制条件是**它自己**的 `style.text.color`，父容器的 `text_color` 不会传下来（`elements/svg.rs` 里 `self.path.as_ref().zip(style.text.color)`），必须写成 `gpui::svg().path(..).w(16).h(16).text_color(rgb(FG))`，否则图标是空白的——且 `paint_svg` 的错误被 `.log_err()` 吞掉，界面上什么提示都没有。

图标按钮统一 28×26 点击区、16px 图标、悬停变底色并弹一行提示；开关类（分段 / 行号 / 着色 / 当前视图）用底色表示选中，禁用态文字降到 `#4a505a`。分隔竖线用 `sep()`，把同类动作分组。

![GPUI 目录比较 · 工具栏](images/gpui-toolbar-dir.png)

## 与 Tauri 版的差异（r24：那一版已退场）

早期还有一套 Tauri 2 + Vue 3 界面（`fc-gui/`），r24 从仓库移除，完整源码留在 git 标签 `tauri-final`，`git worktree add ../fcmp-tauri tauri-final` 就能翻出来。

退场前逐条对过 Tauri 的命令面（`compare_files` / `compare_docx` / `compare_xlsx` / `compare_hex` / `compare_merge` / `image_pair` / `compare_dirs` / `dir_children` / `peek` / `copy_into_archive` / `copy_out_of_archive` / `row_delete` / `row_move` / `save_text` / `load_text` / `file_stamp` / `archive_cancel` / `session_*`），能力都已经在 GPUI 版里，其中最后差的两项这轮补齐了：

- 会话 **置顶**（`★`）：`store::Session` 加 `pinned`，列表排序改成「置顶优先、其次按更新时间倒序」，星标状态跟着 `session.json` 走。
- 会话 **重命名**（`✎`）：主页每一行都能改名，回车提交、`Esc` 取消、留空回到「左名 ↔ 右名」；改名不动 `updated`，所以不会因为改名把条目顶到最前面。

## 主页标签

标签栏最左边常驻一个「主页」（房子图标），不参与关闭，永远排在所有比较标签之前。它和 Beyond Compare 的主页一个定位：**start 的地方，不是比较的地方**。

窗口里没有任何要看的比较时（没带参数、也没恢复出两侧路径），启动直接停在主页。

主页分两栏：

- **左：「新建比较」四张卡片** —— 比较文件夹 / 比较归档 / 三方合并 / 空白比较。前两张会先开一个空标签，然后连着弹两次系统对话框（先左后右），选完两边立刻开始比较；三方合并那张把视图切到合并页，等用户填基准 / 左 / 右三份文件；空白比较就是普通的空标签。
- **右：「会话」列表** —— 直接列出 `%APPDATA%\fcmp\session.json` 里的会话（标题、`左 → 右`、时间），点一行在新标签里重开；每行右端三个小按钮：`★` 置顶（置顶的恒排最前，再点取消）、`✎` 改名（列表顶部出一行输入框，回车提交、`Esc` 或「取消」放弃、留空回到自动命名）、`×` 删除。当前两侧路径都填着时右上角多一个「保存当前比较」。

主页不显示路径行和比较工具栏，标签栏右侧的「会话 N」「N 个比较」仍然在，任何比较标签点一下就能从主页切回去（`switch_tab` 会重扫一遍）。

## 直接比较两个文件（r25）

把两个**文件**路径交给界面（命令行 `fcmp-gpui.exe a.txt b.txt`、资源管理器「与左侧比较」选中一个文件）时，进的是「文件对」模式，不再走目录面板：

- `start_scan` 先判 `both_plain_files(left, right)`，两侧都是普通文件（`.zip` / `.rar` / `.7z` / `.tar` / `.gz` 等容器扩展名不算）就直接 `open_files`：`pair = true`，视图切到文件，按扩展名自动选文本 / Word / Excel / 图片 / 十六进制。r25 之前这里统一调 `dircmp::open`，两个文件只会显示空目录面板 + 「还没有比较结果」。
- 一栏是文件、另一栏是目录时给「两侧要同为文件，或同为目录 / 归档」，不猜。
- 工具栏的整份复制 / 重新读取 / 交换在 `pair` 下常驻（`selected.is_some() || self.pair`）：复制就是 `std::fs::copy`，刷新重读两边，交换换路径重比；行内编辑保存直接写两个文件。
- 目录比较、归档比较、主页、会话恢复的路径完全不经过 `pair`，行为不变。

**大文件只比开头**：任一侧超过 32 MiB（`model::BIG_FILE_BYTES`）就不再整份读进内存，只各取前 1 MiB（`HEAD_BYTES`）解码、对齐前 2000 行后出结果，视图类型写「文本（大文件）」，摘要前缀「2000 行以内」，末尾挂一行说明「只对比开头 2000 行，整份比较请用 fcmp 命令行或 `--mapped`」。823 MB × 2 从峰值 3.86 GB / 5.5 s 降到 68 MB / 0.3 s，仍能看出右侧首行插入。非文本的大文件直接进十六进制页。

## 对话框：为什么必须自己开线程

选目录 / 选归档用的是 `rfd`。它的 Windows 后端（`rfd 0.18` 的 `backend\win_cid`）是在**调用它的那个线程**上跑 `IFileDialog::Show` 的模态消息循环，并且顺带 `CoInitializeEx` / `CoUninitialize`。踩过两个坑，结论写在这里免得再犯：

1. **不能在界面线程上同步调用**。模态循环期间 gpui 自己的消息泵还在转，只要有任何排队中的任务在这时被派发（比如扫描完成回填 `this.update(cx, ..)`），就会重入 `App` 撞上 `RefCell already borrowed`；这个 panic 落在不能 unwind 的地方，进程直接 abort。用户看到的「选择目录 / 归档点取消，应用退出」就是这个——点确定也一样会崩，只是取消时更容易碰上。`gpui 0.2.2 / app/async_context.rs:57`。
2. **也不能用 `cx.background_executor()`**。gpui 的工作线程不是 STA 单元，`rfd` 的 `init_com` 直接失败，`pick_folder()` 立刻返回 `None`，对话框根本不出现（表现为按钮点了没反应）。

所以正确做法是 `Fcmp::pick_offscreen`：自己 `std::thread::spawn` 一个线程开对话框，结果用 `mpsc` 递回来，前台用一个 120ms 的 `timer` 轮询等它，回到 `cx.update` 里再改路径。顺带两个细节：

- `picking` 挡住连点，对话框开着时再点按钮不会再开第二个；
- 取消（对话框返回 `None`）时路径不动，只把状态行恢复成打开对话框之前的内容；
- 主页连选用 `chain_pick`：一侧选完另一侧还空着，就自动接着弹另一侧。

## 验收辅助

合成的鼠标消息进不了 GPUI 窗口，菜单这类需要点击的界面用环境变量摆出来看：

- `FCMP_DEBUG_EVENTS=1`：鼠标事件追加到 `%TEMP%\fcmp-gpui-events.log`
- `FCMP_DEBUG_MENU=1`：扫描完成后直接弹出某一行的右键菜单（配合第三个参数指定行）
- `FCMP_DEBUG_SESSIONS=1`：扫描完成后直接打开会话面板
- `FCMP_DEBUG_LINES=diff|same|jump`：打开文件后直接切到「仅差异」/「仅相同」/ 跳下一处差异
- `FCMP_DEBUG_FILTER=1`：扫描完成后直接摆出目录筛选下拉
- `FCMP_DEBUG_LANG=1`：扫描完成后直接摆出着色语言下拉
- `FCMP_DEBUG_JUMP=next|prev`：预选文件打开后直接演一次跨文件跳差异
- `FCMP_DEBUG_FILTER_TEXT=*.rs !lib.rs`：启动时预填过滤框（验 gitignore 语法用）
- 在 `%TEMP%` 放一个空文件 `fcmp-icons.flag`，启动后窗口直接显示图标诊断页（全部 27 个图标按 56px 铺开），用来确认新增图标能被 gpui 画出来；删掉该文件即恢复。**注意**：`svg()` 的 `text_color` 必须设在 `svg` 元素自己身上。
- `FCMP_DEBUG_EDIT=left:8` / `right:4`：文件读完后直接进入那一行的编辑态
- `FCMP_DEBUG_SAVE=1`：配合 `FCMP_DEBUG_EDIT`，自动改一段并走一遍保存（`Ctrl+S` 的链路）
- `FCMP_DEBUG_MERGE=基准|左|右`：启动后直接跑一次三方合并并停在三方合并页
- `FCMP_DEBUG_MERGE_CHOICE=0:0`：把第 1 处冲突定成「用左」（0 用左 / 1 用右 / 2 留标记 / 3 用基准）
- `FCMP_DEBUG_HUNK=right:8` / `left:8`：文件读完后，把第 8 行所在的整段差异写到指定一侧（验整段写回）
- `FCMP_DEBUG_LINE_MENU=1`：文件读完后直接在首处差异行摆出行菜单
- `FCMP_DEBUG_MULTI=1`：扫描完成后选上前三个文件，摆出多选态
- `FCMP_DEBUG_PROMPT=new|rename`：扫描完成后直接弹出新建 / 重命名输入框
- `FCMP_DEBUG_IMG=side|overlay|heat`：打开图片后直接切到某种看法（`heat` 会顺手算热力图）
- `FCMP_DEBUG_EXPAND=all`：进界面就把所有目录展开（截图用）
- `FCMP_DEBUG_OP=delete|undo|redo`：扫描完成后脚本化跑一步（`delete` 删当前第一个文件，其余走撤销 / 重做栈），配合两个进程可以验「重启后还能撤销」
- `FCMP_DEBUG_ARCHIVE=copy|move|delete|mkdir:名|rename:名`：扫描完成后脚本化跑一次归档写操作（配合第三个参数选中的成员）
- `FCMP_DEBUG_ARCHIVE_SLOW=900`：归档写入每步慢 900ms，好截到进度条
- `FCMP_DEBUG_ARCHIVE_CANCEL=800`：归档写入开始 800ms 后自动按「取消」，验收「原归档不变」
- `FCMP_DEBUG_ROW=ins:left:2` / `del:right:3`：读完后在那行下方插一空行 / 删掉那行（只跑一次）
- `FCMP_DEBUG_THEME=light|dark`：直接定住主题（截图用）
- `FCMP_DEBUG_SHELL=install|uninstall|visible-on|visible-off`：装卸资源管理器右键菜单、控制「与左侧比较」显隐
- `FCMP_NO_WATCH=1`：关掉每 2 秒的自动重新比较
- `FCMP_DEBUG_PICK=dir|archive`：进界面自动开一次选择对话框，用来脚本化验收「点取消不退出」（往对话框发 `WM_COMMAND, IDCANCEL` 即可）

## 性能与稳定性（已修）

- 目录扫描原来是递归实现，遇到约 3600 层、最长路径 3 万字符的目录会栈溢出（`0xc00000fd`）。现改为显式栈迭代，并统一加 `MAX_DEPTH = 128` 上限与 `\\?\` 长路径前缀（`crates/fc-core/src/fsutil.rs`）。
- 回归测试：`crates/fc-core/tests/deep_tree_test.rs`，用 `MAX_DEPTH + 40` 的深链验证「不崩溃、行数被截断」。
- 实测：`fcmp.exe D:\dev E:\dev --dir` 从 0.3 秒崩溃变为正常返回；`fcmp-gpui D:\dev E:\dev` 约 1 秒出首层并稳定显示 20 万条。
- 列表用 `uniform_list` 虚拟化，只渲染可视范围内的行；行数上限 `MAX_ROWS = 60_000`，单文件差异对齐上限 `ALIGN_LIMIT = 2_000` 行（超出给出明确提示而不是卡死）。
- 系统对话框（选目录 / 选归档）点取消会把进程带走：真因是界面线程上的 rfd 模态循环重入 `App`，`RefCell already borrowed` 后 abort。已改到独立线程开对话框，详见上面「对话框：为什么必须自己开线程」。
- 大文本文件整份铺成 `Vec<String>` 会吃几倍于文件大小的内存（823 MB × 2 峰值 3.86 GB、5.5 s）。r25 起超过 32 MiB 走「只比开头 2000 行」，峰值 68 MB、0.3 s（见「直接比较两个文件」）。
- 目录扫描 3000 个文件（60 目录 × 50 文件）引擎 11–14 ms、界面峰值 6 MB；目录 ↔ zip 同规模 0.21 s。

