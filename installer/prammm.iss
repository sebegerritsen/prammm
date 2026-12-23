; Prammm installer (Inno Setup 6). Per-user: no admin rights, installs where install.ps1 does.
; Built by .github/workflows/build.yml:
;   ISCC.exe /DAppVersion=0.1.0 /DSourceDir=<staging folder> installer\prammm.iss
; The staging folder holds prammm.exe, prammm-tray.exe, prammm-ui.exe, llama\ and fetch-models.ps1.
; The models (about 3.4 GB) are downloaded on the installer's own download page (file, MB done)
; and moved into %LOCALAPPDATA%\prammm\models after the install. "Download models" in the Start
; menu runs fetch-models.ps1 for anything still missing.
; Prammm updates itself with /VERYSILENT /update=1 (src/update.rs): that replaces the programs
; and nothing else, and Prammm starts itself again.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\dist"
#endif

[Setup]
AppId={{6F0B1F57-3C8E-4C1B-9A57-5C2B1D6E8A41}
AppName=Prammm
AppVersion={#AppVersion}
AppPublisher=Prammm
DefaultDirName={localappdata}\Programs\prammm
; Earlier versions were called Scribe and lived in Programs\scribe: install in the new folder.
UsePreviousAppDir=no
SetupIconFile=..\assets\prammm.ico
DisableDirPage=yes
DefaultGroupName=Prammm
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist-installer
OutputBaseFilename=Prammm-Setup-{#AppVersion}
Compression=lzma2
SolidCompression=yes
CloseApplications=force
RestartApplications=no
UninstallDisplayIcon={app}\prammm-tray.exe
WizardStyle=modern

[Tasks]
Name: "claude"; Description: "Let Claude (Claude Code and the desktop app) read my meetings"
Name: "models"; Description: "Download the speech and summary models now (about 3.4 GB)"

[Files]
Source: "{#SourceDir}\prammm.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\prammm-tray.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\prammm-ui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\fetch-models.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\llama\*"; DestDir: "{app}\llama"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{group}\Prammm"; Filename: "{app}\prammm-ui.exe"
Name: "{group}\Prammm tray"; Filename: "{app}\prammm-tray.exe"
Name: "{group}\Download models"; Filename: "powershell.exe"; \
  Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\fetch-models.ps1"" -Dest ""{app}"" -Pause"

[InstallDelete]
; The old Scribe install (its processes are stopped by MoveFromScribe below).
Type: filesandordirs; Name: "{localappdata}\Programs\scribe"

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "Scribe"; \
  Flags: deletevalue
; Start at logon (current user only), as install.ps1 does.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; \
  ValueName: "Prammm"; ValueData: """{app}\prammm-tray.exe"""; Flags: uninsdeletevalue; Check: not Updating

[Run]
Filename: "{app}\prammm.exe"; Parameters: "connect-claude"; StatusMsg: "Connecting Claude..."; \
  Tasks: claude; Flags: runhidden waituntilterminated; Check: not Updating
Filename: "{app}\prammm-tray.exe"; Description: "Start Prammm"; Flags: nowait postinstall; Check: not Updating

[UninstallRun]
Filename: "{app}\prammm.exe"; Parameters: "connect-claude --remove"; Flags: runhidden; RunOnceId: "DisconnectClaude"
Filename: "taskkill.exe"; Parameters: "/F /IM prammm-tray.exe /IM prammm-ui.exe /IM prammm.exe"; Flags: runhidden; RunOnceId: "StopPrammm"

[UninstallDelete]
Type: files; Name: "{app}\prammm*.exe.old*"
Type: filesandordirs; Name: "{app}\llama"

[Messages]
FinishedLabel=Prammm is installed and starts at logon. It records Teams calls by itself; the tray icon shows what it is doing.%n%nTelling the other people in a call that it is recorded is up to you.

[Code]
const
  AsrBase = 'https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/';
  ParakeetName = 'sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8';
  QwenFile = 'Qwen3.5-4B-Q4_K_M.gguf';
  QwenUrl = 'https://huggingface.co/unsloth/Qwen3.5-4B-GGUF/resolve/main/Qwen3.5-4B-Q4_K_M.gguf';

var
  DownloadPage: TDownloadWizardPage;
  ModelsFailed: Boolean;
  // The programs that were moved aside, by their number in ProgramName; '' if there was none.
  MovedTo: array[0..2] of String;

// Started by Prammm itself to install an update.
function Updating: Boolean;
begin
  Result := ExpandConstant('{param:update|0}') = '1';
end;

function ProgramName(Index: Integer): String;
begin
  case Index of
    0: Result := ExpandConstant('{app}\prammm.exe');
    1: Result := ExpandConstant('{app}\prammm-tray.exe');
  else
    Result := ExpandConstant('{app}\prammm-ui.exe');
  end;
end;

// Windows can't replace a program that runs, but it can rename it. The tray waits for this
// installer, and Claude may be using prammm.exe: both go on with the renamed file. Prammm
// deletes those files later.
procedure MoveProgramsAside;
var
  I, N: Integer;
  Old: String;
begin
  for I := 0 to 2 do
  begin
    if not FileExists(ProgramName(I)) then
      continue;
    for N := 1 to 20 do
    begin
      // Still there when it still runs from an earlier update.
      Old := ProgramName(I) + '.old' + IntToStr(N);
      DeleteFile(Old);
      if not FileExists(Old) and RenameFile(ProgramName(I), Old) then
      begin
        MovedTo[I] := Old;
        break;
      end;
    end;
  end;
end;

// An update that stopped halfway: put the old programs back.
procedure DeinitializeSetup;
var
  I: Integer;
begin
  for I := 0 to 2 do
    if (MovedTo[I] <> '') and not FileExists(ProgramName(I)) then
      RenameFile(MovedTo[I], ProgramName(I));
end;

function ModelsDir: String;
begin
  Result := ExpandConstant('{localappdata}\prammm\models');
end;

function NeedQwen: Boolean;
begin
  Result := not FileExists(ModelsDir + '\' + QwenFile);
end;

function NeedParakeet: Boolean;
begin
  Result := not FileExists(ModelsDir + '\parakeet-tdt-0.6b-v3\encoder.int8.onnx');
end;

function NeedVad: Boolean;
begin
  Result := not FileExists(ModelsDir + '\silero-vad\silero_vad.onnx');
end;

function OnDownloadProgress(const Url, FileName: String; const Progress, ProgressMax: Int64): Boolean;
begin
  Result := True;
end;

procedure InitializeWizard;
begin
  DownloadPage := CreateDownloadPage('Downloading the models',
    'Prammm needs a speech model and a summary model (about 3.4 GB in all). This can take a while.',
    @OnDownloadProgress);
  DownloadPage.ShowBaseNameInsteadOfUrl := True;
end;

// Prammm used to be called Scribe. Stops the old app and moves its folders (models, recordings,
// settings) to Prammm's, so nothing is downloaded again. Prammm itself also does this when it starts.
procedure MoveFromScribe;
var
  Code: Integer;
begin
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM scribe-tray.exe /IM scribe-ui.exe /IM scribe.exe',
    '', SW_HIDE, ewWaitUntilTerminated, Code);
  if DirExists(ExpandConstant('{localappdata}\scribe')) and not DirExists(ExpandConstant('{localappdata}\prammm')) then
    RenameFile(ExpandConstant('{localappdata}\scribe'), ExpandConstant('{localappdata}\prammm'));
  if DirExists(ExpandConstant('{userappdata}\scribe')) and not DirExists(ExpandConstant('{userappdata}\prammm')) then
    RenameFile(ExpandConstant('{userappdata}\scribe'), ExpandConstant('{userappdata}\prammm'));
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  MoveFromScribe;
  if Updating then
    MoveProgramsAside;
  Result := '';
end;

// Downloads the missing models to {tmp} before the install; CurStepChanged moves them.
function NextButtonClick(CurPageID: Integer): Boolean;
begin
  Result := True;
  if CurPageID = wpReady then
    MoveFromScribe;
  if (CurPageID <> wpReady) or Updating or not WizardIsTaskSelected('models') then
    exit;
  if not (NeedQwen or NeedParakeet or NeedVad) then
    exit;
  DownloadPage.Clear;
  if NeedParakeet then
    DownloadPage.Add(AsrBase + ParakeetName + '.tar.bz2', ParakeetName + '.tar.bz2', '');
  if NeedVad then
    DownloadPage.Add(AsrBase + 'silero_vad.onnx', 'silero_vad.onnx', '');
  if NeedQwen then
    DownloadPage.Add(QwenUrl, QwenFile, '');
  DownloadPage.Show;
  try
    try
      DownloadPage.Download;
    except
      ModelsFailed := True;
      if not DownloadPage.AbortedByUser then
        SuppressibleMsgBox('The models could not be downloaded: ' + GetExceptionMessage + #13#10#13#10 +
          'Prammm installs without them. Run Start > Prammm > Download models later.',
          mbError, MB_OK, IDOK);
    end;
  finally
    DownloadPage.Hide;
  end;
end;

procedure MoveFromTmp(const Name, Dest: String);
var
  Source: String;
begin
  Source := ExpandConstant('{tmp}\') + Name;
  if not FileExists(Source) then
    exit;
  ForceDirectories(ExtractFileDir(Dest));
  DeleteFile(Dest);
  if not RenameFile(Source, Dest) then
    if not FileCopy(Source, Dest, False) then
      ModelsFailed := True;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Archive: String;
  Code: Integer;
begin
  if CurStep <> ssPostInstall then
    exit;
  MoveFromTmp(QwenFile, ModelsDir + '\' + QwenFile);
  MoveFromTmp('silero_vad.onnx', ModelsDir + '\silero-vad\silero_vad.onnx');
  Archive := ExpandConstant('{tmp}\') + ParakeetName + '.tar.bz2';
  if FileExists(Archive) then
  begin
    WizardForm.StatusLabel.Caption := 'Unpacking the speech model...';
    ForceDirectories(ModelsDir);
    DelTree(ModelsDir + '\' + ParakeetName, True, True, True);
    if Exec(ExpandConstant('{sys}\tar.exe'), '-xjf "' + Archive + '" -C "' + ModelsDir + '"', '',
        SW_HIDE, ewWaitUntilTerminated, Code) and (Code = 0) then
    begin
      DelTree(ModelsDir + '\parakeet-tdt-0.6b-v3', True, True, True);
      DelTree(ModelsDir + '\' + ParakeetName + '\test_wavs', True, True, True);
      if not RenameFile(ModelsDir + '\' + ParakeetName, ModelsDir + '\parakeet-tdt-0.6b-v3') then
        ModelsFailed := True;
    end
    else
      ModelsFailed := True;
  end;
  if ModelsFailed then
    SuppressibleMsgBox('Some models are missing. Run Start > Prammm > Download models to get them.',
      mbInformation, MB_OK, IDOK);
end;
