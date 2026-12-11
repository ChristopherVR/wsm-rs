# Builds the Chocolatey package (id orchard) for one Orchard release.
#
#   .\scripts\new-chocolatey-package.ps1 -Version 0.1.4 [-ZipPath dist\orchard-windows-x64.zip]
#                                        [-SumsPath SHA256SUMS.txt] [-OutDir dist\chocolatey] [-Pack]
#
# Copies the package source in packaging\chocolatey\orchard to <OutDir>\orchard and fills in
# the version, download URL and SHA-256 of the release's orchard-windows-x64.zip. The SHA-256
# comes from -ZipPath, else from -SumsPath, else from the published SHA256SUMS.txt. With -Pack
# it also runs `choco pack`, leaving orchard.<version>.nupkg in <OutDir>.
# Publish with: choco push <OutDir>\orchard.<version>.nupkg --source https://push.chocolatey.org/
param(
    [Parameter(Mandatory = $true)][string]$Version,
    [string]$ZipPath = "",
    [string]$SumsPath = "",
    [string]$Repo = "ChristopherVR/wsm-rs",
    [string]$OutDir = (Join-Path $PSScriptRoot "..\dist\chocolatey"),
    [switch]$Pack
)
$ErrorActionPreference = "Stop"
$Version = $Version.TrimStart("v")
$tag = "v$Version"
$asset = "orchard-windows-x64.zip"
$base = "https://github.com/$Repo/releases/download"
$url = "$base/$tag/$asset"

# Chocolatey (NuGet v2) versions allow only one alphanumeric prerelease label:
# 0.2.0-rc.1 becomes 0.2.0-rc1.
$chocoVersion = $Version
if ($Version -match '^(\d+\.\d+\.\d+)-(.+)$') {
    $chocoVersion = "$($Matches[1])-$($Matches[2] -replace '[^0-9A-Za-z]', '')"
}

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

$src = Join-Path $PSScriptRoot "..\packaging\chocolatey\orchard"
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$pkg = Join-Path $OutDir "orchard"
if (Test-Path $pkg) { Remove-Item -Recurse -Force $pkg }
Copy-Item -Recurse $src $pkg

$values = @{ "{{VERSION}}" = $chocoVersion; "{{TAG}}" = $tag; "{{URL}}" = $url; "{{SHA256}}" = $sha }
$utf8 = New-Object Text.UTF8Encoding($false)
foreach ($file in Get-ChildItem -Recurse -File $pkg) {
    $text = [IO.File]::ReadAllText($file.FullName)
    if ($text -notmatch '\{\{') { continue }
    foreach ($k in $values.Keys) { $text = $text.Replace($k, $values[$k]) }
    if ($text -match '\{\{[A-Z0-9_]+\}\}') { throw "$($file.Name) still has a placeholder: $($Matches[0])" }
    [IO.File]::WriteAllText($file.FullName, $text, $utf8)
}
Write-Host "Wrote Chocolatey package source for orchard $chocoVersion to $pkg"

if ($Pack) {
    $nuspec = Join-Path $pkg "orchard.nuspec"
    & choco pack $nuspec --out (Resolve-Path $OutDir).Path
    if ($LASTEXITCODE -ne 0) { throw "choco pack failed with exit code $LASTEXITCODE" }
    $nupkg = Join-Path $OutDir "orchard.$chocoVersion.nupkg"
    if (-not (Test-Path $nupkg)) { throw "choco pack did not write $nupkg" }
    Write-Host "Packed $nupkg"
}
