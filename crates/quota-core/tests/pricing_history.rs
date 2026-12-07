use quota_core::model::{PricingRateTuple, ProviderId, ServiceTier, UsageEvent};
use quota_core::pricing::{
    apply_fetched_pricing_toml, build_pricing_diff_report, build_pricing_diff_report_with_existing,
    parse_official_pricing_document, ParsedOfficialModelRate, PricingCatalog,
};
use std::fs;
use tempfile::tempdir;

mod common;
use common::ts;

#[test]
fn codex_pricing_matches_historical_dates_service_tiers_and_272k_boundary() {
    let cat = PricingCatalog::builtin_only();

    // GPT-6.2 Sol launch boundary: 1ms before launch is unpriced, at launch is priced
    let launch = ts("2026-11-17T00:00:00Z");
    assert!(cat
        .resolve("gpt-6.2-sol", launch - 1, ServiceTier::Standard)
        .is_none());
    let p_std = cat
        .resolve("gpt-6.2-sol", launch, ServiceTier::Standard)
        .unwrap();
    assert!((p_std.input_per_m - 2.0).abs() < 1e-9);
    assert!((p_std.cache_read_per_m - 0.1).abs() < 1e-9);
    assert!((p_std.cache_write_per_m - 2.5).abs() < 1e-9);
    assert!((p_std.output_per_m - 10.0).abs() < 1e-9);

    // Dated snapshot suffix and alias normalization
    assert_eq!(
        cat.resolve("gpt-6.2-sol-2026-11-17", launch, ServiceTier::Standard)
            .unwrap()
            .normalized_model,
        "gpt-6.2-sol"
    );
    assert_eq!(
        cat.resolve("gpt-5.6", ts("2026-08-20T23:59:59Z"), ServiceTier::Standard)
            .unwrap()
            .input_per_m,
        5.0
    );
    assert_eq!(
        cat.resolve("gpt-5.6", ts("2026-08-21T00:00:00Z"), ServiceTier::Standard)
            .unwrap()
            .input_per_m,
        4.0
    );

    // Service tiers on GPT-6.2 Sol: Fast = 2x, Flex = unpriced, Ultrafast = 3x then 6x on 2027-03-01 PST
    let p_fast = cat
        .resolve("gpt-6.2-sol", launch, ServiceTier::Fast)
        .unwrap();
    assert!((p_fast.input_per_m - 4.0).abs() < 1e-9);
    assert!((p_fast.output_per_m - 20.0).abs() < 1e-9);
    assert!(cat
        .resolve("gpt-6.2-sol", launch, ServiceTier::Flex)
        .is_none());

    let uf_promo = cat
        .resolve(
            "gpt-6.2-sol",
            ts("2027-03-01T07:59:59Z"),
            ServiceTier::Ultrafast,
        )
        .unwrap();
    assert!((uf_promo.input_per_m - 6.0).abs() < 1e-9);
    let uf_list = cat
        .resolve(
            "gpt-6.2-sol",
            ts("2027-03-01T08:00:00Z"),
            ServiceTier::Ultrafast,
        )
        .unwrap();
    assert!((uf_list.input_per_m - 12.0).abs() < 1e-9);

    // 272,000 vs 272,001 long-context threshold (2x input/cache, 1.5x output)
    let make_ev = |uncached: u64, cached: u64| UsageEvent {
        id: "e".into(),
        provider: ProviderId::Codex,
        source: "rollout".into(),
        session_id: "s".into(),
        session_title: None,
        timestamp_ms: launch + 1_000,
        model: "gpt-6.2-sol".into(),
        service_tier: ServiceTier::Standard,
        uncached_input_tokens: uncached,
        cache_read_tokens: cached,
        cache_write_tokens: 0,
        output_tokens: 10_000,
        reasoning_tokens: 2_000,
        duration_ms: None,
        output_duration_ms: None,
        response_end_ms: None,
        response_received_at_ms: None,
        limit_ids: vec!["codex".into()],
        source_path: "r.jsonl".into(),
        source_line: 1,
    };

    let at_thresh = cat.calculate_event(&make_ev(72_000, 200_000)); // 272,000
    assert!(!at_thresh.long_context_applied);
    let expected_std = (72_000.0 * 2.0 + 200_000.0 * 0.1 + 10_000.0 * 10.0) / 1e6;
    assert!((at_thresh.total_usd - expected_std).abs() < 1e-9);

    let over_thresh = cat.calculate_event(&make_ev(72_001, 200_000)); // 272,001
    assert!(over_thresh.long_context_applied);
    let expected_long = (72_001.0 * 4.0 + 200_000.0 * 0.2 + 10_000.0 * 15.0) / 1e6;
    assert!((over_thresh.total_usd - expected_long).abs() < 1e-9);
}

