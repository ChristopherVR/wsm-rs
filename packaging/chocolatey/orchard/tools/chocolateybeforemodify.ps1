# Runs before an upgrade or uninstall: wsmd.exe and wsm.exe are locked while they run, so
# stop every macOS instance and its daemon cleanly first (the same as `wsm --shutdown`).
$ErrorActionPreference = 'Continue'
$toolsDir = Split-Path -Parent $MyInvocation.MyCommand.Definition
$wsm = Join-Path $toolsDir 'orchard-windows-x64\wsm.exe'
if (Test-Path $wsm) {
  try {
    & $wsm --shutdown
  } catch {
    Write-Warning "wsm --shutdown failed: $_"
  }
}
