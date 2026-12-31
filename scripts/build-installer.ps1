<#
.SYNOPSIS
    用 Tauri 构建桌面端并产出安装包（Windows 默认 NSIS，macOS 用 -Bundles dmg,app）。

.DESCRIPTION
    前置条件：
      - Windows：已安装 MSVC 工具链（先跑 scripts\install-msvc.ps1）；
      - macOS：已安装 Xcode Command Line Tools；
      - Rust 工具链 stable（Windows 需 stable-x86_64-pc-windows-msvc）。

    脚本会：
      1) 校验 MSVC / Rust 工具链；
      2) 定位 cargo-tauri（PATH 或仓库旁的 .toolchain\tauri-cli\cargo-tauri.exe）；
      3) 在 apps\desktop 下执行 cargo tauri build，产出安装包到 target\release\bundle\。

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1

.EXAMPLE
    pwsh scripts/build-installer.ps1 -Bundles dmg,app
#>
[CmdletBinding()]
param(
    [string]$Bundles = '',
    [string]$Toolchain = 'stable-x86_64-pc-windows-msvc',
    [switch]$SkipToolchainCheck
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$desktopDir = Join-Path $repoRoot 'apps\desktop'

function Fail([string]$msg) {
    Write-Host ''
    Write-Host "[错误] $msg" -ForegroundColor Red
    exit 1
}

# ---------- 1. 平台与工具链检查 ----------
$isWindowsHost = $env:OS -eq 'Windows_NT'
if ($isWindowsHost -and -not $SkipToolchainCheck) {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $vcPath = $null
    if (Test-Path $vswhere) {
        $vcPath = & $vswhere -latest -products * `
            -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
            -property installationPath 2>$null
    }
    if (-not $vcPath) {
        Fail '未检测到 MSVC 工具链。请先以管理员身份运行：powershell -ExecutionPolicy Bypass -File scripts\install-msvc.ps1'
    }
    Write-Host "[1/4] MSVC 工具链：$($vcPath | Select-Object -First 1)"
}
else {
    Write-Host '[1/4] 跳过 MSVC 检查'
}

# 把 cargo/rustup 放进 PATH（脚本可能从没有初始化 Rust 环境的终端启动）
$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
if (Test-Path $cargoBin) { $env:Path = "$cargoBin;$env:Path" }

$rustup = Get-Command rustup -ErrorAction SilentlyContinue
if ($rustup -and $isWindowsHost) {
    $installed = (& rustup toolchain list 2>$null) -join "`n"
    if ($installed -notmatch [regex]::Escape($Toolchain)) {
        Write-Host "[2/4] 安装 Rust 工具链 $Toolchain ..."
        & rustup toolchain install $Toolchain --profile minimal
        if ($LASTEXITCODE -ne 0) { Fail "rustup 安装 $Toolchain 失败" }
    }
    $env:RUSTUP_TOOLCHAIN = $Toolchain
    Write-Host "[2/4] Rust 工具链：$Toolchain"
}
else {
    Write-Host '[2/4] 使用系统默认 Rust 工具链'
}

# ---------- 2. 定位 cargo-tauri ----------
$tauri = $null
$cmd = Get-Command cargo-tauri -ErrorAction SilentlyContinue
if ($cmd) { $tauri = $cmd.Source }
if (-not $tauri) {
    $candidates = @(
        (Join-Path $repoRoot '..\.toolchain\tauri-cli\cargo-tauri.exe'),
        (Join-Path $repoRoot '.toolchain\tauri-cli\cargo-tauri.exe')
    )
    foreach ($c in $candidates) {
        if (Test-Path $c) { $tauri = (Resolve-Path $c).Path; break }
    }
}
if (-not $tauri) {
    Fail '未找到 cargo-tauri。可执行 `cargo install tauri-cli --version "^2"` 安装，或把预编译 cargo-tauri.exe 放到 .toolchain\tauri-cli\。'
}
Write-Host "[3/4] Tauri CLI：$tauri"

# ---------- 3. 构建 ----------
if (-not $Bundles) {
    $Bundles = if ($isWindowsHost) { 'nsis' } else { 'dmg,app' }
}

# Windows 显式指定 MSVC target，避免复用之前 windows-gnu 的产物
$buildArgs = @('build', '--bundles', $Bundles)
$bundleRoot = Join-Path $repoRoot 'target\release\bundle'
if ($isWindowsHost -and $Toolchain -eq 'stable-x86_64-pc-windows-msvc') {
    $buildArgs += @('--target', 'x86_64-pc-windows-msvc')
    $bundleRoot = Join-Path $repoRoot 'target\x86_64-pc-windows-msvc\release\bundle'
}

Push-Location $desktopDir
try {
    Write-Host "[4/4] 开始构建（首次 release 编译约 3-8 分钟），目标格式：$Bundles"
    & $tauri @buildArgs
    $code = $LASTEXITCODE
}
finally {
    Pop-Location
}
if ($code -ne 0) { Fail "构建失败（退出码 $code）" }

# ---------- 4. 汇报产物 ----------
Write-Host ''
Write-Host '构建成功，产物：'
if (Test-Path $bundleRoot) {
    Get-ChildItem $bundleRoot -Recurse -File |
        Where-Object { $_.Extension -in @('.exe', '.msi', '.dmg', '.app') -or $_.Name -like '*.AppImage' } |
        Sort-Object LastWriteTime |
        ForEach-Object {
            '{0,8:N1} MB  {1}' -f ($_.Length / 1MB), $_.FullName
        }
}
else {
    Write-Warning "未找到 bundle 目录：$bundleRoot"
}