#[test]
fn official_pricing_document_parser_generates_diff_and_applies_safely() {
    let current = PricingCatalog::builtin_only();
    let html = r#"
        <table>
            <tr><th>Model</th><th>Input</th><th>Cached Input</th><th>Output</th></tr>
            <tr><td>GPT-6.2 Sol</td><td>$1.50</td><td>$0.08</td><td>$7.50</td></tr>
            <tr><td>GPT-6.2 Astra</td><td>$8.00</td><td>$0.40</td><td>$40.00</td></tr>
        </table>
    "#;
    let parsed = parse_official_pricing_document(
        "OpenAI",
        "https://developers.openai.com/api/docs/pricing",
        html,
        &current,
    );
    assert_eq!(parsed.len(), 2);
    let report = build_pricing_diff_report(&current, vec![], parsed, 1_795_000_000_000);
    let sol = report
        .entries
        .iter()
        .find(|e| e.model_id == "gpt-6.2-sol")
        .unwrap();
    assert_eq!(sol.status, "changed");
    assert!((sol.fetched.input_per_m - 1.50).abs() < 1e-9);

    let dir = tempdir().unwrap();
    let fetched_path = dir.path().join("pricing.fetched.toml");
    let toml_str = report.proposed_toml.as_deref().unwrap();
    let written = apply_fetched_pricing_toml(&fetched_path, toml_str).unwrap();
    assert_eq!(written, 1);

    let reloaded = PricingCatalog::load(Some(&fetched_path), &Default::default()).unwrap();
    let updated = reloaded
        .resolve(
            "gpt-6.2-sol",
            ts("2026-11-29T00:00:00Z"),
            ServiceTier::Standard,
        )
        .unwrap();
    assert_eq!(updated.source, "fetched");
    assert!((updated.input_per_m - 1.50).abs() < 1e-9);
}

