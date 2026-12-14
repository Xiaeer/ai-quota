use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use quota_core::config::{default_fetched_pricing_path, default_ledger_path, load_config};
use quota_core::model::{
    CurrencyMode, DashboardViewModel, PricingDiffReport, ProviderId, ProviderView,
};
use quota_core::pricing::{
    apply_fetched_pricing_preview, preview_official_pricing_update, PricingCatalog,
};
use quota_core::providers::antigravity::{
    configure_agy_statusline, default_agy_settings_path, fmt_duration_short,
    handle_statusline_command, statusline_command,
};
use quota_core::{Ledger, QuotaEngine};

#[derive(Parser, Debug)]
#[command(
    name = "ai-quota-cli",
    version,
    about = "Unified local read-only Token & Quota CLI (Antigravity + Codex)"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// 输出单次快照（默认行为，保留标志兼容脚本）
    #[arg(long, global = true)]
    once: bool,

    /// 完整校验历史会话文件，包括大小和修改时间都未变化的文件
    #[arg(long)]
    verify: bool,

    /// 输出结构化 JSON（DashboardViewModel）
    #[arg(long, global = true)]
    json: bool,

    /// 筛选平台
    #[arg(long, value_enum, default_value_t = ProviderFilter::All, global = true)]
    provider: ProviderFilter,

    /// 币种模式覆盖
    #[arg(long, value_enum, global = true)]
    currency: Option<CliCurrency>,

    /// 临时指定 Codex 目录
    #[arg(long, global = true)]
    codex_home: Option<PathBuf>,

    /// 临时指定 Antigravity 实时快照文件
    #[arg(long, global = true)]
    live_file: Option<PathBuf>,

    /// 临时指定配置文件路径
    #[arg(long, env = "AI_QUOTA_CONFIG", global = true)]
    config: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// 供 agy statusLine 高频调用：极速读取 stdin JSON 更新本地快照（<10ms，零账本初始化）
    Statusline {
        #[arg(long)]
        quiet: bool,
    },

    /// 一键在 ~/.gemini/antigravity-cli/settings.json 配置或卸载 statusLine 桥接
    SetupStatusline {
        #[arg(long)]
        uninstall: bool,
        #[arg(long)]
        replace: bool,
        #[arg(long)]
        settings_path: Option<PathBuf>,
        #[arg(long)]
        command: Option<String>,
    },

    /// 查看当前生效模型单价，或手动检查/应用官方价格页更新
    Pricing {
        /// 手动向公开官方价格文档页发只读请求并展示 Diff 预览
        #[arg(long)]
        check_update: bool,

        /// 配合 --check-update 直接写入 ~/.ai-quota/pricing.fetched.toml
        #[arg(long)]
        apply: bool,
    },
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
enum ProviderFilter {
    All,
    Antigravity,
    Codex,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
enum CliCurrency {
    Both,
    Usd,
    Cny,
}

fn resolve_statusline_live_file(
    explicit: Option<PathBuf>,
    config_path: Option<&std::path::Path>,
) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return Ok(std::path::absolute(path)?);
    }
    let config = if config_path.is_some() {
        load_config(config_path)?.0.antigravity
    } else {
        quota_core::config::AntigravityConfig::default()
    };
    Ok(config.resolved_live_file())
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    // Fast path for agy statusLine hook: zero SQLite or transcript scan overhead
    if let Some(Command::Statusline { quiet }) = cli.command {
        let live_path = resolve_statusline_live_file(cli.live_file, cli.config.as_deref())?;
        let line = handle_statusline_command(&live_path, quiet)?;
        if !line.is_empty() {
            println!("{line}");
        }
        return Ok(());
    }

    if let Some(Command::SetupStatusline {
        uninstall,
        replace,
        settings_path,
        command,
    }) = cli.command
    {
        let target = settings_path.unwrap_or_else(default_agy_settings_path);
        let command = match (command, uninstall) {
            (None, false) => {
                let exe = std::env::current_exe()?;
                let config_path = cli
                    .config
                    .unwrap_or_else(quota_core::config::default_config_path);
                let live = resolve_statusline_live_file(cli.live_file, Some(&config_path))?;
                Some(statusline_command(&exe, &live)?)
            }
            (command, _) => command,
        };
        let msg = configure_agy_statusline(&target, command.as_deref(), !replace, uninstall)?;
        println!("{msg}");
        return Ok(());
    }

    let (mut cfg, cfg_path) = load_config(cli.config.as_deref())?;
    let fetched_path = default_fetched_pricing_path();

    if let Some(Command::Pricing {
        check_update,
        apply,
    }) = cli.command
    {
        let (catalog, warning) =
            PricingCatalog::load_available(&fetched_path, &cfg.pricing.overrides)?;
        if let Some(warning) = warning {
            eprintln!("{warning}");
        }
        if check_update {
            let report = preview_official_pricing_update(
                &catalog,
                cfg.pricing.custom_feed_url.as_deref(),
                Some(&fetched_path),
            );
            let output = apply_and_format_pricing_update(report, apply, &fetched_path, cli.json)?;
            println!("{output}");
            return Ok(());
        }

        let rows = catalog.effective_rows();
        if cli.json {
            println!("{}", serde_json::to_string_pretty(&rows)?);
        } else {
            println!(
                "生效价格表 (catalog_date: {}, 共 {} 项，单位 USD / 1M tokens):",
                catalog.catalog_date,
                rows.len()
            );
            println!(
                "{:<22} {:<10} {:<9} {:>8} {:>9} {:>9} {:>8}",
                "模型", "厂商", "来源", "输入", "缓存读", "缓存写", "输出"
            );
            for r in rows {
                println!(
                    "{:<22} {:<10} {:<9} {:>8.3} {:>9.3} {:>9.3} {:>8.3}",
                    r.model_id,
                    r.vendor,
                    r.source,
                    r.input_per_m,
                    r.cache_read_per_m,
                    r.cache_write_per_m,
                    r.output_per_m
                );
            }
        }
        return Ok(());
    }

    // Apply CLI overrides
    if let Some(c) = cli.currency {
        cfg.currency = match c {
            CliCurrency::Both => CurrencyMode::Both,
            CliCurrency::Usd => CurrencyMode::Usd,
            CliCurrency::Cny => CurrencyMode::Cny,
        };
    }
    if let Some(home) = cli.codex_home {
        cfg.codex.codex_home = Some(home);
    }
    if let Some(live) = cli.live_file {
        cfg.antigravity.live_file = Some(live);
    }
    match cli.provider {
        ProviderFilter::All => {}
        ProviderFilter::Antigravity => {
            cfg.antigravity.enabled = true;
            cfg.codex.enabled = false;
        }
        ProviderFilter::Codex => {
            cfg.antigravity.enabled = false;
            cfg.codex.enabled = true;
        }
    }

    let ledger = Ledger::open(&default_ledger_path())?;
    let mut engine = QuotaEngine::new(cfg, cfg_path, fetched_path, ledger)?;
    let (_, vm, _, _) = engine.refresh_once(cli.verify)?;

    if cli.json {
        println!("{}", serde_json::to_string_pretty(&vm)?);
    } else {
        print_text_snapshot(&vm);
    }
    Ok(())
}

