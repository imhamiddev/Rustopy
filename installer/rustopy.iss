; Inno Setup script for Rustopy (per-user install, no admin rights needed).
#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif

[Setup]
AppId={{B7A5D3E2-6C1F-4F0E-9A57-3D2C8E1F4A10}
AppName=Rustopy
AppVersion={#AppVersion}
AppPublisher=imhamiddev
AppPublisherURL=https://github.com/imhamiddev/Rustopy
DefaultDirName={autopf}\Rustopy
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
OutputDir=..\dist-installer
OutputBaseFilename=Rustopy-Setup-{#AppVersion}
SetupIconFile=..\crates\rustopy-app\assets\rustopy.ico
UninstallDisplayIcon={app}\rustopy.exe
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

[Tasks]
Name: "autostart"; Description: "Start Rustopy with Windows"; Flags: unchecked

[Files]
Source: "..\target\release\rustopy.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Rustopy"; Filename: "{app}\rustopy.exe"

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Rustopy"; ValueData: """{app}\rustopy.exe"" --background"; Tasks: autostart; Flags: uninsdeletevalue
; Entries the app itself may add later: remove them again on uninstall.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "Rustopy"; Flags: dontcreatekey uninsdeletevalue
Root: HKCU; Subkey: "Software\Classes\Directory\Background\shell\Rustopy.Paste"; ValueType: none; Flags: dontcreatekey uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Drive\Background\shell\Rustopy.Paste"; ValueType: none; Flags: dontcreatekey uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Directory\shell\Rustopy.PasteInto"; ValueType: none; Flags: dontcreatekey uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\Rustopy"; ValueType: none; Flags: dontcreatekey uninsdeletekey

[Run]
Filename: "{app}\rustopy.exe"; Parameters: "--background"; Description: "Start Rustopy now"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{app}\rustopy.exe"; Parameters: "quit"; Flags: runhidden; RunOnceId: "QuitRustopy"

[Code]
// Ask a running instance to quit so the executable can be replaced on upgrade.
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
begin
  if FileExists(ExpandConstant('{app}\rustopy.exe')) then
    Exec(ExpandConstant('{app}\rustopy.exe'), 'quit', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := '';
end;
