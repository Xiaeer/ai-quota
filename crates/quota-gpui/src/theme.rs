use gpui::{
    hsla, linear_color_stop, linear_gradient, point, px, rgba, Background, BoxShadow, Hsla,
    WindowAppearance,
};
use quota_core::model::{
    AntiNerfStatus, ForecastStatus, FreshnessState, PillHealthTone, QuotaCardView, ThrottleStatus,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedTheme {
    Dark,
    Light,
}

impl ResolvedTheme {
    pub fn resolve(preference: &str, appearance: WindowAppearance) -> Self {
        match preference.trim().to_ascii_lowercase().as_str() {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => match appearance {
                WindowAppearance::Light | WindowAppearance::VibrantLight => Self::Light,
                WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::Dark,
            },
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ThemePalette {
    pub is_light: bool,
    pub bg_app: Hsla,
    pub bg_sidebar: Hsla,
    pub bg_popover: Hsla,
    pub bg_pill: Hsla,
    pub bg_card: Hsla,
    pub bg_card_hover: Hsla,
    pub bg_surface: Hsla,
    pub bg_surface_hover: Hsla,
    pub bg_input: Hsla,
    pub bg_elevated: Hsla,
    pub bg_select: Hsla,
    pub bg_track: Hsla,
    pub bg_modal_backdrop: Hsla,
    pub border_subtle: Hsla,
    pub border_inner: Hsla,
    pub border_strong: Hsla,
    pub text_primary: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub text_info: Hsla,
    pub text_good: Hsla,
    pub text_warn: Hsla,
    pub text_danger: Hsla,
    pub brand_agy: Hsla,
    pub brand_agy_soft: Hsla,
    pub brand_agy_soft_hover: Hsla,
    pub brand_agy_border: Hsla,
    pub brand_agy_text: Hsla,
    pub brand_cdx_soft: Hsla,
    pub brand_cdx_soft_hover: Hsla,
    pub brand_cdx_border: Hsla,
    pub brand_cdx_text: Hsla,
    pub good_soft_bg: Hsla,
    pub good_soft_border: Hsla,
    pub warn_soft_bg: Hsla,
    pub warn_soft_border: Hsla,
    pub danger_soft_bg: Hsla,
    pub danger_soft_border: Hsla,
    pub spark_good: Hsla,
    pub spark_warn: Hsla,
    pub spark_danger: Hsla,
    pub tone_good: Hsla,
    pub tone_warn: Hsla,
    pub tone_danger: Hsla,
    pub tone_stale: Hsla,
    pub tone_empty: Hsla,
    pub chart_grid: Hsla,
    pub chart_axis: Hsla,
    pub chart_tooltip_bg: Hsla,
    pub chart_tooltip_border: Hsla,
    pub chart_bar_agy: Hsla,
    pub chart_bar_cdx: Hsla,
    pub chart_line_tokens: Hsla,
    pub chart_dot_tps: Hsla,
    pub heatmap_empty: Hsla,
    pub heatmap_low: Hsla,
    pub heatmap_mid: Hsla,
    pub heatmap_high: Hsla,
}

impl ThemePalette {
    pub fn for_theme(theme: ResolvedTheme) -> Self {
        match theme {
            ResolvedTheme::Dark => Self::dark(),
            ResolvedTheme::Light => Self::light(),
        }
    }

    pub fn card_shadow(&self) -> Vec<BoxShadow> {
        if self.is_light {
            vec![
                BoxShadow {
                    color: rgba(0x0f172a10).into(),
                    offset: point(px(0.0), px(1.5)),
                    blur_radius: px(4.0),
                    spread_radius: px(0.0),
                },
                BoxShadow {
                    color: rgba(0x0f172a08).into(),
                    offset: point(px(0.0), px(1.0)),
                    blur_radius: px(1.5),
                    spread_radius: px(0.0),
                },
            ]
        } else {
            vec![BoxShadow {
                color: rgba(0x00000038).into(),
                offset: point(px(0.0), px(2.0)),
                blur_radius: px(8.0),
                spread_radius: px(0.0),
            }]
        }
    }

    pub fn dark() -> Self {
        Self {
            is_light: false,
            bg_app: rgba(0x0c0e14ff).into(),
            bg_sidebar: rgba(0x0f121aff).into(),
            bg_popover: rgba(0x0f1118e3).into(),
            bg_pill: rgba(0x0f1118eb).into(),
            bg_card: rgba(0xffffff0c).into(),
            bg_card_hover: rgba(0xffffff13).into(),
            bg_surface: rgba(0xffffff0a).into(),
            bg_surface_hover: rgba(0xffffff16).into(),
            bg_input: rgba(0xffffff0c).into(),
            bg_elevated: rgba(0x141824ff).into(),
            bg_select: rgba(0x181c28ff).into(),
            bg_track: rgba(0xffffff1f).into(),
            bg_modal_backdrop: rgba(0x000000ad).into(),
            border_subtle: rgba(0xffffff1b).into(),
            border_inner: rgba(0xffffff12).into(),
            border_strong: rgba(0xffffff2f).into(),
            text_primary: rgba(0xf1f5f9ff).into(),
            text_secondary: rgba(0x94a3b8ff).into(),
            text_muted: rgba(0x7c8ea6ff).into(),
            text_info: rgba(0x7dd3fcff).into(),
            text_good: rgba(0x6ee7b7ff).into(),
            text_warn: rgba(0xfcd34dff).into(),
            text_danger: rgba(0xfda4afff).into(),
            brand_agy: rgba(0x818cf8ff).into(),
            brand_agy_soft: rgba(0x818cf833).into(),
            brand_agy_soft_hover: rgba(0x818cf84d).into(),
            brand_agy_border: rgba(0x818cf852).into(),
            brand_agy_text: rgba(0xc7d2feff).into(),
            brand_cdx_soft: rgba(0x34d39933).into(),
            brand_cdx_soft_hover: rgba(0x34d3994d).into(),
            brand_cdx_border: rgba(0x34d39952).into(),
            brand_cdx_text: rgba(0xa7f3d0ff).into(),
            good_soft_bg: rgba(0x10b98122).into(),
            good_soft_border: rgba(0x10b98144).into(),
            warn_soft_bg: rgba(0xf59e0b22).into(),
            warn_soft_border: rgba(0xf59e0b44).into(),
            danger_soft_bg: rgba(0xef444422).into(),
            danger_soft_border: rgba(0xef444444).into(),
            spark_good: rgba(0x34d399ff).into(),
            spark_warn: rgba(0xfbbf24ff).into(),
            spark_danger: rgba(0xfb7185ff).into(),
            tone_good: rgba(0x22c55eff).into(),
            tone_warn: rgba(0xf59e0bff).into(),
            tone_danger: rgba(0xef4444ff).into(),
            tone_stale: rgba(0xca8a04ff).into(),
            tone_empty: rgba(0x64748bff).into(),
            chart_grid: rgba(0x94a3b824).into(),
            chart_axis: rgba(0x94a3b8ff).into(),
            chart_tooltip_bg: rgba(0x141824ff).into(),
            chart_tooltip_border: rgba(0xffffff24).into(),
            chart_bar_agy: rgba(0x818cf8ff).into(),
            chart_bar_cdx: rgba(0x34d399ff).into(),
            chart_line_tokens: rgba(0x38bdf8ff).into(),
            chart_dot_tps: rgba(0xa5b4fcff).into(),
            heatmap_empty: rgba(0xffffff0f).into(),
            heatmap_low: rgba(0x6366f159).into(),
            heatmap_mid: rgba(0x6366f1b8).into(),
            heatmap_high: rgba(0x818cf8ff).into(),
        }
    }

    pub fn light() -> Self {
        Self {
            is_light: true,
            bg_app: rgba(0xf1f5f9ff).into(),
            bg_sidebar: rgba(0xf8fafcff).into(),
            bg_popover: rgba(0xf8fafcf5).into(),
            bg_pill: rgba(0xfffffffa).into(),
            bg_card: rgba(0xffffffff).into(),
            bg_card_hover: rgba(0xf8fafcff).into(),
            bg_surface: rgba(0x0f172a0b).into(),
            bg_surface_hover: rgba(0x0f172a16).into(),
            bg_input: rgba(0xffffffff).into(),
            bg_elevated: rgba(0xf8fafcff).into(),
            bg_select: rgba(0xffffffff).into(),
            bg_track: rgba(0x0f172a1c).into(),
            bg_modal_backdrop: rgba(0x0f172a6b).into(),
            border_subtle: rgba(0x0f172a1e).into(),
            border_inner: rgba(0x0f172a12).into(),
            border_strong: rgba(0x0f172a36).into(),
            text_primary: rgba(0x0f172aff).into(),
            text_secondary: rgba(0x475569ff).into(),
            text_muted: rgba(0x64748bff).into(),
            text_info: rgba(0x0369a1ff).into(),
            text_good: rgba(0x047857ff).into(),
            text_warn: rgba(0xb45309ff).into(),
            text_danger: rgba(0xb91c1cff).into(),
            brand_agy: rgba(0x4f46e5ff).into(),
            brand_agy_soft: rgba(0x4f46e51c).into(),
            brand_agy_soft_hover: rgba(0x4f46e52e).into(),
            brand_agy_border: rgba(0x4f46e547).into(),
            brand_agy_text: rgba(0x4338caff).into(),
            brand_cdx_soft: rgba(0x0596691c).into(),
            brand_cdx_soft_hover: rgba(0x0596692e).into(),
            brand_cdx_border: rgba(0x05966947).into(),
            brand_cdx_text: rgba(0x047857ff).into(),
            good_soft_bg: rgba(0x10b9811f).into(),
            good_soft_border: rgba(0x10b98140).into(),
            warn_soft_bg: rgba(0xf59e0b1f).into(),
            warn_soft_border: rgba(0xf59e0b40).into(),
            danger_soft_bg: rgba(0xef44441f).into(),
            danger_soft_border: rgba(0xef444440).into(),
            spark_good: rgba(0x059669ff).into(),
            spark_warn: rgba(0xd97706ff).into(),
            spark_danger: rgba(0xdc2626ff).into(),
            tone_good: rgba(0x22c55eff).into(),
            tone_warn: rgba(0xf59e0bff).into(),
            tone_danger: rgba(0xef4444ff).into(),
            tone_stale: rgba(0xca8a04ff).into(),
            tone_empty: rgba(0x64748bff).into(),
            chart_grid: rgba(0x0f172a17).into(),
            chart_axis: rgba(0x475569ff).into(),
            chart_tooltip_bg: rgba(0xffffffff).into(),
            chart_tooltip_border: rgba(0x0f172a1f).into(),
            chart_bar_agy: rgba(0x6366f1ff).into(),
            chart_bar_cdx: rgba(0x10b981ff).into(),
            chart_line_tokens: rgba(0x0284c7ff).into(),
            chart_dot_tps: rgba(0x4f46e5ff).into(),
            heatmap_empty: rgba(0x0f172a0f).into(),
            heatmap_low: rgba(0x4f46e547).into(),
            heatmap_mid: rgba(0x4f46e59e).into(),
            heatmap_high: rgba(0x4338caff).into(),
        }
    }

    pub fn pill_dot_color(&self, tone: PillHealthTone) -> Hsla {
        match tone {
            PillHealthTone::Good => self.tone_good,
            PillHealthTone::Warning => self.tone_warn,
            PillHealthTone::Danger => self.tone_danger,
            PillHealthTone::Stale => self.tone_stale,
            PillHealthTone::Empty => self.tone_empty,
        }
    }

    pub fn pill_text_color(&self, tone: PillHealthTone) -> Hsla {
        match tone {
            PillHealthTone::Good => self.text_good,
            PillHealthTone::Warning | PillHealthTone::Stale => self.text_warn,
            PillHealthTone::Danger => self.text_danger,
            PillHealthTone::Empty => self.text_muted,
        }
    }

    pub fn freshness_color(&self, state: FreshnessState) -> Hsla {
        match state {
            FreshnessState::Live => self.text_good,
            FreshnessState::Stale | FreshnessState::Expired => self.text_warn,
            FreshnessState::OfflineEstimated => self.text_info,
            FreshnessState::Empty => self.text_secondary,
        }
    }

    pub fn quota_text_color(&self, card: &QuotaCardView, effective: FreshnessState) -> Hsla {
        if matches!(effective, FreshnessState::Expired | FreshnessState::Stale) {
            return self.text_warn;
        }
        let Some(rem) = card.remaining_percent else {
            return self.text_secondary;
        };
        if rem <= 15.0 || card.forecast.status == ForecastStatus::Exhausted {
            self.text_danger
        } else if rem <= 40.0 {
            self.text_warn
        } else {
            self.text_good
        }
    }

    pub fn quota_bar_fill(&self, card: &QuotaCardView, effective: FreshnessState) -> Background {
        if matches!(effective, FreshnessState::Expired | FreshnessState::Stale) {
            return linear_gradient(
                90.0,
                linear_color_stop(rgba(0xf59e0bbf), 0.0),
                linear_color_stop(rgba(0xfbbf24bf), 1.0),
            );
        }
        let Some(rem) = card.remaining_percent else {
            return hsla(0.6, 0.14, 0.62, 1.0).into();
        };
        if rem <= 15.0 || card.forecast.status == ForecastStatus::Exhausted {
            linear_gradient(
                90.0,
                linear_color_stop(rgba(0xdc2626ff), 0.0),
                linear_color_stop(rgba(0xef4444ff), 1.0),
            )
        } else if rem <= 40.0 {
            linear_gradient(
                90.0,
                linear_color_stop(rgba(0xf59e0bff), 0.0),
                linear_color_stop(rgba(0xfbbf24ff), 1.0),
            )
        } else {
            linear_gradient(
                90.0,
                linear_color_stop(rgba(0x10b981ff), 0.0),
                linear_color_stop(rgba(0x14b8a6ff), 1.0),
            )
        }
    }

    pub fn forecast_text_color(&self, card: &QuotaCardView, now_ms: i64) -> Hsla {
        match card.forecast.status {
            ForecastStatus::Exhausted => self.text_danger,
            ForecastStatus::Estimated => {
                let rem = card.remaining_percent;
                let ms_left = card
                    .forecast
                    .estimated_exhausted_at_ms
                    .map(|at| at - now_ms);
                if rem.is_some_and(|v| v <= 20.0) || ms_left.is_some_and(|ms| ms <= 3_600_000) {
                    self.text_danger
                } else {
                    self.text_warn
                }
            }
            _ => self.text_secondary,
        }
    }

    pub fn throttle_colors(
        &self,
        status: ThrottleStatus,
        stale_sample: bool,
    ) -> (Hsla, Hsla, Hsla) {
        if stale_sample {
            return (self.warn_soft_bg, self.warn_soft_border, self.text_warn);
        }
        match status {
            ThrottleStatus::Throttled => (
                self.danger_soft_bg,
                self.danger_soft_border,
                self.text_danger,
            ),
            ThrottleStatus::Slow => (self.warn_soft_bg, self.warn_soft_border, self.text_warn),
            ThrottleStatus::Normal => (self.good_soft_bg, self.good_soft_border, self.text_good),
            ThrottleStatus::NoData => (
                rgba(0x00000000).into(),
                self.border_subtle,
                self.text_secondary,
            ),
        }
    }

    pub fn anti_nerf_colors(&self, status: AntiNerfStatus) -> (Hsla, Hsla, Hsla) {
        match status {
            AntiNerfStatus::Tightening => (
                self.danger_soft_bg,
                self.danger_soft_border,
                self.text_danger,
            ),
            AntiNerfStatus::Generous => (self.good_soft_bg, self.good_soft_border, self.text_good),
            AntiNerfStatus::Normal | AntiNerfStatus::Insufficient => (
                rgba(0x00000000).into(),
                rgba(0x00000000).into(),
                self.text_secondary,
            ),
        }
    }

    pub fn spark_color(&self, status: ThrottleStatus) -> Hsla {
        match status {
            ThrottleStatus::Throttled => self.spark_danger,
            ThrottleStatus::Slow => self.spark_warn,
            ThrottleStatus::Normal | ThrottleStatus::NoData => self.spark_good,
        }
    }
}

pub fn ui_font_family() -> &'static str {
    if cfg!(target_os = "macos") {
        "PingFang SC"
    } else {
        "Microsoft YaHei UI"
    }
}

pub fn mono_font_family() -> &'static str {
    if cfg!(target_os = "macos") {
        "Menlo"
    } else {
        "Cascadia Mono"
    }
}
