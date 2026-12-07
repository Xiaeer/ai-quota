use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::{override_pricing_path, write_string_atomic, ModelPriceOverride};
use crate::model::{
    EffectivePricingRow, OfficialSourceStatus, PricingDiffEntry, PricingDiffReport,
    PricingRateTuple, ProviderId, ServiceTier, TokenEquivalentCostsView, UsageEvent,
};

const ONE_MILLION: f64 = 1_000_000.0;
pub const DEFAULT_PRICING_TOML: &str = include_str!("../../../config/pricing.default.toml");

pub const OFFICIAL_PRICING_URLS: &[(&str, &str)] = &[
    ("OpenAI", "https://developers.openai.com/api/docs/pricing"),
    ("Google", "https://ai.google.dev/gemini-api/docs/pricing"),
    (
        "Anthropic",
        "https://docs.anthropic.com/en/docs/about-claude/pricing",
    ),
];

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CatalogFile {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub catalog_date: String,
    #[serde(default)]
    pub fallback: Option<FallbackSpec>,
    #[serde(default)]
    pub models: Vec<ModelCatalogSpec>,
}

fn default_schema_version() -> u32 {
    1
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FallbackSpec {
    pub display_name: String,
    pub vendor: String,
    pub input_per_m: f64,
    pub cache_read_per_m: f64,
    pub cache_write_per_m: f64,
    pub output_per_m: f64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PricePeriodSpec {
    pub version: String,
    pub effective_from: Option<String>,
    pub effective_to: Option<String>,
    pub input_per_m: f64,
    pub cache_read_per_m: f64,
    pub cache_write_per_m: f64,
    pub output_per_m: f64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct UltrafastTierSpec {
    #[serde(default)]
    pub version_suffix: String,
    pub multiplier: f64,
    pub effective_from: Option<String>,
    pub effective_to: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ModelCatalogSpec {
    pub id: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub display_name: String,
    pub vendor: String,
    #[serde(default = "default_match_mode")]
    pub match_mode: String, // "prefix" | "exact_or_dated"
    pub source_url: Option<String>,
    pub long_context_threshold: Option<u64>,
    pub long_input_per_m: Option<f64>,
    pub long_cache_read_per_m: Option<f64>,
    pub long_output_per_m: Option<f64>,
    pub long_context_input_multiplier: Option<f64>,
    pub long_context_output_multiplier: Option<f64>,
    pub fast_multiplier: Option<f64>,
    pub fast_effective_from: Option<String>,
    pub flex_multiplier: Option<f64>,
    #[serde(default)]
    pub ultrafast_tiers: Vec<UltrafastTierSpec>,
    #[serde(default)]
    pub periods: Vec<PricePeriodSpec>,
}

fn default_match_mode() -> String {
    "prefix".to_string()
}

#[derive(Debug, Clone)]
struct CompiledPeriod {
    version: String,
    effective_from_ms: Option<i64>,
    effective_to_ms: Option<i64>,
    input_per_m: f64,
    cache_read_per_m: f64,
    cache_write_per_m: f64,
    output_per_m: f64,
}

#[derive(Debug, Clone)]
struct CompiledUltrafastTier {
    version_suffix: String,
    multiplier: f64,
    effective_from_ms: Option<i64>,
    effective_to_ms: Option<i64>,
}

#[derive(Debug, Clone)]
struct CompiledModelRule {
    id: String,
    aliases: Vec<String>,
    display_name: String,
    vendor: String,
    exact_or_dated: bool,
    source_layer: String, // "built-in" | "fetched" | "override-file" | "override"
    source_url: Option<String>,
    long_context_threshold: Option<u64>,
    long_input_per_m: Option<f64>,
    long_cache_read_per_m: Option<f64>,
    long_output_per_m: Option<f64>,
    long_context_input_multiplier: f64,
    long_context_output_multiplier: f64,
    fast_multiplier: Option<f64>,
    fast_effective_from_ms: Option<i64>,
    flex_multiplier: Option<f64>,
    ultrafast_tiers: Vec<CompiledUltrafastTier>,
    periods: Vec<CompiledPeriod>,
}

#[derive(Debug, Clone)]
pub struct ResolvedPrice {
    pub normalized_model: String,
    pub display_name: String,
    pub vendor: String,
    pub version: String,
    pub source: String, // "built-in" | "fetched" | "override-file" | "override" | "estimated"
    pub service_tier: ServiceTier,
    pub effective_from_ms: Option<i64>,
    pub effective_to_ms: Option<i64>,
    pub input_per_m: f64,
    pub cache_read_per_m: f64,
    pub cache_write_per_m: f64,
    pub output_per_m: f64,
    pub long_context_threshold: Option<u64>,
    pub long_input_per_m: Option<f64>,
    pub long_cache_read_per_m: Option<f64>,
    pub long_output_per_m: Option<f64>,
    pub long_context_input_multiplier: f64,
    pub long_context_output_multiplier: f64,
}

#[derive(Debug, Clone, Default)]
pub struct EventCostCalculation {
    pub resolved: Option<ResolvedPrice>,
    pub is_priced: bool,
    pub is_estimated: bool,
    pub long_context_applied: bool,
    pub total_usd: f64,
    pub cache_savings_usd: f64,
    pub token_costs: TokenEquivalentCostsView,
}

#[derive(Debug, Clone)]
pub struct PricingCatalog {
    pub catalog_date: String,
    rules: Vec<CompiledModelRule>,
    fallback: FallbackSpec,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct PricingInputs {
    fetched: Option<String>,
    overrides: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OverrideFile {
    overrides: BTreeMap<String, ModelPriceOverride>,
}

impl PricingInputs {
    pub fn paths(fetched_path: &Path) -> [PathBuf; 2] {
        [fetched_path.to_owned(), override_pricing_path(fetched_path)]
    }

    pub fn read(fetched_path: &Path) -> Result<Self> {
        let override_path = override_pricing_path(fetched_path);
        Ok(Self {
            fetched: read_fetched_file(Some(fetched_path))?,
            overrides: read_fetched_file(Some(&override_path))?,
        })
    }

    pub fn replacing_fetched(mut self, contents: &str) -> Self {
        self.fetched = Some(contents.to_owned());
        self
    }

    /// Keep the last usable contents of each layer independently when a file is being edited.
    pub fn read_available(&self, path: &Path) -> (Self, Option<String>) {
        fn layer<T>(
            path: &Path,
            previous: &Option<String>,
            parse: fn(&str) -> Result<T>,
            warnings: &mut Vec<String>,
        ) -> Option<String> {
            let result = read_fetched_file(Some(path)).and_then(|raw| {
                if raw != *previous {
                    raw.as_deref().map(parse).transpose()?;
                }
                Ok(raw)
            });
            result.unwrap_or_else(|error| {
                warnings.push(format!("{}: {error:#}", path.display()));
                previous.clone()
            })
        }
        let mut warnings = Vec::new();
        let inputs = Self {
            fetched: layer(path, &self.fetched, parse_fetched, &mut warnings),
            overrides: layer(
                &override_pricing_path(path),
                &self.overrides,
                parse_overrides,
                &mut warnings,
            ),
        };
        (
            inputs,
            (!warnings.is_empty()).then(|| {
                format!(
                    "部分价格文件无法加载，沿用可用价格。{}",
                    warnings.join("；")
                )
            }),
        )
    }

    pub fn catalog(
        &self,
        user_overrides: &BTreeMap<String, ModelPriceOverride>,
    ) -> Result<PricingCatalog> {
        let fetched = self.fetched.as_deref().map(parse_fetched).transpose()?;
        let file = self.overrides.as_deref().map(parse_overrides).transpose()?;
        let file_overrides = file.map(|file| file.overrides).unwrap_or_default();
        PricingCatalog::from_layers(fetched, &file_overrides, user_overrides)
    }
}

fn parse_fetched(raw: &str) -> Result<CatalogFile> {
    let file = toml::from_str(raw).context("解析价格目录失败")?;
    validate_fetched_catalog(&file)?;
    Ok(file)
}

fn parse_overrides(raw: &str) -> Result<OverrideFile> {
    let file: OverrideFile = toml::from_str(raw).context("解析 pricing.override.toml 失败")?;
    for (id, rates) in &file.overrides {
        if normalize_model_id(id).is_empty() || !is_valid_override(rates) {
            bail!("pricing.override.toml 包含无效的模型 ID 或单价");
        }
    }
    Ok(file)
}

impl PricingCatalog {
    pub fn load_available(
        path: &Path,
        overrides: &BTreeMap<String, ModelPriceOverride>,
    ) -> Result<(Self, Option<String>)> {
        let (inputs, warning) = PricingInputs::default().read_available(path);
        Ok((inputs.catalog(overrides)?, warning))
    }
    pub fn load(
        fetched_path: Option<&Path>,
        user_overrides: &BTreeMap<String, ModelPriceOverride>,
    ) -> Result<Self> {
        let inputs = fetched_path
            .map(PricingInputs::read)
            .transpose()?
            .unwrap_or_default();
        inputs.catalog(user_overrides)
    }

    fn from_layers(
        fetched: Option<CatalogFile>,
        file_overrides: &BTreeMap<String, ModelPriceOverride>,
        user_overrides: &BTreeMap<String, ModelPriceOverride>,
    ) -> Result<Self> {
        let default_file: CatalogFile =
            toml::from_str(DEFAULT_PRICING_TOML).context("解析内置 pricing.default.toml 失败")?;
        let mut catalog_date = default_file.catalog_date.clone();
        let fallback = default_file.fallback.unwrap_or(FallbackSpec {
            display_name: "Unknown Model (Estimated)".to_string(),
            vendor: "Estimated".to_string(),
            input_per_m: 2.0,
            cache_read_per_m: 0.2,
            cache_write_per_m: 2.5,
            output_per_m: 10.0,
        });

        let mut rules_by_id: BTreeMap<String, CompiledModelRule> = BTreeMap::new();
        for spec in default_file.models {
            let compiled = compile_model_spec(spec, "built-in")?;
            rules_by_id.insert(compiled.id.clone(), compiled);
        }

        // Layer 2: manually fetched official cache (appends dated periods; NEVER wipes history!)
        if let Some(fetched) = fetched {
            let fallback_start_ms = catalog_start_ms(&fetched.catalog_date);
            if !fetched.catalog_date.is_empty() {
                catalog_date = fetched.catalog_date;
            }
            for spec in fetched.models {
                if let Ok(compiled) = compile_model_spec(spec, "fetched") {
                    if let Some(existing) = rules_by_id.get_mut(&compiled.id) {
                        merge_fetched_periods(
                            &mut existing.periods,
                            compiled.periods,
                            fallback_start_ms,
                        );
                        existing.source_layer = "fetched".to_string();
                        if compiled.long_context_threshold.is_some() {
                            existing.long_context_threshold = compiled.long_context_threshold;
                        }
                        if compiled.long_input_per_m.is_some() {
                            existing.long_input_per_m = compiled.long_input_per_m;
                            existing.long_cache_read_per_m = compiled.long_cache_read_per_m;
                            existing.long_output_per_m = compiled.long_output_per_m;
                        }
                    } else {
                        rules_by_id.insert(compiled.id.clone(), compiled);
                    }
                }
            }
        }

        apply_overrides(&mut rules_by_id, file_overrides, "override-file");
        apply_overrides(&mut rules_by_id, user_overrides, "override");

        let mut rules: Vec<CompiledModelRule> = rules_by_id.into_values().collect();
        rules.sort_by(|a, b| {
            b.is_override()
                .cmp(&a.is_override())
                .then_with(|| b.id.len().cmp(&a.id.len()))
                .then_with(|| a.id.cmp(&b.id))
        });

        Ok(Self {
            catalog_date,
            rules,
            fallback,
        })
    }

    pub fn builtin_only() -> Self {
        Self::load(None, &BTreeMap::new()).expect("embedded default pricing must be valid")
    }

    pub fn effective_rows(&self) -> Vec<EffectivePricingRow> {
        self.effective_rows_at(Utc::now().timestamp_millis())
    }

    pub fn effective_rows_at(&self, now_ms: i64) -> Vec<EffectivePricingRow> {
        let mut rows: Vec<EffectivePricingRow> = self
            .rules
            .iter()
            .filter_map(|r| {
                let latest = select_period(&r.periods, now_ms)?;
                Some(EffectivePricingRow {
                    model_id: r.id.clone(),
                    display_name: r.display_name.clone(),
                    vendor: r.vendor.clone(),
                    source: r.source_layer.clone(),
                    match_mode: if r.exact_or_dated {
                        "exact_or_dated".to_string()
                    } else {
                        "prefix".to_string()
                    },
                    input_per_m: latest.input_per_m,
                    cache_read_per_m: latest.cache_read_per_m,
                    cache_write_per_m: latest.cache_write_per_m,
                    output_per_m: latest.output_per_m,
                    long_context_threshold: r.long_context_threshold,
                    fast_multiplier: r.fast_multiplier,
                    flex_multiplier: r.flex_multiplier,
                    period_count: r.periods.len(),
                    source_url: r.source_url.clone(),
                })
            })
            .collect();
        rows.sort_by(|a, b| {
            a.vendor
                .cmp(&b.vendor)
                .then_with(|| a.model_id.cmp(&b.model_id))
        });
        rows
    }

    pub fn resolve(
        &self,
        raw_model: &str,
        at_ms: i64,
        service_tier: ServiceTier,
    ) -> Option<ResolvedPrice> {
        let rule = self.find_rule(raw_model)?;

        if rule.is_override() {
            let p = rule.periods.last()?;
            return Some(ResolvedPrice {
                normalized_model: rule.id.clone(),
                display_name: rule.display_name.clone(),
                vendor: rule.vendor.clone(),
                version: p.version.clone(),
                source: rule.source_layer.clone(),
                service_tier,
                effective_from_ms: None,
                effective_to_ms: None,
                input_per_m: p.input_per_m,
                cache_read_per_m: p.cache_read_per_m,
                cache_write_per_m: p.cache_write_per_m,
                output_per_m: p.output_per_m,
                long_context_threshold: rule.long_context_threshold,
                long_input_per_m: rule.long_input_per_m,
                long_cache_read_per_m: rule.long_cache_read_per_m,
                long_output_per_m: rule.long_output_per_m,
                long_context_input_multiplier: rule.long_context_input_multiplier,
                long_context_output_multiplier: rule.long_context_output_multiplier,
            });
        }

        let period = select_period(&rule.periods, at_ms)?;
        apply_service_tier(rule, period, service_tier, at_ms)
    }

    pub fn calculate_event(&self, ev: &UsageEvent) -> EventCostCalculation {
        let resolved_opt = self.resolve(&ev.model, ev.timestamp_ms, ev.service_tier);

        let (price, is_priced, is_estimated) = match resolved_opt {
            Some(p) => (p, true, false),
            None => match ev.provider {
                ProviderId::Antigravity => {
                    let est = ResolvedPrice {
                        normalized_model: "default".to_string(),
                        display_name: self.fallback.display_name.clone(),
                        vendor: self.fallback.vendor.clone(),
                        version: "estimated".to_string(),
                        source: "estimated".to_string(),
                        service_tier: ServiceTier::Standard,
                        effective_from_ms: None,
                        effective_to_ms: None,
                        input_per_m: self.fallback.input_per_m,
                        cache_read_per_m: self.fallback.cache_read_per_m,
                        cache_write_per_m: self.fallback.cache_write_per_m,
                        output_per_m: self.fallback.output_per_m,
                        long_context_threshold: None,
                        long_input_per_m: None,
                        long_cache_read_per_m: None,
                        long_output_per_m: None,
                        long_context_input_multiplier: 1.0,
                        long_context_output_multiplier: 1.0,
                    };
                    (est, false, true)
                }
                ProviderId::Codex => {
                    return EventCostCalculation {
                        resolved: None,
                        is_priced: false,
                        is_estimated: false,
                        long_context_applied: false,
                        total_usd: 0.0,
                        cache_savings_usd: 0.0,
                        token_costs: TokenEquivalentCostsView::default(),
                    };
                }
            },
        };

        let prompt_for_threshold = match ev.provider {
            ProviderId::Antigravity => ev
                .uncached_input_tokens
                .saturating_add(ev.cache_read_tokens),
            ProviderId::Codex => ev.total_input_tokens(),
        };
        let long_ctx = price
            .long_context_threshold
            .is_some_and(|th| prompt_for_threshold > th);

        let (eff_in, eff_cr, eff_cw, eff_out, long_premium_usd) =
            if long_ctx && price.long_input_per_m.is_some() {
                let li = price.long_input_per_m.unwrap_or(price.input_per_m);
                let lcr = price
                    .long_cache_read_per_m
                    .unwrap_or(price.cache_read_per_m);
                let lo = price.long_output_per_m.unwrap_or(price.output_per_m);
                let lcw = price.cache_write_per_m;
                let base_usd = (ev.uncached_input_tokens as f64 * price.input_per_m
                    + ev.cache_read_tokens as f64 * price.cache_read_per_m
                    + ev.cache_write_tokens as f64 * price.cache_write_per_m
                    + ev.output_tokens as f64 * price.output_per_m)
                    / ONE_MILLION;
                let tiered_usd = (ev.uncached_input_tokens as f64 * li
                    + ev.cache_read_tokens as f64 * lcr
                    + ev.cache_write_tokens as f64 * lcw
                    + ev.output_tokens as f64 * lo)
                    / ONE_MILLION;
                (li, lcr, lcw, lo, (tiered_usd - base_usd).max(0.0))
            } else {
                let in_mult = if long_ctx {
                    price.long_context_input_multiplier
                } else {
                    1.0
                };
                let out_mult = if long_ctx {
                    price.long_context_output_multiplier
                } else {
                    1.0
                };
                let base_in_usd = (ev.uncached_input_tokens as f64 * price.input_per_m
                    + ev.cache_read_tokens as f64 * price.cache_read_per_m
                    + ev.cache_write_tokens as f64 * price.cache_write_per_m)
                    / ONE_MILLION;
                let base_out_usd = (ev.output_tokens as f64 * price.output_per_m) / ONE_MILLION;
                let prem = base_in_usd * (in_mult - 1.0) + base_out_usd * (out_mult - 1.0);
                (
                    price.input_per_m * in_mult,
                    price.cache_read_per_m * in_mult,
                    price.cache_write_per_m * in_mult,
                    price.output_per_m * out_mult,
                    prem.max(0.0),
                )
            };

        let uncached_input_usd = (ev.uncached_input_tokens as f64 * eff_in) / ONE_MILLION;
        let cached_input_usd = (ev.cache_read_tokens as f64 * eff_cr) / ONE_MILLION;
        let cache_write_input_usd = (ev.cache_write_tokens as f64 * eff_cw) / ONE_MILLION;
        let input_usd = uncached_input_usd + cached_input_usd + cache_write_input_usd;
        let output_usd = (ev.output_tokens as f64 * eff_out) / ONE_MILLION;
        let reasoning_output_usd = (ev.reasoning_tokens as f64 * eff_out) / ONE_MILLION;
        let total_usd = input_usd + output_usd;
        let cache_savings_usd =
            (ev.cache_read_tokens as f64 * (eff_in - eff_cr).max(0.0)) / ONE_MILLION;

        EventCostCalculation {
            resolved: Some(price),
            is_priced,
            is_estimated,
            long_context_applied: long_ctx,
            total_usd,
            cache_savings_usd,
            token_costs: TokenEquivalentCostsView {
                input_usd,
                uncached_input_usd,
                cached_input_usd,
                cache_write_input_usd,
                output_usd,
                reasoning_output_usd,
                long_context_premium_usd: long_premium_usd,
            },
        }
    }

    pub fn canonical_model_id(&self, raw_model: &str) -> String {
        let norm = normalize_model_id(raw_model);
        exact_rule(self.rules.iter(), &norm).map_or(norm, |rule| rule.id.clone())
    }

    fn find_rule(&self, raw_model: &str) -> Option<&CompiledModelRule> {
        let norm = normalize_model_id(raw_model);
        let dashed = norm.replace('.', "-");

        if let Some(rule) = exact_rule(self.rules.iter(), &norm) {
            return Some(rule);
        }

        for rule in &self.rules {
            if rule.exact_or_dated {
                continue;
            }
            let pat_dashed = rule.id.replace('.', "-");
            if norm.starts_with(&rule.id) || dashed == pat_dashed || dashed.starts_with(&pat_dashed)
            {
                return Some(rule);
            }
            for alias in &rule.aliases {
                let alias_dashed = alias.replace('.', "-");
                if norm.starts_with(alias)
                    || dashed == alias_dashed
                    || dashed.starts_with(&alias_dashed)
                {
                    return Some(rule);
                }
            }
        }

        for rule in &self.rules {
            if rule.exact_or_dated {
                continue;
            }
            let pat_dashed = rule.id.replace('.', "-");
            if norm.contains(&rule.id) || dashed.contains(&pat_dashed) {
                return Some(rule);
            }
        }

        None
    }
}

impl CompiledModelRule {
    fn is_override(&self) -> bool {
        matches!(self.source_layer.as_str(), "override" | "override-file")
    }
}

fn exact_rule<'a>(
    rules: impl Iterator<Item = &'a CompiledModelRule> + Clone,
    norm: &str,
) -> Option<&'a CompiledModelRule> {
    rules
        .clone()
        .find(|rule| rule.id == norm)
        .or_else(|| {
            rules
                .clone()
                .find(|rule| rule.aliases.iter().any(|alias| alias == norm))
        })
        .or_else(|| {
            rules.filter(|rule| rule.exact_or_dated).find(|rule| {
                is_dated_snapshot_of(norm, &rule.id)
                    || rule
                        .aliases
                        .iter()
                        .any(|alias| is_dated_snapshot_of(norm, alias))
            })
        })
}

fn apply_overrides(
    rules_by_id: &mut BTreeMap<String, CompiledModelRule>,
    overrides: &BTreeMap<String, ModelPriceOverride>,
    layer: &str,
) {
    let mut by_id = BTreeMap::new();
    for (raw_key, rates) in overrides {
        let norm = normalize_model_id(raw_key);
        if norm.is_empty() || !is_valid_override(rates) {
            continue;
        }
        let norm_id = exact_rule(rules_by_id.values(), &norm)
            .map_or_else(|| norm.clone(), |rule| rule.id.clone());
        // When multiple spellings exist in an old file, prefer the canonical key.
        if norm == norm_id || !by_id.contains_key(&norm_id) {
            by_id.insert(norm_id, (raw_key, rates));
        }
    }
    for (norm_id, (raw_key, ov)) in by_id {
        let existing = rules_by_id.get(&norm_id).cloned();
        let cache_write = ov.cache_write_per_m.unwrap_or_else(|| {
            if existing.as_ref().is_some_and(|e| e.exact_or_dated) {
                ov.input_per_m
            } else {
                ov.input_per_m * 1.25
            }
        });
        let period = CompiledPeriod {
            version: format!("override:{norm_id}"),
            effective_from_ms: None,
            effective_to_ms: None,
            input_per_m: ov.input_per_m,
            cache_read_per_m: ov.cache_read_per_m,
            cache_write_per_m: cache_write,
            output_per_m: ov.output_per_m,
        };
        let rule = CompiledModelRule {
            id: norm_id.clone(),
            aliases: existing
                .as_ref()
                .map(|e| e.aliases.clone())
                .unwrap_or_default(),
            display_name: ov
                .display_name
                .clone()
                .or_else(|| existing.as_ref().map(|e| e.display_name.clone()))
                .unwrap_or_else(|| raw_key.trim().to_string()),
            vendor: ov
                .vendor
                .clone()
                .or_else(|| existing.as_ref().map(|e| e.vendor.clone()))
                .unwrap_or_else(|| "Custom".to_string()),
            exact_or_dated: existing.as_ref().is_none_or(|e| e.exact_or_dated),
            source_layer: layer.to_owned(),
            source_url: existing.as_ref().and_then(|e| e.source_url.clone()),
            long_context_threshold: ov
                .long_context_threshold
                .or_else(|| existing.as_ref().and_then(|e| e.long_context_threshold)),
            long_input_per_m: ov
                .long_input_per_m
                .or_else(|| existing.as_ref().and_then(|e| e.long_input_per_m)),
            long_cache_read_per_m: ov
                .long_cache_read_per_m
                .or_else(|| existing.as_ref().and_then(|e| e.long_cache_read_per_m)),
            long_output_per_m: ov
                .long_output_per_m
                .or_else(|| existing.as_ref().and_then(|e| e.long_output_per_m)),
            long_context_input_multiplier: existing
                .as_ref()
                .map(|e| e.long_context_input_multiplier)
                .unwrap_or(1.0),
            long_context_output_multiplier: existing
                .as_ref()
                .map(|e| e.long_context_output_multiplier)
                .unwrap_or(1.0),
            fast_multiplier: existing.as_ref().and_then(|e| e.fast_multiplier),
            fast_effective_from_ms: existing.as_ref().and_then(|e| e.fast_effective_from_ms),
            flex_multiplier: existing.as_ref().and_then(|e| e.flex_multiplier),
            ultrafast_tiers: existing
                .as_ref()
                .map(|e| e.ultrafast_tiers.clone())
                .unwrap_or_default(),
            periods: vec![period],
        };
        rules_by_id.insert(norm_id, rule);
    }
}

/// Merges fetched official periods onto an existing historical timeline using exact interval
/// subtraction so neither past periods, pre-launch gaps, nor subsequent built-in periods after
/// a finite fetched interval are ever erased.
fn merge_fetched_periods(
    existing: &mut Vec<CompiledPeriod>,
    fetched_periods: Vec<CompiledPeriod>,
    fallback_start_ms: Option<i64>,
) {
    // If the built-in model has a bounded launch date, never allow a fetched/cached rate
    // (including old-format caches with an earlier catalog_date) to price pre-launch timestamps!
    let earliest_launch_ms =
        if !existing.is_empty() && existing.iter().all(|p| p.effective_from_ms.is_some()) {
            existing.iter().filter_map(|p| p.effective_from_ms).min()
        } else {
            None
        };

    for mut new_p in fetched_periods {
        let mut eff_start = new_p.effective_from_ms.or(fallback_start_ms);
        if let (Some(s), Some(launch)) = (eff_start, earliest_launch_ms) {
            eff_start = Some(s.max(launch));
        }
        let eff_end = new_p.effective_to_ms;
        if let Some(start_ms) = eff_start {
            new_p.effective_from_ms = Some(start_ms);
            let ns = start_ms;
            let ne = eff_end.unwrap_or(i64::MAX);
            if ne <= ns {
                continue;
            }
            let mut rebuilt = Vec::with_capacity(existing.len() + 2);
            for p in existing.drain(..) {
                let ps = p.effective_from_ms.unwrap_or(i64::MIN);
                let pe = p.effective_to_ms.unwrap_or(i64::MAX);
                if pe <= ns || ps >= ne {
                    rebuilt.push(p);
                    continue;
                }
                if ps < ns {
                    let mut left = p.clone();
                    left.effective_to_ms = Some(ns);
                    rebuilt.push(left);
                }
                if ne < i64::MAX && pe > ne {
                    let mut right = p;
                    right.effective_from_ms = Some(ne);
                    rebuilt.push(right);
                }
            }
            rebuilt.push(new_p);
            rebuilt.sort_by_key(|p| p.effective_from_ms.unwrap_or(i64::MIN));
            *existing = rebuilt;
        } else {
            // Only replace unbounded timelines if neither side carries a date
            if existing.iter().all(|p| p.effective_from_ms.is_none()) {
                existing.clear();
                existing.push(new_p);
            }
        }
    }
}

fn is_dated_snapshot_of(candidate: &str, base: &str) -> bool {
    static DATE_TAIL_RE: OnceLock<Regex> = OnceLock::new();
    let re = DATE_TAIL_RE.get_or_init(|| Regex::new(r"^-\d{4}-\d{2}-\d{2}$").unwrap());
    candidate
        .strip_prefix(base)
        .is_some_and(|suffix| re.is_match(suffix))
}

pub fn normalize_model_id(raw: &str) -> String {
    let normalized = raw.trim().to_ascii_lowercase().replace('_', "-");
    let mut model = normalized.as_str();
    while let Some((prefix, tail)) = model.split_once('/') {
        if !matches!(prefix, "models" | "google" | "anthropic" | "openai") {
            break;
        }
        model = tail;
    }
    model.to_owned()
}

fn parse_rfc3339_ms(raw: Option<&str>) -> Result<Option<i64>> {
    match raw {
        None => Ok(None),
        Some(s) => {
            let dt = DateTime::parse_from_rfc3339(s).with_context(|| format!("无效时间戳: {s}"))?;
            Ok(Some(dt.timestamp_millis()))
        }
    }
}

fn catalog_start_ms(date: &str) -> Option<i64> {
    parse_rfc3339_ms(Some(&format!("{}T00:00:00Z", date.trim())))
        .ok()
        .flatten()
}

fn compile_model_spec(spec: ModelCatalogSpec, layer: &str) -> Result<CompiledModelRule> {
    let mut periods = Vec::with_capacity(spec.periods.len());
    for p in spec.periods {
        if !is_valid_rate(p.input_per_m)
            || !is_valid_rate(p.cache_read_per_m)
            || !is_valid_rate(p.cache_write_per_m)
            || !is_valid_rate(p.output_per_m)
        {
            bail!("模型 {} 含非法单价", spec.id);
        }
        let effective_from_ms = parse_rfc3339_ms(p.effective_from.as_deref())?;
        let effective_to_ms = parse_rfc3339_ms(p.effective_to.as_deref())?;
        if effective_from_ms
            .zip(effective_to_ms)
            .is_some_and(|(start, end)| end <= start)
        {
            bail!("模型 {} 含反向或空的价格生效区间", spec.id);
        }
        periods.push(CompiledPeriod {
            version: p.version,
            effective_from_ms,
            effective_to_ms,
            input_per_m: p.input_per_m,
            cache_read_per_m: p.cache_read_per_m,
            cache_write_per_m: p.cache_write_per_m,
            output_per_m: p.output_per_m,
        });
    }
    periods.sort_by_key(|p| p.effective_from_ms.unwrap_or(i64::MIN));

    let mut ultrafast_tiers = Vec::with_capacity(spec.ultrafast_tiers.len());
    for u in spec.ultrafast_tiers {
        ultrafast_tiers.push(CompiledUltrafastTier {
            version_suffix: u.version_suffix,
            multiplier: u.multiplier,
            effective_from_ms: parse_rfc3339_ms(u.effective_from.as_deref())?,
            effective_to_ms: parse_rfc3339_ms(u.effective_to.as_deref())?,
        });
    }

    Ok(CompiledModelRule {
        id: normalize_model_id(&spec.id),
        aliases: spec
            .aliases
            .into_iter()
            .map(|a| normalize_model_id(&a))
            .collect(),
        display_name: spec.display_name,
        vendor: spec.vendor,
        exact_or_dated: spec.match_mode == "exact_or_dated",
        source_layer: layer.to_string(),
        source_url: spec.source_url,
        long_context_threshold: spec.long_context_threshold,
        long_input_per_m: spec.long_input_per_m,
        long_cache_read_per_m: spec.long_cache_read_per_m,
        long_output_per_m: spec.long_output_per_m,
        long_context_input_multiplier: spec.long_context_input_multiplier.unwrap_or(1.0),
        long_context_output_multiplier: spec.long_context_output_multiplier.unwrap_or(1.0),
        fast_multiplier: spec.fast_multiplier,
        fast_effective_from_ms: parse_rfc3339_ms(spec.fast_effective_from.as_deref())?,
        flex_multiplier: spec.flex_multiplier,
        ultrafast_tiers,
        periods,
    })
}

fn select_period(periods: &[CompiledPeriod], at_ms: i64) -> Option<&CompiledPeriod> {
    let mut candidate: Option<&CompiledPeriod> = None;
    for p in periods {
        if p.effective_from_ms.is_none_or(|start| start <= at_ms) {
            candidate = Some(p);
        } else {
            break;
        }
    }
    if let Some(c) = candidate {
        if c.effective_to_ms.is_some_and(|end| end <= at_ms) {
            return None;
        }
    }
    candidate
}

fn max_opt_i64(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (x, y) => x.or(y),
    }
}

fn min_opt_i64(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    }
}

fn apply_service_tier(
    rule: &CompiledModelRule,
    period: &CompiledPeriod,
    service_tier: ServiceTier,
    at_ms: i64,
) -> Option<ResolvedPrice> {
    let (tier, mult, version, eff_from, eff_to) = match service_tier {
        ServiceTier::Fast => {
            let mult = rule.fast_multiplier?;
            if rule
                .fast_effective_from_ms
                .is_some_and(|start| at_ms < start)
            {
                return None;
            }
            (
                ServiceTier::Fast,
                mult,
                format!("{}:fast", period.version),
                max_opt_i64(period.effective_from_ms, rule.fast_effective_from_ms),
                period.effective_to_ms,
            )
        }
        ServiceTier::Flex => {
            let mult = rule.flex_multiplier?;
            (
                ServiceTier::Flex,
                mult,
                format!("{}:flex", period.version),
                period.effective_from_ms,
                period.effective_to_ms,
            )
        }
        ServiceTier::Ultrafast => {
            let chosen = rule.ultrafast_tiers.iter().find(|t| {
                t.effective_from_ms.is_none_or(|s| s <= at_ms)
                    && t.effective_to_ms.is_none_or(|e| at_ms < e)
            })?;
            let ef = max_opt_i64(period.effective_from_ms, chosen.effective_from_ms);
            let et = min_opt_i64(period.effective_to_ms, chosen.effective_to_ms);
            (
                ServiceTier::Ultrafast,
                chosen.multiplier,
                format!("{}:ultrafast{}", period.version, chosen.version_suffix),
                ef,
                et,
            )
        }
        ServiceTier::Standard | ServiceTier::Unknown => (
            ServiceTier::Standard,
            1.0,
            period.version.clone(),
            period.effective_from_ms,
            period.effective_to_ms,
        ),
    };

    Some(ResolvedPrice {
        normalized_model: rule.id.clone(),
        display_name: rule.display_name.clone(),
        vendor: rule.vendor.clone(),
        version,
        source: rule.source_layer.clone(),
        service_tier: tier,
        effective_from_ms: eff_from,
        effective_to_ms: eff_to,
        input_per_m: period.input_per_m * mult,
        cache_read_per_m: period.cache_read_per_m * mult,
        cache_write_per_m: period.cache_write_per_m * mult,
        output_per_m: period.output_per_m * mult,
        long_context_threshold: rule.long_context_threshold,
        long_input_per_m: rule.long_input_per_m.map(|v| v * mult),
        long_cache_read_per_m: rule.long_cache_read_per_m.map(|v| v * mult),
        long_output_per_m: rule.long_output_per_m.map(|v| v * mult),
        long_context_input_multiplier: rule.long_context_input_multiplier,
        long_context_output_multiplier: rule.long_context_output_multiplier,
    })
}

fn is_valid_rate(v: f64) -> bool {
    v.is_finite() && (0.0..1000.0).contains(&v)
}

pub fn is_valid_override(ov: &ModelPriceOverride) -> bool {
    is_valid_rate(ov.input_per_m)
        && is_valid_rate(ov.cache_read_per_m)
        && is_valid_rate(ov.output_per_m)
        && ov.cache_write_per_m.is_none_or(is_valid_rate)
        && ov
            .long_context_threshold
            .is_none_or(|threshold| threshold > 0)
        && [
            ov.long_input_per_m,
            ov.long_cache_read_per_m,
            ov.long_output_per_m,
        ]
        .into_iter()
        .flatten()
        .all(is_valid_rate)
}

// ============================================================================
// Manual Official Pricing Page Parser & Preview-Before-Apply Flow
// ============================================================================

#[derive(Debug, Clone)]
pub struct ParsedOfficialModelRate {
    pub model_id: String,
    pub display_name: String,
    pub vendor: String,
    pub rates: PricingRateTuple,
    pub source_url: String,
}

fn contains_model_token(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut offset = 0usize;
    while let Some(rel) = haystack[offset..].find(needle) {
        let start = offset + rel;
        let end = start + needle.len();
        let left_ok = start == 0 || !is_model_ident_char(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_model_ident_char(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        offset = start + 1;
    }
    false
}

fn is_model_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.'
}

/// Classifies whether a heading, table header, or row label refers to Standard (`Some(true)`),
/// a non-Standard service tier like Flex/Batch/Priority/Fast/Ultrafast (`Some(false)`),
/// or is tier-neutral (`None`).
fn classify_service_tier_hint(text: &str) -> Option<bool> {
    let mut saw_standard = false;
    for raw_tok in text.split(|c: char| !c.is_ascii_alphanumeric()) {
        if raw_tok.is_empty() {
            continue;
        }
        match raw_tok.to_ascii_lowercase().as_str() {
            "flex" | "batch" | "priority" | "fast" | "ultrafast" | "scale" => {
                return Some(false);
            }
            "standard" => {
                saw_standard = true;
            }
            _ => {}
        }
    }
    if saw_standard {
        Some(true)
    } else {
        None
    }
}

fn push_heading_tier(stack: &mut Vec<(u8, Option<bool>)>, level: u8, hint: Option<bool>) {
    while stack.last().is_some_and(|(l, _)| *l >= level) {
        stack.pop();
    }
    stack.push((level, hint));
}

fn stack_allows_standard(stack: &[(u8, Option<bool>)]) -> bool {
    for (_, hint) in stack.iter().rev() {
        if let Some(is_std) = hint {
            return *is_std;
        }
    }
    true
}

/// Pure parser (unit-testable offline) that extracts Standard-tier USD/1M token rows from
/// official HTML or Markdown documentation tables using longest-name token-boundary matching
/// and hierarchical heading/row service-tier filtering (so neutral subheadings like "Text models"
/// under a Flex section still inherit Flex and never overwrite Standard base rates).
pub fn parse_official_pricing_document(
    vendor: &str,
    source_url: &str,
    body: &str,
    current_catalog: &PricingCatalog,
) -> Vec<ParsedOfficialModelRate> {
    static HTML_BLOCK_RE: OnceLock<Regex> = OnceLock::new();
    static TD_RE: OnceLock<Regex> = OnceLock::new();
    static TAG_RE: OnceLock<Regex> = OnceLock::new();
    static DOLLAR_RE: OnceLock<Regex> = OnceLock::new();

    let html_block_re = HTML_BLOCK_RE.get_or_init(|| {
        Regex::new(r"(?is)<(h[1-6]|caption|tr)[^>]*>(.*?)</(?:h[1-6]|caption|tr)>|</table\s*>")
            .unwrap()
    });
    let td_re = TD_RE.get_or_init(|| Regex::new(r"(?is)<t[dh][^>]*>(.*?)</t[dh]>").unwrap());
    let tag_re = TAG_RE.get_or_init(|| Regex::new(r"(?is)<[^>]+>").unwrap());
    let dollar_re = DOLLAR_RE.get_or_init(|| Regex::new(r"\$\s*(\d+(?:\.\d+)?)").unwrap());

    // `(cells, section_allows_standard)`
    let mut row_entries: Vec<(Vec<String>, bool)> = Vec::new();
    let mut html_stack: Vec<(u8, Option<bool>)> = Vec::new();
    let mut html_table_standard = true;
    for caps in html_block_re.captures_iter(body) {
        let Some(tag_m) = caps.get(1) else {
            // Closing `</table>` pops table-local `<caption>` (level 7) and resets header hint
            while html_stack.last().is_some_and(|(l, _)| *l >= 7) {
                html_stack.pop();
            }
            html_table_standard = true;
            continue;
        };
        let tag = tag_m.as_str().to_ascii_lowercase();
        let inner = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        if tag == "tr" {
            let cells: Vec<String> = td_re
                .captures_iter(inner)
                .filter_map(|c| c.get(1))
                .map(|m| clean_cell_text(tag_re.replace_all(m.as_str(), " ").as_ref()))
                .filter(|s| !s.is_empty())
                .collect();
            if cells.len() >= 3 {
                let has_price = cells.iter().any(|c| dollar_re.is_match(c));
                if !has_price {
                    let joined = cells.join(" ");
                    html_table_standard = classify_service_tier_hint(&joined).unwrap_or(true);
                } else {
                    row_entries.push((
                        cells,
                        stack_allows_standard(&html_stack) && html_table_standard,
                    ));
                }
            }
        } else {
            let text = clean_cell_text(tag_re.replace_all(inner, " ").as_ref());
            if !text.is_empty() {
                let level = if tag == "caption" {
                    7
                } else {
                    tag.as_bytes()
                        .get(1)
                        .and_then(|b| b.checked_sub(b'0'))
                        .unwrap_or(6)
                };
                push_heading_tier(&mut html_stack, level, classify_service_tier_hint(&text));
                html_table_standard = true;
            }
        }
    }

    let mut md_stack: Vec<(u8, Option<bool>)> = Vec::new();
    let mut md_table_standard = true;
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            let hashes = trimmed.bytes().take_while(|&b| b == b'#').count().min(6) as u8;
            let cleaned = trimmed.trim_start_matches('#').trim();
            if !cleaned.is_empty() {
                push_heading_tier(
                    &mut md_stack,
                    hashes.max(1),
                    classify_service_tier_hint(cleaned),
                );
                md_table_standard = true;
            }
            continue;
        }
        if trimmed.starts_with("**") && trimmed.ends_with("**") && !trimmed.contains('|') {
            let cleaned = trimmed.trim_matches(|c: char| c == '*' || c.is_whitespace());
            if !cleaned.is_empty() {
                push_heading_tier(&mut md_stack, 7, classify_service_tier_hint(cleaned));
                md_table_standard = true;
            }
            continue;
        }
        if trimmed.starts_with('|') && trimmed.ends_with('|') && !trimmed.contains("---") {
            let cells: Vec<String> = trimmed
                .trim_matches('|')
                .split('|')
                .map(clean_cell_text)
                .filter(|s| !s.is_empty())
                .collect();
            if cells.len() >= 3 {
                let has_price = cells.iter().any(|c| dollar_re.is_match(c));
                if !has_price {
                    let joined = cells.join(" ");
                    md_table_standard = classify_service_tier_hint(&joined).unwrap_or(true);
                } else {
                    row_entries
                        .push((cells, stack_allows_standard(&md_stack) && md_table_standard));
                }
            }
        }
    }

    // Sort longest model ID / display name first so "gpt-5.4-mini" always wins over "gpt-5.4"!
    let mut known_rows = current_catalog.effective_rows();
    known_rows.sort_by(|a, b| {
        let len_a = a.model_id.len().max(a.display_name.len());
        let len_b = b.model_id.len().max(b.display_name.len());
        len_b.cmp(&len_a).then_with(|| a.model_id.cmp(&b.model_id))
    });

    // Maps model_id -> `(rate, explicit_standard)` so an explicit Standard row always wins
    let mut found: BTreeMap<String, (ParsedOfficialModelRate, bool)> = BTreeMap::new();

    for (cells, section_is_standard) in row_entries {
        let first = cells[0].to_ascii_lowercase();
        let matched = known_rows.iter().find(|r| {
            r.vendor.eq_ignore_ascii_case(vendor)
                && (contains_model_token(&first, &r.model_id)
                    || contains_model_token(&first, &r.display_name.to_ascii_lowercase()))
        });
        let Some(target) = matched else {
            continue;
        };

        // Inspect both the model cell (excluding the model name itself) and any non-price cells
        // (such as a Service Tier column) for Flex / Batch / Priority / Fast / Ultrafast / Standard.
        let mut remainder = first
            .replace(&target.model_id, " ")
            .replace(&target.display_name.to_ascii_lowercase(), " ");
        for cell in cells.iter().skip(1) {
            if !dollar_re.is_match(cell) {
                remainder.push(' ');
                remainder.push_str(cell);
            }
        }
        let row_tier_hint = classify_service_tier_hint(&remainder);
        if row_tier_hint == Some(false) {
            continue;
        }
        let explicit_standard = row_tier_hint == Some(true);
        if !explicit_standard && !section_is_standard {
            continue;
        }

        let mut prices: Vec<f64> = Vec::new();
        for cell in cells.iter().skip(1) {
            if let Some(cap) = dollar_re.captures(cell) {
                if let Ok(val) = cap[1].parse::<f64>() {
                    if is_valid_rate(val) {
                        prices.push(val);
                    }
                }
            }
        }

        let tuple = match prices.as_slice() {
            [inp, out] if *out >= *inp => PricingRateTuple {
                input_per_m: *inp,
                cache_read_per_m: (*inp * 0.1).min(*inp),
                cache_write_per_m: *inp * 1.25,
                output_per_m: *out,
            },
            [inp, cr, out] if *out >= *inp && *cr <= *inp => PricingRateTuple {
                input_per_m: *inp,
                cache_read_per_m: *cr,
                cache_write_per_m: *inp * 1.25,
                output_per_m: *out,
            },
            [inp, cr, cw, out] if *out >= *inp && *cr <= *inp => PricingRateTuple {
                input_per_m: *inp,
                cache_read_per_m: *cr,
                cache_write_per_m: *cw,
                output_per_m: *out,
            },
            _ => continue,
        };

        let candidate = ParsedOfficialModelRate {
            model_id: target.model_id.clone(),
            display_name: target.display_name.clone(),
            vendor: target.vendor.clone(),
            rates: tuple,
            source_url: source_url.to_string(),
        };
        match found.get_mut(&target.model_id) {
            Some((existing, was_explicit)) => {
                if explicit_standard && !*was_explicit {
                    *existing = candidate;
                    *was_explicit = true;
                }
            }
            None => {
                found.insert(target.model_id.clone(), (candidate, explicit_standard));
            }
        }
    }

    found.into_values().map(|(r, _)| r).collect()
}

fn clean_cell_text(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn build_pricing_diff_report(
    current: &PricingCatalog,
    sources: Vec<OfficialSourceStatus>,
    parsed: Vec<ParsedOfficialModelRate>,
    now_ms: i64,
) -> PricingDiffReport {
    build_pricing_diff_report_with_existing(current, None, sources, parsed, now_ms)
}

pub fn build_pricing_diff_report_with_existing(
    current: &PricingCatalog,
    existing_fetched_path: Option<&Path>,
    sources: Vec<OfficialSourceStatus>,
    parsed: Vec<ParsedOfficialModelRate>,
    now_ms: i64,
) -> PricingDiffReport {
    build_dated_pricing_diff(
        current,
        existing_fetched_path,
        sources,
        parsed.into_iter().map(|rate| (rate, None, None)),
        now_ms,
    )
}

type DatedRate = (ParsedOfficialModelRate, Option<i64>, Option<i64>);

fn build_dated_pricing_diff(
    current: &PricingCatalog,
    existing_fetched_path: Option<&Path>,
    mut sources: Vec<OfficialSourceStatus>,
    parsed: impl IntoIterator<Item = DatedRate>,
    now_ms: i64,
) -> PricingDiffReport {
    let captured = read_fetched_file(existing_fetched_path).and_then(|raw| {
        let version = fetched_version(raw.as_deref());
        let file = raw
            .map(|raw| toml::from_str::<CatalogFile>(&raw))
            .transpose()
            .context("现有价格缓存无法解析，请先修复本地文件")?;
        if let Some(file) = &file {
            validate_fetched_catalog(file)?;
        }
        Ok((file, version))
    });
    let (file, file_version) = match captured {
        Ok(captured) => captured,
        Err(err) => {
            sources.push(OfficialSourceStatus {
                vendor: "本地价格缓存".to_owned(),
                url: String::new(),
                ok: false,
                parsed_models: 0,
                error: Some(format!("{err:#}")),
            });
            return PricingDiffReport {
                checked_at_ms: now_ms,
                sources,
                entries: Vec::new(),
                proposed_toml: None,
                file_version: None,
            };
        }
    };
    let on_disk = existing_fetched_path.and_then(|_| {
        PricingCatalog::from_layers(file.clone(), &BTreeMap::new(), &BTreeMap::new()).ok()
    });
    let reference = on_disk.as_ref().unwrap_or(current);
    let existing_map: BTreeMap<String, EffectivePricingRow> = reference
        .effective_rows_at(now_ms)
        .into_iter()
        .map(|r| (r.model_id.clone(), r))
        .collect();

    // Load previously applied fetched models so applying a new update NEVER drops earlier models!
    let mut merged_specs: BTreeMap<String, ModelCatalogSpec> = file
        .into_iter()
        .flat_map(|file| file.models)
        .map(|spec| (normalize_model_id(&spec.id), spec))
        .collect();

    let mut entries = Vec::new();
    let mut has_any_change = false;
    let effective_dt = DateTime::<Utc>::from_timestamp_millis(now_ms).unwrap_or_else(Utc::now);
    let today_str = effective_dt.format("%Y-%m-%d").to_string();
    let day_start_ms = effective_dt
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .expect("midnight")
        .and_utc()
        .timestamp_millis();

    for (item, effective_from, effective_to) in parsed {
        let key = reference.canonical_model_id(&item.model_id);
        let rule = reference.rules.iter().find(|rule| rule.id == key);
        let cur_tuple = existing_map.get(&key).map(|r| PricingRateTuple {
            input_per_m: r.input_per_m,
            cache_read_per_m: r.cache_read_per_m,
            cache_write_per_m: r.cache_write_per_m,
            output_per_m: r.output_per_m,
        });
        let status = match &cur_tuple {
            None => "added",
            Some(c)
                if (c.input_per_m - item.rates.input_per_m).abs() > 1e-6
                    || (c.cache_read_per_m - item.rates.cache_read_per_m).abs() > 1e-6
                    || (c.cache_write_per_m - item.rates.cache_write_per_m).abs() > 1e-6
                    || (c.output_per_m - item.rates.output_per_m).abs() > 1e-6 =>
            {
                "changed"
            }
            Some(_) => "unchanged",
        };
        if status != "unchanged" {
            has_any_change = true;
            let match_mode = if rule.is_some_and(|rule| !rule.exact_or_dated) {
                "prefix"
            } else {
                "exact_or_dated"
            }
            .to_owned();
            let timeline = rule.map_or(&[][..], |rule| rule.periods.as_slice());
            let start = select_period(timeline, now_ms)
                .and_then(|p| p.effective_from_ms)
                .into_iter()
                .chain(effective_from)
                .fold(day_start_ms, i64::max);
            let previous_spec = merged_specs.get_mut(&key);
            let next_scheduled = timeline
                .iter()
                .filter_map(|period| period.effective_from_ms)
                .chain(
                    previous_spec
                        .iter()
                        .flat_map(|spec| spec.periods.iter())
                        .filter_map(|p| {
                            parse_rfc3339_ms(p.effective_from.as_deref()).ok().flatten()
                        }),
                )
                .filter(|&ms| ms > start)
                .min();
            let end = min_opt_i64(next_scheduled, effective_to);
            let new_period = PricePeriodSpec {
                version: format!("{}@fetched-{}", key, today_str),
                effective_from: Some(price_date(start)),
                effective_to: end.map(price_date),
                input_per_m: item.rates.input_per_m,
                cache_read_per_m: item.rates.cache_read_per_m,
                cache_write_per_m: item.rates.cache_write_per_m,
                output_per_m: item.rates.output_per_m,
            };
            if let Some(prev_spec) = previous_spec {
                insert_fetched_period(&mut prev_spec.periods, new_period, start, next_scheduled);
            } else {
                merged_specs.insert(
                    key.clone(),
                    ModelCatalogSpec {
                        id: key,
                        aliases: Vec::new(),
                        display_name: item.display_name.clone(),
                        vendor: item.vendor.clone(),
                        match_mode,
                        source_url: Some(item.source_url.clone()),
                        long_context_threshold: None,
                        long_input_per_m: None,
                        long_cache_read_per_m: None,
                        long_output_per_m: None,
                        long_context_input_multiplier: None,
                        long_context_output_multiplier: None,
                        fast_multiplier: None,
                        fast_effective_from: None,
                        flex_multiplier: None,
                        ultrafast_tiers: Vec::new(),
                        periods: vec![new_period],
                    },
                );
            }
        }
        entries.push(PricingDiffEntry {
            model_id: item.model_id,
            display_name: item.display_name,
            vendor: item.vendor,
            status: status.to_string(),
            current: cur_tuple,
            fetched: item.rates,
            source_url: item.source_url,
        });
    }

    let proposed_toml = if !has_any_change {
        None
    } else {
        toml::to_string_pretty(&CatalogFile {
            schema_version: 1,
            catalog_date: today_str,
            fallback: None,
            models: merged_specs.into_values().collect(),
        })
        .ok()
    };

    PricingDiffReport {
        checked_at_ms: now_ms,
        sources,
        entries,
        proposed_toml,
        file_version: Some(file_version),
    }
}

fn price_date(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .expect("validated price date")
        .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
}

fn insert_fetched_period(
    periods: &mut Vec<PricePeriodSpec>,
    new: PricePeriodSpec,
    start: i64,
    next_scheduled: Option<i64>,
) {
    let start_of = |period: &PricePeriodSpec| {
        parse_rfc3339_ms(period.effective_from.as_deref())
            .ok()
            .flatten()
    };
    let end_of = |period: &PricePeriodSpec| {
        parse_rfc3339_ms(period.effective_to.as_deref())
            .ok()
            .flatten()
    };
    // A bounded feed price can expire before the existing timeline's next change.
    // Keep the remainder of the old period, up to that scheduled change.
    let resumed = end_of(&new)
        .filter(|end| Some(*end) != next_scheduled)
        .and_then(|end| {
            let old = periods
                .iter()
                .filter(|period| start_of(period).is_none_or(|ms| ms <= start))
                .max_by_key(|period| start_of(period))?;
            let resume_end = min_opt_i64(end_of(old), next_scheduled);
            if resume_end.is_some_and(|ms| ms <= end) {
                return None;
            }
            let mut remainder = old.clone();
            remainder.effective_from.clone_from(&new.effective_to);
            remainder.effective_to = resume_end.map(price_date);
            Some(remainder)
        });
    periods.retain(|period| start_of(period) != Some(start));
    for period in periods
        .iter_mut()
        .filter(|period| start_of(period).is_none_or(|ms| ms < start))
    {
        if end_of(period).is_none_or(|end| end > start) {
            period.effective_to.clone_from(&new.effective_from);
        }
    }
    periods.push(new);
    periods.extend(resumed);
    periods.sort_by_key(start_of);
}

fn read_fetched_file(path: Option<&Path>) -> Result<Option<String>> {
    let Some(path) = path else {
        return Ok(None);
    };
    match fs::read_to_string(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("无法读取价格缓存 {}", path.display())),
    }
}

fn fetched_version(raw: Option<&str>) -> String {
    raw.map(|raw| format!("{:x}", Sha256::digest(raw.as_bytes())))
        .unwrap_or_else(|| "missing".to_owned())
}

pub fn apply_fetched_pricing_toml(path: &Path, toml_text: &str) -> Result<usize> {
    write_fetched_pricing(path, toml_text, None, |_| Ok(())).map(|(count, ())| count)
}

pub fn apply_fetched_pricing_preview(
    path: &Path,
    toml_text: &str,
    file_version: &str,
) -> Result<usize> {
    write_fetched_pricing(path, toml_text, Some(file_version), |_| Ok(())).map(|(count, ())| count)
}

fn validate_fetched_catalog(catalog: &CatalogFile) -> Result<()> {
    if catalog.schema_version != 1 {
        bail!("不支持的价格表 schema_version: {}", catalog.schema_version);
    }
    let mut model_ids = std::collections::HashSet::new();
    for spec in &catalog.models {
        let id = normalize_model_id(&spec.id);
        if id.is_empty() || !model_ids.insert(id) {
            bail!("价格表含空模型 ID 或重复模型");
        }
        compile_model_spec(spec.clone(), "fetched")?;
    }
    Ok(())
}

pub(crate) fn write_fetched_pricing<T>(
    path: &Path,
    toml_text: &str,
    file_version: Option<&str>,
    prepare: impl FnOnce(CatalogFile) -> Result<T>,
) -> Result<(usize, T)> {
    let parsed: CatalogFile = toml::from_str(toml_text).context("待应用的价格表 TOML 格式无效")?;
    validate_fetched_catalog(&parsed)?;
    let count = parsed.models.len();
    let lock_path = path.with_extension("toml.lock");
    if let Some(parent) = lock_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .context("无法打开价格缓存写入锁")?;
    lock.lock().context("无法获取价格缓存写入锁")?;
    if let Some(version) = file_version {
        if fetched_version(read_fetched_file(Some(path))?.as_deref()) != version {
            bail!("价格缓存已被其他操作更新，请重新检查并确认差异");
        }
    }
    let prepared = prepare(parsed)?;
    write_string_atomic(path, toml_text)?;
    Ok((count, prepared))
}

#[cfg(feature = "official-pricing-fetch")]
fn active_feed_rates(text: &str, url: &str, at_ms: i64) -> Result<Vec<DatedRate>> {
    let catalog = parse_fetched(text)?;
    let catalog_start = catalog_start_ms(&catalog.catalog_date);
    let mut rates = Vec::new();
    for spec in catalog.models {
        let mut rule = compile_model_spec(spec, "fetched")?;
        if catalog_start.is_some() {
            for period in &mut rule.periods {
                period.effective_from_ms = period.effective_from_ms.or(catalog_start);
            }
            rule.periods.sort_by_key(|period| period.effective_from_ms);
        }
        let Some(period) = select_period(&rule.periods, at_ms) else {
            continue;
        };
        let next = rule
            .periods
            .iter()
            .filter_map(|p| p.effective_from_ms)
            .find(|&ms| ms > at_ms);
        let end = min_opt_i64(period.effective_to_ms, next);
        rates.push((
            ParsedOfficialModelRate {
                model_id: rule.id,
                display_name: rule.display_name,
                vendor: rule.vendor,
                rates: PricingRateTuple {
                    input_per_m: period.input_per_m,
                    cache_read_per_m: period.cache_read_per_m,
                    cache_write_per_m: period.cache_write_per_m,
                    output_per_m: period.output_per_m,
                },
                source_url: url.to_owned(),
            },
            period.effective_from_ms,
            end,
        ));
    }
    Ok(rates)
}

#[cfg(feature = "official-pricing-fetch")]
pub fn preview_official_pricing_update(
    current: &PricingCatalog,
    custom_feed_url: Option<&str>,
    existing_fetched_path: Option<&Path>,
) -> PricingDiffReport {
    let now_ms = Utc::now().timestamp_millis();
    let client = match reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(12))
        .user_agent("ai-quota-pricing-check/0.1 (read-only public docs)")
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return PricingDiffReport {
                checked_at_ms: now_ms,
                sources: vec![OfficialSourceStatus {
                    vendor: "Client".to_string(),
                    url: String::new(),
                    ok: false,
                    parsed_models: 0,
                    error: Some(format!("初始化 HTTP 客户端失败: {e}")),
                }],
                entries: Vec::new(),
                proposed_toml: None,
                file_version: None,
            };
        }
    };

    let mut sources = Vec::new();
    let mut parsed_all = Vec::new();

    if let Some(url) = custom_feed_url.map(str::trim).filter(|u| !u.is_empty()) {
        match client.get(url).send().and_then(|r| r.error_for_status()) {
            Ok(resp) => match resp.text() {
                Ok(text) => match active_feed_rates(&text, url, now_ms) {
                    Ok(rates) => {
                        sources.push(OfficialSourceStatus {
                            vendor: "Custom Feed".to_string(),
                            url: url.to_string(),
                            ok: !rates.is_empty(),
                            parsed_models: rates.len(),
                            error: rates
                                .is_empty()
                                .then(|| "自定义价格源没有当前生效的价格".to_owned()),
                        });
                        return build_dated_pricing_diff(
                            current,
                            existing_fetched_path,
                            sources,
                            rates,
                            now_ms,
                        );
                    }
                    Err(e) => sources.push(OfficialSourceStatus {
                        vendor: "Custom Feed".to_string(),
                        url: url.to_string(),
                        ok: false,
                        parsed_models: 0,
                        error: Some(format!("解析自定义价格 TOML 失败: {e}")),
                    }),
                },
                Err(e) => sources.push(OfficialSourceStatus {
                    vendor: "Custom Feed".to_string(),
                    url: url.to_string(),
                    ok: false,
                    parsed_models: 0,
                    error: Some(format!("读取响应失败: {e}")),
                }),
            },
            Err(e) => sources.push(OfficialSourceStatus {
                vendor: "Custom Feed".to_string(),
                url: url.to_string(),
                ok: false,
                parsed_models: 0,
                error: Some(format!("请求失败: {e}")),
            }),
        }
    }

    for (vendor, url) in OFFICIAL_PRICING_URLS {
        match client.get(*url).send().and_then(|r| r.error_for_status()) {
            Ok(resp) => match resp.text() {
                Ok(body) => {
                    let parsed = parse_official_pricing_document(vendor, url, &body, current);
                    let count = parsed.len();
                    let err = if count == 0 {
                        Some(
                            "页面可达但未匹配到静态价格表（可能由前端脚本动态渲染或已改版），可点击打开官网手动核对"
                                .to_string(),
                        )
                    } else {
                        None
                    };
                    parsed_all.extend(parsed);
                    sources.push(OfficialSourceStatus {
                        vendor: (*vendor).to_string(),
                        url: (*url).to_string(),
                        ok: count > 0,
                        parsed_models: count,
                        error: err,
                    });
                }
                Err(e) => sources.push(OfficialSourceStatus {
                    vendor: (*vendor).to_string(),
                    url: (*url).to_string(),
                    ok: false,
                    parsed_models: 0,
                    error: Some(format!("读取响应体失败: {e}")),
                }),
            },
            Err(e) => sources.push(OfficialSourceStatus {
                vendor: (*vendor).to_string(),
                url: (*url).to_string(),
                ok: false,
                parsed_models: 0,
                error: Some(format!("拉取官方页面失败: {e}")),
            }),
        }
    }

    build_pricing_diff_report_with_existing(
        current,
        existing_fetched_path,
        sources,
        parsed_all,
        now_ms,
    )
}

