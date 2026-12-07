; The Windows installer for native Splice (Inno Setup 6.7). Built by .github/workflows/native-release.yml:
;
;   iscc /DAppVersion=0.1.0 /DStage=C:\path\to\staged\tree /DOutDir=C:\out splice.iss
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

#define AppName "Splice"
#define ProgId "Splice.Project"

[Setup]
; Never change: Windows identifies the installed product (and its upgrades) by it.
AppId={{6C1E3F0A-5B2D-4C7E-9A41-2F8D3B6E7C15}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=Splice project
AppPublisherURL=https://github.com/awtprod/splice-video-editor
AppSupportURL=https://github.com/awtprod/splice-video-editor/issues
VersionInfoVersion={#AppVersion}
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
UninstallDisplayIcon={app}\splice-app.exe
UninstallDisplayName={#AppName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ChangesAssociations=yes
; A running Splice holds its DLLs open: ask to close it (Restart Manager) before replacing them.
CloseApplications=yes
RestartApplications=no
; No licence page: Splice's own licence is not chosen yet (licenses\SPLICE-LICENSE.txt is a
; placeholder). Add LicenseFile= here when it is.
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
; source). Files left from an older version that this one no longer has are removed in
; [InstallDelete] when known; the uninstaller removes only these.
Source: "{#Stage}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[InstallDelete]
; An upgrade replaces the FFmpeg DLLs: remove any older major versions first so only one set
; sits beside the programs.
Type: files; Name: "{app}\avcodec-*.dll"
Type: files; Name: "{app}\avformat-*.dll"
Type: files; Name: "{app}\avutil-*.dll"
Type: files; Name: "{app}\swresample-*.dll"
Type: files; Name: "{app}\swscale-*.dll"
Type: filesandordirs; Name: "{app}\licenses"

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
