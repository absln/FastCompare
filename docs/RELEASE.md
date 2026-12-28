# 发布与部署契约（FastCompare / DbGlass / MarkDocs 三仓共用）

三款应用是同一套基础架构的三个实例：同样的 crate 分层（`*-core` + `*-app`）、同样的
版本真源、同样的打包脚本、同样的清单格式、同样的 CI/release 两个作业。
**下面这些文件在三仓库里逐字节相同**，改一处就必须三处一起改：

| 文件 | 作用 |
| --- | --- |
| `tools/release/make-manifest.mjs` | 生成 `schema 1` 清单（`latest.json`，换 `--base-url` 即得镜像清单） |
| `scripts/release.ps1` | 本地一条命令出包（编译 → 打包 → 清单 → 可选打 tag 推送） |
| `scripts/ci/locate-fxc.ps1` | CI 上找 Windows SDK 的 `fxc.exe`（GPUI 的 HLSL 要用）+ 路径重映射 |
| `.github/workflows/ci.yml` | fmt + clippy（带注解）+ test（带注解）+ audit + Windows release 闸门 |
| `.github/workflows/release.yml` | `build`（调 `scripts/release.ps1`）→ `publish`（发版 + 提交清单） |

每个仓库只允许在两处写自己的名字：`scripts/release.ps1` 顶部的 `$cfg`，
以及两个 workflow 顶部的 `env:` 块。除此之外不应该有差异。

## 版本真源

只有一处：根 `Cargo.toml` 的 `[workspace.package].version`。
应用内比较、git tag、清单里的 `version`、发布资产名，四处必须是同一个数；
`release.yml` 的 `Check version matches the tag` 和 `scripts/release.ps1 -Push` 都会校这一条。

## 产物与命名

只有一个发布目录：**`dist/`**（已进 `.gitignore`）。所有平台的包都往这里摊，文件名自带平台串：

```
<App>-<version>-<platform>.zip        # Windows 绿色包 / macOS 应用包（里面是 .app）
<App>-<version>-<platform>.tar.gz     # Linux 包（-Archive tar.gz）
<asset>.sha256                        # 与 sha256sum 输出同格式
latest.json                            # 清单（GitHub 下载地址，收全所有平台）
VERSION.txt                            # 本次构建的人读摘要
```

`<platform>` 是 `windows-x64` / `windows-arm64` / `linux-x64` / `linux-arm64` / `macos-x64` / `macos-arm64`
（FastCompare、DbGlass），MarkDocs 的前两档历史串是 `win64` / `win64-arm64`（老客户端地址模板依赖，不改）。
客户端就是按资产名里的这个子串认领自己那一份，**不要随手改**；匹配时必须要求平台串后面紧跟
`.zip` / `.tar.gz`，否则 `win64` 会把 `win64-arm64` 一起认走。

## 多平台

平台上的一切差异都收敛到两个命令行参数，脚本本身不分支：

```powershell
pwsh -File .\scripts\release.ps1 -Platform windows-x64   -Archive zip
pwsh -File .\scripts\release.ps1 -Platform windows-arm64 -Archive zip
pwsh -File .\scripts\release.ps1 -Platform linux-x64     -Archive tar.gz
pwsh -File .\scripts\release.ps1 -Platform linux-arm64   -Archive tar.gz
pwsh -File .\scripts\release.ps1 -Platform macos-x64     -Archive zip
# arm64 在 Intel 的 mac runner 上交叉编译（本账户下 arm64 托管机经常拿不到，见下）
pwsh -File .\scripts\release.ps1 -Platform macos-arm64   -Archive zip -Target aarch64-apple-darwin
```

- `-Platform` 只影响资产名与 `VERSION.txt`，缺省取 `$cfg.Platform`。
- `-Target <三元组>` 走交叉编译：产物会落在 `target/<三元组>/release/`，脚本自动去那里取，
  留空就是原生编译。现在只有 mac arm64 腿用它（Intel 机器上出 arm64 包）。
