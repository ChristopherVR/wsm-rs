# Orchard (wsm-rs) Windows Installer
# Usage:
#   irm https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.ps1 | iex
#   .\install.ps1 -Version v0.1.2         # a specific release
#   .\install.ps1 -NoQemu                 # do not install QEMU; bring your own
# Inside the extracted Windows zip, .\install.ps1 installs the wsm.exe next to it (no download).
# That is the same as running: .\wsm.exe self install

param(
    [string]$Repo = "ChristopherVR/wsm-rs",
    [string]$Version = "latest",
    [string]$InstallDir = "$env:LOCALAPPDATA\wsm-rs\bin",
    # Do not install QEMU. Orchard does not redistribute QEMU: by default the official QEMU for
    # Windows build is installed with winget (its UEFI firmware comes with it).
    [switch]$NoQemu,
    # Kept for older instructions; has no effect.
    [switch]$Full,
    # Override the download location (mirrors, testing). Defaults to the GitHub release.
    [string]$BaseUrl = ""
)

$ErrorActionPreference = "Stop"

# Run from the extracted release zip: install the files next to this script instead of
# downloading them again. `wsm self install` does the copying, PATH and QEMU steps.
$localWsm = if ($PSScriptRoot) { Join-Path $PSScriptRoot "wsm.exe" } else { $null }
if ($localWsm -and (Test-Path $localWsm) -and $Version -eq "latest" -and -not $BaseUrl) {
    $selfArgs = @("self", "install", "--dir", $InstallDir)
    if ($NoQemu) { $selfArgs += "--no-qemu" }
    & $localWsm @selfArgs
    if ($LASTEXITCODE -ne 0) { throw "wsm self install failed (exit code $LASTEXITCODE)" }
    $env:Path = "$InstallDir;$env:Path"
    return
}

$baseUrl = if ($BaseUrl) {
    $BaseUrl.TrimEnd("/")
} elseif ($Version -eq "latest") {
    "https://github.com/$Repo/releases/latest/download"
} else {
    "https://github.com/$Repo/releases/download/$Version"
}

# Fetch the published checksums first: this also tells us whether a release exists at all.
$sums = @{}
try {
    $sumText = (Invoke-WebRequest -Uri "$baseUrl/SHA256SUMS.txt" -UseBasicParsing).Content
    if ($sumText -is [byte[]]) { $sumText = [Text.Encoding]::UTF8.GetString($sumText) }
    foreach ($line in ($sumText -split "`n")) {
        $parts = $line.Trim() -split "\s+", 2
        if ($parts.Count -eq 2) { $sums[$parts[1].TrimStart("*")] = $parts[0].ToLowerInvariant() }
    }
} catch {
    # `throw`, not `exit`: under `irm | iex` an exit would close the user's PowerShell window.
    throw "No Orchard release '$Version' is published for $Repo yet. Build from source instead: cargo install --path crates/wsm-cli"
}

function Get-VerifiedAsset([string]$Name, [string]$Destination) {
    if (-not $sums.ContainsKey($Name)) { throw "SHA256SUMS.txt has no entry for $Name" }
    $tmp = Join-Path $env:TEMP ("wsm-dl-" + [Guid]::NewGuid().ToString("N"))
    try {
        Write-Host "Downloading $Name..."
        Invoke-WebRequest -Uri "$baseUrl/$Name" -OutFile $tmp -UseBasicParsing
        $actual = (Get-FileHash -Algorithm SHA256 -Path $tmp).Hash.ToLowerInvariant()
        if ($actual -ne $sums[$Name]) {
            throw "Checksum mismatch for $Name (expected $($sums[$Name]), got $actual). Aborting."
        }
        Move-Item -Force -Path $tmp -Destination $Destination
    } finally {
        Remove-Item -Force $tmp -ErrorAction SilentlyContinue
    }
}

Write-Host "Installing Orchard (wsm-rs) to $InstallDir..." -ForegroundColor Cyan
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