#[test]
fn pricing_update_preserves_history_sequential_models_longest_match_fast_date_and_cache_write() {
    let dir = tempdir().unwrap();
    let fetched_path = dir.path().join("pricing.fetched.toml");
    let current = PricingCatalog::builtin_only();

    // P2-7 Fast effective date: gpt-5.6-sol Fast starts 2026-07-30 (NOT 2026-07-09!)
    assert!(current
        .resolve("gpt-5.6-sol", ts("2026-07-29T23:59:59Z"), ServiceTier::Fast)
        .is_none());
    let fast_aug = current
        .resolve("gpt-5.6-sol", ts("2026-08-01T00:00:00Z"), ServiceTier::Fast)
        .unwrap();
    assert_eq!(fast_aug.effective_from_ms, Some(ts("2026-07-30T00:00:00Z")));

    // P1-4 Longest model match: gpt-5.4-mini row MUST NOT be attributed to gpt-5.4
    let mini_html = r#"
        <table>
            <tr><th>Model</th><th>Input</th><th>Cached Input</th><th>Output</th></tr>
            <tr><td>gpt-5.4-mini</td><td>$0.75</td><td>$0.08</td><td>$4.50</td></tr>
        </table>
    "#;
    let parsed_mini = parse_official_pricing_document(
        "OpenAI",
        "https://developers.openai.com/api/docs/pricing",
        mini_html,
        &current,
    );
    assert_eq!(parsed_mini.len(), 1);
    assert_eq!(parsed_mini[0].model_id, "gpt-5.4-mini");

    // P1-4 Historical timeline preservation on pricing update
    let update_ms = ts("2026-11-29T12:00:00Z");
    let sol56_html = r#"
        <table>
            <tr><th>Model</th><th>Input</th><th>Cached Input</th><th>Output</th></tr>
            <tr><td>gpt-5.6-sol</td><td>$6.00</td><td>$0.30</td><td>$30.00</td></tr>
        </table>
    "#;
    let parsed_56 = parse_official_pricing_document(
        "OpenAI",
        "https://developers.openai.com/api/docs/pricing",
        sol56_html,
        &current,
    );
    let rep1 = build_pricing_diff_report_with_existing(
        &current,
        Some(&fetched_path),
        vec![],
        parsed_56,
        update_ms,
    );
    apply_fetched_pricing_toml(&fetched_path, rep1.proposed_toml.as_deref().unwrap()).unwrap();

    let after1 = PricingCatalog::load(Some(&fetched_path), &Default::default()).unwrap();
    // Pre-launch remains unpriced
    assert!(after1
        .resolve(
            "gpt-5.6-sol",
            ts("2026-07-08T23:59:59Z"),
            ServiceTier::Standard
        )
        .is_none());
    // July historical period STILL $5/M (NOT overwritten to $6/M!)
    assert!(
        (after1
            .resolve(
                "gpt-5.6-sol",
                ts("2026-07-15T00:00:00Z"),
                ServiceTier::Standard
            )
            .unwrap()
            .input_per_m
            - 5.0)
            .abs()
            < 1e-9
    );
    // September historical period STILL $4/M
    assert!(
        (after1
            .resolve(
                "gpt-5.6-sol",
                ts("2026-09-01T00:00:00Z"),
                ServiceTier::Standard
            )
            .unwrap()
            .input_per_m
            - 4.0)
            .abs()
            < 1e-9
    );
    // On/after fetched update date uses $6/M
    let new_56 = after1
        .resolve("gpt-5.6-sol", update_ms, ServiceTier::Standard)
        .unwrap();
    assert_eq!(new_56.source, "fetched");
    assert!((new_56.input_per_m - 6.0).abs() < 1e-9);

    // P1-4 Sequential update for a second model MUST preserve gpt-5.6-sol in pricing.fetched.toml
    let sol62_html = r#"
        <table>
            <tr><th>Model</th><th>Input</th><th>Cached Input</th><th>Output</th></tr>
            <tr><td>GPT-6.2 Sol</td><td>$1.80</td><td>$0.09</td><td>$9.00</td></tr>
        </table>
    "#;
    let parsed_62 = parse_official_pricing_document(
        "OpenAI",
        "https://developers.openai.com/api/docs/pricing",
        sol62_html,
        &after1,
    );
    let rep2 = build_pricing_diff_report_with_existing(
        &after1,
        Some(&fetched_path),
        vec![],
        parsed_62,
        update_ms + 86_400_000,
    );
    apply_fetched_pricing_toml(&fetched_path, rep2.proposed_toml.as_deref().unwrap()).unwrap();

    let after2 = PricingCatalog::load(Some(&fetched_path), &Default::default()).unwrap();
    assert!(
        (after2
            .resolve("gpt-5.6-sol", update_ms + 86_400_000, ServiceTier::Standard)
            .unwrap()
            .input_per_m
            - 6.0)
            .abs()
            < 1e-9,
        "previously applied gpt-5.6-sol price must survive subsequent updates"
    );
    assert!(
        (after2
            .resolve("gpt-6.2-sol", update_ms + 86_400_000, ServiceTier::Standard)
            .unwrap()
            .input_per_m
            - 1.80)
            .abs()
            < 1e-9
    );

    // P2-7 cache_write_per_m-only change must be detected as "changed", never "unchanged"
    let cw_only = vec![ParsedOfficialModelRate {
        model_id: "gpt-6.2-sol".into(),
        display_name: "GPT-6.2 Sol".into(),
        vendor: "OpenAI".into(),
        rates: PricingRateTuple {
            input_per_m: 2.0,
            cache_read_per_m: 0.1,
            cache_write_per_m: 3.25, // built-in is 2.5
            output_per_m: 10.0,
        },
        source_url: "https://developers.openai.com/api/docs/pricing".into(),
    }];
    let rep_cw = build_pricing_diff_report(&current, vec![], cw_only, update_ms);
    assert_eq!(rep_cw.entries[0].status, "changed");
    assert!(rep_cw.proposed_toml.is_some());
}