#[cfg(not(feature = "official-pricing-fetch"))]
pub fn preview_official_pricing_update(
    _current: &PricingCatalog,
    _custom_feed_url: Option<&str>,
    _existing_fetched_path: Option<&Path>,
) -> PricingDiffReport {
    PricingDiffReport {
        checked_at_ms: Utc::now().timestamp_millis(),
        sources: vec![OfficialSourceStatus {
            vendor: "Offline Build".to_string(),
            url: String::new(),
            ok: false,
            parsed_models: 0,
            error: Some("当前构建未启用 official-pricing-fetch 特性".to_string()),
        }],
        entries: Vec::new(),
        proposed_toml: None,
        file_version: None,
    }
}

#[cfg(all(test, feature = "official-pricing-fetch"))]
mod tests {
    use super::*;

    #[test]
    fn custom_feed_imports_only_the_active_interval_and_preserves_cached_history() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("pricing.fetched.toml");
        let model = r#"
[[models]]
id = "fixture-model"
display_name = "Fixture"
vendor = "Fixture"
"#;
        let period = |name, price, start, end| {
            format!(
                r#"
[[models.periods]]
version = "{name}"
effective_from = "{start}T00:00:00Z"
effective_to = "{end}T00:00:00Z"
input_per_m = {price}
cache_read_per_m = 0.0
cache_write_per_m = 0.0
output_per_m = 0.0
"#
            )
        };
        let cached = format!(
            "{model}{}",
            period("cached", 1.0, "2026-01-01", "2030-01-01")
        );
        apply_fetched_pricing_toml(&path, &cached).unwrap();
        let feed = format!(
            "{model}{}{}",
            period("current", 2.0, "2026-11-02", "2027-01-01"),
            period("future", 9.0, "2027-01-01", "2030-01-01")
        );
        let at = |date| parse_rfc3339_ms(Some(date)).unwrap().unwrap();
        let now = at("2026-12-03T17:00:00Z");
        let rates = active_feed_rates(&feed, "fixture", now).unwrap();
        let report = build_dated_pricing_diff(
            &PricingCatalog::builtin_only(),
            Some(&path),
            vec![],
            rates,
            now,
        );
        assert_eq!(report.entries[0].fetched.input_per_m, 2.0);
        apply_fetched_pricing_preview(
            &path,
            &report.proposed_toml.unwrap(),
            &report.file_version.unwrap(),
        )
        .unwrap();
        let catalog = PricingCatalog::load(Some(&path), &BTreeMap::new()).unwrap();
        let price = |time| {
            catalog
                .resolve("fixture-model", time, ServiceTier::Standard)
                .unwrap()
                .input_per_m
        };
        assert_eq!(price(at("2026-12-02T17:00:00Z")), 1.0);
        assert_eq!(price(now), 2.0);
        assert_eq!(price(at("2027-01-01T00:00:00Z")), 1.0);
        assert!(
            active_feed_rates(&feed, "fixture", at("2030-01-01T00:00:00Z"))
                .unwrap()
                .is_empty()
        );
    }
}
