# SPDX-License-Identifier: GPL-3.0-or-later
# Installs the signed B2B Master Windows virtual audio driver cleanly via pnputil.
# Never bypasses Windows driver signature enforcement or Secure Boot.

param(
    [string]$InfPath = "$PSScriptRoot\..\driver\x64\Release\B2BMaster.inf"
)

$ErrorActionPreference = "Stop"

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator
)
if (-not $isAdmin) {
    Write-Error "Administrator privileges are required to register the 'B2B Master' audio device. Please re-run in an elevated PowerShell window."
    exit 1
}

if (-not (Test-Path $InfPath)) {
    Write-Error "Driver INF not found at $InfPath. Build and sign B2BMaster.sys first."
    exit 1
}

Write-Host "==> Installing B2B Master Virtual Audio Driver via pnputil..."
pnputil /add-driver "$InfPath" /install

Write-Host "==> Verifying 'B2B Master' endpoint availability..."
& "$PSScriptRoot\verify_windows_driver.ps1"
