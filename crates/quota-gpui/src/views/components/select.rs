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

#[derive(Clone, Copy)]
pub enum SelectLayout {
    /// Match the quick-view toolbar without shrinking the menu's click targets.
    Compact,
    /// Size the trigger to its label, independently of the menu options.
    Fit,
    /// Stretch to the form field, with a minimum width for the field and menu.
    Fill(f32),
}

#[derive(IntoElement)]
struct InlineLabel(String);

impl RenderOnce for InlineLabel {
    fn render(self, window: &mut Window, _: &mut gpui::App) -> impl IntoElement {
        // GPUI 0.2.2 can reuse a truncated text run during a second flex
        // measurement. On Windows its byte count can split a UTF-8 character.
        // Fit the label once, before layout, using the actual font and glyphs.
        let style = window.text_style();
        let measure = |text: &str| {
            window.text_system().layout_line(
                text,
                style.font_size.to_pixels(window.rem_size()),
                &[style.to_run(text.len())],
                None,
            )
        };
        let mut text = self.0;
        let line = measure(&text);
        let limit = px(288.0);
        if line.width > limit
            && let Some(end) = line.index_for_x(limit - measure("…").width)
        {
            text.truncate(end);
            text.push('…');
        }
        div().flex_shrink_0().whitespace_nowrap().child(text)
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_tier_select(
    id: &'static str,
    selected: ServiceTier,
    tiers: &[ServiceTier],
    is_open: bool,
    layout: SelectLayout,
    palette: &ThemePalette,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
    on_select: impl Fn(ServiceTier, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let options: Vec<_> = tiers
        .iter()
        .map(|&tier| SelectOption::new(tier.as_str(), tier_label(tier)))
        .collect();
    render_select(
        id,
        selected.as_str(),
        &options,
        is_open,
        false,
        layout,
        palette,
        on_toggle,
        move |value, _, cx| on_select(ServiceTier::parse_loose(&value), cx),
    )
}

/// Renders a theme-aware dropdown select with a deferred top-layer menu when open.
#[allow(clippy::too_many_arguments)]
pub fn render_select(
    id: impl Into<SharedString>,
    selected_value: &str,
    options: &[SelectOption],
    is_open: bool,
    disabled: bool,
    layout: SelectLayout,
    palette: &ThemePalette,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
    on_select: impl Fn(String, &mut Window, &mut gpui::App) + Clone + 'static,
) -> AnyElement {
    let id = id.into();
    let pal = *palette;
    let compact = matches!(layout, SelectLayout::Compact);
    let trigger_height = if compact { 26.0 } else { 32.0 };
    let (padding, gap) = match layout {
        SelectLayout::Compact => (6.0, 4.0),
        SelectLayout::Fit => (8.0, 6.0),
        SelectLayout::Fill(_) => (10.0, 8.0),
    };
    let current_label = options
        .iter()
        .find(|o| o.value == selected_value)
        .map(|o| o.label.clone())
        .unwrap_or_else(|| selected_value.to_string());

    let mut trigger = div()
        .id(SharedString::from(format!("select-trigger-{id}")))
        .h(px(trigger_height))
        .px(px(padding))
        .rounded(px(if compact { 6.0 } else { 8.0 }))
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
        .gap(px(gap))
        .text_size(px(if compact { 11.5 } else { 12.5 }))
        .text_color(palette.text_primary)
        .child(match layout {
            SelectLayout::Compact | SelectLayout::Fit => {
                InlineLabel(current_label).into_any_element()
            }
            SelectLayout::Fill(_) => div()
                .min_w_0()
                .flex_1()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(current_label)
                .into_any_element(),
        })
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

    let wrapper = div().relative();
    let mut wrapper = match layout {
        SelectLayout::Compact | SelectLayout::Fit => wrapper.flex_shrink_0(),
        SelectLayout::Fill(min) => wrapper.w_full().min_w(px(min)),
    }
    .child(trigger);

    if is_open && !disabled {
        let mut menu_list = div()
            .id(SharedString::from(format!("select-menu-{id}")))
            .occlude()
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

        if let SelectLayout::Fill(min) = layout {
            menu_list = menu_list.min_w(px(min));
        }

        for (idx, opt) in options.iter().enumerate() {
            let is_selected = opt.value == selected_value;
            let opt_val = opt.value.clone();
            let cb = on_select.clone();
            let opt_el = div()
                .id(SharedString::from(format!("select-opt-{id}-{idx}")))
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
                // Constrain the label itself so wrapped rows contribute their
                // full height when GPUI measures the anchored menu.
                .child(
                    div()
                        .max_w(px(376.0))
                        .flex_shrink_0()
                        .child(opt.label.clone()),
                )
                // Reserve the checkmark in every row so changing selection
                // doesn't shift the menu or squeeze its longest label.
                .child(
                    div()
                        .w(px(10.0))
                        .flex_shrink_0()
                        .text_size(px(11.0))
                        .text_color(palette.brand_agy)
                        .when(is_selected, |mark| mark.child("✓")),
                );
            menu_list = menu_list.child(opt_el);
        }

        // Match the trigger's outer edge. A short inline label can open a
        // much wider menu near the right edge of the popover.
        // Anchor at the trigger's midpoint so a flipped menu keeps the same gap.
        let half_height = trigger_height / 2.0;
        let anchor = div().absolute().top(px(half_height));
        let (anchor, corner) = match layout {
            SelectLayout::Compact | SelectLayout::Fit => (anchor.right_0(), gpui::Corner::TopRight),
            SelectLayout::Fill(_) => (anchor.left_0(), gpui::Corner::TopLeft),
        };
        let menu = gpui::anchored()
            .anchor(corner)
            .child(div().py(px(half_height + 4.0)).child(menu_list));
        wrapper = wrapper.child(deferred(anchor.child(menu)).with_priority(50));
    }

    wrapper.into_any_element()
}
