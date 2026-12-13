; Glint installer (NSIS). Needs admin and installs to Program Files: Windows gives UIAccess (hotkey
; and overlay over apps that run as administrator) only to a signed exe in a secure folder.
; Build: pwsh tools\build.ps1; makensis /DVERSION=0.1.0 installer\glint.nsi
; Output: dist\Glint-Setup-x64-<version>.exe

Unicode true
!include "MUI2.nsh"
!include "LogicLib.nsh"

!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!ifndef BIN
  !define BIN "..\target\release"
!endif

Name "Glint"
OutFile "..\dist\Glint-Setup-x64-${VERSION}.exe"
InstallDir "$PROGRAMFILES64\Glint"
RequestExecutionLevel admin
SetCompressor /SOLID lzma
BrandingText "Glint ${VERSION}"

!define MUI_ICON "..\assets\glint.ico"
!define MUI_UNICON "..\assets\glint.ico"
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION StartGlint
!define MUI_FINISHPAGE_RUN_TEXT "Start Glint now (Ctrl+Alt+S to snip)"
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "Glint"
VIAddVersionKey "FileDescription" "Glint installer"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "MIT License"

!define UNINST "Software\Microsoft\Windows\CurrentVersion\Uninstall\Glint"
!define RUNKEY "Software\Microsoft\Windows\CurrentVersion\Run"

; The per-user install of 0.3.x and older.
!define OLDDIR "$LOCALAPPDATA\Programs\Glint"
!define POWERSHELL "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe"

; Ask a running Glint to quit, then make sure it is gone, so its files can be replaced.
; ExecShellWait, not Exec: CreateProcess can refuse a UIAccess exe.
!macro StopGlint DIR
  IfFileExists "${DIR}\glint.exe" 0 +3
    ExecShellWait "open" "${DIR}\glint.exe" "quit" SW_HIDE
    Sleep 800
  nsExec::Exec 'taskkill /f /im glint-editor.exe'
  nsExec::Exec 'taskkill /f /im glint.exe'
!macroend

; Setup runs as admin, and Glint must not: it would pass that on to the editor. Explorer starts it
; as the signed-in user; the shortcut carries the argument.
Function StartGlint
  Exec '"$WINDIR\explorer.exe" "$INSTDIR\Start Glint.lnk"'
FunctionEnd

Section "Install"
  ; Start with Windows: on for a new install, unchanged on an update.
  ReadRegStr $1 HKLM "${UNINST}" "DisplayVersion"
  ${If} $1 == ""
    ReadRegStr $1 HKCU "${UNINST}" "DisplayVersion"
  ${EndIf}
  ReadRegStr $2 HKCU "${RUNKEY}" "Glint"

  !insertmacro StopGlint "$INSTDIR"
  !insertmacro StopGlint "${OLDDIR}"

  SetOutPath "$INSTDIR"
  ; The plain build goes in first and the UIAccess build is signed in .stage, then copied over it:
  ; an unsigned UIAccess build does not start at all, so setup never leaves one in place.
  File "${BIN}\glint.exe"
  File "${BIN}\glint-editor.exe"
  RMDir /r "$INSTDIR\.stage"
  CreateDirectory "$INSTDIR\.stage"
  File "/oname=$INSTDIR\.stage\glint.exe" "${BIN}\glint-ua.exe"
  File "/oname=$INSTDIR\.stage\local-sign.ps1" "local-sign.ps1"
  DetailPrint "Signing Glint on this PC..."
  nsExec::ExecToLog '"${POWERSHELL}" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\.stage\local-sign.ps1" -Stage "$INSTDIR\.stage\glint.exe"'
  Pop $0
  ${If} $0 == 0
    ClearErrors
    CopyFiles /SILENT "$INSTDIR\.stage\glint.exe" "$INSTDIR\glint.exe"
    ${If} ${Errors}
      File "${BIN}\glint.exe"
      StrCpy $0 1
    ${EndIf}
  ${EndIf}
  RMDir /r "$INSTDIR\.stage"
  ${If} $0 != 0
    MessageBox MB_ICONEXCLAMATION|MB_OK "Glint is installed, but setup could not sign it on this PC. It works, except over apps that run as administrator (such as Task Manager). Run setup again to retry." /SD IDOK
  ${EndIf}

  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateShortcut "$INSTDIR\Start Glint.lnk" "$INSTDIR\glint.exe" "--background" "$INSTDIR\glint.exe" 0

  ; Move from the old per-user install. Settings and screenshots are elsewhere and stay.
  Delete "$SMPROGRAMS\Glint.lnk"
  Delete "${OLDDIR}\glint.exe"
  Delete "${OLDDIR}\glint-editor.exe"
  Delete "${OLDDIR}\Uninstall.exe"
  RMDir "${OLDDIR}"
  DeleteRegKey HKCU "${UNINST}"

  ${If} $1 == ""
  ${OrIf} $2 != ""
    WriteRegStr HKCU "${RUNKEY}" "Glint" '"$INSTDIR\glint.exe" --background'
  ${EndIf}

  SetShellVarContext all
  CreateShortcut "$SMPROGRAMS\Glint.lnk" "$INSTDIR\glint.exe" "" "$INSTDIR\glint.exe" 0
  SetShellVarContext current

  WriteRegStr HKLM "${UNINST}" "DisplayName" "Glint"
  WriteRegStr HKLM "${UNINST}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKLM "${UNINST}" "Publisher" "Glint"
  WriteRegStr HKLM "${UNINST}" "DisplayIcon" "$INSTDIR\glint.exe"
  WriteRegStr HKLM "${UNINST}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "${UNINST}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKLM "${UNINST}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKLM "${UNINST}" "NoModify" 1
  WriteRegDWORD HKLM "${UNINST}" "NoRepair" 1
  WriteRegDWORD HKLM "${UNINST}" "EstimatedSize" 12000
  ; Silent installs (updates) start Glint again right away.
  ${If} ${Silent}
    Call StartGlint
  ${EndIf}
SectionEnd

Section "Uninstall"
  !insertmacro StopGlint "$INSTDIR"
  CreateDirectory "$INSTDIR\.stage"
  File "/oname=$INSTDIR\.stage\local-sign.ps1" "local-sign.ps1"
  nsExec::ExecToLog '"${POWERSHELL}" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\.stage\local-sign.ps1" -Remove'
  Pop $0
  RMDir /r "$INSTDIR\.stage"
  Delete "$INSTDIR\glint.exe"
  Delete "$INSTDIR\glint-editor.exe"
  Delete "$INSTDIR\Start Glint.lnk"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  SetShellVarContext all
  Delete "$SMPROGRAMS\Glint.lnk"
  SetShellVarContext current
  DeleteRegValue HKCU "${RUNKEY}" "Glint"
  DeleteRegKey HKLM "${UNINST}"
  ; Settings in %APPDATA%\Glint and saved screenshots are kept.
SectionEnd

Function .onInit
  SetRegView 64
FunctionEnd

Function un.onInit
  SetRegView 64
FunctionEnd
