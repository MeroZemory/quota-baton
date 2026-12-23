//! Read Windows themes at startup or on the worker, never in window callbacks.
use windows::{
    Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
    core::w,
};

#[cfg(all(debug_assertions, feature = "testkit"))]
static TEST_THEME: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(all(debug_assertions, feature = "testkit"))]
pub fn set_test_dark(dark: bool) {
    TEST_THEME.store(
        if dark { 2 } else { 1 },
        std::sync::atomic::Ordering::Release,
    );
}

fn dark_value(value: Option<u32>) -> bool {
    value == Some(0)
}

pub fn system_dark() -> bool {
    windows_dark(false)
}

/// The notification area follows the Windows shell even when the user forces
/// the app to light or dark. Older systems may only publish the app value.
pub fn taskbar_dark() -> bool {
    windows_dark(true)
}

fn windows_dark(shell: bool) -> bool {
    #[cfg(all(debug_assertions, feature = "testkit"))]
    match TEST_THEME.load(std::sync::atomic::Ordering::Acquire) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    #[cfg(all(debug_assertions, feature = "testkit"))]
    if let Ok(value) = std::env::var("QB_TRAY_TEST_THEME") {
        match value.as_str() {
            "dark" => return true,
            "light" => return false,
            _ => {}
        }
    }
    let system = shell
        .then(|| read_light(w!("SystemUsesLightTheme")))
        .flatten();
    dark_value(system.or_else(|| read_light(w!("AppsUseLightTheme"))))
}

fn read_light(name: windows::core::PCWSTR) -> Option<u32> {
    let mut value = 1u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    (result.is_ok() && size == 4 && value <= 1).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn app_theme_uses_dark_only_for_explicit_zero() {
        assert!(dark_value(Some(0)));
        for value in [None, Some(1), Some(2)] {
            assert!(!dark_value(value));
        }
    }
}

/// Worker-only file read of the whole `[tray]` table (theme and limit
/// layout together); UI callbacks consume only the cached result.
pub fn configured_tray() -> qb_core::config::TrayConfig {
    qb_core::home()
        .ok()
        .and_then(|home| qb_core::config::Config::load(&home).ok())
        .map(|config| config.tray)
        .unwrap_or_default()
}
pub fn resolve(mode: qb_core::config::TrayTheme) -> bool {
    match mode {
        qb_core::config::TrayTheme::Light => false,
        qb_core::config::TrayTheme::Dark => true,
        qb_core::config::TrayTheme::System => system_dark(),
    }
}
pub const COMMENTED_DEFAULTS: &str = "# quota-baton configuration; uncomment values to override defaults.\n# [tray]\n# theme = \"light\" # light | dark | system\n# burst_new_sessions = 30\n# limit_layout = \"stacked\" # stacked | side\n# limit_text = \"inline\" # inline | above\n# private_names = false # true hides account names\n";

#[cfg(test)]
mod configured_theme_tests {
    #[test]
    fn explicit_light_and_dark_do_not_read_system_policy() {
        assert!(!super::resolve(qb_core::config::TrayTheme::Light));
        assert!(super::resolve(qb_core::config::TrayTheme::Dark));
        assert!(
            super::COMMENTED_DEFAULTS
                .lines()
                .all(|line| line.is_empty() || line.starts_with('#'))
        );
        assert!(super::COMMENTED_DEFAULTS.contains("theme = \"light\""));
    }
}
