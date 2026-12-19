# 在 CI 上给 GPUI 的 release 构建找 Windows SDK 里的 fxc.exe。
#
# GPUI 的 HLSL 着色器由 build script 在构建期调用 fxc 编译，runner 装了 SDK 但 fxc 不在 PATH，
# 所以把路径写进 GPUI_FXC_PATH。fxc 必须和 runner 同架构（arm64 的 fxc 不能在 x64 上跑）。
#
# 单独成文件而不是写在 workflow 的 run 里：workflow 越短越不容易踩 YAML/表达式解析的坑，
# 本地也能直接跑一次验脚本本身。
$ErrorActionPreference = 'Stop'

$arch = if ($env:RUNNER_ARCH -eq 'ARM64') { 'arm64' } else { 'x64' }
$roots = @(
    "${env:ProgramFiles(x86)}\Windows Kits\10\bin",
    "$env:ProgramFiles\Windows Kits\10\bin"
)
$candidates = foreach ($root in $roots) {
    if (Test-Path $root) {
        Get-ChildItem -Path $root -Filter fxc.exe -Recurse -ErrorAction SilentlyContinue
    }
}
$fxc = $candidates | Where-Object { $_.FullName -match "\\$arch\\fxc\.exe$" } | Select-Object -First 1
if (-not $fxc) { $fxc = $candidates | Select-Object -First 1 }
if (-not $fxc) { throw 'fxc.exe not found in the Windows SDK' }

Write-Host "fxc ($arch): $($fxc.FullName)"
"GPUI_FXC_PATH=$($fxc.FullName)" | Out-File -FilePath $env:GITHUB_ENV -Append -Encoding utf8

# panic 位置里的绝对路径改短前缀：包小一点，换台机器打出来的包也更接近。
$registry = Join-Path $env:USERPROFILE '.cargo\registry\src\index.crates.io-1949cf8c6b5b557f'
"RUSTFLAGS=--remap-path-prefix=$registry=/cargo --remap-path-prefix=$env:GITHUB_WORKSPACE=/fastcompare" |
    Out-File -FilePath $env:GITHUB_ENV -Append -Encoding utf8
