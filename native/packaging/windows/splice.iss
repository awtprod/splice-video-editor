; The Windows installer for native Splice (Inno Setup 6.7). Built by .github/workflows/native-release.yml:
;
;   iscc /DAppVersion=0.2.0-alpha.1 /DStage=C:\path\to\staged\tree /DOutDir=C:\out splice.iss
;
; Stage is packaging/stage.py's Windows tree: the programs, FFmpeg's LGPL DLLs beside them (a
; person can replace them, as the licence requires), splice.ico and licenses\.
;
; Per-user by default (no administrator rights: %LOCALAPPDATA%\Programs\Splice, HKCU); the
; first page offers "Install for all users" (Program Files, HKLM), and /ALLUSERS or
; /CURRENTUSER choose on the command line. The AppId never changes: a newer version installs
; over the older one in place, and Add/Remove Programs lists one Splice. The uninstaller removes
; only what was installed; settings and crash-recovery files (%APPDATA%\Splice) and projects
; stay.
;
; Nothing here deletes by name or wildcard, and Splice installs only into a new or empty folder
; or over itself (CheckDir below), so everything under {app} is the installer's. An upgrade
; first runs the installed version's own uninstaller (RemoveInstalledVersion below), which
; removes exactly the files that version installed (its uninstall log): files a newer version
; no longer has (an older FFmpeg DLL) do not linger, and nothing else is touched. It runs only
; once Splice is closed: after Setup's close-applications prompt, and never while any of its
; programs or DLLs is in use, so cancelling at any point leaves the installed version working.
;
; Signing: when /DSign is given, the installer and its uninstaller are signed with the sign tool
; named "splicesign" (iscc /Ssplicesign=...); the workflow defines it only when the signing
; secrets are present.

#ifndef AppVersion
  #error Pass /DAppVersion=<workspace version>
#endif
#ifndef Stage
  #error Pass /DStage=<staged tree>
#endif
#ifndef OutDir
  #define OutDir "."
#endif

; Windows version resources take numbers only: 0.2.0-alpha.1 is 0.2.0 there (the full version is
; in AppVersion, the file name and Add/Remove Programs).
#if Pos("-", AppVersion) > 0
  #define NumericVersion Copy(AppVersion, 1, Pos("-", AppVersion) - 1)
#else
  #define NumericVersion AppVersion
#endif

#define AppName "Splice"
; Never change: Windows identifies the installed product (and its upgrades) by it.
#define AppGuid "6C1E3F0A-5B2D-4C7E-9A41-2F8D3B6E7C15"
#define ProgId "Splice.Project"

