; One per-user app installation, independent of the persistent WSL guest.
[Setup]
AppId={{8EEBAFB5-B090-496D-9FE0-B7AC3FE3DBD1}
AppName=Bolt
AppVersion={#BoltVersion}
AppPublisher=maqalaqil
AppPublisherURL=https://github.com/maqalaqil/bolt
AppSupportURL=https://github.com/maqalaqil/bolt/issues
AppUpdatesURL=https://github.com/maqalaqil/bolt/releases
DefaultDirName={localappdata}\Programs\Bolt
PrivilegesRequired=lowest
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
MinVersion=10.0.19045
DisableProgramGroupPage=yes
DisableDirPage=yes
UninstallDisplayIcon={app}\Bolt.exe
SetupIconFile={#Package}\bolt.ico
OutputBaseFilename=Bolt-windows-x86_64-Setup
OutputDir={#BuildOutput}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no
#ifdef BoltSigned
SignTool=BoltAuth
SignedUninstaller=yes
#endif

[Files]
Source: "{#Package}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{userprograms}\Bolt"; Filename: "{app}\Bolt.exe"; WorkingDir: "{app}"

[Run]
Filename: "{app}\Bolt.exe"; Description: "Open Bolt and set up its Linux runtime"; Flags: postinstall nowait skipifsilent

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\RunOnce"; ValueType: none; ValueName: "BoltDesktopCompleteSetup"; Flags: dontcreatekey uninsdeletevalue
