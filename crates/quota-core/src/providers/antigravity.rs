use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
#[cfg(windows)]
use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::{DateTime, Datelike, Duration, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;
use unicode_width::UnicodeWidthChar;

use super::{
    collect_with_retry, digest_to_hex, file_mtime_ms, normalize_prefix_path, normalize_scope_path,
    sha256_hex, AppendCache, FileRecheck, LogFilePlan, ProviderScanOutput, QuotaProvider,
    ScanBatch, ScanPolicy, JSONL_HARD_LINE_BYTES,
};
use crate::config::{write_string_atomic, write_string_atomic_with_retry, AntigravityConfig};
use crate::ledger::{Ledger, ScanScope};
use crate::model::{
    AgyStatuslineState, ProviderId, QuotaBucketKind, QuotaSnapshot, QuotaSourceKind,
    ScanCheckpoint, ServiceTier, UsageEvent, WindowKind,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveQuotaBucket {
    pub id: String,
    pub label: String,
    pub window: WindowKind,
    pub remaining_fraction: Option<f64>,
    pub remaining_amount: Option<f64>,
    pub reset_time: Option<DateTime<Utc>>,
    pub reset_in_seconds: Option<i64>,
    pub disabled: bool,
}

impl LiveQuotaBucket {
    pub fn has_valid_reset_time(&self) -> bool {
        self.reset_time.is_some_and(|rt| rt.year() > 1970)
    }

    pub fn is_idle_full(&self) -> bool {
        let is_full = self.remaining_fraction.is_some_and(|f| f >= 0.999);
        let no_active_timer =
            !self.has_valid_reset_time() && self.reset_in_seconds.is_none_or(|s| s <= 0);
        !self.disabled && is_full && no_active_timer
    }

    pub fn estimated_reset_at(&self, captured_at: DateTime<Utc>) -> Option<DateTime<Utc>> {
        if let Some(rt) = self.reset_time {
            if rt.year() > 1970 {
                return Some(rt);
            }
            return None;
        }
        self.reset_in_seconds
            .filter(|s| *s > 0)
            .and_then(Duration::try_seconds)
            .and_then(|duration| captured_at.checked_add_signed(duration))
    }

    pub fn live_reset_in_seconds(
        &self,
        captured_at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Option<i64> {
        if let Some(rt) = self.reset_time {
            if rt.year() > 1970 {
                return Some((rt - now).num_seconds());
            }
            return None;
        }
        self.reset_in_seconds.filter(|s| *s > 0).map(|secs| {
            let elapsed = (now - captured_at).num_seconds().max(0);
            secs - elapsed
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveQuotaSnapshot {
    pub captured_at: DateTime<Utc>,
    pub product: Option<String>,
    pub plan_tier: Option<String>,
    pub model_display: Option<String>,
    pub session_cost_usd: Option<f64>,
    pub buckets: BTreeMap<String, LiveQuotaBucket>,
    #[serde(skip)]
    pub raw_quota: Option<Value>,
}

pub use crate::config::default_live_quota_path;

pub fn default_agy_settings_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".gemini")
        .join("antigravity-cli")
        .join("settings.json")
}

pub fn load_live_quota(path: &Path) -> Option<LiveQuotaSnapshot> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str::<LiveQuotaSnapshot>(&raw).ok()
}

pub fn save_live_quota(path: &Path, snapshot: &LiveQuotaSnapshot) -> Result<()> {
    const RETRY_DELAYS_MS: &[u64] = &[5, 10, 20, 40, 80];
    let data = serde_json::to_string_pretty(snapshot)?;
    write_string_atomic_with_retry(path, &data, RETRY_DELAYS_MS)
}

pub fn is_statusline_configured(settings_path: &Path) -> bool {
    statusline_state(settings_path) == AgyStatuslineState::Configured
}

fn statusline_state(settings_path: &Path) -> AgyStatuslineState {
    let Ok(settings) = read_agy_settings(settings_path) else {
        return AgyStatuslineState::Unreadable;
    };
    match settings.get("statusLine").filter(|line| !line.is_null()) {
        None => AgyStatuslineState::Missing,
        Some(line) if !owns_statusline(line, None) => AgyStatuslineState::OtherHook,
        Some(line) if line.get("enabled").and_then(Value::as_bool) == Some(false) => {
            AgyStatuslineState::Disabled
        }
        Some(_) => AgyStatuslineState::Configured,
    }
}

fn owns_statusline(line: &Value, command_override: Option<&str>) -> bool {
    let Some(command) = line.get("command").and_then(Value::as_str) else {
        return false;
    };
    let command = command.trim();
    #[cfg(windows)]
    if powershell_statusline_paths(command).is_some() {
        return true;
    }
    static HOOK: OnceLock<Regex> = OnceLock::new();
    let syntax = HOOK.get_or_init(|| Regex::new(
        r#"(?i)^(?:"([^"\r\n]+)"|([^\s"'&|<>;]+))\s+statusline(?:\s+--live-file\s+(?:"[^"\r\n]+"|[^\s"'&|<>;^()%!]+))?(?:\s+--quiet)?$"#
    ).expect("statusline command pattern"));
    command_override.is_some_and(|expected| expected.trim() == command)
        || syntax.captures(command).is_some_and(|parts| {
            parts
                .get(1)
                .or_else(|| parts.get(2))
                .and_then(|path| path.as_str().rsplit(['/', '\\']).next())
                .is_some_and(|name| {
                    name.eq_ignore_ascii_case("ai-quota-cli")
                        || name.eq_ignore_ascii_case("ai-quota-cli.exe")
                })
        })
}

pub fn statusline_command(exe: &Path, live_path: &Path) -> Result<String> {
    fn shell_path(path: &Path) -> Result<&str> {
        let raw = path
            .to_str()
            .context("statusLine 路径必须是有效的 Unicode")?;
        if raw.contains(['"', '\r', '\n', '\0'])
            || (!cfg!(windows) && raw.contains(['\\', '$', char::from(96)]))
        {
            bail!("statusLine 路径包含命令行不能安全引用的字符");
        }
        Ok(raw)
    }

    let exe = std::path::absolute(exe)?;
    let live_path = std::path::absolute(live_path)?;
    let executable = shell_path(&exe)?;
    let live_file = shell_path(&live_path)?;
    #[cfg(windows)]
    {
        // AGY passes the hook through cmd /c. Its Windows argv quoting adds a
        // backslash before each embedded double quote, which cmd preserves.
        if let (Some(exe), Some(live)) = (cmd_path(&exe), cmd_path(&live_path)) {
            return Ok(format!("{exe} statusline --live-file {live}"));
        }
        let paths = STANDARD.encode(serde_json::to_vec(&[executable, live_file])?);
        let script = format!("{STATUSLINE_SCRIPT_PREFIX}{paths}{STATUSLINE_SCRIPT_SUFFIX}");
        Ok(format!(
            "{POWERSHELL_STATUSLINE_PREFIX}{}",
            STANDARD.encode(utf16le(&script))
        ))
    }
    #[cfg(not(windows))]
    Ok(format!(
        r#""{executable}" statusline --live-file "{live_file}""#
    ))
}

#[cfg(windows)]
const POWERSHELL_STATUSLINE_PREFIX: &str = r"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe -NoLogo -NoProfile -NonInteractive -EncodedCommand ";
#[cfg(windows)]
const STATUSLINE_SCRIPT_PREFIX: &str = concat!(
    "# AI Quota statusLine\n",
    "$ErrorActionPreference = 'Stop'\n",
    "$paths = ConvertFrom-Json ([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('"
);
#[cfg(windows)]
const STATUSLINE_SCRIPT_SUFFIX: &str =
    "')))\n& $paths[0] statusline --live-file $paths[1]\nexit $LASTEXITCODE";

#[cfg(windows)]
fn utf16le(value: &str) -> Vec<u8> {
    value.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

#[cfg(windows)]
fn powershell_statusline_paths(command: &str) -> Option<[String; 2]> {
    let script = STANDARD
        .decode(command.strip_prefix(POWERSHELL_STATUSLINE_PREFIX)?)
        .ok()?;
    let encoded = script
        .strip_prefix(utf16le(STATUSLINE_SCRIPT_PREFIX).as_slice())?
        .strip_suffix(utf16le(STATUSLINE_SCRIPT_SUFFIX).as_slice())?;
    let characters = encoded.chunks_exact(2);
    if !characters.remainder().is_empty() {
        return None;
    }
    let characters: Vec<u16> = characters
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    let payload = STANDARD
        .decode(String::from_utf16(&characters).ok()?)
        .ok()?;
    serde_json::from_slice(&payload).ok()
}

#[cfg(windows)]
fn cmd_path(path: &Path) -> Option<String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

    fn unquoted(path: &Path) -> Option<&str> {
        path.to_str().filter(|text| {
            text.chars().all(|ch| {
                ch.is_alphanumeric() || matches!(ch, ':' | '\\' | '/' | '.' | '_' | '-' | '~')
            })
        })
    }

    if let Some(path) = unquoted(path) {
        return Some(path.to_owned());
    }
    // Shorten the directory only. The output file may not exist and retaining
    // the executable's basename lets the settings manager recognize the hook.
    let parent: Vec<u16> = path
        .parent()?
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    // SAFETY: parent is NUL-terminated and a zero-sized output queries the required length.
    let capacity = unsafe { GetShortPathNameW(parent.as_ptr(), std::ptr::null_mut(), 0) };
    if capacity == 0 {
        return None;
    }
    let mut short = vec![0; capacity as usize];
    // SAFETY: the output buffer has space for capacity UTF-16 code units.
    let length = unsafe { GetShortPathNameW(parent.as_ptr(), short.as_mut_ptr(), capacity) };
    if length == 0 || length >= capacity {
        return None;
    }
    let folder = PathBuf::from(OsString::from_wide(&short[..length as usize]));
    unquoted(&folder.join(path.file_name()?)).map(str::to_owned)
}

fn read_agy_settings(path: &Path) -> Result<Map<String, Value>> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(err) => {
            return Err(err).with_context(|| format!("读取 agy 设置失败: {}", path.display()))
        }
    };
    if raw.trim().is_empty() {
        return Ok(Map::new());
    }
    serde_json::from_str(&raw).context("Antigravity 设置必须是有效的 JSON 对象")
}

/// Fast path for `ai-quota-cli statusline`: reads stdin JSON, updates live snapshot file,
/// and returns concise status text. Performs zero SQLite or log scanning (< 10ms).
pub fn handle_statusline_command(live_path: &Path, quiet: bool) -> Result<String> {
    let mut input = String::new();
    io::stdin()
        .read_to_string(&mut input)
        .context("从 stdin 读取 statusLine JSON 失败")?;
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let now = Utc::now();
    let payload: Value =
        serde_json::from_str(trimmed).context("解析 Antigravity statusLine JSON 失败")?;
    let snapshot = parse_statusline_payload(&payload, now);
    if !snapshot.buckets.is_empty() || snapshot.plan_tier.is_some() {
        save_live_quota(live_path, &snapshot)
            .with_context(|| format!("写入 AGY 实时额度快照失败: {}", live_path.display()))?;
    }
    if quiet {
        return Ok(String::new());
    }
    Ok(format_compact_statusline(&snapshot, now))
}

pub fn parse_statusline_payload(payload: &Value, now: DateTime<Utc>) -> LiveQuotaSnapshot {
    let product = payload
        .get("product")
        .and_then(Value::as_str)
        .map(str::to_string);
    let plan_tier = payload
        .get("plan_tier")
        .or_else(|| payload.get("planTier"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let model_display = payload
        .get("model")
        .and_then(|m| {
            m.get("display_name")
                .or_else(|| m.get("displayName"))
                .or_else(|| m.get("id"))
        })
        .and_then(Value::as_str)
        .map(str::to_string);
    let session_cost_usd = payload
        .get("cost")
        .and_then(|c| c.get("total_usd").or_else(|| c.get("totalUsd")))
        .and_then(Value::as_f64);

    let mut buckets = BTreeMap::new();
    if let Some(qv) = payload.get("quota").or_else(|| payload.get("quotas")) {
        collect_buckets("", qv, now, &mut buckets);
    }

    LiveQuotaSnapshot {
        captured_at: now,
        product,
        plan_tier,
        model_display,
        session_cost_usd,
        buckets,
        raw_quota: None,
    }
}

fn collect_buckets(
    prefix: &str,
    val: &Value,
    now: DateTime<Utc>,
    out: &mut BTreeMap<String, LiveQuotaBucket>,
) {
    match val {
        Value::Object(map) => {
            if !prefix.is_empty() {
                if let Some(bucket) = parse_bucket(prefix, val, now) {
                    out.insert(prefix.to_string(), bucket);
                    return;
                }
            }
            for (k, child) in map {
                let id = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}-{k}")
                };
                collect_buckets(&id, child, now, out);
            }
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let id = item
                    .get("id")
                    .or_else(|| item.get("bucket_id"))
                    .or_else(|| item.get("bucketId"))
                    .or_else(|| item.get("name"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        if prefix.is_empty() {
                            format!("bucket-{idx}")
                        } else {
                            format!("{prefix}-{idx}")
                        }
                    });
                if let Some(bucket) = parse_bucket(&id, item, now) {
                    out.insert(id, bucket);
                }
            }
        }
        _ => {}
    }
}

fn parse_bucket(bucket_id: &str, val: &Value, now: DateTime<Utc>) -> Option<LiveQuotaBucket> {
    let obj = val.as_object()?;
    let remaining_fraction = obj
        .get("remaining_fraction")
        .or_else(|| obj.get("remainingFraction"))
        .and_then(Value::as_f64)
        .or_else(|| {
            obj.get("remaining_percentage")
                .or_else(|| obj.get("remainingPercentage"))
                .and_then(Value::as_f64)
                .map(|p| p / 100.0)
        })
        .or_else(|| {
            obj.get("used_fraction")
                .or_else(|| obj.get("usedFraction"))
                .and_then(Value::as_f64)
                .map(|u| 1.0 - u)
        })
        .or_else(|| {
            obj.get("used_percentage")
                .or_else(|| obj.get("usedPercentage"))
                .and_then(Value::as_f64)
                .map(|u| 1.0 - (u / 100.0))
        })
        .map(|f| f.clamp(0.0, 1.0));

    let remaining_amount = obj
        .get("remaining_amount")
        .or_else(|| obj.get("remainingAmount"))
        .and_then(Value::as_f64);

    let reset_time = obj
        .get("reset_time")
        .or_else(|| obj.get("resetTime"))
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc))
        .filter(|dt| dt.year() > 1970);

    let reset_in_seconds = obj
        .get("reset_in_seconds")
        .or_else(|| obj.get("resetInSeconds"))
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64)))
        .filter(|s| *s > 0)
        .or_else(|| reset_time.map(|rt| (rt - now).num_seconds().max(0)));

    let disabled = obj
        .get("disabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if remaining_fraction.is_none() && remaining_amount.is_none() && !disabled {
        return None;
    }

    let explicit_window = obj
        .get("window_kind")
        .or_else(|| obj.get("windowKind"))
        .or_else(|| obj.get("window"))
        .and_then(Value::as_str)
        .and_then(named_window)
        .or_else(|| {
            let mins = obj
                .get("window_duration_mins")
                .or_else(|| obj.get("windowDurationMins"))?
                .as_u64()?;
            match mins {
                300 => Some(WindowKind::FiveHour),
                10_080 => Some(WindowKind::Weekly),
                _ => Some(WindowKind::Other),
            }
        });
    let window =
        explicit_window.unwrap_or_else(|| classify_bucket_window(bucket_id, reset_in_seconds));
    let label = humanize_bucket_label(bucket_id, window);

    Some(LiveQuotaBucket {
        id: bucket_id.to_string(),
        label,
        window,
        remaining_fraction,
        remaining_amount,
        reset_time,
        reset_in_seconds,
        disabled,
    })
}

