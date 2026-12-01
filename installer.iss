[Setup]
AppId={{8F39C5D1-7A2E-4B8F-9C1A-3D2E1F0A9B8C}
AppName=ExplorerTags
AppVersion=2.0
AppPublisher=Atabek
DefaultDirName={userappdata}\ExplorerTags
DefaultGroupName=ExplorerTags
DisableProgramGroupPage=yes
OutputDir=InstallerOutput
OutputBaseFilename=ExplorerTags_Setup_v2.0
SetupIconFile=Icons\Rust 1 Folder.ico
UninstallDisplayIcon={app}\Icons\Rust 1 Folder.ico
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
CloseApplications=no
RestartApplications=no

[Languages]
Name: "russian"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Files]
; 1. COM Shell Extension + встроенные перехваты Проводника
Source: "target\release\ExplorerTags.dll"; DestDir: "{app}"; Flags: ignoreversion restartreplace uninsrestartdelete

; 2. GUI-диалог настройки папок и тегов (Slint)
Source: "target\release\ExplorerTagsUI.exe"; DestDir: "{app}"; Flags: ignoreversion

; 3. Фоновый трей-агент (QuickLook, контроль окон, кэш размеров папок, загрузка модуля в explorer.exe)
Source: "target\release\explorer-tags-tray.exe"; DestDir: "{app}"; Flags: ignoreversion

; 4. Схема свойств Windows и Sparse Manifest
Source: "res\PropertySchema.propdesc"; DestDir: "{app}"; Flags: ignoreversion
Source: "res\AppxManifest.xml"; DestDir: "{app}"; Flags: ignoreversion

; 5. Каталог иконок папок
Source: "Icons\*"; DestDir: "{app}\Icons"; Flags: ignoreversion recursesubdirs skipifsourcedoesntexist

[InstallDelete]
; Удаление устаревших артефактов прошлых версий (.NET / Companion) и старых .old DLL
Type: files; Name: "{app}\ExplorerTagsCompanion.exe"
Type: files; Name: "{app}\ExplorerTagsUI.dll"
Type: files; Name: "{app}\ExplorerTagsUI.deps.json"
Type: files; Name: "{app}\ExplorerTagsUI.runtimeconfig.json"
Type: files; Name: "{app}\ExplorerTagsUI.pdb"
Type: files; Name: "{app}\Microsoft.Data.Sqlite.dll"
Type: files; Name: "{app}\e_sqlite3.dll"
Type: files; Name: "{app}\SQLitePCLRaw.batteries_v2.dll"
Type: files; Name: "{app}\SQLitePCLRaw.core.dll"
Type: files; Name: "{app}\SQLitePCLRaw.provider.e_sqlite3.dll"
Type: files; Name: "{app}\ExplorerTags.dll.old*"
Type: files; Name: "{userstartup}\ExplorerTags Tray.lnk"

[Icons]
Name: "{group}\Параметры ExplorerTags"; Filename: "{app}\explorer-tags-tray.exe"
Name: "{group}\Настроить папку (ExplorerTags)"; Filename: "{app}\ExplorerTagsUI.exe"
Name: "{group}\Удалить ExplorerTags"; Filename: "{uninstallexe}"

