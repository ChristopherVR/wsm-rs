# Orchard (wsm-rs) Windows Installer
# Usage:
#   irm https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.ps1 | iex
#   .\install.ps1 -Version v0.1.2         # a specific release
#   .\install.ps1 -NoQemu                 # only wsm.exe and wsmd.exe; bring your own QEMU

param(
    [string]$Repo = "ChristopherVR/wsm-rs",
    [string]$Version = "latest",
    [string]$InstallDir = "$env:LOCALAPPDATA\wsm-rs\bin",
    # Install only wsm.exe and wsmd.exe, without the bundled QEMU and UEFI firmware.
    [switch]$NoQemu,
    # Kept for older instructions: the full bundle is now the default.
    [switch]$Full,
    # Override the download location (mirrors, testing). Defaults to the GitHub release.
    [string]$BaseUrl = ""
)

$ErrorActionPreference = "Stop"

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

$asset = if ($NoQemu) { "orchard-windows-x64-no-qemu.zip" } else { "orchard-windows-x64.zip" }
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

Write-Host ""
Write-Host "Orchard (wsm-rs) installed successfully!" -ForegroundColor Green
& (Join-Path $InstallDir "wsm.exe") --version
Write-Host ""
Write-Host "Next steps:" -ForegroundColor Cyan
Write-Host "  1. Open a new terminal (or use this one) and run: wsm doctor"
Write-Host "  2. Set up macOS:                                  wsm setup --download"
Write-Host "  3. Start and launch an app:                       wsm start && wsm run safari"