pub fn classify_bucket_window(bucket_id: &str, _reset_in_seconds: Option<i64>) -> WindowKind {
    named_window(bucket_id).unwrap_or(WindowKind::Other)
}

fn named_window(label: &str) -> Option<WindowKind> {
    let lower = label.to_ascii_lowercase();
    if lower.contains("week")
        || lower.contains("7d")
        || lower.contains("7-day")
        || lower.contains("7_day")
    {
        Some(WindowKind::Weekly)
    } else if [
        "5h",
        "5_h",
        "5-hour",
        "5_hour",
        "5hour",
        "five-hour",
        "sprint",
    ]
    .iter()
    .any(|part| lower.contains(part))
    {
        Some(WindowKind::FiveHour)
    } else {
        // A reset countdown on its own gives no evidence about the window length.
        None
    }
}

fn humanize_bucket_label(bucket_id: &str, window: WindowKind) -> String {
    let lower = bucket_id.to_ascii_lowercase();
    let group = if lower.contains("gemini") {
        Some("Gemini")
    } else if lower.contains("claude") {
        Some("Claude")
    } else if lower.contains("3p") || lower.contains("third") || lower.contains("partner") {
        Some("3P 第三方")
    } else if lower.contains("gpt") {
        Some("GPT")
    } else {
        None
    };

    let win_name = match window {
        WindowKind::FiveHour => "5 小时额度",
        WindowKind::Weekly => "周额度",
        WindowKind::Other => "额度桶",
    };

    match group {
        Some(g) => format!("{win_name} ({g})"),
        None => format!("{win_name} ({bucket_id})"),
    }
}

