param(
  [Parameter(Mandatory)][string]$Left,
  [Parameter(Mandatory)][string]$Right,
  [int]$Runs = 2,
  [string[]]$Extra = @()
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root "target\release\fcmp.exe"
$out = Join-Path $root "bench-out\run-pair.out"

foreach ($run in 1..$Runs) {
  $sw = [System.Diagnostics.Stopwatch]::StartNew()
  $proc = Start-Process -FilePath $exe -ArgumentList (@($Left, $Right, "--stats-only") + $Extra) `
    -NoNewWindow -PassThru -RedirectStandardOutput $out
  $peak = 0
  while (-not $proc.HasExited) {
    try {
      $cur = (Get-Process -Id $proc.Id -ErrorAction Stop).WorkingSet64
      if ($cur -gt $peak) { $peak = $cur }
    } catch { }
    Start-Sleep -Milliseconds 25
  }
  $proc.WaitForExit()
  $sw.Stop()
  $result = (Get-Content $out -Tail 3) -join " | "
  "run {0}: {1:N2} s, peak {2:N0} MB, exit {3}, {4}" -f `
    $run, $sw.Elapsed.TotalSeconds, ($peak / 1MB), $proc.ExitCode, $result
}
