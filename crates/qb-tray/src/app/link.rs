//! How the tray and the app window find and call each other. Both carry a mark
//! of the data home they belong to, so a second installation or a test on its
//! own home never reaches the wrong one. What travels is a [`Route`] one way and
//! fixed message codes the other way: no path, no command, no text of a user.
use super::{Route, TrayRequest};
use sha2::{Digest, Sha256};
use std::{
    ffi::c_void,
    io,
    path::Path,
    process::{Child, Command},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, HWND, LPARAM, WPARAM},
        System::DataExchange::COPYDATASTRUCT,
        UI::WindowsAndMessaging::{
            AllowSetForegroundWindow, FindWindowExW, GetPropW, GetWindowThreadProcessId,
            HWND_MESSAGE, PostMessageW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, SetPropW, WM_APP,
            WM_COPYDATA,
        },
    },
    core::{PCWSTR, w},
};

pub const TRAY_CLASS: PCWSTR = w!("QuotaBatonTrayFlyout");
/// The app process's message-only window.
pub const APP_CLASS: PCWSTR = w!("QuotaBatonAppLink");
/// WPARAM 1: the saved language is English, else Korean.
pub const SETTINGS_CHANGED: u32 = WM_APP + 0x4c4;
/// WPARAM: [`TrayRequest`] code.
pub const TRAY_REQUEST: u32 = WM_APP + 0x4c5;
/// Tells a route from anything else sent as WM_COPYDATA.
pub const ROUTE_DATA: usize = 0x5142_5254;
const HOME: PCWSTR = w!("QuotaBatonHome");
pub const EXE: &str = "quota-baton-app.exe";

/// Never zero, because zero is how a missing window property reads.
pub fn home_mark(home: &Path) -> usize {
    let text = std::path::absolute(home)
        .unwrap_or_else(|_| home.to_owned())
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_lowercase();
    let hash = Sha256::digest(text.as_bytes());
    u64::from_le_bytes(hash[..8].try_into().expect("eight bytes")) as usize | 1
}

/// Says which home a window belongs to. The owner calls this once.
pub fn mark(window: HWND, home: &Path) -> windows::core::Result<()> {
    unsafe { SetPropW(window, HOME, Some(HANDLE(home_mark(home) as *mut c_void))) }
}

fn find(parent: Option<HWND>, class: PCWSTR, home: &Path) -> Option<HWND> {
    let wanted = home_mark(home);
    let mut after = None;
    loop {
        let window = unsafe { FindWindowExW(parent, after, class, None) }.ok()?;
        if unsafe { GetPropW(window, HOME) }.0 as usize == wanted {
            return Some(window);
        }
        after = Some(window);
    }
}
pub fn tray(home: &Path) -> Option<HWND> {
    find(None, TRAY_CLASS, home)
}
pub fn app(home: &Path) -> Option<HWND> {
    find(Some(HWND_MESSAGE), APP_CLASS, home)
}

/// Windows lets only the program the user is working in raise a window. The
/// caller has that right at the moment of a click and passes it on.
pub fn may_come_forward(window: HWND) {
    let mut process = 0;
    unsafe {
        GetWindowThreadProcessId(window, Some(&mut process));
        let _ = AllowSetForegroundWindow(process);
    }
}

impl TrayRequest {
    fn code(self) -> usize {
        match self {
            Self::Takeover => 2,
            Self::OpenConfig => 3,
            Self::OpenLogs => 4,
        }
    }
    pub fn from_code(code: usize) -> Option<Self> {
        [Self::Takeover, Self::OpenConfig, Self::OpenLogs]
            .into_iter()
            .find(|r| r.code() == code)
    }
}