pub fn format_compact_statusline(snapshot: &LiveQuotaSnapshot, now: DateTime<Utc>) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut ordered: Vec<&LiveQuotaBucket> = snapshot.buckets.values().collect();
    ordered.sort_by_key(|b| match b.window {
        WindowKind::FiveHour => 0,
        WindowKind::Weekly => 1,
        WindowKind::Other => 2,
    });

    for b in ordered {
        let short_tag = match b.window {
            WindowKind::FiveHour => "5h",
            WindowKind::Weekly => "周",
            WindowKind::Other => b.id.as_str(),
        };
        let pct_str = if b.disabled {
            "已停用".to_string()
        } else if let Some(frac) = b.remaining_fraction {
            format!("{:.0}%", frac * 100.0)
        } else if let Some(amt) = b.remaining_amount {
            format!("{:.0}", amt)
        } else {
            "—".to_string()
        };

        let reset_str = b
            .live_reset_in_seconds(snapshot.captured_at, now)
            .filter(|s| *s > 0)
            .map(|s| format!(" {}", fmt_duration_short(s)))
            .unwrap_or_default();

        parts.push(format!("{short_tag}:{pct_str}{reset_str}"));
    }

    if let Some(usd) = snapshot.session_cost_usd {
        if usd > 0.0 {
            parts.push(format!("本次:${usd:.2}"));
        }
    }
    parts.join(" | ")
}

pub fn fmt_duration_short(total_secs: i64) -> String {
    let s = total_secs.max(0);
    let days = s / 86_400;
    let hours = (s % 86_400) / 3_600;
    let mins = (s % 3_600) / 60;
    if days > 0 {
        format!("{days}天{hours}h")
    } else if hours > 0 {
        format!("{hours}h{mins}m")
    } else if mins > 0 {
        format!("{mins}m")
    } else {
        format!("{s}s")
    }
}

