$ErrorActionPreference = "SilentlyContinue"

Get-Process -Name "win-dynamic-island" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300

$Paths = @(
    (Join-Path ([Environment]::GetFolderPath("Desktop")) "WinIsland.lnk"),
    (Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\WinIsland.lnk"),
    (Join-Path ([Environment]::GetFolderPath("Startup")) "WinIsland.lnk")
)

foreach ($p in $Paths) {
    if (Test-Path $p) {
        Remove-Item -Path $p -Force
    }
}

$InstallDir = Join-Path $env:LOCALAPPDATA "WinIsland"
if (Test-Path $InstallDir) {
    Remove-Item -Path $InstallDir -Recurse -Force
}

Write-Host "WinIsland 已卸载完成。" -ForegroundColor Green
