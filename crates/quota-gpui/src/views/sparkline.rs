use gpui::{
    canvas, div, fill, point, prelude::*, px, size, AnyElement, Bounds, Hsla, PathBuilder, Pixels,
    Point,
};
use quota_core::model::{ThrottleStatus, TpsSamplePoint};

use crate::theme::ThemePalette;

pub fn render_sparkline(
    samples: &[TpsSamplePoint],
    baseline_tps: Option<f64>,
    status: ThrottleStatus,
    palette: &ThemePalette,
    width: f32,
    height: f32,
) -> AnyElement {
    if samples.is_empty() {
        return div()
            .w(px(width))
            .h(px(height))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(11.0))
            .text_color(palette.text_muted)
            .child("—")
            .into_any_element();
    }

    let values: Vec<f64> = samples.iter().map(|s| s.tps).collect();
    let stroke_color = palette.spark_color(status);
    let area_color = Hsla {
        a: 0.16,
        ..stroke_color
    };
    let baseline_color = palette.border_strong;

    canvas(
        move |_bounds, _window, _cx| {},
        move |bounds: Bounds<Pixels>, (), window, _cx| {
            let mut min_val = values.iter().copied().fold(f64::INFINITY, f64::min);
            let mut max_val = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            if let Some(base) = baseline_tps {
                min_val = min_val.min(base);
                max_val = max_val.max(base);
            }
            min_val *= 0.85;
            max_val *= 1.1;
            let span = (max_val - min_val).max(1.0);

            let pad_x = 3.0_f32;
            let pad_y = 3.0_f32;
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            let ox: f32 = bounds.origin.x.into();
            let oy: f32 = bounds.origin.y.into();
            let inner_w = (w - pad_x * 2.0).max(1.0);
            let inner_h = (h - pad_y * 2.0).max(1.0);

            let to_y = |val: f64| -> f32 {
                let norm = ((val - min_val) / span).clamp(0.0, 1.0) as f32;
                oy + pad_y + inner_h * (1.0 - norm)
            };

            if let Some(base) = baseline_tps {
                let by = to_y(base);
                let mut dash = PathBuilder::stroke(px(1.0)).dash_array(&[px(2.0), px(2.0)]);
                dash.move_to(point(px(ox + pad_x), px(by)));
                dash.line_to(point(px(ox + w - pad_x), px(by)));
                if let Ok(path) = dash.build() {
                    window.paint_path(path, baseline_color);
                }
            }

            let coords: Vec<Point<Pixels>> = values
                .iter()
                .enumerate()
                .map(|(idx, &val)| {
                    let x = if values.len() == 1 {
                        ox + w * 0.5
                    } else {
                        ox + pad_x + (idx as f32 / (values.len() - 1) as f32) * inner_w
                    };
                    point(px(x), px(to_y(val)))
                })
                .collect();

            if coords.len() > 1 {
                let bottom_y = px(oy + h - pad_y);
                let mut area = PathBuilder::fill();
                area.move_to(coords[0]);
                for &pt in &coords[1..] {
                    area.line_to(pt);
                }
                area.line_to(point(coords[coords.len() - 1].x, bottom_y));
                area.line_to(point(coords[0].x, bottom_y));
                area.close();
                if let Ok(path) = area.build() {
                    window.paint_path(path, area_color);
                }

                let mut line = PathBuilder::stroke(px(1.6));
                line.move_to(coords[0]);
                for &pt in &coords[1..] {
                    line.line_to(pt);
                }
                if let Ok(path) = line.build() {
                    window.paint_path(path, stroke_color);
                }
            }

            if let Some(&last) = coords.last() {
                let r = px(2.5);
                let dot_bounds = Bounds {
                    origin: point(last.x - r, last.y - r),
                    size: size(r * 2.0, r * 2.0),
                };
                window.paint_quad(fill(dot_bounds, stroke_color).corner_radii(r));
            }
        },
    )
    .w(px(width))
    .h(px(height))
    .flex_shrink_0()
    .into_any_element()
}