[Registry]
; --- 1. Очистка устаревших ключей и регистрация контекстного меню (IExplorerCommand) ---
Root: HKCU; Subkey: "Software\Classes\Directory\shell\ExplorerTagsMenu"; Flags: deletekey
Root: HKCU; Subkey: "Software\Classes\CLSID\{{A1B2C3D4-1111-4444-8888-E5F6A7B8C9D0}"; ValueType: string; ValueData: "ExplorerTags Context Menu"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\CLSID\{{A1B2C3D4-1111-4444-8888-E5F6A7B8C9D0}\InProcServer32"; ValueType: string; ValueData: "{app}\ExplorerTags.dll"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\CLSID\{{A1B2C3D4-1111-4444-8888-E5F6A7B8C9D0}\InProcServer32"; ValueName: "ThreadingModel"; ValueType: string; ValueData: "Apartment"; Flags: uninsdeletekey

Root: HKCU; Subkey: "Software\Classes\Directory\shell\ExplorerTags"; ValueName: "ExplorerCommandHandler"; ValueType: string; ValueData: "{{A1B2C3D4-1111-4444-8888-E5F6A7B8C9D0}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Directory\shell\ExplorerTags"; ValueName: "Icon"; ValueType: string; ValueData: "{app}\Icons\Rust 1 Folder.ico"; Flags: uninsdeletevalue
Root: HKCU; Subkey: "Software\Classes\*\shell\ExplorerTags"; ValueName: "ExplorerCommandHandler"; ValueType: string; ValueData: "{{A1B2C3D4-1111-4444-8888-E5F6A7B8C9D0}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\*\shell\ExplorerTags"; ValueName: "Icon"; ValueType: string; ValueData: "{app}\Icons\Rust 1 Folder.ico"; Flags: uninsdeletevalue

; --- 2. Регистрация обработчика свойств (IPropertyStore) ---
Root: HKCU; Subkey: "Software\Classes\CLSID\{{A1B2C3D4-2222-4444-8888-E5F6A7B8C9D1}"; ValueType: string; ValueData: "ExplorerTags Property Handler"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\CLSID\{{A1B2C3D4-2222-4444-8888-E5F6A7B8C9D1}\InProcServer32"; ValueType: string; ValueData: "{app}\ExplorerTags.dll"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\CLSID\{{A1B2C3D4-2222-4444-8888-E5F6A7B8C9D1}\InProcServer32"; ValueName: "ThreadingModel"; ValueType: string; ValueData: "Apartment"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Directory\PropertyHandler"; ValueType: string; ValueData: "{{A1B2C3D4-2222-4444-8888-E5F6A7B8C9D1}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Folder\PropertyHandler"; ValueType: string; ValueData: "{{A1B2C3D4-2222-4444-8888-E5F6A7B8C9D1}"; Flags: uninsdeletekey

; --- 3. Колонка "Тег проекта" в деталях папок ---
Root: HKCU; Subkey: "Software\Classes\Directory"; ValueName: "FullDetails"; ValueType: string; ValueData: "prop:System.ItemNameDisplay;ExplorerTags.ProjectTag;System.ItemDateModified;System.ItemType;System.Size"; Flags: uninsdeletevalue
Root: HKCU; Subkey: "Software\Classes\Directory"; ValueName: "PreviewDetails"; ValueType: string; ValueData: "prop:System.ItemNameDisplay;ExplorerTags.ProjectTag;System.ItemDateModified;System.ItemType;System.Size"; Flags: uninsdeletevalue
Root: HKCU; Subkey: "Software\Classes\Folder"; ValueName: "FullDetails"; ValueType: string; ValueData: "prop:System.ItemNameDisplay;ExplorerTags.ProjectTag;System.ItemDateModified;System.ItemType;System.Size"; Flags: uninsdeletevalue

; --- 4. Автозапуск трей-агента ---
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "ExplorerTagsCompanion"; Flags: deletevalue
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "ExplorerTagsTray"; ValueType: string; ValueData: """{app}\explorer-tags-tray.exe"""; Flags: uninsdeletevalue

[Run]
Filename: "{app}\explorer-tags-tray.exe"; Description: "Запустить ExplorerTags в системном трее"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "taskkill.exe"; Parameters: "/f /im explorer-tags-tray.exe"; Flags: runhidden waituntilterminated; RunOnceId: "KillTray"
Filename: "taskkill.exe"; Parameters: "/f /im ExplorerTagsUI.exe"; Flags: runhidden waituntilterminated; RunOnceId: "KillUI"
Filename: "regsvr32.exe"; Parameters: "/u /s ""{app}\ExplorerTags.dll"""; Flags: runhidden waituntilterminated; RunOnceId: "UnregSchema"

[Code]
procedure CleanupOldDlls();
var
  FindRec: TFindRec;
  DirPath: String;
begin
  DirPath := ExpandConstant('{app}\');
  if FindFirst(DirPath + 'ExplorerTags.dll.old*', FindRec) then
  begin
    try
      repeat
        if (FindRec.Attributes and FILE_ATTRIBUTE_DIRECTORY) = 0 then
          DeleteFile(DirPath + FindRec.Name);
      until not FindNext(FindRec);
    finally
      FindClose(FindRec);
    end;
  end;
end;

procedure MoveLockedDllAside();
var
  DllPath, BackupPath: String;
  Index: Integer;
begin
  DllPath := ExpandConstant('{app}\ExplorerTags.dll');
  if not FileExists(DllPath) then
    Exit;

  CleanupOldDlls();
  BackupPath := ExpandConstant('{app}\ExplorerTags.dll.old');
  if not FileExists(BackupPath) then
  begin
    if RenameFile(DllPath, BackupPath) then
      Exit;
  end;

  for Index := 1 to 50 do
  begin
    BackupPath := ExpandConstant('{app}\ExplorerTags.dll.old.') + IntToStr(Index);
    if not FileExists(BackupPath) then
    begin
      if RenameFile(DllPath, BackupPath) then
        Exit;
    end;
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  ResultCode: Integer;
  DllPath: String;
begin
  if CurStep = ssInstall then
  begin
    Exec('taskkill.exe', '/f /im explorer-tags-tray.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec('taskkill.exe', '/f /im ExplorerTagsUI.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Exec('taskkill.exe', '/f /im ExplorerTagsCompanion.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Sleep(300);

    { На NTFS переименование загруженной DLL освобождает путь без ошибки Access Denied }
    MoveLockedDllAside();
  end;

  if CurStep = ssPostInstall then
  begin
    DllPath := ExpandConstant('{app}\ExplorerTags.dll');
    Exec('regsvr32.exe', '/s "' + DllPath + '"', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);

    { Перезагружаем Проводник, чтобы он подхватил свежий ExplorerTags.dll и освободил .old файлы }
    Exec('taskkill.exe', '/f /im explorer.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Sleep(800);
    Exec('taskkill.exe', '/f /im explorer.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    Sleep(400);

    { Запуск через планировщик (/IT) гарантирует старт оболочки на активном WinSta0\Default вне Job-объекта }
    if Exec('cmd.exe', '/c schtasks /Create /TN "ExplorerTagsRestartShell" /TR "\"' + ExpandConstant('{win}\explorer.exe') + '\"" /SC ONCE /ST 00:00 /IT /F >nul 2>&1 && schtasks /Run /TN "ExplorerTagsRestartShell" >nul 2>&1 && ping -n 3 127.0.0.1 >nul & schtasks /Delete /TN "ExplorerTagsRestartShell" /F >nul 2>&1', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
    begin
      if ResultCode <> 0 then
        Exec(ExpandConstant('{win}\explorer.exe'), '', '', SW_SHOWNORMAL, ewNoWait, ResultCode);
    end
    else
      Exec(ExpandConstant('{win}\explorer.exe'), '', '', SW_SHOWNORMAL, ewNoWait, ResultCode);

    Sleep(1000);
    CleanupOldDlls();
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    CleanupOldDlls();
end;
