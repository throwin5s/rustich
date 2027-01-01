; Rustich for Windows, packed by Inno Setup 6.
;
;   ISCC.exe /DAppVersion=0.8.1 /DSourceDir=...\package packaging\windows\rustich.iss
;
; CI passes the version and the folder the build was staged in; the defaults
; let the script run from a checkout. The install is per user and needs no
; administrator, which also lets the app's own updater replace the files: it
; unpacks the portable zip into this folder, and a folder under Program Files
; would have asked for elevation on every update.

#define AppName "Rustich"
#define AppExe "rustich.exe"
#define AppUrl "https://github.com/throwin5s/rustich"

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\..\package"
#endif

[Setup]
AppId={{EBB8F534-50A2-4860-9141-1C79B0CECA64}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=Rustich
AppPublisherURL={#AppUrl}
AppSupportURL={#AppUrl}/issues
AppUpdatesURL={#AppUrl}/releases
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir=..\..\dist
OutputBaseFilename=Rustich-windows-x64-setup
SetupIconFile=..\..\assets\icon.ico
UninstallDisplayIcon={app}\Rustich.ico
VersionInfoVersion={#AppVersion}
VersionInfoProductName={#AppName}
VersionInfoDescription={#AppName} installer
VersionInfoCompany=Rustich
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
; libmpv travels with the app, so a fresh Windows install has nothing else to
; download. The wildcard is deliberate: a build staged without a DLL fails here
; rather than shipping a player that cannot play.
Source: "{#SourceDir}\rustich.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\*.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\LIBMPV-NOTICE.txt"; DestDir: "{app}"; Flags: ignoreversion
; libmpv is GPL licensed; its licence travels with it when the build has one.
Source: "{#SourceDir}\COPYING*"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#SourceDir}\Inter-OFL.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\FontAwesome-LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\assets\icon.ico"; DestDir: "{app}"; DestName: "Rustich.ico"; Flags: ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"; IconFilename: "{app}\Rustich.ico"; WorkingDir: "{app}"; Comment: "Rustich - ad-free Twitch player"
Name: "{group}\Uninstall {#AppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; IconFilename: "{app}\Rustich.ico"; WorkingDir: "{app}"; Tasks: desktopicon

[Registry]
; Windows Run and Start-menu search resolve "rustich" through App Paths, even
; before the search index catches up with a newly written shortcut.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\rustich.exe"; ValueType: string; ValueName: ""; ValueData: "{app}\{#AppExe}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\rustich.exe"; ValueType: string; ValueName: "Path"; ValueData: "{app}"; Flags: uninsdeletekey

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#StringChange(AppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

; Nothing deletes the whole install folder: the uninstaller already removes the
; files it wrote, and a folder someone pointed the installer at may hold more
; than this app.
