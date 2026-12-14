# AI Quota

统一本地只读 **Antigravity (`agy`) + Codex** Token 用量、额度剩余与 API 等价估值监控平台。

下方的 WebUI 大盘截图和快查动图使用模拟数据。

![AI Quota 大盘，展示两个平台的额度、用量和 API 等效消耗趋势](docs/screenshots/dashboard.png)

- **单一 Rust 核心 (`crates/quota-core`)**：事件驱动增量监听（`750ms` 防抖 + `5s` 最小间隔 + `30s` 空闲兜底）、统一 SQLite 持久化账本（`~/.ai-quota/ledger.sqlite`）、声明式历史分段定价、四维决策引擎。
- **独立极速原生 CLI (`crates/quota-cli`)**：毫秒级冷启动承接 Antigravity 官方 `statusLine` 高频钩子，支持 `--once` / `--json` / 官方价格页 Diff 检查。
- **Windows 原生桌面端 (`crates/quota-gpui`)** 提供轻量版和完整版。两版都用 GPUI 渲染悬浮胶囊和快查弹窗，支持系统托盘、全局热键（`Alt+Shift+Q`）、吸边和全屏避让。完整版另含原生主面板和可选的本地只读 WebUI。WebUI 默认关闭，仅监听 `127.0.0.1`。

鼠标停在胶囊上片刻即可预览快查。移入弹窗后可按 `R` 刷新、按 `Esc` 关闭。鼠标移出两个窗口后，悬停打开的弹窗会收起。右键胶囊或托盘图标可切换主题、关闭「悬浮胶囊自动弹出快查」改用单击。

<img src="docs/screenshots/quick-view.gif" alt="鼠标悬停在胶囊上展开快查弹窗，移开后收起" width="420">

## 围绕四大核心决策设计

1. **计划使用时间**：5h 与周额度剩余百分比、精确重置倒计时、速率耗尽时间预测与 Windows 原生低额度提醒（每重置周期去重）。
2. **每周用量心里有底**：主模型输入 Token、缓存命中率，以及按当前周已用比例自动反推的「满周估算可用输入 / 剩余可用输入」。
3. **防暗改降额雷达**：永久归档历周 100% 满额 API 等价估值（`weekly_cycle_archive`），首屏对比近 4 周均值并附带缓存命中率变动提示，大盘提供历周演变图。
4. **防暗中限速监控**：对比模型近 7 天加权/P50/P90 TPS 基线，首屏嵌入最近 10 次请求迷你折线（Sparkline），大盘提供 TPS 时序曲线。

## 窗口内存管理

在完整版的原生主面板打开「价格表与设置」，找到「窗口内存管理」。主面板和快查首次打开时才创建窗口。隐藏后，在选定时间内重开会复用窗口。到期后释放窗口资源，在同一进程内重开仍保留页面状态和未保存的设置草稿。

| 窗口 | 默认值 | 可选延迟 |
| --- | --- | --- |
| 主面板 | 1 分钟 | 立即释放、15 秒、30 秒、1 分钟、3 分钟、5 分钟、永不释放 |
| 快查 | 3 分钟 | 立即释放、30 秒、1 分钟、3 分钟、5 分钟、10 分钟、永不释放 |

点击「保存设置并应用」后立即生效。已隐藏的窗口从原隐藏时间起算，若已超过新时限会立即释放。「永不释放」会将已创建的窗口保留到程序退出。浏览器 WebUI 的设置页只显示这两项当前值。详见[性能审查与复测](docs/PERFORMANCE.md)。

## 安全与只读红线

- **100% 纯本地只读**：不挂代理、不拦截协议、不注入进程、不读取 Google/OpenAI 鉴权凭证或 Cookie、不持久化对话正文或代码。
- 通过隔离的只读视图查询 `~/.codex/logs_2.sqlite` 和 WAL。常规采集不写出整库副本。仅遇到非空回滚日志时才在私有目录做恢复副本，同一临时目录下的实例共享每小时 256 MiB 的复制额度。退出时清理副本，异常退出后在下次启动时回收。
- 自动采集合并约 30 秒内的日志库变动。会话用量仍按原监听节奏更新。CLI 默认增量读取，桌面手动刷新或 `ai-quota-cli --verify` 可完整复核会话文件，适用于恢复备份后文件大小与修改时间都没变的情况。详见[硬盘读写实测](docs/DISK_IO.md)。
- 日常运行零网络请求；仅当手动点击「检查官方价格更新」时，向公开官方价格文档页发起只读 GET 并先弹出 Diff 预览，可识别的新模型会在预览中标为「新增」，经确认后才写入 `~/.ai-quota/pricing.fetched.toml`；关闭或取消不会写入。官网未单列缓存写入价时，预览沿用项目估算（输入价 × 1.25）。

