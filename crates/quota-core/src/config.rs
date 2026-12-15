use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::CurrencyMode;

pub const DEFAULT_USD_TO_CNY: f64 = 7.25;
pub const DEFAULT_WEB_PORT: u16 = 37821;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AppConfig {
    pub currency: CurrencyMode,
    pub usd_to_cny: f64,
    pub usage_retention_days: u32,
    pub snapshot_retention_days: u32,
    pub antigravity: AntigravityConfig,
    pub codex: CodexConfig,
    pub alerts: AlertConfig,
    pub desktop: DesktopConfig,
    pub web_server: WebServerConfig,
    pub pricing: PricingConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            currency: CurrencyMode::Both,
            usd_to_cny: DEFAULT_USD_TO_CNY,
            usage_retention_days: 90,
            snapshot_retention_days: 14,
            antigravity: AntigravityConfig::default(),
            codex: CodexConfig::default(),
            alerts: AlertConfig::default(),
            desktop: DesktopConfig::default(),
            web_server: WebServerConfig::default(),
            pricing: PricingConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AntigravityConfig {
    pub enabled: bool,
    pub plan: String, // "pro" | "ultra" | "plus" | "free" | "custom"
    pub custom_monthly_usd: Option<f64>,
    pub five_hour_budget_usd: Option<f64>,
    pub weekly_budget_usd: Option<f64>,
    pub cli_dir: Option<PathBuf>,
    pub app_dir: Option<PathBuf>,
    pub extra_dirs: Vec<PathBuf>,
    pub live_file: Option<PathBuf>,
}

impl Default for AntigravityConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            plan: "pro".to_string(),
            custom_monthly_usd: None,
            five_hour_budget_usd: None,
            weekly_budget_usd: None,
            cli_dir: None,
            app_dir: None,
            extra_dirs: Vec::new(),
            live_file: None,
        }
    }
}

