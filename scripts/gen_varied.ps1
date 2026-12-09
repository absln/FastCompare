param(
  [string]$Dir = "bench-out",
  [int]$Lines = 300000,
  [int]$Every = 3000
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$Dir = Join-Path $root $Dir
if (-not (Test-Path $Dir)) { New-Item -ItemType Directory -Path $Dir | Out-Null }

$left = Join-Path $Dir "varied_a.txt"
$right = Join-Path $Dir "varied_b.txt"

# Every line carries its own sequence number, so each line is unique in the file
# and the anchor pass has something to work with — like a real log with ids.
$tpl = "2026-12-09T10:21:05Z INFO  worker[0042] seq={0:D7} task=demo step=compare status=ok detail=unique line for anchor testing"

$sw = [System.IO.StreamWriter]::new($left, $false, [System.Text.UTF8Encoding]::new($false), 1MB)
try {
  for ($i = 0; $i -lt $Lines; $i++) { $sw.Write(($tpl -f $i)); $sw.Write("`n") }
} finally { $sw.Dispose() }

Copy-Item -Path $left -Destination $right -Force

# Rewrite one line every $Every lines in place (same byte length).
$lineBytes = [System.Text.Encoding]::UTF8.GetByteCount(($tpl -f 0)) + 1
$altTpl = "2026-12-09T10:21:05Z WARN  worker[0042] seq={0:D7} task=demo step=compare status=KO detail=unique line for anchor testing"
$altBytes = [System.Text.Encoding]::UTF8.GetByteCount(($altTpl -f 0)) + 1
if ($altBytes -ne $lineBytes) { throw "variant line length mismatch ($lineBytes vs $altBytes)" }

$stream = [System.IO.File]::Open($right, "Open", "ReadWrite")
$written = 0
try {
  for ($i = 0; $i -lt $Lines; $i += $Every) {
    $payload = [System.Text.Encoding]::UTF8.GetBytes(($altTpl -f $i) + "`n")
    $stream.Seek([int64]$i * $lineBytes, "Begin") | Out-Null
    $stream.Write($payload, 0, $payload.Length)
    $written++
  }
} finally {
  $stream.Dispose()
}

"varied: $left / $right  {0:N1} MB each, {1:N0} lines, {2} changed lines" -f `
  ((Get-Item $left).Length / 1MB), $Lines, $written
