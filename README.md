<p align="center">
  <img src="crates/quota-desktop/icons/128x128.png" width="80" alt="">
</p>

<h1 align="center">AI Quota</h1>

<p align="center">
  在桌面随时查看 <strong>Codex</strong> 和 <strong>Antigravity</strong>（agy）的剩余额度、重置时间和 Token 用量。
</p>

<p align="center">
  <a href="https://github.com/Xiaeer/ai-quota/releases">下载 Windows x64 安装包</a> ·
  <a href="docs/macos.md">macOS 构建预览</a> ·
  <a href="#quick-start">快速上手</a> ·
  <a href="#cli">命令行</a> ·
  <a href="#build">从源码打包</a> ·
  <a href="LICENSE">MIT 许可证</a>
</p>

鼠标停在**悬浮胶囊**上即可展开快查，无需离开编辑器。想复盘每周用量、缓存命中率和输出速度，可以打开完整版的**原生主面板**或浏览器里的只读 WebUI。

![完整版 WebUI 总览，展示两个平台的剩余额度和近 30 天 API 等价用量趋势](docs/screenshots/dashboard.png)

> 大盘截图和快查动图均使用模拟数据。界面中的金额按模型 API 单价折算，用于比较用量，不代表订阅账单或实际扣费。

<a name="quick-start"></a>

## Windows 快速上手

### 1. 选择安装版本