impl AntigravityConfig {
    pub fn resolved_live_file(&self) -> PathBuf {
        let file = self
            .live_file
            .clone()
            .or_else(|| {
                std::env::var_os("AGY_QUOTA_LIVE_FILE")
                    .filter(|value| !value.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(default_live_quota_path);
        std::path::absolute(&file).unwrap_or(file)
    }

    pub fn monthly_subscription_usd(&self) -> f64 {
        match self.plan.trim().to_ascii_lowercase().as_str() {
            "ultra" => 249.99,
            "pro" => 19.99,
            "plus" => 9.99,
            "free" => 0.0,
            "custom" => self.custom_monthly_usd.unwrap_or(19.99).max(0.0),
            _ => 19.99,
        }
    }

    pub fn fallback_five_hour_budget_usd(&self) -> f64 {
        if let Some(custom) = self.five_hour_budget_usd.filter(|v| *v > 0.0) {
            return custom;
        }
        match self.plan.trim().to_ascii_lowercase().as_str() {
            "ultra" => 80.0,
            "pro" => 15.0,
            "plus" => 8.0,
            "free" => 2.0,
            _ => (self.monthly_subscription_usd() * 0.75).max(5.0),
        }
    }

    pub fn fallback_weekly_budget_usd(&self) -> f64 {
        if let Some(custom) = self.weekly_budget_usd.filter(|v| *v > 0.0) {
            return custom;
        }
        match self.plan.trim().to_ascii_lowercase().as_str() {
            "ultra" => 350.0,
            "pro" => 60.0,
            "plus" => 30.0,
            "free" => 8.0,
            _ => (self.monthly_subscription_usd() * 3.0).max(20.0),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CodexConfig {
    pub enabled: bool,
    pub plan: String, // "plus" | "pro" | "team" | "free" | "custom"
    pub custom_monthly_usd: Option<f64>,
    pub codex_home: Option<PathBuf>,
    pub idle_rescan_seconds: u64,
}

impl Default for CodexConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            plan: "plus".to_string(),
            custom_monthly_usd: None,
            codex_home: None,
            idle_rescan_seconds: 30,
        }
    }
}

impl CodexConfig {
    pub fn monthly_subscription_usd(&self) -> f64 {
        match self.plan.trim().to_ascii_lowercase().as_str() {
            "pro" => 200.0,
            "plus" => 20.0,
            "team" => 25.0,
            "free" => 0.0,
            "custom" => self.custom_monthly_usd.unwrap_or(20.0).max(0.0),
            _ => 20.0,
        }
    }

    pub fn resolved_codex_home(&self) -> PathBuf {
        if let Some(ref custom) = self.codex_home {
            return custom.clone();
        }
        if let Ok(env_dir) = std::env::var("CODEX_HOME") {
            let trimmed = env_dir.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".codex")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AlertConfig {
    pub enabled: bool,
    pub low_quota_threshold_pct: f64,
    pub notify_early_exhaustion: bool,
    pub notify_throttle: bool,
    pub throttle_drop_pct: f64,
    pub throttle_consecutive_samples: usize,
}

impl Default for AlertConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            low_quota_threshold_pct: 15.0,
            notify_early_exhaustion: true,
            notify_throttle: true,
            throttle_drop_pct: 50.0,
            throttle_consecutive_samples: 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DesktopConfig {
    pub show_pill: bool,
    pub pill_mode: String, // "quota" | "quota-tps"
    pub pill_auto_dock: bool,
    pub pill_hover_popover: bool,
    pub pill_idle_opacity: f64,
    pub pill_hide_fullscreen: bool,
    pub window_cache: WindowCacheConfig,
    pub pill_x: Option<i32>,
    pub pill_y: Option<i32>,
    pub global_hotkey: String,
    pub autostart: bool,
    pub performance_logging: bool,
    pub theme: String, // "dark" | "light" | "system"
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self {
            show_pill: true,
            pill_mode: "quota".to_string(),
            pill_auto_dock: true,
            pill_hover_popover: true,
            pill_idle_opacity: 0.72,
            pill_hide_fullscreen: true,
            window_cache: WindowCacheConfig::default(),
            pill_x: None,
            pill_y: None,
            global_hotkey: "Alt+Shift+Q".to_string(),
            autostart: false,
            performance_logging: false,
            theme: "dark".to_string(),
        }
    }
}

/// Window lifetimes after hiding. Zero releases immediately and -1 retains
/// the native window until the application exits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WindowCacheConfig {
    pub panel_seconds: i32,
    pub popover_seconds: i32,
}

impl Default for WindowCacheConfig {
    fn default() -> Self {
        Self {
            panel_seconds: 60,
            popover_seconds: 180,
        }
    }
}

impl WindowCacheConfig {
    pub const PANEL_OPTIONS: [i32; 7] = [0, 15, 30, 60, 180, 300, -1];
    pub const POPOVER_OPTIONS: [i32; 7] = [0, 30, 60, 180, 300, 600, -1];
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WebServerConfig {
    pub enabled: bool,
    pub port: u16,
}

impl Default for WebServerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: DEFAULT_WEB_PORT,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ModelPriceOverride {
    pub display_name: Option<String>,
    pub vendor: Option<String>,
    pub input_per_m: f64,
    pub cache_read_per_m: f64,
    pub cache_write_per_m: Option<f64>,
    pub output_per_m: f64,
    pub long_context_threshold: Option<u64>,
    pub long_input_per_m: Option<f64>,
    pub long_cache_read_per_m: Option<f64>,
    pub long_output_per_m: Option<f64>,
}

impl Default for ModelPriceOverride {
    fn default() -> Self {
        Self {
            display_name: None,
            vendor: None,
            input_per_m: 0.0,
            cache_read_per_m: 0.0,
            cache_write_per_m: None,
            output_per_m: 0.0,
            long_context_threshold: None,
            long_input_per_m: None,
            long_cache_read_per_m: None,
            long_output_per_m: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PricingConfig {
    pub custom_feed_url: Option<String>,
    pub overrides: BTreeMap<String, ModelPriceOverride>,
}

pub fn default_data_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var("AI_QUOTA_DATA_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".ai-quota")
}

pub fn default_config_path() -> PathBuf {
    if let Ok(env_path) = std::env::var("AI_QUOTA_CONFIG") {
        let trimmed = env_path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    default_data_dir().join("config.toml")
}

pub fn default_live_quota_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".gemini")
        .join("agy-quota-live.json")
}

pub fn default_ledger_path() -> PathBuf {
    default_data_dir().join("ledger.sqlite")
}

pub fn default_fetched_pricing_path() -> PathBuf {
    default_data_dir().join("pricing.fetched.toml")
}

pub fn default_override_pricing_path() -> PathBuf {
    override_pricing_path(&default_fetched_pricing_path())
}

pub(crate) fn override_pricing_path(fetched_path: &Path) -> PathBuf {
    fetched_path.with_file_name("pricing.override.toml")
}

pub fn load_config(path: Option<&Path>) -> Result<(AppConfig, PathBuf)> {
    let resolved = path.map(PathBuf::from).unwrap_or_else(default_config_path);
    if !resolved.exists() {
        return Ok((AppConfig::default(), resolved));
    }
    let raw = fs::read_to_string(&resolved)
        .with_context(|| format!("读取配置失败: {}", resolved.display()))?;
    let mut cfg: AppConfig = toml::from_str(&raw)
        .with_context(|| format!("解析配置 TOML 失败: {}", resolved.display()))?;
    if !cfg.usd_to_cny.is_finite() || cfg.usd_to_cny <= 0.0 {
        cfg.usd_to_cny = DEFAULT_USD_TO_CNY;
    }
    if cfg.web_server.port == 0 {
        cfg.web_server.port = DEFAULT_WEB_PORT;
    }
    let cache = &mut cfg.desktop.window_cache;
    if !WindowCacheConfig::PANEL_OPTIONS.contains(&cache.panel_seconds) {
        cache.panel_seconds = WindowCacheConfig::default().panel_seconds;
    }
    if !WindowCacheConfig::POPOVER_OPTIONS.contains(&cache.popover_seconds) {
        cache.popover_seconds = WindowCacheConfig::default().popover_seconds;
    }
    Ok((cfg, resolved))
}

pub fn save_config(path: &Path, cfg: &AppConfig) -> Result<()> {
    let _lock = lock_config(path)?;
    write_config(path, cfg)
}

fn write_config(path: &Path, cfg: &AppConfig) -> Result<()> {
    let serialized = toml::to_string_pretty(cfg).context("序列化配置 TOML 失败")?;
    write_string_atomic(path, &serialized)
}

fn lock_config(path: &Path) -> Result<fs::File> {
    if let Some(parent) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_added_extension("lock"))
        .context("打开配置写入锁失败")?;
    lock.lock().context("获取配置写入锁失败")?;
    Ok(lock)
}

/// Apply only the fields edited by this instance to the latest on-disk document.
pub(crate) fn save_config_changes(
    path: &Path,
    before: &AppConfig,
    after: &AppConfig,
) -> Result<()> {
    let _lock = lock_config(path)?;
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return write_config(path, after)
        }
        Err(error) => return Err(error).context("读取待更新的磁盘配置失败"),
    };
    let mut doc = raw
        .parse::<toml_edit::DocumentMut>()
        .context("磁盘配置 TOML 格式无效")?;
    let before = toml::Table::try_from(before)?;
    let after = toml::Table::try_from(after)?;
    patch_config_table(doc.as_table_mut(), &before, &after)?;
    let updated = doc.to_string();
    if updated != raw {
        toml::from_str::<AppConfig>(&updated).context("磁盘配置无效，无法保存更改")?;
        write_string_atomic(path, &updated)?;
    }
    Ok(())
}

fn patch_config_table(
    target: &mut dyn toml_edit::TableLike,
    before: &toml::Table,
    after: &toml::Table,
) -> Result<()> {
    for key in before.keys().filter(|key| !after.contains_key(*key)) {
        target.remove(key);
    }
    for (key, value) in after {
        let previous = before.get(key);
        if previous == Some(value) {
            continue;
        }
        if let Some(table) = value.as_table() {
            if !target.contains_key(key) {
                target.insert(key, toml_edit::Item::Table(toml_edit::Table::new()));
            }
            let nested = target
                .get_mut(key)
                .and_then(toml_edit::Item::as_table_like_mut)
                .with_context(|| format!("磁盘配置 {key} 应为表"))?;
            patch_config_table(
                nested,
                previous
                    .and_then(toml::Value::as_table)
                    .unwrap_or(&toml::Table::new()),
                table,
            )?;
        } else {
            let mut replacement = value.serialize(toml_edit::ser::ValueSerializer::new())?;
            if let Some(item) = target.get_mut(key) {
                if let Some(old) = item.as_value() {
                    *replacement.decor_mut() = old.decor().clone();
                }
                *item = toml_edit::Item::Value(replacement);
            } else {
                target.insert(key, toml_edit::Item::Value(replacement));
            }
        }
    }
    Ok(())
}

pub fn write_string_atomic(path: &Path, contents: &str) -> Result<()> {
    write_string_atomic_with_retry(path, contents, &[])
}

pub(crate) fn write_string_atomic_with_retry(
    path: &Path,
    contents: &str,
    retry_delays_ms: &[u64],
) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent).with_context(|| format!("创建目录失败: {}", parent.display()))?;
    let mut tmp = if cfg!(windows) {
        // The rename preserves the staging file's attributes. Create it as a normal file.
        tempfile::Builder::new().make_in(parent, |candidate| {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(candidate)
        })
    } else {
        tempfile::NamedTempFile::new_in(parent)
    }
    .context("无法创建同目录临时文件")?;
    tmp.write_all(contents.as_bytes())
        .context("写入临时文件失败")?;
    tmp.as_file().sync_all().context("同步临时文件失败")?;

    // Close the write handle before renaming so it cannot block the next writer.
    let mut temp_path = tmp.into_temp_path();
    let mut delays = retry_delays_ms.iter();
    let result = loop {
        // On Windows, std's rename can replace a file held open with delete sharing.
        match fs::rename(&temp_path, path) {
            // Windows may report access denied or a sharing violation for a busy target.
            Err(error) if cfg!(windows) && matches!(error.raw_os_error(), Some(5 | 32)) => {
                let Some(&delay_ms) = delays.next() else {
                    break Err(error);
                };
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            result => break result,
        }
    };
    result.with_context(|| format!("原子替换失败: {}", path.display()))?;
    temp_path.disable_cleanup(true);
    Ok(())
}

pub fn validate_config(config: &AppConfig) -> Result<()> {
    if !config.usd_to_cny.is_finite() || config.usd_to_cny <= 0.0 {
        return Err(anyhow!("汇率必须为正数"));
    }
    if config.web_server.port == 0 {
        return Err(anyhow!("WebUI 端口必须在 1 至 65535 之间"));
    }
    let cache = config.desktop.window_cache;
    if !WindowCacheConfig::PANEL_OPTIONS.contains(&cache.panel_seconds) {
        return Err(anyhow!("主面板延迟释放时间无效"));
    }
    if !WindowCacheConfig::POPOVER_OPTIONS.contains(&cache.popover_seconds) {
        return Err(anyhow!("快查延迟释放时间无效"));
    }
    for monthly in [
        config.antigravity.custom_monthly_usd,
        config.codex.custom_monthly_usd,
    ]
    .into_iter()
    .flatten()
    {
        if !monthly.is_finite() || monthly < 0.0 {
            return Err(anyhow!("自定义订阅月费必须是非负数"));
        }
    }
    Ok(())
}

pub fn merge_config_edit(
    current: &mut AppConfig,
    base: &AppConfig,
    edited: &AppConfig,
) -> Result<()> {
    let stored = serde_json::to_value(&*current)?;
    let base = serde_json::to_value(base)?;
    let edited = serde_json::to_value(edited)?;
    let resolved = merge_value(Some(&stored), Some(&base), Some(&edited), "配置")?;
    *current = serde_json::from_value(resolved.context("配置不能为空")?)?;
    Ok(())
}

fn merge_value(
    current: Option<&Value>,
    base: Option<&Value>,
    edited: Option<&Value>,
    path: &str,
) -> Result<Option<Value>> {
    if base == edited {
        return Ok(current.cloned());
    }
    if current == base || current == edited {
        return Ok(edited.cloned());
    }
    if let (Some(Value::Object(stored)), Some(Value::Object(base)), Some(Value::Object(edited))) =
        (current, base, edited)
    {
        let mut result = stored.clone();
        for key in base
            .keys()
            .chain(edited.keys().filter(|key| !base.contains_key(*key)))
        {
            match merge_value(
                stored.get(key),
                base.get(key),
                edited.get(key),
                &format!("{path}.{key}"),
            )? {
                Some(value) => {
                    result.insert(key.clone(), value);
                }
                None => {
                    result.remove(key);
                }
            }
        }
        return Ok(Some(Value::Object(result)));
    }
    Err(anyhow!("{path} 已被其他操作修改，请重新加载设置"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_cache_defaults_and_persisted_options_are_independent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[desktop]\nshowPill = false\n").unwrap();
        let (base, _) = load_config(Some(&path)).unwrap();
        assert!(!base.desktop.performance_logging);
        assert_eq!(base.desktop.window_cache.panel_seconds, 60);
        assert_eq!(base.desktop.window_cache.popover_seconds, 180);

        let mut edited = base.clone();
        edited.desktop.performance_logging = true;
        edited.desktop.window_cache.panel_seconds = 0;
        edited.desktop.window_cache.popover_seconds = -1;
        validate_config(&edited).unwrap();
        save_config_changes(&path, &base, &edited).unwrap();
        assert_eq!(load_config(Some(&path)).unwrap().0, edited);

        edited.desktop.window_cache.panel_seconds = 600;
        assert!(validate_config(&edited).is_err());
        save_config(&path, &edited).unwrap();
        let (reloaded, _) = load_config(Some(&path)).unwrap();
        assert_eq!(reloaded.desktop.window_cache.panel_seconds, 60);
        assert_eq!(reloaded.desktop.window_cache.popover_seconds, -1);
        edited.desktop.window_cache.panel_seconds = 15;
        edited.desktop.window_cache.popover_seconds = 15;
        assert!(validate_config(&edited).is_err());
    }

    #[test]
    fn validate_config_checks_fx_port_and_custom_monthly() {
        let mut cfg = AppConfig::default();
        assert!(validate_config(&cfg).is_ok());

        cfg.usd_to_cny = 0.0;
        assert!(validate_config(&cfg).is_err());
        cfg.usd_to_cny = f64::NAN;
        assert!(validate_config(&cfg).is_err());
        cfg.usd_to_cny = 7.25;

        cfg.web_server.port = 0;
        assert!(validate_config(&cfg).is_err());
        cfg.web_server.port = 37821;

        cfg.antigravity.custom_monthly_usd = Some(-1.0);
        assert!(validate_config(&cfg).is_err());
        cfg.antigravity.custom_monthly_usd = Some(0.0);
        assert!(validate_config(&cfg).is_ok());
    }

    #[test]
    fn merge_config_edit_preserves_non_overlapping_changes_and_rejects_conflicts() {
        let base = AppConfig::default();
        let mut edited = base.clone();
        edited.usd_to_cny = 7.1;

        let mut current = base.clone();
        current.web_server.enabled = true;
        current
            .pricing
            .overrides
            .insert("custom-m".to_owned(), ModelPriceOverride::default());

        merge_config_edit(&mut current, &base, &edited).unwrap();
        assert_eq!(current.usd_to_cny, 7.1);
        assert!(current.web_server.enabled);
        assert!(current.pricing.overrides.contains_key("custom-m"));

        edited.usd_to_cny = 6.9;
        assert!(merge_config_edit(&mut current, &base, &edited).is_err());
        assert_eq!(current.usd_to_cny, 7.1);
    }
}
