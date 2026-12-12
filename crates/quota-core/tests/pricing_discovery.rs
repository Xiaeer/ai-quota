use quota_core::model::ServiceTier;
use quota_core::pricing::{
    apply_fetched_pricing_preview, build_pricing_diff_report_with_existing,
    parse_official_pricing_document, PricingCatalog,
};

fn parse(vendor: &str, text: &str) -> Vec<quota_core::pricing::ParsedOfficialModelRate> {
    parse_official_pricing_document(
        vendor,
        "https://example.test/pricing",
        text,
        &PricingCatalog::builtin_only(),
    )
}

#[test]
fn discovered_prices_are_only_persisted_on_confirmed_apply() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pricing.fetched.toml");
    let current = PricingCatalog::builtin_only();
    let now = 1_800_000_000_000;
    let md = r#"
## Standard
| Model | Input | Cached input | Output |
| --- | --- | --- | --- |
| [`gpt-99.7-astra`](/model) | $9 | $0.45 | $45 |
| GPT‑99.7 Astra | $9 | $0.45 | $45 |
| GPT-5.4 Super | $2 | $0.10 | $10 |
| gpt-5.6 | $4 | $0.50 | $24 |
"#;
    let parsed = parse("OpenAI", md);
    let report =
        build_pricing_diff_report_with_existing(&current, Some(&path), vec![], parsed, now);
    let entry = report
        .entries
        .iter()
        .find(|r| r.model_id == "gpt-99.7-astra")
        .unwrap();
    assert_eq!(entry.status, "added");
    assert!(entry.current.is_none());
    assert!(report
        .entries
        .iter()
        .any(|r| r.model_id == "gpt-5.4-super" && r.status == "added"));
    assert!(report
        .entries
        .iter()
        .any(|r| r.model_id == "gpt-5.6-sol" && r.status != "added"));
    assert_eq!(report.entries.len(), 3);
    assert!(!path.exists());
    assert!(current
        .resolve("gpt-99.7-astra", now, ServiceTier::Standard)
        .is_none());

    let proposed = report.proposed_toml.as_deref().unwrap();
    let version = report.file_version.as_deref().unwrap();
    apply_fetched_pricing_preview(&path, proposed, version).unwrap();
    let saved = PricingCatalog::load(Some(&path), &Default::default()).unwrap();
    let price = saved
        .resolve("gpt-99.7-astra-2027-01-01", now, ServiceTier::Standard)
        .unwrap();
    assert_eq!(price.input_per_m, 9.0);
    assert_eq!(price.cache_read_per_m, 0.45);
    assert_eq!(price.output_per_m, 45.0);
    assert!(saved
        .resolve("gpt-99.7-astra-mini", now, ServiceTier::Standard)
        .is_none());
    assert!(apply_fetched_pricing_preview(&path, proposed, version).is_err());
    let again = parse_official_pricing_document("OpenAI", "fixture", md, &saved);
    let repeat = build_pricing_diff_report_with_existing(&saved, Some(&path), vec![], again, now);
    assert!(repeat.entries.iter().all(|r| r.status == "unchanged"));
    assert!(repeat.proposed_toml.is_none());
}

#[test]
fn official_dom_uses_column_labels_and_only_standard_short_write_rates() {
    let html = r#"
    <div data-content-switcher-pane="true" data-value="fast"><table>
      <tr><th>Model</th><th>Input</th><th>Output</th><th>Cached input</th><th>30m write</th><th>12h write</th></tr>
      <tr><td>gpt-98.3-ocean</td><td>$20</td><td>$100</td><td>$1</td><td>$25</td><td>$50</td></tr>
      <tr><td>gpt-98.3-only-fast</td><td>$20</td><td>$100</td><td>$1</td><td>$25</td><td>$50</td></tr>
    </table></div>
    <div data-content-switcher-pane="true" data-value="standard"><table>
      <tr><th colspan="3"></th><th colspan="3">Prompt caching</th></tr>
      <tr><th>Model</th><th>Input</th><th><span>Output</span></th><th>Cached input</th><th>30m write</th><th>12h write</th></tr>
      <tr><td><code>gpt-98.3-ocean</code></td><td>$10</td><td>$50</td><td>$0.5</td><td>$13</td><td>$25</td></tr>
    </table></div>
    <table><tr><th>Model</th><th>Modality</th><th>Input</th><th>Cached input</th></tr>
      <tr><td>gpt-98.3-ocean</td><td>Audio</td><td>$4</td><td>$8</td></tr></table>"#;
    let rows = parse("OpenAI", html);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].model_id, "gpt-98.3-ocean");
    assert_eq!(rows[0].rates.cache_write_per_m, 13.0);
    assert_eq!(rows[0].rates.cache_read_per_m, 0.5);
    assert_eq!(rows[0].rates.output_per_m, 50.0);
}

