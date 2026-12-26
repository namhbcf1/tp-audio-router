# Build TP Audio Router and copy the binary to dist\.
# Usage:  .\build.ps1            (debug)
#         .\build.ps1 -Release   (release, staged as dist\tp-audio-router.exe)
#
# On a normal dev PC / GitHub runner the standard Rust MSVC toolchain works as-is.
# This PC keeps a local-only helper at tools\gpui-env.ps1 (MSVC + SDK discovery and a
# rust-lld workaround for a broken lib.exe); it is used automatically when present.
param([switch]$Release)
$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$envHelper = Join-Path $root 'tools\gpui-env.ps1'
if (Test-Path -LiteralPath $envHelper) {
    . $envHelper
} elseif (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    $cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
    if (Test-Path -LiteralPath (Join-Path $cargoBin 'cargo.exe')) { $env:PATH = "$cargoBin;$env:PATH" }
}
Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
Set-Location $root
$argsList = @('build')
if ($Release) { $argsList += '--release' }
& cargo @argsList
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$profileDir = if ($Release) { 'release' } else { 'debug' }
$exe = Join-Path $root "target\$profileDir\tp-audio-router.exe"
if (-not (Test-Path -LiteralPath $exe)) { throw "Built executable not found: $exe" }
$dist = Join-Path $root 'dist'
New-Item -ItemType Directory -Force -Path $dist | Out-Null
Copy-Item -LiteralPath $exe -Destination (Join-Path $dist 'tp-audio-router.exe') -Force
Write-Host "Built and staged: $(Join-Path $dist 'tp-audio-router.exe') ($((Get-Item (Join-Path $dist 'tp-audio-router.exe')).Length) bytes)"
