# 发布与部署契约（FastCompare / DbGlass / MarkDocs 三仓共用）

三款应用是同一套基础架构的三个实例：同样的 crate 分层（`*-core` + `*-app`）、同样的
版本真源、同样的打包脚本、同样的清单格式、同样的 CI/release 两个作业。
**下面这些文件在三仓库里逐字节相同**，改一处就必须三处一起改：

| 文件 | 作用 |
| --- | --- |
| `tools/release/make-manifest.mjs` | 生成 `schema 1` 清单（`latest.json` / `latest-gitee.json`） |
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

```
<App>-<version>-<platform>.zip        # Windows 绿色包
<App>-<version>-<platform>.zip.sha256 # 与 sha256sum 输出同格式
latest.json                            # 清单（GitHub 下载地址）
latest-gitee.json                      # 清单（Gitee 下载地址，DbGlass 换成 CNB）
```

`<platform>` 目前是 `windows-x64`（FastCompare / DbGlass）和 `win64`（MarkDocs），
客户端就是按资产名里的这个子串认领自己那一份，**不要随手改**。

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

不带 `-Push` 只在本地产出 `dist\` 下的 zip / `.sha256` / 两份清单 / `VERSION.txt`；
带 `-Push` 会校版本 → 打 `v<version>` tag → 推分支与 tag → 由 `release.yml` 出正式 release。

`-SkipBuild` 复用已有 `target\release\` 产物，`-Register` 打完顺手注册文件关联（MarkDocs）。

## 镜像

- **Gitee**：`publish` 作业把 `latest.json` / `latest-gitee.json` 提交回默认分支，
  客户端先读 raw 清单（国内直连 github.com 常常不通），下载地址换成 gitee。
- **CNB**（目前只有 DbGlass）：`sync-cnb.yml` + `.github/scripts/sync-cnb-release.mjs`，
  用 `make-manifest.mjs` 以 CNB 下载地址重出一份清单再上传。要接到另外两个仓库，
  复制这两个文件并把 `CNB_REPOSITORY` 改成对应仓库即可。

## 本地与 CI 必须同构

`scripts/release.ps1` 是唯一的打包实现：本地跑它、CI 的 `build` 作业也跑它。
所以本地包和 CI 包同名、同结构、同摘要口径，出问题可以直接对照。
不要在 workflow 里另写一段打包 PowerShell——那是上一代的写法，已经清掉了。
