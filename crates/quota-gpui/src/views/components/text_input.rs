use std::ops::Range;

use gpui::{
    div, fill, hsla, point, prelude::*, px, size, Bounds, ClipboardItem, Context, CursorStyle,
    ElementId, ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle,
    Focusable, GlobalElementId, InspectorElementId, KeyDownEvent, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, ShapedLine,
    SharedString, Style, TextRun, UTF16Selection, UnderlineStyle, Window,
};

use crate::theme::{mono_font_family, ui_font_family, ResolvedTheme, ThemePalette};

#[derive(Clone, Debug)]
pub enum TextInputEvent {
    Change(String),
    Submit,
}

pub struct TextInput {
    focus_handle: FocusHandle,
    value: String,
    placeholder: SharedString,
    mono: bool,
    disabled: bool,
    invalid: bool,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    is_selecting: bool,
    scroll_x: f32,
    theme_preference: String,
}

impl EventEmitter<TextInputEvent> for TextInput {}

impl TextInput {
    pub fn new(
        cx: &mut Context<Self>,
        initial_value: impl Into<String>,
        placeholder: impl Into<SharedString>,
    ) -> Self {
        let value = initial_value.into();
        let len = value.len();
        Self {
            focus_handle: cx.focus_handle().tab_stop(true),
            value,
            placeholder: placeholder.into(),
            mono: false,
            disabled: false,
            invalid: false,
            selected_range: len..len,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            is_selecting: false,
            scroll_x: 0.0,
            theme_preference: "dark".to_owned(),
        }
    }

    pub fn with_mono(mut self, mono: bool) -> Self {
        self.mono = mono;
        self
    }

