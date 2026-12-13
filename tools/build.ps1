# Release build of both variants of glint.exe, for the installer.
#   target\release\glint-ua.exe  UIAccess manifest; setup signs it on the PC it installs to
#   target\release\glint.exe     plain (dev, e2e, fallback when signing fails)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
Set-Location $root
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "$root\target" }
$ua = "$target\release\glint-ua.exe"
if (Test-Path $ua) { Remove-Item $ua -Force }   # never pack an old one

$env:GLINT_UIACCESS = '1'
try {
    cargo build --release -p glint
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    Copy-Item "$target\release\glint.exe" $ua
} finally {
    Remove-Item Env:GLINT_UIACCESS
}
cargo build --release --workspace
exit $LASTEXITCODE