pub fn configure_agy_statusline(
    settings_path: &Path,
    command_override: Option<&str>,
    stack_with_default: bool,
    uninstall: bool,
) -> Result<String> {
    let mut root_obj = read_agy_settings(settings_path)?;
    let current = root_obj.get("statusLine").filter(|line| !line.is_null());
    if current.is_some_and(|line| !owns_statusline(line, command_override)) {
        bail!("Antigravity 已配置其他 statusLine，请先在 Antigravity 中管理该钩子");
    }

    if uninstall {
        if current.is_none() {
            return Ok("当前未配置 AI Quota statusLine".to_string());
        }
        root_obj.remove("statusLine");
        let formatted = serde_json::to_string_pretty(&Value::Object(root_obj))?;
        write_string_atomic(settings_path, &formatted)?;
        return Ok(format!(
            "已从 {} 移除 ai-quota statusLine 配置。",
            settings_path.display()
        ));
    }

    let cmd = match command_override {
        Some(c) => c.to_string(),
        None => statusline_command(
            &std::env::current_exe().context("无法读取命令行程序路径")?,
            &AntigravityConfig::default().resolved_live_file(),
        )?,
    };

    let mut sl = Map::new();
    sl.insert("type".to_string(), Value::String("command".to_string()));
    sl.insert("command".to_string(), Value::String(cmd.clone()));
    sl.insert("enabled".to_string(), Value::Bool(true));
    sl.insert(
        "stack_with_default".to_string(),
        Value::Bool(stack_with_default),
    );
    root_obj.insert("statusLine".to_string(), Value::Object(sl));

    let formatted = serde_json::to_string_pretty(&Value::Object(root_obj))?;
    write_string_atomic(settings_path, &formatted)?;

    Ok(format!(
        "已写入 statusLine 桥接配置到 {}\n  command: {}\n  stack_with_default: {}",
        settings_path.display(),
        cmd,
        stack_with_default
    ))
}

pub fn live_quota_to_snapshots(live: &LiveQuotaSnapshot, scope_key: &str) -> Vec<QuotaSnapshot> {
    let observed_at_ms = live.captured_at.timestamp_millis();
    let mut out = Vec::new();
    for bucket in live.buckets.values() {
        let lower = bucket.id.to_ascii_lowercase();
        let is_primary = lower.contains("gemini")
            || (!lower.contains("3p") && !lower.contains("claude") && !lower.contains("partner"));
        let used_percent = bucket
            .remaining_fraction
            .map(|rem| ((1.0 - rem) * 100.0).clamp(0.0, 100.0));
        let reset_at_ms = bucket
            .estimated_reset_at(live.captured_at)
            .map(|dt| dt.timestamp_millis());
        let duration_mins = match bucket.window {
            WindowKind::FiveHour => Some(300),
            WindowKind::Weekly => Some(10_080),
            WindowKind::Other => None,
        };
        let id = format!(
            "agy:{scope_key}:{}",
            sha256_hex(&format!(
                "{}:{}:{:?}:{:?}:{:?}",
                bucket.id, observed_at_ms, used_percent, reset_at_ms, live.plan_tier
            ))
        );
        out.push(QuotaSnapshot {
            id,
            provider: ProviderId::Antigravity,
            bucket_id: bucket.id.clone(),
            bucket_label: Some(bucket.label.clone()),
            bucket_kind: if is_primary {
                QuotaBucketKind::Account
            } else {
                QuotaBucketKind::Model
            },
            source_kind: QuotaSourceKind::Statusline,
            is_account_primary: is_primary,
            plan_tier: live.plan_tier.clone(),
            window_kind: bucket.window,
            window_duration_mins: duration_mins,
            used_percent,
            reset_at_ms,
            disabled: bucket.disabled,
            observed_at_ms,
            source_path: None,
        });
    }
    out
}

// ============================================================================
// Incremental Antigravity Transcript Scanner (Privacy-First: Never stores prompt text)
// ============================================================================

#[derive(Debug, Deserialize)]
struct RawTokenLine {
    step_index: Option<u64>,
    created_at: Option<String>,
    model: Option<String>,
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    cache_read_tokens: u64,
    #[serde(default)]
    cache_write_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
}

#[derive(Debug, Deserialize)]
struct RawStepTiming {
    step_index: Option<u64>,
    #[serde(rename = "type")]
    line_type: Option<String>,
    created_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingTimingState {
    event: UsageEvent,
    step_index: Option<u64>,
}

/// Persisted parser state stores numeric/timing metadata ONLY; never prompt or response text.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AgyFileState {
    pending_timing: Option<PendingTimingState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    anchor_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    partial_len: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct AntigravityRoot {
    pub source: String,
    pub path: PathBuf,
}

#[cfg(test)]
type PreScanHook = Box<dyn FnMut(&Path) + Send>;

pub struct AntigravityProvider {
    roots: Vec<AntigravityRoot>,
    live_file: PathBuf,
    settings_path: PathBuf,
    scope: String,
    file_recheck: FileRecheck,
    append_cache: AppendCache,
    last_live_mtime_ms: i64,
    settings_state: Option<AgyStatuslineState>,
    discovery_ready: bool,
    #[cfg(test)]
    pre_scan_hook: Option<PreScanHook>,
    #[cfg(test)]
    post_scan_hook: Option<PreScanHook>,
}

impl AntigravityProvider {
    pub fn from_config(cfg: &AntigravityConfig) -> Self {
        let mut roots = Vec::new();
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let gemini = home.join(".gemini");
        roots.push(AntigravityRoot {
            source: "cli".to_string(),
            path: normalize_brain_root(
                cfg.cli_dir
                    .as_deref()
                    .unwrap_or(&gemini.join("antigravity-cli").join("brain")),
            ),
        });
        roots.push(AntigravityRoot {
            source: "app".to_string(),
            path: normalize_brain_root(
                cfg.app_dir
                    .as_deref()
                    .unwrap_or(&gemini.join("antigravity").join("brain")),
            ),
        });
        for extra in &cfg.extra_dirs {
            roots.push(AntigravityRoot {
                source: "custom".to_string(),
                path: normalize_brain_root(extra),
            });
        }
        let live_file = cfg.resolved_live_file();
        Self::with_roots(roots, live_file, default_agy_settings_path())
    }

    pub fn with_roots(
        roots: Vec<AntigravityRoot>,
        live_file: PathBuf,
        settings_path: PathBuf,
    ) -> Self {
        let mut key_parts: Vec<String> = roots
            .iter()
            .map(|r| format!("{}:{}", r.source, normalize_scope_path(&r.path)))
            .collect();
        key_parts.sort();
        key_parts.push(format!("live:{}", normalize_scope_path(&live_file)));
        let scope = format!("agy-{}", &sha256_hex(&key_parts.join("|"))[..16]);
        Self {
            roots,
            live_file,
            settings_path,
            scope,
            file_recheck: FileRecheck::default(),
            append_cache: AppendCache::default(),
            last_live_mtime_ms: 0,
            settings_state: None,
            discovery_ready: false,
            #[cfg(test)]
            pre_scan_hook: None,
            #[cfg(test)]
            post_scan_hook: None,
        }
    }

