# SPDX-License-Identifier: GPL-3.0-or-later
# Uninstalls the B2B Master Windows virtual audio driver and companion bridge cleanly.
# Preferred 1-click path: delegates to B2BMaster-Driver-Setup.exe --uninstall when present.

param(
    [string]$SetupExe = "$PSScriptRoot\..\installer\B2BMaster-Driver-Setup.exe"
)

$ErrorActionPreference = "Stop"

if (Test-Path $SetupExe) {
    Write-Host "==> Launching native 1-click uninstaller ($SetupExe --uninstall)..."
    $proc = Start-Process -FilePath $SetupExe -ArgumentList "--uninstall" -Verb RunAs -Wait -PassThru
    exit $proc.ExitCode
}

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
        if ($LASTEXITCODE -ne 0) {
            Write-Error "pnputil /delete-driver $oem failed with exit code $LASTEXITCODE."
            exit $LASTEXITCODE
        }
    }
}
Write-Host "==> B2B Master virtual audio device removed."
