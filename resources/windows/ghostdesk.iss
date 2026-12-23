; @author kongweiguang

#ifndef MyAppVersion
  #error MyAppVersion must be provided by ISCC
#endif
#ifndef SourceDir
  #error SourceDir must be provided by ISCC
#endif
#ifndef OutputDir
  #error OutputDir must be provided by ISCC
#endif
#ifndef MyAppFileVersion
  #define MyAppFileVersion MyAppVersion
#endif
#ifndef MyAppIdRaw
  #define MyAppIdRaw "{8374C7FE-C4BB-44CF-B535-1F795EB4A7BE}"
#endif
#ifndef MyAppId
  #define MyAppId "{" + MyAppIdRaw
#endif
#ifndef HasBundledVdd
  #if DirExists(SourceDir + "\drivers\vdd")
    #define HasBundledVdd
  #endif
#endif

#define MyAppName "GhostDesk"
#define MyAppPublisher "kongweiguang"
#define MyAppExeName "GhostDesk.exe"
#define MyHostExeName "ghostdesk-host.exe"
#define MyHostServiceName "GhostDeskHostService"

[Setup]
AppId={#MyAppId}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL=https://github.com/SAADAT-Abu/GhostDesktop
AppSupportURL=https://github.com/SAADAT-Abu/GhostDesktop/issues
AppUpdatesURL=https://github.com/SAADAT-Abu/GhostDesktop/releases
DefaultDirName={autopf}\GhostDesk
DefaultGroupName=GhostDesk
MinVersion=10.0
DisableProgramGroupPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename=GhostDesk-v{#MyAppVersion}-windows-x86_64-setup
SetupIconFile={#SourceDir}\ghostdesk.ico
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
CloseApplicationsFilter={#MyAppExeName}
RestartApplications=no
AppMutex=Global\GhostDesk_Running_Mutex,Local\GhostDesk_PerUser_Running_Mutex
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
VersionInfoVersion={#MyAppFileVersion}
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription=GhostDesk Remote Desktop Setup
VersionInfoProductName={#MyAppName}
VersionInfoProductVersion={#MyAppFileVersion}
LicenseFile={#SourceDir}\LICENSE.txt

[Messages]
WinVersionTooLowError=GhostDesk requires 64-bit Windows 10/11 or Windows Server 2016 and later.

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Components]
Name: "main"; Description: "GhostDesk Application & Host Service (Required)"; Types: full compact custom; Flags: fixed
#ifdef HasBundledVdd
Name: "vdd"; Description: "Virtual Display Driver (MttVDD, Recommended)"; Types: full
#endif
Name: "steam_audio"; Description: "Enable Steam WHQL Virtual Audio Driver (Virtual Microphone)"; Types: full; Check: HasSteamAudioDriverInf

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceDir}\{#MyAppExeName}"; DestDir: "{app}"; Components: main; Flags: ignoreversion
Source: "{#SourceDir}\{#MyHostExeName}"; DestDir: "{app}"; Components: main; Flags: ignoreversion; Check: ShouldInstallHostBinary
Source: "{#SourceDir}\LICENSE.txt"; DestDir: "{app}"; Components: main; Flags: ignoreversion
Source: "{#SourceDir}\README.md"; DestDir: "{app}"; Components: main; Flags: ignoreversion
#ifdef HasBundledVdd
Source: "{#SourceDir}\drivers\vdd\*"; DestDir: "{app}\drivers\vdd"; Components: vdd; Flags: ignoreversion recursesubdirs createallsubdirs
#endif

[Icons]
#ifndef SmokeBuild
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon
#endif

[UninstallDelete]
Type: filesandordirs; Name: "{app}\.stale"
Type: filesandordirs; Name: "{app}\drivers"
Type: files; Name: "{app}\{#MyAppExeName}.old"
Type: files; Name: "{app}\{#MyHostExeName}.old"

[Run]
#ifdef HasBundledVdd
Filename: "{app}\{#MyHostExeName}"; Parameters: "--setup-vdd"; Components: vdd; Check: ShouldRunVddSetup; StatusMsg: "Installing virtual display driver..."; Flags: runhidden waituntilterminated
#endif
Filename: "{app}\{#MyHostExeName}"; Parameters: "--setup-steam-audio"; Components: steam_audio; Check: ShouldRunSteamAudioSetup; StatusMsg: "Enabling Steam virtual audio driver..."; Flags: runhidden waituntilterminated
Filename: "{app}\{#MyHostExeName}"; Parameters: "--install-service --config-root ""{commonappdata}\GhostDesk\host"""; Check: ShouldSetupHostService; StatusMsg: "Configuring GhostDesk background host service..."; Flags: runhidden waituntilterminated
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#MyAppName}}"; Flags: nowait postinstall runasoriginaluser skipifsilent
Filename: "{app}\{#MyAppExeName}"; Flags: nowait runasoriginaluser skipifnotsilent; Check: HasRelaunchSwitch

[Code]
const
  SC_MANAGER_CONNECT = $0001;
  SERVICE_QUERY_STATUS = $0004;
  SERVICE_START = $0010;
  SERVICE_STOP = $0020;
  SERVICE_CONTROL_STOP = $00000001;
  SERVICE_STOPPED = $00000001;
  SERVICE_START_PENDING = $00000002;
  SERVICE_STOP_PENDING = $00000003;
  SERVICE_RUNNING = $00000004;
  ERROR_SERVICE_ALREADY_RUNNING = 1056;
  ERROR_SERVICE_CANNOT_ACCEPT_CTRL = 1061;
  ERROR_SERVICE_NOT_ACTIVE = 1062;

type
  TServiceStatus = record
    dwServiceType: DWORD;
    dwCurrentState: DWORD;
    dwControlsAccepted: DWORD;
    dwWin32ExitCode: DWORD;
    dwServiceSpecificExitCode: DWORD;
    dwCheckPoint: DWORD;
    dwWaitHint: DWORD;
  end;

var
  WasHostServiceRunning: Boolean;
  HadMachineInstallBefore: Boolean;
  SkipHostBinaryInstall: Boolean;

function OpenSCManager(lpMachineName, lpDatabaseName: Longint; dwDesiredAccess: DWORD): THandle;
  external 'OpenSCManagerW@advapi32.dll stdcall';
function OpenService(hSCManager: THandle; lpServiceName: String; dwDesiredAccess: DWORD): THandle;
  external 'OpenServiceW@advapi32.dll stdcall';
function QueryServiceStatus(hService: THandle; var lpServiceStatus: TServiceStatus): Boolean;
  external 'QueryServiceStatus@advapi32.dll stdcall';
function ControlService(hService: THandle; dwControl: DWORD; var lpServiceStatus: TServiceStatus): Boolean;
  external 'ControlService@advapi32.dll stdcall';
function CloseServiceHandle(hSCObject: THandle): Boolean;
  external 'CloseServiceHandle@advapi32.dll stdcall';

function HasCommandLineSwitch(const SwitchName: String): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
  begin
    if CompareText(ParamStr(I), SwitchName) = 0 then
    begin
      Result := True;
      Exit;
    end;
  end;
end;

function HasRelaunchSwitch(): Boolean;
begin
  Result := HasCommandLineSwitch('/RELAUNCH');
end;

function ShouldSkipDriverSetup(): Boolean;
begin
  Result := HasCommandLineSwitch('/SKIPDRIVERSETUP');
end;

function ShouldSkipHostService(): Boolean;
begin
  Result := HasCommandLineSwitch('/SKIPHOSTSERVICE');
end;

function ShouldSetupHostService(): Boolean;
begin
  Result := (not ShouldSkipHostService()) and ((not HadMachineInstallBefore) or WasHostServiceRunning);
end;

function HasSteamAudioDriverInf(): Boolean;
var
  CommonFilesX86: String;
  CommonFiles: String;
begin
  CommonFilesX86 := GetEnv('CommonProgramFiles(x86)');
  if (CommonFilesX86 <> '') and
     FileExists(AddBackslash(CommonFilesX86) + 'Steam\drivers\Windows10\x64\SteamStreamingMicrophone.inf') then
  begin
    Result := True;
    Exit;
  end;

  CommonFiles := GetEnv('CommonProgramFiles');
  Result := (CommonFiles <> '') and
    FileExists(AddBackslash(CommonFiles) + 'Steam\drivers\Windows10\x64\SteamStreamingMicrophone.inf');
end;

#ifdef HasBundledVdd
function ShouldRunVddSetup(): Boolean;
var
  FindRec: TFindRec;
begin
  Result := False;
  if ShouldSkipDriverSetup() then
    Exit;

  if FindFirst(ExpandConstant('{app}\drivers\vdd\*.inf'), FindRec) then
  begin
    try
      Result := True;
    finally
      FindClose(FindRec);
    end;
  end;
end;
#endif

function ShouldRunSteamAudioSetup(): Boolean;
begin
  Result := (not ShouldSkipDriverSetup()) and HasSteamAudioDriverInf();
end;

function NormalizeDirForCompare(const RawDir: String): String;
begin
  Result := RemoveBackslashUnlessRoot(Trim(RemoveQuotes(RawDir)));
end;

function HostServiceExists(): Boolean;
var
  Scm: THandle;
  Svc: THandle;
begin
  Result := False;
  Scm := OpenSCManager(0, 0, SC_MANAGER_CONNECT);
  if Scm = 0 then
    Exit;
  try
    Svc := OpenService(Scm, '{#MyHostServiceName}', SERVICE_QUERY_STATUS);
    if Svc <> 0 then
    begin
      Result := True;
      CloseServiceHandle(Svc);
    end;
  finally
    CloseServiceHandle(Scm);
  end;
end;

procedure StopHostServiceIfRunning(var WasRunning: Boolean);
var
  Scm: THandle;
  Svc: THandle;
  Status: TServiceStatus;
  Attempt: Integer;
  LastErr: Longint;
  Stopped: Boolean;
begin
  WasRunning := False;
  Scm := OpenSCManager(0, 0, SC_MANAGER_CONNECT);
  if Scm = 0 then
    Exit;
  try
    Svc := OpenService(Scm, '{#MyHostServiceName}', SERVICE_QUERY_STATUS or SERVICE_STOP);
    if Svc = 0 then
      Exit;
    try
      if not QueryServiceStatus(Svc, Status) then
      begin
        Log(Format('Failed to query {#MyHostServiceName} status before stop (err=%d)', [DLLGetLastError]));
        Exit;
      end;

      if (Status.dwCurrentState = SERVICE_RUNNING) or
         (Status.dwCurrentState = SERVICE_START_PENDING) then
      begin
        WasRunning := True;
        Log('Stopping running {#MyHostServiceName} before install/uninstall...');
        if not ControlService(Svc, SERVICE_CONTROL_STOP, Status) then
        begin
          LastErr := DLLGetLastError;
          if LastErr = ERROR_SERVICE_NOT_ACTIVE then
          begin
            Log('{#MyHostServiceName} was already stopped when ControlService(STOP) was sent.');
            Exit;
          end
          else if LastErr = ERROR_SERVICE_CANNOT_ACCEPT_CTRL then
          begin
            Log('{#MyHostServiceName} cannot accept STOP control right now (pending transition); polling state...');
          end
          else
          begin
            Log(Format('ControlService(STOP) for {#MyHostServiceName} failed (err=%d); polling state...', [LastErr]));
          end;
        end;
      end
      else if Status.dwCurrentState = SERVICE_STOP_PENDING then
      begin
        Log('{#MyHostServiceName} is already STOP_PENDING; waiting for it to reach SERVICE_STOPPED...');
      end
      else
      begin
        Exit;
      end;

      Stopped := False;
      for Attempt := 0 to 59 do
      begin
        if not QueryServiceStatus(Svc, Status) then
        begin
          Log(Format('QueryServiceStatus failed while waiting for {#MyHostServiceName} to stop (err=%d)', [DLLGetLastError]));
          Break;
        end;
        if Status.dwCurrentState = SERVICE_STOPPED then
        begin
          Stopped := True;
          Break;
        end;
        Sleep(250);
      end;

      if Stopped then
        Log('Confirmed {#MyHostServiceName} reached SERVICE_STOPPED.')
      else
        Log(Format('Timed out waiting 15s for {#MyHostServiceName} to stop (last state=%d); stale fallback may apply.', [Status.dwCurrentState]));
    finally
      CloseServiceHandle(Svc);
    end;
  finally
    CloseServiceHandle(Scm);
  end;
end;

function ShouldInstallHostBinary(): Boolean;
begin
  Result := not SkipHostBinaryInstall;
end;

function PrepareHostBinaryForInstall(): Boolean;
var
  TargetPath: String;
  StaleDir: String;
  Stamp: String;
  StalePath: String;
  Attempt: Integer;
begin
  Result := True;
  TargetPath := ExpandConstant('{app}\{#MyHostExeName}');
  if not FileExists(TargetPath) then
    Exit;
  if DeleteFile(TargetPath) then
    Exit;

  StaleDir := ExpandConstant('{app}\.stale');
  ForceDirectories(StaleDir);
  Stamp := GetDateTimeString('yyyymmddhhnnss', #0, #0);
  for Attempt := 0 to 15 do
  begin
    StalePath := StaleDir + '\ghostdesk-host-' + Stamp + '-' + IntToStr(Attempt) + '.exe.old';
    if not FileExists(StalePath) then
      Break;
  end;

  if RenameFile(TargetPath, StalePath) then
    Exit;

  Log('ghostdesk-host.exe is locked and cannot be stashed; preserving running host binary while upgrading GhostDesk.exe');
  Result := False;
end;

function IsSafeDedicatedLegacyDir(const DirPath, DefaultLegacyDir: String): Boolean;
var
  DriveRoot: String;
  LeafName: String;
begin
  Result := False;
  if (DirPath = '') or (Length(DirPath) <= 3) then
    Exit;
  DriveRoot := RemoveBackslashUnlessRoot(ExtractFileDrive(DirPath) + '\');
  if CompareText(DirPath, DriveRoot) = 0 then
    Exit;

  LeafName := ExtractFileName(DirPath);
  if (CompareText(DirPath, DefaultLegacyDir) = 0) or (CompareText(LeafName, 'GhostDesk') = 0) then
    Result := True;
end;

function HasRemainingLegacyBinaries(const DirPath, CurrentAppDir: String): Boolean;
begin
  Result := False;
  if (DirPath = '') or (CompareText(DirPath, CurrentAppDir) = 0) or (not DirExists(DirPath)) then
    Exit;
  Result := FileExists(DirPath + '\{#MyAppExeName}') or FileExists(DirPath + '\{#MyHostExeName}');
end;

function CleanupKnownLegacyFilesInDir(const DirPath: String): Boolean;
var
  StaleDir: String;
  AppExePath: String;
  HostExePath: String;
begin
  Result := True;
  AppExePath := DirPath + '\{#MyAppExeName}';
  HostExePath := DirPath + '\{#MyHostExeName}';

  if FileExists(AppExePath) and (not DeleteFile(AppExePath)) then
  begin
    Log('Failed to delete legacy binary (file may be locked): ' + AppExePath);
    Result := False;
  end;
  if FileExists(HostExePath) and (not DeleteFile(HostExePath)) then
  begin
    Log('Failed to delete legacy host binary (file may be locked): ' + HostExePath);
    Result := False;
  end;

  DeleteFile(DirPath + '\{#MyAppExeName}.old');
  DeleteFile(DirPath + '\{#MyHostExeName}.old');
  DeleteFile(DirPath + '\LICENSE.txt');
  DeleteFile(DirPath + '\README.md');
  DeleteFile(DirPath + '\unins000.exe');
  DeleteFile(DirPath + '\unins000.dat');
  StaleDir := DirPath + '\.stale';
  if DirExists(StaleDir) then
    DelTree(StaleDir, True, True, True);
  RemoveDir(DirPath);
end;

procedure CleanupLegacyPerUserInstall();
var
  LegacyUninstallKey: String;
  CurrentAppDir: String;
  LegacyInstallDir: String;
  DefaultLegacyDir: String;
  UninsStr: String;
  UninsExe: String;
  UninsDir: String;
  RunVal: String;
  LegacyMenuDir: String;
  ResultCode: Integer;
  ExecOk: Boolean;
  FoundLegacy: Boolean;
  LegacyUninstOk: Boolean;
  LegacyFilesClean: Boolean;
  LegacyBinariesRemain: Boolean;
  LegacyUninsRemains: Boolean;
  LegacyCleanupFailed: Boolean;
  MatchesLegacyRun: Boolean;
begin
  LegacyUninstallKey := 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{#MyAppIdRaw}_is1';
  CurrentAppDir := NormalizeDirForCompare(ExpandConstant('{app}'));
  DefaultLegacyDir := NormalizeDirForCompare(ExpandConstant('{localappdata}\Programs\GhostDesk'));
  LegacyInstallDir := '';
  UninsExe := '';
  FoundLegacy := False;
  LegacyCleanupFailed := False;

  if RegKeyExists(HKEY_CURRENT_USER, LegacyUninstallKey) then
  begin
    FoundLegacy := True;
    LegacyUninstOk := True;
    LegacyFilesClean := True;

    if RegQueryStringValue(HKEY_CURRENT_USER, LegacyUninstallKey, 'InstallLocation', LegacyInstallDir) then
      LegacyInstallDir := NormalizeDirForCompare(LegacyInstallDir);

    if RegQueryStringValue(HKEY_CURRENT_USER, LegacyUninstallKey, 'UninstallString', UninsStr) then
    begin
      UninsExe := Trim(RemoveQuotes(UninsStr));
      UninsDir := NormalizeDirForCompare(ExtractFileDir(UninsExe));
      if (UninsExe <> '') and FileExists(UninsExe) and (CompareText(UninsDir, CurrentAppDir) <> 0) then
      begin
        Log('Running legacy per-user uninstaller for smooth migration: ' + UninsExe);
        ResultCode := -1;
        ExecOk := Exec(UninsExe, '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
        if not ExecOk then
        begin
          LegacyUninstOk := False;
          Log('Failed to launch legacy per-user uninstaller: ' + UninsExe);
        end
        else if ResultCode <> 0 then
        begin
          LegacyUninstOk := False;
          Log(Format('Legacy per-user uninstaller exited with non-zero code %d (legacy process/files may still be locked): %s', [ResultCode, UninsExe]));
        end
        else
        begin
          Log('Legacy per-user uninstaller completed with exit code 0.');
        end;
      end;
    end;

    if (LegacyInstallDir <> '') and
       (CompareText(LegacyInstallDir, CurrentAppDir) <> 0) and
       DirExists(LegacyInstallDir) then
    begin
      if LegacyUninstOk then
      begin
        if IsSafeDedicatedLegacyDir(LegacyInstallDir, DefaultLegacyDir) then
        begin
          Log('Removing leftover dedicated legacy per-user install directory: ' + LegacyInstallDir);
          if (not DelTree(LegacyInstallDir, True, True, True)) or
             HasRemainingLegacyBinaries(LegacyInstallDir, CurrentAppDir) then
          begin
            LegacyFilesClean := False;
            Log('Failed to cleanly remove dedicated legacy per-user install directory (files may be locked): ' + LegacyInstallDir);
          end;
        end
        else
        begin
          Log('Cleaning known GhostDesk files in non-dedicated legacy directory: ' + LegacyInstallDir);
          if (not CleanupKnownLegacyFilesInDir(LegacyInstallDir)) or
             HasRemainingLegacyBinaries(LegacyInstallDir, CurrentAppDir) then
          begin
            LegacyFilesClean := False;
            Log('Legacy binaries still remain in non-dedicated legacy directory: ' + LegacyInstallDir);
          end;
        end;
      end
      else
      begin
        if HasRemainingLegacyBinaries(LegacyInstallDir, CurrentAppDir) then
        begin
          LegacyFilesClean := False;
          Log('Skipping forced DelTree on legacy directory because legacy uninstaller failed and binaries still exist: ' + LegacyInstallDir);
        end;
      end;
    end;

    LegacyBinariesRemain := HasRemainingLegacyBinaries(LegacyInstallDir, CurrentAppDir);
    LegacyUninsRemains := (UninsExe <> '') and
      (CompareText(NormalizeDirForCompare(ExtractFileDir(UninsExe)), CurrentAppDir) <> 0) and
      FileExists(UninsExe);

    if LegacyUninstOk and LegacyFilesClean and (not LegacyBinariesRemain) and (not LegacyUninsRemains) then
    begin
      Log('Removing migrated HKCU legacy uninstall registry key.');
      RegDeleteKeyIncludingSubkeys(HKEY_CURRENT_USER, LegacyUninstallKey);
    end
    else if (not LegacyBinariesRemain) and (not LegacyUninsRemains) then
    begin
      Log('Legacy binaries and uninstaller are already absent; removing stale HKCU legacy uninstall registry key.');
      RegDeleteKeyIncludingSubkeys(HKEY_CURRENT_USER, LegacyUninstallKey);
    end
    else
    begin
      LegacyCleanupFailed := True;
      Log('Preserving HKCU legacy uninstall registry key because legacy binaries or uninstaller could not be cleanly removed.');
    end;
  end;

  if (DefaultLegacyDir <> '') and
     (CompareText(DefaultLegacyDir, CurrentAppDir) <> 0) and
     IsSafeDedicatedLegacyDir(DefaultLegacyDir, DefaultLegacyDir) and
     DirExists(DefaultLegacyDir) and
     (FileExists(DefaultLegacyDir + '\{#MyAppExeName}') or
      FileExists(DefaultLegacyDir + '\{#MyHostExeName}') or
      FileExists(DefaultLegacyDir + '\unins000.exe')) then
  begin
    FoundLegacy := True;
    if LegacyCleanupFailed and (CompareText(DefaultLegacyDir, LegacyInstallDir) = 0) then
    begin
      Log('Skipping duplicate cleanup of default legacy directory after earlier uninstall failure: ' + DefaultLegacyDir);
    end
    else
    begin
      Log('Removing default legacy per-user directory: ' + DefaultLegacyDir);
      if (not DelTree(DefaultLegacyDir, True, True, True)) or
         HasRemainingLegacyBinaries(DefaultLegacyDir, CurrentAppDir) then
      begin
        LegacyCleanupFailed := True;
        Log('Failed to cleanly remove default legacy per-user directory (files may be locked): ' + DefaultLegacyDir);
      end;
    end;
  end;

  if LegacyCleanupFailed then
  begin
    Log('Legacy per-user cleanup was incomplete; skipping removal of legacy Run entry and Start Menu shortcuts to avoid orphaned installs.');
    Exit;
  end;

  if RegQueryStringValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', 'GhostDesk', RunVal) then
  begin
    if (CurrentAppDir = '') or (Pos(Uppercase(CurrentAppDir), Uppercase(RunVal)) = 0) then
    begin
      MatchesLegacyRun := FoundLegacy or
        ((DefaultLegacyDir <> '') and (Pos(Uppercase(DefaultLegacyDir), Uppercase(RunVal)) > 0)) or
        ((LegacyInstallDir <> '') and (Pos(Uppercase(LegacyInstallDir), Uppercase(RunVal)) > 0));
      if MatchesLegacyRun then
      begin
        Log('Cleaning legacy HKCU Run\GhostDesk autostart entry');
        RegDeleteValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', 'GhostDesk');
      end;
    end;
  end;

  if FoundLegacy then
  begin
    LegacyMenuDir := ExpandConstant('{userprograms}\GhostDesk');
    if DirExists(LegacyMenuDir) then
      DelTree(LegacyMenuDir, True, True, True);
  end;
end;

procedure EnsureInboundFirewallRule(const RuleName, ProgramPath, Protocol: String);
var
  NetshExe: String;
  ResultCode: Integer;
begin
  NetshExe := ExpandConstant('{sys}\netsh.exe');
  if not FileExists(NetshExe) then
  begin
    Log('netsh.exe not found; skipping firewall rule: ' + RuleName);
    Exit;
  end;

  ResultCode := 0;
  Exec(NetshExe, Format('advfirewall firewall delete rule name="%s"', [RuleName]), '', SW_HIDE, ewWaitUntilTerminated, ResultCode);

  ResultCode := -1;
  if (not Exec(
        NetshExe,
        Format(
          { Inno Setup reads a line that starts with a bracket as a new section, even in code. }
          'advfirewall firewall add rule name="%s" dir=in action=allow program="%s" protocol=%s ' +
          'profile=private,domain enable=yes', [RuleName, ProgramPath, Protocol]
        ),
        '',
        SW_HIDE,
        ewWaitUntilTerminated,
        ResultCode
      )) or (ResultCode <> 0) then
  begin
    Log(Format('Failed to add Windows Firewall rule "%s" (exitCode=%d)', [RuleName, ResultCode]));
  end;
end;

procedure RemoveInboundFirewallRule(const RuleName: String);
var
  NetshExe: String;
  ResultCode: Integer;
begin
  NetshExe := ExpandConstant('{sys}\netsh.exe');
  if not FileExists(NetshExe) then
    Exit;

  ResultCode := 0;
  Exec(NetshExe, Format('advfirewall firewall delete rule name="%s"', [RuleName]), '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

procedure EnsureAppFirewallRules();
var
  AppExe: String;
  HostExe: String;
begin
  AppExe := ExpandConstant('{app}\{#MyAppExeName}');
  HostExe := ExpandConstant('{app}\{#MyHostExeName}');

  if FileExists(AppExe) then
  begin
    EnsureInboundFirewallRule('GhostDesk Desktop (TCP-In)', AppExe, 'TCP');
    EnsureInboundFirewallRule('GhostDesk Desktop (UDP-In)', AppExe, 'UDP');
  end;
  if FileExists(HostExe) then
  begin
    EnsureInboundFirewallRule('GhostDesk Host Service (TCP-In)', HostExe, 'TCP');
    EnsureInboundFirewallRule('GhostDesk Host Service (UDP-In)', HostExe, 'UDP');
  end;
end;

procedure RemoveAppFirewallRules();
begin
  RemoveInboundFirewallRule('GhostDesk Desktop (TCP-In)');
  RemoveInboundFirewallRule('GhostDesk Desktop (UDP-In)');
  RemoveInboundFirewallRule('GhostDesk Host Service (TCP-In)');
  RemoveInboundFirewallRule('GhostDesk Host Service (UDP-In)');
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssInstall then
  begin
    HadMachineInstallBefore := RegKeyExists(HKEY_LOCAL_MACHINE, 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{#MyAppIdRaw}_is1');
    if not ShouldSkipHostService() then
      StopHostServiceIfRunning(WasHostServiceRunning)
    else
      WasHostServiceRunning := False;
    CleanupLegacyPerUserInstall();
    SkipHostBinaryInstall := not PrepareHostBinaryForInstall();
  end
  else if CurStep = ssPostInstall then
  begin
    if not ShouldSkipHostService() then
      EnsureAppFirewallRules();
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DummyWasRunning: Boolean;
  HostExe: String;
  ResultCode: Integer;
begin
  if CurUninstallStep = usUninstall then
  begin
    if not ShouldSkipHostService() then
      StopHostServiceIfRunning(DummyWasRunning);

    HostExe := ExpandConstant('{app}\{#MyHostExeName}');
    if (not ShouldSkipDriverSetup()) and FileExists(HostExe) then
    begin
      Log('Invoking ghostdesk-host.exe --uninstall-vdd to clean managed virtual display driver...');
      ResultCode := -1;
      if (not Exec(HostExe, '--uninstall-vdd', '', SW_HIDE, ewWaitUntilTerminated, ResultCode)) or
         (ResultCode <> 0) then
      begin
        Log(Format('ghostdesk-host.exe --uninstall-vdd failed or returned non-zero (exitCode=%d)', [ResultCode]));
      end;
    end;

    if (not ShouldSkipHostService()) and FileExists(HostExe) and HostServiceExists() then
    begin
      Log('Invoking ghostdesk-host.exe --uninstall-service to remove {#MyHostServiceName} from SCM...');
      ResultCode := -1;
      if (not Exec(HostExe, '--uninstall-service', '', SW_HIDE, ewWaitUntilTerminated, ResultCode)) or
         (ResultCode <> 0) then
      begin
        Log(Format('ghostdesk-host.exe --uninstall-service failed or returned non-zero (exitCode=%d)', [ResultCode]));
      end;
    end;

    if not ShouldSkipHostService() then
      RemoveAppFirewallRules();

    RegDeleteValue(HKEY_CURRENT_USER, 'Software\Microsoft\Windows\CurrentVersion\Run', 'GhostDesk');
    RegDeleteValue(HKEY_LOCAL_MACHINE, 'Software\Microsoft\Windows\CurrentVersion\Run', 'GhostDesk');
  end;
end;
