; SPDX-License-Identifier: GPL-3.0-or-later
; B2B Connect - Tauri 2 Windows NSIS Installer Hooks
; Automatically stops/installs/removes the B2B Master virtual audio device & bridge
; alongside the desktop app so Windows DJs only need one double-click .exe installer.

!macro NSIS_HOOK_PREINSTALL
  ${If} ${FileExists} "$INSTDIR\driver\B2BMaster-Driver-Setup.exe"
    DetailPrint "Stopping B2B Master audio bridge before upgrade..."
    ExecWait '"$INSTDIR\driver\B2BMaster-Driver-Setup.exe" --stop-bridge --silent' $0
    ${If} $0 != 0
      DetailPrint "Note: bridge stop helper returned exit code $0."
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ${If} ${FileExists} "$INSTDIR\driver\B2BMaster-Driver-Setup.exe"
    ${If} ${FileExists} "$INSTDIR\driver\B2BMaster.sys"
      DetailPrint "Installing B2B Master virtual audio device..."
      ExecWait '"$INSTDIR\driver\B2BMaster-Driver-Setup.exe" --install --silent --inf "$INSTDIR\driver\B2BMaster.inf"' $0
      ${If} $0 != 0
        DetailPrint "Warning: B2B Master driver setup returned exit code $0 (you can re-run it from B2B Connect -> Settings)."
      ${EndIf}
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ${If} ${FileExists} "$INSTDIR\driver\B2BMaster-Driver-Setup.exe"
    Push $R1
    Push $R2
    Push $R3
    Push $R4
    StrCpy $R1 0
    StrLen $R2 $CMDLINE
    StrCpy $R3 0
    ${DoWhile} $R3 < $R2
      StrCpy $R4 $CMDLINE 7 $R3
      ${If} $R4 == "/UPDATE"
        StrCpy $R1 1
        ${ExitDo}
      ${EndIf}
      IntOp $R3 $R3 + 1
    ${Loop}
    ${If} $R1 == 1
      DetailPrint "Stopping B2B Master audio bridge for in-place update..."
      ExecWait '"$INSTDIR\driver\B2BMaster-Driver-Setup.exe" --stop-bridge --silent' $0
      ${If} $0 != 0
        DetailPrint "Note: bridge stop helper returned exit code $0."
      ${EndIf}
    ${Else}
      DetailPrint "Removing B2B Master virtual audio device..."
      ExecWait '"$INSTDIR\driver\B2BMaster-Driver-Setup.exe" --uninstall --silent' $0
      ${If} $0 != 0
        DetailPrint "Warning: B2B Master driver uninstall returned exit code $0."
      ${EndIf}
    ${EndIf}
    Pop $R4
    Pop $R3
    Pop $R2
    Pop $R1
  ${EndIf}
!macroend
