//! Tray quit confirmation against a spawned synthetic core (tray-quit §6.3).
//!
//! The tray runs from its own home whose `admin_port` is a loopback recorder in
//! front of the core, so every scenario can count the shutdown requests the
//! tray really sent. Only the PIDs started here are ever touched.

use super::{IMMEDIATE, Live, SERIAL};
use anyhow::{Context, Result, ensure};
use qb_tray::v2_geometry::{FooterAction, Target};
use std::{
    io::{Read, Write},
    net::{Shutdown, TcpStream},
    process::ExitStatus,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::{
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::IsWindowEnabled,
        WindowsAndMessaging::{
            FindWindowExW, GetDlgItem, GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW,
            GetWindowThreadProcessId, IsWindow, IsWindowVisible, PostMessageW, SendMessageW,
            WM_CHAR, WM_CLOSE, WM_KEYDOWN, WM_LBUTTONUP, WM_PASTE, WM_SYSCOMMAND, WM_SYSKEYDOWN,
        },
    },
};
use windows::core::w;

const SC_CLOSE: usize = 0xF060;
const VK_F4: usize = 0x73;
const VK_RETURN: usize = 0x0D;
const BM_CLICK: u32 = 0x00F5;
const IDCANCEL: i32 = 2;
const FIELD: i32 = 205;
const QUIT: i32 = 207;
const SHUTDOWN: &[u8] = b"POST /admin/v1/lifecycle/shutdown ";

type Streams = Arc<Mutex<Vec<(TcpStream, Arc<Mutex<Vec<u8>>>)>>>;

/// Forwards loopback admin traffic to the core and keeps what the tray sent,
/// one buffer per connection.
pub(super) struct Recorder {
    pub port: u16,
    streams: Streams,
    stop: Arc<AtomicBool>,
    task: Option<thread::JoinHandle<()>>,
}

impl Recorder {
    pub fn start(core_admin: u16) -> Result<Self> {
        let listener = super::listener()?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        // The core checks the Host header, so the recorder rewrites its own
        // port to the core's. Equal lengths keep every byte offset intact.
        ensure!(
            port.to_string().len() == core_admin.to_string().len(),
            "recorder and core ports differ in length"
        );
        let streams: Streams = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (accepted, stopping) = (streams.clone(), stop.clone());
        let task = thread::spawn(move || {
            while !stopping.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((client, _)) => {
                        let _ = client.set_nonblocking(false);
                        let sent = Arc::new(Mutex::new(Vec::new()));
                        if let Ok(clone) = client.try_clone() {
                            accepted.lock().unwrap().push((clone, sent.clone()));
                        }
                        thread::spawn(move || pump(client, port, core_admin, sent));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            // Dropping the listener here closes the port: a later connect is refused.
        });
        Ok(Self {
            port,
            streams,
            stop,
            task: Some(task),
        })
    }

    /// Close the port and every open connection, as if no core were listening.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
        for (stream, _) in self.streams.lock().unwrap().iter() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    /// Bodies of every `POST /admin/v1/lifecycle/shutdown` the tray sent.
    pub fn shutdowns(&self) -> Vec<String> {
        let mut found = Vec::new();
        for (_, sent) in self.streams.lock().unwrap().iter() {
            let bytes = sent.lock().unwrap().clone();
            let mut at = 0;
            while let Some(start) = find(&bytes[at..], SHUTDOWN).map(|i| i + at) {
                let head_end =
                    find(&bytes[start..], b"\r\n\r\n").map_or(bytes.len(), |i| start + i + 4);
                let length = String::from_utf8_lossy(&bytes[start..head_end])
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                let end = (head_end + length).min(bytes.len());
                found.push(String::from_utf8_lossy(&bytes[head_end..end]).into_owned());
                at = start + SHUTDOWN.len();
            }
        }
        found
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop();
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn pump(mut client: TcpStream, own: u16, core_admin: u16, sent: Arc<Mutex<Vec<u8>>>) {
    let (from, to) = (
        format!("127.0.0.1:{own}").into_bytes(),
        format!("127.0.0.1:{core_admin}").into_bytes(),
    );
    let Ok(mut server) = TcpStream::connect(("127.0.0.1", core_admin)) else {
        let _ = client.shutdown(Shutdown::Both);
        return;
    };
    if let (Ok(mut from_core), Ok(mut to_tray)) = (server.try_clone(), client.try_clone()) {
        thread::spawn(move || {
            let _ = std::io::copy(&mut from_core, &mut to_tray);
            let _ = to_tray.shutdown(Shutdown::Write);
        });
    }
    let mut chunk = [0; 8192];
    loop {
        match client.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                let bytes = &mut chunk[..count];
                sent.lock().unwrap().extend_from_slice(bytes);
                let mut at = 0;
                while let Some(i) = find(&bytes[at..], &from) {
                    bytes[at + i..at + i + to.len()].copy_from_slice(&to);
                    at += i + to.len();
                }
                if server.write_all(bytes).is_err() {
                    break;
                }
            }
        }
    }
    let _ = server.shutdown(Shutdown::Write);
}

fn wait_for<T>(limit: Duration, mut probe: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(found) = probe() {
            return Some(found);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

/// Visible native dialogs (`#32770`) owned by the tray process.
fn dialogs(pid: u32) -> Vec<HWND> {
    let mut found = Vec::new();
    let mut after = None;
    while let Ok(hwnd) = unsafe { FindWindowExW(None, after, w!("#32770"), None) } {
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)) };
        if owner == pid && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            found.push(hwnd);
        }
        after = Some(hwnd);
    }
    found
}

