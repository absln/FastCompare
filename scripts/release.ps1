# 一条命令出发布包；带 -Push 就顺手打 tag 推上 GitHub，剩下的交给 CI。
#
#   powershell -ExecutionPolicy Bypass -File .\scripts\release.ps1
#   powershell -ExecutionPolicy Bypass -File .\scripts\release.ps1 -Push
#   powershell -ExecutionPolicy Bypass -File .\scripts\release.ps1 -Version 0.1.2 -Push
#
# 不带 -Push 时只在本地产物：dist\FastCompare-<ver>-windows-x64.zip、dist\latest.json、
# dist\VERSION.txt。带 -Push 时会检查 tag 与 Cargo.toml 的 workspace version 是否一致
# （CI 也查这一条），然后推 master + tag，触发 .github/workflows/release.yml 出正式 release。
#
# 为什么包名和清单要在本地也生成一遍：CI 挂了不至于连个能装的包都没有；本地包和 CI 包
# 结构一致，出问题好对照。

[CmdletBinding()]
param(
    [string]$Version = "",
    [switch]$Push,
    [switch]$SkipBuild,
    [string]$Notes = ""
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
Set-Location $root

function Write-Step($text) { Write-Host "==> $text" -ForegroundColor Cyan }

# 版本号只认 Cargo.toml 的 [workspace.package]：应用内比较、tag、清单三处必须是同一个数。
$cargoToml = Get-Content 'Cargo.toml' -Raw -Encoding utf8
if (-not $Version) {
    $block = [regex]::Match($cargoToml, '(?s)\[workspace\.package\](.*?)\r?\n\[')
    $match = [regex]::Match($block.Groups[1].Value, 'version\s*=\s*"([^"]+)"')
    if (-not $match.Success) { throw 'Cargo.toml 里找不到 [workspace.package] version' }
    $Version = $match.Groups[1].Value
}
$Version = $Version -replace '^v', ''
$tag = "v$Version"
$name = "FastCompare-$Version-windows-x64"
Write-Step "版本 $Version（tag $tag）"

$commit = (git rev-parse --short HEAD).Trim()
$branch = (git rev-parse --abbrev-ref HEAD).Trim()
$dirty = (git status --porcelain)
if ($dirty) {
    Write-Host "工作区有未提交改动，包里会带上它们：" -ForegroundColor Yellow
    $dirty -split "`n" | Where-Object { $_ } | ForEach-Object { Write-Host "  $_" }
}

if (-not $SkipBuild) {
    Write-Step '编译 release'
    Get-Process FastCompare -ErrorAction SilentlyContinue | Stop-Process -Force
    # 本机是离线缓存编的；CI 上没有 vendor 目录，必须放它去拉 crate。
    # 注意别写成 `cargo build @offline ...`：`if` 返回 @() 时会被压成 $null，而把标量字符串
    # 直接 splat 进原生命令时 PowerShell 会按字符拆开，cargo 只看到一个 "-"。这里先拼成数组。
    $offlineArgs = if ($env:CI) { @() } else { @('--offline') }
    $buildArgs = @('build') + @($offlineArgs) + @('--release', '-p', 'fcmp-gpui', '-p', 'fcmp')
    cargo @buildArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo build 失败（$LASTEXITCODE）" }
}

$exe = 'target/release/FastCompare.exe'
$cli = 'target/release/FastCompareCli.exe'
foreach ($path in @($exe, $cli)) {
    if (-not (Test-Path $path)) { throw "缺产物：$path" }
}

$stage = "stage/$name"
if (Test-Path 'stage') { Remove-Item 'stage' -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null
Copy-Item $exe "$stage/FastCompare.exe"
Copy-Item $cli "$stage/FastCompareCli.exe"
Copy-Item 'scripts/install-context-menu.ps1' "$stage/右键菜单-安装.ps1"

$built = "$(Get-Date -Format 'yyyy-MM-dd') · 分支 $branch · 提交 $commit"
$readme = Get-Content 'docs/使用说明.txt' -Raw -Encoding utf8
$readme.Replace('{{BUILD}}', $built) | Set-Content "$stage/使用说明.txt" -Encoding utf8

New-Item -ItemType Directory -Force -Path 'dist' | Out-Null
# dist 里平铺一份最新的两个 exe：装机试跑和右键菜单注册都直接指这里，
# 免得 dist 里的 exe 和刚打出来的 zip 内容不一致。正在跑的实例会锁住 exe，先关掉。
Get-Process FastCompare -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300
Copy-Item $exe 'dist/FastCompare.exe' -Force
Copy-Item $cli 'dist/FastCompareCli.exe' -Force

$zip = "dist/$name.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
# dist 里也留一份填好构建行的说明，和 zip 里的那份一致。
Copy-Item "$stage/使用说明.txt" 'dist/使用说明.txt' -Force
Write-Step "打包 dist/$name.zip"
Compress-Archive -Path "$stage/*" -DestinationPath $zip -CompressionLevel Optimal

$zipItem = Get-Item $zip
$zipSha = (Get-FileHash $zip -Algorithm SHA256).Hash
$exeItem = Get-Item $exe
$exeSha = (Get-FileHash $exe -Algorithm SHA256).Hash
$cliItem = Get-Item $cli
$cliSha = (Get-FileHash $cli -Algorithm SHA256).Hash

# 清单：和 CI 用同一个脚本，保证本地包与线上包同名同摘要口径。
Write-Step '生成 dist/latest.json'
node tools/release/make-manifest.mjs `
    --dir dist `
    --tag $tag `
    --version $Version `
    --base-url "https://github.com/absln/FastCompare/releases/download/$tag/" `
    --out 'dist/latest.json'
if ($LASTEXITCODE -ne 0) { throw "make-manifest 失败（$LASTEXITCODE）" }

# 同一份清单再出一版，下载地址换成 gitee.com：国内网络连不上 github.com，
# 客户端先读 Gitee 那份（见 update.rs 的 MANIFEST_URLS），版本与 sha256 完全一致。
Write-Step '生成 dist/latest-gitee.json'
node tools/release/make-manifest.mjs `
    --dir dist `
    --tag $tag `
    --version $Version `
    --base-url "https://gitee.com/absln/fastcompare/releases/download/$tag/" `
    --out 'dist/latest-gitee.json'
if ($LASTEXITCODE -ne 0) { throw "make-manifest(gitee) 失败（$LASTEXITCODE）" }

$lines = @(
    "FastCompare $Version（Windows x64 免安装）",
    "构建：$built",
    "包：dist/$name.zip",
    '',
    ("{0,-18} {1,12:N0} B  SHA256 {2}" -f 'FastCompare.exe', $exeItem.Length, $exeSha),
    ("{0,-18} {1,12:N0} B  SHA256 {2}" -f 'FastCompareCli.exe', $cliItem.Length, $cliSha),
    ("{0,-18} {1,12:N0} B  SHA256 {2}" -f $zipItem.Name, $zipItem.Length, $zipSha)
)
if ($Notes) { $lines += '', $Notes }
$lines | Set-Content 'dist/VERSION.txt' -Encoding utf8

Write-Host ''
Write-Host "包  dist/$name.zip  $($zipItem.Length) B" -ForegroundColor Green
Write-Host "SHA256 $zipSha" -ForegroundColor Green

if (-not $Push) {
    Write-Host ''
    Write-Host '没有 -Push：只出了本地包。要正式发布，加 -Push 重跑（会打 tag 并推上 GitHub）。' -ForegroundColor Yellow
    return
}

# 打 tag 之前再确认一次：tag 与 Cargo.toml 不一致时 CI 会直接失败，不如拦在本地。
if ($cargoToml -notmatch '(?s)\[workspace\.package\].*?version\s*=\s*"' + [regex]::Escape($Version) + '"') {
    throw "Cargo.toml 的 [workspace.package] version 不是 $Version —— 先改版本号再发布"
}

$existing = git tag --list $tag
if ($existing) {
    Write-Host "tag $tag 已存在：跳过创建（要重发先 git tag -d $tag 并删远端 tag）" -ForegroundColor Yellow
} else {
    Write-Step "打 tag $tag"
    git tag -a $tag -m "FastCompare $Version"
    if ($LASTEXITCODE -ne 0) { throw "git tag 失败（$LASTEXITCODE）" }
}

Write-Step "推 $branch 与 $tag 到 origin"
git push origin $branch
if ($LASTEXITCODE -ne 0) { throw "git push 分支失败（$LASTEXITCODE）" }
git push origin $tag
if ($LASTEXITCODE -ne 0) { throw "git push tag 失败（$LASTEXITCODE）" }

Write-Host ''
Write-Host "已推送。CI 会出 FastCompare-$Version-windows-x64.zip 与 latest.json：" -ForegroundColor Green
Write-Host '  https://github.com/absln/FastCompare/releases'