- `-Archive` 决定压成 `zip`（`Compress-Archive`）还是 `tar.gz`（`tar -czf`，Windows 自带的 GNU tar 也能跑）。
- `macos-*` 会走另一条打包分支：先拼出 `FastCompare.app/Contents/{MacOS,Info.plist,PkgInfo}`，
  再用 `codesign --sign -` 做一次临时签名，最后用 `zip -qry` 压（`Compress-Archive` 会把可执行位抹成
  644，解压出来的 app 点了没反应）。CI 的 macOS runner 是自带的 macOS + pwsh，无需额外依赖。
  分发上仍是非签名包：首次打开要右键 →「打开」，这是没有开发者证书前的唯一办法。
- **macOS runner 标签的实测结论（2026-12）**：`macos-15-intel`（Intel x64）秒分配；
  `macos-latest` / `macos-15` / `macos-26`（都是 arm64）在本账户下经常排队拿不到机器，
  排满 15 分钟会被 GitHub 直接置 `cancelled`，注解原文是
  “The job was not acquired by Runner of type hosted after multiple attempts” +
  “Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times.”。
  所以两条 mac 腿都跑在 `macos-15-intel` 上，arm64 靠 `-Target aarch64-apple-darwin` 交叉编译；
  `ci.yml` 的 mac 腿同理写死 `macos-15-intel`。
- **两条 mac 腿必须串行，不能并排排队（2026-12 实测）**：本账户同一时刻只给一台 macOS runner，
  两条腿并排时先到的那台跑起来、后到的那条排满 15 分钟被置 `cancelled`，整个 run 连带
  `publish` 一起跳过（v0.1.13 第一次就这么丢了 macos-arm64）。所以 `release.yml` 里 mac 不再进
  `build` 矩阵，而是单独的 `build-mac` 作业：一台 Intel 机器上先出 x64、再出 arm64，两包合成
  一个 artifact；`publish` 的 `needs` 是 `[build, build-mac]`。重发同版本时要等上一台 mac runner
  真的释放了再打 tag，否则新作业照样在队列里等满 15 分钟。
- **同一个版本可以反复跑**：`dist/` 不清空，各平台的包与 `.sha256` 累积并存；
  每次跑都会重出清单，`make-manifest.mjs` 把 `dist/` 里本版本的所有资产一次收全，
  所以清单天然带多条 `assets`，客户端按平台串自己挑。
- CI 里对应 `release.yml` 的 `build.matrix`：一条腿一个平台，各传各的 artifact；
  `publish` 用 `download-artifact` 的 `merge-multiple` 合并回 `dist/`，再重出清单——**不能**
  直接用某条腿生成的那份清单，否则只会有自己平台的包。

当前平台覆盖：

| 仓库 | 平台 |
| --- | --- |
| DbGlass | windows-x64、windows-arm64、linux-x64、linux-arm64（UPX + CNB 镜像） |
| FastCompare | windows-x64、windows-arm64、linux-x64、linux-arm64、macos-x64、macos-arm64（Linux 腿需 apt 装 GTK/Wayland/X11，见 `release.yml`；mac 两个包由同一个 `build-mac` 作业在 `macos-15-intel` 上串行出，arm64 是交叉编译） |
| MarkDocs | win64、win64-arm64、linux-x64、linux-arm64（资产名仍沿用历史串 `win64`，`win64-arm64` 靠「平台串后紧跟扩展名」与 x64 区分） |

加一条平台 = 矩阵里加一行 + 在那个 runner 上装好系统依赖，脚本不用改。

Linux 包用 `.tar.gz`（不装 zip 也能解），Windows 包用 `.zip`；客户端按 `PLATFORM` 常量认领自己那一份。
Linux 上替换自身的权限（`chmod +x`、原子改名）尚未实机验证，首次发 Linux 版时需人工装一次确认。

Linux 腿最容易踩的坑（三仓通用）：`rfd`（文件对话框）在 Linux 上要求**恰好开一个**后端特性，
`default-features = false` 却不加 `xdg-portal` 时，它的 `build.rs` 会直接 panic：

```
You need to enable exactly one backend feature: `gtk3`, `gtk4` or `xdg-portal` for x86_64-linux
```

正确写法是 `features = ["xdg-portal"]`（不要 GTK 头文件，Windows/macOS 上该特性只是空编译）。
CI 的 Linux 腿现在会连 GUI 壳一起 `cargo clippy`/`cargo test`，这类问题在合并前就红，不必等发版。


