; Iridium Windows Installer (Inno Setup 6)
; Auto-installs `ir.exe`, docs, examples, and the VS Code + Zed extensions.

#ifndef MyAppVersion
  #define MyAppVersion "0.4.0"
#endif
#ifndef RepoRoot
  #define RepoRoot "..\.."
#endif
#ifndef BinaryPath
  #define BinaryPath "..\..\target\x86_64-pc-windows-gnu\release\ir.exe"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif

[Setup]
AppId={{8E9B7F3A-2D4C-4B6A-9E1F-7A3C5D8E9012}
AppName=Iridium
AppVersion={#MyAppVersion}
AppPublisher=Iridium contributors
AppPublisherURL=https://iridium-lang.github.io
AppSupportURL=https://github.com/corecommit/iridium
DefaultDirName={localappdata}\Programs\Iridium
DefaultGroupName=Iridium
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
OutputDir={#OutputDir}
OutputBaseFilename=iridium-{#MyAppVersion}-x86_64-setup
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
LicenseFile={#RepoRoot}\LICENSE
ChangesEnvironment=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "addpath"; Description: "Add Iridium compiler (ir.exe) to PATH"; GroupDescription: "System Integration:"
Name: "vscodeext"; Description: "Auto-create VS Code extension (syntax highlighting & fuzzy autocomplete)"; GroupDescription: "Editor Extensions:"
Name: "zedext"; Description: "Auto-create Zed extension (syntax highlighting & fuzzy autocomplete)"; GroupDescription: "Editor Extensions:"

[Files]
; Compiler binary
Source: "{#BinaryPath}"; DestDir: "{app}\bin"; Flags: ignoreversion

; Docs and examples
Source: "{#RepoRoot}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoRoot}\README.md"; DestDir: "{app}\docs"; Flags: ignoreversion
Source: "{#RepoRoot}\docs\*.md"; DestDir: "{app}\docs"; Flags: ignoreversion
Source: "{#RepoRoot}\examples\*"; DestDir: "{app}\examples"; Flags: ignoreversion recursesubdirs createallsubdirs

; Bundled editor extensions
Source: "{#RepoRoot}\editors\vscode\*"; DestDir: "{app}\editors\vscode"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#RepoRoot}\editors\zed\*"; DestDir: "{app}\editors\zed"; Flags: ignoreversion recursesubdirs createallsubdirs

; Auto-create VS Code extension in %USERPROFILE%\.vscode\extensions
Source: "{#RepoRoot}\editors\vscode\*"; DestDir: "{%USERPROFILE}\.vscode\extensions\iridium-lang.iridium-{#MyAppVersion}"; Tasks: vscodeext; Flags: ignoreversion recursesubdirs createallsubdirs

; Auto-create Zed extension in %LOCALAPPDATA%\Zed\extensions\installed\iridium
Source: "{#RepoRoot}\editors\zed\*"; DestDir: "{localappdata}\Zed\extensions\installed\iridium"; Tasks: zedext; Flags: ignoreversion recursesubdirs createallsubdirs

[Registry]
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}\bin"; Tasks: addpath; Check: NeedsAddPath(ExpandConstant('{app}\bin'))

[UninstallDelete]
Type: filesandordirs; Name: "{%USERPROFILE}\.vscode\extensions\iridium-lang.iridium-{#MyAppVersion}"
Type: filesandordirs; Name: "{localappdata}\Zed\extensions\installed\iridium"

[Code]
function NeedsAddPath(Param: string): boolean;
var
  OrigPath: string;
begin
  if not RegQueryStringValue(HKEY_CURRENT_USER, 'Environment', 'Path', OrigPath) then
  begin
    Result := True;
    exit;
  end;
  Result := Pos(';' + Uppercase(Param) + ';', ';' + Uppercase(OrigPath) + ';') = 0;
end;