fn print_text_snapshot(vm: &DashboardViewModel) {
    let roi = vm
        .combined
        .roi_multiplier
        .map(|r| format!(" · 折合月度回本 {r:.1}x"))
        .unwrap_or_default();
    println!(
        "AI Quota | 本周合计 {} | 缓存命中 {:.1}%{roi}",
        fmt_money(
            vm.combined.weekly_cost_usd,
            vm.combined.weekly_cost_cny,
            vm.currency
        ),
        vm.combined.overall_cache_hit_rate_pct
    );
    println!("{}", "-".repeat(72));

    for p in &vm.providers {
        if !p.enabled {
            continue;
        }
        print_provider_block(p, vm.currency);
        println!();
    }
}

fn reset_label(seconds: Option<i64>) -> String {
    match seconds {
        Some(s) if s > 0 => format!("重置 {}", fmt_duration_short(s)),
        Some(_) => "已到重置点".to_owned(),
        None => "重置时间未知".to_owned(),
    }
}

fn print_provider_block(p: &ProviderView, currency: CurrencyMode) {
    let tag = match p.provider {
        ProviderId::Antigravity => "[Antigravity]",
        ProviderId::Codex => "[Codex]",
    };
    let plan = p.plan_tier.as_deref().unwrap_or("-");
    println!("{tag} 套餐: {plan} | 状态: {:?}", p.freshness);

    if let Some(ref q5) = p.five_hour_quota {
        let rem = q5
            .remaining_percent
            .map(|v| format!("{v:.1}%"))
            .unwrap_or_else(|| "—".to_string());
        let rst = reset_label(q5.reset_in_secs);
        println!(
            "  5h 额度 : {rem:<7} ({rst}) | {}",
            q5.forecast.summary_text
        );
    }
    if let Some(ref qw) = p.weekly_quota {
        let rem = qw
            .remaining_percent
            .map(|v| format!("{v:.1}%"))
            .unwrap_or_else(|| "—".to_string());
        let rst = reset_label(qw.reset_in_secs);
        println!(
            "  周额度  : {rem:<7} ({rst}) | {}",
            qw.forecast.summary_text
        );
    }

    let cap = &p.capacity;
    let full_tok = cap
        .inferred_full_week_input_tokens
        .map(fmt_tokens)
        .unwrap_or_else(|| "—".to_string());
    let rem_tok = cap
        .inferred_remaining_input_tokens
        .map(fmt_tokens)
        .unwrap_or_else(|| "—".to_string());
    println!(
        "  容量摸底: 输入 {} · 缓存 {:.1}% · 满周估算 {} (剩余约 {})",
        fmt_tokens(cap.used_input_tokens),
        cap.cache_hit_rate_pct,
        full_tok,
        rem_tok
    );

    let nerf = &p.anti_nerf;
    let full_val = match (nerf.inferred_full_week_usd, nerf.inferred_full_week_cny) {
        (Some(u), Some(c)) => fmt_money(u, c, currency),
        _ => "—".to_string(),
    };
    println!(
        "  防降额  : 本周已用 {} | 满周 100% 估值 {} | {}",
        fmt_money(nerf.used_cycle_usd, nerf.used_cycle_cny, currency),
        full_val,
        nerf.note
    );

    let thr = &p.anti_throttle;
    let last_tps = thr
        .last_tps
        .map(|v| format!("{v:.1}"))
        .unwrap_or_else(|| "—".to_string());
    let mean_tps = thr
        .cycle_mean_tps
        .map(|v| format!("{v:.1}"))
        .unwrap_or_else(|| "—".to_string());
    let base_tps = thr
        .baseline_7d_tps
        .map(|v| format!("{v:.1}"))
        .unwrap_or_else(|| "—".to_string());
    println!(
        "  防限速  : {} ({}) | TPS 上次 {last_tps} / 均值 {mean_tps} / 7日基线 {base_tps} ({}/{}) [{:?}]",
        thr.primary_model,
        thr.service_tier.label(),
        thr.timed_samples,
        thr.total_requests,
        thr.status
    );
}

