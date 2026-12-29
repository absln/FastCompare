<#
.SYNOPSIS
    把指定进程的主窗口按物理像素截成 PNG（界面实机复核用）。

.DESCRIPTION
    GPUI 是自绘界面，Windows 无障碍树里看不到内容，GDI 的 CopyFromScreen 在非交互
    桌面/高 DPI 会话里又会拿到缩放后的坐标。这里先声明 DPI 感知，再用 PrintWindow
    让窗口自己把内容画到一张位图上——不需要前台激活，也不受屏幕缩放影响。

.EXAMPLE
    .\tools\dev\capture-window.ps1 -ProcessId 1234 -Out D:\tmp\shot.png
#>
param(
    [Parameter(Mandatory = $true)][int]$ProcessId,
    [Parameter(Mandatory = $true)][string]$Out,
    [switch]$KeepDpiUnaware
)

Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public class WinShot {
    [DllImport("shcore.dll")] public static extern int SetProcessDpiAwareness(int value);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out RECT rect);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hwnd, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr hwnd);
    public struct RECT { public int Left, Top, Right, Bottom; }
}
'@

if (-not $KeepDpiUnaware) {
    # 2 = per-monitor aware；进程里第二次调用会返回 E_ACCESSDENIED，忽略即可。
    [WinShot]::SetProcessDpiAwareness(2) | Out-Null
}

$process = Get-Process -Id $ProcessId -ErrorAction Stop
$hwnd = $process.MainWindowHandle
if ($hwnd -eq [IntPtr]::Zero) { throw "进程 $ProcessId 没有主窗口（还没创建好？）" }

$rect = New-Object WinShot+RECT
if (-not [WinShot]::GetWindowRect($hwnd, [ref]$rect)) { throw "GetWindowRect 失败" }
$width = $rect.Right - $rect.Left
$height = $rect.Bottom - $rect.Top
if ($width -le 0 -or $height -le 0) { throw "窗口尺寸异常：${width}x${height}" }

$bitmap = New-Object Drawing.Bitmap $width, $height
$graphics = [Drawing.Graphics]::FromImage($bitmap)
$hdc = $graphics.GetHdc()
try {
    # flags = 2（PW_RENDERFULLCONTENT）：DirectComposition 内容也能拿到。
    $ok = [WinShot]::PrintWindow($hwnd, $hdc, 2)
} finally {
    $graphics.ReleaseHdc($hdc)
    $graphics.Dispose()
}

$dir = Split-Path -Parent $Out
if ($dir -and -not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
$bitmap.Save($Out, [Drawing.Imaging.ImageFormat]::Png)
$bitmap.Dispose()

[pscustomobject]@{
    Path   = $Out
    Width  = $width
    Height = $height
    Dpi    = [WinShot]::GetDpiForWindow($hwnd)
    PrintWindow = $ok
}
