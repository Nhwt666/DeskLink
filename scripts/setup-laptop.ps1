param(
    [switch]$Autostart,
    [switch]$NoLaunch
)

$ErrorActionPreference = 'Stop'

$rootDir = Split-Path -Parent $PSScriptRoot
$viewerSrc = Join-Path $rootDir "DeskLink-Viewer.exe"
if (-not (Test-Path $viewerSrc)) {
    # Allow running script next to DeskLink-Viewer.exe directly on Laptop
    $viewerSrc = Join-Path $PSScriptRoot "DeskLink-Viewer.exe"
}
if (-not (Test-Path $viewerSrc)) {
    throw "DeskLink-Viewer.exe not found next to script."
}

Write-Host "[1/3] Stopping running DeskLink Viewer (if any)..." -ForegroundColor Cyan
Get-Process -Name "DeskLink-Viewer" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300

Write-Host "[2/3] Installing DeskLink-Viewer.exe to %LOCALAPPDATA%\DeskLink..." -ForegroundColor Cyan
$installDir = Join-Path $env:LOCALAPPDATA "DeskLink"
New-Item -ItemType Directory -Path $installDir -Force | Out-Null
$viewerDst = Join-Path $installDir "DeskLink-Viewer.exe"
Copy-Item -Path $viewerSrc -Destination $viewerDst -Force

if ($Autostart) {
    Set-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" `
        -Name "DeskLinkViewerV2" `
        -Value "`"$viewerDst`" --autostart"
    Write-Host "  Enabled opt-in Windows autostart." -ForegroundColor Gray
}

# Optional private firewall rule if script happens to run elevated
$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator
)
if ($isAdmin) {
    Write-Host "[3/3] Opening Private Windows Firewall rule for UDP cursor (48722)..." -ForegroundColor Cyan
    Remove-NetFirewallRule -DisplayName "DeskLink v2 Viewer*" -ErrorAction SilentlyContinue
    New-NetFirewallRule -DisplayName "DeskLink v2 Viewer (Cursor UDP)" `
        -Direction Inbound -Action Allow -Protocol UDP -LocalPort 48722 `
        -Program $viewerDst -Profile Private | Out-Null
} else {
    Write-Host "[3/3] Skipping elevated Firewall rule (Windows prompts Allow Private Network on first run)." -ForegroundColor Gray
}

Write-Host "Done!" -ForegroundColor Green
if (-not $NoLaunch) {
    Start-Process -FilePath $viewerDst
}
