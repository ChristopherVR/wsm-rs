# Orchard (wsm-rs) Windows Installer
# Usage:
#   irm https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.ps1 | iex
#   .\install.ps1 -Version v0.1.0 -Full

param(
    [string]$Repo = "ChristopherVR/wsm-rs",
    [string]$Version = "latest",
    [string]$InstallDir = "$env:LOCALAPPDATA\wsm-rs\bin",
    [switch]$Full
)

$ErrorActionPreference = "Stop"

Write-Host "Installing Orchard (wsm-rs) to $InstallDir..." -ForegroundColor Cyan
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

$baseUrl = if ($Version -eq "latest") {
    "https://github.com/$Repo/releases/latest/download"
} else {
    "https://github.com/$Repo/releases/download/$Version"
}

if ($Full) {
    $zipUrl = "$baseUrl/orchard-wsm-windows-x86_64-full.zip"
    $tmpZip = Join-Path $env:TEMP "orchard-wsm-windows-x86_64-full.zip"
    Write-Host "Downloading all-in-one bundle (wsm + QEMU + OVMF) from $zipUrl..."
    Invoke-WebRequest -Uri $zipUrl -OutFile $tmpZip -UseBasicParsing
    Expand-Archive -Path $tmpZip -DestinationPath $InstallDir -Force
    Remove-Item -Force $tmpZip -ErrorAction SilentlyContinue
} else {
    $wsmUrl = "$baseUrl/wsm-windows-x86_64.exe"
    $wsmDst = Join-Path $InstallDir "wsm.exe"
    Write-Host "Downloading wsm.exe from $wsmUrl..."
    Invoke-WebRequest -Uri $wsmUrl -OutFile $wsmDst -UseBasicParsing

    # Also fetch wsmd.exe if published with this release (optional; `wsm` also auto-starts `wsm daemon`)
    try {
        $wsmdUrl = "$baseUrl/wsmd-windows-x86_64.exe"
        $wsmdDst = Join-Path $InstallDir "wsmd.exe"
        Invoke-WebRequest -Uri $wsmdUrl -OutFile $wsmdDst -UseBasicParsing
    } catch {
        # Standalone wsm.exe includes the built-in daemon (`wsm daemon`)
    }
}

# Add InstallDir to the User PATH permanently if not already present
$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
$entries = @()
if ($userPath) {
    $entries = $userPath -split ";" | Where-Object { $_ -and $_.Trim() -ne "" }
}
$normalizedTarget = $InstallDir.TrimEnd("\").ToLowerInvariant()
$alreadyInPath = $entries | Where-Object { $_.TrimEnd("\").ToLowerInvariant() -eq $normalizedTarget }

if (-not $alreadyInPath) {
    $newUserPath = (($entries + $InstallDir) -join ";")
    [Environment]::SetEnvironmentVariable("Path", $newUserPath, "User")
    Write-Host "Added $InstallDir to your User PATH." -ForegroundColor Green
} else {
    Write-Host "$InstallDir is already in your User PATH." -ForegroundColor DarkGray
}

# Also update the current PowerShell session PATH so `wsm` works immediately
if (-not (($env:Path -split ";") | Where-Object { $_.TrimEnd("\").ToLowerInvariant() -eq $normalizedTarget })) {
    $env:Path = "$InstallDir;$env:Path"
}

Write-Host ""
Write-Host "Orchard (wsm-rs) installed successfully!" -ForegroundColor Green
& (Join-Path $InstallDir "wsm.exe") --version
Write-Host ""
Write-Host "Next steps:" -ForegroundColor Cyan
Write-Host "  1. Open a new terminal (or use this one) and run: wsm doctor"
Write-Host "  2. Set up macOS:                                  wsm setup --macos sequoia --download"
Write-Host "  3. Start and launch an app:                       wsm start && wsm run safari"