在 [GitHub Releases](https://github.com/Xiaeer/ai-quota/releases) 的 **Assets** 中选择 `AI Quota_<版本号>_x64-setup.exe`。从 **0.1.19** 起，同一个安装包提供两种选择。两版均无需另装 Node.js 或 WebView2。

| 使用场景 | 选择 | 包含的功能 |
| --- | --- | --- |
| 写代码时只想瞄一眼剩余额度 | **轻量版** | 胶囊、快查、托盘菜单、全局热键和 CLI |
| 还想看历史趋势、会话明细或调整价格 | **完整版**（默认） | 轻量版全部功能，另含原生主面板、高级设置和可选 WebUI |

安装器只安装所选版本的主程序和共用的 CLI。以后想切换版本，重新运行安装包并选择原目录即可，配置和账本都会保留。

### 2. 接入你使用的平台

**Codex** 无需额外配置即可读取默认目录 `~/.codex`。设置了 `CODEX_HOME` 时会优先使用该目录。完整版还可在「价格表与设置」中指定「Codex 日志根目录」，优先级最高。选择包含 `sessions` 的目录即可。

**Antigravity** 的实时额度来自 `agy` 的 `statusLine`。只用 Codex 可以跳过这一步。

- **完整版**打开「价格表与设置」→「Antigravity statusLine 实时额度桥接」→「一键配置 statusLine」。
- **轻量版**在 PowerShell 中运行下方命令。自定义安装目录时，将路径换成实际的 CLI 路径。

```powershell
& "$env:LOCALAPPDATA\AI Quota\ai-quota-cli.exe" setup-statusline
```

配置会更新 `~/.gemini/antigravity-cli/settings.json`。如果已有其他工具的 `statusLine`，AI Quota 会提示冲突并保留原配置。配置成功后，等 `agy` 下一次调用 `statusLine` 即可看到新快照。

### 3. 打开快查

| 操作 | 方法 |
| --- | --- |
| 查看额度 | 鼠标停在胶囊上，或按默认热键 <kbd>Alt</kbd> + <kbd>Shift</kbd> + <kbd>Q</kbd> |
| 刷新或关闭 | 将鼠标移入快查，按 <kbd>R</kbd> 刷新，按 <kbd>Esc</kbd> 关闭 |
| 改用单击打开 | 右键胶囊或托盘图标，取消勾选「悬浮胶囊自动弹出快查」 |
| 更换主题、显示 TPS、设置开机启动 | 右键胶囊或托盘图标，选择对应菜单项 |
| 打开主面板 | 完整版右键菜单 →「打开主面板」 |
| 在浏览器查看 | 完整版右键菜单 →「启用本地只读 WebUI」→「在浏览器打开只读面板」 |

<p align="center">
  <img src="docs/screenshots/quick-view.gif" alt="鼠标悬停在胶囊上展开快查，移开后自动收起" width="400">
</p>

## 怎么看这些数字

| 关注的问题 | 看哪里 | 如何理解 |
| --- | --- | --- |
| 额度能撑到重置吗？ | 额度卡片 | 查看平台提供的 5 小时或周额度、重置倒计时和耗尽预测。样本不足时暂不预测。 |
| 这周还能输入多少 Token？ | 容量 | 根据本周输入量和已用额度比例估算。模型选择、缓存命中率变化都会影响结果。 |
| 同样的周额度能做多少工作？ | 防降额 | 将本周满额估值与近 4 周基线对比，结合缓存命中率和模型构成判断变化。 |
| 最近输出变慢了吗？ | 防限速 | 查看最近 10 次请求的每秒输出 Token 数（TPS），与同一模型、同一服务档位近 7 天的基线对比。 |

完整版的「防降额 & 防限速」页提供历周估值和近 7 天 TPS 曲线，可对照中位数（P50）和第 90 百分位数（P90）排查波动。单次波动无法证明平台调整了额度或限速。

## 常见问题

**如何在额度快用完时收到通知？**

在完整版的「价格表与设置」中找到「Windows 系统提醒」，设置低额度阈值，也可以打开「提前耗尽提醒」。

**为什么 Codex Pro 只显示周额度？**

AI Quota 按本地快照识别额度窗口。Pro 系列最新快照只报告周额度时，旧的 5 小时窗口会隐藏。后续快照重新提供有效的 5 小时额度时，界面会恢复显示。修改订阅月费不会改变窗口判断。

**为什么显示「旧快照」或「旧窗口」？**

「旧快照」表示额度已有一段时间未更新，「旧窗口」表示该额度周期已结束。先在对应平台产生活动，再右键选择「立即刷新本地日志」。刷新只能重新读取本地记录，最新额度仍需等待平台写入。

**找不到胶囊怎么办？**

从系统托盘右键菜单确认已勾选「显示悬浮胶囊」。默认开启全屏避让，退出全屏后再查看。也可以直接用热键打开快查。

<details>
<summary><strong>如何升级、切换版本或静默安装？</strong></summary>

升级默认沿用上次选择。首次安装或从没有版本选项的旧版升级时，默认选中完整版。切到轻量版后，程序保留 WebUI 设置，但不会启动服务。切回完整版后该设置恢复生效。

- 开始菜单始终提供入口。「创建桌面快捷方式」默认不勾选，覆盖安装会保留已有快捷方式。
- 安装前建议保存设置并从托盘退出。遇到程序占用时，安装器会询问是否结束对应进程。静默安装遇到占用会停止。
- `/S /LITE` 安装轻量版，`/S /FULL` 安装完整版，`/S` 沿用默认选择。静默安装不会新建桌面快捷方式。
- 从旧版 Tauri 升级时，安装器识别旧版注册信息后会移除 `ai-quota-desktop.exe`，迁移快捷方式和开机启动项，保留系统已有的 WebView2。

</details>

## 数据与隐私

日常统计在本机完成，无需提供 API Key 或登录凭证。AI Quota 只读访问平台日志，不代理网络流量，不读取账号 Cookie，也不把对话正文或代码写入用量账本。

| 默认位置 | 用途 |
| --- | --- |
| `~/.ai-quota/config.toml` | 桌面偏好、数据源、订阅费用和价格覆盖 |
| `~/.ai-quota/ledger.sqlite` | 用量记录、额度快照、会话标识和统计历史 |
| `~/.ai-quota/performance/ai-quota-YYYY-MM-DD.csv` | 可选的桌面进程性能记录，默认关闭 |
| `~/.gemini/agy-quota-live.json` | Antigravity 的 `statusLine` 写入的实时额度快照 |

`~` 代表当前用户的主目录。完整版的 WebUI 默认关闭，启用后只监听 `127.0.0.1`。手动检查官方价格时，程序会访问公开价格文档，桌面端先显示差异，确认后才保存。

> **反馈问题时请先脱敏。** 账本、配置、CLI 的 JSON 输出和截图可能包含本地路径、会话标识、套餐及用量。请只分享复现问题所需的片段。

<details>
<summary>怎样在退出或重启后查看 AI Quota 的读写量？</summary>

从 0.1.24 起，右键托盘图标，勾选「本地性能记录（每 5 分钟）」。完整版也可以在「价格表与设置」中开启「本地性能记录」并保存。开关会随配置保留。开启后只记录 AI Quota 桌面进程的计数器和运行标识，文件留在本机，不含会话内容、文件路径或账号信息。

在 Windows 资源管理器地址栏输入 `%USERPROFILE%\.ai-quota\performance` 即可查看每日 CSV。如果设置了 `AI_QUOTA_DATA_DIR`，请打开该目录下的 `performance` 子目录。程序按本地日期追加记录，开启时及跨日后保留最近 30 个自然日。关闭后停止采样，已有记录保留到再次开启时按日期清理。

- 每 5 分钟记录一次。正常退出和关闭记录时会补记最后一段。强制结束、断电或重启时可能缺少最后一段，已保存的记录可在下次开机后查看。
- 按 `version`、`pid` 和 `session_start` 区分各次运行。将各行的 `read_bytes`、`write_bytes` 分别相加即可得到记录期间的读写总量。`startup` 包含程序启动以来的初始读写量，中途开启时的 `enabled` 行从零起算。
- Windows 统计进程逻辑 I/O，可能包含缓存命中和其他设备的读写，不能据此推算 SSD 实际写入量。macOS 使用系统提供的进程磁盘 I/O 计数。每行的 `elapsed_ms` 为采样间隔，`cpu_percent` 为该时段按可用逻辑处理器数折算的平均 CPU 占用率，首行留空。`resident_bytes` 为采样时的驻留内存。

</details>

<details>
<summary>Codex 日志的读取频率与临时文件</summary>

桌面端按约 30 秒合并 Codex 日志库变更，会话用量单独增量更新。常规采集直接只读访问 `logs_2.sqlite` 和 WAL。仅遇到非空回滚日志时才创建私有恢复副本，同一用户和临时目录下的进程共享每小时 256 MiB 的复制额度。详见[日志库读写实测](docs/DISK_IO.md)。

从 0.1.21 起，Codex 和 Antigravity 的大型单文件会话连续追加时，桌面端会复用上次的 SHA-256 状态，校验旧文件的五个位置和全部新增完整记录。若追加时还修改了未抽查的历史内容，统计可能暂时沿用旧值。下次完整巡检（默认约 30 秒）会复核待确认文件。没有待确认变更的旧文件会按大小轮流复核。还原备份后，可用「立即刷新本地日志」或 `ai-quota-cli --verify` 立即完整校验。详见[0.1.21 读取量对比](docs/DISK_IO-0.1.21.md)。

从 0.1.23 起，后台监听按平台更新统计。请求移出 5 小时或近 7 天窗口时，程序优先用内存中的近期数据更新用量、模型分组和 TPS 基线。每个平台最多缓存 8,192 条近期请求，超出范围的窗口从账本重新计算。监听器还会按需使用约 32 MiB 的 SQLite 页面缓存。跨日、修改价格或手动完整刷新时，程序会重新核算统计。升级无需清空账本。

</details>

<a name="cli"></a>

## 命令行

两个版本都附带 `ai-quota-cli.exe`。在安装目录打开 PowerShell，按需运行以下命令。

```powershell
# 查看当前额度和用量
.\ai-quota-cli.exe --once

# 只采集 Codex，输出 JSON
.\ai-quota-cli.exe --provider codex --json

# 只采集 Antigravity，以人民币显示估值
.\ai-quota-cli.exe --provider antigravity --currency cny

# 查看当前生效的模型单价
.\ai-quota-cli.exe pricing
```

<details>
<summary>完整复核、价格更新与 Antigravity 桥接</summary>

| 命令 | 用途 |
| --- | --- |
| `.\ai-quota-cli.exe --verify` | 完整复核历史会话，适用于恢复备份后文件大小与修改时间都没变的情况 |
| `.\ai-quota-cli.exe pricing --check-update` | 联网检查官方价格，仅预览差异 |
| `.\ai-quota-cli.exe pricing --check-update --apply` | 重新检查并直接保存价格更新 |
| `.\ai-quota-cli.exe setup-statusline` | 配置或更新 AI Quota 的 `statusLine` |
| `.\ai-quota-cli.exe setup-statusline --uninstall` | 移除 AI Quota 的 `statusLine` |

如果修改了 `antigravity.liveFile`，请重新配置桥接，更新调用参数中的快照路径。卸载程序前可先执行上面的移除命令，或在完整版设置中选择「卸载桥接」。

</details>

## 窗口内存管理

主面板和快查首次打开时才创建。隐藏后，主面板默认保留 **1 分钟**，快查默认保留 **3 分钟**。在此期间重开可复用窗口。到期释放资源后，同一进程内仍能恢复页面状态和未保存的设置草稿。

<details>
<summary>调整释放时间与查看性能实测</summary>

在完整版「价格表与设置」→「窗口内存管理」中选择延迟，点击「保存设置并应用」。已隐藏的窗口从原隐藏时间开始计时，超过新时限会立即释放。WebUI 仅显示当前值。

| 窗口 | 可选延迟 |
| --- | --- |
| 主面板 | 立即释放、15 秒、30 秒、1 分钟、3 分钟、5 分钟、永不释放 |
| 快查 | 立即释放、30 秒、1 分钟、3 分钟、5 分钟、10 分钟、永不释放 |

选择「永不释放」后，已创建的窗口会保留到程序退出。详见[窗口内存与性能实测](docs/PERFORMANCE.md)和 [0.1.20 日志扫描与聚合实测](docs/PERFORMANCE-0.1.20.md)。

</details>

## 本地价格覆盖

完整版可以在「价格表与设置」里修改模型单价。两版也都支持手动编辑 `~/.ai-quota/pricing.override.toml`。

<details>
<summary>查看 TOML 示例与价格优先级</summary>

以下示例以美元计价，各项单价对应每百万 Token。

```toml
[overrides."gpt-5.6-sol"]
inputPerM = 4.0
cacheReadPerM = 0.4
outputPerM = 24.0
```

同一模型的价格按以下顺序取值，排在前面的优先。

1. `config.toml` 中的 `pricing.overrides`，包括通过原生主面板保存的覆盖。
2. 手动维护的 `pricing.override.toml`。
3. 检查官方价格并应用后生成的 `pricing.fetched.toml`。
4. [内置价格表](config/pricing.default.toml)。

已知模型别名会归到同一模型 ID。桌面端监听两个独立价格文件的变化并重新计算，文件有错误时沿用可用价格。官方文档未单列缓存写入价时，预览按输入单价的 1.25 倍估算。

</details>

<a name="build"></a>

## 从源码打包

### Windows x64

构建需要 Rust MSVC 工具链、Visual Studio C++ 生成工具、Windows SDK、Node.js 22、NSIS 3 和 7-Zip。在仓库根目录打开 PowerShell。

```powershell
# 首次构建或前端依赖变更后执行
npm.cmd --prefix ui ci

# 构建轻量版、完整版和 CLI，生成一个安装包并校验
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\package-windows.ps1
```

输出文件为 `target\public-nsis\x86_64-pc-windows-msvc\release\bundle\nsis\AI Quota_<版本号>_x64-setup.exe`。

[打包脚本](scripts/package-windows.ps1)从 Cargo 读取版本号，检查运行依赖并解包核对两份桌面程序及 CLI。脚本会从 PATH 或默认安装目录查找 NSIS 和 7-Zip，也支持复用 Tauri 已下载的 NSIS。

### macOS 原生版（预览）

在 macOS 13 及以上的 Mac 上安装完整 Xcode、Metal 工具链、Rust stable 和 Node.js 22，然后在仓库根目录运行以下命令。

```bash
npm --prefix ui ci
bash scripts/package-macos.sh
```

脚本按当前 Mac 的架构分别生成轻量版和完整版 DMG，输出到 `target/public-macos/`。预览版仍需 Mac 实机验证。安装、签名、CLI 路径和验收步骤见 [macOS 构建指南](docs/macos.md)。

<details>
<summary>开发运行、测试与项目结构</summary>

| 目录 | 职责 |
| --- | --- |
| [quota-core](crates/quota-core) | 日志采集、SQLite 账本、额度预测和定价 |
| [quota-gpui](crates/quota-gpui) | 原生胶囊、快查、主面板、托盘或菜单栏、热键及平台适配 |
| [quota-cli](crates/quota-cli) | 命令行查询和 Antigravity `statusLine` |
| [ui](ui) | React 19 和 Tailwind CSS 4 编写的只读 WebUI |

完成前端依赖安装后，在仓库根目录按需执行。Cargo 会检查 WebUI 源码与构建产物，按需重建 `ui/dist`。

```powershell
# 构建 CLI，供同目录的桌面程序配置 statusLine
cargo build --release --locked -p quota-cli

# 运行完整版
cargo run --release --locked -p quota-gpui

# 若要运行轻量版，改用这一条
cargo run --release --locked -p quota-gpui --no-default-features
```

```powershell
# 前端检查与构建
npm.cmd --prefix ui run typecheck
npm.cmd --prefix ui run lint
npm.cmd --prefix ui run build

# Rust 工作区和轻量版测试
cargo test --locked --workspace
cargo test --locked -p quota-gpui --no-default-features
cargo clippy --locked --workspace --all-targets -- -D warnings

# 原生窗口生命周期测试，需要 Windows 图形桌面
cargo test --locked -p quota-gpui gpui_windows_lifecycle_smoke -- --ignored --nocapture
```

旧版 [Tauri 桌面端](crates/quota-desktop)仍参与工作区测试，原生安装包不包含该程序。维护旧版时可执行 `npm.cmd --prefix ui run tauri -- dev` 或 `npm.cmd --prefix ui run tauri -- build`。旧版桌面端与 WebUI 的隔离联测使用 `node tests/e2e/verify-desktop.mjs`，需要 Windows、Edge 和已缓存的构建依赖。

</details>
