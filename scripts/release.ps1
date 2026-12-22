# 一条命令出发布包（FastCompare / DbGlass / MarkDocs 共用同一份，只改下面的 $cfg）。
#
#   powershell -ExecutionPolicy Bypass -File .\scripts\release.ps1
#   powershell -ExecutionPolicy Bypass -File .\scripts\release.ps1 -Push
#   powershell -ExecutionPolicy Bypass -File .\scripts\release.ps1 -Version 0.1.4 -Push
#
# 不带 -Push：只出本地产物（dist\ 下的 zip、latest.json、VERSION.txt）。
# 带 -Push：先核对 tag 与 Cargo.toml 的 [workspace.package] version 一致，再推分支与 tag，
# 由 .github/workflows/release.yml 出正式 release（CI 里也调这个脚本，本地包与线上包同构）。
#
# 契约见 docs/RELEASE.md。

[CmdletBinding()]
param(
    [string]$Version = "",
    [switch]$Push,
    [switch]$SkipBuild,
    [switch]$Register,
    [string]$Platform = "",
    [ValidateSet('zip', 'tar.gz')]
    [string]$Archive = 'zip',
    [string]$Target = "",
    [string]$Notes = ""
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
Set-Location $root

# ===== 各仓库只改这一段 =====================================================
$cfg = @{
    App        = 'FastCompare'                                   # 包名前缀，也用于 tag 说明
    Platform   = 'windows-x64'                                   # 资产名里的平台串
    Slug       = 'absln/FastCompare'                             # GitHub owner/repo
    GiteeSlug  = ''                                              # Gitee 镜像已停用（2026-12 去掉这条源），留空
    Packages   = @('fcmp-gpui', 'fcmp')                          # cargo build -p …
    ExeMap     = [ordered]@{                                     # target\release 里的可执行名 → 包内名（不含后缀，.exe 按宿主补）
        'FastCompare'    = 'FastCompare'
        'FastCompareCli' = 'FastCompareCli'
    }
    Extra      = [ordered]@{                                     # 额外随包文件：仓内路径 → 包内名
        'scripts/install-context-menu.ps1' = '右键菜单-安装.ps1'
    }
    Readme     = 'docs/使用说明.txt'                              # 支持 {{BUILD}} 占位；空串=不生成
    ReadmeAs   = '使用说明.txt'
    CopyManifestToRoot = $false                                  # 清单另存一份到仓库根（jsDelivr / CNB raw 用）
    RegisterArgs = ''                                            # -Register 时传给 exe 的参数，如 '--register'
    DistFlat   = $true                                           # dist 里平铺一份 exe（装机试跑用）
    ShaFile    = $true                                           # 额外产 <zip>.sha256（三仓统一发）
    KillNames  = @('FastCompare')                                # 打包前先关掉的进程名
}
# ===========================================================================

function Write-Step($text) { Write-Host "==> $text" -ForegroundColor Cyan }

$App = $cfg.App

# 版本号只认 Cargo.toml 的 [workspace.package]：应用内比较、tag、清单三处必须同一个数。
$cargoToml = Get-Content 'Cargo.toml' -Raw -Encoding utf8
if (-not $Version) {
    $block = [regex]::Match($cargoToml, '(?s)\[workspace\.package\](.*?)\r?\n\[')
    $match = [regex]::Match($block.Groups[1].Value, 'version\s*=\s*"([^"]+)"')
    if (-not $match.Success) { throw 'Cargo.toml 里找不到 [workspace.package] version' }
    $Version = $match.Groups[1].Value
}
$Version = $Version -replace '^v', ''
$tag = "v$Version"
# 平台串可以用 -Platform 覆盖：同一个版本会攒多个平台的包在 dist 里，清单自动收全。
$Platform = if ($Platform) { $Platform } else { $cfg.Platform }
$name = "$App-$Version-$Platform"
# exe 后缀跟着宿主走：Windows 上是 .exe，Linux / macOS 上没有
# （$IsWindows 只有 PowerShell 7 才有；用 5.1 跑本脚本时它是 $null，会去找无后缀的文件）
$onWindows = if ($null -ne $IsWindows) { $IsWindows } else { $env:OS -eq 'Windows_NT' }
$ext = if ($onWindows) { '.exe' } else { '' }
# macOS 不给裸二进制：要打成 .app（Info.plist + Contents/MacOS/），否则没有 Dock 图标、
# 拿不到前台激活，arm64 上未签名的裸可执行文件还会直接被内核杀掉。
$onMac = $Platform -like 'macos-*'
# -Target 走交叉编译（如 Intel 的 mac runner 上出 aarch64 包）：cargo 的输出会落到
# target/<triple>/release，不能再去 target/release 找。留空就是原生编译。
$outDir = if ($Target) { "target/$Target/release" } else { 'target/release' }
Write-Step "版本 $Version（tag $tag，平台 $Platform$(if ($Target) { "，目标 $Target" })）"

$commit = (git rev-parse --short HEAD).Trim()
$branch = (git rev-parse --abbrev-ref HEAD).Trim()
$dirty = (git status --porcelain)
if ($dirty) {
    Write-Host '工作区有未提交改动，包里会带上它们：' -ForegroundColor Yellow
    $dirty -split "`n" | Where-Object { $_ } | ForEach-Object { Write-Host "  $_" }
}

foreach ($proc in $cfg.KillNames) {
    Get-Process $proc -ErrorAction SilentlyContinue | Stop-Process -Force
}
if ($cfg.KillNames) { Start-Sleep -Milliseconds 300 }

if (-not $SkipBuild) {
    Write-Step '编译 release'
    # 本机是离线缓存编的；CI 上没有 vendor 目录，必须放它去拉 crate。
    # 注意别写成 `cargo build @offline ...`：`if` 返回 @() 时会被压成 $null，而把标量字符串
    # 直接 splat 进原生命令时 PowerShell 会按字符拆开，cargo 只看到一个 "-"。这里先拼成数组。
    $offlineArgs = if ($env:CI) { @() } else { @('--offline') }
    $buildArgs = @('build') + @($offlineArgs) + @('--release')
    if ($Target) { $buildArgs += @('--target', $Target) }
    foreach ($pkg in $cfg.Packages) { $buildArgs += @('-p', $pkg) }
    cargo @buildArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo build 失败（$LASTEXITCODE）" }
}

$built = "$(Get-Date -Format 'yyyy-MM-dd') · 分支 $branch · 提交 $commit"
$stage = "stage/$name"
if (Test-Path 'stage') { Remove-Item 'stage' -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null

$produced = @()
if ($onMac) {
    # .app 骨架：Contents/MacOS 放可执行文件，Info.plist 交代包名与版本，
    # PkgInfo 让 Finder 一眼认出这是 APPL。图标先不塞（仓库里只有 Windows 的 .ico）。
    Write-Step "打 macOS 应用包 $App.app"
    $bundle = "$stage/$App.app"
    $macosDir = "$bundle/Contents/MacOS"
    New-Item -ItemType Directory -Force -Path $macosDir | Out-Null
    New-Item -ItemType Directory -Force -Path "$bundle/Contents/Resources" | Out-Null
    foreach ($stem in $cfg.ExeMap.Keys) {
        $from = "$outDir/$stem$ext"
        if (-not (Test-Path $from)) { throw "缺产物：$from" }
        Copy-Item $from "$macosDir/$($cfg.ExeMap[$stem])"
        $produced += $from
    }
    $plist = @"
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>$App</string>
    <key>CFBundleDisplayName</key><string>$App</string>
    <key>CFBundleIdentifier</key><string>com.fcmp.fastcompare</string>
    <key>CFBundleExecutable</key><string>$App</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleShortVersionString</key><string>$Version</string>
    <key>CFBundleVersion</key><string>$Version</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSRequiresAquaSystemAppearance</key><false/>
</dict>
</plist>
"@
    Set-Content -LiteralPath "$bundle/Contents/Info.plist" -Value $plist -Encoding utf8 -NoNewline
    Set-Content -LiteralPath "$bundle/Contents/PkgInfo" -Value 'APPL????' -Encoding ascii -NoNewline
    # 临时签名（ad-hoc）：Apple Silicon 上完全未签名的可执行文件会被内核直接杀掉，
    # 本地 `cargo build` 出来的也一样。正式分发还需要开发者证书 + 公证，这里先保证能打开。
    if (Get-Command codesign -ErrorAction SilentlyContinue) {
        & codesign --force --deep --sign - $bundle
        if ($LASTEXITCODE -ne 0) { Write-Host '临时签名失败，包仍会产出（首次打开要多点一次右键→打开）' -ForegroundColor Yellow }
    }
} else {
    foreach ($stem in $cfg.ExeMap.Keys) {
        $from = "$outDir/$stem$ext"
        $to = "$($cfg.ExeMap[$stem])$ext"
        if (-not (Test-Path $from)) { throw "缺产物：$from" }
        Copy-Item $from "$stage/$to"
        $produced += $from
    }
    foreach ($src in $cfg.Extra.Keys) {
        if (-not (Test-Path $src)) {
            Write-Host "跳过缺失的随包文件：$src" -ForegroundColor Yellow
            continue
        }
        Copy-Item $src "$stage/$($cfg.Extra[$src])"
    }
}

if ($cfg.Readme) {
    $text = Get-Content $cfg.Readme -Raw -Encoding utf8
    $text.Replace('{{BUILD}}', $built) | Set-Content "$stage/$($cfg.ReadmeAs)" -Encoding utf8
}

New-Item -ItemType Directory -Force -Path 'dist' | Out-Null
if ($cfg.DistFlat -and -not $onMac) {
    foreach ($stem in $cfg.ExeMap.Keys) {
        Copy-Item "$outDir/$stem$ext" "dist/$($cfg.ExeMap[$stem])$ext" -Force
    }
    if ($cfg.Readme) { Copy-Item "$stage/$($cfg.ReadmeAs)" "dist/$($cfg.ReadmeAs)" -Force }
}

$asset = "dist/$name.$Archive"
if (Test-Path $asset) { Remove-Item $asset -Force }
Write-Step "打包 dist/$name.$Archive"
if ($Archive -eq 'tar.gz') {
    # Windows 自带 GNU tar：绝对路径里的 `C:` 会被当成远程主机，所以进 stage 用相对输出。
    Push-Location $stage
    try { tar -czf "../../dist/$name.$Archive" . ; $tarCode = $LASTEXITCODE } finally { Pop-Location }
    if ($tarCode -ne 0) { throw "tar 打包失败（$tarCode）" }
} elseif ($onMac -and (Get-Command zip -ErrorAction SilentlyContinue)) {
    # macOS 上用 zip -y：要保住 .app 里的可执行位（Compress-Archive 会把它抹成 644，
    # 解压出来的 app 点了没反应）以及 .app 内部的符号链接。
    # 输出路径必须先在进 stage 之前算成绝对路径：包文件这时还不存在，
    # Resolve-Path 会直接报 "Cannot find path"（mac 腿第一次跑就是这么红的）。
    $assetFull = [System.IO.Path]::GetFullPath((Join-Path (Get-Location) $asset))
    Push-Location $stage
    try { zip -qry $assetFull . ; $zipCode = $LASTEXITCODE } finally { Pop-Location }
    if ($zipCode -ne 0) { throw "zip 打包失败（$zipCode）" }
} else {
    Compress-Archive -Path "$stage/*" -DestinationPath $asset -CompressionLevel Optimal
}

$assetItem = Get-Item $asset
$assetSha = (Get-FileHash $asset -Algorithm SHA256).Hash
if ($cfg.ShaFile) {
    "$assetSha  $($assetItem.Name)" | Set-Content "$asset.sha256" -Encoding ascii
}

# 清单：和 CI 用同一个脚本，保证本地包与线上包同名同摘要口径。
$baseArgs = @('tools/release/make-manifest.mjs', '--dir', 'dist', '--tag', $tag, '--version', $Version)
Write-Step '生成 dist/latest.json'
$ghArgs = $baseArgs + @('--base-url', "https://github.com/$($cfg.Slug)/releases/download/$tag/", '--out', 'dist/latest.json')
node @ghArgs
if ($LASTEXITCODE -ne 0) { throw "make-manifest 失败（$LASTEXITCODE）" }

if ($cfg.CopyManifestToRoot) {
    Copy-Item 'dist/latest.json' 'latest.json' -Force
    Write-Step '清单已同步到仓库根'
}

if ($Register -and $cfg.RegisterArgs) {
    $firstStem = @($cfg.ExeMap.Keys)[0]
    $exeForRegister = "$outDir/$firstStem$ext"
    Write-Step "注册：$exeForRegister $($cfg.RegisterArgs)"
    & $exeForRegister $cfg.RegisterArgs
}

$lines = @(
    "$App $Version（$Platform）",
    "构建：$built",
    "包：dist/$name.$Archive",
    ''
)
foreach ($stem in $cfg.ExeMap.Keys) {
    $item = Get-Item "$outDir/$stem$ext"
    $lines += ("{0,-22} {1,12:N0} B  SHA256 {2}" -f "$($cfg.ExeMap[$stem])$ext", $item.Length, (Get-FileHash $item -Algorithm SHA256).Hash)
}
$lines += ("{0,-22} {1,12:N0} B  SHA256 {2}" -f $assetItem.Name, $assetItem.Length, $assetSha)
if ($Notes) { $lines += '', $Notes }
$lines | Set-Content 'dist/VERSION.txt' -Encoding utf8

Write-Host ''
Write-Host "包  dist/$name.$Archive  $($assetItem.Length) B" -ForegroundColor Green
Write-Host "SHA256 $assetSha" -ForegroundColor Green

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
    git tag -a $tag -m "$App $Version"
    if ($LASTEXITCODE -ne 0) { throw "git tag 失败（$LASTEXITCODE）" }
}

Write-Step "推 $branch 与 $tag 到 origin"
git push origin $branch
if ($LASTEXITCODE -ne 0) { throw "git push 分支失败（$LASTEXITCODE）" }
git push origin $tag
if ($LASTEXITCODE -ne 0) { throw "git push tag 失败（$LASTEXITCODE）" }

Write-Host ''
Write-Host "已推送。CI 会出 $name.zip 与 latest.json：" -ForegroundColor Green
Write-Host "  https://github.com/$($cfg.Slug)/releases"
