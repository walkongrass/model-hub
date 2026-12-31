<#
.SYNOPSIS
    安装 Tauri on Windows 所需的 MSVC 工具链（VS Build Tools + C++ 工作负载）。

.DESCRIPTION
    1) 若当前不是管理员，会自动请求提权（UAC 弹窗点“是”）；
    2) 已装过 VC 工具则直接跳过安装；
    3) 安装 Microsoft.VisualStudio.Workload.VCTools（含 MSVC v143、Windows SDK）；
    4) 把 Rust 默认工具链切到 stable-x86_64-pc-windows-msvc。

    典型用法（普通 PowerShell 即可，脚本自己提权）：
        powershell -ExecutionPolicy Bypass -File scripts\install-msvc.ps1

.PARAMETER SkipRustup
    只装 VS Build Tools，不切换 Rust 工具链。

.PARAMETER Workload
    自定义 VS 工作负载 ID，默认 VCTools。
#>
[CmdletBinding()]
param(
    [switch]$SkipRustup,
    [string]$Workload = 'Microsoft.VisualStudio.Workload.VCTools'
)

$ErrorActionPreference = 'Stop'

function Test-IsAdmin {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    (New-Object Security.Principal.WindowsPrincipal($identity)).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator
    )
}

function Get-VswherePath {
    Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
}

function Get-VcInstallPath {
    $vswhere = Get-VswherePath
    if (-not (Test-Path $vswhere)) { return $null }
    $out = & $vswhere -latest -products * `
        -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
        -property installationPath 2>$null
    if ($LASTEXITCODE -eq 0 -and $out) { return ($out | Select-Object -First 1) }
    return $null
}

# ---------- 1. 提权 ----------
if (-not (Test-IsAdmin)) {
    Write-Host '[1/4] 当前不是管理员，正在请求提权，请在 UAC 弹窗点击“是”...'
    $argLine = '-NoProfile -ExecutionPolicy Bypass -File "{0}"' -f $PSCommandPath
    if ($SkipRustup) { $argLine += ' -SkipRustup' }
    if ($Workload -ne 'Microsoft.VisualStudio.Workload.VCTools') {
        $argLine += ' -Workload "{0}"' -f $Workload
    }
    Start-Process -FilePath 'powershell.exe' -ArgumentList $argLine -Verb RunAs | Out-Null
    exit 0
}

Write-Host '[1/4] 已具备管理员权限'

# ---------- 2. 是否已安装 ----------
$vcPath = Get-VcInstallPath
if ($vcPath) {
    Write-Host "[2/4] 已检测到 MSVC 工具链：$vcPath（跳过安装）"
}
else {
    Write-Host '[2/4] 未检测到 MSVC 工具链，准备安装 VS Build Tools...'

    $repoRoot = Split-Path -Parent $PSScriptRoot
    $candidates = @(
        (Join-Path $repoRoot '..\.toolchain\vs_BuildTools.exe'),
        (Join-Path $repoRoot '.toolchain\vs_BuildTools.exe'),
        (Join-Path $env:TEMP 'vs_BuildTools.exe')
    )
    $installer = $null
    foreach ($c in $candidates) {
        if (Test-Path $c) { $installer = (Resolve-Path $c).Path; break }
    }
    if (-not $installer) {
        $installer = Join-Path $env:TEMP 'vs_BuildTools.exe'
        Write-Host '    正在下载 VS Build Tools 引导程序...'
        $ProgressPreference = 'SilentlyContinue'
        Invoke-WebRequest -Uri 'https://aka.ms/vs/17/release/vs_BuildTools.exe' -OutFile $installer -UseBasicParsing
    }
    Write-Host "    使用安装器：$installer"

    $installArgs = @(
        '--quiet', '--wait', '--norestart',
        '--add', $Workload,
        '--includeRecommended'
    )
    Write-Host "    正在安装工作负载 $Workload（下载量约 2-4 GB，视网络 5-20 分钟），请耐心等待..."
    $proc = Start-Process -FilePath $installer -ArgumentList $installArgs -PassThru -Wait
    $code = $proc.ExitCode
    Write-Host "    安装器退出码：$code"
    if ($code -notin @(0, 3010, 1641)) {
        throw "VS Build Tools 安装失败（退出码 $code）。可查看 %TEMP%\dd_setup_*.log 定位原因。"
    }

    $vcPath = Get-VcInstallPath
    if (-not $vcPath) {
        throw '安装器已结束，但仍未检测到 VC 工具。请打开“Visual Studio Installer”确认“使用 C++ 的桌面开发”已安装。'
    }
    Write-Host "[2/4] MSVC 工具链安装完成：$vcPath"
}

# ---------- 3. Rust MSVC 工具链 ----------
if (-not $SkipRustup) {
    $rustup = Join-Path $env:USERPROFILE '.cargo\bin\rustup.exe'
    if (Test-Path $rustup) {
        Write-Host '[3/4] 安装/切换 Rust MSVC 工具链...'
        & $rustup toolchain install stable-x86_64-pc-windows-msvc --profile minimal
        if ($LASTEXITCODE -ne 0) { throw 'rustup 安装 MSVC 工具链失败（网络问题可先设置 HTTP_PROXY/HTTPS_PROXY）' }
        & $rustup default stable-x86_64-pc-windows-msvc
        & (Join-Path $env:USERPROFILE '.cargo\bin\rustc.exe') -vV | Select-String 'host:'
    }
    else {
        Write-Warning '未找到 rustup，跳过 Rust 工具链配置。'
    }
}
else {
    Write-Host '[3/4] 已按参数跳过 Rust 工具链配置'
}

Write-Host ''
Write-Host '[4/4] 全部就绪。下一步生成安装包：'
Write-Host '    powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1'
