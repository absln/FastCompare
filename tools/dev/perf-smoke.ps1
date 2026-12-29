<#
.SYNOPSIS
    性能预算冒烟：跑 perf_baseline，和 perf/baseline.json 比阈值。

.DESCRIPTION
    为什么不用 criterion：项目只要「改动前后有没有明显变慢」，不要统计显著性，
    也不想为基准再拖二十个依赖（见 docs/优化建议.md）。所以做成一次性脚本：

      - baseline.json 里存每个用例的中位耗时（release）；
      - 本次结果允许 max(基线 × 3, 基线 + 50 ms) 的抖动（虚拟机/干净缓存都够用）；
      - 超阈值退出码 1，可直接挂进本地 DoD 或 CI（CI 机器慢的话先 -Update 重存）。

.EXAMPLE
    .\tools\dev\perf-smoke.ps1
    .\tools\dev\perf-smoke.ps1 -Update      # 用本次结果覆盖 baseline（换机器/大版本后）
#>
param(
    [string]$Baseline = (Join-Path $PSScriptRoot '..\perf\baseline.json'),
    [switch]$Update,
    [double]$Factor = 3.0,
    [double]$SlackMs = 50.0
)

$ErrorActionPreference = 'Stop'
$repo = Resolve-Path (Join-Path $PSScriptRoot '..')
Push-Location $repo
try {
    # Windows 上 `cargo run` 需要清单/链接器在 PATH 里，构建脚本里补一次。
    $sdk = 'C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64'
    if (Test-Path $sdk) { $env:PATH = "$sdk;$env:PATH" }

    $raw = & cargo run --release --offline -p fc-core --example perf_baseline -- --json 2>&1
    if ($LASTEXITCODE -ne 0) { throw "perf_baseline 运行失败：$($raw -join '`n')" }

    # cargo 的 "Compiling / Running" 混在输出里：从第一个 { 截到最后一个 }。
    $joined = ($raw | ForEach-Object { "$_" }) -join "`n"
    $start = $joined.IndexOf('{')
    $end = $joined.LastIndexOf('}')
    if ($start -lt 0 -or $end -le $start) { throw "perf_baseline 没吐出 JSON" }
    $now = $joined.Substring($start, $end - $start + 1) | ConvertFrom-Json
    if ($Update) {
        $doc = [ordered]@{
            machine  = "$env:COMPUTERNAME / release"
            measured_at = (Get-Date -Format 'yyyy-MM-dd')
            how      = 'cargo run --release --offline -p fc-core --example perf_baseline -- --json（每条三遍取中位数）'
            cases    = $now.cases
        }
        $doc | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $Baseline -Encoding utf8
        Write-Output "已更新基线：$Baseline"
        $base = $now
    } else {
        $base = Get-Content -LiteralPath $Baseline -Raw | ConvertFrom-Json
    }

    $baseMap = @{}
    foreach ($case in $base.cases) { $baseMap[$case.name] = [double]$case.ms }

    $failed = 0
    $rows = foreach ($case in $now.cases) {
        $old = $baseMap[$case.name]
        if ($null -eq $old) {
            [pscustomobject]@{ 用例 = $case.name; 本次 = [math]::Round($case.ms, 1); 基线 = '—'; 阈值 = '—'; 结果 = '新用例' }
            continue
        }
        $limit = [math]::Max($old * $Factor, $old + $SlackMs)
        $ok = [double]$case.ms -le $limit
        if (-not $ok) { $failed++ }
        [pscustomobject]@{
            用例 = $case.name
            本次 = [math]::Round($case.ms, 1)
            基线 = $old
            阈值 = [math]::Round($limit, 1)
            结果 = if ($ok) { 'OK' } else { '超预算' }
        }
    }
    $rows | Format-Table -AutoSize | Out-String | Write-Output

    if ($failed -gt 0) {
        Write-Output "有 $failed 条超预算——先确认不是机器在忙，再决定优化还是 -Update 重存基线。"
        exit 1
    }
    Write-Output '全部在预算内。'
} finally {
    Pop-Location
}
