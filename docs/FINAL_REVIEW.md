# AI Quota 三阶段最终审查

审查日期 2026-12-01，验证平台为 Windows x64。

## 0.1.1 修复与复验

**最终审查记录的 10 项 P1、5 项 P2 与 5 项代码质量改进均已收口。** Windows x64 NSIS 安装包版本升至 `0.1.1`。

| 编号 | 修复 | 复验 |
| --- | --- | --- |
| P1-01 | 留存只清理启用平台的当前作用域，用量和快照共用同一事务。 | 两种目录打开顺序都保留另一作用域已删除源日志的 30 天用量及 10 天快照。[scan.rs](../crates/quota-core/src/ledger/scan.rs#L158) · [refresh_regressions.rs](../crates/quota-core/tests/refresh_regressions.rs#L55) |
| P1-02 | 提交事务内比对扫描起点的作用域代次。冲突后重新规划，连续冲突时留待下一轮。 | 两个 SQLite 连接同时扫描原件和归档，后到的旧批次无法覆盖已提交的 30,000 Token 或较新的游标。源文件移除后历史仍存在。[scan.rs](../crates/quota-core/src/ledger/scan.rs#L71) · [codex.rs](../crates/quota-core/src/providers/codex.rs#L2475) |
| P1-03 | 手动刷新验证全部会话文件内容，自动扫描每平台每分钟轮换复核一个文件。 | Codex 和 AGY 的同长度、同修改时间改写均会替换旧事件。既有并发追加和截断回归通过。[mod.rs](../crates/quota-core/src/providers/mod.rs#L99) · [refresh_regressions.rs](../crates/quota-core/tests/refresh_regressions.rs#L119) · [parity_antigravity.rs](../crates/quota-core/tests/parity_antigravity.rs#L1100) |
| P1-04 | 生效价表和 Diff 以基准时刻选价。更新按时间轴插入并保留下一价格段，提交校验生效区间。 | 现价 $2、已排期 $9 的样本覆盖同日更新、时钟回拨、失效无价及反向区间拒绝。[pricing.rs](../crates/quota-core/src/pricing.rs#L340) · [pricing_history.rs](../crates/quota-core/tests/pricing_history.rs#L536) |
| P1-05 | 定价、覆盖增删与编辑共用模型规范 ID。未知自定义 ID 精确匹配或匹配日期后缀。 | `gpt-5.6` 与 `gpt-5.6-sol` 同价，未知后缀保持未定价。删除规范 ID 的覆盖也清理等价别名。[pricing.rs](../crates/quota-core/src/pricing.rs#L539) · [commands.rs](../crates/quota-desktop/src/commands.rs#L82) |
| P1-06 | 监听价格缓存及独立覆盖文件，发布重算后的桌面和 SSE 快照。解析失败时沿用可用目录并显示原因。 | 使用 CLI 共用的原子提交函数更新缓存，运行中的 Hub 自动推送新版。损坏及恢复样本核对了金额、版本与诊断。[watcher.rs](../crates/quota-core/src/watcher.rs#L175) · [refresh_regressions.rs](../crates/quota-core/tests/refresh_regressions.rs#L178) |
| P1-07 | 百分数字段按 0–100 处理，周期从显式标识或时长判断。 | 0%、1%、100% 与互补字段覆盖通过。滚动周仍是周桶，仅含倒计时的未知桶保持 Other。[antigravity.rs](../crates/quota-core/src/providers/antigravity.rs#L304) · [parity_antigravity.rs](../crates/quota-core/tests/parity_antigravity.rs#L1060) |
| P1-08 | 桌面与 CLI 安装命令均携带已解析的绝对 `--live-file` 路径，可识别带参数的自有钩子。 | 含空格的自定义路径完成安装配置、CLI 实际写入和卸载。既有第三方命令保护回归通过。[commands.rs](../crates/quota-desktop/src/commands.rs#L156) · [statusline.rs](../crates/quota-cli/tests/statusline.rs#L46) |
| P1-09 | AGY 快照写失败返回非零退出码及原因。 | CLI 验证成功写入、同名目录导致失败、恢复成功。[antigravity.rs](../crates/quota-core/src/providers/antigravity.rs#L193) · [statusline.rs](../crates/quota-cli/tests/statusline.rs#L26) |
| P1-10 | AGY 快照只序列化明确允许的统计字段，兼容加载旧快照。 | 嵌套虚拟敏感字段和旧版 `raw_quota` 均未进入新版快照文件。[antigravity.rs](../crates/quota-core/src/providers/antigravity.rs#L83) · [parity_antigravity.rs](../crates/quota-core/tests/parity_antigravity.rs#L1060) |
| P2-01 | 大盘记录滚动 7 天中下一条事件的过期点。 | 同一天、无文件变化、跨过边界 1 ms 后，滚动窗口的请求数由 1 变为 0。[watcher.rs](../crates/quota-core/src/watcher.rs#L298) · [refresh_regressions.rs](../crates/quota-core/tests/refresh_regressions.rs#L153) |
| P2-02 | Codex 隔离副本使用应用专属目录和进程租约，启动时回收已退出进程的副本。 | 子进程跳过析构退出后回收其副本，同时保留持有租约的副本和其它文件。WAL、回滚日志与原库零写入回归通过。[log_copy_spool.rs](../crates/quota-core/src/providers/codex/log_copy_spool.rs#L76) |
| P2-03 | WebUI 中间件校验 HTTP authority。仅接受本机标识及实际监听端口。 | 首页、用量、胶囊与 SSE 路由拒绝其它 Host 和错误端口，localhost 可用，写方法仍返回 405。[web_server.rs](../crates/quota-desktop/src/web_server.rs#L181) |
| P2-04 | 载入旧配置时把端口 0 规范为默认的 37821。 | 旧配置下可以修改并保存汇率，保存和再读端口一致。HTTP 集成测试继续使用临时端口。[config.rs](../crates/quota-core/src/config.rs#L334) · [refresh_regressions.rs](../crates/quota-core/tests/refresh_regressions.rs#L246) |
| P2-05 | 接入同目录的 `pricing.override.toml`。桌面设置的本地覆盖为最高优先级。 | 覆盖文件与配置走同一加载器，核对叠加、别名匹配和移除设置覆盖后的回退。[README.md](../README.md#本地价格覆盖) · [pricing_history.rs](../crates/quota-core/tests/pricing_history.rs#L614) |
| Q-01 | 分离账本迁移和带作用域的扫描事务。 | 升级、路径认领、游标纠正和隔离回归通过。[migrations.rs](../crates/quota-core/src/ledger/migrations.rs) · [scan.rs](../crates/quota-core/src/ledger/scan.rs) |
| Q-02 | 聚合返回纯计算结果和周归档更新，由引擎提交。价格预检直接使用纯计算结果。 | 周归档和防降额既有对拍通过，预检失败保留原价格文件。[aggregator.rs](../crates/quota-core/src/aggregator.rs#L191) |
| Q-03 | 追加只做一次前缀读取和验证。桌面配置锁读取和持久化进入阻塞任务。 | 50,000 条记录、12,977,588 字节的调试构建单次测量为追加 652.4 ms、整表投影 505.7 ms、配置保存 1.37 ms、加载 6.29 ms。该样本单独运行。[refresh_regressions.rs](../crates/quota-core/tests/refresh_regressions.rs#L263) · [desktop.rs](../crates/quota-desktop/src/desktop.rs#L297) |
| Q-04 | 从大盘页面壳提取设置草稿和价格交互。 | 设置、价格与浏览器只读态继续使用原 IPC 与 SSE 边界。[DashboardSettings.tsx](../ui/src/windows/DashboardSettings.tsx#L21) |
| Q-05 | 按价格、迁移、预测与采集拆分 Rust 回归，提交可重复运行的隔离联测脚本。 | 脚本用合成日志、独立应用 ID、临时 WebView2 与 Edge 配置及本机随机端口。[verify-desktop.mjs](../tests/e2e/verify-desktop.mjs) |

正常刷新保留了原有 5 秒自动刷新下限和空闲恢复策略。同元数据改写的立即复核可用手动刷新触发。新版临时副本带租约，可跨进程启动回收。已有旧格式 AGY 快照会在下一次成功写入时替换。

### 0.1.1 验证结果与安装包

| 验证 | 实测结果 |
| --- | --- |
| `npm run typecheck`、`npm run lint`、`npm run build` | 离线通过，打包重新构建得到相同的前端产物。 |
| `cargo check --workspace --locked --offline` | 通过。 |
| `cargo test --workspace --locked --offline` | 90 项回归全部通过。50,000 条记录的计时样本单独跑过。 |
| `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 通过，零警告。 |
| `node tests/e2e/verify-desktop.mjs` | 隔离 Tauri / Edge / CLI 联测成功。初始大盘用量为 1,360,000 输入 Token，等价金额 USD 0.7400012，汇率 6.8。缓存更新、IPC 应用、SSE 重连、隐藏窗口暂停推送与重开展示最新价格均通过。Edge 的 12 次请求均为本机 GET，浏览器异常 0 条。 |
| `tauri build --ci --bundles nsis` | 离线打包成功。解包核对 x64 GUI 主程序、x64 CLI、`0.1.1` 产品版本及当前大盘资源。包内 CLI 以临时设置和合成载荷实际执行钩子配置、读取、写入及卸载，输出 `周:1%`。 |

- 安装包为 8,884,151 字节，SHA-256 为 `4819BA938F71A53F012D8E8A2F40C59923BB7B2A3DF877AABE2473FA89DB9F39`。[AI Quota_0.1.1_x64-setup.exe](<../target/release/bundle/nsis/AI Quota_0.1.1_x64-setup.exe>)
- `Cargo.lock` 的 SHA-256 为 `7956DED48CE0F92270560E51F40F0306D3E6B84AC5D5696EA2CCB2BDCF5CEB8E`。安装包内主程序的 SHA-256 为 `0645C435517B7C936DD0ABEF517054534E9B7F79D4BCBE8E8F4BDA8038B19E06`，CLI 为 `0644E6E9CB9A4A96D2972C2C628B337599F5FB8D0A1E5055E85CE507CA7971EF`。
- 定价验收使用合成目录与 Diff。安装包验收覆盖构建、解包和包内程序的隔离运行，用户环境中的实装升级属于另一项验收。

## 0.1.0 历史审查记录

**最终验收暂未通过。P0 0 项，P1 10 项，P2 5 项，另有 5 项代码质量改进。** 现有 76 项 Rust 测试、前端检查和隔离桌面／浏览器联测均通过。新增用例复现了共享账本历史被跨作用域删除、较旧扫描覆盖较新提交、有效价格用错期间以及 AGY 额度误报。优先处理账本持久化和等价费用准确性。

审查覆盖第一阶段 core 与 CLI 的采集、定价、聚合，第二阶段 Tauri 状态与窗口联动，第三阶段设置、浏览器只读 WebUI、安装包。复现使用合成日志、临时配置、临时账本和本机随机端口。本次写入限于临时验证目录和本报告。以下记录保留 0.1.0 的原始复现证据与当时的代码位置。

## 审查版本与验证结果

工作目录无 Git 元数据，使用以下 SHA-256 作版本锚点。

| 文件 | SHA-256 |
| --- | --- |
| `Cargo.lock` | `F5F92CC30E8D719F06F23EB13631ABCCF9FAB13583F891F3BE6027E1429A241E` |
| `config/pricing.default.toml` | `15A006DE9BCBC6DB15C1550F710CD97BE211FAA7CD5DEDD166A4B5F970163639` |
| `AI Quota_0.1.0_x64-setup.exe` | `C2CFA8EC4A074CCF96C139DC0B2D3B6B1D2B552EFC139010BAB97667BB01A732` |

| 验证 | 结果 |
| --- | --- |
| `npm run typecheck`、`npm run lint`、`npm run build` | 离线通过。隔离副本从源码重建后，`ui/dist/.build-stamp` 与当前产物一致。 |
| `cargo check --workspace --locked` | 通过。 |
| `cargo test --workspace --locked` | **76/76 通过**。CLI 1 项，core 单元 5 项，AGY 对拍 13 项，Codex 对拍 49 项，监听联测 2 项，桌面端 6 项。包括 WAL、回滚日志、正常关闭临时副本及管理器关闭 SSE。 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过。 |
| Tauri 实际窗口与 Edge 只读大盘 | 同一合成日志的 1,360,000 输入 Token、当周等价费用 USD 0.7400012、汇率 6.8 一致。14/30 天、365 天、周环比、TPS 切换、会话排序搜索、历史价格明细、币种切换通过。浏览器的 12 次请求全是本机 GET。端口占用回退、SSE 关闭重连、时钟回拨、503 错误反馈、并发设置和价格覆盖也通过。 |
| Windows NSIS 安装包 | 静态检查确认 `ai-quota-desktop.exe` 和 `ai-quota-cli.exe` 同目录。独立发布版 CLI 用临时 AGY 快照执行专项复现。 |
| 专项复现 | 独立于上述 76 项基线。使用临时 Rust 探针、发布版 CLI 和一个暂停在提交前的测试钩子，验证以下异常结果。 |

工具链为 Rust/Cargo 1.97.1、Node 22.19.0、npm 11.6.0。官方价格场景使用合成 Diff，额度和隐私场景使用合成载荷。真实账号对拍、全屏与多显示器组合、系统 Toast 点击、自启和真实安装升级留作手工验收。安装包校验针对现有 x64 NSIS 产物。[PLAN.md:470](PLAN.md#verification-plan)

## P1 · 数据正确性、完整性和隐私

### P1-01 低留存配置会删除其它作用域的用量与快照

- **复现和影响**  在共享账本的 Codex 作用域 A 放入一条 30 天前、一条近期的事件，以及一条 10 天前的额度快照。只扫描目录 B，给该进程配置 15 天用量、8 天快照留存。B 本次没有新用量，A 的用量行仍从 2 条变 1 条，快照从 1 条变 0 条。原日志已清理时，A 的这部分历史无法重建。
- **定位**  CLI 的 `--config` 可切换留存配置，账本仍默认位于同一个数据目录。刷新调用全表 `prune`，两个 DELETE 仅按时间筛选。[main.rs:129](../crates/quota-cli/src/main.rs#L129) · [main.rs:204](../crates/quota-cli/src/main.rs#L204) · [watcher.rs:208](../crates/quota-core/src/watcher.rs#L208) · [ledger.rs:1574](../crates/quota-core/src/ledger.rs)
- **修复及验收**  划清数据目录与作用域的留存政策。若留存随作用域配置变化，清理时带上 provider 与 scope，确保禁用或无关作用域不被清理。加两种目录开启顺序的测试，并覆盖源文件已删除的历史。

### P1-02 较旧扫描批次可以覆盖较新提交

- **复现和影响**  两个 SQLite 连接扫描同一个合成 rollout。初始为 10,000 Token。较早扫描把 20,000 校验完，在提交前暂停。第二个扫描提交 30,000，再恢复第一个，账本退回 20,000。移除合成源文件后再扫，账本仍为 20,000。复现只在临时副本插入了暂停钩子。
- **定位**  源文件校验先于批次入库。删除替换、事件和游标写入本身是一个事务，冲突更新没有校验扫描起点的旧游标。CLI 与桌面实例各自拥有引擎锁。[codex.rs:2071](../crates/quota-core/src/providers/codex.rs#L2071) · [codex.rs:2236](../crates/quota-core/src/providers/codex.rs#L2236) · [ledger.rs:1136](../crates/quota-core/src/ledger.rs) · [ledger.rs:2152](../crates/quota-core/src/ledger.rs)
- **修复及验收**  在写事务内比较扫描所依据的旧游标或代次，并在冲突时重新规划整组。覆盖两连接的追加、截断和归档副本，并验证晚到批次无法倒退内容及游标。两种 Provider 共用的提交语义应一起测试。

### P1-03 同长度且保留修改时间的改写不会重扫

- **复现和影响**  首扫 10,000 Token，将 rollout 原地改为 20,000，保持字节数并恢复原文件修改时间。实测长度和修改时间完全相同，下一次采集返回 `changed=false`，账本仍是 10,000。保持元数据的恢复与改写会遗漏，手动刷新也走同一判断。
- **定位**  `LogFilePlan::new` 对身份、长度和毫秒级 mtime 相同的文件直接跳过，内容锚点仅在另一个分支比较。[mod.rs:100](../crates/quota-core/src/providers/mod.rs#L100) · [mod.rs:114](../crates/quota-core/src/providers/mod.rs#L114) · [mod.rs:384](../crates/quota-core/src/providers/mod.rs#L384)
- **修复及验收**  为强制刷新提供内容复核，并选用能识别实际变更的文件版本证据或有界复核策略。保留旧有增量与并发改写保证。以完全相同 mtime 的合成文件验证 Codex 和 AGY 都能替换旧事件、快照。

### P1-04 生效价表与 Diff 读取未来价，应用时还能破坏下个价格周期

- **复现和影响**  给合成模型设现价 `$2`、2027-01-01 起 `$9`。在 2026-12-01，事件计价使用 `$2`，生效表却报 `$9`。提议 `$9` 时 Diff 标记 `unchanged`。提议 `$5` 时生成了开始为 2027-01-01、结束为 2026-12-01 的反向区间。应用返回成功，2027-01-03 查询变成未定价。
- **定位**  `effective_rows` 取列表尾项，Diff 复用它。更新逻辑关闭最后一个开放期间，提交校验未拒绝反向区间。[pricing.rs:346](../crates/quota-core/src/pricing.rs#L346) · [pricing.rs:691](../crates/quota-core/src/pricing.rs#L691) · [pricing.rs:749](../crates/quota-core/src/pricing.rs#L749) · [pricing.rs:1227](../crates/quota-core/src/pricing.rs#L1227) · [pricing.rs:1285](../crates/quota-core/src/pricing.rs#L1285)
- **修复及验收**  生效表与 Diff 用同一基准时刻选取有效区间。按时间轴插入新价并保护后续已排期区间。提交前验证区间顺序和边界。覆盖未来定价、过期无价、同日多次更新与时钟回拨。

### P1-05 模型别名覆盖未作用于规范模型，并会误匹配其它模型

- **复现和影响**  内置目录把 `gpt-5.6` 声明为 `gpt-5.6-sol` 的别名。只为别名设置输入 `$3`，实测规范模型仍为 Standard `$4`、Fast `$8`。与之无关的 `gpt-5.6-fixture-unknown` 却获得 `$3`。对规范 ID 写入同一覆盖时，规范模型取 `$3`，陌生模型保持未定价。
- **定位**  覆盖查找按规范化字符串做精确键查找。已知别名在独立的目录规则里解析，增删改与目录使用的模型身份没有统一。[pricing.default.toml:381](../config/pricing.default.toml#L381) · [pricing.rs:253](../crates/quota-core/src/pricing.rs#L253) · [pricing.rs:545](../crates/quota-core/src/pricing.rs#L545) · [commands.rs:79](../crates/quota-desktop/src/commands.rs#L79)
- **修复及验收**  用目录的同一规范身份处理已知别名、保存、删除与计费。未知自定义 ID 保持明确的匹配范围。测试别名与规范 ID 的计费、档位、删除效果一致，且其它型号与未知后缀不被覆盖。

### P1-06 CLI 更新价格后，运行中的桌面与 WebUI 继续用旧价

- **复现和影响**  先启动 `WatchHub`，初始目录版本 `2026-11-29`。用 CLI 同一提交函数写入临时缓存。新加载器读到试验版本 `2026-11-01`，运行中的 Hub 手动刷新到 revision 2 仍报 `2026-11-29`。因此 CLI、桌面与 WebUI 对同一账本可出现不同金额和版本。
- **定位**  CLI 的提交只更新磁盘文件。桌面监听日志路径，手动刷新继续用引擎中的价格目录。[main.rs:132](../crates/quota-cli/src/main.rs#L132) · [main.rs:376](../crates/quota-cli/src/main.rs#L376) · [watcher.rs:109](../crates/quota-core/src/watcher.rs#L109) · [watcher.rs:150](../crates/quota-core/src/watcher.rs#L150) · [watcher.rs:612](../crates/quota-core/src/watcher.rs#L612)
- **修复及验收**  将缓存版本变化纳入桌面刷新。按同一校验与重算路径接受磁盘变更，失败时保留上一个可用目录并显示原因。用 CLI 写入后验证已打开的桌面、WebUI 和新 CLI 报同一版本与金额。

### P1-07 AGY 额度字段在低百分比和窗口名称上归一化错误

- **复现和影响**  发布版 CLI 输入 `remainingPercentage: 1` 时显示 `周:100%`，内部剩余分数为 1。等价的 `usedPercentage: 99` 得到剩余分数 0.01。另一个合成样本 `gemini_rolling_weekly` 被识别为 `five_hour`。这些输入可扭曲低额度提醒、耗尽判断与周统计。
- **定位**  剩余百分比只在大于 1 时除以 100。窗口识别先匹配 `rolling` 再匹配 `weekly`，无明确名称时用剩余时间估计周期。[antigravity.rs:287](../crates/quota-core/src/providers/antigravity.rs#L287) · [antigravity.rs:358](../crates/quota-core/src/providers/antigravity.rs#L358)
- **修复及验收**  按字段定义确定比例或百分数的单位。优先使用明确的周期标识，对无法判断的周期保留未知状态。用合成样本覆盖 0、1、100 及 fraction/percentage 互补字段，并验证临近重置时同一周桶不会切为 5 小时桶。

### P1-08 自定义 AGY 实时快照路径没有传给一键安装的钩子

- **触发和影响**  配置 `antigravity.liveFile` 指向自定义文件，再安装桌面桥接。引擎监听自定义文件，安装命令只包含 CLI 路径与 `statusline`。CLI 快速入口按 `--live-file`、环境变量或默认路径选输出位置，读取的配置与实际写入目标可分叉。设置会显示已配置，实时快照却不更新。证据为两个入口的源码对照。
- **定位**  Provider 取 `cfg.live_file`，桌面命令生成器未使用该值，CLI 读取分支在载入 TOML 之前。[antigravity.rs:667](../crates/quota-core/src/providers/antigravity.rs#L667) · [commands.rs:154](../crates/quota-desktop/src/commands.rs#L154) · [commands.rs:172](../crates/quota-desktop/src/commands.rs#L172) · [main.rs:46](../crates/quota-cli/src/main.rs#L46) · [main.rs:107](../crates/quota-cli/src/main.rs#L107)
- **修复及验收**  让桌面生成命令时携带同一个已解析的绝对路径，同时更新命令所有权判断，兼容含路径参数的自有钩子。模拟实际启动参数，确认写入与监听同一文件，卸载仍保护第三方钩子。

### P1-09 AGY 快照文件写入失败仍返回成功

- **复现和影响**  把 `--live-file` 指到一个同名目录，传入合法配额。发布版 CLI 仍输出额度且退出码为 0，目标快照文件没有生成。磁盘不可写、路径冲突或原子替换失败时，终端看起来正常而桌面保持旧快照。
- **定位**  快速入口丢弃 `save_live_quota` 的返回值，随后正常输出并返回成功。[antigravity.rs:173](../crates/quota-core/src/providers/antigravity.rs#L173) · [antigravity.rs:185](../crates/quota-core/src/providers/antigravity.rs#L185) · [main.rs:107](../crates/quota-cli/src/main.rs#L107)
- **修复及验收**  让失败可在 CLI 状态、错误输出或诊断中识别，兼顾高频调用的提示节制。测试目标为目录、成功后失去写权限、成功恢复三条路径。

### P1-10 AGY 持久化了整个原始 quota 子树

- **复现和影响**  用包含虚拟 `fixtureOnly` 标记的配额载荷运行发布版 hook，写入的 `live.json` 在 `raw_quota` 中保留了原始标记。整个 quota 下的未知字段都会落盘，超出统计所需的已知字段范围。
- **定位**  解析器克隆 `quota/quotas` 子树，快照序列化直接写整个结构。账本中的数值字段过滤属于后续路径。[antigravity.rs:74](../crates/quota-core/src/providers/antigravity.rs#L74) · [antigravity.rs:110](../crates/quota-core/src/providers/antigravity.rs#L110) · [antigravity.rs:219](../crates/quota-core/src/providers/antigravity.rs#L219) · [PLAN.md:25](PLAN.md#goal-description)
- **修复及验收**  新快照只存明确允许的统计字段，继续兼容读取旧文件。用嵌套未知字段做序列化断言。若清理旧快照，限于本项目管理的文件并保留已解析统计字段。

## P2 · 边界、生命周期和一致性

### P2-01 无新增日志时，滚动 7 天窗口过期后仍计入旧用量

- **复现和影响**  在同一自然日让唯一一条事件跨过 7 天边界，定时扫描仍报 1 次请求且 `changed=false`。强制重算后为 0。月度预测与 TPS 历史也使用滚动区间，可能继续显示已老化的记录。
- **定位与验收**  滚动 7 天的下界只在重建时计算，时间漂移条件关注自然日、快照、TPS 新鲜度等。加入滚动数据下一次越界时点或有界刷新策略。用固定时钟验证无新文件变动也能推进窗口。[watcher.rs:174](../crates/quota-core/src/watcher.rs#L174) · [watcher.rs:286](../crates/quota-core/src/watcher.rs#L286) · [aggregator.rs:382](../crates/quota-core/src/aggregator.rs#L382) · [aggregator.rs:469](../crates/quota-core/src/aggregator.rs#L469)

### P2-02 进程意外结束会留下完整的 logs_2.sqlite 副本

- **复现和影响**  子进程用仅含虚拟行的数据库创建隔离副本，父进程在副本打开后终止这个测试子进程。原库字节一致，临时副本及虚拟原始行仍存在。正常关闭时的清理已通过现有测试。
- **定位与验收**  私有副本依靠 `Drop` 清理，进程异常终止后缺少回收路径。为应用自身的临时副本设计可识别、可恢复的清理，避免误删另一个运行实例的副本，并保留对原库的只读约束。补异常退出、下次启动与多实例用例。[codex.rs:1259](../crates/quota-core/src/providers/codex.rs#L1259) · [codex.rs:1317](../crates/quota-core/src/providers/codex.rs#L1317)

### P2-03 WebUI 兼容任意 HTTP 请求主机标识

- **现状和影响**  服务只监听 `127.0.0.1`，请求层检查 GET 和响应缓存策略，未对 HTTP authority 作本机白名单验证。读取端点返回本地用量和会话摘要，值得在服务边界增加主机校验。证据为路由源码，安全验证范围限于本机请求。
- **定位与验收**  按服务器实际地址约束可接受主机标识，覆盖快照、SSE 和静态入口。保留原有 GET 约束与跨域设置。[web_server.rs:85](../crates/quota-desktop/src/web_server.rs#L85) · [web_server.rs:159](../crates/quota-desktop/src/web_server.rs#L159) · [web_server.rs:170](../crates/quota-desktop/src/web_server.rs#L170)

### P2-04 WebUI 对同一个 0 端口的启动与保存规则不同

- **复现和影响**  用 `webServer.enabled=true`、`port=0` 的临时 TOML 启动 Tauri，实测监听 56504，配置值仍为 0。只将汇率从 6.8 改到 6.82 并保存，IPC 返回端口必须在 1 至 65535 之间，汇率保持 6.8。不同入口对同一个值的判断会阻断后续无关设置保存。
- **定位与验收**  在载入和保存配置时统一产品端口校验或迁移规则，测试内部仍可直接用临时端口。增加旧 TOML 启动、修正与再次保存的回归。[config.rs:310](../crates/quota-core/src/config.rs#L310) · [desktop.rs:349](../crates/quota-desktop/src/desktop.rs#L349) · [desktop.rs:489](../crates/quota-desktop/src/desktop.rs#L489) · [web_server.rs:85](../crates/quota-desktop/src/web_server.rs#L85)

### P2-05 计划中的独立价格覆盖文件没有实际加载入口

- **触发和影响**  `PLAN.md` 将 `pricing.override.toml` 列为最高价格层。代码定义了路径函数，CLI 和桌面实际只将 `config.toml` 中的 `pricing.overrides` 传给价格目录。按计划中说明写独立文件，价格不会生效。
- **定位与验收**  统一实际支持的配置入口、迁移口径和文档。如果保留独立文件，明确它与 GUI 编辑配置的优先级并测试双入口一致性。[PLAN.md:339](../docs/PLAN.md#L339) · [config.rs:306](../crates/quota-core/src/config.rs#L306) · [watcher.rs:61](../crates/quota-core/src/watcher.rs#L61) · [main.rs:137](../crates/quota-cli/src/main.rs#L137)

## 代码质量

项目已有清楚的 core、CLI、桌面与浏览器边界。批量落库事务、快照广播、价格版本比较、包内 CLI 和前端指纹都有现成基础。专项回归数量够多，当前短板集中在两个写入者、两个配置入口及无新增日志时的跨模块不变量。建议先锁定行为，再在发生问题的边界做小范围重构。

| 编号 | 评估 | 改进与验收 |
| --- | --- | --- |
| Q-01 | `ledger.rs` 约 2,237 行，包含建表、旧账本认领、路径修复、查询与批次提交。历史迁移与实时存储规则混在同一实现里。[ledger.rs:69](../crates/quota-core/src/ledger.rs#L69) · [ledger.rs:516](../crates/quota-core/src/ledger.rs#L516) · [ledger.rs:818](../crates/quota-core/src/ledger.rs#L818) · [ledger.rs:1136](../crates/quota-core/src/ledger.rs) | 先分出迁移与运行时存储。把 provider/scope 和扫描前置条件放进同一个提交接口，优先用 P1-01 至 P1-03 约束重构后的行为。 |
| Q-02 | `build_provider_view` 约 690 行，同时取数、判断额度周期、估值、写周归档和组装视图。价格预览需靠 SQLite savepoint 撤销该写入。周归档 upsert 和留存清理还丢弃错误，诊断难以区分无样本与落库失败。[aggregator.rs:224](../crates/quota-core/src/aggregator.rs#L224) · [aggregator.rs:638](../crates/quota-core/src/aggregator.rs#L638) · [ledger.rs:58](../crates/quota-core/src/ledger.rs#L58) · [watcher.rs:208](../crates/quota-core/src/watcher.rs#L208) | 将归档更新决定与纯计算结果一并返回，由引擎层明确提交并记录错误。保留历史周归档、定价预览失败回退与防降额基线对拍。 |
| Q-03 | 大文件追加路径在规划时读一次既有前缀，提交前校验又读一遍。聚合重新加载全量留存事件，桌面配置状态在异步上下文中同步取引擎锁。本次确认了这些成本的调用路径，尚无性能阈值结论。[mod.rs:114](../crates/quota-core/src/providers/mod.rs#L114) · [mod.rs:289](../crates/quota-core/src/providers/mod.rs#L289) · [aggregator.rs:240](../crates/quota-core/src/aggregator.rs#L240) · [desktop.rs:253](../crates/quota-desktop/src/desktop.rs#L253) · [desktop.rs:289](../crates/quota-desktop/src/desktop.rs#L289) | 分别给大文件追加、全量聚合和配置读写加可复现实测。保持完整锚点校验和同作用域重扫语义，将阻塞的配置持久化移到适当执行边界。以实测定位优化点。 |
| Q-04 | `DashboardApp.tsx` 约 1,516 行，页面、筛选、设置草稿、价格操作和反馈仍集中一处。`DashboardAnalytics` 已有明确的数据展示边界。[DashboardApp.tsx:68](../ui/src/windows/DashboardApp.tsx#L68) · [DashboardApp.tsx:112](../ui/src/windows/DashboardApp.tsx#L112) · [DashboardAnalytics.tsx:87](../ui/src/components/DashboardAnalytics.tsx#L87) | 沿用专题模块的拆分方式，把设置与价格交互从页面壳提取。保留只读浏览器行为，优先为草稿冲突、错误反馈和权限差异建立独立测试界面。 |
| Q-05 | `parity_codex.rs` 约 4,824 行。Rust 对拍覆盖深，仓库里的前端脚本主要验证编译和 lint。本次实际 Tauri/Edge 联测使用临时脚本，改动后的关键 UI 与 IPC 契约缺少同样可重复的仓库内验证。[parity_codex.rs:1](../crates/quota-core/tests/parity_codex.rs#L1) · [package.json:6](../ui/package.json#L6) · [model.rs:704](../crates/quota-core/src/model.rs#L704) · [quota.ts:316](../ui/src/types/quota.ts#L316) | 按价格、扫描、迁移和预测拆分长期回归。保留一套使用合成日志、独立应用 ID 和随机端口的端到端测试，覆盖 CLI 写价到桌面推送、SSE 重连、窗口可见性与只读权限。 |

## 收口清单

- [x] P1-01 至 P1-03 的第二作用域、第二写入者与已删除源文件回归。
- [x] P1-04 至 P1-06 的时间轴定价及 CLI、桌面、WebUI 一致性验证。
- [x] P1-07 至 P1-10 的 AGY 额度、写入失败、自定义路径与字段落盘回归。
- [x] P2-01 至 P2-05 的边界回归与 Q-01 至 Q-05 的代码质量改进。
- [x] 全量回归、隔离端到端验证、0.1.1 打包及包内桌面程序、CLI 和前端产物核对。
