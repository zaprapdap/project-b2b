# SPDX-License-Identifier: GPL-3.0-or-later
# Uninstalls the B2B Master Windows virtual audio driver cleanly via pnputil.

$ErrorActionPreference = "Stop"

Write-Host "==> Searching Windows driver store for B2BMaster.inf..."
$entries = pnputil /enum-drivers | Select-String -Pattern "B2BMaster\.inf" -Context 2,0
if (-not $entries) {
    Write-Host "B2B Master driver is not currently installed."
    exit 0
}

foreach ($entry in $entries) {
    $oemLine = $entry.Context.PreContext | Where-Object { $_ -match "oem\d+\.inf" } | Select-Object -First 1
    if ($oemLine -match "(oem\d+\.inf)") {
        $oem = $Matches[1]
        Write-Host "==> Removing driver package $oem..."
        pnputil /delete-driver $oem /uninstall /force
    }
}
Write-Host "==> B2B Master virtual audio device removed."
