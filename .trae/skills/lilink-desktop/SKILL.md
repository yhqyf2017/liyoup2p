---
name: lilink-desktop
description: 励联 LiLink 桌面端与发版规范。用于修改 gui-slint 界面、窗口和升级逻辑、同步版本号、构建 Windows 安装包、发布 PC 更新，或处理 Win7 与用户文案问题。
---

# 励联桌面端

仓库根为当前工作区。先读 `docs/项目记忆.md` 的最新决策，再按任务查阅 `skills/` 下的手册。不要重复翻找已经明确的版本、路径和发布规则。

## 铁律

- 用户可见文字必须是白话：不出现网址、网络地址、端口、文件路径、令牌、校验值、状态码，也不出现 Agent、信令、套接字、打洞等内部词。详见 `skills/08-用户可见文案规范.md`。
- 未经明确要求，不推送线上更新、不提交代码、不强杀正在运行的 `LiYouP2P` 或 `liyou-agent`。
- Win7 继续使用 `gui-walk`，不能换成 Slint；没有 Mac 实机时只能声称编译检查通过。
- 默认窗口保持小巧，适配 1280×720 工作区；主要操作不得依赖上下滚动才能看到。
- 构建、测试和发布命令在仓库根执行。Cargo 不在 PATH 时使用 `C:\Users\Administrator\.cargo\bin\cargo.exe`。

## 修改 Slint 界面

主文件：`gui-slint/ui/app.slint`；窗口与事件：`gui-slint/src/main.rs`；Windows 标题栏和毛玻璃：`gui-slint/src/winframe.rs`。

- 配色、字号、圆角和组件状态统一走 `Theme` 与公共组件，不在页面里另造一套颜色。
- Slint 透明色格式是 `#RRGGBBAA`，透明度在最后两位，不是 `#AARRGGBB`。
- 全局 `Theme.light` 不能在根组件直接绑定；用 `init` 和 `changed light-theme` 赋值。
- 顶栏高 48px，右侧两个窗口按钮各 46px；`caption-client-width` 必须覆盖所有可点击区域，否则会被当成拖动区。
- Windows 自绘标题栏通过 `WM_NCCALCSIZE` 和 `WM_NCHITTEST` 实现。双击拖动区、Win+方向键仍可最大化，但没有最大化按钮和 Win11 贴靠布局入口。
- 毛玻璃只用系统材质，不做内容滚动模糊。Win10、远程桌面、系统关闭透明效果或初始化失败时必须退回实色；Mac 保留系统标题栏。
- 新增 Windows-only 函数和常量必须加 `#[cfg(windows)]`，否则 Mac 交叉编译失败。
- 最小化必须直接隐藏到托盘：拦截 `SC_MINIMIZE`，不要先 `ShowWindow(SW_MINIMIZE)` 再在 `Resized` 里隐藏。后者会把正常还原位置写成 `-32000`，导致托盘/任务栏无法唤回，只剩异常预览。托盘菜单、单击、二次启动和唤醒事件统一走 `show_main_window` → `winframe::reveal`；恢复时检查 `WINDOWPLACEMENT.rcNormalPosition`，异常则用隐藏前记录的正常矩形或工作区居中尺寸修正，最大化状态保持不变。
- 主程序清单当前为 `requireAdministrator`：配置在 `ProgramData`，程序在 `Program Files` 内原地更新，均依赖现有权限。Inno 安装完成页的启动项必须带 `runascurrentuser`，否则 postinstall 默认以提权前用户创建进程，会报 CreateProcess 740。不要只改 `asInvoker` 来绕过问题；若要去管理员化，必须同时处理配置迁移、目录写权限、防火墙和自动更新并完整回归。
- 动效保持短促、可打断，按下立即反馈；不要为演示增加拖慢操作的入场动画。

需要截图验收时，临时示例放在 `gui-slint/examples/`，用模拟数据并设置 `SLINT_BACKEND=software`。验收后删除示例源码和截图，不把预览文件留在仓库。启动 GUI 的 shell 命令若结束，子进程可能被环境回收；要让用户点击试用，用后台等待任务保持进程。

## 验证与打包

```powershell
& "$env:USERPROFILE\.cargo\bin\cargo.exe" test --offline --manifest-path gui-slint/Cargo.toml
& "$env:USERPROFILE\.cargo\bin\cargo.exe" check --offline --manifest-path gui-slint/Cargo.toml
& '.\scripts\build-slint.ps1' -CargoTargetDir 'target-release-114'
```

需要检查 Mac 时，把 `CARGO_TARGET_DIR` 指到独立目录，执行：

```powershell
& "$env:USERPROFILE\.cargo\bin\cargo.exe" check --offline --manifest-path gui-slint/Cargo.toml --target x86_64-apple-darwin
```

构建脚本会校验版本号是否五处同步：

1. `gui-slint/Cargo.toml`
2. `gui-slint/ui/app.slint` 的 `app-version`
3. `gui-slint/app.manifest` 的四段版本
4. `gui-slint/winres.json`
5. `installer/LiLink.iss` 的 `MyAppVersion`

产物：

- `gui-slint/dist/LiLink-pc-<ver>.zip`
- `installer/dist/LiLink-Setup-<ver>.exe`

## 发布 PC 更新

只有用户明确说发布时才执行。流程和接口以 `skills/04-发版与更新分发.md` 为准：

1. 查询 `GET /api/update/latest?ch=pc`，确认线上版本和目标版本号。
2. 从 `platform-go/.env` 读取超管密码，不要打印密码；登录 `POST /api/auth/login`。
3. 用 multipart 上传 `channel=pc`、版本、白话说明和 zip 到 `POST /api/platform/updates`。
4. 重新查询 latest，并下载线上 zip 实算 SHA256，与接口值比对一致后才算完成。
5. 汇报安装包和更新包链接、校验值、验证范围；说明是否推送线上。

## 手册索引

- 平台启动：`skills/01-构建平台与启动.md`
- 连接程序：`skills/02-构建Agent.md`
- 桌面 GUI 与安装包：`skills/03-构建GUI与安装包.md`
- 发版：`skills/04-发版与更新分发.md`
- 数据库：`skills/05-数据库维护.md`
- 移动端：`skills/06-移动端构建.md`
- Win7：`skills/07-构建Win7版.md`
- 文案：`skills/08-用户可见文案规范.md`
