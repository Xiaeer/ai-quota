use gpui::{div, prelude::*, px, rgba, AnyElement, ClickEvent, SharedString, Window};

use crate::theme::ThemePalette;

pub fn render_toggle_switch(
    id: impl Into<SharedString>,
    checked: bool,
    disabled: bool,
    palette: &ThemePalette,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let id = id.into();
    let track_bg = if checked {
        palette.brand_agy
    } else {
        palette.bg_track
    };
    let knob_left = if checked { px(18.0) } else { px(2.0) };

    let mut switch = div()
        .id(id)
        .relative()
        .flex_shrink_0()
        .w(px(36.0))
        .h(px(20.0))
        .rounded_full()
        .bg(track_bg)
        .border_1()
        .border_color(if checked {
            palette.brand_agy_border
        } else {
            palette.border_subtle
        })
        .child(
            div()
                .absolute()
                .top(px(1.5))
                .left(knob_left)
                .w(px(15.0))
                .h(px(15.0))
                .rounded_full()
                .bg(rgba(0xffffffff)),
        );

    if disabled {
        switch = switch.opacity(0.45);
    } else {
        switch = switch.cursor_pointer().on_click(on_toggle);
    }

    switch.into_any_element()
}
