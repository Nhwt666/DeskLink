param(
    [switch]$NoLaunch
)

$ErrorActionPreference = 'Stop'

# Ensure Administrator elevation for one-time firewall and optional driver presets
$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator
)
if (-not $isAdmin) {
    Write-Host "Đang yêu cầu quyền Administrator để mở Firewall LAN & cấu hình preset màn ảo..." -ForegroundColor Yellow
    $argList = @("-ExecutionPolicy", "Bypass", "-File", "`"$PSCommandPath`"")
    if ($NoLaunch) { $argList += "-NoLaunch" }
    Start-Process powershell.exe -Verb RunAs -ArgumentList $argList -Wait
    exit 0
}

$rootDir = Split-Path -Parent $PSScriptRoot
$hostExeSrc = Join-Path $rootDir "DeskLink-Host.exe"
if (-not (Test-Path $hostExeSrc)) {
    throw "Không tìm thấy $hostExeSrc. Hãy build dự án trước."
}

Write-Host "[1/4] Dừng tiến trình DeskLink cũ (nếu có)..." -ForegroundColor Cyan
Get-Process -Name "DeskLink-Host" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300
Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "DeskLink Host" -ErrorAction SilentlyContinue

Write-Host "[2/4] Kiểm tra Virtual Display Driver (Parsec VDD hoặc MTT VDD)..." -ForegroundColor Cyan
$vddDev = Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object {
    $_.FriendlyName -match "Parsec Virtual Display|MttVDD|Virtual Display Driver" -or $_.InstanceId -match "ROOT\\PARSEC\\VDA"
}
if (-not $vddDev) {
    $localParsec = "C:\Program Files\Parsec\vdd\parsec-vdd.exe"
    if (Test-Path $localParsec) {
        Start-Process -FilePath $localParsec -ArgumentList "/S" -Wait
        Start-Sleep -Seconds 2
    } else {
        Write-Warning "Chưa thấy Virtual Display Driver. Hãy cài Virtual-Display-Driver (https://github.com/VirtualDrivers/Virtual-Display-Driver) hoặc Parsec VDD v0.45, hoặc dùng HDMI dummy plug."
    }
}

$parsecDev = Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object {
    $_.FriendlyName -match "Parsec Virtual Display" -or $_.InstanceId -match "ROOT\\PARSEC\\VDA"
}
if ($parsecDev) {
    $presets = @(
        @{ Slot = "0"; W = 1920; H = 1080; Hz = 120 },
        @{ Slot = "1"; W = 1920; H = 1080; Hz = 144 },
        @{ Slot = "2"; W = 1920; H = 1200; Hz = 60  },
        @{ Slot = "3"; W = 1920; H = 1200; Hz = 120 },
        @{ Slot = "4"; W = 2560; H = 1600; Hz = 60  }
    )
    $baseKey = "HKLM:\SOFTWARE\Parsec\vdd"
    New-Item -Path $baseKey -Force | Out-Null
    foreach ($p in $presets) {
        $slotKey = Join-Path $baseKey $p.Slot
        New-Item -Path $slotKey -Force | Out-Null
        New-ItemProperty -Path $slotKey -Name "width"  -Value $p.W  -PropertyType DWord -Force | Out-Null
        New-ItemProperty -Path $slotKey -Name "height" -Value $p.H  -PropertyType DWord -Force | Out-Null
        New-ItemProperty -Path $slotKey -Name "hz"     -Value $p.Hz -PropertyType DWord -Force | Out-Null
    }
    foreach ($d in $parsecDev) {
        & pnputil /restart-device "$($d.InstanceId)" | Out-Null
    }
}

Write-Host "[3/4] Cài DeskLink-Host.exe vào %LOCALAPPDATA%\DeskLink..." -ForegroundColor Cyan
$installDir = Join-Path $env:LOCALAPPDATA "DeskLink"
New-Item -ItemType Directory -Path $installDir -Force | Out-Null
$hostExeDst = Join-Path $installDir "DeskLink-Host.exe"
Copy-Item -Path $hostExeSrc -Destination $hostExeDst -Force

Write-Host "[4/4] Mở Windows Firewall (chỉ mạng Private LAN — Native + Web Viewer)..." -ForegroundColor Cyan
Remove-NetFirewallRule -DisplayName "DeskLink v2 Host*" -ErrorAction SilentlyContinue
$fwRules = @(
    @{ Name = "DeskLink v2 Host (Discovery UDP)"; Proto = "UDP"; Port = 48720 },
    @{ Name = "DeskLink v2 Host (Stream TCP)";    Proto = "TCP"; Port = 48721 },
    @{ Name = "DeskLink v2 Host (Cursor UDP)";    Proto = "UDP"; Port = 48722 },
    @{ Name = "DeskLink v2 Host (Web UI TCP)";    Proto = "TCP"; Port = 48723 },
    @{ Name = "DeskLink v2 Host (WebRTC UDP)";    Proto = "UDP"; Port = 48724 }
)
foreach ($r in $fwRules) {
    New-NetFirewallRule -DisplayName $r.Name -Direction Inbound -Action Allow -Protocol $r.Proto -LocalPort $r.Port -Program $hostExeDst -Profile Private | Out-Null
    if ($hostExeSrc -ne $hostExeDst) {
        New-NetFirewallRule -DisplayName "$($r.Name) [Local]" -Direction Inbound -Action Allow -Protocol $r.Proto -LocalPort $r.Port -Program $hostExeSrc -Profile Private | Out-Null
    }
}

$activeProfiles = Get-NetConnectionProfile -ErrorAction SilentlyContinue | Where-Object {
    $_.InterfaceAlias -notmatch "WSL|vEthernet|Hyper-V|VMware|VirtualBox|Radmin|Tailscale|ZeroTier|WireGuard|NordLynx|VPN|Docker"
}
if ($activeProfiles -and -not ($activeProfiles | Where-Object { $_.NetworkCategory -ne "Public" })) {
    Write-Warning "CẢNH BÁO: Mạng Windows của PC đang ở chế độ PUBLIC! Windows Firewall sẽ chặn thiết bị LAN cho tới khi bạn đổi sang PRIVATE (Settings -> Network & internet -> Ethernet/Wi-Fi -> Private network)."
}

Write-Host "Hoàn tất!" -ForegroundColor Green
if (-not $NoLaunch) {
    Start-Process -FilePath $hostExeDst
}
