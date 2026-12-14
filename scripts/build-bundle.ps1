# Build the Windows release archive for Orchard (wsm-rs):
#   dist\orchard-windows-x64.zip -> orchard-windows-x64\ with wsm.exe, wsmd.exe, docs and licenses
#
# Orchard does not redistribute QEMU or its libraries. The installer (scripts\install.ps1)
# installs the official QEMU for Windows build with winget, and wsm uses the UEFI firmware
# that comes with it.

param(
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"

if (-not $SkipBuild) {
    Write-Host "[1/2] Building wsm.exe and wsmd.exe (release)..."
    cargo build --locked --bin wsm --bin wsmd --release
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
}

$distRoot = Join-Path $PSScriptRoot "..\dist"
$bundleDir = Join-Path $distRoot "orchard-windows-x64"
if (Test-Path $bundleDir) { Remove-Item -Recurse -Force $bundleDir }
New-Item -ItemType Directory -Force -Path $bundleDir | Out-Null

Copy-Item "target\release\wsm.exe", "target\release\wsmd.exe" $bundleDir
Copy-Item "README.md", "LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md" $bundleDir
# The installer travels with the binaries: run it from the extracted folder, or run
# `wsm.exe self install`, or double-click wsm.exe. All three do the same.
Copy-Item "scripts\install.ps1" $bundleDir
Set-Content -Path (Join-Path $bundleDir "INSTALL.txt") -Encoding ascii -Value @"
Orchard - macOS Subsystem for Windows and Linux

Install (pick one):
  - Double-click wsm.exe
  - In PowerShell, in this folder:  .\wsm.exe self install
  - In PowerShell, in this folder:  .\install.ps1

This copies wsm.exe and wsmd.exe to %LOCALAPPDATA%\wsm-rs\bin, adds that folder to your
PATH, and installs the official QEMU for Windows with winget if it is missing.

Then open a new terminal and run:
  wsm doctor
  wsm install-os
  wsm run safari

Guide: https://christophervr.github.io/wsm-rs/install/install/
Uninstall: wsm self uninstall
"@

Write-Host "[2/2] Creating dist\orchard-windows-x64.zip..."
$zipPath = "$bundleDir.zip"
if (Test-Path $zipPath) { Remove-Item -Force $zipPath }
# The archive holds the folder itself, so it unpacks into one tidy directory.
Compress-Archive -Path $bundleDir -DestinationPath $zipPath
Write-Host "Created $zipPath ($([math]::Round((Get-Item $zipPath).Length / 1MB, 2)) MB)"