    pub fn root_paths(&self) -> Vec<PathBuf> {
        self.roots.iter().map(|r| r.path.clone()).collect()
    }
}

impl QuotaProvider for AntigravityProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Antigravity
    }

    fn scope_key(&self) -> String {
        self.scope.clone()
    }

    fn watch_paths(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = self.roots.iter().map(|r| r.path.clone()).collect();
        paths.push(self.live_file.clone());
        paths.push(self.settings_path.clone());
        paths
    }

    fn collect_incremental(
        &mut self,
        ledger: &mut Ledger,
        now_ms: i64,
    ) -> Result<ProviderScanOutput> {
        collect_with_retry(|| self.collect_once(ledger, now_ms, false, None))
    }

    fn collect_changed(
        &mut self,
        ledger: &mut Ledger,
        now_ms: i64,
        paths: &[PathBuf],
    ) -> Result<ProviderScanOutput> {
        collect_with_retry(|| self.collect_once(ledger, now_ms, false, Some(paths)))
    }

    fn verify_and_collect(
        &mut self,
        ledger: &mut Ledger,
        now_ms: i64,
    ) -> Result<ProviderScanOutput> {
        collect_with_retry(|| self.collect_once(ledger, now_ms, true, None))
    }
}

impl AntigravityProvider {
    fn collect_once(
        &mut self,
        ledger: &mut Ledger,
        now_ms: i64,
        verify_unchanged: bool,
        changed: Option<&[PathBuf]>,
    ) -> Result<Option<ProviderScanOutput>> {
        let mut out = ProviderScanOutput::default();
        let touched = |path: &Path| {
            changed.is_none_or(|paths| {
                let root = PathBuf::from(normalize_prefix_path(path));
                paths
                    .iter()
                    .any(|p| p.starts_with(&root) || root.starts_with(p))
            })
        };
        if self.settings_state.is_none() || touched(&self.settings_path) {
            self.settings_state = Some(statusline_state(&self.settings_path));
        }
        let state = self.settings_state.unwrap();
        out.diagnostics.statusline_configured = Some(state == AgyStatuslineState::Configured);
        out.diagnostics.statusline_state = Some(state);

        let mut batch = ScanBatch::default();
        let mut next_live_mtime: Option<i64> = None;

        // Upgrade legacy paths before looking up this scope's cursors.
        let active_roots = self.root_paths();
        ledger.normalize_scope_paths_and_checkpoints(
            ProviderId::Antigravity,
            &self.scope,
            &active_roots,
        )?;
        let scope = ScanScope {
            provider: ProviderId::Antigravity,
            key: &self.scope,
        };
        let generation = ledger.scan_version(scope)?.generation;

        // 1. Read live statusLine JSON file
        if let Ok(meta) = fs::metadata(&self.live_file) {
            let mtime = file_mtime_ms(&meta);
            if verify_unchanged || mtime != self.last_live_mtime_ms {
                if let Some(live) = load_live_quota(&self.live_file) {
                    let snaps = live_quota_to_snapshots(&live, &self.scope);
                    batch.snapshots.extend(snaps);
                    next_live_mtime = Some(mtime);
                }
            }
        }

        let mut discovery_warnings = Vec::new();
        let mut discovery_complete = true;
        let mut groups: BTreeMap<String, Vec<ConversationJob>> = BTreeMap::new();
        // Live quota and Codex updates do not require walking every AGY transcript.
        let scan_logs = !self.discovery_ready || self.roots.iter().any(|r| touched(&r.path));
        for root in self.roots.iter().filter(|_| scan_logs) {
            let (jobs, complete) =
                collect_conversation_jobs(&root.path, &root.source, &mut discovery_warnings);
            discovery_complete &= complete;
            for job in jobs {
                groups
                    .entry(job.conversation_id.clone())
                    .or_default()
                    .push(job);
            }
        }
        out.diagnostics.warnings.extend(discovery_warnings);
        let recheck_path = self.file_recheck.select(
            now_ms,
            groups
                .values()
                .flatten()
                .flat_map(|job| job.log_files.iter()),
        );

        for (conversation_id, jobs) in groups {
            let mut group_complete = discovery_complete && jobs.iter().all(|job| job.complete);
            let mut plans = Vec::new();
            let single = jobs.len() == 1 && jobs[0].log_files.len() == 1;
            let files = jobs.into_iter().flat_map(|job| {
                job.log_files
                    .into_iter()
                    .map(move |path| (path, job.source.clone()))
            });
            for (path, source) in files {
                let recheck = verify_unchanged || recheck_path.as_ref() == Some(&path);
                match fs::metadata(&path) {
                    Ok(meta) if meta.is_file() => {
                        out.diagnostics.files_scanned += 1;
                        let plan = LogFilePlan::new(
                            ledger,
                            scope,
                            path,
                            &meta,
                            |state: &AgyFileState| {
                                (state.anchor_hash.as_deref(), state.partial_len)
                            },
                            ScanPolicy {
                                now_ms,
                                recheck,
                                hot_append: !recheck
                                    && changed.is_some()
                                    && single
                                    && self.discovery_ready
                                    && group_complete,
                            },
                        )?;
                        plans.push((plan, source));
                    }
                    Ok(_) => group_complete = false,
                    Err(error) => {
                        group_complete = false;
                        out.diagnostics.warnings.push(format!(
                            "读取 Antigravity 日志元数据 {} 失败: {error}",
                            path.display()
                        ));
                    }
                }
            }
            let has_history = plans.iter().any(|(plan, _)| plan.has_history);
            let mut scan_full_group = plans.iter().any(|(plan, _)| plan.requires_rebuild());

            for attempt in 0..2 {
                let mut staged = ScanBatch::default();
                let mut verified_steps = HashSet::new();
                let mut parse_errors = 0;
                let mut oversized_lines = 0;
                let mut complete = group_complete;
                let mut retry = false;
                for (plan, source) in &plans {
                    let Some(mut start) = plan.start(scan_full_group) else {
                        continue;
                    };
                    #[cfg(test)]
                    if let Some(hook) = self.pre_scan_hook.as_mut() {
                        hook(&plan.path);
                    }

                    let mut new_steps = HashSet::new();
                    let scanned = match scan_agy_file_incremental(
                        &plan.path,
                        &self.scope,
                        &conversation_id,
                        source,
                        start.offset,
                        &mut start.line,
                        &mut start.state,
                        &verified_steps,
                        &mut new_steps,
                    ) {
                        Ok(result) => result,
                        Err(error) => {
                            complete = false;
                            out.diagnostics.warnings.push(format!(
                                "读取 Antigravity 日志 {} 失败: {error}",
                                plan.path.display()
                            ));
                            continue;
                        }
                    };
                    #[cfg(test)]
                    if let Some(hook) = self.post_scan_hook.as_mut() {
                        hook(&plan.path);
                    }
                    let Some(verified) = self.append_cache.verify(
                        &plan.path,
                        start.offset,
                        start.anchor.as_deref(),
                        scanned.end_offset,
                        &scanned.segment_hash,
                        plan.policy,
                    ) else {
                        if attempt == 0 {
                            retry = true;
                            break;
                        }
                        complete = false;
                        out.diagnostics.warnings.push(format!(
                            "Antigravity 日志 {} 在扫描期间发生并发改写，已跳过本次提交等待下次重扫",
                            plan.path.display()
                        ));
                        continue;
                    };

                    verified_steps.extend(new_steps);
                    parse_errors += scanned.parse_errors;
                    oversized_lines += scanned.oversized_lines;
                    if scan_full_group && plan.has_history {
                        staged.replaced_paths.push(plan.source_path.clone());
                    }
                    start.state.partial_len = scanned.partial_len;
                    start.state.anchor_hash = Some(verified.anchor_hash);
                    staged.events.extend(scanned.events);
                    staged.checkpoints.push(ScanCheckpoint {
                        key: plan.key.clone(),
                        provider: ProviderId::Antigravity,
                        file_identity: verified.file_identity,
                        mtime_ms: verified.mtime_ms,
                        byte_offset: scanned.end_offset,
                        line_number: start.line,
                        parser_state_json: serde_json::to_string(&start.state).ok(),
                        updated_at_ms: now_ms,
                    });
                }
                if retry {
                    scan_full_group = true;
                    continue;
                }
                if batch.append_group(staged, scan_full_group && has_history, complete) {
                    out.diagnostics.parse_errors += parse_errors;
                    out.diagnostics.oversized_lines += oversized_lines;
                } else {
                    out.diagnostics.warnings.push(format!(
                        "Antigravity 会话 {conversation_id} 存在未完成扫描，已暂缓全量替换"
                    ));
                }
                break;
            }
        }

        let Some((ev_changed, snap_changed)) = batch.commit(ledger, scope, generation)? else {
            return Ok(None);
        };
        self.discovery_ready = discovery_complete && out.diagnostics.warnings.is_empty();
        if let Some(mtime) = next_live_mtime {
            self.last_live_mtime_ms = mtime;
        }
        out.changed = ev_changed > 0 || snap_changed > 0;
        out.events = batch.events;
        out.snapshots = batch.snapshots;

        Ok(Some(out))
    }
}