#[test]
fn discovers_only_explicit_standard_rows_from_collapsed_openai_component() {
    let component = |tier: &str| {
        let data = serde_json::json!({
            "tier": [0, tier],
            "rows": [1, [
                [1, [[0, "gpt-98-nova"], [0, 8], [0, 0.4], [0, 11], [0, 40]]],
                [1, [[0, "gpt-98-skip"], [0, 8], [0, "-"], [0, 40]]]
            ]],
            "alternateRows": [1, [[1, [[0, "gpt-98-other"], [0, 8], [0, 0.4], [0, 40]]]]]
        });
        format!(
            r#"<astro-island component-export="TextTokenPricingTables" props="{}"></astro-island>"#,
            data.to_string().replace('"', "&quot;")
        )
    };
    assert!(parse("OpenAI", &component("ultrafast")).is_empty());
    let rows = parse("OpenAI", &component("standard"));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].model_id, "gpt-98-nova");
    assert_eq!(rows[0].rates.cache_write_per_m, 11.0);
}

#[test]
fn skips_ambiguous_incomplete_cross_vendor_and_nonstandard_candidates() {
    let md = r#"
## Standard
| Model | Input | Cached input | Output |
| --- | --- | --- | --- |
| gpt-98-conflict | $5 | $0.25 | $20 |
| gpt-98-conflict | $5 | $0.25 | $25 |
| gpt-98-blank | $5 | | $20 |
| gpt-98-range | $5–$9 | $0.25 | $20 |
| gpt-98-invalid | $999999 | $0.25 | $20 |
| gpt-98-wrong | $4 | $9 | $20 |
| gpt-98-bad | $4 | $1 | $20 / minute |
| gpt-98-2027-01-02 | $4 | $1 | $20 |
| Gemini 7 Pro | $4 | $1 | $20 |
| Total | $4 | $1 | $20 |
| example gpt-5.4 | $4 | $1 | $20 |
| gpt-98.9 (Fast) | $4 | $1 | $20 |

## Long context
| Model | Input | Cached input | Output |
| gpt-98-long | $4 | $1 | $20 |
## Batch/Flex
### Text models
| gpt-98-only | $4 | $1 | $20 |
"#;
    assert!(parse("OpenAI", md).is_empty());
}

#[test]
fn discovers_other_vendors_without_using_prefix_matches() {
    let google = r#"
## Gemini 97 Flash {% id="gemini-97-flash" %}
  {% tab title="Standard" %}
  {% table %}
  * Feature
  * Free Tier
  * Paid Tier, per 1M tokens in USD
  ---
  * Input price
  * Not available
  * $4.00
  ---
  * Output price (including thinking tokens)
  * Not available
  * $20.00
  ---
  * Context caching price
  * Not available
  * $0.20
  {% /table %}
"#;
    let rows = parse("Google", google);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].model_id, "gemini-97-flash");
    assert_eq!(rows[0].rates.cache_read_per_m, 0.2);
    let anthropic = r#"
| Name | Input | Output | 5m writes | 1h writes | Hits and refreshes |
| Claude Opus 99.2 | $4 / MTok | $20 / MTok | $5 / MTok | $8 / MTok | $0.20 / MTok |
"#;
    let featured = r#"<table>
        <tr><th>Name</th><th>Input</th><th>Output</th><th>5m writes</th><th>1h writes</th><th>Hits and refreshes</th></tr>
        <tr><td><a href="/docs/en/models/fable-99-2/overview">Claude Fable 99.2</a><span>For demanding reasoning</span></td>
        <td>$4 / MTok</td><td>$20 / MTok</td><td>$5 / MTok</td><td>$8 / MTok</td><td>$0.20 / MTok</td></tr></table>"#;
    assert_eq!(
        parse("Anthropic", featured)[0].model_id,
        "claude-fable-99.2"
    );
    let rows = parse("Anthropic", anthropic);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].model_id, "claude-opus-99.2");
    assert_eq!(rows[0].rates.cache_write_per_m, 5.0);
}

