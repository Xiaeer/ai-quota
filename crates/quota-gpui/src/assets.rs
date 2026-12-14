use std::borrow::Cow;

use gpui::{AssetSource, ImageSource, Resource, Result, SharedString};

pub const ANTIGRAVITY_LOGO_PATH: &str = "logos/antigravity.png";
pub const CODEX_LOGO_PATH: &str = "logos/codex.png";
pub const APP_ICON_PATH: &str = "logos/app-icon.png";

pub fn embedded_image(path: &'static str) -> ImageSource {
    ImageSource::Resource(Resource::Embedded(SharedString::from(path)))
}

static ANTIGRAVITY_PNG: &[u8] =
    include_bytes!("../../../ui/src/assets/provider-logos/antigravity.png");
static CODEX_PNG: &[u8] = include_bytes!("../../../ui/src/assets/provider-logos/codex.png");
pub static APP_ICON_PNG: &[u8] = include_bytes!("../../quota-desktop/icons/32x32.png");
static PANEL_ICON_PNG: &[u8] = include_bytes!("../../quota-desktop/icons/128x128.png");

pub struct EmbeddedAssets;

impl AssetSource for EmbeddedAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let bytes = match path {
            ANTIGRAVITY_LOGO_PATH => Some(Cow::Borrowed(ANTIGRAVITY_PNG)),
            CODEX_LOGO_PATH => Some(Cow::Borrowed(CODEX_PNG)),
            APP_ICON_PATH => Some(Cow::Borrowed(PANEL_ICON_PNG)),
            _ => None,
        };
        Ok(bytes)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        if path.is_empty() || path == "logos" {
            Ok(vec![
                SharedString::from(ANTIGRAVITY_LOGO_PATH),
                SharedString::from(CODEX_LOGO_PATH),
                SharedString::from(APP_ICON_PATH),
            ])
        } else {
            Ok(Vec::new())
        }
    }
}