pub fn tell_changed(home: &Path, english: bool) {
    if let Some(tray) = tray(home) {
        let english = WPARAM(usize::from(english));
        let _ = unsafe { PostMessageW(Some(tray), SETTINGS_CHANGED, english, LPARAM(0)) };
    }
}
/// False when no tray of this home is running.
pub fn ask_tray(home: &Path, request: TrayRequest) -> bool {
    tray(home).is_some_and(|tray| {
        may_come_forward(tray);
        unsafe { PostMessageW(Some(tray), TRAY_REQUEST, WPARAM(request.code()), LPARAM(0)) }.is_ok()
    })
}

/// Hands a route to the running app window. False when there is none.
pub fn deliver(home: &Path, route: &Route) -> bool {
    let Some(window) = app(home) else {
        return false;
    };
    may_come_forward(window);
    let text = route.to_string();
    let data = COPYDATASTRUCT {
        dwData: ROUTE_DATA,
        cbData: text.len() as u32,
        lpData: text.as_ptr() as *mut c_void,
    };
    let mut taken = 0;
    let sent = unsafe {
        SendMessageTimeoutW(
            window,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&data as *const _ as isize),
            SMTO_ABORTIFHUNG,
            5000,
            Some(&mut taken),
        )
    };
    sent.0 != 0 && taken == 1
}

/// Reads a route out of WM_COPYDATA inside the app window's procedure.
///
/// # Safety
/// `lparam` must be the one Windows passed with that message.
pub unsafe fn received(lparam: LPARAM) -> Option<Route> {
    let data = unsafe { (lparam.0 as *const COPYDATASTRUCT).as_ref() }?;
    if data.dwData != ROUTE_DATA || data.lpData.is_null() || !(2..=512).contains(&data.cbData) {
        return None;
    }
    let bytes =
        unsafe { std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize) };
    Route::parse(std::str::from_utf8(bytes).ok()?)
}

/// Another start is under way: wait for its window, then hand over the route.
pub fn deliver_soon(home: &Path, route: &Route, wait: Duration) -> bool {
    let until = Instant::now() + wait;
    loop {
        if deliver(home, route) {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Opens the app window at `route`: the running one if there is one, else a new
/// process, which is returned. Blocks for a moment; not for a window's thread.
pub fn open(home: &Path, route: &Route) -> io::Result<Option<Child>> {
    if deliver(home, route) {
        return Ok(None);
    }
    let exe = std::env::current_exe()?.with_file_name(EXE);
    Command::new(exe)
        .args(["--route", &route.to_string()])
        .spawn()
        .map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_home_has_one_mark_however_it_is_written() {
        let mark = home_mark(Path::new(r"C:\Users\someone\quota-baton"));
        assert_eq!(home_mark(Path::new(r"c:\users\SOMEONE\quota-baton\")), mark);
        assert_ne!(home_mark(Path::new(r"C:\Users\someone\quota-baton2")), mark);
        assert_ne!(mark, 0);
    }

    #[test]
    fn only_a_whole_route_is_taken_from_a_message() {
        let read = |kind: usize, text: &str, length: u32| {
            let data = COPYDATASTRUCT {
                dwData: kind,
                cbData: length,
                lpData: text.as_ptr() as *mut c_void,
            };
            unsafe { received(LPARAM(&data as *const _ as isize)) }
        };
        let route = Route::account("cl-00000a");
        let text = route.to_string();
        assert_eq!(read(ROUTE_DATA, &text, text.len() as u32), Some(route));
        assert_eq!(read(1, &text, text.len() as u32), None);
        assert_eq!(read(ROUTE_DATA, &text, text.len() as u32 - 1), None);
        assert_eq!(read(ROUTE_DATA, &text, 0), None);
        assert_eq!(unsafe { received(LPARAM(0)) }, None);
    }

    #[test]
    fn requests_survive_as_codes_and_unknown_codes_do_nothing() {
        for request in [
            TrayRequest::Takeover,
            TrayRequest::OpenConfig,
            TrayRequest::OpenLogs,
        ] {
            assert_eq!(TrayRequest::from_code(request.code()), Some(request));
        }
        assert_eq!(TrayRequest::from_code(0), None);
        assert_eq!(TrayRequest::from_code(99), None);
    }
}