#[test]
fn non_price_rows_and_switcher_panes_keep_table_headers_and_tier_scopes_isolated() {
    let md = r#"
## Standard
| Model | Input | Cached input | Output |
| --- | --- | --- | --- |
| gpt-99.1-before | $5 | $0.25 | $20 |
| gpt-99.1-free | Free | - | Free |
| gpt-99.1-soon | — | — | — |
| gpt-99.1-after | $6 | $0.30 | $24 |
| [gpt-99.1-fast](/models/gpt-99.1-fast) (Fast) | $16 | $0.80 | $80 |
| [gpt-99.1-batch](/models/gpt-99.1-batch) (Batch) | $4 | $0.20 | $20 |
| [gpt-99.1-a](/a) / [gpt-99.1-b](/b) | $4 | $0.20 | $20 |
| [gpt-99.1-std](/models/gpt-99.1-std) (Standard) | $7 | $0.35 | $28 |
"#;
    let md_rows = parse("OpenAI", md);
    let ids: Vec<&str> = md_rows.iter().map(|r| r.model_id.as_str()).collect();
    assert_eq!(ids, vec!["gpt-99.1-after", "gpt-99.1-before", "gpt-99.1-std"]);

    let html = r#"
    <div data-content-switcher-pane="true" data-value="python"><pre>client.responses.create()</pre></div>
    <div data-content-switcher-pane="true" data-value="fast">
      <table>
        <tr><th>Model</th><th>Input</th><th>Cached input</th><th>Output</th></tr>
        <tr><td>gpt-99.2-fast-one</td><td>$20</td><td>$1</td><td>$100</td></tr>
      </table>
      <table>
        <tr><th>Model</th><th>Input</th><th>Cached input</th><th>Output</th></tr>
        <tr><td>gpt-99.2-fast-two</td><td>$20</td><td>$1</td><td>$100</td></tr>
      </table>
    </div>
    <h2>Standard</h2>
    <table>
      <tr><th>Model</th><th>Input</th><th>Output</th><th>Cached input</th><th>30m write</th><th>12h write</th></tr>
      <tr><td><h4>gpt-99.2-nested</h4></td><td>$4</td><td>$20</td><td>$0.20</td><td>-</td><td>-</td></tr>
      <tr><td><code>gpt-6.3-astra</code><span class="badge">New</span></td><td>$8</td><td>$40</td><td>$0.40</td><td>$10</td><td>$20</td></tr>
    </table>
    "#;
    let html_rows = parse("OpenAI", html);
    assert_eq!(html_rows.len(), 2);
    let nested = html_rows
        .iter()
        .find(|r| r.model_id == "gpt-99.2-nested")
        .unwrap();
    assert!((nested.rates.cache_write_per_m - 5.0).abs() < 1e-9);
    assert!(html_rows.iter().any(|r| r.model_id == "gpt-6.3-astra"));
}

#[test]
fn openai_dom_and_astro_island_prefer_explicit_write_and_handle_attr_order_and_float_epsilon() {
    let html = format!(
        r#"
        <div data-content-switcher-pane="true" data-value="standard"><table>
          <tr><th>Model</th><th>Input</th><th>Output</th><th>Cached input</th><th>30m write</th><th>12h write</th></tr>
          <tr><td><code>gpt-98.4-ocean</code></td><td>$10</td><td>$50</td><td>$0.5</td><td>$13</td><td>$25</td></tr>
          <tr><td><code>gpt-98.4-tiny</code></td><td>$0.14</td><td>$0.70</td><td>$0.014</td><td>$0.175</td><td>-</td></tr>
        </table></div>
        <astro-island props="{}" component-export="TextTokenPricingTables"></astro-island>
        "#,
        serde_json::json!({
            "tier": [0, "standard"],
            "rows": [1, [
                [1, [[0, "gpt-98.4-ocean"], [0, 10], [0, 0.5], [0, 50]]],
                [1, [[0, "gpt-98.4-tiny"], [0, 0.14], [0, 0.014], [0, 0.7]]],
                [1, [[0, "gpt-98.4-nowrite"], [0, 2], [0, 0.1], [0, "-"], [0, 10]]]
            ]]
        })
        .to_string()
        .replace('"', "&quot;")
    );
    let rows = parse("OpenAI", &html);
    assert_eq!(rows.len(), 3);
    let ocean = rows.iter().find(|r| r.model_id == "gpt-98.4-ocean").unwrap();
    assert!((ocean.rates.cache_write_per_m - 13.0).abs() < 1e-9);
    let tiny = rows.iter().find(|r| r.model_id == "gpt-98.4-tiny").unwrap();
    assert!((tiny.rates.cache_write_per_m - 0.175).abs() < 1e-9);
    let nowrite = rows
        .iter()
        .find(|r| r.model_id == "gpt-98.4-nowrite")
        .unwrap();
    assert!((nowrite.rates.cache_write_per_m - 2.5).abs() < 1e-9);
}

