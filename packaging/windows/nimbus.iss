; SPDX-FileCopyrightText: 2026 The Nimbus contributors
; SPDX-License-Identifier: GPL-3.0-or-later
;
; The per-user Windows installer (Inno Setup 6), built by
; scripts/package-windows.sh (docs/release.md):
;
;   iscc /DAppVersion=0.1.0-beta.2 /DAppNumericVersion=0.1.0.0
;        /DStageDir=<staged folder> /DOutputDir=<out>
;        /DOutputName=nimbus-0.1.0-beta.2-windows-x86_64-setup
;        packaging\windows\nimbus.iss
;
; It installs for the current user only, with no administrator rights, in
; %LOCALAPPDATA%\Programs\Nimbus; adds a Start menu shortcut; and registers
; the nimbus:// link scheme under HKCU\Software\Classes\nimbus, which the
; tracker sign-in returns to. The uninstaller removes all three and leaves
; the user's settings, library and downloads alone.

#ifndef AppVersion
  #error AppVersion is not defined
#endif
#ifndef AppNumericVersion
  #error AppNumericVersion is not defined
#endif
#ifndef StageDir
  #error StageDir is not defined
#endif
#ifndef OutputDir
  #define OutputDir "."
#endif
#ifndef OutputName
  #define OutputName "nimbus-" + AppVersion + "-windows-x86_64-setup"
#endif

#define AppName "Nimbus"
#define AppExe "nimbus.exe"
#define Scheme "nimbus"

[Setup]
; Never change the AppId: it is how an update finds the installed copy.
AppId={{2CC9B584-7082-4773-AF4F-565E397F97B8}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=The Nimbus contributors
AppPublisherURL=https://github.com/Johanx22x/nimbus
AppSupportURL=https://github.com/Johanx22x/nimbus/issues
AppUpdatesURL=https://github.com/Johanx22x/nimbus/releases
VersionInfoVersion={#AppNumericVersion}
VersionInfoProductTextVersion={#AppVersion}
; Per user: no elevation prompt, and {userpf} is %LOCALAPPDATA%\Programs.
PrivilegesRequired=lowest
DefaultDirName={userpf}\{#AppName}
DisableDirPage=yes
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
UsePreviousAppDir=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
SourceDir={#StageDir}
OutputDir={#OutputDir}
OutputBaseFilename={#OutputName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
UninstallDisplayName={#AppName}
UninstallDisplayIcon={app}\{#AppExe}
; A running copy holds its files open: ask to close it before replacing.
CloseApplications=yes
RestartApplications=no
ChangesAssociations=yes

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"

[Files]
; Everything the package script staged: nimbus.exe, mpv.exe and the
; libraries mpv loads (they must sit beside it), and the licences and
; documents in doc\.
Source: "*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[InstallDelete]
; Files of an earlier version that this one may no longer ship: mpv's
; libraries, whose names change with their versions, and the documents.
Type: files; Name: "{app}\*.dll"
Type: filesandordirs; Name: "{app}\doc"

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"; WorkingDir: "{app}"

[Registry]
; The nimbus:// scheme, for the current user. Removed with the uninstaller.
Root: HKCU; Subkey: "Software\Classes\{#Scheme}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\{#Scheme}"; ValueType: string; ValueName: ""; ValueData: "URL:{#AppName}"
Root: HKCU; Subkey: "Software\Classes\{#Scheme}"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\{#Scheme}\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExe}"",0"
Root: HKCU; Subkey: "Software\Classes\{#Scheme}\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExe}"" ""%1"""

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent
