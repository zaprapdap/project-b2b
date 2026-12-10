# SPDX-License-Identifier: GPL-3.0-or-later
# Installs the signed B2B Master Windows virtual audio driver.
# Preferred 1-click path: double-click B2BMaster-Driver-Setup.exe (automatically creates the
# ROOT\B2BMasterAudio virtual audio device node, installs b2b_win_bridge.exe, and verifies OBS readiness).
# Never bypasses Windows driver signature enforcement or Secure Boot.

param(
    [string]$InfPath = "$PSScriptRoot\..\driver\x64\Release\B2BMaster.inf",
    [string]$SetupExe = "$PSScriptRoot\..\installer\B2BMaster-Driver-Setup.exe"
)

$ErrorActionPreference = "Stop"

if (Test-Path $SetupExe) {
    Write-Host "==> Launching native 1-click installer ($SetupExe)..."
    $proc = Start-Process -FilePath $SetupExe -ArgumentList "--install", "--inf", "`"$InfPath`"" -Verb RunAs -Wait -PassThru
    exit $proc.ExitCode
}

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator
)
if (-not $isAdmin) {
    Write-Error "Administrator privileges are required to register the 'B2B Master' audio device. Double-click B2BMaster-Driver-Setup.exe or re-run in an elevated PowerShell window."
    exit 1
}

if (-not (Test-Path $InfPath)) {
    Write-Error "Driver INF not found at $InfPath. Build and sign B2BMaster.sys first, or run B2BMaster-Driver-Setup.exe."
    exit 1
}

Write-Host "==> Staging B2B Master Virtual Audio Driver via pnputil (note: use B2BMaster-Driver-Setup.exe to auto-create the ROOT\B2BMasterAudio virtual device)..."
pnputil /add-driver "$InfPath" /install
if ($LASTEXITCODE -ne 0) {
    Write-Error "pnputil failed with exit code $LASTEXITCODE."
    exit $LASTEXITCODE
}

Write-Host "==> Verifying 'B2B Master' endpoint availability..."
& "$PSScriptRoot\verify_windows_driver.ps1"