#[test]
fn google_html_anthropic_ampersand_overrides_and_non_text_filters_work() {
    let google_html = r#"
    <h2 id="gemini-96-pro">Gemini 96 Pro</h2>
    <devsite-selector>
      <section data-tab="standard">
        <table>
          <tr><th>Feature</th><th>Free Tier</th><th>Paid Tier, per 1M tokens in USD</th></tr>
          <tr><td>Input price</td><td>$0.00</td><td>$3.00</td></tr>
          <tr><td>Output price (including thinking tokens)</td><td>$0.00</td><td>$15.00</td></tr>
          <tr><td>Context caching price</td><td>Not available</td><td>$0.15</td></tr>
        </table>
      </section>
      <section data-tab="batch">
        <table>
          <tr><th>Feature</th><th>Free Tier</th><th>Paid Tier, per 1M tokens in USD</th></tr>
          <tr><td>Input price</td><td>Not available</td><td>$1.50</td></tr>
          <tr><td>Output price</td><td>Not available</td><td>$7.50</td></tr>
          <tr><td>Context caching price</td><td>Not available</td><td>$0.08</td></tr>
        </table>
      </section>
    </devsite-selector>
    <h2 id="gemini-96-tiered">Gemini 96 Tiered</h2>
    <section data-tab="standard">
      <table>
        <tr><th>Feature</th><th>Paid Tier, per 1M tokens in USD</th></tr>
        <tr><td>Input price</td><td>$2.00 (&lt;=200k)<br>$4.00 (&gt;200k)</td></tr>
        <tr><td>Output price</td><td>$12.00</td></tr>
        <tr><td>Context caching price</td><td>$0.20</td></tr>
      </table>
    </section>
    "#;
    let google_rows = parse("Google", google_html);
    assert_eq!(google_rows.len(), 1);
    assert_eq!(google_rows[0].model_id, "gemini-96-pro");
    assert_eq!(google_rows[0].display_name, "Gemini 96 Pro");
    assert!((google_rows[0].rates.input_per_m - 3.0).abs() < 1e-9);

    let anthropic_html = r#"
    <table>
      <tr><th>Model</th><th>Base Input Tokens</th><th>5m Cache Writes</th><th>1h Cache Writes</th><th>Cache Hits &amp; Refreshes</th><th>Output Tokens</th></tr>
      <tr>
        <td><a href="https://platform.claude.com/docs/en/models/fable-99-3">Claude Fable 99.3</a><span>Flagship</span></td>
        <td>$8 / MTok</td><td>$10 / MTok</td><td>$16 / MTok</td><td>$0.40 / MTok</td><td>$40 / MTok</td>
      </tr>
    </table>
    "#;
    let anthropic_rows = parse("Anthropic", anthropic_html);
    assert_eq!(anthropic_rows.len(), 1);
    assert_eq!(anthropic_rows[0].model_id, "claude-fable-99.3");
    assert!((anthropic_rows[0].rates.cache_read_per_m - 0.40).abs() < 1e-9);

    // Non-text models, status badge suffixes, and fine-tuning/background sections are skipped.
    let noisy = r#"
## Standard
| Model | Input | Cached input | Output |
| --- | --- | --- | --- |
| gpt-99-audio-preview | $10 | $1 | $40 |
| gpt-99-realtime-preview | $10 | $1 | $40 |
| gpt-99-new | $10 | $1 | $40 |

## Fine-tuning
| Model | Input | Cached input | Output |
| --- | --- | --- | --- |
| gpt-99-ft | $10 | $1 | $40 |

## Background requests
| Model | Input | Cached input | Output |
| --- | --- | --- | --- |
| gpt-99-bg | $6 | $0.3 | $30 |
"#;
    assert!(parse("OpenAI", noisy).is_empty());

    // Local custom-vendor override for an uncataloged model must not suppress official discovery.
    let overrides = std::collections::BTreeMap::from([(
        "gpt-99.8-astra".to_owned(),
        quota_core::config::ModelPriceOverride {
            input_per_m: 9.0,
            cache_read_per_m: 0.45,
            output_per_m: 45.0,
            ..Default::default()
        },
    )]);
    let with_override = PricingCatalog::load(None, &overrides).unwrap();
    let discovered = parse_official_pricing_document(
        "OpenAI",
        "https://example.test/pricing",
        "## Standard\n| Model | Input | Cached input | Output |\n| --- | --- | --- | --- |\n| GPT-99.8 Astra | $8 | $0.40 | $40 |\n",
        &with_override,
    );
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].model_id, "gpt-99.8-astra");
}