struct ConversationJob {
    conversation_id: String,
    source: String,
    log_files: Vec<PathBuf>,
    complete: bool,
}

fn normalize_brain_root(path: &Path) -> PathBuf {
    let nested = path.join("brain");
    if nested.is_dir() && !path.join(".system_generated").is_dir() {
        nested
    } else {
        path.to_path_buf()
    }
}

fn collect_conversation_jobs(
    root: &Path,
    source: &str,
    warnings: &mut Vec<String>,
) -> (Vec<ConversationJob>, bool) {
    let mut jobs = Vec::new();
    let warning_count = warnings.len();
    if log_metadata(&root.join(".system_generated"), warnings).is_some_and(|m| m.is_dir()) {
        let canon = fs::canonicalize(root).ok();
        let id = canon
            .as_deref()
            .unwrap_or(root)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "single-session".to_string());
        jobs.push(build_job_for_conv_dir(root, id, source, warnings));
        return (jobs, true);
    }

    let entries = log_directory(root, warnings);
    let complete = warnings.len() == warning_count;
    for p in entries {
        let conv_id = p
            .file_name()
            .unwrap_or(p.as_os_str())
            .to_string_lossy()
            .to_string();
        if conv_id.starts_with('.') {
            continue;
        }
        let warning_count = warnings.len();
        if log_metadata(&p, warnings).is_some_and(|m| m.is_dir()) {
            jobs.push(build_job_for_conv_dir(&p, conv_id, source, warnings));
        } else if warnings.len() != warning_count {
            jobs.push(ConversationJob {
                conversation_id: conv_id,
                source: source.to_owned(),
                log_files: Vec::new(),
                complete: false,
            });
        }
    }
    (jobs, complete)
}

fn build_job_for_conv_dir(
    conv_dir: &Path,
    conversation_id: String,
    source: &str,
    warnings: &mut Vec<String>,
) -> ConversationJob {
    let warning_count = warnings.len();
    let logs_dir = conv_dir.join(".system_generated").join("logs");
    let log_files = conversation_log_files(&logs_dir, warnings);
    ConversationJob {
        conversation_id,
        source: source.to_string(),
        log_files,
        complete: warnings.len() == warning_count,
    }
}

fn conversation_log_files(logs_dir: &Path, warnings: &mut Vec<String>) -> Vec<PathBuf> {
    if !log_metadata(logs_dir, warnings).is_some_and(|m| m.is_dir()) {
        return Vec::new();
    }

    let primary = logs_dir.join("transcript.jsonl");
    let full_fallback = logs_dir.join("transcript_full.jsonl");
    let chunks_dir = logs_dir.join("chunks").join("transcript");

    let mut chunk_files = log_directory(&chunks_dir, warnings);
    chunk_files.retain(|p| {
        p.extension().is_some_and(|e| e == "jsonl")
            && log_metadata(p, warnings).is_some_and(|m| m.is_file())
    });
    chunk_files.sort();

    let has_primary = log_metadata(&primary, warnings).is_some_and(|m| m.is_file());
    if has_primary && chunk_files.len() <= 1 {
        vec![primary]
    } else if !chunk_files.is_empty() {
        if has_primary {
            chunk_files.push(primary);
        }
        chunk_files
    } else if log_metadata(&full_fallback, warnings).is_some_and(|m| m.is_file()) {
        vec![full_fallback]
    } else {
        Vec::new()
    }
}

fn log_metadata(path: &Path, warnings: &mut Vec<String>) -> Option<fs::Metadata> {
    match fs::metadata(path) {
        Ok(meta) => Some(meta),
        Err(error) => {
            if error.kind() != io::ErrorKind::NotFound {
                warnings.push(format!(
                    "读取 Antigravity 日志元数据 {} 失败: {error}",
                    path.display()
                ));
            }
            None
        }
    }
}

fn log_directory(path: &Path, warnings: &mut Vec<String>) -> Vec<PathBuf> {
    match fs::read_dir(path) {
        Ok(entries) => entries
            .filter_map(|entry| match entry {
                Ok(entry) => Some(entry.path()),
                Err(error) => {
                    warnings.push(format!(
                        "读取 Antigravity 日志目录 {} 失败: {error}",
                        path.display()
                    ));
                    None
                }
            })
            .collect(),
        Err(error) => {
            if error.kind() != io::ErrorKind::NotFound {
                warnings.push(format!(
                    "枚举 Antigravity 日志目录 {} 失败: {error}",
                    path.display()
                ));
            }
            Vec::new()
        }
    }
}

struct AgyScanResult {
    end_offset: u64,
    events: Vec<UsageEvent>,
    parse_errors: usize,
    oversized_lines: usize,
    segment_hash: String,
    partial_len: Option<u64>,
}

