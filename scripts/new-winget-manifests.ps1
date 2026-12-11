# Writes the winget manifests for one Orchard release (package id ChristopherVR.Orchard).
#
#   .\scripts\new-winget-manifests.ps1 -Version 0.1.4 [-ZipPath dist\orchard-windows-x64.zip]
#
# The installer URL is the release's orchard-windows-x64.zip. Its SHA-256 comes from -ZipPath
# when given, otherwise from the published SHA256SUMS.txt. Output:
#   packaging\winget\manifests\c\ChristopherVR\Orchard\<version>\
# which is the folder layout microsoft/winget-pkgs expects. Check it with `winget validate`.
param(
    [Parameter(Mandatory = $true)][string]$Version,
    [string]$ZipPath = "",
    [string]$Repo = "ChristopherVR/wsm-rs",
    [string]$OutRoot = (Join-Path $PSScriptRoot "..\packaging\winget\manifests")
)
$ErrorActionPreference = "Stop"
$Version = $Version.TrimStart("v")
$tag = "v$Version"
$url = "https://github.com/$Repo/releases/download/$tag/orchard-windows-x64.zip"

if ($ZipPath) {
    $sha = (Get-FileHash -Algorithm SHA256 -Path $ZipPath).Hash.ToUpperInvariant()
} else {
    $sums = (Invoke-WebRequest -UseBasicParsing "https://github.com/$Repo/releases/download/$tag/SHA256SUMS.txt").Content
    if ($sums -is [byte[]]) { $sums = [Text.Encoding]::UTF8.GetString($sums) }
    $line = ($sums -split "`n") | Where-Object { $_ -match "orchard-windows-x64\.zip\s*$" } | Select-Object -First 1
    if (-not $line) { throw "SHA256SUMS.txt for $tag has no orchard-windows-x64.zip entry" }
    $sha = ($line.Trim() -split "\s+")[0].ToUpperInvariant()
}

$id = "ChristopherVR.Orchard"
$dir = Join-Path $OutRoot "c\ChristopherVR\Orchard\$Version"
New-Item -ItemType Directory -Force -Path $dir | Out-Null
$schema = "1.10.0"
$header = "# Created by scripts/new-winget-manifests.ps1"

$versionYaml = @"
$header
# yaml-language-server: `$schema=https://aka.ms/winget-manifest.version.$schema.schema.json

PackageIdentifier: $id
PackageVersion: $Version
DefaultLocale: en-US
ManifestType: version
ManifestVersion: $schema
"@

# A zip holding two portable commands. QEMU is a dependency: Orchard does not include it.
$installerYaml = @"
$header
# yaml-language-server: `$schema=https://aka.ms/winget-manifest.installer.$schema.schema.json

PackageIdentifier: $id
PackageVersion: $Version
InstallerType: zip
NestedInstallerType: portable
NestedInstallerFiles:
- RelativeFilePath: orchard-windows-x64\wsm.exe
  PortableCommandAlias: wsm
- RelativeFilePath: orchard-windows-x64\wsmd.exe
  PortableCommandAlias: wsmd
Dependencies:
  PackageDependencies:
  - PackageIdentifier: SoftwareFreedomConservancy.QEMU
MinimumOSVersion: 10.0.17763.0
ReleaseDate: $(Get-Date -Format yyyy-MM-dd)
Installers:
- Architecture: x64
  InstallerUrl: $url
  InstallerSha256: $sha
ManifestType: installer
ManifestVersion: $schema
"@

$localeYaml = @"
$header
# yaml-language-server: `$schema=https://aka.ms/winget-manifest.defaultLocale.$schema.schema.json

PackageIdentifier: $id
PackageVersion: $Version
PackageLocale: en-US
Publisher: ChristopherVR
PublisherUrl: https://github.com/ChristopherVR
PublisherSupportUrl: https://github.com/$Repo/issues
PackageName: Orchard
PackageUrl: https://github.com/$Repo
License: MIT OR Apache-2.0
LicenseUrl: https://github.com/$Repo/blob/main/LICENSE-MIT
ShortDescription: macOS Subsystem for Windows and Linux. Run macOS apps as windows on your desktop.
Description: |-
  Orchard (wsm) runs macOS in a hidden virtual machine and shows macOS apps such as Safari,
  Xcode and Terminal as ordinary windows on Windows. It is driven like WSL: wsm --install,
  wsm --shutdown, wsm -l -v, host drives under /Volumes/Host, interop, localhost forwarding,
  and Safari WebDriver testing at http://127.0.0.1:4444.
  Orchard does not include macOS or QEMU. QEMU for Windows is installed as a dependency.
Moniker: orchard
Tags:
- macos
- safari
- webdriver
- virtualization
- qemu
- subsystem
- wsl
ReleaseNotesUrl: https://github.com/$Repo/releases/tag/$tag
Documentations:
- DocumentLabel: Documentation
  DocumentUrl: https://christophervr.github.io/wsm-rs/
ManifestType: defaultLocale
ManifestVersion: $schema
"@

$utf8 = New-Object Text.UTF8Encoding($false)
[IO.File]::WriteAllText((Join-Path $dir "$id.yaml"), $versionYaml + "`n", $utf8)
[IO.File]::WriteAllText((Join-Path $dir "$id.installer.yaml"), $installerYaml + "`n", $utf8)
[IO.File]::WriteAllText((Join-Path $dir "$id.locale.en-US.yaml"), $localeYaml + "`n", $utf8)
Write-Host "Wrote winget manifests for $id $Version to $dir"
