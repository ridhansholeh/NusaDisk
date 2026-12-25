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