#[test]
fn pricing_finite_fetched_interval_preserves_later_builtin_and_filters_flex_rows() {
    let dir = tempdir().unwrap();
    let fetched_path = dir.path().join("pricing.fetched.toml");

    // P1-4 Part A: Finite fetched period [2026-07-31, 2026-08-15) must NOT wipe 2026-08-21+ built-in $4/M!
    let finite_toml = r#"
catalog_date = "2026-11-29"

[[models]]
id = "gpt-5.6-sol"
display_name = "GPT-5.6 Sol"
vendor = "OpenAI"
match_mode = "exact_or_dated"

[[models.periods]]
version = "gpt-5.6-sol@fetched-promo"
effective_from = "2026-07-31T00:00:00Z"
effective_to = "2026-08-15T00:00:00Z"
input_per_m = 6.0
cache_read_per_m = 0.3
cache_write_per_m = 7.5
output_per_m = 30.0
"#;
    fs::write(&fetched_path, finite_toml).unwrap();
    let cat = PricingCatalog::load(Some(&fetched_path), &Default::default()).unwrap();

    assert!(cat
        .resolve(
            "gpt-5.6-sol",
            ts("2026-07-08T23:59:59Z"),
            ServiceTier::Standard
        )
        .is_none());
    assert!(
        (cat.resolve(
            "gpt-5.6-sol",
            ts("2026-07-15T00:00:00Z"),
            ServiceTier::Standard
        )
        .unwrap()
        .input_per_m
            - 5.0)
            .abs()
            < 1e-9
    );
    assert!(
        (cat.resolve(
            "gpt-5.6-sol",
            ts("2026-08-05T00:00:00Z"),
            ServiceTier::Standard
        )
        .unwrap()
        .input_per_m
            - 6.0)
            .abs()
            < 1e-9
    );
    assert!(
        (cat.resolve(
            "gpt-5.6-sol",
            ts("2026-08-18T00:00:00Z"),
            ServiceTier::Standard
        )
        .unwrap()
        .input_per_m
            - 5.0)
            .abs()
            < 1e-9
    );
    let post_aug21 = cat
        .resolve(
            "gpt-5.6-sol",
            ts("2026-08-25T00:00:00Z"),
            ServiceTier::Standard,
        )
        .expect("built-in $4/M period after 2026-08-21 must stay priced");
    assert!((post_aug21.input_per_m - 4.0).abs() < 1e-9);

    // P1-4 Part B: Flex rows placed BEFORE Standard (both tier-column and heading-section layouts)
    let html_flex_first = r#"
        <table>
            <tr><th>Model</th><th>Tier</th><th>Input</th><th>Cached Input</th><th>Output</th></tr>
            <tr><td>GPT-6.2 Sol</td><td>Flex</td><td>$1.00</td><td>$0.05</td><td>$5.00</td></tr>
            <tr><td>GPT-6.2 Sol</td><td>Standard</td><td>$2.00</td><td>$0.10</td><td>$10.00</td></tr>
        </table>
        <h3>Flex processing</h3>
        <table>
            <tr><th>Model</th><th>Input</th><th>Cached Input</th><th>Output</th></tr>
            <tr><td>GPT-6.2 Astra</td><td>$5.00</td><td>$0.25</td><td>$25.00</td></tr>
        </table>
        <h3>Standard</h3>
        <table>
            <tr><th>Model</th><th>Input</th><th>Cached Input</th><th>Output</th></tr>
            <tr><td>GPT-6.2 Astra</td><td>$10.00</td><td>$0.50</td><td>$50.00</td></tr>
        </table>
    "#;
    let parsed = parse_official_pricing_document(
        "OpenAI",
        "https://developers.openai.com/api/docs/pricing",
        html_flex_first,
        &PricingCatalog::builtin_only(),
    );
    let sol = parsed.iter().find(|p| p.model_id == "gpt-6.2-sol").unwrap();
    assert!(
        (sol.rates.input_per_m - 2.0).abs() < 1e-9,
        "Flex $1/M row must never overwrite Standard $2/M"
    );
    let astra = parsed
        .iter()
        .find(|p| p.model_id == "gpt-6.2-astra")
        .unwrap();
    assert!(
        (astra.rates.input_per_m - 10.0).abs() < 1e-9,
        "Flex section $5/M row must never overwrite Standard $10/M"
    );
}

