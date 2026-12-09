# Adds (or removes) the Explorer right-click entry for fcmp.
#
# Everything is written under HKEY_CURRENT_USER, so no admin rights are needed
# and nothing outside this user's profile is touched.
#
#   .\scripts\install-context-menu.ps1              # register
#   .\scripts\install-context-menu.ps1 -Uninstall   # remove
#   .\scripts\install-context-menu.ps1 -Exe C:\path\to\fcmp-gui.exe
#
# Right-click one file or folder, then another: every click forwards its path to
# the window that is already open (or starts it), and the second click completes
# the pair. Selecting two items at once sends both paths in a single call.

param(
    [string]$Exe = "",
    [switch]$Uninstall
)

$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
if (-not $Exe) {
    $Exe = Join-Path $root "fc-gui\src-tauri\target\release\fcmp-gui.exe"
}

$label = "在 fcmp 中比较"
# `*` would be read as a wildcard by the registry provider, so the keys are
# handled through the .NET API instead, which takes plain literal names.
$parents = @(
    "Software\Classes\*\shell",
    "Software\Classes\Directory\shell",
    "Software\Classes\Drive\shell"
)
$hkcu = [Microsoft.Win32.Registry]::CurrentUser

if ($Uninstall) {
    $removed = 0
    foreach ($parent in $parents) {
        $key = "$parent\fcmp"
        try {
            $hkcu.DeleteSubKeyTree($key, $false)
            $removed++
        }
        catch [System.ArgumentException] {
            # Nothing registered for this parent.
        }
    }
    Write-Host "已移除 $removed 个右键菜单项。"
    return
}

if (-not (Test-Path -LiteralPath $Exe)) {
    throw "找不到可执行文件：$Exe`n先构建：cargo build --release --features custom-protocol --manifest-path fc-gui\src-tauri\Cargo.toml"
}
$exe = (Resolve-Path -LiteralPath $Exe).Path

foreach ($parent in $parents) {
    $key = $hkcu.CreateSubKey("$parent\fcmp")
    # The unnamed value is the text Explorer prints in the menu.
    $key.SetValue("", $label)
    $key.SetValue("Icon", "$exe,0")
    # Lets Explorer pass every selected path, not just the first one.
    $key.SetValue("MultiSelectModel", "Player")
    $key.Close()

    $command = $hkcu.CreateSubKey("$parent\fcmp\command")
    $command.SetValue("", "`"$exe`" %*")
    $command.Close()
}

Write-Host "已注册右键菜单，使用 $exe"
foreach ($parent in $parents) {
    $key = $hkcu.OpenSubKey("$parent\fcmp\command")
    Write-Host "  $parent\fcmp"
    Write-Host "    -> $($key.GetValue(''))"
    $key.Close()
}
Write-Host "在资源管理器里对第一个文件或目录右键「$label」，再对第二个做同样操作。"
