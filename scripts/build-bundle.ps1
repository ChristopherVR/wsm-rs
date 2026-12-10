# Build an all-in-one Windows bundle for Orchard (wsm-rs) containing:
#   - wsm.exe (unified CLI + host daemon + Win32/DWM compositor + Apple Recovery downloader)
#   - runtime/qemu/ (qemu-system-x86_64.exe, qemu-img.exe, required DLLs, share/ BIOS/EFI data)
#   - runtime/firmware/ (OVMF_CODE.fd, OVMF_VARS.fd)
# Output: dist\orchard-wsm-windows-x86_64-full.zip and dist\wsm-windows-x86_64.exe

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
$bundleDir = Join-Path $distRoot "orchard-wsm-windows-x86_64-full"
$qemuOut = Join-Path $bundleDir "runtime\qemu"
$fwOut = Join-Path $bundleDir "runtime\firmware"

if (Test-Path $bundleDir) { Remove-Item -Recurse -Force $bundleDir }
New-Item -ItemType Directory -Force -Path $qemuOut, $fwOut | Out-Null

# Stage unified CLI and daemon binaries
Copy-Item "target\release\wsm.exe" (Join-Path $bundleDir "wsm.exe")
Copy-Item "target\release\wsm.exe" (Join-Path $distRoot "wsm-windows-x86_64.exe")
if (Test-Path "target\release\wsmd.exe") {
    Copy-Item "target\release\wsmd.exe" (Join-Path $bundleDir "wsmd.exe")
    Copy-Item "target\release\wsmd.exe" (Join-Path $distRoot "wsmd-windows-x86_64.exe")
}
Copy-Item "README.md" (Join-Path $bundleDir "README.md")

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
Copy-Item "LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md" $bundleDir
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

Write-Host "[4/4] Creating single archive dist\orchard-wsm-windows-x86_64-full.zip..."
$zipPath = Join-Path $distRoot "orchard-wsm-windows-x86_64-full.zip"
if (Test-Path $zipPath) { Remove-Item -Force $zipPath }
Compress-Archive -Path "$bundleDir\*" -DestinationPath $zipPath -Force

$zipSizeMb = [math]::Round((Get-Item $zipPath).Length / 1MB, 2)
Write-Host "Done! Created $zipPath ($zipSizeMb MB)"