#[test]
fn pricing_heading_hierarchy_and_prelaunch_fetched_cache_clamp() {
    let builtin = PricingCatalog::builtin_only();

    // P1-4 Part A: Neutral subheading ("Text models") under Flex heading MUST inherit Flex in BOTH HTML and Markdown
    let html = r#"
        <h2>Flex</h2>
        <h3>Text models</h3>
        <table>
            <tr><th>Model</th><th>Input</th><th>Cached Input</th><th>Output</th></tr>
            <tr><td>GPT-6.2 Sol</td><td>$1.00</td><td>$0.05</td><td>$5.00</td></tr>
        </table>
        <h2>Standard</h2>
        <h3>Text models</h3>
        <table>
            <tr><th>Model</th><th>Input</th><th>Cached Input</th><th>Output</th></tr>
            <tr><td>GPT-6.2 Sol</td><td>$2.00</td><td>$0.10</td><td>$10.00</td></tr>
        </table>
    "#;
    let parsed_html = parse_official_pricing_document(
        "OpenAI",
        "https://developers.openai.com/api/docs/pricing",
        html,
        &builtin,
    );
    let sol = parsed_html
        .iter()
        .find(|p| p.model_id == "gpt-6.2-sol")
        .unwrap();
    assert!(
        (sol.rates.input_per_m - 2.0).abs() < 1e-9,
        "HTML neutral subheading under Flex must still inherit Flex and skip $1/M"
    );

    let markdown = "\
## Flex
### Text models
| Model | Input | Cached Input | Output |
| --- | --- | --- | --- |
| GPT-6.2 Astra | $5.00 | $0.25 | $25.00 |

## Standard
### Text models
| Model | Input | Cached Input | Output |
| --- | --- | --- | --- |
| GPT-6.2 Astra | $10.00 | $0.50 | $50.00 |
";
    let parsed_md = parse_official_pricing_document(
        "OpenAI",
        "https://developers.openai.com/api/docs/pricing",
        markdown,
        &builtin,
    );
    let astra = parsed_md
        .iter()
        .find(|p| p.model_id == "gpt-6.2-astra")
        .unwrap();
    assert!(
        (astra.rates.input_per_m - 10.0).abs() < 1e-9,
        "Markdown neutral subheading under Flex must still inherit Flex and skip $5/M"
    );

    // P1-4 Part B: Old-format fetched cache dated BEFORE model launch (2026-07-01 vs 2026-07-09)
    // must NEVER price pre-launch timestamps!
    let dir = tempdir().unwrap();
    let fetched_path = dir.path().join("pricing.fetched.toml");
    let old_cache = r#"
catalog_date = "2026-07-01"

[[models]]
id = "gpt-5.6-sol"
display_name = "GPT-5.6 Sol"
vendor = "OpenAI"
match_mode = "exact_or_dated"

[[models.periods]]
version = "gpt-5.6-sol@legacy-fetched"
input_per_m = 6.0
cache_read_per_m = 0.3
cache_write_per_m = 7.5
output_per_m = 30.0
"#;
    fs::write(&fetched_path, old_cache).unwrap();
    let cat = PricingCatalog::load(Some(&fetched_path), &Default::default()).unwrap();
    assert!(
        cat.resolve(
            "gpt-5.6-sol",
            ts("2026-07-08T23:59:59Z"),
            ServiceTier::Standard
        )
        .is_none(),
        "fetched cache dated 2026-07-01 must NOT price gpt-5.6-sol before its 2026-07-09 launch"
    );
    let at_launch = cat
        .resolve(
            "gpt-5.6-sol",
            ts("2026-07-09T00:00:00Z"),
            ServiceTier::Standard,
        )
        .unwrap();
    assert!((at_launch.input_per_m - 6.0).abs() < 1e-9);
}

#[test]
fn scheduled_prices_survive_same_day_updates_and_clock_rollback() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("pricing.fetched.toml");
    let timeline = r#"
