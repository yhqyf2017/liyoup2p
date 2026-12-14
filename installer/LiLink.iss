; 励联 LiLink 桌面安装包（Inno Setup 6）
; 一个安装包覆盖客户端/服务端双角色：GUI 首次启动自选角色，故不做两份。
#define MyAppName "励联LiLink"
#define MyAppVersion "1.1.24"
#define MyAppPublisher "济源市励友软件有限公司"

[Setup]
AppId={{9F3C2B7A-5D1E-4A6B-8C2F-1E2D3A4B5C6D}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\LiLink
DefaultGroupName={#MyAppName}
SetupIconFile=..\gui-slint\app.ico
WizardImageFile=assets\LiLink-WizardImage.bmp
WizardSmallImageFile=assets\LiLink-WizardSmall.bmp
UninstallDisplayIcon={app}\icon.ico
OutputDir=dist
OutputBaseFilename=LiLink-Setup-{#MyAppVersion}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
DisableWelcomePage=no
PrivilegesRequired=admin
; 新版界面仅提供 64 位 Windows 10/11；Win7 请使用专用 Win7 安装包。
MinVersion=10.0
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; 客户端关闭按钮只隐藏到托盘，不能让安装器无限等待“程序已关闭”。
CloseApplications=no
RestartApplications=no

[Languages]
Name: "chs"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"

[CustomMessages]
chs.CreateDesktopIcon=创建桌面快捷方式(&D)
chs.LaunchProgram=立即运行 %1(&R)
chs.AdditionalTasks=附加任务：

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalTasks}"

[Files]
Source: "..\gui-slint\dist\package\LiYouP2P.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\gui-slint\dist\package\liyou-agent.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\gui-slint\app.ico"; DestDir: "{app}"; DestName: "icon.ico"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\LiYouP2P.exe"; IconFilename: "{app}\icon.ico"; WorkingDir: "{app}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\LiYouP2P.exe"; IconFilename: "{app}\icon.ico"; WorkingDir: "{app}"; Tasks: desktopicon

[Run]
; 主程序清单要求管理员权限；postinstall 默认以提权前用户启动，会报 CreateProcess 740。
; 这里直接继承安装器的管理员令牌，避免安装结束页无法启动。
Filename: "{app}\LiYouP2P.exe"; Description: "{cm:LaunchProgram,{#MyAppName}}"; Flags: nowait postinstall skipifsilent runascurrentuser

[Code]
// 安装完成（提权上下文）预置防火墙入站 UDP 放行规则：跨网打洞必需，免去运行期 UAC。
const
  FWRuleName = 'LiYou P2P Agent UDP-In';

var
  RC: Integer;

function PsQuote(const Value: String): String;
var
  Escaped: String;
begin
  Escaped := Value;
  StringChangeEx(Escaped, '''', '''''', True);
  Result := '''' + Escaped + '''';
end;

// 只结束当前安装目录中的主程序和连接程序；查询或结束均限时，避免安装无限卡住。
function StopRunningApps(const AppDir: String): Boolean;
var
  Script: String;
  ResultCode: Integer;
begin
  Script :=
    '$ErrorActionPreference=''Stop'';' +
    '$dirInput=' + PsQuote(AppDir) + ';' +
    'if(![IO.Directory]::Exists($dirInput)){exit 0};' +
    '$fso=New-Object -ComObject Scripting.FileSystemObject;' +
    '$dir=$fso.GetFolder(' + PsQuote(AppDir) + ').Path.TrimEnd(''\'').ToLowerInvariant();' +
    'function Test-TargetProcess($p){' +
      'try{$path=$p.MainModule.FileName}catch{return $false};' +
      'if(!$path){return $false};' +
      'try{$path=$fso.GetFile($path).Path}catch{};' +
      'return [string]::Equals([IO.Path]::GetDirectoryName($path).TrimEnd(''\'').ToLowerInvariant(),$dir,[StringComparison]::Ordinal)' +
    '};' +
    'try{$targets=@(Get-Process LiYouP2P,liyou-agent -ErrorAction SilentlyContinue)}catch{$targets=@()};' +
    'foreach($p in $targets){' +
      'if(Test-TargetProcess $p){Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue}' +
    '};' +
    '$deadline=[DateTime]::UtcNow.AddSeconds(5);' +
    'do{' +
      'try{$left=@(Get-Process LiYouP2P,liyou-agent -ErrorAction SilentlyContinue | Where-Object {Test-TargetProcess $_})}catch{$left=@()};' +
      'if($left.Count -eq 0){exit 0};' +
      'Start-Sleep -Milliseconds 200' +
    '}while([DateTime]::UtcNow -lt $deadline);' +
    'exit 1';

  Result := Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
    '-NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "' + Script + '"',
    '', SW_HIDE, ewWaitUntilTerminated, ResultCode) and (ResultCode = 0);
  if not Result then
    Log('停止旧版励联失败，退出码：' + IntToStr(ResultCode));
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  AppDir: String;
begin
  Result := '';
  AppDir := ExpandConstant('{app}');
  if not StopRunningApps(AppDir) then
    Result := '无法停止正在运行的励联。请从右下角托盘菜单选择“退出”，然后重新运行安装程序；也可以重启电脑后再安装。';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  AppDir: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    AppDir := ExpandConstant('{app}');
    if not StopRunningApps(AppDir) then
      RaiseException('励联仍在运行，请从右下角托盘菜单选择“退出”后重新卸载。');
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'LiLink');
  end;
  if CurUninstallStep = usPostUninstall then
    Exec(ExpandConstant('{sys}\netsh.exe'),
      'advfirewall firewall delete rule name="' + FWRuleName + '"', '', SW_HIDE, ewWaitUntilTerminated, RC);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    if not Exec(ExpandConstant('{sys}\netsh.exe'),
      'advfirewall firewall show rule name="' + FWRuleName + '"', '', SW_HIDE, ewWaitUntilTerminated, RC) then
      Exec(ExpandConstant('{sys}\netsh.exe'),
        'advfirewall firewall add rule name="' + FWRuleName + '" dir=in action=allow protocol=UDP program="' +
        ExpandConstant('{app}\liyou-agent.exe') + '"', '', SW_HIDE, ewWaitUntilTerminated, RC);
  end;
end;
