$ErrorActionPreference = "SilentlyContinue"
Get-Process -Name "win-dynamic-island" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300

@(
    (Join-Path ([Environment]::GetFolderPath("Desktop")) "WinIsland.lnk"),
    (Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\WinIsland.lnk"),
    (Join-Path ([Environment]::GetFolderPath("Startup")) "WinIsland.lnk")
) | ForEach-Object { if (Test-Path $_) { Remove-Item $_ -Force } }

reg delete "HKCU\Software\Microsoft\Windows\CurrentVersion\Run" /v "WinIsland" /f 2>$null | Out-Null

$InstallDir = Join-Path $env:LOCALAPPDATA "WinIsland"
if (Test-Path $InstallDir) {
    $keep = Read-Host "是否保留本地配置与历史数据(%LOCALAPPDATA%\WinIsland\data)？(Y/N，默认 Y)"
    if ($keep -match "^[Nn]") {
        Remove-Item $InstallDir -Recurse -Force
    } else {
        Get-ChildItem $InstallDir -Exclude "data" | Remove-Item -Recurse -Force
    }
}
Write-Host "WinIsland 已卸载完成。" -ForegroundColor Green
