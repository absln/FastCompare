param(
    [string]$Out = "app-icon.png",
    [int]$Size = 1024
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing

$bmp = [System.Drawing.Bitmap]::new($Size, $Size)
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias

function New-RoundedPath([single]$x, [single]$y, [single]$w, [single]$h, [single]$r) {
    $path = [System.Drawing.Drawing2D.GraphicsPath]::new()
    $d = $r * 2
    $path.AddArc($x, $y, $d, $d, 180, 90)
    $path.AddArc($x + $w - $d, $y, $d, $d, 270, 90)
    $path.AddArc($x + $w - $d, $y + $h - $d, $d, $d, 0, 90)
    $path.AddArc($x, $y + $h - $d, $d, $d, 90, 90)
    $path.CloseFigure()
    return $path
}

# backdrop
$g.Clear([System.Drawing.Color]::FromArgb(255, 15, 17, 21))
$bg = New-RoundedPath 40 40 ($Size - 80) ($Size - 80) 180
$brush = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(255, 22, 26, 34))
$g.FillPath($brush, $bg)

# two panes
$green = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(255, 126, 226, 168))
$red = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(255, 255, 139, 139))
$muted = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(255, 37, 43, 54))

$left = New-RoundedPath 140 200 320 620 40
$right = New-RoundedPath 564 200 320 620 40
$g.FillPath($muted, $left)
$g.FillPath($muted, $right)

# bars: left pane, then right pane shifted down by one row
for ($i = 0; $i -lt 5; $i++) {
    $y = 260 + $i * 105
    $g.FillRectangle($green, 190, $y, 220, 34)
    $g.FillRectangle($red, 614, ($y + 52), 220, 34)
}

$g.Dispose()
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
$bmp.Dispose()

"icon written: $Out ({0}x{1})" -f $Size, $Size
