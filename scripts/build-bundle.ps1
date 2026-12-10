# Build the Windows release archives for Orchard (wsm-rs):
#   dist\orchard-windows-x64.zip          -> orchard-windows-x64\ with wsm.exe, wsmd.exe,
#                                            runtime\qemu (QEMU + DLLs), runtime\firmware (OVMF)
#   dist\orchard-windows-x64-no-qemu.zip  -> orchard-windows-x64-no-qemu\ with wsm.exe, wsmd.exe

param(
    [string]$QemuDir = "",
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"

if (-not $SkipBuild) {
    Write-Host "[1/4] Building wsm.exe and wsmd.exe (release)..."
    cargo build --bin wsm --bin wsmd --release
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
}

$distRoot = Join-Path $PSScriptRoot "..\dist"
$bundleDir = Join-Path $distRoot "orchard-windows-x64"
$liteDir = Join-Path $distRoot "orchard-windows-x64-no-qemu"
$qemuOut = Join-Path $bundleDir "runtime\qemu"
$fwOut = Join-Path $bundleDir "runtime\firmware"

foreach ($d in $bundleDir, $liteDir) { if (Test-Path $d) { Remove-Item -Recurse -Force $d } }
New-Item -ItemType Directory -Force -Path $qemuOut, $fwOut, $liteDir | Out-Null

# wsm, wsmd and the project's own docs and licenses go into both archives.
foreach ($d in $bundleDir, $liteDir) {
    Copy-Item "target\release\wsm.exe", "target\release\wsmd.exe" $d
    Copy-Item "README.md", "LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md" $d
}

# Locate QEMU installation directory
if (-not $QemuDir) {
    $candidates = @(
        "C:\Program Files\qemu",
        "C:\tools\qemu",
        "C:\msys64\ucrt64\bin",
        "C:\msys64\mingw64\bin"
    )
    foreach ($c in $candidates) {
        if (Test-Path (Join-Path $c "qemu-system-x86_64.exe")) {
            $QemuDir = $c
            break
        }
    }
    if (-not $QemuDir) {
        $cmd = Get-Command qemu-system-x86_64.exe -ErrorAction SilentlyContinue
        if ($cmd) { $QemuDir = Split-Path $cmd.Source -Parent }
    }
}

if (-not $QemuDir -or -not (Test-Path (Join-Path $QemuDir "qemu-system-x86_64.exe"))) {
    throw "QEMU x86_64 not found. Install QEMU (e.g. 'winget install SoftwareFreedomConservancy.QEMU' or 'choco install qemu') or pass -QemuDir <path>."
}

Write-Host "[2/4] Bundling QEMU x86_64 + runtime DLLs from $QemuDir..."
Copy-Item (Join-Path $QemuDir "qemu-system-x86_64.exe") $qemuOut
if (Test-Path (Join-Path $QemuDir "qemu-img.exe")) {
    Copy-Item (Join-Path $QemuDir "qemu-img.exe") $qemuOut
}
Get-ChildItem -Path $QemuDir -Filter "*.dll" | Copy-Item -Destination $qemuOut
if (Test-Path (Join-Path $QemuDir "share")) {
    Copy-Item -Recurse -Force (Join-Path $QemuDir "share") (Join-Path $qemuOut "share")
}

Write-Host "[3/4] Bundling EDK2 / OVMF UEFI firmware..."
$edkCode = Get-ChildItem -Path $QemuDir -Recurse -Filter "edk2-x86_64-code.fd" -ErrorAction SilentlyContinue | Select-Object -First 1
$edkVars = Get-ChildItem -Path $QemuDir -Recurse -Filter "edk2-i386-vars.fd" -ErrorAction SilentlyContinue | Select-Object -First 1
if ($edkCode) {
    Copy-Item $edkCode.FullName (Join-Path $fwOut "OVMF_CODE.fd")
}
if ($edkVars) {
    Copy-Item $edkVars.FullName (Join-Path $fwOut "OVMF_VARS.fd")
}

# License texts for everything redistributed in the bundle (QEMU is GPL-2.0: ship its license
# and record the exact version so users can obtain the matching source).
$licOut = Join-Path $bundleDir "runtime\licenses"
New-Item -ItemType Directory -Force -Path $licOut | Out-Null
$qemuLicenses = Get-ChildItem -Path $QemuDir -File | Where-Object { $_.Name -match '^(COPYING|LICENSE)' }
if (-not $qemuLicenses) { throw "QEMU license files (COPYING) not found in $QemuDir; refusing to redistribute QEMU without them." }
$qemuLicenses | ForEach-Object { Copy-Item $_.FullName (Join-Path $licOut ("QEMU-" + $_.Name)) }
# Read the version without running QEMU: on a headless build machine a QEMU error dialog
# (for example a missing DLL) would wait forever for a click.
$qemuExe = Join-Path $QemuDir "qemu-system-x86_64.exe"
$qemuVersion = ""
$versionFile = Join-Path $QemuDir "VERSION"
if (Test-Path $versionFile) { $qemuVersion = (Get-Content $versionFile -TotalCount 1).Trim() }
if ($qemuVersion -notmatch '^\d+\.\d+\.\d+') { $qemuVersion = (Get-Item $qemuExe).VersionInfo.ProductVersion }
if ($qemuVersion -notmatch '^(\d+\.\d+\.\d+)') { throw "cannot determine the bundled QEMU version from $QemuDir" }
"QEMU emulator version $($Matches[1])" | Set-Content (Join-Path $licOut "QEMU-VERSION.txt")
Write-Host "    QEMU version $($Matches[1])"

Write-Host "[4/4] Creating dist\orchard-windows-x64.zip and dist\orchard-windows-x64-no-qemu.zip..."
foreach ($d in $bundleDir, $liteDir) {
    $zipPath = "$d.zip"
    if (Test-Path $zipPath) { Remove-Item -Force $zipPath }
    # The archive holds the folder itself, so it unpacks into one tidy directory.
    Compress-Archive -Path $d -DestinationPath $zipPath -Force
    $zipSizeMb = [math]::Round((Get-Item $zipPath).Length / 1MB, 2)
    Write-Host "Created $zipPath ($zipSizeMb MB)"
}
