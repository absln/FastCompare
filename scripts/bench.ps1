param(
    [int]$SizeMB = 200,
    [int]$Runs = 3
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root "target\release\fcmp.exe"

if (-not (Test-Path $exe)) {
    throw "release binary not found. run: cargo build --release -p fcmp"
}

& (Join-Path $PSScriptRoot "gen_big_file.ps1") -SizeMB $SizeMB | Out-Host

$dir = Join-Path $root "bench-out"
$a = Join-Path $dir "big_a.txt"
$b = Join-Path $dir "big_b.txt"
$out = Join-Path $dir "run.out"

"--- bench: {0} MB, {1} run(s) ---" -f $SizeMB, $Runs

for ($run = 1; $run -le $Runs; $run++) {
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $proc = Start-Process -FilePath $exe `
        -ArgumentList @($a, $b, "--stats-only") `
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
    "run {0}: {1:N2} s, peak working set {2:N0} MB, exit {3}, {4}" -f `
        $run, $sw.Elapsed.TotalSeconds, ($peak / 1MB), $proc.ExitCode, $result
}
