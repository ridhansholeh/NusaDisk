; Skrip Inno Setup untuk installer Windows per-user NusaDisk.
; Mendukung auto-update tanpa UAC (default %LOCALAPPDATA%\Programs\NusaDisk)
; dan deteksi opsional driver WinFsp (dengan opsi unduh MSI resmi).

#ifndef AppVersion
  #define AppVersion "0.2.0"
#endif

#ifndef SourceDir
  #define SourceDir "..\dist\staging"
#endif

#ifndef OutputDir
  #define OutputDir "..\dist"
#endif

; Versi sebelum 2.2 punya celah keamanan di driver kernelnya (CVE-2026-3006 dan
; CVE-2026-7162). Ubah ketiganya bersamaan.
#define WinFspVersion "2.2.26323.0"
#define WinFspMsiUrl "https://github.com/winfsp/winfsp/releases/download/v2.2/winfsp-2.2.26323.msi"
#define WinFspMsiSha256 "36ce01f9eedbbe6842b7fb4bedc79d7d4f71983e8aceb6877b46a07b331c7e19"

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
ShowLanguageDialog=yes

[Languages]
Name: "indonesian"; MessagesFile: "compiler:Default.isl,Languages\Indonesian.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
indonesian.WinFspPageTitle=Driver Virtual Drive (WinFsp)
indonesian.WinFspPageDesc=WinFsp dibutuhkan agar NusaDisk dapat memasang drive virtual Z: di Windows.
indonesian.WinFspInfoLine1=Driver WinFsp belum terdeteksi di PC ini. Tanpa WinFsp, Anda tetap dapat menggunakan NusaDisk Explorer & Galeri, tetapi fitur mount drive virtual Z: tidak aktif.
indonesian.WinFspOutdated=WinFsp di PC ini versi lama yang punya celah keamanan. Perbarui agar drive virtual Z: tetap aman dipakai.
indonesian.WinFspInfoLine2=Pemasangan WinFsp membutuhkan konfirmasi Administrator (UAC) dari Windows.
indonesian.WinFspCheckboxLabel=Unduh dan pasang WinFsp resmi sekarang (opsional, butuh internet & UAC)
indonesian.WinFspAsk=Unduh dan pasang WinFsp resmi sekarang?
indonesian.WinFspLaunchFailed=Gagal meluncurkan installer WinFsp. Buka halaman unduhan resmi winfsp.dev?
indonesian.WinFspDownloadFailed=Gagal mengunduh WinFsp (%1). Buka halaman unduhan resmi winfsp.dev?

