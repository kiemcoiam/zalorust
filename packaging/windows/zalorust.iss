; Inno Setup 6 script for ZaloRust Windows Installer
; Per-user install (no Admin UAC required) into %LocalAppData%\Programs\ZaloRust
; Supports silent auto-update via: ZaloRust-Setup.exe /SILENT /CLOSEAPPLICATIONS /RESTARTAPPLICATIONS
; Includes clean Uninstall flow with optional user-data wipe prompt.

#ifndef MyAppVersion
  #define MyAppVersion "0.1.0"
#endif

#define MyAppName "ZaloRust"
#define MyAppPublisher "ZaloRust Project"
#define MyAppURL "https://github.com/zalorust/zalorust"
#define MyAppExeName "zalo-desktop.exe"
#define MyDaemonExeName "zalorust-daemon.exe"

[Setup]
AppId={{8E92D4A1-6C5F-4A2B-9E38-7B1F4D2A0C91}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
VersionInfoVersion={#MyAppVersion}.0
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}
DefaultDirName={localappdata}\Programs\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
OutputDir=..\..\dist
OutputBaseFilename=ZaloRust-Setup-{#MyAppVersion}-x86_64
SetupIconFile=..\..\assets\zalorust.ico
UninstallDisplayName={#MyAppName}
UninstallDisplayIcon={app}\{#MyAppExeName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
CloseApplications=force
RestartApplications=yes
MinVersion=10.0

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut for ZaloRust"; GroupDescription: "Additional options:"
Name: "autostart"; Description: "Launch ZaloRust automatically when Windows starts"; GroupDescription: "Additional options:"; Flags: unchecked

[Files]
Source: "..\..\target\release\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\target\release\{#MyDaemonExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\assets\zalorust.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\zalorust.ico"
Name: "{autoprograms}\Uninstall {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\zalorust.ico"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "ZaloRust"; ValueData: """{app}\{#MyAppExeName}"""; Flags: uninsdeletevalue; Tasks: autostart

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "Launch ZaloRust now"; Flags: nowait postinstall skipifsilent

[Code]
procedure StopRunningZaloRust();
var
  ResultCode: Integer;
begin
  // Cleanly stop tray-resident ZaloRust processes before replacing or removing binaries
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /T /IM {#MyAppExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /T /IM {#MyDaemonExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(400);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopRunningZaloRust();
  Result := '';
end;

function InitializeUninstall(): Boolean;
begin
  StopRunningZaloRust();
  Result := True;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DataDir: String;
  Choice: Integer;
begin
  if (CurUninstallStep = usPostUninstall) and (not UninstallSilent) then
  begin
    DataDir := ExpandConstant('{localappdata}\zalorust');
    if DirExists(DataDir) then
    begin
      Choice := MsgBox(
        'Do you also want to delete all local ZaloRust data (message history, media cache, saved login session, and settings) at:' + #13#10 +
        DataDir + #13#10#13#10 +
        'Choose NO to keep your chat history for future reinstalls.',
        mbConfirmation,
        MB_YESNO or MB_DEFBUTTON2
      );
      if Choice = IDYES then
      begin
        DelTree(DataDir, True, True, True);
      end;
    end;
  end;
end;
