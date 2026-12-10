# SPDX-License-Identifier: GPL-3.0-or-later
# Packages and EV-signs B2BMaster driver CAB for Microsoft Partner Center Attestation Signing.
# Never attempts to disable Secure Boot or bypass Windows driver signature enforcement.

param(
    [Parameter(Mandatory=$true)][string]$DriverOutDir,
    [Parameter(Mandatory=$true)][string]$EvCertThumbprint,
    [string]$TimestampUrl = "http://timestamp.digicert.com",
    [string]$OutCab = "$PSScriptRoot\..\B2BMaster-Attestation.cab"
)

$ErrorActionPreference = "Stop"

Write-Host "==> Creating catalog and CAB archive from $DriverOutDir..."
$ddf = @"
.OPTION EXPLICIT
.Set CabinetNameTemplate=$(Split-Path $OutCab -Leaf)
.Set DiskDirectoryTemplate=$(Split-Path $OutCab -Parent)
.Set CompressionType=MSZIP
.Set Cabinet=on
.Set Compress=on
.Set DestinationDir=B2BMaster
$DriverOutDir\B2BMaster.sys
$DriverOutDir\B2BMaster.inf
$DriverOutDir\B2BMaster.pdb
"@
$ddfPath = "$env:TEMP\b2b_master_attest.ddf"
Set-Content -Path $ddfPath -Value $ddf
makecab /f $ddfPath

Write-Host "==> Signing CAB with EV Code Signing Certificate ($EvCertThumbprint)..."
signtool sign /v /sha1 $EvCertThumbprint /fd SHA256 /tr $TimestampUrl /td SHA256 "$OutCab"

Write-Host "DONE: Upload '$OutCab' to Microsoft Partner Center -> Hardware -> New Hardware Submission -> Attestation Signing."
