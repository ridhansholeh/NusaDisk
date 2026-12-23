; Skrip Inno Setup untuk installer Windows per-user NusaDisk.
; Mendukung auto-update tanpa UAC (default %LOCALAPPDATA%\Programs\NusaDisk)
; dan deteksi opsional driver WinFsp (dengan opsi unduh MSI resmi).

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif

#ifndef SourceDir
  #define SourceDir "..\dist\staging"
#endif

#ifndef OutputDir
  #define OutputDir "..\dist"
#endif

#ifndef WinFspMsiUrl
  #define WinFspMsiUrl "https://github.com/winfsp/winfsp/releases/download/v2.0/winfsp-2.0.23075.msi"
#endif

#define AppName "NusaDisk"
#define AppPublisher "NusaDisk Contributors"
#define AppURL "https://github.com/ridhansholeh/NusaDisk"
#define AppExeName "nusadisk.exe"
#define AppIdGuid "{{8E9A3F64-4F2B-4E1A-9D8C-7B2C1F5A0E31}"

[Setup]
AppId={#AppIdGuid}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} v{#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}/issues
AppUpdatesURL={#AppURL}/releases
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
OutputDir={#OutputDir}
OutputBaseFilename=NusaDisk-v{#AppVersion}-windows-x64-setup
SetupIconFile=..\assets\brand\nusadisk.ico
UninstallDisplayIcon={app}\{#AppExeName}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
CloseApplications=force
RestartApplications=yes
LicenseFile=..\LICENSE-MIT

[Languages]
Name: "indonesian"; MessagesFile: "compiler:Default.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceDir}\{#AppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\ffmpeg.exe"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#SourceDir}\FFMPEG-LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#SourceDir}\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\README.en.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExeName}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(AppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
Type: files; Name: "{app}\.installed"

[Code]
var
  WinFspPage: TWizardPage;
  WinFspCheckbox: TNewCheckBox;
  DownloadPage: TDownloadWizardPage;
  NeedWinFspInstall: Boolean;

function IsWinFspInstalled(): Boolean;
var
  DllPath32: String;
  DllPath64: String;
begin
  Result := False;
  if RegKeyExists(HKLM, 'SOFTWARE\WOW6432Node\WinFsp') or RegKeyExists(HKLM, 'SOFTWARE\WinFsp') then
  begin
    Result := True;
    Exit;
  end;
  DllPath32 := ExpandConstant('{commonpf32}\WinFsp\bin\winfsp-x64.dll');
  DllPath64 := ExpandConstant('{commonpf64}\WinFsp\bin\winfsp-x64.dll');
  if FileExists(DllPath32) or FileExists(DllPath64) then
    Result := True;
end;

function OnDownloadProgress(const Url, FileName: String; const Progress, ProgressMax: Int64): Boolean;
begin
  if Progress = ProgressMax then
    Log(Format('Downloaded %s (%d bytes)', [FileName, ProgressMax]));
  Result := True;
end;

procedure InitializeWizard();
var
  InfoLabel: TNewStaticText;
begin
  NeedWinFspInstall := not IsWinFspInstalled();
  DownloadPage := CreateDownloadPage(SetupMessage(msgWizardPreparing), SetupMessage(msgPreparingDesc), @OnDownloadProgress);

  if NeedWinFspInstall then
  begin
    WinFspPage := CreateCustomPage(
      wpSelectTasks,
      'Driver Virtual Drive (WinFsp)',
      'WinFsp dibutuhkan agar NusaDisk dapat memasang drive virtual Z: di Windows.'
    );

    InfoLabel := TNewStaticText.Create(WinFspPage);
    InfoLabel.Parent := WinFspPage.Surface;
    InfoLabel.Top := ScaleY(8);
    InfoLabel.Width := WinFspPage.SurfaceWidth;
    InfoLabel.Height := ScaleY(60);
    InfoLabel.WordWrap := True;
    InfoLabel.Caption :=
      'Driver WinFsp belum terdeteksi di PC ini. Tanpa WinFsp, Anda tetap dapat menggunakan ' +
      'NusaDisk Explorer & Galeri, tetapi fitur mount drive virtual Z: tidak aktif.' + #13#10 +
      'Pemasangan WinFsp membutuhkan konfirmasi Administrator (UAC) dari Windows.';

    WinFspCheckbox := TNewCheckBox.Create(WinFspPage);
    WinFspCheckbox.Parent := WinFspPage.Surface;
    WinFspCheckbox.Top := ScaleY(76);
    WinFspCheckbox.Width := WinFspPage.SurfaceWidth;
    WinFspCheckbox.Height := ScaleY(24);
    WinFspCheckbox.Caption := 'Unduh dan pasang WinFsp resmi sekarang (opsional, butuh internet & UAC)';
    WinFspCheckbox.Checked := True;
  end;
end;

function NextButtonClick(CurPageID: Integer): Boolean;
var
  MsiPath: String;
  ResultCode: Integer;
  ErrorCode: Integer;
begin
  Result := True;
  if NeedWinFspInstall and (WinFspPage <> nil) and (CurPageID = WinFspPage.ID) then
  begin
    if WinFspCheckbox.Checked then
    begin
      DownloadPage.Clear;
      DownloadPage.Add('{#WinFspMsiUrl}', 'winfsp-setup.msi', '');
      DownloadPage.Show;
      try
        try
          DownloadPage.Download;
          MsiPath := ExpandConstant('{tmp}\winfsp-setup.msi');
          if not ShellExec('runas', 'msiexec.exe', '/i "' + MsiPath + '"', '', SW_SHOWNORMAL, ewWaitUntilTerminated, ResultCode) then
          begin
            if MsgBox('Gagal meluncurkan installer WinFsp. Buka halaman unduhan resmi winfsp.dev?', mbConfirmation, MB_YESNO) = IDYES then
              ShellExec('open', 'https://winfsp.dev/rel/', '', '', SW_SHOWNORMAL, ewNoWait, ErrorCode);
          end;
        except
          if DownloadPage.AbortedByUser then
            Log('WinFsp download aborted by user.')
          else
          begin
            if MsgBox('Gagal mengunduh WinFsp (' + GetExceptionMessage + '). Buka halaman unduhan resmi winfsp.dev?', mbConfirmation, MB_YESNO) = IDYES then
              ShellExec('open', 'https://winfsp.dev/rel/', '', '', SW_SHOWNORMAL, ewNoWait, ErrorCode);
          end;
        end;
      finally
        DownloadPage.Hide;
      end;
    end;
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  MarkerPath: String;
begin
  if CurStep = ssPostInstall then
  begin
    MarkerPath := ExpandConstant('{app}\.installed');
    SaveStringToFile(MarkerPath, 'mode=installer' + #13#10 + 'version={#AppVersion}' + #13#10, False);
  end;
end;
