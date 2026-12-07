; 励联 LiLink 桌面安装包（Inno Setup 6）
; 一个安装包覆盖客户端/服务端双角色：GUI 首次启动自选角色，故不做两份。
#define MyAppName "励联LiLink"
#define MyAppVersion "1.1.16"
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
Filename: "{app}\LiYouP2P.exe"; Description: "{cm:LaunchProgram,{#MyAppName}}"; Flags: nowait postinstall skipifsilent

[Code]
// 安装完成（提权上下文）预置防火墙入站 UDP 放行规则：跨网打洞必需，免去运行期 UAC。
const
  FWRuleName = 'LiYou P2P Agent UDP-In';

var
  RC: Integer;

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

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    Exec(ExpandConstant('{sys}\netsh.exe'),
      'advfirewall firewall delete rule name="' + FWRuleName + '"', '', SW_HIDE, ewWaitUntilTerminated, RC);
end;
