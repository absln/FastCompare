<#
.SYNOPSIS
    打印归档解析相关依赖的当前版本、直接引用处与安全复核入口。

.DESCRIPTION
    归档解析库是长期安全维护面：Beyond Compare 5.2.x 就连续多个版本跟进 7-zip、
    UnRAR、bzip2、LZMA 的上游更新并修 CVE。本仓库的规矩是「升级只手动、每次留复核
    记录」，所以先要一眼看到当前到底用了哪些版本。清单与步骤见
    docs/归档依赖复核清单.md。

.EXAMPLE
    .\tools\dev\archive-deps.ps1
    .\tools\dev\archive-deps.ps1 -Audit      # 顺带跑 cargo audit（需要已安装，且能联网取库）
#>
param(
    [switch]$Audit
)

$ErrorActionPreference = 'Stop'
$repo = Resolve-Path (Join-Path $PSScriptRoot '..')
Push-Location $repo
try {
    $sdk = 'C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64'
    if (Test-Path $sdk) { $env:PATH = "$sdk;$env:PATH" }

    # 关心这些 crate：直接解析归档 / 压缩流的，和它们最常换的下游实现。
    $names = @(
        'zip', 'sevenz-rust', 'rar-reader', 'rar-rs', 'tempfile',
        'flate2', 'image', 'zstd', 'bzip2', 'xz2', 'lzma-rs', 'unrar'
    )
    $lock = Get-Content -LiteralPath (Join-Path $repo 'Cargo.lock') -Raw

    $rows = foreach ($name in $names) {
        $pattern = '(?ms)^name = "' + [regex]::Escape($name) + '"\r?\nversion = "([^"]+)"'
        $versions = [regex]::Matches($lock, $pattern) | ForEach-Object { $_.Groups[1].Value }
        $usedBy = Select-String -Path (Join-Path $repo 'crates\*\Cargo.toml') -Pattern "^$([regex]::Escape($name)) = " |
            ForEach-Object { Split-Path (Split-Path $_.Path -Parent) -Leaf }
        [pscustomobject]@{
            crate   = $name
            version = if ($versions) { $versions -join ', ' } else { '未使用' }
            直接使用 = if ($usedBy) { ($usedBy | Sort-Object -Unique) -join ', ' } else { '（传递依赖）' }
        }
    }
    $rows | Format-Table -AutoSize | Out-String | Write-Output

    Write-Output '复核步骤（改依赖前先看 docs/归档依赖复核清单.md）：'
    Write-Output '  1. cargo test --offline --workspace -- --skip recycle_moves_to_the_bin_and_restores'
    Write-Output '  2. 归档读写回归：archive_write_test / tar / dirdiff 三组用例'
    Write-Output '  3. 手工验一遍：加密归档只报“可能已加密”、坏归档报可读错误、失败后原容器不变'
    Write-Output '  4. cargo audit 的告警在 docs/归档依赖复核清单.md 里登记一次'

    if ($Audit) {
        if (Get-Command cargo-audit -ErrorAction SilentlyContinue) {
            & cargo audit
        } else {
            Write-Output '（未安装 cargo-audit：cargo install cargo-audit 后再跑 -Audit）'
        }
    }
} finally {
    Pop-Location
}
