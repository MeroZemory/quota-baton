//! The app window: dashboard and settings on one page. The tray starts it on
//! demand and nothing of it stays after it closes. The page is bundled in this
//! executable and speaks to [`qb_tray::app::Host`] through this process alone:
//! no port is opened, no page can be loaded from elsewhere, and no command
//! bridge exists.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod shell;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    shell::main()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("quota-baton-app requires Windows");
}
