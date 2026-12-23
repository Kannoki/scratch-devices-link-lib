#define AppName "Future Academy Link"
#define AppPublisher "Windify"
#define AppURL "https://stem.windify.edu.vn/"
#ifndef AppVersion
  #define AppVersion "2.1.24"
#endif
#ifndef OutputBaseFilename
  #define OutputBaseFilename "FutureAcademy-win-" + AppVersion + "-wizard-setup"
#endif

[Setup]
AppId={{A7B3C4D5-E6F7-4890-ABCD-123456789ABC}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}
AppUpdatesURL={#AppURL}
DefaultDirName={autopf64}\Future Academy Link
DefaultGroupName={#AppName}
OutputDir=..\dist
OutputBaseFilename={#OutputBaseFilename}
SetupIconFile=..\assets\FutureAcademy.ico
UninstallDisplayIcon={app}\FutureAcademy.exe
Compression=lzma2/ultra64
SolidCompression=yes
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
WizardStyle=modern
MinVersion=10.0

; Enable wizard pages
DisableWelcomePage=no
DisableDirPage=no
DisableProgramGroupPage=no
DisableReadyPage=no
DisableFinishedPage=no
ShowLanguageDialog=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
english.LaunchAfterInstall=Launch Future Academy Link after installation
english.CreateDesktopIcon=Create a &desktop shortcut
english.QuickLaunchIcon=Create a &Quick Launch shortcut

[Types]
Name: "full"; Description: "Full installation (recommended)"
Name: "custom"; Description: "Custom installation"; Flags: iscustom

[Components]
Name: "main"; Description: "Future Academy Link"; Types: full custom; Flags: fixed
Name: "tools"; Description: "Arduino build tools (required for hardware programming)"; Types: full; Flags: fixed
Name: "firmwares"; Description: "Device firmwares"; Types: full

[Dirs]
Name: "{app}"; Permissions: everyone-modify
Name: "{commonstartup}"; Permissions: users-modify

[UninstallDelete]
; The Arduino toolchain lives outside {app}, so remove it explicitly.
Type: filesandordirs; Name: "{code:GetToolsPath}"
Type: dirifempty; Name: "{code:GetToolsParentPath}"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "quicklaunchicon"; Description: "{cm:QuickLaunchIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked; OnlyBelowVersion: 6.1; Check: not IsAdminInstallMode
Name: "launchapp"; Description: "{cm:LaunchAfterInstall}"; GroupDescription: "Additional options:"; Flags: checkedonce

[Files]
; Main executable
Source: "..\dist\installer-payload\FutureAcademy.exe"; DestDir: "{app}"; Flags: ignoreversion; Components: main

; 7-Zip executable (used to extract the tools archive)
Source: "..\dist\installer-payload\7za.exe"; DestDir: "{app}"; Flags: ignoreversion; Components: main

; Tools archive (for post-install extraction). Optional: a checkout without
; the pre-built archive still produces a working wizard for the app itself.
Source: "..\dist\installer-payload\tools.7z"; DestDir: "{tmp}"; Flags: deleteafterinstall skipifsourcedoesntexist; Components: tools

; 7za.exe helper for tools extraction
Source: "..\dist\installer-payload\7za.exe"; DestDir: "{tmp}"; DestName: "7za.exe"; Flags: deleteafterinstall; Components: tools

; Firmwares (optional when the checkout has none)
Source: "..\dist\installer-payload\firmwares\*"; DestDir: "{app}\firmwares"; Flags: ignoreversion recursesubdirs createallsubdirs skipifsourcedoesntexist; Components: firmwares

[Icons]
; Start Menu shortcuts
Name: "{group}\{#AppName}"; Filename: "{app}\FutureAcademy.exe"; Comment: "Start Future Academy local hardware server"; Components: main
Name: "{group}\Uninstall {#AppName}"; Filename: "{uninstallexe}"; Components: main

; Desktop shortcut
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\FutureAcademy.exe"; Tasks: desktopicon; Components: main

; Quick Launch shortcut
Name: "{userappdata}\Microsoft\Internet Explorer\Quick Launch\{#AppName}"; Filename: "{app}\FutureAcademy.exe"; Tasks: quicklaunchicon; Components: main

[Registry]
; Installation path registry entries
Root: HKLM; Subkey: "Software\Windify\Future Academy"; ValueType: string; ValueName: "InstallPath"; ValueData: "{app}"; Flags: uninsdeletekey; Components: main
Root: HKLM; Subkey: "Software\Windify\Future Academy"; ValueType: string; ValueName: "Version"; ValueData: "{#AppVersion}"; Flags: uninsdeletekey; Components: main
Root: HKLM; Subkey: "Software\Windify\Future Academy"; ValueType: string; ValueName: "ToolsPath"; ValueData: "{code:GetToolsPath}"; Flags: uninsdeletevalue; Components: tools

; App paths for command-line access
Root: HKLM; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\FutureAcademy.exe"; ValueType: string; ValueData: "{app}\FutureAcademy.exe"; Flags: uninsdeletekey; Components: main
Root: HKLM; Subkey: "Software\Microsoft\Windows\CurrentVersion\App Paths\FutureAcademy.exe"; ValueType: string; ValueName: "Path"; ValueData: "{app}"; Components: main

[Run]
; Launch application after installation if selected
Filename: "{app}\FutureAcademy.exe"; Description: "{cm:LaunchAfterInstall}"; Tasks: launchapp; Flags: nowait postinstall skipifsilent

[Code]
var
  ToolsPage: TInputDirWizardPage;
  ToolsPath: String;

{ --------------------------------------------------------------------------
  Tools folder location.
  The Arduino toolchain is kept outside the application folder so it
  survives app upgrades.
  The default is C:\futureacademy\tools, which the shell also probes first.
  -------------------------------------------------------------------------- }

function GetToolsPath(Param: String): String;
begin
  { During uninstall the wizard never runs, so fall back to the registry
    value written at install time (then to the default) instead of an
    empty string, which must never reach [UninstallDelete]. }
  if ToolsPath = '' then
  begin
    if not RegQueryStringValue(HKLM, 'Software\Windify\Future Academy', 'ToolsPath', ToolsPath) or
       (ToolsPath = '') then
      ToolsPath := ExpandConstant('{sd}\futureacademy\tools');
  end;
  Result := ToolsPath;
end;

function GetToolsParentPath(Param: String): String;
begin
  Result := ExtractFileDir(ToolsPath);
end;

procedure InitializeToolsPage;
var
  Existing: String;
begin
  ToolsPath := ExpandConstant('{sd}\futureacademy\tools');
  { Keep an existing toolchain where it already is. }
  if RegQueryStringValue(HKLM, 'Software\Windify\Future Academy', 'ToolsPath', Existing) and
     (Existing <> '') then
    ToolsPath := Existing;

  ToolsPage := CreateInputDirPage(wpSelectComponents,
    'Tools Folder',
    'Where should the Arduino build tools be installed?',
    'The build tools (Arduino CLI, ESP32/AVR cores and libraries) are shared by all ' +
    'Future Academy versions, so they are installed outside the application folder.',
    False, '');
  ToolsPage.Add('');
  ToolsPage.Values[0] := ToolsPath;
end;

function NextButtonClickTools(CurPageID: Integer): Boolean;
begin
  Result := True;
  if (ToolsPage <> nil) and (CurPageID = ToolsPage.ID) then
  begin
    ToolsPath := ToolsPage.Values[0];
    if Trim(ToolsPath) = '' then
    begin
      MsgBox('Please choose a folder for the build tools.', mbError, MB_OK);
      Result := False;
    end;
  end;
end;
{ --------------------------------------------------------------------------
  VC++ Redistributable 2015-2022 x64 detection and silent installation.
  esptool.exe (PyInstaller binary) requires VCRUNTIME140.dll and the
  Universal CRT (api-ms-win-crt-*.dll / ucrtbase.dll).
  Both are shipped by the Microsoft Visual C++ 2015-2022 Redistributable.
  -------------------------------------------------------------------------- }

function IsVCRedist2022x64Installed: Boolean;
var
  Installed: Cardinal;
begin
  Result := False;
  { Primary key written by VC Redist 2015–2022 x64 }
  if RegQueryDWordValue(HKLM,
      'SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64',
      'Installed', Installed) and (Installed = 1) then
  begin
    Result := True;
    Exit;
  end;
  { WOW6432Node view (seen on some 64-bit Windows builds) }
  if RegQueryDWordValue(HKLM,
      'SOFTWARE\WOW6432Node\Microsoft\VisualStudio\14.0\VC\Runtimes\x64',
      'Installed', Installed) and (Installed = 1) then
    Result := True;
end;

function DownloadVCRedist(const DestFile: String): Boolean;
var
  PsCmd: String;
  ResultCode: Integer;
begin
  { Use PowerShell (available on all Windows 10+) to download.
    The aka.ms/vs/17/release/vc_redist.x64.exe URL is Microsoft's
    permanent redirect to the latest VC 2015-2022 x64 installer. }
  PsCmd := '-NoProfile -NonInteractive -Command ' +
    '"try { ' +
    '[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; ' +
    'Invoke-WebRequest -Uri ''https://aka.ms/vs/17/release/vc_redist.x64.exe'' ' +
    '-OutFile ''' + DestFile + ''' -UseBasicParsing -TimeoutSec 120; ' +
    'exit 0 } catch { exit 1 }"';
  Result := Exec('powershell.exe', PsCmd, '', SW_HIDE, ewWaitUntilTerminated, ResultCode)
            and (ResultCode = 0)
            and FileExists(DestFile);
end;

function EnsureVCRedist: Boolean;
var
  ResultCode: Integer;
  Installer: String;
begin
  if IsVCRedist2022x64Installed then
  begin
    Log('VC++ 2015-2022 x64 Redistributable already installed — skipping.');
    Result := True;
    Exit;
  end;

  Log('VC++ 2015-2022 x64 Redistributable not found — downloading and installing...');
  WizardForm.StatusLabel.Caption :=
    'Installing Visual C++ Runtime (required for hardware tools)...';

  Installer := ExpandConstant('{tmp}\vc_redist.x64.exe');

  if not DownloadVCRedist(Installer) then
  begin
    MsgBox(
      'Could not download the Visual C++ 2015-2022 Redistributable.' + #13#10 +
      'Please ensure you have an internet connection and try again,' + #13#10 +
      'or install it manually from:' + #13#10 +
      'https://aka.ms/vs/17/release/vc_redist.x64.exe',
      mbError, MB_OK);
    Result := False;
    Exit;
  end;

  if not Exec(Installer, '/install /quiet /norestart', '', SW_HIDE,
              ewWaitUntilTerminated, ResultCode) then
  begin
    MsgBox('Failed to launch the Visual C++ Redistributable installer.', mbError, MB_OK);
    Result := False;
    Exit;
  end;

  { Exit codes: 0=success, 1638=newer version exists (also OK), 3010=reboot needed (OK) }
  if (ResultCode = 0) or (ResultCode = 1638) or (ResultCode = 3010) then
  begin
    Log('VC++ 2015-2022 x64 installed successfully (exit code ' + IntToStr(ResultCode) + ').');
    Result := True;
  end
  else
  begin
    MsgBox(
      'Visual C++ Redistributable installer returned error code ' + IntToStr(ResultCode) + '.' + #13#10 +
      'Hardware upload (esptool) may not work correctly.' + #13#10 +
      'You can install it manually from: https://aka.ms/vs/17/release/vc_redist.x64.exe',
      mbError, MB_OK);
    { Non-fatal: allow installation to continue. }
    Result := True;
  end;
end;

// Check if tools need extraction
function ShouldExtractToolsInternal: Boolean;
var
  ToolsRoot: String;
  LibrariesRoot: String;
  RequiredLibs: TArrayOfString;
  I: Integer;
begin
  ToolsRoot := ToolsPath;
  LibrariesRoot := ToolsRoot + '\Arduino\libraries';
  Result := False;

  // First install or broken tools folder: always extract
  if not FileExists(ToolsRoot + '\Arduino\arduino-cli.exe') then
  begin
    Log('Tools extract required: missing arduino-cli.exe');
    Result := True;
    Exit;
  end;

  // Required libraries
  SetArrayLength(RequiredLibs, 25);
  RequiredLibs[0] := 'Adafruit_AHTX0';
  RequiredLibs[1] := 'Adafruit_BusIO';
  RequiredLibs[2] := 'Adafruit_GFX_Library';
  RequiredLibs[3] := 'Adafruit_Sensor';
  RequiredLibs[4] := 'Adafruit_SSD1306';
  RequiredLibs[5] := 'Adafruit_TCS34725';
  RequiredLibs[6] := 'Adafruit_VL53L0X';
  RequiredLibs[7] := 'ArduinoGraphics';
  RequiredLibs[8] := 'AsyncTCP';
  RequiredLibs[9] := 'ESP32Servo';
  RequiredLibs[10] := 'ESPAsyncWebServer';
  RequiredLibs[11] := 'ESP8266Audio';
  RequiredLibs[12] := 'Servo';
  RequiredLibs[13] := 'avr-stl';
  RequiredLibs[14] := 'ServoK210';
  RequiredLibs[15] := 'SimpleList';
  RequiredLibs[16] := 'Button';
  RequiredLibs[17] := 'DS18B20';
  RequiredLibs[18] := 'ESP_Scan';
  RequiredLibs[19] := 'Led_Control';
  RequiredLibs[20] := 'Motor';
  RequiredLibs[21] := 'pgmspace';
  RequiredLibs[22] := 'PIR';
  RequiredLibs[23] := 'WS2812B';
  RequiredLibs[24] := 'Windify';

  for I := 0 to GetArrayLength(RequiredLibs) - 1 do
  begin
    if not DirExists(LibrariesRoot + '\' + RequiredLibs[I]) then
    begin
      Log(Format('Tools extract required: missing library "%s"', [RequiredLibs[I]]));
      Result := True;
      Exit;
    end;
  end;

  Log('Tools extract skipped: required libraries already present.');
  Result := False;
end;

// Extract tools archive using 7za.exe
function ExtractToolsArchive: Boolean;
var
  ResultCode: Integer;
  SevenZip: String;
  Archive: String;
  DestRoot: String;
  Params: String;
begin
  Result := False;
  SevenZip := ExpandConstant('{tmp}\7za.exe');
  Archive := ExpandConstant('{tmp}\tools.7z');
  DestRoot := ExtractFileDir(ToolsPath);

  if not FileExists(SevenZip) then
  begin
    MsgBox('Missing 7-Zip helper in installer temp folder. Antivirus may have removed it.', mbError, MB_OK);
    Exit;
  end;

  if not FileExists(Archive) then
  begin
    MsgBox('Missing tools.7z in installer temp folder.', mbError, MB_OK);
    Exit;
  end;

  ForceDirectories(DestRoot);
  Params := 'x "' + Archive + '" -o"' + DestRoot + '" -y';

  WizardForm.StatusLabel.Caption := 'Extracting Arduino build tools (this may take a few minutes)...';
  WizardForm.ProgressGauge.Style := npbstMarquee;
  try
    if not Exec(SevenZip, Params, ExpandConstant('{tmp}'), SW_HIDE, ewWaitUntilTerminated, ResultCode) then
    begin
      MsgBox(
        'Could not run 7-Zip to extract Arduino tools.' + #13#10 +
        'Windows Defender or SmartScreen may have blocked the installer.' + #13#10#13#10 +
        'Try: unblock the setup file (Properties -> Unblock), allow the installer in antivirus, then run again.',
        mbError, MB_OK);
      Exit;
    end;

    if (ResultCode <> 0) and (ResultCode <> 1) then
    begin
      MsgBox(
        'Extracting build tools failed (7-Zip exit code ' + IntToStr(ResultCode) + ').' + #13#10 +
        'Check free disk space on the install drive and antivirus logs.',
        mbError, MB_OK);
      Exit;
    end;

    if not FileExists(DestRoot + '\tools\Arduino\arduino-cli.exe') then
    begin
      MsgBox(
        'Build tools were not extracted correctly (arduino-cli.exe missing).' + #13#10 +
        'Allow Future Academy in Windows Security, then reinstall.',
        mbError, MB_OK);
      Exit;
    end;

    Result := True;
  finally
    WizardForm.ProgressGauge.Style := npbstNormal;
  end;
end;

// Initialize wizard
procedure InitializeWizard;
begin
  // Set default components based on install type
  WizardForm.StatusLabel.Caption := 'Click Next to continue...';
  InitializeToolsPage;
end;

// Handle installation steps
procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    // Step 1: Ensure Visual C++ Redistributable 2015-2022 x64 is present.
    // Required by esptool.exe (VCRUNTIME140.dll, api-ms-win-crt-*.dll).
    if not EnsureVCRedist then
      Abort;
    // Step 2: Extract tools if component selected
    if ShouldExtractToolsInternal then
    begin
      if not ExtractToolsArchive then
      begin
        if MsgBox(
          'Failed to extract Arduino build tools. You can try extracting them manually later.' + #13#10 +
          'Continue with installation anyway?',
          mbConfirmation, MB_YESNO) = IDNO then
        begin
          Abort;
        end;
      end;
    end;
  end;
end;

// Custom Next button behavior
function NextButtonClick(CurPageID: Integer): Boolean;
begin
  Result := NextButtonClickTools(CurPageID);
end;

// Handle completion
procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = wpFinished then
  begin
    WizardForm.FinishedLabel.Caption :=
      'Future Academy Link has been successfully installed.' + #13#10 + #13#10 +
      'Click "Finish" to close the wizard and launch the application.' + #13#10 + #13#10 +
      'Note: The first run may take a moment to start the local hardware server.';
  end;
end;