## 清单格式（schema 1）

```json
{
  "schema": 1,
  "releases": [
    {
      "version": "0.1.4",
      "date": "2026-12-20T00:00:00Z",
      "assets": [
        { "name": "FastCompare-0.1.4-windows-x64.zip",
          "url": "https://github.com/absln/FastCompare/releases/download/v0.1.4/FastCompare-0.1.4-windows-x64.zip",
          "digest": "sha256:…" }
      ]
    }
  ]
}
```

只列本次版本的资产（`make-manifest.mjs` 会按 `-<version>-` 过滤，dist 里留着的历史包不会混进来）。
客户端装之前核对 `digest`，所以换 CDN、走镜像都不影响安全性。

三款应用的解析都在各自 `crates/*-app/src/update.rs`，都吃这份 schema 1；
MarkDocs 还额外兼容 0.2.2 及更早发的那种扁平 `{version,url,sha256_url}`，老用户不会卡住。

## 发一次版

```powershell
# 1. 改版本（唯一真源）
#    Cargo.toml -> [workspace.package] version = "0.1.4"
# 2. 出本地包并直接发布
pwsh -File .\scripts\release.ps1 -Push
```

不带 `-Push` 只在本地产出 `dist\` 下的 zip / `.sha256` / 清单 / `VERSION.txt`；
带 `-Push` 会校版本 → 打 `v<version>` tag → 推分支与 tag → 由 `release.yml` 出正式 release。

`-SkipBuild` 复用已有 `target\release\` 产物，`-Register` 打完顺手注册文件关联（MarkDocs）。

## 镜像

- **CNB**（与 DbGlass 同口径的轻量同步）：CNB 侧用仓库自带的 Git 镜像从 GitHub 拉分支与 tag，
  GitHub Actions 不向 CNB 推任何 release 资产。发布作业把 `latest.json` 提交回默认分支，
  CNB 镜像后以 raw 文件提供：`https://cnb.cool/absln/fastcompare/-/git/raw/master/latest.json`。
- 清单里的二进制地址始终指向 GitHub release；CNB 只兜底「能不能读到更新清单」，包仍从 GitHub 下载。
  不需要 `CNB_TOKEN`，镜像仓库 `absln/fastcompare` 需对匿名可读，默认分支保持 `master`。
  CNB 侧的镜像同步配置见 <https://docs.cnb.cool/en/build/deploy.html>。

## 客户端更新源

两条清单源同权，只差先后。设置 → 关于 → 更新源三选一：**自动（CNB 优先）** / CNB / GitHub。

- 「自动」= CNB 清单（raw 分支文件）→ GitHub 清单；CNB 离得近，所以排最前。
- 每条源都有硬性截止（15 秒）：DNS 卡住 / 握手被丢包时不会把整条链路拖死，到点记一条
  「N 秒没有响应」继续下一条。两条全挂才报失败，错因里能看出是哪条、为什么。
- 清单里的版本比当前**旧**时，这条源被判「镜像没同步上来」，结论被丢掉、继续问下一条
  （版本一样才算「已是最新」，更高才算有更新）。不这样做的话，一个落后的镜像会答「已是最新」，
  把后面源里的真更新悄悄藏起来——2026-12 的 CNB 就是这样停在 0.1.6 的。
- 选中某一条只是把它排到最前，连不上仍然按顺序换下一条——不会因为选了 GitHub 就彻底查不到更新。
- 安装包始终从清单给的 GitHub 地址下载。
- 偏好存在 `ui.txt` 的 `update_source=`，不认识的值（含已删除的 `gitee`）一律当「自动」。

> Gitee 源已于 2026-12 移除：`gitee.com/absln/fastcompare` 这个镜像仓从来没建起来（连用户都不存在，
> 一切路径 404），维护一座空镜像没有意义。老配置里残留的 `gitee` 会按「自动」处理，不需要用户手改。

## 本地与 CI 必须同构

`scripts/release.ps1` 是唯一的打包实现：本地跑它、CI 的 `build` 作业也跑它。
所以本地包和 CI 包同名、同结构、同摘要口径，出问题可以直接对照。
不要在 workflow 里另写一段打包 PowerShell——那是上一代的写法，已经清掉了。
