param(
    [int]$SizeMB = 200,
    [string]$Dir = "bench-out"
)

$ErrorAllow = $ErrorActionPreference
$ErrorActionPreference = "Stop"

if (-not (Test-Path $Dir)) { New-Item -ItemType Directory -Path $Dir | Out-Null }

$a = Join-Path $Dir "big_a.txt"
$b = Join-Path $Dir "big_b.txt"

# One megabyte of repetitive-but-realistic log lines, written $SizeMB times.
$line = "2026-12-09T10:21:05Z INFO  worker[0042] task=demo step=compare status=ok detail=this line is intentionally repetitive to make the diff behave like a real log file`n"
$block = $line * 16384
$blockBytes = [System.Text.Encoding]::UTF8.GetByteCount($block)
$blocks = [math]::Max(1, [math]::Ceiling(($SizeMB * 1MB) / $blockBytes))

$sw = [System.IO.StreamWriter]::new($a, $false, [System.Text.UTF8Encoding]::new($false), 1MB)
try {
    for ($i = 0; $i -lt $blocks; $i++) { $sw.Write($block) }
}
finally { $sw.Dispose() }

# B is A with a single inserted line at the top: one cheap change, but every
# following line shifts, which is the worst case for a naive line diff.
$bStream = [System.IO.File]::Create($b)
try {
    $prefix = [System.Text.Encoding]::UTF8.GetBytes("2026-12-09T10:22:00Z WARN  bench inserted line`n")
    $bStream.Write($prefix, 0, $prefix.Length)
    $aStream = [System.IO.File]::OpenRead($a)
    try { $aStream.CopyTo($bStream, 1MB) } finally { $aStream.Dispose() }
}
finally { $bStream.Dispose() }

$sizeA = (Get-Item $a).Length / 1MB
$sizeB = (Get-Item $b).Length / 1MB
"generated: $a ({0:N1} MB), $b ({1:N1} MB), block {2} bytes x {3}" -f $sizeA, $sizeB, $blockBytes, $blocks