#[test]
fn discovered_models_reprice_prior_cycle_events_preserve_later_edits_and_match_agy_variants() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pricing.fetched.toml");
    let now = 1_800_000_000_000;
    let three_days_ago = now - 3 * 86_400_000;
    let two_days_later = now + 2 * 86_400_000;

    let mut parsed = parse(
        "OpenAI",
        "## Standard\n| Model | Input | Cached input | Output |\n| --- | --- | --- | --- |\n| GPT-99.7 Astra | $9 | $0.45 | $45 |\n",
    );
    parsed.extend(parse(
        "Google",
        "## Standard\n| Model | Input | Cached input | Output |\n| --- | --- | --- | --- |\n| Gemini 97.1 Pro | $3 | $0.15 | $15 |\n",
    ));
    parsed.extend(parse(
        "Anthropic",
        "| Model | Input | Output | 5m Cache Writes | Cache Hits & Refreshes |\n| --- | --- | --- | --- | --- |\n| Claude Fable 99.2 | $8 / MTok | $40 / MTok | $10 / MTok | $0.40 / MTok |\n",
    ));

    let report = build_pricing_diff_report_with_existing(
        &PricingCatalog::builtin_only(),
        Some(&path),
        vec![],
        parsed,
        now,
    );
    apply_fetched_pricing_preview(
        &path,
        report.proposed_toml.as_deref().unwrap(),
        report.file_version.as_deref().unwrap(),
    )
    .unwrap();

    let saved = PricingCatalog::load(Some(&path), &Default::default()).unwrap();
    // Newly discovered models price usage from earlier in the current cycle.
    let prior_openai = saved
        .resolve("gpt-99.7-astra", three_days_ago, ServiceTier::Standard)
        .unwrap();
    assert!((prior_openai.input_per_m - 9.0).abs() < 1e-9);
    // OpenAI keeps exact_or_dated matching (dated snapshots match; sibling variants do not).
    assert!(saved
        .resolve("gpt-99.7-astra-20270101", three_days_ago, ServiceTier::Standard)
        .is_some());
    assert!(saved
        .resolve("gpt-99.7-astra-mini", now, ServiceTier::Standard)
        .is_none());
    // Google and Anthropic discovered models match Antigravity dashed/suffixed variants.
    assert_eq!(
        saved
            .resolve("gemini-97-1-pro-preview", three_days_ago, ServiceTier::Standard)
            .unwrap()
            .normalized_model,
        "gemini-97.1-pro"
    );
    assert_eq!(
        saved
            .resolve("claude-fable-99-2-20261215", three_days_ago, ServiceTier::Standard)
            .unwrap()
            .normalized_model,
        "claude-fable-99.2"
    );

    // A later price update on a previously discovered model preserves earlier historical rates.
    let repriced = parse_official_pricing_document(
        "OpenAI",
        "https://example.test/pricing",
        "## Standard\n| Model | Input | Cached input | Output |\n| --- | --- | --- | --- |\n| GPT-99.7 Astra | $6 | $0.30 | $30 |\n",
        &saved,
    );
    let update = build_pricing_diff_report_with_existing(
        &saved,
        Some(&path),
        vec![],
        repriced,
        two_days_later,
    );
    apply_fetched_pricing_preview(
        &path,
        update.proposed_toml.as_deref().unwrap(),
        update.file_version.as_deref().unwrap(),
    )
    .unwrap();
    let updated = PricingCatalog::load(Some(&path), &Default::default()).unwrap();
    assert!(
        (updated
            .resolve("gpt-99.7-astra", three_days_ago, ServiceTier::Standard)
            .unwrap()
            .input_per_m
            - 9.0)
            .abs()
            < 1e-9
    );
    assert!(
        (updated
            .resolve("gpt-99.7-astra", two_days_later, ServiceTier::Standard)
            .unwrap()
            .input_per_m
            - 6.0)
            .abs()
            < 1e-9
    );
}
