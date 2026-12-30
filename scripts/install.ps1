param(
    [switch]$AutoStart
)

$ErrorActionPreference = "Stop"

$SourceExe = Join-Path $PSScriptRoot "win-dynamic-island.exe"
if (-not (Test-Path $SourceExe)) {
    Write-Host "未在当前目录找到 win-dynamic-island.exe，请先完整解压安装包后再运行本脚本。" -ForegroundColor Red
    exit 1
}

$InstallDir = Join-Path $env:LOCALAPPDATA "WinIsland"
$TargetExe = Join-Path $InstallDir "win-dynamic-island.exe"

# 若已在运行则先结束旧进程，避免文件被占用
Get-Process -Name "win-dynamic-island" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
Copy-Item -Path $SourceExe -Destination $TargetExe -Force
Copy-Item -Path (Join-Path $PSScriptRoot "uninstall.ps1") -Destination (Join-Path $InstallDir "uninstall.ps1") -Force -ErrorAction SilentlyContinue

$WshShell = New-Object -ComObject WScript.Shell

function New-Shortcut {
    param([string]$LinkPath)
    $Shortcut = $WshShell.CreateShortcut($LinkPath)
    $Shortcut.TargetPath = $TargetExe
    $Shortcut.WorkingDirectory = $InstallDir
    $Shortcut.Description = "WinIsland - Windows 灵动岛"
    $Shortcut.Save()
}

# 创建桌面与开始菜单快捷方式
$DesktopLink = Join-Path ([Environment]::GetFolderPath("Desktop")) "WinIsland.lnk"
New-Shortcut -LinkPath $DesktopLink

$StartMenuDir = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
$StartMenuLink = Join-Path $StartMenuDir "WinIsland.lnk"
New-Shortcut -LinkPath $StartMenuLink

# 可选开机自启
$EnableAuto = $AutoStart.IsPresent
if (-not $EnableAuto) {
    $ans = Read-Host "是否添加到开机自启？(Y/N，默认 N)"
    if ($ans -match "^[Yy]") {
        $EnableAuto = $true
    }
}

if ($EnableAuto) {
    $StartupDir = [Environment]::GetFolderPath("Startup")
    New-Shortcut -LinkPath (Join-Path $StartupDir "WinIsland.lnk")
    Write-Host "已开启开机自启。" -ForegroundColor Green
}

Write-Host "安装完成：$TargetExe" -ForegroundColor Green
Write-Host "正在启动 WinIsland..." -ForegroundColor Cyan
Start-Process -FilePath $TargetExe -WorkingDirectory $InstallDir