fn text(hwnd: HWND) -> String {
    let mut buffer = [0u16; 256];
    let length = unsafe { GetWindowTextW(hwnd, &mut buffer) } as usize;
    String::from_utf16_lossy(&buffer[..length])
}

fn item(dialog: HWND, id: i32) -> Result<HWND> {
    Ok(unsafe { GetDlgItem(Some(dialog), id) }?)
}

fn type_text(field: HWND, value: &str) {
    for unit in value.encode_utf16() {
        unsafe { SendMessageW(field, WM_CHAR, Some(WPARAM(unit as usize)), Some(LPARAM(1))) };
    }
}

fn post(hwnd: HWND, message: u32, wparam: usize, lparam: isize) -> Result<()> {
    unsafe { PostMessageW(Some(hwnd), message, WPARAM(wparam), LPARAM(lparam))? };
    Ok(())
}

impl Live {
    fn tray_pid(&self) -> Result<u32> {
        Ok(self.tray.as_ref().context("tray missing")?.id())
    }

    fn recorded(&self) -> Result<Vec<String>> {
        Ok(self
            .recorder
            .as_ref()
            .context("tray not recorded")?
            .shutdowns())
    }

    /// Post a click on the footer [종료] at its measured Scene position.
    fn click_footer_quit(&mut self) -> Result<()> {
        self.wait(super::STARTUP, "no painted Scene for the list", |t| {
            t.event == "paint" && t.scene.is_some() && t.account_count == 1
        })?;
        let scene = self.measured_scene(None)?;
        let target = Target::Footer(FooterAction::Quit);
        let hit = scene
            .targets
            .iter()
            .rev()
            .find(|h| h.target == target)
            .context("footer [quit] not in the Scene")?;
        let (x, y) = (
            (hit.rect.left + hit.rect.right) / 2.,
            (hit.rect.top + hit.rect.bottom) / 2.,
        );
        ensure!(scene.hit_test(x, y) == Some(&target), "footer hit mismatch");
        let hwnd = self.hwnd()?;
        let scale = unsafe { GetDpiForWindow(hwnd).max(96) } as f32 / 96.;
        let packed = (((y * scale).round() as i32 as u16 as u32) << 16)
            | ((x * scale).round() as i32 as u16 as u32);
        post(hwnd, WM_LBUTTONUP, 0, packed as isize)
    }

