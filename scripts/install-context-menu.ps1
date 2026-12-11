# Adds (or removes) the Explorer right-click entries for fcmp.
#
# Everything is written under HKEY_CURRENT_USER, so no admin rights are needed
# and nothing outside this user's profile is touched.
#
#   .\scripts\install-context-menu.ps1              # register
#   .\scripts\install-context-menu.ps1 -Uninstall   # remove
#   .\scripts\install-context-menu.ps1 -Exe C:\path\to\fcmp-gui.exe
#
# File/folder/drive menus only carry two static verbs:
#   「选为左侧（fcmp）」 plants the comparison anchor.
#   「与左侧比较（fcmp）」 completes it.
# The second verb starts disabled with LegacyDisable. fcmp removes that value
# while a left anchor exists and puts it back when the anchor is cleared or the
# app exits, so a single selected item never offers a comparison that cannot run.
#
# The old 「比较两项（fcmp）」 verb is deleted on install: a static Explorer verb
# cannot know whether one or two items are selected, so it was showing up even
# for a single item. Pick one item as the left, then right-click the second.

param(
    [string]$Exe = "",
    [switch]$Uninstall
)

$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
$packageExe = Join-Path $PSScriptRoot "fcmp-gui.exe"
$buildExe = Join-Path $root "fc-gui\src-tauri\target\release\fcmp-gui.exe"
if (-not $Exe) {
    if (Test-Path -LiteralPath $packageExe) {
        $Exe = $packageExe
    }
    else {
        $Exe = $buildExe
    }
}

$leftLabel = "选为左侧（fcmp）"
$withLabel = "与左侧比较（fcmp）"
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
        # `fcmp` is the retired "compare two" verb, removed from old installs.
        foreach ($verb in @("fcmp", "fcmp.left", "fcmp.with")) {
            $key = "$parent\$verb"
            try {
                $hkcu.DeleteSubKeyTree($key, $false)
                $removed++
            }
            catch [System.ArgumentException] {
                # Nothing registered for this parent.
            }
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
    # Drop the old unconditional "compare two" item if this is an upgrade.
    try {
        $hkcu.DeleteSubKeyTree("$parent\fcmp", $false)
    }
    catch [System.ArgumentException] {
    }

    $verb = $hkcu.CreateSubKey("$parent\fcmp.left")
    $verb.SetValue("", $leftLabel)
    $verb.SetValue("Icon", "$exe,0")
    $verb.SetValue("MultiSelectModel", "Single")
    $verb.Close()
    $command = $hkcu.CreateSubKey("$parent\fcmp.left\command")
    $command.SetValue("", "`"$exe`" --left `"%1`"")
    $command.Close()

    $verb = $hkcu.CreateSubKey("$parent\fcmp.with")
    $verb.SetValue("", $withLabel)
    $verb.SetValue("Icon", "$exe,0")
    $verb.SetValue("MultiSelectModel", "Single")
    # Start hidden; fcmp enables it after an anchor is planted.
    $verb.SetValue("LegacyDisable", "")
    $verb.Close()
    $command = $hkcu.CreateSubKey("$parent\fcmp.with\command")
    $command.SetValue("", "`"$exe`" --with `"%1`"")
    $command.Close()
}

Write-Host "已注册右键菜单，使用 $exe"
foreach ($parent in $parents) {
    foreach ($verb in @("fcmp.left", "fcmp.with")) {
        $key = $hkcu.OpenSubKey("$parent\$verb\command")
        Write-Host "  $parent\$verb"
        Write-Host "    -> $($key.GetValue(''))"
        $key.Close()
    }
}
Write-Host "右键第一个文件或目录选「$leftLabel」，再右键第二个选「$withLabel」，即在新标签页比较。"
Write-Host "「$withLabel」在未选左侧时隐藏；fcmp 会随锚点状态自动显示或隐藏。"
