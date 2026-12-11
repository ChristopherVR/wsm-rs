# Writes the Scoop manifest for one Orchard release: bucket/orchard.json in the
# ChristopherVR/scoop-orchard bucket.
#
#   .\scripts\new-scoop-manifest.ps1 -Version 0.1.4 [-ZipPath dist\orchard-windows-x64.zip]
#                                    [-SumsPath SHA256SUMS.txt] [-OutFile path\orchard.json]
#
# The download is the release's orchard-windows-x64.zip. Its SHA-256 comes from -ZipPath, else
# from -SumsPath, else from the published SHA256SUMS.txt. The manifest also carries checkver and
# autoupdate, so `scoop` tooling (checkver.ps1 -u) can update it without this script.
param(
    [Parameter(Mandatory = $true)][string]$Version,
    [string]$ZipPath = "",
    [string]$SumsPath = "",
    [string]$Repo = "ChristopherVR/wsm-rs",
    [string]$OutFile = (Join-Path $PSScriptRoot "..\dist\scoop\bucket\orchard.json")
)
$ErrorActionPreference = "Stop"
$Version = $Version.TrimStart("v")
$tag = "v$Version"
$asset = "orchard-windows-x64.zip"
$base = "https://github.com/$Repo/releases/download"

function Get-ReleaseSha256([string]$Name) {
    if ($SumsPath) {
        $sums = Get-Content -Raw -Path $SumsPath
    } else {
        $sums = (Invoke-WebRequest -UseBasicParsing "$base/$tag/SHA256SUMS.txt").Content
        if ($sums -is [byte[]]) { $sums = [Text.Encoding]::UTF8.GetString($sums) }
    }
    $line = ($sums -split "`n") | Where-Object { $_ -match "\s\*?$([regex]::Escape($Name))\s*$" } | Select-Object -First 1
    if (-not $line) { throw "SHA256SUMS.txt for $tag has no $Name entry" }
    return ($line.Trim() -split "\s+")[0].ToLowerInvariant()
}

if ($ZipPath) {
    $sha = (Get-FileHash -Algorithm SHA256 -Path $ZipPath).Hash.ToLowerInvariant()
} else {
    $sha = Get-ReleaseSha256 $asset
}

# Insertion order is kept, so the file reads in Scoop's usual field order.
$manifest = [ordered]@{
    version      = $Version
    description  = "macOS Subsystem for Windows and Linux. Runs macOS apps such as Safari, Xcode and Terminal as windows on your desktop."
    homepage     = "https://christophervr.github.io/wsm-rs/"
    license      = "MIT|Apache-2.0"
    notes        = @(
        "Orchard needs QEMU for Windows. Install it with 'scoop install main/qemu' or 'winget install SoftwareFreedomConservancy.QEMU'.",
        "Then run 'wsm doctor' to check this PC and 'wsm --install' to set up macOS. Scoop keeps wsm up to date, so 'wsm self install' is not needed.",
        "Docs: https://christophervr.github.io/wsm-rs/"
    )
    suggest      = [ordered]@{ QEMU = "main/qemu" }
    architecture = [ordered]@{
        "64bit" = [ordered]@{
            url         = "$base/$tag/$asset"
            hash        = $sha
            extract_dir = "orchard-windows-x64"
        }
    }
    bin          = @("wsm.exe", "wsmd.exe")
    checkver     = [ordered]@{ github = "https://github.com/$Repo" }
    autoupdate   = [ordered]@{
        architecture = [ordered]@{
            "64bit" = [ordered]@{
                url         = "$base/v`$version/$asset"
                extract_dir = "orchard-windows-x64"
            }
        }
        hash         = [ordered]@{ url = "`$baseurl/SHA256SUMS.txt" }
    }
}

$json = $manifest | ConvertTo-Json -Depth 10
# ConvertTo-Json indents by two; Scoop buckets use four.
$json = ($json -split "`r?`n" | ForEach-Object {
        if ($_ -match '^( +)(.*)$') { (' ' * ($Matches[1].Length * 2)) + $Matches[2] } else { $_ }
    }) -join "`n"
$dir = Split-Path -Parent $OutFile
if ($dir) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
[IO.File]::WriteAllText($OutFile, $json + "`n", (New-Object Text.UTF8Encoding($false)))
Write-Host "Wrote Scoop manifest for Orchard $Version to $OutFile"
