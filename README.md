# AI Quota

统一本地只读 **Antigravity (`agy`) + Codex** Token 用量、额度剩余与 API 等价估值监控平台。

下方的 WebUI 大盘截图和快查动图使用模拟数据。

![AI Quota 大盘，展示两个平台的额度、用量和 API 等效消耗趋势](docs/screenshots/dashboard.png)

- **单一 Rust 核心 (`crates/quota-core`)**：事件驱动增量监听（`750ms` 防抖 + `5s` 最小间隔 + `30s` 空闲兜底）、统一 SQLite 持久化账本（`~/.ai-quota/ledger.sqlite`）、声明式历史分段定价、四维决策引擎。
- **独立极速原生 CLI (`crates/quota-cli`)**：毫秒级冷启动承接 Antigravity 官方 `statusLine` 高频钩子，支持 `--once` / `--json` / 官方价格页 Diff 检查。
- **Tauri 2 桌面端 (`crates/quota-desktop` + `ui/`)**：系统托盘、全局热键（`Alt+Shift+Q`）、可吸边/全屏自动避让的悬浮迷你胶囊、Windows 11 毛玻璃快查弹窗、完整复盘大盘，以及默认关闭、严格绑定 `127.0.0.1` 的可选本地只读浏览器大盘（HTTP + SSE）。
- **Windows 原生桌面端 (`crates/quota-gpui`)** 使用 GPUI 渲染悬浮胶囊和快查弹窗。右键胶囊或托盘图标可切换主题、调整胶囊显示、启用本地只读 WebUI 并在浏览器打开大盘。两个桌面端共用本地配置和账本。

鼠标停在胶囊上片刻即可预览快查。移入弹窗后可按 `R` 刷新、按 `Esc` 关闭。鼠标移出两个窗口后，悬停打开的弹窗会收起。在大盘「价格表与设置」中关闭「鼠标悬停时打开快查弹窗」并保存即可改用单击。

<img src="docs/screenshots/quick-view.gif" alt="鼠标悬停在胶囊上展开快查弹窗，移开后收起" width="420">

## 围绕四大核心决策设计

1. **计划使用时间**：5h 与周额度剩余百分比、精确重置倒计时、速率耗尽时间预测与 Windows 原生低额度提醒（每重置周期去重）。
2. **每周用量心里有底**：主模型输入 Token、缓存命中率，以及按当前周已用比例自动反推的「满周估算可用输入 / 剩余可用输入」。
3. **防暗改降额雷达**：永久归档历周 100% 满额 API 等价估值（`weekly_cycle_archive`），首屏对比近 4 周均值并附带缓存命中率变动提示，大盘提供历周演变图。
4. **防暗中限速监控**：对比模型近 7 天加权/P50/P90 TPS 基线，首屏嵌入最近 10 次请求迷你折线（Sparkline），大盘提供 TPS 时序曲线。

## 安全与只读红线

- **100% 纯本地只读**：不挂代理、不拦截协议、不注入进程、不读取 Google/OpenAI 鉴权凭证或 Cookie、不持久化对话正文或代码。
- 只读复制 `~/.codex/logs_2.sqlite` 及所需的 WAL 或回滚日志，SQLite 仅打开隔离副本。下次启动会回收已退出实例的新版临时副本。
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

## 开发与构建命令

从仓库根目录运行以下 PowerShell 命令。

```powershell
# 1. 前端依赖与构建（React 19 + Tailwind CSS v4）
Push-Location ui
npm install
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

# 4. 运行或打包 Tauri 2 桌面端
npx --prefix ui tauri dev
npx --prefix ui tauri build

# 5. Windows 原生端（首次运行前在 ui 下执行 npm ci）
# Cargo 会检查 WebUI 源码和产物指纹，按需重新构建 ui/dist。
cargo run --release -p quota-gpui
```

桌面打包会编译并携带 `ai-quota-cli`。Windows 安装后，CLI 与桌面程序位于同一目录。
