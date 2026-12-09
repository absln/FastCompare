param(
  [string]$Dir = "bench-out",
  [int]$Every = 5000
)

$ErrorPreference = $ErrorActionPreference
$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
$Dir = Join-Path $root $Dir
$a = Join-Path $Dir "big_a.txt"
$c = Join-Path $Dir "big_c.txt"

if (-not (Test-Path $a)) { throw "run gen_big_file.ps1 first: $a missing" }

$line = "2026-12-09T10:21:05Z INFO  worker[0042] task=demo step=compare status=ok detail=this line is intentionally repetitive to make the diff behave like a real log file`n"
$lineBytes = [System.Text.Encoding]::UTF8.GetByteCount($line)
$alt = "2026-12-09T10:21:05Z WARN  worker[0042] task=demo step=compare status=KO detail=this line is intentionally repetitive to make the diff behave like a real log file`n"
$altBytes = [System.Text.Encoding]::UTF8.GetByteCount($alt)
if ($altBytes -ne $lineBytes) { throw "variant line must keep the same byte length ($lineBytes vs $altBytes)" }

Copy-Item -Path $a -Destination $c -Force

$size = (Get-Item $a).Length
$total = [math]::Floor($size / $lineBytes)

# Rewrite one line every $Every lines, in place: same byte length, nothing shifts.
$payload = [System.Text.Encoding]::UTF8.GetBytes($alt)
$stream = [System.IO.File]::Open($c, "Open", "ReadWrite")
$written = 0
try {
  for ($i = 0; $i -lt $total; $i += $Every) {
    $stream.Seek([int64]$i * $lineBytes, "Begin") | Out-Null
    $stream.Write($payload, 0, $payload.Length)
    $written++
  }
} finally {
  $stream.Dispose()
}

"scattered: $c ({0:N1} MB, {1:N0} lines, {2} changed lines)" -f `
  ((Get-Item $c).Length / 1MB), $total, $written
