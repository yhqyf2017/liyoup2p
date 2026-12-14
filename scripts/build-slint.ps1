# 励联 LiLink 新版 Windows 桌面客户端一键构建（Rust + Slint）
# 产出：
#   gui-slint\dist\LiLink-pc-<ver>.zip（PC 自动更新包）
#   gui-slint\dist\package\LiYouP2P.exe + liyou-agent.exe（安装器输入）
#   installer\dist\LiLink-Setup-<ver>.exe（安装包，需 Inno Setup）
# 说明：Win7 不使用本脚本，请继续运行 scripts\build-win7.ps1。
param(
    # 可复用已有编译缓存；默认使用独立的 target-release 目录。
    [string]$CargoTargetDir = 'target-release'
)
$ErrorActionPreference = 'Stop'

$Root = Split-Path -Parent $PSScriptRoot
$Project = Join-Path $Root 'gui-slint'
$Dist = Join-Path $Project 'dist'
$Package = Join-Path $Dist 'package'
$Cargo = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
$Go = 'D:\soft\go\bin\go.exe'
$Winres = Join-Path $env:USERPROFILE 'go\bin\go-winres.exe'
$ISCC = 'D:\soft\innosetup\ISCC.exe'

if (-not (Test-Path $Cargo)) { throw "未找到 Rust 构建工具：$Cargo" }
if (-not (Test-Path $Winres)) { throw "未找到 Windows 资源工具：$Winres" }

Push-Location $Project
try {
    $cargoToml = Get-Content (Join-Path $Project 'Cargo.toml') -Raw
    $match = [regex]::Match($cargoToml, '(?m)^version\s*=\s*"([^"]+)"')
    if (-not $match.Success) { throw '无法从 Cargo.toml 读取版本号' }
    $Version = $match.Groups[1].Value
    if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "版本号格式不正确：$Version" }
    $fourPart = "$Version.0"

    $manifest = Get-Content (Join-Path $Project 'app.manifest') -Raw
    if ($manifest -notmatch [regex]::Escape("version=`"$fourPart`"")) {
        throw "app.manifest 版本未同步为 $fourPart"
    }
    $winresJson = Get-Content (Join-Path $Project 'winres.json') -Raw
    foreach ($expected in @($fourPart, $Version)) {
        if (-not $winresJson.Contains($expected)) { throw "winres.json 版本未同步为 $expected" }
    }
    $slint = Get-Content (Join-Path $Project 'ui\app.slint') -Raw
    if ($slint -notmatch [regex]::Escape("app-version: `"$Version`"")) {
        throw "ui/app.slint 默认版本未同步为 $Version"
    }
    $iss = Get-Content (Join-Path $Root 'installer\LiLink.iss') -Raw
    if ($iss -notmatch [regex]::Escape('#define MyAppVersion "' + $Version + '"')) {
        throw "installer/LiLink.iss 版本未同步为 $Version"
    }

    Write-Host "[1/5] 编译客户端 $Version ..."
    $targetDir = if ([System.IO.Path]::IsPathRooted($CargoTargetDir)) {
        $CargoTargetDir
    } else {
        Join-Path $Project $CargoTargetDir
    }
    $env:CARGO_TARGET_DIR = $targetDir
    # GNU 工具链的 self-contained 目录包含 dlltool；部分环境不会自动加入 PATH。
    $rustLibBin = Join-Path $env:USERPROFILE '.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained'
    if (Test-Path (Join-Path $rustLibBin 'dlltool.exe')) {
        # 放在末尾：优先使用完整 MinGW 的 gcc/as，避免 Rust 自带的精简链接器找不到 crt2.o。
        $env:PATH = "$env:PATH;$rustLibBin"
    }
    if (-not (Get-Command as.exe -ErrorAction SilentlyContinue)) {
        Write-Warning '未找到 GNU 汇编器 as.exe。若编译 Windows 系统依赖失败，请安装完整 MinGW-w64，并将其 bin 目录加入 PATH；已有编译缓存时可继续。'
    }
    & $Cargo build --offline --release --bin lilink-slint
    if ($LASTEXITCODE -ne 0) { throw '客户端编译失败' }

    $rawExe = Join-Path $targetDir 'release\lilink-slint.exe'
    if (-not (Test-Path $rawExe)) { throw "未找到编译产物：$rawExe" }

    New-Item $Package -ItemType Directory -Force | Out-Null
    $guiExe = Join-Path $Package 'LiYouP2P.exe'
    Copy-Item $rawExe $guiExe -Force

    Write-Host '[2/5] 写入应用图标、管理员清单和版本信息 ...'
    & $Winres patch --in winres.json --no-backup --delete $guiExe
    if ($LASTEXITCODE -ne 0) { throw '写入 Windows 资源失败' }

    $versionInfo = (Get-Item $guiExe).VersionInfo
    if ($versionInfo.ProductVersion -ne $Version) {
        throw "exe 产品版本校验失败：$($versionInfo.ProductVersion)，应为 $Version"
    }
    Add-Type -AssemblyName System.Drawing
    $icon = [Drawing.Icon]::ExtractAssociatedIcon($guiExe)
    if ($null -eq $icon -or $icon.Width -le 0) {
        throw 'exe 应用图标校验失败'
    }
    $icon.Dispose()

    Write-Host '[3/5] 准备连接程序 ...'
    if (Test-Path $Go) {
        $env:GOPROXY = 'https://goproxy.cn,direct'
        Push-Location (Join-Path $Root 'agent-go')
        try {
            & $Go build -trimpath -ldflags '-s -w' -o (Join-Path $Package 'liyou-agent.exe') ./cmd/agent
            if ($LASTEXITCODE -ne 0) { throw '连接程序编译失败' }
        } finally {
            Pop-Location
        }
    } else {
        $existing = Join-Path $Root 'liyou-agent.exe'
        if (-not (Test-Path $existing)) { throw "未找到 Go，且没有现成连接程序：$existing" }
        Copy-Item $existing (Join-Path $Package 'liyou-agent.exe') -Force
        Write-Warning "未找到 Go，已复用现有 liyou-agent.exe"
    }

    Write-Host '[4/5] 生成 PC 更新包 ...'
    $zip = Join-Path $Dist "LiLink-pc-$Version.zip"
    Compress-Archive -Path (Join-Path $Package '*') -DestinationPath $zip -Force
    $hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Host "[OK] $zip"
    Write-Host "SHA256 $hash"

    Write-Host '[5/5] 生成安装包 ...'
    if (Test-Path $ISCC) {
        Push-Location (Join-Path $Root 'installer')
        try {
            & $ISCC 'LiLink.iss'
            if ($LASTEXITCODE -ne 0) { throw '安装包构建失败' }
        } finally {
            Pop-Location
        }
        Write-Host "[OK] $(Join-Path $Root "installer\dist\LiLink-Setup-$Version.exe")"
    } else {
        Write-Warning "未找到 Inno Setup（$ISCC），已跳过安装包"
    }
} finally {
    Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
    Pop-Location
}
