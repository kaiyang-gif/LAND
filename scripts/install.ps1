param(
    [switch]$AutoStart
)

$ErrorActionPreference = "Stop"

$SourceExe = Join-Path $PSScriptRoot "win-dynamic-island.exe"
if (-not (Test-Path $SourceExe)) {
    Write-Host "未在当前目录找到 win-dynamic-island.exe，请先完整解压安装包后再运行。" -ForegroundColor Red
    exit 1
}

$InstallDir = Join-Path $env:LOCALAPPDATA "WinIsland"
$TargetExe = Join-Path $InstallDir "win-dynamic-island.exe"

Get-Process -Name "win-dynamic-island" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
Copy-Item -Path $SourceExe -Destination $TargetExe -Force
Copy-Item -Path (Join-Path $PSScriptRoot "uninstall.ps1") -Destination (Join-Path $InstallDir "uninstall.ps1") -Force -ErrorAction SilentlyContinue
if (Test-Path (Join-Path $PSScriptRoot "msix")) {
    Copy-Item -Path (Join-Path $PSScriptRoot "msix") -Destination $InstallDir -Recurse -Force
}

$WshShell = New-Object -ComObject WScript.Shell
function New-Shortcut([string]$LinkPath) {
    $Shortcut = $WshShell.CreateShortcut($LinkPath)
    $Shortcut.TargetPath = $TargetExe
    $Shortcut.WorkingDirectory = $InstallDir
    $Shortcut.Description = "WinIsland - Windows 灵动岛 v0.3"
    $Shortcut.Save()
}

New-Shortcut (Join-Path ([Environment]::GetFolderPath("Desktop")) "WinIsland.lnk")
New-Shortcut (Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\WinIsland.lnk")

$EnableAuto = $AutoStart.IsPresent
if (-not $EnableAuto) {
    $ans = Read-Host "是否添加到开机自启？(Y/N，默认 N)"
    if ($ans -match "^[Yy]") { $EnableAuto = $true }
}
if ($EnableAuto) {
    New-Shortcut (Join-Path ([Environment]::GetFolderPath("Startup")) "WinIsland.lnk")
    Write-Host "已开启开机自启。" -ForegroundColor Green
}

Write-Host "安装完成：$TargetExe" -ForegroundColor Green
Write-Host "提示：如需读取微信/QQ/钉钉系统通知，请在 Windows 隐私设置允许通知访问，并参阅 README 完成 MSIX Sparse Package 签名注册。" -ForegroundColor Yellow
Start-Process -FilePath $TargetExe -WorkingDirectory $InstallDir