catalog_date = "2026-11-01"
[[models]]
id = "fixture-model"
display_name = "Fixture"
vendor = "Fixture"
match_mode = "exact_or_dated"
[[models.periods]]
version = "current"
effective_from = "2026-11-01T00:00:00Z"
effective_to = "2027-01-01T00:00:00Z"
input_per_m = 2.0
cache_read_per_m = 0.1
cache_write_per_m = 2.0
output_per_m = 2.0
[[models.periods]]
version = "scheduled"
effective_from = "2027-01-01T00:00:00Z"
effective_to = "2027-01-05T00:00:00Z"
input_per_m = 9.0
cache_read_per_m = 0.1
cache_write_per_m = 2.0
output_per_m = 2.0
"#;
    apply_fetched_pricing_toml(&path, timeline).unwrap();
    let load = || PricingCatalog::load(Some(&path), &Default::default()).unwrap();
    let present = ts("2026-12-01T12:00:00Z");
    let input_at = |catalog: &PricingCatalog, time| {
        catalog
            .effective_rows_at(time)
            .into_iter()
            .find(|r| r.model_id == "fixture-model")
            .map(|r| r.input_per_m)
    };
    assert_eq!(input_at(&load(), present), Some(2.0));
    let diff = |price, now| {
        build_pricing_diff_report_with_existing(
            &load(),
            Some(&path),
            vec![],
            vec![ParsedOfficialModelRate {
                model_id: "fixture-model".into(),
                vendor: "Fixture".into(),
                display_name: "Fixture".into(),
                source_url: "https://example.test/prices".into(),
                rates: PricingRateTuple {
                    input_per_m: price,
                    cache_read_per_m: 0.1,
                    cache_write_per_m: 2.0,
                    output_per_m: 2.0,
                },
            }],
            now,
        )
    };
    assert_eq!(diff(9.0, present).entries[0].status, "changed");
    for (price, time) in [
        (5.0, present),
        (6.0, present + 1000),
        (4.0, present - 86_400_000),
    ] {
        let report = diff(price, time);
        apply_fetched_pricing_toml(&path, report.proposed_toml.as_deref().unwrap()).unwrap();
        let catalog = load();
        assert_eq!(input_at(&catalog, time), Some(price));
        assert_eq!(input_at(&catalog, ts("2027-01-03T00:00:00Z")), Some(9.0));
        assert_eq!(input_at(&catalog, ts("2027-01-05T00:00:00Z")), None);
    }
    let latest_contents = std::fs::read_to_string(&path).unwrap();
    let invalid = timeline.replace("2027-01-05T00:00:00Z", "2026-12-01T00:00:00Z");
    assert!(apply_fetched_pricing_toml(&path, &invalid).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), latest_contents);
}

#[test]
fn file_and_config_overrides_share_aliases_and_respect_source_precedence() {
    use quota_core::config::ModelPriceOverride;
    let dir = tempdir().unwrap();
    let fetched = dir.path().join("pricing.fetched.toml");
    let overrides = dir.path().join("pricing.override.toml");
    std::fs::write(
        overrides,
        r#"
[overrides."gpt-5.6"]
inputPerM = 3.0
cacheReadPerM = 0.4
outputPerM = 5.0
[overrides."custom-fixture"]
inputPerM = 7.0
"#,
    )
    .unwrap();
    let now = ts("2026-12-01T12:00:00Z");
    let resolve = |catalog: &PricingCatalog, model, tier| catalog.resolve(model, now, tier);
    let file_only = PricingCatalog::load(Some(&fetched), &Default::default()).unwrap();
    assert_eq!(file_only.canonical_model_id("gpt-5.6"), "gpt-5.6-sol");
    for model in ["gpt-5.6", "gpt-5.6-sol", "gpt-5.6-sol-2026-12-01"] {
        for tier in [ServiceTier::Standard, ServiceTier::Fast] {
            let price = resolve(&file_only, model, tier).unwrap();
            assert_eq!(price.source, "override-file");
            assert_eq!(price.input_per_m, 3.0);
        }
    }
    assert!(resolve(&file_only, "gpt-5.6-fixture-unknown", ServiceTier::Standard).is_none());
    assert!(resolve(
        &file_only,
        "custom-fixture-unrelated",
        ServiceTier::Standard
    )
    .is_none());
    let mut user = std::collections::BTreeMap::from([(
        "gpt-5.6-sol".to_owned(),
        ModelPriceOverride {
            input_per_m: 8.0,
            ..Default::default()
        },
    )]);
    let combined = PricingCatalog::load(Some(&fetched), &user).unwrap();
    assert_eq!(
        resolve(&combined, "gpt-5.6", ServiceTier::Fast)
            .unwrap()
            .input_per_m,
        8.0
    );
    user.retain(|model, _| {
        combined.canonical_model_id(model) != combined.canonical_model_id("gpt-5.6")
    });
    let after_delete = PricingCatalog::load(Some(&fetched), &user).unwrap();
    assert_eq!(
        resolve(&after_delete, "gpt-5.6", ServiceTier::Fast)
            .unwrap()
            .input_per_m,
        3.0
    );
}