english.WinFspPageTitle=Virtual Drive Driver (WinFsp)
english.WinFspPageDesc=WinFsp is required for NusaDisk to mount the Z: virtual drive on Windows.
english.WinFspInfoLine1=WinFsp driver was not detected on this PC. Without WinFsp, you can still use NusaDisk Explorer & Gallery, but virtual drive Z: mounting will be disabled.
english.WinFspOutdated=This PC has an older WinFsp version with known security vulnerabilities. Update it to keep using virtual drive Z: safely.
english.WinFspInfoLine2=Installing WinFsp requires Windows Administrator confirmation (UAC).
english.WinFspCheckboxLabel=Download and install official WinFsp now (optional, requires internet & UAC)
english.WinFspAsk=Download and install official WinFsp now?
english.WinFspLaunchFailed=Failed to launch the WinFsp installer. Open the official winfsp.dev download page?
english.WinFspDownloadFailed=Failed to download WinFsp (%1). Open the official winfsp.dev download page?

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceDir}\{#AppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\ffmpeg.exe"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#SourceDir}\FFMPEG-LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#SourceDir}\GPL-3.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\README.id.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExeName}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(AppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent
; Pembaruan otomatis berjalan dengan /SILENT dan aplikasinya sudah menutup diri. Tanpa
; runasoriginaluser, pemasangan untuk semua pengguna membukanya sebagai Administrator.
Filename: "{app}\{#AppExeName}"; Flags: nowait skipifnotsilent runasoriginaluser

[UninstallDelete]
Type: files; Name: "{app}\.installed"

[Code]
var
  WinFspPage: TWizardPage;
  WinFspCheckbox: TNewCheckBox;
  DownloadPage: TDownloadWizardPage;
  NeedWinFspInstall: Boolean;
  WinFspReason: String;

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

function IsWinFspOutdated(): Boolean;
var
  Dir: String;
  Installed, Required: Int64;
begin
  if not RegQueryStringValue(HKLM, 'SOFTWARE\WOW6432Node\WinFsp', 'InstallDir', Dir) then
    Dir := ExpandConstant('{commonpf32}\WinFsp');
  Result :=
    GetPackedVersion(AddBackslash(Dir) + 'bin\winfsp-x64.dll', Installed) and
    StrToVersion('{#WinFspVersion}', Required) and
    (ComparePackedVersion(Installed, Required) < 0);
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
  if not IsWinFspInstalled() then
    WinFspReason := CustomMessage('WinFspInfoLine1')
  else if IsWinFspOutdated() then
    WinFspReason := CustomMessage('WinFspOutdated');
  NeedWinFspInstall := WinFspReason <> '';
  DownloadPage := CreateDownloadPage(SetupMessage(msgWizardPreparing), SetupMessage(msgPreparingDesc), @OnDownloadProgress);

  if NeedWinFspInstall then
  begin
    WinFspPage := CreateCustomPage(
      wpSelectTasks,
      CustomMessage('WinFspPageTitle'),
      CustomMessage('WinFspPageDesc')
    );

    InfoLabel := TNewStaticText.Create(WinFspPage);
    InfoLabel.Parent := WinFspPage.Surface;
    InfoLabel.Top := ScaleY(8);
    InfoLabel.Width := WinFspPage.SurfaceWidth;
    InfoLabel.Height := ScaleY(60);
    InfoLabel.WordWrap := True;
    InfoLabel.Caption :=
      WinFspReason + #13#10 +
      CustomMessage('WinFspInfoLine2');

    WinFspCheckbox := TNewCheckBox.Create(WinFspPage);
    WinFspCheckbox.Parent := WinFspPage.Surface;
    WinFspCheckbox.Top := ScaleY(76);
    WinFspCheckbox.Width := WinFspPage.SurfaceWidth;
    WinFspCheckbox.Height := ScaleY(24);
    WinFspCheckbox.Caption := CustomMessage('WinFspCheckboxLabel');
    WinFspCheckbox.Checked := True;
  end;
end;

// Pembaruan otomatis berjalan dengan /SILENT: halaman WinFsp tidak tampil, tetapi
// NextButtonClick tetap dipanggil. Tanpa pertanyaan ini UAC muncul tanpa penjelasan.
function WantsWinFsp(): Boolean;
begin
  if WizardSilent then
    Result := SuppressibleMsgBox(
      WinFspReason + #13#10#13#10 + CustomMessage('WinFspInfoLine2') + #13#10#13#10 +
      CustomMessage('WinFspAsk'), mbConfirmation, MB_YESNO, IDNO) = IDYES
  else
    Result := WinFspCheckbox.Checked;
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
    if WantsWinFsp() then
    begin
      DownloadPage.Clear;
      DownloadPage.Add('{#WinFspMsiUrl}', 'winfsp-setup.msi', '{#WinFspMsiSha256}');
      DownloadPage.Show;
      try
        try
          DownloadPage.Download;
          MsiPath := ExpandConstant('{tmp}\winfsp-setup.msi');
          if not ShellExec('runas', 'msiexec.exe', '/i "' + MsiPath + '"', '', SW_SHOWNORMAL, ewWaitUntilTerminated, ResultCode) then
          begin
            if MsgBox(CustomMessage('WinFspLaunchFailed'), mbConfirmation, MB_YESNO) = IDYES then
              ShellExec('open', 'https://winfsp.dev/rel/', '', '', SW_SHOWNORMAL, ewNoWait, ErrorCode);
          end;
        except
          if DownloadPage.AbortedByUser then
            Log('WinFsp download aborted by user.')
          else
          begin
            if MsgBox(FmtMessage(CustomMessage('WinFspDownloadFailed'), [GetExceptionMessage]), mbConfirmation, MB_YESNO) = IDYES then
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
