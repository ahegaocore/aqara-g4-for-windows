; Aqara G4 for Windows — installer (M-046).
; Per-user install: no admin rights, no UAC prompt. Autostart is
; managed by the app itself (tray menu, HKCU Run value
; "AqaraG4ForWindows"); the installer never touches it on
; install/upgrade, so an enabled autostart survives updates.
; Uninstall removes the Run value; settings/history in
; %APPDATA%\AqaraG4ForWindows are kept (user data).

#define MyAppName "Aqara G4 for Windows"
; Version is passed by build-installer.ps1 from Cargo.toml
; (/DMyAppVersion=...); the fallback must match Cargo.toml.
#ifndef MyAppVersion
#define MyAppVersion "0.3.5"
#endif
#define MyAppExeName "aqara-g4-for-windows.exe"

[Setup]
; Stable AppId — upgrades replace the previous install in place.
AppId={{8F3A2C41-6B7D-4E19-9A52-4C71D0E5B901}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher=Aqara G4 for Windows (unofficial client)
DefaultDirName={localappdata}\Programs\Aqara G4 for Windows
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputDir=..\dist
OutputBaseFilename=AqaraG4ForWindows-Setup-{#MyAppVersion}
SetupIconFile=..\assets\app.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

[Languages]
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\app.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\app.ico"; AppUserModelID: "AqaraG4ForWindows"
Name: "{group}\Удалить {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\app.ico"; Tasks: desktopicon; AppUserModelID: "AqaraG4ForWindows"

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#MyAppName}}"; Flags: nowait postinstall skipifsilent

[Registry]
; Only on uninstall: drop the app's autostart entry so Windows does
; not try to launch a removed exe. Install/upgrade never writes it.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "AqaraG4ForWindows"; Flags: uninsdeletevalue dontcreatekey