    pub fn set_theme_preference(&mut self, theme: &str) {
        if self.theme_preference != theme {
            self.theme_preference = theme.to_owned();
        }
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    pub fn set_value(&mut self, next: impl Into<String>, cx: &mut Context<Self>) {
        let next = next.into();
        if self.value == next {
            return;
        }
        self.value = next;
        let len = self.value.len();
        self.selected_range = len..len;
        self.selection_reversed = false;
        self.marked_range = None;
        self.scroll_x = 0.0;
        cx.notify();
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let clamped = clamp_char_boundary(&self.value, offset);
        self.selected_range = clamped..clamped;
        self.selection_reversed = false;
        cx.notify();
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let offset = clamp_char_boundary(&self.value, offset);
        if self.selection_reversed {
            self.selected_range.start = offset;
        } else {
            self.selected_range.end = offset;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        cx.notify();
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selected_range = 0..self.value.len();
        self.selection_reversed = false;
        cx.notify();
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        prev_char_boundary(&self.value, offset)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        next_char_boundary(&self.value, offset)
    }

    fn apply_edit(
        &mut self,
        range: Range<usize>,
        replacement: &str,
        new_selected_offset: Option<usize>,
    ) {
        let clean = sanitize_single_line(replacement);
        let start = clamp_char_boundary(&self.value, range.start);
        let end = clamp_char_boundary(&self.value, range.end.max(start));
        self.value = format!("{}{}{}", &self.value[..start], clean, &self.value[end..]);
        let caret = new_selected_offset
            .map(|off| clamp_char_boundary(&self.value, off))
            .unwrap_or_else(|| start + clean.len());
        self.selected_range = caret..caret;
        self.selection_reversed = false;
        self.marked_range = None;
    }

    fn backspace(&mut self, cx: &mut Context<Self>) {
        if self.disabled {
            return;
        }
        if self.selected_range.is_empty() {
            let start = self.previous_boundary(self.cursor_offset());
            let end = self.cursor_offset();
            if start == end {
                return;
            }
            self.apply_edit(start..end, "", None);
        } else {
            self.apply_edit(self.selected_range.clone(), "", None);
        }
        cx.emit(TextInputEvent::Change(self.value.clone()));
        cx.notify();
    }

    fn delete_forward(&mut self, cx: &mut Context<Self>) {
        if self.disabled {
            return;
        }
        if self.selected_range.is_empty() {
            let start = self.cursor_offset();
            let end = self.next_boundary(start);
            if start == end {
                return;
            }
            self.apply_edit(start..end, "", None);
        } else {
            self.apply_edit(self.selected_range.clone(), "", None);
        }
        cx.emit(TextInputEvent::Change(self.value.clone()));
        cx.notify();
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        utf16_to_utf8_offset(&self.value, offset)
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        utf8_to_utf16_offset(&self.value, offset)
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.value.is_empty() {
            return 0;
        }
        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return self.value.len();
        };
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.value.len();
        }
        let local_x = position.x - bounds.left() + px(self.scroll_x);
        line.closest_index_for_x(local_x.max(px(0.0)))
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.disabled {
            return;
        }
        window.focus(&self.focus_handle);
        self.is_selecting = true;
        if event.click_count >= 2 {
            self.select_all(cx);
            return;
        }
        let idx = self.index_for_mouse_position(event.position);
        if event.modifiers.shift {
            self.select_to(idx, cx);
        } else {
            self.move_to(idx, cx);
        }
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_selecting && !self.disabled {
            let idx = self.index_for_mouse_position(event.position);
            self.select_to(idx, cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.disabled {
            return;
        }
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;
        let primary = mods.control || mods.platform;

        if primary && !mods.alt {
            match key.to_ascii_lowercase().as_str() {
                "a" => {
                    cx.stop_propagation();
                    self.select_all(cx);
                    return;
                }
                "c" => {
                    cx.stop_propagation();
                    if !self.selected_range.is_empty() {
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            self.value[self.selected_range.clone()].to_owned(),
                        ));
                    }
                    return;
                }
                "x" => {
                    cx.stop_propagation();
                    if !self.selected_range.is_empty() {
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            self.value[self.selected_range.clone()].to_owned(),
                        ));
                        self.apply_edit(self.selected_range.clone(), "", None);
                        cx.emit(TextInputEvent::Change(self.value.clone()));
                        cx.notify();
                    }
                    return;
                }
                "v" => {
                    cx.stop_propagation();
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        let range = self
                            .marked_range
                            .clone()
                            .unwrap_or_else(|| self.selected_range.clone());
                        self.apply_edit(range, &text, None);
                        cx.emit(TextInputEvent::Change(self.value.clone()));
                        cx.notify();
                    }
                    return;
                }
                _ => {}
            }
        }

        match key {
            "tab" => {} // The panel moves focus in tab order.
            "backspace" => {
                cx.stop_propagation();
                self.backspace(cx);
            }
            "delete" => {
                cx.stop_propagation();
                self.delete_forward(cx);
            }
            "left" => {
                cx.stop_propagation();
                if mods.shift {
                    let prev = self.previous_boundary(self.cursor_offset());
                    self.select_to(prev, cx);
                } else if !self.selected_range.is_empty() {
                    self.move_to(self.selected_range.start, cx);
                } else {
                    let prev = self.previous_boundary(self.cursor_offset());
                    self.move_to(prev, cx);
                }
            }
            "right" => {
                cx.stop_propagation();
                if mods.shift {
                    let next = self.next_boundary(self.cursor_offset());
                    self.select_to(next, cx);
                } else if !self.selected_range.is_empty() {
                    self.move_to(self.selected_range.end, cx);
                } else {
                    let next = self.next_boundary(self.cursor_offset());
                    self.move_to(next, cx);
                }
            }
            "home" => {
                cx.stop_propagation();
                if mods.shift {
                    self.select_to(0, cx);
                } else {
                    self.move_to(0, cx);
                }
            }
            "end" => {
                cx.stop_propagation();
                let end = self.value.len();
                if mods.shift {
                    self.select_to(end, cx);
                } else {
                    self.move_to(end, cx);
                }
            }
            "enter" => {
                cx.stop_propagation();
                cx.emit(TextInputEvent::Submit);
            }
            "escape" => {
                cx.stop_propagation();
                window.blur();
            }
            _ => {
                // Prevent global single-key hotkeys (like 'R' to refresh) from firing while typing.
                if !primary && !mods.alt {
                    cx.stop_propagation();
                }
            }
        }
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.value[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.disabled {
            return;
        }
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        self.apply_edit(range, new_text, None);
        cx.emit(TextInputEvent::Change(self.value.clone()));
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.disabled {
            return;
        }
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        let clean = sanitize_single_line(new_text);
        let start = clamp_char_boundary(&self.value, range.start);
        let end = clamp_char_boundary(&self.value, range.end.max(start));
        self.value = format!("{}{}{}", &self.value[..start], clean, &self.value[end..]);
        if !clean.is_empty() {
            self.marked_range = Some(start..start + clean.len());
        } else {
            self.marked_range = None;
        }
        self.selected_range = new_selected_range_utf16
            .as_ref()
            .map(|r| {
                let s = start + utf16_to_utf8_offset(&clean, r.start);
                let e = start + utf16_to_utf8_offset(&clean, r.end);
                s..e
            })
            .unwrap_or_else(|| (start + clean.len())..(start + clean.len()));
        self.selection_reversed = false;
        cx.emit(TextInputEvent::Change(self.value.clone()));
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let line = self.last_layout.as_ref()?;
        let range = self.range_from_utf16(&range_utf16);
        let start_x = line.x_for_index(range.start) - px(self.scroll_x);
        let end_x = line.x_for_index(range.end) - px(self.scroll_x);
        Some(Bounds::from_corners(
            point(bounds.left() + start_x, bounds.top()),
            point(bounds.left() + end_x, bounds.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let idx = self.index_for_mouse_position(point);
        Some(self.offset_to_utf16(idx))
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = ResolvedTheme::resolve(&self.theme_preference, window.appearance());
        let palette = ThemePalette::for_theme(theme);
        let focused = self.focus_handle.is_focused(window);
        let border_color = if self.invalid {
            palette.tone_danger
        } else if focused {
            palette.brand_agy
        } else {
            palette.border_subtle
        };

        let mut container = div()
            .w_full()
            .h(px(32.0))
            .px(px(10.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(border_color)
            .bg(palette.bg_input)
            .flex()
            .flex_row()
            .items_center()
            .overflow_hidden()
            .text_size(px(12.5))
            .text_color(palette.text_primary)
            .font_family(if self.mono {
                mono_font_family()
            } else {
                ui_font_family()
            })
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .child(TextInputElement {
                input: cx.entity(),
                palette,
            });

        if self.disabled {
            container = container.opacity(0.5);
        } else {
            container = container.cursor(CursorStyle::IBeam);
        }
        container
    }
}

struct TextInputElement {
    input: Entity<TextInput>,
    palette: ThemePalette,
}

struct PrepaintState {
    line: Option<ShapedLine>,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
    scroll_x: f32,
}

impl IntoElement for TextInputElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TextInputElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = gpui::relative(1.0).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let value = input.value.clone();
        let placeholder = input.placeholder.clone();
        let selected_range = input.selected_range.clone();
        let marked_range = input.marked_range.clone();
        let cursor = input.cursor_offset();
        let focused = input.focus_handle.is_focused(window);
        let disabled = input.disabled;
        let prev_scroll_x = input.scroll_x;

        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let (display_text, text_color) = if value.is_empty() {
            (placeholder, self.palette.text_muted)
        } else {
            (SharedString::from(value), style.color)
        };

        let run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };

        let runs = if let Some(marked) =
            marked_range.filter(|r| !r.is_empty() && !input.value.is_empty())
        {
            let mut out = Vec::new();
            if marked.start > 0 {
                out.push(TextRun {
                    len: marked.start,
                    ..run.clone()
                });
            }
            out.push(TextRun {
                len: marked.end - marked.start,
                underline: Some(UnderlineStyle {
                    color: Some(self.palette.brand_agy),
                    thickness: px(1.0),
                    wavy: false,
                }),
                ..run.clone()
            });
            if marked.end < display_text.len() {
                out.push(TextRun {
                    len: display_text.len() - marked.end,
                    ..run
                });
            }
            out
        } else {
            vec![run]
        };

        let line = window
            .text_system()
            .shape_line(display_text, font_size, &runs, None);

        let avail_w: f32 = bounds.size.width.into();
        let cursor_x: f32 = if input.value.is_empty() {
            0.0
        } else {
            line.x_for_index(cursor).into()
        };
        let mut scroll_x = prev_scroll_x.max(0.0);
        if cursor_x - scroll_x > (avail_w - 4.0).max(0.0) {
            scroll_x = (cursor_x - avail_w + 8.0).max(0.0);
        } else if cursor_x < scroll_x {
            scroll_x = (cursor_x - 8.0).max(0.0);
        }
        let line_w: f32 = line.width.into();
        if line_w <= avail_w {
            scroll_x = 0.0;
        }

        let (selection, cursor_quad) = if focused && !disabled {
            if selected_range.is_empty() {
                let x = bounds.left() + px(cursor_x - scroll_x);
                (
                    None,
                    Some(fill(
                        Bounds::new(
                            point(x, bounds.top() + px(1.0)),
                            size(px(1.5), (bounds.size.height - px(2.0)).max(px(10.0))),
                        ),
                        self.palette.brand_agy,
                    )),
                )
            } else {
                let s_x: f32 = line.x_for_index(selected_range.start).into();
                let e_x: f32 = line.x_for_index(selected_range.end).into();
                let left = (bounds.left() + px(s_x - scroll_x)).max(bounds.left());
                let right = (bounds.left() + px(e_x - scroll_x)).min(bounds.right());
                let sel_quad = (right > left).then(|| {
                    fill(
                        Bounds::from_corners(
                            point(left, bounds.top()),
                            point(right, bounds.bottom()),
                        ),
                        hsla(
                            self.palette.brand_agy.h,
                            self.palette.brand_agy.s,
                            self.palette.brand_agy.l,
                            0.28,
                        ),
                    )
                });
                (sel_quad, None)
            }
        } else {
            (None, None)
        };

        PrepaintState {
            line: Some(line),
            cursor: cursor_quad,
            selection,
            scroll_x,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        let disabled = self.input.read(cx).disabled;
        if !disabled {
            window.handle_input(
                &focus_handle,
                ElementInputHandler::new(bounds, self.input.clone()),
                cx,
            );
        }

        if let Some(selection) = prepaint.selection.take() {
            window.paint_quad(selection);
        }
        let line = prepaint.line.take().unwrap();
        let origin = point(bounds.origin.x - px(prepaint.scroll_x), bounds.origin.y);
        let _ = line.paint(origin, window.line_height(), window, cx);

        if let Some(cursor) = prepaint.cursor.take() {
            window.paint_quad(cursor);
        }

        self.input.update(cx, |input, _| {
            input.last_layout = Some(line);
            input.last_bounds = Some(bounds);
            input.scroll_x = prepaint.scroll_x;
        });
    }
}

fn sanitize_single_line(raw: &str) -> String {
    raw.replace(['\r', '\n'], "")
}

pub(crate) fn clamp_char_boundary(text: &str, idx: usize) -> usize {
    let mut i = idx.min(text.len());
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

pub(crate) fn prev_char_boundary(text: &str, idx: usize) -> usize {
    let i = clamp_char_boundary(text, idx);
    if i == 0 {
        return 0;
    }
    text[..i]
        .char_indices()
        .next_back()
        .map(|(pos, _)| pos)
        .unwrap_or(0)
}

pub(crate) fn next_char_boundary(text: &str, idx: usize) -> usize {
    let i = clamp_char_boundary(text, idx);
    if i >= text.len() {
        return text.len();
    }
    text[i..]
        .chars()
        .next()
        .map(|ch| i + ch.len_utf8())
        .unwrap_or(text.len())
}

pub(crate) fn utf16_to_utf8_offset(text: &str, utf16_offset: usize) -> usize {
    let mut utf8 = 0;
    let mut utf16 = 0;
    for ch in text.chars() {
        if utf16 >= utf16_offset {
            break;
        }
        utf16 += ch.len_utf16();
        utf8 += ch.len_utf8();
    }
    utf8
}

pub(crate) fn utf8_to_utf16_offset(text: &str, utf8_offset: usize) -> usize {
    let clamped = clamp_char_boundary(text, utf8_offset);
    text[..clamped].chars().map(char::len_utf16).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_and_utf16_offsets_handle_ascii_cjk_and_emoji() {
        let s = "A中文🚀B";
        assert_eq!(utf8_to_utf16_offset(s, 0), 0);
        assert_eq!(utf8_to_utf16_offset(s, 1), 1); // after 'A'
        assert_eq!(utf8_to_utf16_offset(s, 4), 2); // after '中'
        assert_eq!(utf8_to_utf16_offset(s, 7), 3); // after '文'
        assert_eq!(utf8_to_utf16_offset(s, 11), 5); // after '🚀' (surrogate pair = 2)
        assert_eq!(utf8_to_utf16_offset(s, 12), 6); // after 'B'

        assert_eq!(utf16_to_utf8_offset(s, 2), 4);
        assert_eq!(utf16_to_utf8_offset(s, 3), 7);
        assert_eq!(utf16_to_utf8_offset(s, 5), 11);
        assert_eq!(utf16_to_utf8_offset(s, 99), 12);

        assert_eq!(prev_char_boundary(s, 11), 7);
        assert_eq!(next_char_boundary(s, 7), 11);
        assert_eq!(clamp_char_boundary(s, 5), 4);
    }
}