    /// Open the confirmation from the footer; returns it and its phrase.
    fn open_confirm(&mut self) -> Result<(HWND, &'static str)> {
        let pid = self.tray_pid()?;
        ensure!(dialogs(pid).is_empty(), "a dialog was already open");
        self.click_footer_quit()?;
        let dialog = wait_for(Duration::from_secs(3), || dialogs(pid).first().copied())
            .context("quit confirmation did not open")?;
        let phrase = match text(dialog).as_str() {
            "quota-baton 종료" => "종료합니다",
            "Quit quota-baton" => "quit",
            other => anyhow::bail!("unexpected confirmation caption {other:?}"),
        };
        ensure!(
            !unsafe { IsWindowVisible(self.hwnd()?) }.as_bool(),
            "the list stayed visible behind the quit confirmation"
        );
        ensure!(
            !unsafe { IsWindowEnabled(item(dialog, QUIT)?) }.as_bool(),
            "[quit] enabled before typing"
        );
        Ok((dialog, phrase))
    }

    fn wait_tray_exit(&mut self, limit: Duration) -> Result<ExitStatus> {
        let tray = self.tray.as_mut().context("tray missing")?;
        let deadline = Instant::now() + limit;
        loop {
            if let Some(status) = tray.try_wait()? {
                return Ok(status);
            }
            ensure!(
                Instant::now() < deadline,
                "the tray did not exit in {limit:?}"
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn core_serving(&mut self) -> Result<()> {
        let core = self.core.as_mut().context("core missing")?;
        ensure!(core.try_wait()?.is_none(), "the core exited");
        let health = self.admin("GET", "/admin/v1/health")?;
        ensure!(health["ok"] == true, "core health {health}");
        Ok(())
    }

    fn shown_again(&mut self) -> Result<()> {
        let before = self.trace()?.context("trace missing")?.sequence;
        self.tray_click(WM_LBUTTONUP)?;
        self.wait(
            IMMEDIATE,
            "an icon click did not show the list again",
            |t| t.sequence > before && t.visible,
        )?;
        Ok(())
    }
}

/// §6.3-1: Alt+F4 and SC_CLOSE hide the list; the tray and the core keep running.
#[test]
#[ignore = "spawned synthetic Windows core/tray; tray-quit live scenario"]
fn quit_live_alt_f4_hides_the_list_and_keeps_the_tray() -> Result<()> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut live = Live::start_recorded("quit-altf4")?;
    for (message, wparam, lparam) in [
        (WM_SYSCOMMAND, SC_CLOSE, 0),
        (WM_SYSKEYDOWN, VK_F4, 1 << 29),
    ] {
        let hwnd = live.hwnd()?;
        ensure!(unsafe { IsWindowVisible(hwnd) }.as_bool(), "list not shown");
        let before = live.trace()?.context("trace missing")?.sequence;
        post(hwnd, message, wparam, lparam)?;
        live.wait(IMMEDIATE, "the close gesture did not hide the list", |t| {
            t.sequence > before && !t.visible
        })?;
        thread::sleep(Duration::from_secs(2));
        live.alive()?;
        ensure!(
            unsafe { IsWindow(Some(hwnd)) }.as_bool(),
            "the list window was destroyed"
        );
        ensure!(
            !unsafe { IsWindowVisible(hwnd) }.as_bool(),
            "the list is visible"
        );
        live.core_serving()?;
        live.shown_again()?;
    }
    ensure!(
        live.recorded()?.is_empty(),
        "a close gesture sent a shutdown"
    );
    Ok(())
}

/// §6.3-2: the installer's bare WM_CLOSE still exits 0; the core keeps running.
#[test]
#[ignore = "spawned synthetic Windows core/tray; tray-quit live scenario"]
fn quit_live_bare_wm_close_still_exits_zero() -> Result<()> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut live = Live::start_recorded("quit-wmclose")?;
    post(live.hwnd()?, WM_CLOSE, 0, 0)?;
    let status = live.wait_tray_exit(Duration::from_secs(5))?;
    ensure!(status.success(), "bare WM_CLOSE exit status {status}");
    live.core_serving()?;
    ensure!(live.recorded()?.is_empty(), "WM_CLOSE sent a shutdown");
    Ok(())
}

/// §6.3-3: paste and Enter never quit; cancel neither.
#[test]
#[ignore = "spawned synthetic Windows core/tray; tray-quit live scenario"]
fn quit_live_quit_needs_the_typed_phrase() -> Result<()> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut live = Live::start_recorded("quit-needs-phrase")?;
    let (dialog, _) = live.open_confirm()?;
    let field = item(dialog, FIELD)?;
    // The clipboard is left as it is: the field refuses any paste.
    unsafe {
        SendMessageW(field, WM_PASTE, None, None);
        SendMessageW(field, WM_CHAR, Some(WPARAM(0x16)), Some(LPARAM(1)));
    }
    ensure!(
        unsafe { GetWindowTextLengthW(field) } == 0,
        "paste inserted text"
    );
    post(field, WM_KEYDOWN, VK_RETURN, 1)?;
    thread::sleep(Duration::from_millis(600));
    ensure!(
        unsafe { IsWindow(Some(dialog)) }.as_bool(),
        "Enter closed the dialog"
    );
    live.alive()?;
    ensure!(
        live.recorded()?.is_empty(),
        "paste or Enter sent a shutdown"
    );
    post(item(dialog, IDCANCEL)?, BM_CLICK, 0, 0)?;
    let pid = live.tray_pid()?;
    wait_for(Duration::from_secs(2), || {
        dialogs(pid).is_empty().then_some(())
    })
    .context("cancel did not close the confirmation")?;
    thread::sleep(Duration::from_millis(500));
    live.alive()?;
    live.core_serving()?;
    ensure!(live.recorded()?.is_empty(), "cancel sent a shutdown");
    Ok(())
}