## 本地价格覆盖

价格依次应用内置目录、`pricing.fetched.toml`、同目录的 `pricing.override.toml`、桌面设置写入 `config.toml` 的模型覆盖。后应用的层优先生效，已知模型别名归到同一个模型 ID。桌面会监听两个价格文件并重新计算，文件有错误时沿用可用价格。

```toml
[overrides."gpt-5.6-sol"]
inputPerM = 4.0
cacheReadPerM = 0.4
outputPerM = 24.0
```

桌面和 CLI 安装的 AGY 钩子会把已解析的 `antigravity.liveFile` 写入启动参数。更改这个路径后，可通过桌面设置或 `setup-statusline` 更新原有的 AI Quota 钩子。

## Windows x64 原生安装包

运行安装程序，在「选择安装版本」页选择需要的功能。

| 版本 | 安装内容 |
| --- | --- |
| 轻量版 | 胶囊、快查、托盘菜单和 CLI。保留主题、开机启动、手动刷新等常用操作，不含原生主面板、高级设置页或 WebUI。 |
| 完整版 | 包含轻量版的全部功能，另有原生主面板、价格表与设置，可右键胶囊或托盘图标启用 WebUI 并在浏览器打开。 |

首次安装或从没有版本选项的旧版升级时，默认选择完整版。之后升级会沿用上次选择。重新运行安装程序并选择原目录即可切换，保留配置和账本。轻量版会保留已有 WebUI 设置，但不会启动服务。换回完整版后该设置恢复生效。

静默安装时，`/S /LITE` 和 `/S /FULL` 分别指定轻量版和完整版，单独使用 `/S` 沿用默认选择。

安装完成页可勾选「创建桌面快捷方式」，默认不勾选。开始菜单始终提供程序入口。覆盖安装会保留已有的桌面快捷方式，静默安装不会新建桌面快捷方式。

若 AI Quota 或 CLI 正在运行，安装器会询问是否结束对应进程并继续。请先保存更改，或选择取消后自行退出。静默安装遇到占用会停止。安装器识别到旧版注册信息后会移除 `ai-quota-desktop.exe`，更新快捷方式和指向该程序的开机启动项。配置和账本继续保存在 `~/.ai-quota/`，系统中已有的 WebView2 不受影响。

### 从源码打包

在仓库根目录用 PowerShell 打包。构建机需要 Rust MSVC 工具链、Visual Studio C++ 生成工具和 Windows SDK、Node.js 22、NSIS 3 和 7-Zip。脚本支持从 PATH 或默认安装目录查找 NSIS 和 7-Zip，也能复用此前 Tauri 下载的 NSIS。

```powershell
# 首次构建或前端依赖变动时执行
npm.cmd --prefix ui ci

# 编译两种原生桌面端和 CLI，生成并校验一个 NSIS 安装包
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\package-windows.ps1
```

安装包位于 `target\public-nsis\x86_64-pc-windows-msvc\release\bundle\nsis\AI Quota_<版本号>_x64-setup.exe`。脚本从 Cargo 读取版本号，检查运行依赖，并解包校验 `ai-quota-gpui.exe` 和 `ai-quota-cli.exe` 与本次构建产物一致。仅安装所选版本的主程序和共用的 CLI。Antigravity 的 `statusLine` 钩子依赖 CLI 采集额度。只有完整版内嵌 WebUI 资源，两版均无需安装 Node.js 或 WebView2。

## 开发与构建命令

从仓库根目录运行以下 PowerShell 命令。

```powershell
# 1. 前端依赖与构建（React 19 + Tailwind CSS v4）
Push-Location ui
npm ci
npm run typecheck
npm run lint
npm run build
Pop-Location

# 2. Rust 全量单元测试、数值对拍回归与静态检查
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# 隔离桌面与 WebUI 联测（Windows、Node 22、Edge）
node tests/e2e/verify-desktop.mjs

# 3. 编译独立极速 CLI（用于 agy statusLine 钩子与终端速查）
cargo build --release -p quota-cli
.\target\release\ai-quota-cli.exe --once
.\target\release\ai-quota-cli.exe setup-statusline

# 4. 运行 Windows 原生端
# Cargo 会检查 WebUI 源码和产物指纹，按需重新构建 ui/dist。
cargo run --release -p quota-gpui
# 只运行轻量版时使用以下命令
cargo run --release -p quota-gpui --no-default-features
```

旧版 Tauri 桌面端源码保留在 `crates/quota-desktop`，仍参与 `--workspace` 全量测试。仅维护旧版时使用 `npx --prefix ui tauri dev` 或 `npx --prefix ui tauri build`。原生发布脚本只构建 GPUI 桌面端、CLI 和它们的依赖。
