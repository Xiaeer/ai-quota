pub const PILL_WIDTH_QUOTA: f32 = 224.0;
pub const PILL_WIDTH_TPS: f32 = 286.0;
pub const PILL_HEIGHT: f32 = 36.0;
pub const PILL_DOCK_WIDTH: f32 = 6.0;
pub const POPOVER_WIDTH: f32 = 472.0;
pub const POPOVER_MIN_HEIGHT: f32 = 220.0;
pub const POPOVER_DEFAULT_HEIGHT: f32 = 640.0;
pub const POPOVER_MAX_HEIGHT: f32 = 740.0;
pub const MAIN_PANEL_DEFAULT_WIDTH: f32 = 1220.0;
pub const MAIN_PANEL_DEFAULT_HEIGHT: f32 = 820.0;
pub const MAIN_PANEL_MIN_WIDTH: f32 = 920.0;
pub const MAIN_PANEL_MIN_HEIGHT: f32 = 640.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl ScreenRect {
    pub fn from_edges(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            x: left,
            y: top,
            width: (right - left).max(0),
            height: (bottom - top).max(0),
        }
    }

    pub fn right(self) -> i32 {
        self.x + self.width
    }

    pub fn bottom(self) -> i32 {
        self.y + self.height
    }

    pub fn center_y(self) -> i32 {
        self.y + self.height / 2
    }

    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    pub fn overlap_area(self, other: Self) -> i64 {
        let w = i64::from((self.right().min(other.right()) - self.x.max(other.x)).max(0));
        let h = i64::from((self.bottom().min(other.bottom()) - self.y.max(other.y)).max(0));
        w * h
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PillPlacement {
    pub rect: ScreenRect,
    pub docked: bool,
}

#[derive(Clone, Copy, Debug)]
enum DockSide {
    Left,
    Right,
}

pub fn place_pill(
    screen: ScreenRect,
    work_area: ScreenRect,
    scale: f32,
    logical_size: (f32, f32),
    desired: Option<(i32, i32)>,
    auto_dock: bool,
    hovered: bool,
) -> PillPlacement {
    let desired = desired.filter(|&(x, y)| screen.contains(x, y));
    let area = if desired.is_some() { screen } else { work_area };
    let width = ((logical_size.0 * scale).round() as i32)
        .max(1)
        .min(area.width);
    let height = ((logical_size.1 * scale).round() as i32)
        .max(1)
        .min(area.height);
    let margin = (16.0 * scale).round() as i32;
    let (tx, ty) = desired.unwrap_or((
        area.right() - width - margin,
        area.bottom() - height - margin,
    ));
    let mut ex = tx.clamp(area.x, (area.right() - width).max(area.x));
    let ey = ty.clamp(area.y, (area.bottom() - height).max(area.y));

    let dock_area = if ex >= work_area.x && ex + width <= work_area.right() {
        work_area
    } else {
        area
    };
    let snap = (8.0 * scale).round() as i32;
    let dock = if !auto_dock || desired.is_none() {
        None
    } else if ex - dock_area.x <= snap {
        Some(DockSide::Left)
    } else if dock_area.right() - (ex + width) <= snap {
        Some(DockSide::Right)
    } else {
        None
    };

    if matches!(dock, Some(DockSide::Left)) {
        ex = dock_area.x;
    } else if matches!(dock, Some(DockSide::Right)) {
        ex = dock_area.right() - width;
    }

    let mut rect = ScreenRect {
        x: ex,
        y: ey,
        width,
        height,
    };
    let docked = !hovered && dock.is_some();
    if docked {
        let strip_w = ((PILL_DOCK_WIDTH * scale).round() as i32).max(4).min(width);
        rect.width = strip_w;
        if matches!(dock, Some(DockSide::Right)) {
            rect.x = dock_area.right() - strip_w;
        }
    }

    PillPlacement { rect, docked }
}

pub fn place_popover(
    work_area: ScreenRect,
    anchor: Option<ScreenRect>,
    pill: Option<ScreenRect>,
    scale: f32,
    logical_width: f32,
    logical_height: f32,
) -> ScreenRect {
    let margin = (8.0 * scale).round() as i32;
    let gap = (8.0 * scale).round() as i32;
    let inset_x = margin.min((work_area.width - 1).max(0) / 2);
    let inset_y = margin.min((work_area.height - 1).max(0) / 2);
    let area = ScreenRect::from_edges(
        work_area.x + inset_x,
        work_area.y + inset_y,
        work_area.right() - inset_x,
        work_area.bottom() - inset_y,
    );
    let width = ((logical_width * scale).round() as i32)
        .max(1)
        .min(area.width.max(1));
    let height = ((logical_height.clamp(POPOVER_MIN_HEIGHT, POPOVER_MAX_HEIGHT) * scale).round()
        as i32)
        .max(1)
        .min(area.height.max(1));

    let preferred = anchor
        .and_then(|a| place_anchored_popover(area, a, width, height, gap))
        .unwrap_or(ScreenRect {
            x: (area.right() - width).max(area.x),
            y: (area.bottom() - height).max(area.y),
            width,
            height,
        });

    // If a tray-anchored popover would cover the pill, re-anchor against the pill instead.
    if let Some(pill_rect) = pill
        && preferred.overlap_area(pill_rect) > 0
        && let Some(avoided) = place_anchored_popover(area, pill_rect, width, height, gap)
    {
        return avoided;
    }
    preferred
}

fn place_anchored_popover(
    area: ScreenRect,
    anchor: ScreenRect,
    width: i32,
    height: i32,
    gap: i32,
) -> Option<ScreenRect> {
    let left = area.x;
    let top = area.y;
    let right = area.right();
    let bottom = area.bottom();
    let above = anchor.y.saturating_sub(gap).clamp(top, bottom);
    let below = anchor.bottom().saturating_add(gap).clamp(top, bottom);
    let left_of = anchor.x.saturating_sub(gap).clamp(left, right);
    let right_of = anchor.right().saturating_add(gap).clamp(left, right);

    // Candidate non-overlapping regions in preference order: Above, Below, Left, Right.
    let candidates = [
        ScreenRect::from_edges(left, top, right, above),
        ScreenRect::from_edges(left, below, right, bottom),
        ScreenRect::from_edges(left, top, left_of, bottom),
        ScreenRect::from_edges(right_of, top, right, bottom),
    ];

    let (idx, bounds, fw, fh) = candidates
        .into_iter()
        .enumerate()
        .filter(|(_, b)| b.width > 0 && b.height > 0)
        .map(|(idx, b)| (idx, b, width.min(b.width), height.min(b.height)))
        .max_by_key(|(idx, _, fw, fh)| (*fw, *fh, std::cmp::Reverse(*idx)))?;

    let (ideal_x, ideal_y) = match idx {
        // Above / Below: horizontally centered on anchor, vertically flush with anchor edge.
        0 => (anchor.x + (anchor.width - fw) / 2, bounds.bottom() - fh),
        1 => (anchor.x + (anchor.width - fw) / 2, bounds.y),
        // Left / Right: horizontally flush beside anchor, vertically centered on anchor.
        2 => (bounds.right() - fw, anchor.center_y() - fh / 2),
        _ => (bounds.x, anchor.center_y() - fh / 2),
    };

    Some(ScreenRect {
        x: ideal_x.clamp(bounds.x, (bounds.right() - fw).max(bounds.x)),
        y: ideal_y.clamp(bounds.y, (bounds.bottom() - fh).max(bounds.y)),
        width: fw,
        height: fh,
    })
}

pub fn place_main_panel(work_area: ScreenRect, scale: f32) -> ScreenRect {
    let margin = (24.0 * scale).round() as i32;
    let avail_w = (work_area.width - margin * 2).max(320);
    let avail_h = (work_area.height - margin * 2).max(240);
    let target_w = ((MAIN_PANEL_DEFAULT_WIDTH * scale).round() as i32).min(avail_w);
    let target_h = ((MAIN_PANEL_DEFAULT_HEIGHT * scale).round() as i32).min(avail_h);
    let x = work_area.x + (work_area.width - target_w) / 2;
    let y = work_area.y + (work_area.height - target_h) / 2;
    ScreenRect {
        x: x.max(work_area.x),
        y: y.max(work_area.y),
        width: target_w,
        height: target_h,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pill_auto_docks_when_near_edge_and_expands_on_hover() {
        let screen = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let work = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };
        let idle = place_pill(
            screen,
            work,
            1.0,
            (224.0, 36.0),
            Some((1916, 400)),
            true,
            false,
        );
        assert!(idle.docked);
        assert_eq!(idle.rect.width, 6);
        assert_eq!(idle.rect.right(), 1920);

        let hovered = place_pill(
            screen,
            work,
            1.0,
            (224.0, 36.0),
            Some((1916, 400)),
            true,
            true,
        );
        assert!(!hovered.docked);
        assert_eq!(hovered.rect.width, 224);
        assert_eq!(hovered.rect.right(), 1920);
    }

    #[test]
    fn popover_stays_clamped_within_work_area() {
        let work = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };
        let anchor = ScreenRect {
            x: 1700,
            y: 990,
            width: 220,
            height: 36,
        };
        let rect = place_popover(work, Some(anchor), Some(anchor), 1.0, 472.0, 560.0);
        assert!(rect.x >= work.x + 8);
        assert!(rect.right() <= work.right() - 8);
        assert!(rect.bottom() <= anchor.y);
        assert_eq!(rect.overlap_area(anchor), 0);
    }

    #[test]
    fn popover_places_beside_middle_pill_without_overlap() {
        let work = ScreenRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };
        // Pill sitting in the middle of the screen where neither above nor below fits 660px.
        let mid_pill = ScreenRect {
            x: 840,
            y: 500,
            width: 224,
            height: 36,
        };
        let rect = place_popover(work, Some(mid_pill), Some(mid_pill), 1.0, 472.0, 660.0);
        assert_eq!(rect.overlap_area(mid_pill), 0);
        assert_eq!(rect.width, 472);
        assert_eq!(rect.height, 660);
        assert!(rect.right() <= mid_pill.x || rect.x >= mid_pill.right());

        // Pill near the left edge: must open to the right without overlapping.
        let left_pill = ScreenRect {
            x: 8,
            y: 500,
            width: 224,
            height: 36,
        };
        let rect_r = place_popover(work, Some(left_pill), Some(left_pill), 1.0, 472.0, 660.0);
        assert_eq!(rect_r.overlap_area(left_pill), 0);
        assert!(rect_r.x >= left_pill.right());
    }

    #[test]
    fn main_panel_centers_and_clamps_to_smaller_screens() {
        let small = ScreenRect {
            x: 0,
            y: 0,
            width: 1024,
            height: 700,
        };
        let rect = place_main_panel(small, 1.0);
        assert!(rect.width <= small.width - 48);
        assert!(rect.height <= small.height - 48);
        assert!(rect.x >= small.x && rect.right() <= small.right());
        assert!(rect.y >= small.y && rect.bottom() <= small.bottom());

        let wide = ScreenRect {
            x: 100,
            y: 50,
            width: 2560,
            height: 1400,
        };
        let rect_w = place_main_panel(wide, 1.0);
        assert_eq!(rect_w.width, MAIN_PANEL_DEFAULT_WIDTH as i32);
        assert_eq!(rect_w.height, MAIN_PANEL_DEFAULT_HEIGHT as i32);
        assert_eq!(rect_w.x, wide.x + (wide.width - rect_w.width) / 2);
        assert_eq!(rect_w.y, wide.y + (wide.height - rect_w.height) / 2);
    }
}
