# macOS 原生桌面预览版

AI Quota 在 macOS 上用 GPUI 绘制胶囊、快查和主面板，用 AppKit 管理窗口、菜单栏和屏幕坐标。发布前还需要在 Mac 上编译、打包和验证交互。当前 Windows 安装包不受影响。

## 从源码构建

需要 macOS 13 或更新版本、完整的 Xcode 和 Metal 编译工具、Rust stable、Node.js 22 和 npm。在仓库根目录运行以下命令。

```bash
xcrun --sdk macosx metal --version
npm --prefix ui ci
bash scripts/package-macos.sh
```

如果 Xcode 提示缺少 Metal 工具链，请在 Xcode 的组件设置中安装 Metal Toolchain，再重试第一条命令。脚本根据当前终端的架构编译。在 Apple Silicon Mac 上使用原生终端可以构建 arm64 版。

| 构建环境 | DMG 输出目录 |
| --- | --- |
| Apple Silicon | `target/public-macos/arm64/` |
| Intel | `target/public-macos/x86_64/` |

每个目录会生成两个磁盘映像。文件名末尾的 `lite` 代表轻量版，包含胶囊、快查、菜单栏、热键和 CLI。`full` 代表完整版，增加原生主面板和本地只读 WebUI。两版都只打包 `ai-quota-gpui` 和 `ai-quota-cli` 两个可执行文件。脚本检查 CPU 架构、签名、CLI 版本和两版的界面资源差异。

脚本在签名前后检查两个程序中的本机路径。若只有桌面程序在签名前命中检查，脚本会改用 GPUI 的运行时着色器重建一次，避免预编译 Metal 文件携带构建路径。本次打包的后续构建沿用该模式，首次打开窗口可能稍慢。若重建后仍命中，或 CLI、签名后的程序命中，脚本会停止打包。路径检查日志仅显示文件名和路径类别。

### 本地验证

先运行自动化测试。最后一条命令需要登录图形桌面并可使用 Metal。它会在打包期间分别启动两版应用，使用临时目录，禁用数据源、热键、系统提醒和 WebUI，检查菜单栏和胶囊是否就绪，以及第二个进程是否自动退出。

```bash
cargo test --locked -p quota-core -p quota-cli -p quota-gpui
cargo test --locked -p quota-gpui --no-default-features
AI_QUOTA_SMOKE=1 bash scripts/package-macos.sh
```

[macOS 工作流](../.github/workflows/macos.yml)在推送 `feature/macos` 或向 `main` 发起拉取请求时分别运行两种架构的测试和打包，DMG 仅作为工作流产物保存 7 天。手动运行工作流时可选择启动检查。没有图形桌面或 Metal 设备的构建机请保留默认选项，并在实体 Mac 上运行启动检查。

### 签名和分发

默认使用临时签名，便于本地开发。下载的测试包可能被系统拦截。对外分发前应使用 Developer ID Application 证书签名，完成 [Apple 公证](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution) 并验证下载后的首次启动。脚本支持从本机钥匙串选择签名身份，不会上传文件或自动公证。

```bash
MACOS_SIGN_IDENTITY="Developer ID Application: 证书名称 (团队 ID)" bash scripts/package-macos.sh
```

## 安装与使用

1. 选择一个 DMG，将 `AI Quota.app` 拖到「应用程序」后启动。切换版本前从菜单栏退出，再替换应用。配置和账本默认保留在 `~/.ai-quota/`。
2. 左键点击菜单栏图标或按 `Option + Shift + Q` 打开快查。右键点击胶囊或菜单栏图标可以切换主题、调整胶囊或退出。完整版菜单还提供主面板和 WebUI。
3. 只用 Codex 时不需要配置 Antigravity。若要接入 `agy` 的实时额度，先将应用移到最终安装目录，再用完整版设置页或以下命令配置 `statusLine`。命令会修改 `~/.gemini/antigravity-cli/settings.json`，已有其他工具的配置时会提示冲突。

```bash
"/Applications/AI Quota.app/Contents/MacOS/ai-quota-cli" setup-statusline
```

移动应用前，可以给上面的命令追加 `--uninstall` 移除桥接。移动后再使用新路径配置。应用请求通知权限时可自行决定是否允许。如果登录启动需要授权，请在「系统设置 → 通用 → 登录项」中检查 AI Quota。

## 合并前在 Mac 上验证

- 在 Retina 和外接显示器之间拖动胶囊，检查尺寸、左右贴边、悬停展开与移出收起。拖到 Dock 和菜单栏附近，确认仍可右键操作。
- 用菜单栏和热键打开快查。切换全屏与桌面空间，检查隐藏、恢复和焦点。切换浅色、深色和跟随系统，检查面板标题栏。
- 完整版打开主面板，编辑草稿，关闭并等待窗口缓存到期，再重开检查草稿和位置。启动、浏览和停止 WebUI，确认仅监听本机。
- 换用轻量版，确认主面板和 WebUI 入口消失，已保存的 WebUI 选项不会启动服务。验证 CLI 仍能运行。
- 用已安装的应用测试登录启动、通知授权和拒绝授权。退出再启动，检查单实例锁已释放。