fn fmt_money(usd: f64, cny: f64, mode: CurrencyMode) -> String {
    match mode {
        CurrencyMode::Usd => format!("${usd:.2}"),
        CurrencyMode::Cny => format!("¥{cny:.2}"),
        CurrencyMode::Both => format!("${usd:.2} (¥{cny:.1})"),
    }
}

fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000_000 {
        format!("{:.2}B", n as f64 / 1e9)
    } else if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1e6)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct CliPricingCheckOutput {
    #[serde(flatten)]
    report: PricingDiffReport,
    applied: bool,
    applied_models: usize,
    fetched_pricing_path: PathBuf,
}

fn apply_and_format_pricing_update(
    report: PricingDiffReport,
    apply: bool,
    fetched_path: &std::path::Path,
    json_mode: bool,
) -> Result<String> {
    let changed_count = report
        .entries
        .iter()
        .filter(|e| e.status != "unchanged")
        .count();
    let applied_models = if apply && changed_count > 0 {
        if let (Some(toml_str), Some(version)) = (&report.proposed_toml, &report.file_version) {
            apply_fetched_pricing_preview(fetched_path, toml_str, version)?
        } else {
            0
        }
    } else {
        0
    };
    let applied = apply && applied_models > 0;

    if json_mode {
        let out = CliPricingCheckOutput {
            report,
            applied,
            applied_models,
            fetched_pricing_path: fetched_path.to_path_buf(),
        };
        return Ok(serde_json::to_string_pretty(&out)?);
    }

    let mut lines = Vec::new();
    lines.push("=== 官方价格页检查结果 ===".to_string());
    for src in &report.sources {
        let st = if src.ok { "OK" } else { "SKIP" };
        lines.push(format!(
            "  [{st}] {:<10} 解析 {} 个模型  {}",
            src.vendor,
            src.parsed_models,
            src.error.as_deref().unwrap_or(&src.url)
        ));
    }
    let changed: Vec<_> = report
        .entries
        .iter()
        .filter(|e| e.status != "unchanged")
        .collect();
    if changed.is_empty() {
        lines.push("当前已匹配模型价格均无变化。".to_string());
    } else {
        lines.push(format!("\n检测到 {} 项价格变更：", changed.len()));
        for e in &changed {
            let cur_str = e
                .current
                .as_ref()
                .map(|c| format!("${:.2}/${:.2}", c.input_per_m, c.output_per_m))
                .unwrap_or_else(|| "新增".to_string());
            lines.push(format!(
                "  - {:<20} {} -> ${:.2}/${:.2} (in/out per 1M)",
                e.model_id, cur_str, e.fetched.input_per_m, e.fetched.output_per_m
            ));
        }
        if applied {
            lines.push(format!(
                "\n已将 {} 项价格更新原子写入 {}",
                applied_models,
                fetched_path.display()
            ));
        } else if !apply {
            lines.push("\n如需应用上述更新，请加上 --apply 参数确认写入。".to_string());
        }
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use quota_core::pricing::{build_pricing_diff_report, parse_official_pricing_document};
    use tempfile::tempdir;

    #[test]
    fn reset_label_distinguishes_unknown_and_elapsed_reset_times() {
        assert_eq!(reset_label(None), "重置时间未知");
        assert_eq!(reset_label(Some(-1)), "已到重置点");
        assert!(reset_label(Some(80)).starts_with("重置 "));
    }

    #[test]
    fn pricing_check_update_apply_json_writes_fetched_toml() {
        let current = PricingCatalog::builtin_only();
        let html = r#"
            <table>
                <tr><th>Model</th><th>Input</th><th>Cached Input</th><th>Output</th></tr>
                <tr><td>GPT-6.2 Sol</td><td>$1.60</td><td>$0.08</td><td>$8.00</td></tr>
            </table>
        "#;
        let parsed = parse_official_pricing_document(
            "OpenAI",
            "https://developers.openai.com/api/docs/pricing",
            html,
            &current,
        );
        let report = build_pricing_diff_report(&current, vec![], parsed, 1_795_000_000_000);
        let dir = tempdir().unwrap();
        let fetched_path = dir.path().join("pricing.fetched.toml");

        let json_out = apply_and_format_pricing_update(report, true, &fetched_path, true).unwrap();
        assert!(
            fetched_path.is_file(),
            "apply --json must write pricing.fetched.toml"
        );
        let parsed_json: serde_json::Value = serde_json::from_str(&json_out).unwrap();
        assert_eq!(parsed_json["applied"], true);
        assert_eq!(parsed_json["appliedModels"], 1);
        assert!(parsed_json["entries"].is_array());
    }
}
