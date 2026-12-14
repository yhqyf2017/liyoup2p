# 技能：构建 GUI 与安装包（gui-slint + installer）

适用：Windows 10/11 新版桌面客户端（Rust + Slint）编译、界面预览、测试和 Inno Setup 打包。
Win7 不使用本流程，继续使用 `gui-walk` 和 `scripts/build-win7.ps1`，见 `07-构建Win7版.md`。

## 1. 版本号位置（五处必须一致）

以 `1.1.21` 为例：

| 位置 | 内容 |
| --- | --- |
| `gui-slint/Cargo.toml` | `version = "1.1.21"` |
| `gui-slint/ui/app.slint` | `app-version: "1.1.21"` |
| `gui-slint/app.manifest` | `version="1.1.21.0"` |
| `gui-slint/winres.json` | 文件版本和产品版本，四段 `1.1.21.0`，并含 `1.1.21` |
| `installer/LiLink.iss` | `#define MyAppVersion "1.1.21"` |

`scripts/build-slint.ps1` 会逐项校验，不同步会直接停止构建。

## 2. 测试与编译检查

```powershell
cd D:\dev\liyou\liyoup2p
$cargo = "$env:USERPROFILE\.cargo\bin\cargo.exe"
& $cargo test --offline --manifest-path gui-slint/Cargo.toml
& $cargo check --offline --manifest-path gui-slint/Cargo.toml
```

Mac 只做交叉编译检查，不代表实机验证：

```powershell
$env:CARGO_TARGET_DIR = 'D:\dev\liyou\liyoup2p\gui-slint\target-mac-check'
& $cargo check --offline --manifest-path gui-slint/Cargo.toml --target x86_64-apple-darwin
Remove-Item Env:\CARGO_TARGET_DIR
```

Windows 专用函数、常量和引用必须加 `#[cfg(windows)]`，避免 Mac 检查失败。

## 3. 一键打包

在仓库根执行：

```powershell
& '.\scripts\build-slint.ps1' -CargoTargetDir 'target-release-114'
```

脚本流程：编译 release → 写入图标、清单和版本信息 → 准备连接程序 → 生成 zip → Inno Setup 生成安装包。

产物：

- `gui-slint/dist/LiLink-pc-<ver>.zip`：PC 自动更新包。
- `gui-slint/dist/package/LiYouP2P.exe`：安装器输入。
- `installer/dist/LiLink-Setup-<ver>.exe`：用户安装包。

构建成功后记录 zip 的 SHA256，发布时要与平台返回值和线上下载值核对。

## 4. 界面与窗口要点

- 界面在 `gui-slint/ui/app.slint`，逻辑在 `gui-slint/src/main.rs`，Windows 标题栏与毛玻璃在 `gui-slint/src/winframe.rs`。
- Slint 透明色为 `#RRGGBBAA`，不要写成 `#AARRGGBB`。
- 默认软件渲染，保证远程桌面和异常显卡驱动下可用；不要为了背景模糊随意切换渲染器。
- 默认窗口 1000×570，最小 760×360；修改后需确认 1280×720 工作区内主要按钮无需滚动可见。
- Windows 顶栏高 48px，只有最小化和关闭按钮；双击顶栏或 Win+方向键可最大化。Mac 保留系统标题栏。
- 毛玻璃仅 Windows 11 系统支持时启用，其余环境实色回退。

## 5. 截图与人工点击验收

需要模拟数据预览时，临时创建 `gui-slint/examples/ui_preview.rs`，复用正式 Slint 组件并填入假数据，设置 `SLINT_BACKEND=software`。截图可用 PowerShell 取窗口矩形后 `CopyFromScreen`。

- 截图只用于验收，完成后删除示例源码、示例程序和临时图片。
- 要让用户自己点击，用后台任务保持预览进程；普通 shell 调用结束后子进程可能被运行环境回收。
- 预览程序与正式客户端是不同进程，但仍不要动用户正在运行的正式 `LiYouP2P` / `liyou-agent`。

## 6. 安装与验证

```powershell
& 'installer\dist\LiLink-Setup-<ver>.exe' /VERYSILENT /SUPPRESSMSGBOXES /NORESTART
```

安装器已配置按安装目录清理旧版 `LiYouP2P` 和 `liyou-agent`，避免旧版运行时覆盖安装卡住。不要在未确认的情况下强杀其他目录的同名进程。

主程序清单是 `requireAdministrator`，因此 `[Run]` 的安装完成启动项必须保留 `runascurrentuser`。Inno 的 `postinstall` 默认以提权前的原始用户启动，缺少该参数会报 `CreateProcess 失败；错误代码 740`。快捷方式由用户双击后正常触发 UAC，不需要该参数。

装后检查：

1. 程序能启动，版本号与安装包一致。
2. 登录、规则增删改、启停连接、设置和检查更新可用。
3. 最小化、关闭到托盘、双击顶栏、拖动和缩放正常。
4. Windows 11 毛玻璃与 Windows 10 实色回退至少分别确认代码路径；无对应机器时如实说明未实测。
5. 桌面和开始菜单快捷方式指向安装目录。

## 7. 旧版 Wails 说明

`gui-wails` 是历史版本，不再是当前 Windows 主客户端。不要把它的 `update.go` 版本号、根目录 `LiYouP2P.exe` 复制步骤或旧安装包命令用于当前 Slint 发版。
