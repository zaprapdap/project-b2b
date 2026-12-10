# SPDX-License-Identifier: GPL-3.0-or-later
# Verifies that "B2B Master" is active in Windows Audio / PnP devices.

$dev = Get-PnpDevice -Class MEDIA -ErrorAction SilentlyContinue | Where-Object {
    $_.FriendlyName -like "*B2B Master*" -and $_.Status -eq "OK"
}

if ($dev) {
    Write-Host "SUCCESS: 'B2B Master' virtual audio device is active and ready for OBS Studio."
    exit 0
} else {
    Write-Warning "'B2B Master' audio device was not found or is not healthy."
    Write-Host "If Windows rejected an unsigned development build on a Secure Boot PC, ensure the driver package is signed via Microsoft Partner Center Attestation Signing."
    exit 1
}
