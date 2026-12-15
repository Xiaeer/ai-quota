use gpui::{
    deferred, div, prelude::*, px, AnyElement, ClickEvent, FontWeight, SharedString, Window,
};
use quota_core::model::ServiceTier;

use crate::format::tier_label;
use crate::theme::ThemePalette;

#[derive(Clone, Debug)]
pub struct SelectOption {
    pub value: String,
    pub label: String,
}

impl SelectOption {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
        }
    }
}

pub fn render_tier_select(
    id: &'static str,
    selected: ServiceTier,
    tiers: &[ServiceTier],
    is_open: bool,
    palette: &ThemePalette,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
    on_select: impl Fn(ServiceTier, &mut gpui::App) + Clone + 'static,
) -> gpui::Div {
    const WIDTH: f32 = 104.0;
    let options: Vec<_> = tiers
        .iter()
        .map(|&tier| SelectOption::new(tier.as_str(), tier_label(tier)))
        .collect();
    div().w(px(WIDTH)).flex_shrink_0().child(render_select(
        id,
        selected.as_str(),
        &options,
        is_open,
        false,
        WIDTH,
        palette,
        on_toggle,
        move |value, _, cx| on_select(ServiceTier::parse_loose(&value), cx),
    ))
}

/// Renders a theme-aware dropdown select with a deferred top-layer menu when open.
#[allow(clippy::too_many_arguments)]
pub fn render_select(
    id: impl Into<SharedString>,
    selected_value: &str,
    options: &[SelectOption],
    is_open: bool,
    disabled: bool,
    min_width: f32,
    palette: &ThemePalette,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
    on_select: impl Fn(String, &mut Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let id = id.into();
    let pal = *palette;
    let current_label = options
        .iter()
        .find(|o| o.value == selected_value)
        .map(|o| o.label.clone())
        .unwrap_or_else(|| selected_value.to_string());

    let mut trigger = div()
        .id(SharedString::from(format!("select-trigger-{id}")))
        .w_full()
        .min_w(px(min_width))
        .h(px(32.0))
        .px(px(10.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(if is_open {
            palette.brand_agy
        } else {
            palette.border_subtle
        })
        .bg(palette.bg_select)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .text_size(px(12.5))
        .text_color(palette.text_primary)
        .child(
            div()
                .min_w_0()
                .flex_1()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(current_label),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(10.0))
                .text_color(palette.text_secondary)
                .child(if is_open { "▴" } else { "▾" }),
        );

    if disabled {
        trigger = trigger.opacity(0.5);
    } else {
        trigger = trigger
            .cursor_pointer()
            .hover(move |s| s.border_color(pal.border_strong))
            .on_click(on_toggle);
    }

    let mut wrapper = div().relative().w_full().child(trigger);

    if is_open && !disabled {
        let mut menu_list = div()
            .id(SharedString::from(format!("select-menu-{id}")))
            .occlude()
            .min_w(px(min_width))
            .max_h(px(260.0))
            .overflow_y_scroll()
            .p(px(4.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(palette.border_strong)
            .bg(palette.bg_select)
            .flex()
            .flex_col()
            .gap(px(2.0));

        for (idx, opt) in options.iter().enumerate() {
            let is_selected = opt.value == selected_value;
            let opt_val = opt.value.clone();
            let cb = on_select.clone();
            let opt_el = div()
                .id(SharedString::from(format!("select-opt-{id}-{idx}")))
                .w_full()
                // The anchored menu sizes to its contents. Fill its minimum width
                // minus the 4px padding and 1px border on each side.
                .min_w(px(min_width - 10.0))
                .flex_shrink_0()
                .px(px(9.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .cursor_pointer()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .bg(if is_selected {
                    palette.brand_agy_soft
                } else {
                    gpui::transparent_black()
                })
                .text_size(px(12.5))
                .font_weight(if is_selected {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if is_selected {
                    palette.brand_agy_text
                } else {
                    palette.text_primary
                })
                .hover(move |s| {
                    if is_selected {
                        s.bg(pal.brand_agy_soft_hover)
                    } else {
                        s.bg(pal.bg_surface_hover)
                    }
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    cb(opt_val.clone(), window, cx);
                })
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(opt.label.clone()),
                )
                .when(is_selected, |el| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.0))
                            .text_color(palette.brand_agy)
                            .child("✓"),
                    )
                });
            menu_list = menu_list.child(opt_el);
        }

        wrapper = wrapper.child(
            deferred(
                div()
                    .absolute()
                    .top(px(16.0))
                    .left_0()
                    // Center the anchor on the trigger so GPUI can flip the menu above it.
                    .child(gpui::anchored().child(div().py(px(20.0)).child(menu_list))),
            )
            .with_priority(50),
        );
    }

    wrapper.into_any_element()
}
