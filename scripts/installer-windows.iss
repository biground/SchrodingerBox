#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef RepoRoot
  #define RepoRoot AddBackslash(SourcePath) + ".."
#endif
#ifndef SourceDir
  #define SourceDir RepoRoot + "\target\release"
#endif
#ifndef OutputDir
  #define OutputDir RepoRoot + "\dist"
#endif
#ifndef OutputBaseFilename
  #define OutputBaseFilename "p4d-windows-x64-" + AppVersion + "-setup"
#endif

; Keep the tag for display, but use four unsigned 16-bit fields for Windows.
#define CoreVersion (LowerCase(Copy(AppVersion, 1, 1)) == "v" ? Copy(AppVersion, 2) : AppVersion)
#define Parts Copy(CoreVersion, 1, Min(Pos("-", CoreVersion + "-"), Pos("+", CoreVersion + "+")) - 1) + ".0.0.0.0"
#define NextPart(str *S) Str(Min(65535, Max(0, Int(DeleteToFirstPeriod(S), 0))))
#define NumericVersion NextPart(Parts) + "." + NextPart(Parts) + "." + NextPart(Parts) + "." + NextPart(Parts)

[Setup]
; Preserve AppId so existing SchrodingerBox installs upgrade in place cleanly (WO-155).
AppId={{8F6C2E4A-3B7D-4C19-9A5E-2D4B8E7F6A10}}
AppName=Pocket4D
AppVerName=Pocket4D {#AppVersion}
AppVersion={#NumericVersion}
VersionInfoVersion={#NumericVersion}
AppPublisher=Pocket4D
DefaultDirName={autopf}\Pocket4D
DefaultGroupName=Pocket4D
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
SetupIconFile={#RepoRoot}\crates\app\assets\p4d.ico
UninstallDisplayIcon={app}\p4d.exe
UninstallDisplayName=Pocket4D (p4d)
CloseApplications=yes
RestartApplications=yes
DisableProgramGroupPage=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[InstallDelete]
Type: files; Name: "{app}\workbench.exe"
Type: files; Name: "{app}\workbench-cli.exe"
Type: files; Name: "{app}\workbench-relay.exe"
Type: files; Name: "{app}\sb.exe"
Type: files; Name: "{app}\sb-cli.exe"
Type: files; Name: "{app}\sb-relay.exe"
Type: files; Name: "{app}\assets\sb-icon.svg"
Type: files; Name: "{app}\assets\sb-icon-512.png"

[Files]
Source: "{#SourceDir}\p4d.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\p4d-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\p4d-relay.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\assets\*"; DestDir: "{app}\assets"; Flags: ignoreversion recursesubdirs createallsubdirs skipifsourcedoesntexist

[Icons]
Name: "{autoprograms}\Pocket4D"; Filename: "{app}\p4d.exe"
Name: "{autodesktop}\Pocket4D"; Filename: "{app}\p4d.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\p4d.exe"; Description: "{cm:LaunchProgram,Pocket4D}"; Flags: nowait postinstall skipifsilent
; The updater exits before files are replaced, so Restart Manager has no running app to relaunch.
Filename: "{app}\p4d.exe"; Flags: nowait runasoriginaluser skipifnotsilent