#[allow(clippy::too_many_arguments)]
fn scan_agy_file_incremental(
    path: &Path,
    scope_key: &str,
    conversation_id: &str,
    source: &str,
    start_offset: u64,
    line_number: &mut u64,
    state: &mut AgyFileState,
    attempt_new_steps: &HashSet<u64>,
    file_new_steps: &mut HashSet<u64>,
) -> Result<AgyScanResult> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start_offset))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut offset = start_offset;
    let mut seg_hasher = Sha256::new();
    let mut buf: Vec<u8> = Vec::with_capacity(16 * 1024);
    let mut events: Vec<UsageEvent> = Vec::new();
    let mut parse_errors = 0usize;
    let mut oversized_lines = 0;
    let source_path = normalize_prefix_path(path);

    'records: loop {
        buf.clear();
        let n = reader
            .by_ref()
            .take(JSONL_HARD_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut buf)?;
        if n == 0 {
            break;
        }
        if n > JSONL_HARD_LINE_BYTES && !buf.ends_with(b"\n") {
            // Hash through the delimiter without retaining the rest of the record. At EOF
            // leave both offset and hash before the partial line, as for small partial records.
            let mut hash = seg_hasher.clone();
            hash.update(&buf);
            let mut consumed = n as u64;
            loop {
                let chunk = reader.fill_buf()?;
                if chunk.is_empty() {
                    break 'records;
                }
                let newline = chunk.iter().position(|&byte| byte == b'\n');
                let count = newline.map_or(chunk.len(), |i| i + 1);
                hash.update(&chunk[..count]);
                consumed += count as u64;
                reader.consume(count);
                if newline.is_some() {
                    seg_hasher = hash;
                    offset += consumed;
                    *line_number += 1;
                    oversized_lines += 1;
                    state.pending_timing = None;
                    break;
                }
            }
            continue;
        }
        let has_newline = buf.ends_with(b"\n");
        let mut trimmed = buf.as_slice();
        while trimmed.last().is_some_and(|b| b.is_ascii_whitespace()) {
            trimmed = &trimmed[..trimmed.len() - 1];
        }

        // If EOF lacks a trailing newline, parse it ONLY if it is already a complete valid JSON object;
        // otherwise keep `offset` before the partial line so the next scan reads it once flushed.
        if !has_newline {
            if trimmed.is_empty() {
                offset += n as u64;
                seg_hasher.update(&buf[..n]);
                break;
            }
            if serde_json::from_slice::<Value>(trimmed)
                .ok()
                .is_none_or(|v| !v.is_object())
            {
                break;
            }
        }

        offset += n as u64;
        seg_hasher.update(&buf[..n]);
        *line_number += 1;

        if trimmed.is_empty() || trimmed[0] != b'{' {
            continue;
        }

        // Check if this line is the immediate GENERIC tool launch after a PLANNER_RESPONSE.
        if let Some(mut pending) = state.pending_timing.take() {
            if contains_bytes(trimmed, b"\"GENERIC\"") {
                if let Ok(meta) = serde_json::from_slice::<RawStepTiming>(trimmed) {
                    let consecutive = match (pending.step_index, meta.step_index) {
                        (Some(p), Some(next)) => p.checked_add(1) == Some(next),
                        _ => true,
                    };
                    if consecutive && meta.line_type.as_deref() == Some("GENERIC") {
                        if let Some(next_ts) = meta
                            .created_at
                            .as_deref()
                            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                            .map(|dt| dt.with_timezone(&Utc))
                        {
                            let secs = (next_ts.timestamp_millis() - pending.event.timestamp_ms)
                                as f64
                                / 1000.0;
                            if pending.event.output_tokens > 0 && (1.0..=1800.0).contains(&secs) {
                                let tps = pending.event.output_tokens as f64 / secs;
                                if (0.5..=2500.0).contains(&tps) {
                                    let dur_ms = secs * 1000.0;
                                    pending.event.duration_ms = Some(dur_ms);
                                    pending.event.output_duration_ms = Some(dur_ms);
                                    if let Some(existing) =
                                        events.iter_mut().find(|e| e.id == pending.event.id)
                                    {
                                        existing.duration_ms = Some(dur_ms);
                                        existing.output_duration_ms = Some(dur_ms);
                                    } else {
                                        events.push(pending.event);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Privacy guarantee: skip USER_INPUT lines completely without persisting prompt snippets.
        if !contains_bytes(trimmed, b"_tokens") {
            continue;
        }

        let raw: RawTokenLine = match serde_json::from_slice(trimmed) {
            Ok(r) => r,
            Err(_) => {
                parse_errors += 1;
                continue;
            }
        };

        let cache_write = raw.cache_write_tokens.max(raw.cache_creation_input_tokens);
        if raw.input_tokens == 0
            && raw.cache_read_tokens == 0
            && cache_write == 0
            && raw.output_tokens == 0
        {
            continue;
        }

        // Validate the timestamp before reserving step_index so a corrupted
        // record in an earlier chunk never poisons a valid duplicate in a later file.
        let Some(timestamp) = raw
            .created_at
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
        else {
            parse_errors += 1;
            continue;
        };

        let is_duplicate_in_batch = raw
            .step_index
            .is_some_and(|step| attempt_new_steps.contains(&step) || !file_new_steps.insert(step));

        let model = raw
            .model
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| "unknown".to_string());

        let event_id = match raw.step_index {
            Some(step) => format!("agy:{scope_key}:{conversation_id}:step:{step}"),
            None => format!(
                "agy:{scope_key}:{conversation_id}:{}",
                sha256_hex(&format!(
                    "{}:{}:{}:{}:{}",
                    timestamp.timestamp_millis(),
                    raw.input_tokens,
                    raw.cache_read_tokens,
                    cache_write,
                    raw.output_tokens
                ))
            ),
        };

        let ev = UsageEvent {
            id: event_id,
            provider: ProviderId::Antigravity,
            source: source.to_string(),
            session_id: conversation_id.to_string(),
            session_title: None,
            timestamp_ms: timestamp.timestamp_millis(),
            model,
            service_tier: ServiceTier::Standard,
            // Antigravity `input_tokens` is already uncached new input tokens.
            uncached_input_tokens: raw.input_tokens,
            cache_read_tokens: raw.cache_read_tokens,
            cache_write_tokens: cache_write,
            output_tokens: raw.output_tokens,
            reasoning_tokens: 0,
            duration_ms: None,
            output_duration_ms: None,
            response_end_ms: None,
            response_received_at_ms: None,
            limit_ids: Vec::new(),
            source_path: source_path.clone(),
            source_line: *line_number,
        };

        state.pending_timing = Some(PendingTimingState {
            event: ev.clone(),
            step_index: raw.step_index,
        });
        if !is_duplicate_in_batch {
            events.push(ev);
        }
    }

    Ok(AgyScanResult {
        end_offset: offset,
        partial_len: {
            let observed = std::io::Seek::stream_position(&mut reader)?;
            (observed > offset).then_some(observed)
        },
        events,
        parse_errors,
        oversized_lines,
        segment_hash: digest_to_hex(&seg_hasher.finalize()),
    })
}

#[inline]
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

pub fn truncate_display_width(s: &str, max_width: usize) -> String {
    let mut width = 0usize;
    let mut out = String::new();
    let mut truncated = false;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if width + cw > max_width.saturating_sub(1) {
            truncated = true;
            break;
        }
        out.push(ch);
        width += cw;
    }
    if truncated {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration as StdDuration, SystemTime};
    use tempfile::tempdir;

    #[test]
    fn antigravity_concurrent_prefix_rewrite_during_incremental_scan_recovers_full_tokens() {
        let dir = tempdir().unwrap();
        let conv = dir.path().join("conv-race");
        let logs = conv.join(".system_generated").join("logs");
        fs::create_dir_all(&logs).unwrap();
        let transcript = logs.join("transcript.jsonl");

        let rec_1000 = "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:00:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":1000,\"output_tokens\":100}\n";
        let rec_9000 = "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:00:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":9000,\"output_tokens\":100}\n";
        let rec_2000 = "{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:01:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":2000,\"output_tokens\":100}\n";
        let rec_3000 = "{\"step_index\":3,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:02:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":3000,\"output_tokens\":100}\n";

        fs::write(&transcript, rec_1000).unwrap();
        let mut ledger = Ledger::open_in_memory().unwrap();
        let mut provider = AntigravityProvider::with_roots(
            vec![AntigravityRoot {
                source: "cli".to_string(),
                path: dir.path().to_path_buf(),
            }],
            dir.path().join("agy-live.json"),
            dir.path().join("settings.json"),
        );
        let now_ms = 1_796_025_800_000i64;

        assert!(
            provider
                .collect_incremental(&mut ledger, now_ms)
                .unwrap()
                .changed
        );
        let sum1: u64 = ledger
            .load_usage_events_scoped(
                Some(ProviderId::Antigravity),
                Some(&provider.scope_key()),
                None,
            )
            .unwrap()
            .iter()
            .map(|e| e.uncached_input_tokens)
            .sum();
        assert_eq!(sum1, 1_000);

        // Append rec_2000 so pre-check PASSES on `[rec_1000]`
        fs::write(&transcript, format!("{rec_1000}{rec_2000}")).unwrap();
        File::options()
            .write(true)
            .open(&transcript)
            .unwrap()
            .set_modified(SystemTime::now() + StdDuration::from_secs(5))
            .unwrap();

        // Fire exact TOCTOU attack right after pre-check passes: rewrite 1000 -> 9000 and append 3000
        let mut fired = false;
        let rewritten = format!("{rec_9000}{rec_2000}{rec_3000}");
        provider.pre_scan_hook = Some(Box::new(move |p: &Path| {
            if !fired {
                fired = true;
                fs::write(p, &rewritten).unwrap();
            }
        }));

        assert!(
            provider
                .collect_incremental(&mut ledger, now_ms + 3_000)
                .unwrap()
                .changed
        );
        let sum2: u64 = ledger
            .load_usage_events_scoped(
                Some(ProviderId::Antigravity),
                Some(&provider.scope_key()),
                None,
            )
            .unwrap()
            .iter()
            .map(|e| e.uncached_input_tokens)
            .sum();
        assert_eq!(
            sum2, 14_000,
            "Antigravity concurrent prefix rewrite after pre-check must recover 14,000, NOT 6,000"
        );
    }

    #[test]
    fn antigravity_failed_chunk_does_not_suppress_stable_sibling_steps_or_advance_past_them() {
        let dir = tempdir().unwrap();
        let conv = dir.path().join("conv-chunk-fail");
        let logs = conv.join(".system_generated").join("logs");
        let chunks = logs.join("chunks").join("transcript");
        fs::create_dir_all(&chunks).unwrap();

        let chunk0 = chunks.join("00000000.jsonl");
        let chunk1 = chunks.join("00000001.jsonl");
        let step1 = "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:00:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":3000,\"output_tokens\":100}\n";
        let step1_mut_a = "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:00:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":3001,\"output_tokens\":100}\n";
        let step1_mut_b = "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:00:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":3002,\"output_tokens\":100}\n";
        let step2 = "{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-30T08:01:00Z\",\"model\":\"gemini-4-neon\",\"input_tokens\":3000,\"output_tokens\":100}\n";

        fs::write(&chunk0, step1).unwrap();
        fs::write(&chunk1, format!("{step1}{step2}")).unwrap();

        let mut ledger = Ledger::open_in_memory().unwrap();
        let mut provider = AntigravityProvider::with_roots(
            vec![AntigravityRoot {
                source: "cli".to_string(),
                path: dir.path().to_path_buf(),
            }],
            dir.path().join("agy-live.json"),
            dir.path().join("settings.json"),
        );

        // Mutate chunk0 AFTER scan and BEFORE post-scan anchor check on BOTH attempt 0 and attempt 1,
        // while keeping sibling chunk1 completely stable!
        let mut chunk0_fails = 0usize;
        let chunk0_target = normalize_prefix_path(&chunk0);
        provider.post_scan_hook = Some(Box::new(move |p: &Path| {
            if normalize_prefix_path(p) == chunk0_target {
                chunk0_fails += 1;
                if chunk0_fails == 1 {
                    fs::write(p, step1_mut_a).unwrap();
                } else if chunk0_fails == 2 {
                    fs::write(p, step1_mut_b).unwrap();
                }
            }
        }));

        let now_ms = 1_796_025_800_000i64;
        let out1 = provider.collect_incremental(&mut ledger, now_ms).unwrap();
        assert!(
            !out1.diagnostics.warnings.is_empty(),
            "chunk0 failing verification twice must emit a warning"
        );
        let sum1: u64 = ledger
            .load_usage_events_scoped(
                Some(ProviderId::Antigravity),
                Some(&provider.scope_key()),
                None,
            )
            .unwrap()
            .iter()
            .map(|e| e.uncached_input_tokens)
            .sum();
        assert_eq!(
            sum1, 6_000,
            "failed chunk0 must NOT poison dedup and suppress step 1 in stable sibling chunk1"
        );

        // Next round: chunk0 settles without step 1 (e.g. rotated/empty); chunk1's checkpoint is
        // already at EOF, yet total MUST remain 6,000 (never stuck at 3,000)!
        provider.post_scan_hook = None;
        fs::write(&chunk0, "").unwrap();
        let _ = provider
            .collect_incremental(&mut ledger, now_ms + 3_000)
            .unwrap();
        let sum2: u64 = ledger
            .load_usage_events_scoped(
                Some(ProviderId::Antigravity),
                Some(&provider.scope_key()),
                None,
            )
            .unwrap()
            .iter()
            .map(|e| e.uncached_input_tokens)
            .sum();
        assert_eq!(
            sum2, 6_000,
            "follow-up stable scan must preserve full 6,000 tokens"
        );
    }
}
