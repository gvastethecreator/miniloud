; MINILOUD installer (Inno Setup 6). `cargo xtask release` compiles it after bundling; by hand:
;   ISCC.exe /DVersion=0.1.0 installer\miniloud.iss
; It reads the bundled files from target\bundled and writes target\release-assets\MINILOUD-Setup-x64.exe.
;
; Each format is a component, so people install only what they use:
; - VST3 and CLAP go to the standard shared folders every host scans.
; - VirtualDJ goes to <VirtualDJ home>\Plugins64\SoundEffect. The home is Documents\VirtualDJ unless the
;   person picks another folder on the VirtualDJ page; the component starts checked only when that folder exists.
; - The app and the command line go to Program Files\MINILOUD; the command line can be added to the PATH.

#ifndef Version
  #define Version "0.1.0"
#endif
#define Root ".."
#define Bundled Root + "\target\bundled"

[Setup]
AppId={{6F1B7C2E-5A43-4E8B-9C1D-3B2A7E9D0F14}
AppName=MINILOUD
AppVersion={#Version}
AppVerName=MINILOUD {#Version}
AppPublisher=GVASTE
AppPublisherURL=https://github.com/gvastethecreator
AppSupportURL=https://github.com/gvastethecreator/miniloud/issues
AppUpdatesURL=https://github.com/gvastethecreator/miniloud/releases
DefaultDirName={autopf}\MINILOUD
DefaultGroupName=MINILOUD
DisableProgramGroupPage=yes
LicenseFile={#Root}\LICENSE.md
OutputDir={#Root}\target\release-assets
OutputBaseFilename=MINILOUD-Setup-x64
SetupIconFile={#Root}\site\assets\icons\favicon.ico
UninstallDisplayIcon={app}\MINILOUD.exe
UninstallDisplayName=MINILOUD
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
; The VirtualDJ plugin and the PATH entry belong to the person who runs the installer.
UsedUserAreasWarning=no
ChangesEnvironment=yes
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes

[Types]
Name: "full"; Description: "Everything"
Name: "custom"; Description: "Choose"; Flags: iscustom

[Components]
Name: "vst3"; Description: "VST3 plugin"; Types: full custom
Name: "clap"; Description: "CLAP plugin"; Types: full custom
Name: "vdj"; Description: "VirtualDJ effect"; Types: full custom
Name: "app"; Description: "Windows app (live input and batch processing)"; Types: full custom
Name: "cli"; Description: "Command line tool (miniloud-cli) and its agent skill"; Types: full custom

[Tasks]
Name: "desktopicon"; Description: "Desktop shortcut for the app"; Components: app; Flags: unchecked
Name: "path"; Description: "Add miniloud-cli to the PATH"; Components: cli

[Files]
Source: "{#Bundled}\MiniLoud.vst3\*"; DestDir: "{commoncf64}\VST3\MiniLoud.vst3"; Components: vst3; Flags: ignoreversion recursesubdirs
Source: "{#Bundled}\MiniLoud.clap"; DestDir: "{commoncf64}\CLAP"; Components: clap; Flags: ignoreversion
Source: "{#Bundled}\miniloud_vdj.dll"; DestDir: "{code:VirtualDjPlugins}"; Components: vdj; Flags: ignoreversion
Source: "{#Bundled}\MINILOUD.exe"; DestDir: "{app}"; Components: app; Flags: ignoreversion
Source: "{#Bundled}\miniloud-cli.exe"; DestDir: "{app}"; Components: cli; Flags: ignoreversion
Source: "{#Bundled}\skills\miniloud\SKILL.md"; DestDir: "{app}\skills\miniloud"; Components: cli; Flags: ignoreversion
Source: "{#Root}\LICENSE.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Root}\NOTICE.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\MINILOUD"; Filename: "{app}\MINILOUD.exe"; Components: app
Name: "{autodesktop}\MINILOUD"; Filename: "{app}\MINILOUD.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\MINILOUD.exe"; Description: "Open MINILOUD"; Components: app; Flags: nowait postinstall skipifsilent unchecked

[Code]
const
  EnvKey = 'Environment';

var
  VirtualDjPage: TInputDirWizardPage;

function DefaultVirtualDjHome: String;
begin
  Result := ExpandConstant('{userdocs}\VirtualDJ');
end;

function VirtualDjPlugins(Param: String): String;
begin
  Result := AddBackslash(VirtualDjPage.Values[0]) + 'Plugins64\SoundEffect';
end;

procedure InitializeWizard;
begin
  VirtualDjPage := CreateInputDirPage(wpSelectComponents,
    'VirtualDJ folder', 'Where is your VirtualDJ folder?',
    'The effect goes in its Plugins64\SoundEffect folder. Change it if you moved the VirtualDJ folder.',
    False, '');
  VirtualDjPage.Add('VirtualDJ folder:');
  VirtualDjPage.Values[0] := DefaultVirtualDjHome;
  if not DirExists(DefaultVirtualDjHome) then
    WizardSelectComponents('!vdj');
end;

function ShouldSkipPage(PageID: Integer): Boolean;
begin
  Result := (PageID = VirtualDjPage.ID) and not WizardIsComponentSelected('vdj');
end;

{ PATH: add the install folder once, and take it out again on uninstall. }

function PathHas(Paths, Dir: String): Boolean;
begin
  Result := Pos(';' + Uppercase(Dir) + ';', ';' + Uppercase(Paths) + ';') > 0;
end;

procedure AddToPath(Dir: String);
var
  Paths: String;
begin
  if not RegQueryStringValue(HKCU, EnvKey, 'Path', Paths) then
    Paths := '';
  if PathHas(Paths, Dir) then
    Exit;
  if (Paths <> '') and (Copy(Paths, Length(Paths), 1) <> ';') then
    Paths := Paths + ';';
  RegWriteExpandStringValue(HKCU, EnvKey, 'Path', Paths + Dir);
end;

procedure RemoveFromPath(Dir: String);
var
  Paths: String;
  P: Integer;
begin
  if not RegQueryStringValue(HKCU, EnvKey, 'Path', Paths) then
    Exit;
  Paths := ';' + Paths + ';';
  P := Pos(';' + Uppercase(Dir) + ';', Uppercase(Paths));
  if P = 0 then
    Exit;
  Delete(Paths, P, Length(Dir) + 1);
  Paths := Copy(Paths, 2, Length(Paths) - 2);
  RegWriteExpandStringValue(HKCU, EnvKey, 'Path', Paths);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('path') then
    AddToPath(ExpandConstant('{app}'));
end;

{ The uninstaller removes every installed file, the VirtualDJ effect included, wherever it went. }
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    RemoveFromPath(ExpandConstant('{app}'));
end;
