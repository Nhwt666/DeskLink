param(
    [switch]$WithViewer,
    [switch]$NoLaunch
)

$ErrorActionPreference = 'Stop'
$repo = "Nhwt666/DeskLink"
$baseUrl = "https://github.com/$repo/releases/latest/download"
$installDir = Join-Path $env:LOCALAPPDATA "DeskLink"
New-Item -ItemType Directory -Path $installDir -Force | Out-Null

# Stop any running instance so binary replacement succeeds cleanly
Get-Process -Name "DeskLink-Host" -ErrorAction SilentlyContinue | Stop-Process -Force
if ($WithViewer) {
    Get-Process -Name "DeskLink-Viewer" -ErrorAction SilentlyContinue | Stop-Process -Force
}
Start-Sleep -Milliseconds 300

$hostExe = Join-Path $installDir "DeskLink-Host.exe"
Write-Host "[1/2] Downloading DeskLink-Host.exe..." -ForegroundColor Cyan
Invoke-WebRequest -Uri "$baseUrl/DeskLink-Host.exe" -OutFile $hostExe -UseBasicParsing

if ($WithViewer) {
    $viewerExe = Join-Path $installDir "DeskLink-Viewer.exe"
    Write-Host "[1/2] Downloading DeskLink-Viewer.exe..." -ForegroundColor Cyan
    Invoke-WebRequest -Uri "$baseUrl/DeskLink-Viewer.exe" -OutFile $viewerExe -UseBasicParsing
}

Write-Host "[2/2] Creating Start Menu shortcut..." -ForegroundColor Cyan
$startMenu = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
$lnkPath = Join-Path $startMenu "DeskLink Host.lnk"
$shell = New-Object -ComObject WScript.Shell
$sc = $shell.CreateShortcut($lnkPath)
$sc.TargetPath = $hostExe
$sc.WorkingDirectory = $installDir
$sc.Description = "DeskLink Host - Zero-Install LAN Secondary Display"
$sc.Save()

Write-Host ""
Write-Host "DeskLink installed to: $hostExe" -ForegroundColor Green
Write-Host "Next steps:" -ForegroundColor Yellow
Write-Host "  1. Click 'setup' once in the DeskLink Host window (auto-configures driver, Private LAN, and Firewall)."
Write-Host "  2. On any phone, tablet, or laptop, open the shown http://<PC-IP>:48723 URL or scan the QR code."
Write-Host "  3. Enter the 6-digit PIN - zero app install needed on the viewer!"

if (-not $NoLaunch) {
    Start-Process -FilePath $hostExe
}
