; SPDX-FileCopyrightText: 2026 The Nimbus contributors
; SPDX-License-Identifier: GPL-3.0-or-later
;
; The per-user Windows installer (NSIS 3), built by
; scripts/package-windows.sh (docs/release.md), which passes:
;
;   /DVERSION=0.1.0-beta.2   /DNUMERIC=0.1.0
;   /DOUTFILE=<setup.exe>    /DSTAGE=<the staged folder>
;   /DFILES=<install list>   /DUNFILES=<uninstall list>
;
; The two lists name every staged file, so the uninstaller removes exactly
; what was installed and never a whole folder.
;
; It installs for the current user only, with no administrator rights, in
; %LOCALAPPDATA%\Programs\Nimbus; adds a Start menu shortcut and an entry
; in Settings > Apps; and registers the nimbus:// link scheme under
; HKCU\Software\Classes\nimbus, which the tracker sign-in returns to. The
; uninstaller removes all of it and leaves the user's settings, library
; and downloads alone.

!ifndef VERSION
  !error "VERSION is not defined"
!endif
!ifndef NUMERIC
  !error "NUMERIC is not defined"
!endif
!ifndef OUTFILE
  !error "OUTFILE is not defined"
!endif
!ifndef STAGE
  !error "STAGE is not defined"
!endif
!ifndef FILES
  !error "FILES is not defined"
!endif
!ifndef UNFILES
  !error "UNFILES is not defined"
!endif

!define APP "Nimbus"
!define EXE "nimbus.exe"
!define SCHEME "Software\Classes\nimbus"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP}"

Unicode true
ManifestDPIAware true
; bzip2, not LZMA: NSIS's LZMA module is under the CPL, its bzip2 and zlib
; modules under permissive licences with no conditions on binaries.
SetCompressor /SOLID bzip2
RequestExecutionLevel user
Name "${APP}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\${APP}"
BrandingText "${APP} ${VERSION}"

!include "MUI2.nsh"

!define MUI_FINISHPAGE_RUN "$INSTDIR\${EXE}"
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
; The first is the default; Windows's display language picks between them.
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Spanish"

VIProductVersion "${NUMERIC}.0"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductName" "${APP}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileDescription" "${APP} installer"
VIAddVersionKey /LANG=${LANG_ENGLISH} "CompanyName" "The Nimbus contributors"
VIAddVersionKey /LANG=${LANG_ENGLISH} "LegalCopyright" "GPL-3.0-or-later"

Section
  SetShellVarContext current
  ; An earlier version: its uninstaller removes the files it listed, which
  ; may differ from this version's (mpv's DLL names change).
  IfFileExists "$INSTDIR\uninstall.exe" 0 +2
    ExecWait '"$INSTDIR\uninstall.exe" /S _?=$INSTDIR'

  !include "${FILES}"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  CreateShortcut "$SMPROGRAMS\${APP}.lnk" "$INSTDIR\${EXE}"

  WriteRegStr HKCU "${SCHEME}" "" "URL:${APP}"
  WriteRegStr HKCU "${SCHEME}" "URL Protocol" ""
  WriteRegStr HKCU "${SCHEME}\DefaultIcon" "" '"$INSTDIR\${EXE}",0'
  WriteRegStr HKCU "${SCHEME}\shell\open\command" "" '"$INSTDIR\${EXE}" "%1"'

  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${APP}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "The Nimbus contributors"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" '"$INSTDIR\${EXE}"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  SetShellVarContext current
  !include "${UNFILES}"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\${APP}.lnk"
  DeleteRegKey HKCU "${SCHEME}"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
SectionEnd