[Setup]
; AppGuid in braces (the Code section names the same uninstall key).
AppId={{6C1E3F0A-5B2D-4C7E-9A41-2F8D3B6E7C15}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=Splice project
AppPublisherURL=https://github.com/awtprod/splice-video-editor
AppSupportURL=https://github.com/awtprod/splice-video-editor/issues
VersionInfoVersion={#NumericVersion}
VersionInfoProductName={#AppName}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
; Per-user unless the person (dialog) or the command line (/ALLUSERS) asks for all users.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog commandline
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputDir={#OutDir}
OutputBaseFilename=Splice-{#AppVersion}-windows-x64-setup
SetupIconFile={#Stage}\splice.ico
; (splice-app.exe has no icon of its own; splice.ico is installed by [Files].)
UninstallDisplayIcon={app}\splice.ico
UninstallDisplayName={#AppName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ChangesAssociations=yes
; A running Splice holds its DLLs open: ask to close it (Restart Manager) before replacing them.
CloseApplications=yes
RestartApplications=no
; No licence page: the Apache License needs no acceptance; its text is licenses\SPLICE-LICENSE.txt.
#ifdef Sign
SignTool=splicesign
SignedUninstaller=yes
#endif

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "associate"; Description: "Open .splice projects with Splice"; GroupDescription: "File types:"

[Files]
; Everything in the staged tree: programs, FFmpeg DLLs, icon, README, licences (with FFmpeg's
; source). The uninstaller removes exactly these (and their folders only when left empty).
Source: "{#Stage}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\splice-app.exe"; IconFilename: "{app}\splice.ico"; Comment: "Splice video editor"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\splice-app.exe"; IconFilename: "{app}\splice.ico"; Tasks: desktopicon

[Registry]
; .splice -> Splice.Project, in HKCU for a per-user install and HKLM for all users (HKA).
Root: HKA; Subkey: "Software\Classes\.splice"; ValueType: string; ValueName: ""; ValueData: "{#ProgId}"; Flags: uninsdeletevalue; Tasks: associate
Root: HKA; Subkey: "Software\Classes\.splice"; ValueType: string; ValueName: "Content Type"; ValueData: "application/x-splice-project"; Flags: uninsdeletevalue; Tasks: associate
Root: HKA; Subkey: "Software\Classes\.splice\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue; Tasks: associate
Root: HKA; Subkey: "Software\Classes\{#ProgId}"; ValueType: string; ValueName: ""; ValueData: "Splice project"; Flags: uninsdeletekey; Tasks: associate
Root: HKA; Subkey: "Software\Classes\{#ProgId}\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\splice.ico,0"; Tasks: associate
Root: HKA; Subkey: "Software\Classes\{#ProgId}\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\splice-app.exe"" ""%1"""; Tasks: associate
Root: HKA; Subkey: "Software\Classes\Applications\splice-app.exe\SupportedTypes"; ValueType: string; ValueName: ".splice"; ValueData: ""; Flags: uninsdeletekey

[Run]
Filename: "{app}\splice-app.exe"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

[Code]
#if AppGuid != "6C1E3F0A-5B2D-4C7E-9A41-2F8D3B6E7C15"
  #error UninstallKey below must name AppId's uninstall key
#endif
const
  // AppId's uninstall key, written out: Inno names it after AppId ({GUID}) plus _is1.
  UninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{6C1E3F0A-5B2D-4C7E-9A41-2F8D3B6E7C15}_is1';

function NormalDir(Dir: String): String;
begin
  Result := Lowercase(RemoveBackslashUnlessRoot(Trim(RemoveQuotes(Dir))));
end;

{ The folder of the Splice already installed in this install mode (HKCU per user, HKLM for
  all users), or '' when there is none: Inno's own "App Path", else InstallLocation, else the
  uninstaller's folder. }
function InstalledDir(): String;
var
  Value: String;
begin
  Result := '';
  if RegQueryStringValue(HKA, UninstallKey, 'Inno Setup: App Path', Value) and (Trim(Value) <> '') then
    Result := Value
  else if RegQueryStringValue(HKA, UninstallKey, 'InstallLocation', Value) and (Trim(Value) <> '') then
    Result := Value
  else if RegQueryStringValue(HKA, UninstallKey, 'UninstallString', Value) and (Trim(Value) <> '') then
    Result := ExtractFileDir(RemoveQuotes(Value));
  Log('Installed Splice: key ' + UninstallKey + ' -> "' + Result + '"');
end;

function IsEmptyDir(Dir: String): Boolean;
var
  F: TFindRec;
begin
  Result := True;
  if FindFirst(AddBackslash(Dir) + '*', F) then
  try
    repeat
      if (F.Name <> '.') and (F.Name <> '..') then
      begin
        Result := False;
        exit;
      end;
    until not FindNext(F);
  finally
    FindClose(F);
  end;
end;

{ Splice installs only into a new or empty folder, or over itself: then every file under the
  installation folder is the installer's, and installing or uninstalling never overwrites or
  deletes anything the person put there. }
function CheckDir(Dir: String): String;
var
  Installed: String;
begin
  Result := '';
  if not DirExists(Dir) then
    exit;
  Installed := InstalledDir();
  if (Installed <> '') and (NormalDir(Installed) = NormalDir(Dir)) then
  begin
    Log('Folder check: ' + Dir + ' is the installed Splice (an upgrade)');
    exit;
  end;
  Log('Folder check: ' + Dir + ' is not the installed Splice ("' + Installed + '")');
  if not IsEmptyDir(Dir) then
    Result := 'The folder ' + Dir + ' already has files in it. Choose a new or empty folder for Splice, ' +
      'so that installing and uninstalling never touch them.';
end;

function NextButtonClick(CurPageID: Integer): Boolean;
var
  Problem: String;
begin
  Result := True;
  if CurPageID = wpSelectDir then
  begin
    Problem := CheckDir(WizardDirValue());
    if Problem <> '' then
    begin
      { A silent install (/VERYSILENT, /DIR=) has nobody to answer a message box, and MsgBox is
        not suppressed by /SUPPRESSMSGBOXES: log, and let PrepareToInstall refuse (exit code 7). }
      if WizardSilent() then
        Log('Folder check refused (silent; setup stops in PrepareToInstall with exit code 7): ' + Problem)
      else
      begin
        MsgBox(Problem, mbError, MB_OK);
        Result := False;
      end;
    end;
  end;
end;

{ Programs and libraries in the installed folder that some process has open (a running
  Splice, its command-line tools, or anything that loaded its FFmpeg DLLs): a file in use cannot
  be opened for exclusive writing. }
function FilesInUse(Dir: String): String;
var
  F: TFindRec;
  Path, Ext: String;
  Stream: TFileStream;
begin
  Result := '';
  if (Dir = '') or not FindFirst(AddBackslash(Dir) + '*', F) then
    exit;
  try
    repeat
      Ext := Lowercase(ExtractFileExt(F.Name));
      if ((Ext = '.exe') or (Ext = '.dll')) and (Pos('unins', Lowercase(F.Name)) <> 1) then
      begin
        Path := AddBackslash(Dir) + F.Name;
        try
          Stream := TFileStream.Create(Path, fmOpenReadWrite or fmShareExclusive);
          Stream.Free;
        except
          if Result <> '' then
            Result := Result + ', ';
          Result := Result + F.Name;
        end;
      end;
    until not FindNext(F);
  finally
    FindClose(F);
  end;
end;

{ Checks the folder again (a silent install's /DIR= skips the page). Nothing is changed here:
  this runs before Setup's own check for running applications (CloseApplications), so the
  installed version is removed later, in CurStepChanged(ssInstall), after the person has closed
  Splice or cancelled. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := CheckDir(ExpandConstant('{app}'));
end;

{ Removes an installed Splice with its own uninstaller, which deletes exactly what it installed
  and keeps settings, recovery files and projects. Runs after the Preparing to Install page:
  Setup has already asked to close a running Splice (or closed it, when silent). If something
  still has its files open (the person chose not to close it, or /NOCLOSEAPPLICATIONS), ask to
  close it and retry; cancelling (the default when message boxes are suppressed) leaves the
  installed version exactly as it was. The uninstaller finishes from a copy in %TEMP% and
  deletes itself last, so wait for its entry and its files to go. }
function RemoveInstalledVersion(): Boolean;
var
  Uninstaller, UninstallLog, Busy: String;
  Code, Waited: Integer;
begin
  Result := True;
  if not RegQueryStringValue(HKA, UninstallKey, 'UninstallString', Uninstaller) then
    exit;
  Uninstaller := RemoveQuotes(Uninstaller);
  if not FileExists(Uninstaller) then
    exit;
  { Setup may have just closed Splice (Restart Manager): give it a moment to let go. }
  Busy := FilesInUse(InstalledDir());
  Waited := 0;
  while (Busy <> '') and (Waited < 20) do
  begin
    Sleep(500);
    Waited := Waited + 1;
    Busy := FilesInUse(InstalledDir());
  end;
  while Busy <> '' do
  begin
    Log('Splice is still running (in use: ' + Busy + ')');
    if SuppressibleMsgBox('Splice is still running (in use: ' + Busy + ').' + #13#10#13#10 +
      'Close Splice, then click Retry. Cancel stops Setup and leaves the installed version as it is.',
      mbError, MB_RETRYCANCEL, IDCANCEL) <> IDRETRY then
    begin
      Log('Cancelled with Splice running: the installed version is untouched');
      Result := False;
      exit;
    end;
    Busy := FilesInUse(InstalledDir());
  end;
  Log('Removing the installed version first: ' + Uninstaller);
  if not Exec(Uninstaller, '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART', '', SW_HIDE, ewWaitUntilTerminated, Code) then
  begin
    Log('The installed version of Splice could not be removed: ' + SysErrorMessage(Code));
    Result := False;
    exit;
  end;
  Waited := 0;
  while RegKeyExists(HKA, UninstallKey) and (Waited < 240) do
  begin
    Sleep(500);
    Waited := Waited + 1;
  end;
  { Its last step deletes the uninstaller itself (unins000.exe and .dat). Wait for that too:
    otherwise this install finds them, writes unins001 beside them, and the folder ends up
    with two uninstallers and is never left empty. }
  UninstallLog := ChangeFileExt(Uninstaller, '.dat');
  while (FileExists(Uninstaller) or FileExists(UninstallLog)) and (Waited < 480) do
  begin
    Sleep(500);
    Waited := Waited + 1;
  end;
  if RegKeyExists(HKA, UninstallKey) or FileExists(Uninstaller) or FileExists(UninstallLog) then
  begin
    Log('The installed version of Splice did not finish uninstalling');
    Result := False;
  end
  else
    Log('The installed version is removed, uninstaller included');
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  { Abort here stops Setup before anything is installed (an allowed place for it). }
  if (CurStep = ssInstall) and not RemoveInstalledVersion() then
    Abort;
end;