/// §6.3-4: the typed phrase sends exactly one shutdown with a 30 s drain.
#[test]
#[ignore = "spawned synthetic Windows core/tray; tray-quit live scenario"]
fn quit_live_typed_quit_shuts_down_once() -> Result<()> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut live = Live::start_recorded("quit-typed")?;
    let (dialog, phrase) = live.open_confirm()?;
    type_text(item(dialog, FIELD)?, phrase);
    let quit = item(dialog, QUIT)?;
    ensure!(
        unsafe { IsWindowEnabled(quit) }.as_bool(),
        "[quit] not armed"
    );
    post(quit, BM_CLICK, 0, 0)?;
    let status = live.wait_tray_exit(Duration::from_secs(20))?;
    ensure!(status.success(), "confirmed quit exit status {status}");
    let shutdowns = live.recorded()?;
    ensure!(shutdowns.len() == 1, "shutdown requests: {shutdowns:?}");
    let body: serde_json::Value = serde_json::from_str(shutdowns[0].trim())
        .with_context(|| format!("shutdown body {:?}", shutdowns[0]))?;
    ensure!(body["drain_timeout_secs"] == 30, "shutdown body {body}");
    Ok(())
}

/// §6.3-5: with no core listening, a confirmed quit closes the tray without a
/// message box.
#[test]
#[ignore = "spawned synthetic Windows core/tray; tray-quit live scenario"]
fn quit_live_quit_with_no_core_closes_the_tray() -> Result<()> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut live = Live::start_recorded("quit-no-core")?;
    let (dialog, phrase) = live.open_confirm()?;
    if let Some(mut core) = live.core.take() {
        core.kill()?;
        core.wait()?;
    }
    live.recorder.as_mut().context("recorder")?.stop();
    type_text(item(dialog, FIELD)?, phrase);
    post(item(dialog, QUIT)?, BM_CLICK, 0, 0)?;
    let pid = live.tray_pid()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = live.tray.as_mut().context("tray")?.try_wait()? {
            break status;
        }
        let open = dialogs(pid);
        ensure!(
            open.iter().all(|&h| h == dialog),
            "a message box opened: {:?}",
            open.iter().map(|&h| text(h)).collect::<Vec<_>>()
        );
        ensure!(
            Instant::now() < deadline,
            "the tray did not exit with no core"
        );
        thread::sleep(Duration::from_millis(25));
    };
    ensure!(status.success(), "no-core quit exit status {status}");
    Ok(())
}

