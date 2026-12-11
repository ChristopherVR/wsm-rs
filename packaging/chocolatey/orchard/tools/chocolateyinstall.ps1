# Template: scripts/new-chocolatey-package.ps1 fills in the placeholders in double braces.
$ErrorActionPreference = 'Stop'
$toolsDir = Split-Path -Parent $MyInvocation.MyCommand.Definition

# The release zip holds one folder, orchard-windows-x64, with wsm.exe and wsmd.exe.
# Chocolatey creates the wsm and wsmd shims for every .exe under the package folder.
$packageArgs = @{
  packageName    = $env:ChocolateyPackageName
  unzipLocation  = $toolsDir
  url64bit       = '{{URL}}'
  checksum64     = '{{SHA256}}'
  checksumType64 = 'sha256'
}
Install-ChocolateyZipPackage @packageArgs

Write-Host ''
Write-Host 'Orchard is installed. Next steps:'
Write-Host '  wsm doctor         check this PC (QEMU, Windows Hypervisor Platform, firmware)'
Write-Host '  wsm --install      download and set up macOS'
Write-Host 'Docs: https://christophervr.github.io/wsm-rs/'