# v0.1.3 and later publish one Windows archive (wsm.exe and wsmd.exe). v0.1.2 also had a
# "-no-qemu" variant; prefer it there when -NoQemu is given.
$asset = "orchard-windows-x64.zip"
if ($NoQemu -and $sums.ContainsKey("orchard-windows-x64-no-qemu.zip")) { $asset = "orchard-windows-x64-no-qemu.zip" }
if ($sums.ContainsKey($asset)) {
    $tmpZip = Join-Path $env:TEMP ("wsm-" + [Guid]::NewGuid().ToString("N") + ".zip")
    $tmpDir = Join-Path $env:TEMP ("wsm-" + [Guid]::NewGuid().ToString("N"))
    try {
        Get-VerifiedAsset $asset $tmpZip
        Expand-Archive -Path $tmpZip -DestinationPath $tmpDir -Force
        # The archive holds one folder named after it; install that folder's contents.
        $src = Join-Path $tmpDir ([IO.Path]::GetFileNameWithoutExtension($asset))
        if (-not (Test-Path $src)) { $src = $tmpDir }
        Copy-Item -Path (Join-Path $src "*") -Destination $InstallDir -Recurse -Force
    } finally {
        Remove-Item -Force $tmpZip -ErrorAction SilentlyContinue
        Remove-Item -Recurse -Force $tmpDir -ErrorAction SilentlyContinue
    }
} elseif (-not $NoQemu -and $sums.ContainsKey("orchard-wsm-windows-x86_64-full.zip")) {
    # Releases up to v0.1.1 used other file names.
    $tmpZip = Join-Path $env:TEMP "orchard-wsm-windows-x86_64-full.zip"
    Get-VerifiedAsset "orchard-wsm-windows-x86_64-full.zip" $tmpZip
    Expand-Archive -Path $tmpZip -DestinationPath $InstallDir -Force
    Remove-Item -Force $tmpZip -ErrorAction SilentlyContinue
} elseif ($sums.ContainsKey("wsm-windows-x86_64.exe")) {
    Get-VerifiedAsset "wsm-windows-x86_64.exe" (Join-Path $InstallDir "wsm.exe")
    if ($sums.ContainsKey("wsmd-windows-x86_64.exe")) {
        Get-VerifiedAsset "wsmd-windows-x86_64.exe" (Join-Path $InstallDir "wsmd.exe")
    }
} else {
    throw "Release '$Version' has no Windows download ($asset)."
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

# QEMU: Orchard uses the official QEMU for Windows build (GPL; installed from its publisher,
# not redistributed by Orchard). Skip when one is already available.
function Find-Qemu {
    $candidates = @()
    if ($env:ProgramFiles) { $candidates += Join-Path $env:ProgramFiles "qemu\qemu-system-x86_64.exe" }
    $candidates += Join-Path $InstallDir "runtime\qemu\qemu-system-x86_64.exe"
    foreach ($c in $candidates) { if (Test-Path $c) { return $c } }
    $onPath = Get-Command qemu-system-x86_64.exe -ErrorAction SilentlyContinue
    if ($onPath) { return $onPath.Source }
    return $null
}
$qemu = Find-Qemu
if ($qemu) {
    Write-Host "Using QEMU at $qemu" -ForegroundColor DarkGray
} elseif ($NoQemu) {
    Write-Host "QEMU is not installed. Install it before starting macOS: https://qemu.weilnetz.de/w64/" -ForegroundColor Yellow
} elseif (Get-Command winget.exe -ErrorAction SilentlyContinue) {
    Write-Host "Installing QEMU for Windows with winget (Windows may ask for permission)..." -ForegroundColor Cyan
    & winget.exe install --id SoftwareFreedomConservancy.QEMU --exact --silent --accept-package-agreements --accept-source-agreements
    $qemu = Find-Qemu
    if ($qemu) { Write-Host "Installed QEMU at $qemu" -ForegroundColor Green }
    else { Write-Host "QEMU did not install. Install it yourself from https://qemu.weilnetz.de/w64/ and run 'wsm doctor'." -ForegroundColor Yellow }
} else {
    Write-Host "winget is not available. Install QEMU for Windows from https://qemu.weilnetz.de/w64/ and run 'wsm doctor'." -ForegroundColor Yellow
}

# macOS runs through the reims-vgpu runtime when it is installed (GPU acceleration), and
# otherwise through QEMU inside WSL2 with KVM: stock QEMU on WHPX does not boot macOS.
$reims = Join-Path $env:LOCALAPPDATA "wsm-rs\wsm\data\runtime\reims-vgpu\qemu\bin\qemu-system-x86_64.exe"
if (-not (Test-Path $reims)) {
    $wslQemu = $false
    if (Get-Command wsl.exe -ErrorAction SilentlyContinue) {
        & wsl.exe -e sh -c "command -v qemu-system-x86_64 >/dev/null && test -e /dev/kvm" 2>$null
        $wslQemu = ($LASTEXITCODE -eq 0)
    }
    if (-not $wslQemu) {
        Write-Host ""
        Write-Host "macOS needs one of these to run on Windows:" -ForegroundColor Yellow
        Write-Host "  - WSL2 with QEMU (free):  wsl --install, then in WSL: sudo apt install qemu-system-x86"
        Write-Host "  - the reims-vgpu runtime (GPU acceleration); see the Orchard docs"
        Write-Host "  Details: https://christophervr.github.io/wsm-rs/install/install/"
    }
}

Write-Host ""
Write-Host "Orchard (wsm-rs) installed successfully!" -ForegroundColor Green
& (Join-Path $InstallDir "wsm.exe") --version
Write-Host ""
Write-Host "Next steps:" -ForegroundColor Cyan
Write-Host "  1. Open a new terminal (or use this one) and run: wsm doctor"
Write-Host "  2. Install macOS (downloads it from Apple):       wsm install-os"
Write-Host "  3. Launch an app:                                 wsm run safari"