/// §6.3-6: a second request focuses the open window instead of opening another.
#[test]
#[ignore = "spawned synthetic Windows core/tray; tray-quit live scenario"]
fn quit_live_second_request_focuses_the_open_window() -> Result<()> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut live = Live::start_recorded("quit-second")?;
    let (dialog, _) = live.open_confirm()?;
    let pid = live.tray_pid()?;
    live.tray_click(WM_LBUTTONUP)?;
    thread::sleep(Duration::from_millis(400));
    live.click_footer_quit()?;
    thread::sleep(Duration::from_millis(400));
    ensure!(dialogs(pid) == vec![dialog], "dialogs {:?}", dialogs(pid));
    ensure!(
        !unsafe { IsWindowVisible(live.hwnd()?) }.as_bool(),
        "an icon click showed the list over the confirmation"
    );
    let foreground = unsafe { GetForegroundWindow() };
    ensure!(
        foreground == dialog,
        "foreground {:?} is not the confirmation {:?}",
        foreground,
        dialog
    );
    post(item(dialog, IDCANCEL)?, BM_CLICK, 0, 0)?;
    wait_for(Duration::from_secs(2), || {
        dialogs(pid).is_empty().then_some(())
    })
    .context("cancel did not close the confirmation")?;
    live.alive()?;
    ensure!(
        live.recorded()?.is_empty(),
        "a second request sent a shutdown"
    );
    Ok(())
}

/// §6.3-7: the installer's WM_CLOSE wins over an open confirmation.
#[test]
#[ignore = "spawned synthetic Windows core/tray; tray-quit live scenario"]
fn quit_live_installer_close_wins_over_an_open_confirm() -> Result<()> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut live = Live::start_recorded("quit-installer")?;
    live.open_confirm()?;
    post(live.hwnd()?, WM_CLOSE, 0, 0)?;
    let status = live.wait_tray_exit(Duration::from_secs(5))?;
    ensure!(
        status.success(),
        "WM_CLOSE over the confirmation exit status {status}"
    );
    live.core_serving()?;
    ensure!(live.recorded()?.is_empty(), "WM_CLOSE sent a shutdown");
    Ok(())
}

/// Review S1: holding Enter after the phrase never quits. The first key-down
/// moves focus to [quit]; the auto-repeats that follow are not a press.
#[test]
#[ignore = "spawned synthetic Windows core/tray; tray-quit live scenario"]
fn quit_live_held_enter_does_not_quit() -> Result<()> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut live = Live::start_recorded("quit-held-enter")?;
    let (dialog, phrase) = live.open_confirm()?;
    let field = item(dialog, FIELD)?;
    let quit = item(dialog, QUIT)?;
    type_text(field, phrase);
    post(field, WM_KEYDOWN, VK_RETURN, 1)?;
    thread::sleep(Duration::from_millis(300));
    for _ in 0..5 {
        post(quit, WM_KEYDOWN, VK_RETURN, (1 << 30) | 1)?;
        thread::sleep(Duration::from_millis(40));
    }
    thread::sleep(Duration::from_millis(600));
    ensure!(
        unsafe { IsWindow(Some(dialog)) }.as_bool(),
        "a held Enter closed the dialog"
    );
    live.alive()?;
    ensure!(live.recorded()?.is_empty(), "a held Enter sent a shutdown");
    post(item(dialog, IDCANCEL)?, BM_CLICK, 0, 0)?;
    let pid = live.tray_pid()?;
    wait_for(Duration::from_secs(2), || {
        dialogs(pid).is_empty().then_some(())
    })
    .context("cancel did not close the confirmation")?;
    live.alive()?;
    Ok(())
}
