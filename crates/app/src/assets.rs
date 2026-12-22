//! Sumber aset terpadu untuk NusaDisk: menggabungkan aset SVG brand
//! **Origami Vault** dengan katalog ikon Lucide lengkap dari `gpui-kit`.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString, assets::AllAssets};

/// Path aset brand untuk logo mark tema gelap.
pub const BRAND_MARK_DARK_PATH: &str = "brand/nusadisk-mark-dark.svg";
/// Path aset brand untuk logo mark tema terang.
pub const BRAND_MARK_LIGHT_PATH: &str = "brand/nusadisk-mark-light.svg";
/// Path aset brand untuk app icon lengkap (squircle).
pub const BRAND_ICON_PATH: &str = "brand/nusadisk-icon.svg";

const BRAND_MARK_DARK_SVG: &[u8] = include_bytes!("../../../assets/brand/nusadisk-mark-dark.svg");
const BRAND_MARK_LIGHT_SVG: &[u8] = include_bytes!("../../../assets/brand/nusadisk-mark-light.svg");
const BRAND_ICON_SVG: &[u8] = include_bytes!("../../../assets/brand/nusadisk-icon.svg");

/// `AssetSource` yang menyajikan aset brand NusaDisk lalu mendelegasikan
/// sisanya ke [`AllAssets`].
#[derive(Clone, Copy, Debug, Default)]
pub struct NusaDiskAssets;

impl AssetSource for NusaDiskAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match path {
            BRAND_MARK_DARK_PATH => Ok(Some(Cow::Borrowed(BRAND_MARK_DARK_SVG))),
            BRAND_MARK_LIGHT_PATH => Ok(Some(Cow::Borrowed(BRAND_MARK_LIGHT_SVG))),
            BRAND_ICON_PATH => Ok(Some(Cow::Borrowed(BRAND_ICON_SVG))),
            _ => AllAssets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        if path == "brand" {
            return Ok(vec![
                BRAND_MARK_DARK_PATH.into(),
                BRAND_MARK_LIGHT_PATH.into(),
                BRAND_ICON_PATH.into(),
            ]);
        }
        AllAssets.list(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::assets::IconName;

    #[test]
    fn loads_brand_assets_and_delegates_lucide_icons() {
        let source = NusaDiskAssets;
        assert!(source.load(BRAND_MARK_DARK_PATH).unwrap().is_some());
        assert!(source.load(BRAND_MARK_LIGHT_PATH).unwrap().is_some());
        assert!(source.load(BRAND_ICON_PATH).unwrap().is_some());
        assert!(source.load(&IconName::HardDrive.path()).unwrap().is_some());
        assert_eq!(source.list("brand").unwrap().len(), 3);
    }
}
