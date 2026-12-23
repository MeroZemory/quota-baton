#[path = "../../../build-support/windows_icon.rs"]
#[allow(dead_code)]
mod windows_icon;

/// Tauri embeds `icons/icon.ico`; it must stay the icon of the other two programs.
#[test]
fn the_app_has_the_shared_icon() {
    let own = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/icons/icon.ico")).unwrap();
    assert!(own == windows_icon::ico(), "icons/icon.ico is out of date");
}
