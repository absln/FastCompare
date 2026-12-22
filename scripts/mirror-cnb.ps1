<#
补推 CNB 镜像：把 GitHub 上已发布的某个 tag 整套搬到 cnb.cool（Git 引用 + release 资产 + CNB 版清单）。

CI 的 release.yml 会自动做这件事（mirror-cnb → sync-cnb.yml）。这个脚本是「补推」用的：
CI 那次没跑成、或者仓库 secret 后来才配好，用它把旧 tag 补上，不用重新发版。

用法（PowerShell 7）：
    $env:CNB_TOKEN = '<CNB 访问令牌>'
    pwsh -File .\scripts\mirror-cnb.ps1                 # 补当前 Cargo.toml 的版本
    pwsh -File .\scripts\mirror-cnb.ps1 -Tag v0.1.6     # 补指定 tag
    pwsh -File .\scripts\mirror-cnb.ps1 -SkipPushRefs   # 只搬 release 资产，不动 Git 引用

需要：node（打包脚本与上传脚本都是 .mjs）、git 远端 origin 可推、CNB_TOKEN 有 repo-code:rw 与 release 写权限。
资产默认从 GitHub release 现下（`-AssetsDir` 可以指向本地已有的 dist 目录，省一次下载）。
国内直连 github.com 常常只有几十 KB/s，所以默认先走 `-Proxy` 的加速前缀（默认 gh-proxy.com），
下完拿 release 里记的 `sha256:` 摘要逐件核对，对不上就换直连再试——慢总比下到坏包强。
#>
param(
    [string]$Tag = '',
    [string]$Repo = 'absln/FastCompare',
    [string]$CnbRepository = 'absln/fastcompare',
    [string]$AssetsDir = '',
    [string]$Proxy = 'https://gh-proxy.com/',
    [switch]$SkipPushRefs,
    [switch]$SkipPullRefs
)

$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    if (-not $Tag) {
        $version = (Select-String -Path .\Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches.Groups[1].Value
        if (-not $version) { throw '读不到 Cargo.toml 里的 version' }
        $Tag = "v$version"
    }
    if (-not $env:CNB_TOKEN) { throw '先设置 $env:CNB_TOKEN（CNB 访问令牌）' }

    Write-Host "==> 补推 $Tag 到 cnb.cool/$CnbRepository"

    if (-not $SkipPushRefs) {
        # 令牌只出现在这一次 push 的 URL 里，不写进 .git/config：
        # 用 remote add 会把明文令牌永久留在本机仓库配置中。
        $pushUrl = "https://cnb:$env:CNB_TOKEN@cnb.cool/$CnbRepository.git"
        git fetch origin '+refs/heads/*:refs/mirror/branches/*' | Out-Null
        git push $pushUrl 'refs/mirror/branches/*:refs/heads/*' --force
        git push $pushUrl --tags --force
    }

    $work = Join-Path $env:TEMP "cnb-mirror-$Tag"
    if ($AssetsDir) {
        $work = $AssetsDir
    } else {
        New-Item -ItemType Directory -Force $work | Out-Null
        $assets = @(
            "FastCompare-$($Tag.TrimStart('v'))-windows-x64.zip",
            "FastCompare-$($Tag.TrimStart('v'))-windows-arm64.zip",
            "FastCompare-$($Tag.TrimStart('v'))-linux-x64.tar.gz",
            "FastCompare-$($Tag.TrimStart('v'))-linux-arm64.tar.gz",
            "FastCompare-$($Tag.TrimStart('v'))-macos-x64.zip",
            "FastCompare-$($Tag.TrimStart('v'))-macos-arm64.zip"
        )
        foreach ($name in $assets) {
            $path = Join-Path $work $name
            $want = (Invoke-RestMethod -Headers @{ 'User-Agent' = 'fc' } "https://api.github.com/repos/$Repo/releases/tags/$Tag").assets |
                Where-Object { $_.name -eq $name }
            if (-not $want) { throw "GitHub release $Tag 里没有 $name" }
            if ((Test-Path $path) -and (Get-Item $path).Length -eq $want.size) {
                Write-Host "    已有 $name"
                continue
            }
            Write-Host "==> 下载 $name（$([math]::Round($want.size / 1MB, 1)) MB）"
            # 先走加速前缀，摘要对不上或失败再退回直连：release 记着 sha256，坏包当场就能认出来。
            $sources = @()
            if ($Proxy) { $sources += $Proxy }
            $sources += ''
            $got = $false
            foreach ($base in $sources) {
                $label = if ($base) { $base } else { 'github.com 直连' }
                try {
                    Invoke-WebRequest -Uri ($base + $want.browser_download_url) -OutFile $path -TimeoutSec 3600
                } catch {
                    Write-Host "    失败（$label）：$($_.Exception.Message)"
                    continue
                }
                $have = 'sha256:' + (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLower()
                if (-not $want.digest -or $have -eq $want.digest) { $got = $true; break }
                Write-Host "    摘要不符（$label），换下一个来源"
                Remove-Item -LiteralPath $path -Force
            }
            if (-not $got) { throw "下载 $name 失败：所有来源都下不下来" }
        }
    }

    # CNB 版清单：资产地址换成本地镜像路径，摘要保持不变（就是刚下的那几个文件）。
    node tools/release/make-manifest.mjs --dir $work --tag $Tag --version $($Tag.TrimStart('v')) `
        --base-url "https://cnb.cool/$CnbRepository/-/releases/download/$Tag/" --out (Join-Path $work 'latest.json')

    $name = (Invoke-RestMethod -Headers @{ 'User-Agent' = 'fc' } "https://api.github.com/repos/$Repo/releases/tags/$Tag").name
    $bodyFile = Join-Path $work 'release-body.md'
    (Invoke-RestMethod -Headers @{ 'User-Agent' = 'fc' } "https://api.github.com/repos/$Repo/releases/tags/$Tag").body |
        Set-Content -LiteralPath $bodyFile -Encoding utf8

    $env:CNB_REPOSITORY = $CnbRepository
    node .github/scripts/sync-cnb-release.mjs --tag $Tag --name "$name" --body-file $bodyFile --assets-dir $work

    $probe = "https://cnb.cool/$CnbRepository/-/releases/download/$Tag/latest.json"
    for ($i = 1; $i -le 12; $i++) {
        try {
            $mirrored = Invoke-RestMethod -Uri $probe -TimeoutSec 25
            Write-Host "==> CNB 清单已生效：$($mirrored.releases[0].version)，$($mirrored.releases[0].assets.Count) 个资产"
            break
        } catch {
            Write-Host "    CNB 还没对外提供清单（第 $i/12 次），10 秒后再看"
            Start-Sleep 10
        }
    }
} finally {
    Pop-Location
}
