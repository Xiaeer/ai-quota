use gpui::{div, prelude::*, px, AnyElement, Context, FontWeight, SharedString};
use quota_core::model::{PricingDiffEntry, PricingDiffReport};

use crate::format::{format_date_time, format_rate_per_m};
use crate::state::HostCommand;
use crate::theme::{mono_font_family, ThemePalette};
use crate::views::panel::MainPanelView;

pub fn render_pricing_diff_modal(
    report: std::sync::Arc<PricingDiffReport>,
    applying: bool,
    palette: &ThemePalette,
    cx: &mut Context<MainPanelView>,
) -> AnyElement {
    let pal = *palette;
    let mut sorted: Vec<&PricingDiffEntry> = report.entries.iter().collect();
    sorted.sort_by_key(|e| match e.status.as_str() {
        "added" => 0,
        "changed" => 1,
        _ => 2,
    });

    let added_cnt = sorted.iter().filter(|e| e.status == "added").count();
    let changed_cnt = sorted.iter().filter(|e| e.status == "changed").count();
    let unchanged_cnt = sorted.len().saturating_sub(added_cnt + changed_cnt);
    let can_apply = report.proposed_toml.is_some() && (added_cnt > 0 || changed_cnt > 0);
    let apply_label = if applying {
        "正在应用…"
    } else if changed_cnt == 0 && added_cnt > 0 {
        "确认新增并应用"
    } else {
        "确认应用变更"
    };

    let mut sources_row = div().w_full().flex().flex_row().flex_wrap().gap(px(8.0));
    for (idx, src) in report.sources.iter().enumerate() {
        let url_click = src.url.clone();
        let (s_bg, s_fg) = if src.ok {
            (palette.good_soft_bg, palette.text_good)
        } else {
            (palette.danger_soft_bg, palette.text_danger)
        };
        sources_row = sources_row.child(
            div()
                .rounded(px(8.0))
                .border_1()
                .border_color(palette.border_inner)
                .bg(palette.bg_surface)
                .px(px(10.0))
                .py(px(6.0))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .text_size(px(11.5))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.text_primary)
                        .child(src.vendor.clone()),
                )
                .child(
                    div()
                        .rounded(px(4.0))
                        .bg(s_bg)
                        .px(px(5.0))
                        .py(px(0.5))
                        .font_family(mono_font_family())
                        .text_size(px(10.5))
                        .text_color(s_fg)
                        .child(if src.ok {
                            format!("解析 {} 项", src.parsed_models)
                        } else {
                            src.error.clone().unwrap_or_else(|| "拉取失败".to_owned())
                        }),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("diff-src-url-{idx}")))
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .text_color(palette.text_info)
                        .hover(move |s| s.text_color(pal.brand_agy_text))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.store
                                .read(cx)
                                .send(HostCommand::OpenExternalUrl(url_click.clone()));
                        }))
                        .child("打开官网 ↗"),
                ),
        );
    }

    let mut diff_list = div()
        .id("pricing-diff-scroll")
        .w_full()
        .flex_1()
        .min_h(px(180.0))
        .max_h(px(380.0))
        .overflow_y_scroll()
        .rounded(px(10.0))
        .border_1()
        .border_color(palette.border_inner)
        .flex()
        .flex_col();

    diff_list = diff_list.child(
        div()
            .w_full()
            .bg(palette.bg_surface)
            .px(px(12.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(palette.border_inner)
            .flex()
            .flex_row()
            .gap(px(8.0))
            .text_size(px(10.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette.text_secondary)
            .child(div().w(px(64.0)).child("状态"))
            .child(div().flex_1().child("模型 / 厂商"))
            .child(div().w(px(110.0)).text_right().child("输入 $/M"))
            .child(div().w(px(110.0)).text_right().child("缓存读 $/M"))
            .child(div().w(px(110.0)).text_right().child("缓存写 $/M"))
            .child(div().w(px(110.0)).text_right().child("输出 $/M")),
    );

    if sorted.is_empty() {
        diff_list = diff_list.child(
            div()
                .p(px(18.0))
                .text_size(px(12.0))
                .text_color(palette.text_muted)
                .child("未解析到官方模型价格条目"),
        );
    } else {
        for entry in sorted {
            let (badge_label, b_bg, b_fg) = match entry.status.as_str() {
                "added" => ("新增", palette.good_soft_bg, palette.text_good),
                "changed" => ("变更", palette.warn_soft_bg, palette.text_warn),
                _ => ("无变化", palette.bg_surface, palette.text_muted),
            };
            diff_list = diff_list.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(6.5))
                    .border_b_1()
                    .border_color(palette.border_inner)
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(11.0))
                    .child(
                        div().w(px(64.0)).child(
                            div()
                                .rounded(px(4.0))
                                .bg(b_bg)
                                .px(px(6.0))
                                .py(px(1.0))
                                .text_size(px(10.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(b_fg)
                                .child(badge_label),
                        ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(format!("{} · {}", entry.display_name, entry.vendor)),
                            )
                            .child(
                                div()
                                    .font_family(mono_font_family())
                                    .text_size(px(10.0))
                                    .text_color(palette.text_muted)
                                    .child(entry.model_id.clone()),
                            ),
                    )
                    .child(diff_rate_cell(
                        entry.current.as_ref().map(|c| c.input_per_m),
                        entry.fetched.input_per_m,
                        palette,
                    ))
                    .child(diff_rate_cell(
                        entry.current.as_ref().map(|c| c.cache_read_per_m),
                        entry.fetched.cache_read_per_m,
                        palette,
                    ))
                    .child(diff_rate_cell(
                        entry.current.as_ref().map(|c| c.cache_write_per_m),
                        entry.fetched.cache_write_per_m,
                        palette,
                    ))
                    .child(diff_rate_cell(
                        entry.current.as_ref().map(|c| c.output_per_m),
                        entry.fetched.output_per_m,
                        palette,
                    )),
            );
        }
    }

    let selected = report.clone();

    let modal_card = div()
        .id("pricing-diff-card")
        .occlude()
        .w(px(860.0))
        .max_w(px(960.0))
        .rounded(px(14.0))
        .border_1()
        .border_color(palette.border_strong)
        .bg(palette.bg_elevated)
        .p(px(18.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .on_click(|_, _, cx| cx.stop_propagation())
        // Header
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(15.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child("官方价格更新 Diff 预览"),
                        )
                        .child(
                            div()
                                .font_family(mono_font_family())
                                .text_size(px(11.0))
                                .text_color(palette.text_secondary)
                                .child(format!(
                                    "检查时间：{} · 新增 {} · 变更 {} · 无变化 {}",
                                    format_date_time(report.checked_at_ms),
                                    added_cnt,
                                    changed_cnt,
                                    unchanged_cnt
                                )),
                        ),
                )
                .child(
                    div()
                        .id("diff-modal-close")
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .hover(move |s| s.bg(pal.bg_surface_hover))
                        .text_size(px(13.0))
                        .text_color(palette.text_secondary)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.store.update(cx, |s, cx| {
                                s.pricing_preview = None;
                                cx.notify();
                            });
                        }))
                        .child("✕"),
                ),
        )
        .child(sources_row)
        .child(diff_list)
        // Footer
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(
                    div()
                        .id("diff-modal-cancel")
                        .h(px(32.0))
                        .px(px(14.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(palette.border_subtle)
                        .bg(palette.bg_surface)
                        .cursor_pointer()
                        .hover(move |s| s.bg(pal.bg_surface_hover))
                        .flex()
                        .items_center()
                        .text_size(px(12.0))
                        .text_color(palette.text_primary)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.store.update(cx, |s, cx| {
                                s.pricing_preview = None;
                                cx.notify();
                            });
                        }))
                        .child("取消"),
                )
                .child(
                    div()
                        .id("diff-modal-apply")
                        .h(px(32.0))
                        .px(px(14.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(palette.brand_agy_border)
                        .bg(palette.brand_agy_soft)
                        .flex()
                        .items_center()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.brand_agy_text)
                        .when(can_apply && !applying, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(pal.brand_agy_soft_hover))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(toml_str) = &selected.proposed_toml {
                                        this.store.read(cx).send(
                                            HostCommand::ApplyOfficialPricing {
                                                proposed_toml: toml_str.clone(),
                                                file_version: selected
                                                    .file_version
                                                    .clone()
                                                    .unwrap_or_default(),
                                            },
                                        );
                                    }
                                }))
                        })
                        .when(!can_apply || applying, |el| el.opacity(0.45))
                        .child(apply_label),
                ),
        );

    div()
        .id("pricing-diff-backdrop")
        .occlude()
        .absolute()
        .inset_0()
        .bg(palette.bg_modal_backdrop)
        .flex()
        .items_center()
        .justify_center()
        .p(px(24.0))
        .on_click(cx.listener(|this, _, _, cx| {
            this.store.update(cx, |s, cx| {
                s.pricing_preview = None;
                cx.notify();
            });
        }))
        .child(modal_card)
        .into_any_element()
}

fn diff_rate_cell(current: Option<f64>, fetched: f64, palette: &ThemePalette) -> gpui::Div {
    let changed = current.is_some_and(|c| (c - fetched).abs() > 1e-6);
    let text = match current {
        Some(c) if changed => format!("{} → {}", format_rate_per_m(c), format_rate_per_m(fetched)),
        _ => format_rate_per_m(fetched),
    };
    div()
        .w(px(110.0))
        .text_right()
        .font_family(mono_font_family())
        .text_size(px(11.0))
        .text_color(if changed {
            palette.text_warn
        } else {
            palette.text_secondary
        })
        .child(text)
}
