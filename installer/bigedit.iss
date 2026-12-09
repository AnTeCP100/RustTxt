; BigEdit installer (Inno Setup 7)
; Build: cargo build --release, then ISCC installer\bigedit.iss
; Output: installer\Output\BigEdit-Setup-<version>.exe

#define AppExe "..\target\release\bigedit.exe"
#define AppVersion GetVersionNumbersString(AppExe)

[Setup]
AppId={{70FC57F2-1057-433E-95F3-C42F9A970161}
AppName=BigEdit
AppVersion={#AppVersion}
AppPublisher=BigEdit
DefaultDirName={autopf}\BigEdit
DefaultGroupName=BigEdit
DisableProgramGroupPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\bigedit.exe
OutputBaseFilename=BigEdit-Setup-{#AppVersion}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
; Settings and the context menu are per user (%APPDATA%, HKCU)
UsedUserAreasWarning=no

[Tasks]
Name: "contextmenu"; Description: "加入檔案總管右鍵選單（BigEdit 子選單：Open / Queue / Compare）"
Name: "desktopicon"; Description: "建立桌面捷徑"; Flags: unchecked

[Files]
Source: "{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\BigEdit"; Filename: "{app}\bigedit.exe"
Name: "{autodesktop}\BigEdit"; Filename: "{app}\bigedit.exe"; Tasks: desktopicon

[Run]
; Context menu: written by the exe for the user who started setup
Filename: "{app}\bigedit.exe"; Parameters: "--shell-register"; Tasks: contextmenu; Flags: runasoriginaluser waituntilterminated
Filename: "{app}\bigedit.exe"; Parameters: "--shell-unregister"; Tasks: not contextmenu; Flags: runasoriginaluser waituntilterminated
Filename: "{app}\bigedit.exe"; Description: "啟動 BigEdit"; Flags: postinstall nowait skipifsilent runasoriginaluser

[UninstallRun]
Filename: "{app}\bigedit.exe"; Parameters: "--shell-unregister"; RunOnceId: "ShellUnregister"; Flags: waituntilterminated

[UninstallDelete]
; Settings and compare queue
Type: filesandordirs; Name: "{userappdata}\BigEdit"
