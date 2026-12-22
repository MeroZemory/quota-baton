#[path = "windows_tray/dpi.rs"]
mod dpi;
#[path = "windows_tray/quit_confirm.rs"]
mod quit_confirm;
#[path = "windows_tray/reset_automation.rs"]
mod reset_automation;
#[path = "windows_tray/reset_confirm.rs"]
mod reset_confirm;

#[cfg(feature = "testkit")]
#[path = "flyout_perf.rs"]
mod flyout_perf;

use crate::{
    notices::{self, Controller},
    tray_icon::{pixels::Badge, win_icon::NotifyIcon},
    viewport::{Viewport, pixel_ceil},
};
use anyhow::Result;
use geometry::{FooterAction, MenuAction, Overlay, Target as HitTarget};
use qb_proto::admin_login::LoginState;
use qb_tray::client::login::{LoginFailure, LoginMethod};
use qb_tray::i18n;
use qb_tray::v2_session::login_flow::{
    Action as LoginAction, CloseState as LoginCloseState, Flow as CodexLoginFlow, PendingCancel,
    Phase as LoginPhase, PointerPress as LoginPointerPress,
};
use qb_tray::{
    v2, v2_geometry as geometry,
    v2_render::{LoginStatus, RenderOptions, Renderer},
    v2_session::{ActionFailure, ReturnTo, Session, Ticket},
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
#[path = "accessibility.rs"]
mod accessibility;
use std::{
    cell::RefCell,
    ffi::c_void,
    mem::size_of,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::Command,
    rc::Rc,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Instant, SystemTime},
};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Direct2D::{
                Common::D2D_SIZE_U, D2D1_FACTORY_TYPE_SINGLE_THREADED,
                D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_IMMEDIATELY,
                D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1CreateFactory,
                ID2D1Factory, ID2D1HwndRenderTarget,
            },
            Dwm::{
                DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
                DWMWCP_ROUND, DwmSetWindowAttribute,
            },
            Gdi::{
                BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MONITOR_DEFAULTTONEAREST,
                MONITORINFO, MonitorFromRect, MonitorFromWindow, PAINTSTRUCT,
            },
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::CREATE_NO_WINDOW},
        UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            Shell::{
                NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIIF_WARNING,
                NIM_ADD, NIM_DELETE, NIM_MODIFY, NIN_BALLOONHIDE, NIN_BALLOONTIMEOUT,
                NIN_BALLOONUSERCLICK, NOTIFYICONDATAW, NOTIFYICONIDENTIFIER,
                Shell_NotifyIconGetRect, Shell_NotifyIconW,
            },
            WindowsAndMessaging::{
                CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW,
                DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos, GetMessageW,
                GetWindowRect, HICON, HMENU, IDC_ARROW, IDC_HAND, IsWindow, IsWindowVisible,
                LoadCursorW, MSG, PostMessageW, PostQuitMessage, RegisterClassW, SW_HIDE, SW_SHOW,
                SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOZORDER, SetCursor, SetForegroundWindow,
                SetTimer, SetWindowPos, ShowWindow, TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY,
                WM_DPICHANGED, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
                WM_PAINT, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_SHOWWINDOW, WM_SIZE, WM_TIMER,
                WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
            },
        },
    },
    core::{PCWSTR, w},
};
use windows_numerics::Matrix3x2;

const TRAY_MESSAGE: u32 = WM_APP + 1;
const ACTION_DONE: u32 = WM_APP + 2;
const STATE_CHANGED: u32 = WM_APP + 3;
// Narrow confirmed-restart hook; main owns final notification integration.
const CORE_RESTART_CONFIRMED: u32 = WM_APP + 4;
// WPARAM: validated positive u32 observed session count; LPARAM: zero.
// Main owns final debounced notification integration.
const CORE_BURST_OBSERVED: u32 = WM_APP + 5;
const SHUTDOWN_FAILED: u32 = WM_APP + 7;
const LOGIN_ANIMATION_TIMER: usize = 5;
const WM_MOUSELEAVE_MESSAGE: u32 = 0x02A3;
const WINDOW_CLASS: PCWSTR = w!("QuotaBatonTrayFlyout");
static PAID_KEYS: Mutex<Vec<qb_core::paid::PaidKeyView>> = Mutex::new(Vec::new());
static MODEL: OnceLock<Mutex<(Vec<qb_tray::Row>, String, bool)>> = OnceLock::new();
static VIEW_STATE: OnceLock<Mutex<view_ownership::ViewOwnership>> = OnceLock::new();
#[path = "dashboard_io.rs"]
mod dashboard_io;
#[path = "dashboard_window.rs"]
mod dashboard_window;
#[path = "tray_worker.rs"]
mod tray_worker;
#[path = "view_ownership.rs"]
mod view_ownership;
#[path = "windows_takeover.rs"]
mod windows_takeover;
const DASHBOARD_HANDOFF: u32 = WM_APP + 0x4c2;
const PAID_STOP_FAILED: u32 = WM_APP + 0x4c7;
const SETTINGS_CHANGED: u32 = WM_APP + 0x4c4;
const SETTINGS_RESET: u32 = WM_APP + 0x4c5;
const SETTINGS_FAILED: u32 = WM_APP + 0x4c6;
const LOGIN_CLOSE_DRAIN: u32 = WM_APP + 0x4c3;
static DOUBLE_CLICK_RELEASE: Mutex<Option<Instant>> = Mutex::new(None);
#[link(name = "user32")]
unsafe extern "system" {
    fn GetDoubleClickTime() -> u32;
}
static WORKER: OnceLock<tray_worker::Worker> = OnceLock::new();
static CODEX_LOGIN_FLOW: OnceLock<Mutex<CodexLoginFlow>> = OnceLock::new();
fn codex_login_flow() -> &'static Mutex<CodexLoginFlow> {
    CODEX_LOGIN_FLOW.get_or_init(|| Mutex::new(CodexLoginFlow::default()))
}
static LOGIN_GENERATION: Mutex<u64> = Mutex::new(0);
// The worker spawn gate must also check this while a shutdown is in flight.
static SHUTDOWN_PENDING: AtomicBool = AtomicBool::new(false);
static SUPERVISE_ENABLED: AtomicBool = AtomicBool::new(true);
static FIXTURE_MODE: AtomicBool = AtomicBool::new(false);
static LOGIN_ID: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static LOGIN_URL: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static NOTICES: OnceLock<Mutex<Controller>> = OnceLock::new();
static STARTED: OnceLock<Instant> = OnceLock::new();
static DARK: AtomicBool = AtomicBool::new(false);
// `[tray] limit_text`; starts at the default until the first config read.
static LIMITS_INLINE: AtomicBool = AtomicBool::new(true);
static THEME_SYSTEM: AtomicBool = AtomicBool::new(false);
static REVISION: AtomicUsize = AtomicUsize::new(1);
static FRAME_EPOCH: AtomicUsize = AtomicUsize::new(1);
static SESSION: OnceLock<Mutex<Session>> = OnceLock::new();
static LOGIN_DEADLINE: Mutex<Option<Instant>> = Mutex::new(None);
static LAST_SUCCESS: Mutex<Option<SystemTime>> = Mutex::new(None);
fn session() -> &'static Mutex<Session> {
    SESSION.get_or_init(|| Mutex::new(Session::default()))
}
fn invalidate_model() {
    REVISION.fetch_add(1, Ordering::AcqRel);
}

#[derive(Clone)]
struct PaintedFrame {
    #[cfg(all(debug_assertions, feature = "testkit"))]
    tooltip_rect: Option<qb_tray::Rect>,
    view: v2::View,
    scene: geometry::Scene,
    state: Option<String>,
    owner: usize,
    revision: usize,
    epoch: usize,
    login_generation: u64,
    pending_cancel: Option<PendingCancel>,
    pixels: (u32, u32),
    dpi: u32,
    offset: f32,
    actions: Vec<HitTarget>,
    elements: Vec<(i32, HitTarget)>,
}
#[derive(Default)]
struct Interaction {
    focus: Option<HitTarget>,
    hover: Option<HitTarget>,
    pointer_mode: bool,
    focus_visible: bool,
    pressed: Option<HitTarget>,
    login_press: Option<LoginPointerPress>,
    login_pointer_held: bool,
    tooltip: Option<(String, qb_tray::Rect)>,
    since: Option<Instant>,
    popup_offset: f32,
    reveal: Option<String>,
    reveal_disclosure: Option<String>,
    ids: BTreeMap<String, i32>,
    next_id: i32,
}
thread_local! {
    #[cfg(all(debug_assertions, feature = "testkit"))]
    static FRAME_TIMINGS: RefCell<BTreeMap<&'static str, u128>> = const { RefCell::new(BTreeMap::new()) };
    static LOGIN_ANIMATION_ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static RENDER_TARGET: RefCell<Option<ID2D1HwndRenderTarget>> = const { RefCell::new(None) };
    static VISIBLE_RENDERER: RefCell<Option<(bool, Rc<Renderer>)>> = const { RefCell::new(None) };
    static VIEWPORT: RefCell<Viewport> = const { RefCell::new(Viewport { offset: 0.0, content: 0.0, extent: 0.0 }) };
    static PAINTED: RefCell<Option<PaintedFrame>> = const { RefCell::new(None) };
    static INPUT: RefCell<Interaction> = RefCell::new(Interaction::default());
    static UIA: RefCell<Option<accessibility::RootProvider>> = const { RefCell::new(None) };
    static SHELL_TOOLTIP: RefCell<String> = const { RefCell::new(String::new()) };
    static SHELL_ICON: RefCell<Option<(u32, bool, Badge, NotifyIcon)>> = const { RefCell::new(None) };
}

fn notices() -> &'static Mutex<Controller> {
    NOTICES.get_or_init(|| Mutex::new(Controller::default()))
}
fn elapsed() -> std::time::Duration {
    STARTED.get_or_init(Instant::now).elapsed()
}

fn publish_read(read: super::client::TrayRead) -> Result<()> {
    let now = SystemTime::now();
    let rows = super::client::layout_rows(&read, now)?;
    let presentation = read.snapshot.presentation()?;
    let core_ok = matches!(&read.health, super::client::CoreHealth::Healthy(_));
    let attention = qb_tray::badge(&rows, core_ok) != qb_tray::Badge::Normal;
    let memory = {
        let mut notices = notices().lock().unwrap_or_else(|e| e.into_inner());
        notices.snapshot(
            &presentation,
            core_ok,
            attention,
            rows.len(),
            now,
            elapsed(),
        );
        notices.exhausted_memory_to_save()
    };
    // Callers are worker tasks, never the UI thread. Memory counts as saved only
    // after a successful write, so a failed write is retried on the next read.
    // Until then a tray restart may announce the unchanged state once more.
    if let Some(memory) = memory
        && let Ok(home) = qb_core::home()
    {
        static SAVE_FAILED: std::sync::atomic::AtomicBool =
            std::sync::atomic::AtomicBool::new(false);
        if crate::tray_preferences::save_notice_memory(&home, memory.clone()).is_ok() {
            SAVE_FAILED.store(false, std::sync::atomic::Ordering::Relaxed);
            notices()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .exhausted_memory_saved(memory);
        } else if !SAVE_FAILED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::warn!("Could not save tray notice memory; retrying on later reads");
        }
    }
    *model().lock().unwrap_or_else(|e| e.into_inner()) = (rows, read.snapshot.0.version, core_ok);
    *LAST_SUCCESS.lock().unwrap_or_else(|e| e.into_inner()) = Some(now);
    invalidate_model();
    Ok(())
}

fn login_id() -> &'static Mutex<Option<String>> {
    LOGIN_ID.get_or_init(|| Mutex::new(None))
}

fn login_url() -> &'static Mutex<Option<String>> {
    LOGIN_URL.get_or_init(|| Mutex::new(None))
}

fn point_from_lparam(value: LPARAM) -> (f32, f32) {
    let raw = value.0 as u32;
    ((raw as i16) as f32, (((raw >> 16) as u16) as i16) as f32)
}

fn painted_frame(hwnd: HWND) -> Option<PaintedFrame> {
    let frame = PAINTED.with(|slot| slot.borrow().clone())?;
    let view = view_state().lock().unwrap_or_else(|e| e.into_inner());
    if view.owner() != frame.owner || view.as_ref() != frame.state.as_ref() {
        return None;
    }
    drop(view);
    let mut client = RECT::default();
    unsafe {
        GetClientRect(hwnd, &mut client).ok()?;
    }
    let size = client_pixel_size(client);
    let offset = VIEWPORT.with(|v| v.borrow().offset);
    if frame.revision != REVISION.load(Ordering::Acquire)
        || frame.pixels != (size.width, size.height)
        || frame.dpi != dpi::effective(hwnd)
        || (frame.offset - offset).abs() > 0.01
    {
        return None;
    }
    Some(frame)
}

fn hit_target(hwnd: HWND, x: f32, y: f32) -> Option<HitTarget> {
    let frame = painted_frame(hwnd)?;
    if x < 0.0 || y < 0.0 || x >= frame.pixels.0 as f32 || y >= frame.pixels.1 as f32 {
        return None;
    }
    let scale = frame.dpi as f32 / 96.0;
    let (x, y) = (x / scale, y / scale);
    frame.scene.hit_test(x, y).cloned().or_else(|| {
        frame
            .scene
            .targets
            .iter()
            .rev()
            .find(|h| contains(h.rect, x, y))
            .filter(|h| !h.enabled)
            .map(|_| HitTarget::Blocked)
    })
}

unsafe fn notify_balloon(
    hwnd: HWND,
    title: &str,
    message: &str,
    kind: crate::tray_icon::signals::Kind,
) -> bool {
    let icon = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_INFO,
        dwInfoFlags: match kind {
            crate::tray_icon::signals::Kind::StoreError => NIIF_ERROR,
            crate::tray_icon::signals::Kind::CoreRestart => NIIF_INFO,
            _ => NIIF_WARNING,
        },
        szInfoTitle: notices::shell_text(title),
        szInfo: notices::shell_text(message),
        ..Default::default()
    };
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &icon).as_bool() }
}

fn icon_size(hwnd: HWND) -> u32 {
    let desired = 16.0 * window_scale(hwnd);
    [16u32, 20, 24, 32]
        .into_iter()
        .min_by(|a, b| ((*a as f32 - desired).abs()).total_cmp(&(*b as f32 - desired).abs()))
        .unwrap_or(16)
}

unsafe fn apply_window_theme(hwnd: HWND, dark: bool) {
    let dark_mode = i32::from(dark);
    let border_color: u32 = if dark { 0x003A3A3A } else { 0x00D9D9D9 };
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_mode as *const i32).cast(),
            size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&border_color as *const u32).cast(),
            size_of::<u32>() as u32,
        );
    }
}

fn refresh_shell(hwnd: HWND) {
    let presentation = notices()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .presentation();
    let dark = DARK.load(Ordering::Acquire);
    dashboard_window::set_icon_presentation(dark, presentation.badge);
    let size = icon_size(hwnd);
    let changed = SHELL_ICON.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_none_or(|(s, d, b, _)| (*s, *d, *b) != (size, dark, presentation.badge))
    });
    if !changed && SHELL_TOOLTIP.with(|slot| *slot.borrow() == presentation.tooltip) {
        return;
    }
    let candidate = if changed {
        NotifyIcon::new(size, dark, presentation.badge).ok()
    } else {
        None
    };
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_TIP,
        szTip: notices::shell_text(&presentation.tooltip),
        ..Default::default()
    };
    if let Some(icon) = &candidate {
        data.uFlags |= NIF_ICON;
        data.hIcon = HICON(icon.as_raw());
    }
    if unsafe { Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() } {
        SHELL_TOOLTIP.with(|slot| *slot.borrow_mut() = presentation.tooltip);
        if let Some(icon) = candidate {
            SHELL_ICON
                .with(|slot| *slot.borrow_mut() = Some((size, dark, presentation.badge, icon)));
        }
        unsafe {
            apply_window_theme(hwnd, dark);
        }
    }
}

// Synthetic live acceptance observes only typed shell state, never core payloads.
#[cfg(all(debug_assertions, feature = "testkit"))]
fn scene_stamp(scene: &geometry::Scene) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    for value in [
        scene.rect.bottom,
        scene.offset,
        scene.list.top,
        scene.list.bottom,
    ] {
        value.to_bits().hash(&mut hash);
    }
    for hit in &scene.targets {
        format!("{:?}", hit.target).hash(&mut hash);
        hit.enabled.hash(&mut hash);
        for value in [hit.rect.left, hit.rect.top, hit.rect.right, hit.rect.bottom] {
            value.to_bits().hash(&mut hash);
        }
    }
    hash.finish()
}

#[cfg(all(debug_assertions, feature = "testkit"))]
fn test_shell(hwnd: HWND, event: &str, kind: Option<crate::tray_icon::signals::Kind>) {
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let Some(path) = std::env::var_os("QB_TRAY_TEST_SHELL_LOG").map(PathBuf::from) else {
        return;
    };
    let Some((size, dark, badge)) =
        SHELL_ICON.with(|slot| slot.borrow().as_ref().map(|(s, d, b, _)| (*s, *d, *b)))
    else {
        return;
    };
    let tooltip = SHELL_TOOLTIP.with(|slot| slot.borrow().clone());
    let view = view_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let rows = model().lock().unwrap_or_else(|e| e.into_inner()).0.clone();
    let state = view
        .as_deref()
        .map(|s| s.split(':').next().unwrap_or("list"))
        .unwrap_or("list");
    let (menu_checked,menu_pending,scene_trace)=PAINTED.with(|p|p.borrow().as_ref().map(|f| {
        let checked=f.scene.popup.as_ref().and_then(|p|p.items.iter().find_map(|i|i.checked));
        let pending=!session().lock().unwrap_or_else(|e|e.into_inner()).pending_ids().is_empty();
        (checked,pending,serde_json::json!({"epoch":f.epoch,"owner":f.owner,"revision":f.revision,"stamp":scene_stamp(&f.scene),"height":f.scene.rect.bottom,"offset":f.scene.offset,"targets":f.scene.targets.len(),"rows":f.scene.sections.iter().map(|s|s.rows.len()+s.disabled_rows.len()).sum::<usize>(),"expanded":session().lock().unwrap_or_else(|e|e.into_inner()).expansion,"tooltip_rect":f.tooltip_rect.map(|r|[r.left,r.top,r.right,r.bottom])}))
    }).unwrap_or((None,false,serde_json::Value::Null)));
    let count = rows.len();
    let payload = serde_json::json!({
        "sequence": SEQUENCE.fetch_add(1, Ordering::Relaxed), "event": event,
        "clock_ms": elapsed().as_millis(),
        "timing_ms": FRAME_TIMINGS.with(|t| t.borrow().clone()),
        "badge": match badge { Badge::Normal => "normal", Badge::Attention => "attention", Badge::Error => "error" },
        "tooltip": tooltip, "dark": dark,
        "icon_size": size, "visible": unsafe { IsWindowVisible(hwnd).as_bool() },
        "state": state, "accounts": count, "kind": kind.map(|k| format!("{k:?}")),
        "menu_checked": menu_checked, "menu_pending": menu_pending, "scene":scene_trace,
        "file_launch_hook": true,
        "native_dpi": dpi::proof(hwnd),
        "input": INPUT.with(|i| { let i=i.borrow(); serde_json::json!({"pointer":i.pointer_mode,"hover":format!("{:?}",i.hover),"since_ms":i.since.map(|at|at.elapsed().as_millis())}) }),
    });
    if let Some(worker) = WORKER.get() {
        let _ = worker.submit(async move {
            use std::io::Write;
            let Some(parent) = path.parent().and_then(|p| p.canonicalize().ok()) else {
                return;
            };
            if !parent.components().any(|c| c.as_os_str() == ".sandbox") {
                return;
            }
            let Some(name) = path.file_name() else { return };
            let path = parent.join(name);
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = writeln!(file, "{payload}");
            }
        });
    }
}

fn flush_notices(hwnd: HWND) {
    refresh_shell(hwnd);
    #[cfg(all(debug_assertions, feature = "testkit"))]
    test_shell(hwnd, "shell", None);
    let notice = notices()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .dispatch(elapsed(), || {
            if FIXTURE_MODE.load(Ordering::Relaxed) {
                None
            } else {
                reset_automation::take_notice()
            }
        });
    if let Some(notice) = notice {
        let shown = unsafe { notify_balloon(hwnd, &notice.title, &notice.text, notice.kind) };
        #[cfg(all(debug_assertions, feature = "testkit"))]
        if shown {
            test_shell(hwnd, "balloon", Some(notice.kind));
        }
        let mut notices = notices().lock().unwrap_or_else(|e| e.into_inner());
        if shown {
            notices.shown(&notice, elapsed());
        } else {
            notices.finish();
        }
    }
}

fn refresh_theme(hwnd: HWND, reload: bool) {
    if let Some(worker) = WORKER.get() {
        let handle = hwnd.0 as isize;
        let _ = worker.submit(async move {
            if reload {
                let tray = crate::theme::configured_tray();
                let inline = tray.limit_text == qb_core::config::TrayLimitText::Inline;
                if LIMITS_INLINE.swap(inline, Ordering::AcqRel) != inline {
                    invalidate_model();
                }
                let mode = tray.theme;
                THEME_SYSTEM.store(
                    mode == qb_core::config::TrayTheme::System,
                    Ordering::Release,
                );
                DARK.store(crate::theme::resolve(mode), Ordering::Release);
            } else if THEME_SYSTEM.load(Ordering::Acquire) {
                DARK.store(crate::theme::system_dark(), Ordering::Release);
            }
            if let Some(worker) = WORKER.get() {
                worker.dashboard.theme(DARK.load(Ordering::Acquire));
            }
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(handle as *mut c_void)),
                    STATE_CHANGED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        });
    }
}

fn redraw_now(hwnd: HWND) {
    unsafe {
        if IsWindowVisible(hwnd).as_bool() {
            let _ = InvalidateRect(Some(hwnd), None, true);
            let _ = windows::Win32::Graphics::Gdi::UpdateWindow(hwnd);
        }
    }
}

fn model() -> &'static Mutex<(Vec<qb_tray::Row>, String, bool)> {
    MODEL.get_or_init(|| Mutex::new((Vec::new(), "v0.1.0".to_owned(), false)))
}

fn view_state() -> &'static Mutex<view_ownership::ViewOwnership> {
    VIEW_STATE.get_or_init(|| Mutex::new(view_ownership::ViewOwnership::default()))
}

fn set_view(value: Option<String>) -> usize {
    let mut view = view_state().lock().unwrap_or_else(|e| e.into_inner());
    windows_takeover::invalidate();
    view.set(value)
}
// Error publication and owner validation share the exact UI view mutex.
fn action_done(hwnd: isize, owner: usize, error: Option<String>) {
    let preserve_error = error.is_some();
    let owner = view_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .completion(owner, error);
    unsafe {
        let _ = PostMessageW(
            Some(HWND(hwnd as *mut c_void)),
            ACTION_DONE,
            WPARAM(owner),
            LPARAM(isize::from(preserve_error)),
        );
    }
    // Refresh regardless of stale completion or failed message posting.
    update_status(false, None);
}
fn admission_error() {
    set_view(Some("error:코어 작업 스레드를 사용할 수 없습니다".into()));
}

fn projected() -> v2::View {
    let rows = model().lock().unwrap_or_else(|e| e.into_inner()).0.clone();
    let input = rows
        .first()
        .and_then(|r| r.view_input.as_deref())
        .unwrap_or("{\"accounts\":[]}");
    let input = session()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .reset_credits
        .project_inventory(input);
    let keys = PAID_KEYS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    v2::project_with_paid(&input, SystemTime::now(), &keys)
        .expect("published state was parsed before publication")
}

fn overlay(state: Option<&str>) -> Overlay {
    match state {
        Some("codex-login") => Overlay::CodexLogin(
            codex_login_flow()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .card(elapsed()),
        ),
        Some("settings") => Overlay::Settings,
        Some("add-menu") => Overlay::Add,
        Some("takeover-providers") => Overlay::TakeoverProviders,
        Some(s) if s.starts_with("takeover-result:") => Overlay::TakeoverCard {
            body: s[16..].into(),
            confirming: false,
            ready: false,
            replace: false,
        },
        Some(s) if s.starts_with("takeover-") => windows_takeover::card(s),
        Some(s) if s.starts_with("reset-credits:") => Overlay::ResetCredits {
            id: s[14..].into(),
            body: String::new(),
            ready: false,
        },
        Some(s) if s.starts_with("confirm-credits:") => Overlay::CreditsConfirm(s[16..].into()),
        Some(s) if s.starts_with("confirm-delete:") => Overlay::DeleteConfirm(s[15..].into()),
        Some(s) if s.starts_with("login:") => {
            Overlay::Login(s[6..].split(':').next().unwrap_or("codex").into())
        }
        Some(s) if s.starts_with("menu:") => {
            let rest = s[5..].strip_suffix(":pending").unwrap_or(&s[5..]);
            Overlay::RowMenu(rest.rsplit_once(':').map_or(rest, |(id, _)| id).into())
        }
        _ => Overlay::None,
    }
}
fn presentation(
    view: &mut v2::View,
    state: Option<&str>,
    core_ok: bool,
) -> (
    geometry::Presentation,
    BTreeSet<String>,
    Option<PendingCancel>,
) {
    let mut session = session().lock().unwrap_or_else(|e| e.into_inner());
    if !session.open {
        session.show(view);
    } else {
        session.update(view);
    }
    let (mut active_overlay, pending_cancel, origin, completed_account) =
        if state == Some("codex-login") {
            let flow = codex_login_flow().lock().unwrap_or_else(|e| e.into_inner());
            let (card, pending_cancel) = flow.card_with_pending_cancel(elapsed());
            (
                Overlay::CodexLogin(card),
                pending_cancel,
                flow.origin.clone(),
                flow.completed_account.clone(),
            )
        } else {
            (overlay(state), None, None, None)
        };
    if let Overlay::CodexLogin(card) = &mut active_overlay {
        if let Some(row) = completed_account
            .as_deref()
            .and_then(|id| row_view(view, id))
        {
            card.body = format!(
                "{}\n\n{}",
                i18n::format(
                    "로그인 완료 계정: {0}",
                    &[row.raw.email.as_deref().unwrap_or(&row.name).to_owned()]
                ),
                card.body
            );
        }
        if let Some(row) = origin.as_deref().and_then(|id| row_view(view, id)) {
            card.body = format!(
                "{}\n\n{}",
                i18n::format(
                    "선택한 계정: {0}",
                    &[row.raw.email.as_deref().unwrap_or(&row.name).to_owned()]
                ),
                card.body
            );
        }
    }
    if let Some(id) = state.and_then(|s| s.strip_prefix("reset-credits:")) {
        let consent = &session.reset_credits;
        let mut body = if consent.busy {
            i18n::static_text(if consent.sending {
                "리셋권 사용 중…"
            } else {
                "리셋권 확인 중…"
            })
            .into()
        } else if let Some(preview) = &consent.preview {
            let body = qb_tray::client::reset_credits::preview_body(preview);
            row_view(view, id)
                .and_then(|row| row.plan.as_deref())
                .map_or(body.clone(), |plan| format!("{plan}\n{body}"))
        } else if consent.detail_unavailable {
            row_view(view, id)
                .map(|row| {
                    qb_tray::client::reset_credits::inventory_line(
                        &row.raw.provider,
                        row.raw.reset_credits.as_ref(),
                        chrono::Utc::now(),
                    )
                    .tooltip
                })
                .unwrap_or_default()
        } else if let Some(message) = consent.messages.get(id) {
            let mut text = i18n::static_text(message).to_owned();
            if let Some(detail) = &consent.result_detail {
                text.push('\n');
                text.push_str(detail);
            }
            if consent.success_limits
                && let Some(row) = row_view(view, id)
            {
                let limits: Vec<_> = row
                    .windows
                    .iter()
                    .filter(|w| w.account_scoped)
                    .filter_map(|w| {
                        w.remaining.map(|n| {
                            i18n::format("{0} {1}% 남음", &[w.label.clone(), n.to_string()])
                        })
                    })
                    .collect();
                if !limits.is_empty() {
                    text.push('\n');
                    text.push_str(&limits.join(" · "));
                }
            }
            text
        } else {
            row_view(view, id).map_or_else(String::new, |row| {
                qb_tray::client::reset_credits::inventory_line(
                    &row.raw.provider,
                    row.raw.reset_credits.as_ref(),
                    chrono::Utc::now(),
                )
                .tooltip
            })
        };
        let refusal = if !core_ok {
            Some(i18n::static_text("코어에 연결할 수 없습니다"))
        } else {
            row_view(view, id).and_then(|row| v2::reset_credit_account_refusal(&row.raw))
        };
        if let Some(reason) = refusal {
            body.push('\n');
            body.push_str(reason);
        }
        let ready = row_view(view, id)
            .is_some_and(|row| v2::reset_credit_account_refusal(&row.raw).is_none())
            && consent.preview.as_ref().is_some_and(|p| p.account == id)
            && !consent.busy
            && !consent.unknown.contains_key(id);
        active_overlay = if let Some(inventory) = &consent.choices
            && let Some(i) = &inventory.claude
            && !consent.busy
            && refusal.is_none()
        {
            let recommendation = qb_tray::client::reset_credits::claude_recommendation(
                inventory,
                chrono::Utc::now(),
            );
            Overlay::ResetCreditChoices {
                id: id.into(),
                rows: i
                    .grants
                    .iter()
                    .map(|g| {
                        let mut detail =
                            qb_tray::client::reset_credits::claude_choice_detail(inventory, g);
                        if consent.unknown.contains_key(id) {
                            detail.push('\n');
                            detail.push_str(i18n::static_text(
                                qb_tray::client::reset_credits::UNKNOWN,
                            ));
                        }
                        geometry::ResetCreditChoice {
                            id: g.id.clone(),
                            label: qb_tray::client::reset_credits::claude_label(g),
                            detail,
                            recommended: recommendation.as_deref() == Some(g.id.as_str())
                                && consent.can_select(id, &g.id),
                            enabled: consent.can_select(id, &g.id),
                        }
                    })
                    .collect(),
            }
        } else if consent.preview.is_some() && !consent.terminal && refusal.is_none() {
            Overlay::ResetCredits {
                id: id.into(),
                body,
                ready,
            }
        } else {
            Overlay::ResetCreditStatus {
                id: id.into(),
                body,
                retry: !consent.busy && (!consent.terminal || consent.unknown.contains_key(id)),
            }
        };
    }
    let mut p = geometry::Presentation {
        expanded: session.expansion.clone(),
        pending_ids: session.pending_ids(),
        reset_confirmation_title: session
            .reset_credits
            .preview
            .as_ref()
            .and_then(qb_tray::client::reset_credits::claude_preview_title),
        reset_busy: session.reset_credits.busy,
        reset_blocked: session.reset_credits.unknown.keys().cloned().collect(),
        reset_messages: session
            .reset_credits
            .messages
            .iter()
            .map(|(id, message)| (id.clone(), i18n::static_text(message).into()))
            .collect(),
        core_ok,
        overlay: active_overlay,
        offset: VIEWPORT.with(|v| v.borrow().offset),
        popup_offset: INPUT.with(|i| i.borrow().popup_offset),
        limits_inline: LIMITS_INLINE.load(Ordering::Acquire),
        ..Default::default()
    };
    if let Some(id) = state.and_then(|s| s.strip_prefix("reset-credits:"))
        && (!core_ok
            || row_view(view, id)
                .is_some_and(|row| v2::reset_credit_account_refusal(&row.raw).is_some()))
    {
        p.pending_ids.insert(id.into());
    }
    if session.reset_credits.busy
        && let Some(id) = &session.reset_credits.account
    {
        p.pending_ids.insert(id.clone());
    }
    for slot in &session.slots {
        let section = p.frozen.entry(slot.provider.clone()).or_default();
        if slot.disabled_on_open {
            section.disabled_rows.push(slot.id.clone());
        } else {
            section.rows.push(slot.id.clone());
        }
    }
    let mut errors = BTreeSet::new();
    for section in &mut view.sections {
        for row in section.rows.iter_mut().chain(&mut section.disabled_rows) {
            if let Some(error) = session.error(&row.raw.id, elapsed()) {
                apply_row_error(row, &error);
                errors.insert(row.raw.id.clone());
            }
        }
    }
    (p, errors, pending_cancel)
}
fn apply_row_error(row: &mut v2::AccountRow, error: &str) {
    row.reason = Some(error.into());
    row.accessible_name.push_str(" · ");
    row.accessible_name.push_str(error);
    if row.excluded_reason.is_some() {
        row.action_notice = Some(error.into());
    }
}
#[cfg(test)]
#[test]
fn r19_compact_action_failure_stays_visible_without_changing_the_account_or_row_height() {
    let mut view = v2::project(
        r#"{"accounts":[{"id":"sample-acct","provider":"codex","plan":"plus","source":{"kind":"oauth"},"user_state":"paused","health":{"kind":"ready"}}]}"#,
        SystemTime::UNIX_EPOCH,
    ).unwrap();
    let row = &mut view.sections.last_mut().unwrap().disabled_rows[0];
    let raw_before = format!("{:?}", row.raw);
    let identity_before = row.menu.identity_line.clone();
    let error = "요청을 처리하지 못했습니다";
    apply_row_error(row, error);
    assert_eq!(format!("{:?}", row.raw), raw_before);
    assert_eq!(row.menu.identity_line, identity_before);
    assert!(excluded_tooltip(row).unwrap().contains(error));
    let scene = geometry::Scene::build(
        &view,
        geometry::Presentation {
            expanded: [(v2::EXCLUDED_GROUP_KEY.into(), true)].into(),
            ..Default::default()
        },
        800.,
    );
    let compact = scene.row("sample-acct").unwrap();
    assert_eq!(geometry::h(compact.rect), 44.);
    assert_eq!(compact.compact_reason.as_ref().unwrap().text, error);
    assert!(compact.usage.is_none() && compact.forecast.is_none());
    assert!(
        focus_tooltip(&view, &scene, Some(&HitTarget::Row("sample-acct".into())))
            .unwrap()
            .0
            .contains(error)
    );
}
fn scene_cap(hwnd: HWND) -> f32 {
    unsafe { work_area(hwnd) }.map_or(800., |r| {
        (r.bottom - r.top).max(1) as f32 / window_scale(hwnd) * 0.8
    })
}
fn reveal_bounds(scene: &geometry::Scene, target: &HitTarget) -> Option<qb_tray::Rect> {
    match target {
        HitTarget::Row(id) | HitTarget::Inline { id, .. } => scene.row(id).map(|row| row.rect),
        HitTarget::Disclosure(provider) => {
            scene
                .sections
                .iter()
                .find(|section| &section.provider == provider)?
                .disclosure
        }
        _ => None,
    }
}
fn reveal_offset(scene: &geometry::Scene, rect: qb_tray::Rect) -> f32 {
    let delta = if rect.top < scene.list.top {
        rect.top - scene.list.top
    } else if rect.bottom > scene.list.bottom {
        rect.bottom - scene.list.bottom
    } else {
        0.
    };
    (scene.offset + delta).clamp(0., scene.max_offset)
}
fn repeated_activation(key: u32, flags: isize) -> bool {
    matches!(key, 0x0d | 0x20 | 0x79 | 0x5d) && (flags as usize & (1usize << 30)) != 0
}
fn modal_default_focus(scene: &geometry::Scene) -> Option<HitTarget> {
    if let Some(target) = scene
        .popup
        .as_ref()
        .and_then(|popup| popup.preferred_focus.as_ref())
    {
        return Some(target.clone());
    }
    if scene
        .targets
        .iter()
        .any(|h| h.enabled && h.target == HitTarget::CodexLogin(LoginAction::Cancel))
    {
        return Some(HitTarget::CodexLogin(LoginAction::Cancel));
    }
    if scene.dialog.as_ref().is_some_and(|d| d.reset_title)
        && scene
            .targets
            .iter()
            .any(|h| h.enabled && h.target == HitTarget::CancelDialog)
    {
        return Some(HitTarget::CancelDialog);
    }
    if scene.targets.iter().any(|h| {
        h.enabled
            && matches!(
                h.target,
                HitTarget::ConfirmResetCredit(_)
                    | HitTarget::ConfirmDelete(_)
                    | HitTarget::TakeoverNext
                    | HitTarget::TakeoverCommit
            )
    }) {
        return scene
            .targets
            .iter()
            .find(|h| h.enabled && h.target == HitTarget::CancelDialog)
            .map(|h| h.target.clone());
    }
    scene
        .targets
        .iter()
        .find(|h| h.enabled && !matches!(h.target, HitTarget::Blocked | HitTarget::DismissOverlay))
        .map(|h| h.target.clone())
}
// Previous pixels are consulted only to initialize presentation focus, never to authorize an action.
fn reset_choice_focus_context_changed(
    previous: Option<&geometry::Scene>,
    next: &geometry::Scene,
) -> bool {
    let Some(next) = next
        .popup
        .as_ref()
        .filter(|popup| popup.preferred_focus.is_some())
    else {
        return false;
    };
    let Some(previous) = previous
        .and_then(|scene| scene.popup.as_ref())
        .filter(|popup| popup.preferred_focus.is_some())
    else {
        return true;
    };
    previous.preferred_focus != next.preferred_focus
        || previous
            .items
            .iter()
            .filter(|item| matches!(item.target, HitTarget::SelectResetCredit { .. }))
            .map(|item| (&item.target, item.enabled))
            .ne(next
                .items
                .iter()
                .filter(|item| matches!(item.target, HitTarget::SelectResetCredit { .. }))
                .map(|item| (&item.target, item.enabled)))
}

fn modal_focus_after_scene_change(
    previous: Option<&geometry::Scene>,
    next: &geometry::Scene,
    current: Option<&HitTarget>,
) -> Option<HitTarget> {
    if reset_choice_focus_context_changed(previous, next)
        || ((next.popup.is_some() || next.dialog.is_some())
            && !current.is_some_and(|target| {
                next.targets
                    .iter()
                    .any(|hit| hit.enabled && &hit.target == target)
            }))
    {
        modal_default_focus(next)
    } else {
        current.cloned()
    }
}

fn disclosure_intent(scene: &geometry::Scene, provider: &str) -> Option<bool> {
    scene
        .sections
        .iter()
        .find(|section| section.provider == provider)
        .map(|section| !section.expanded)
}
fn set_disclosure(provider: &str, expanded: bool) {
    session()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_expanded(provider, expanded);
    if provider != v2::EXCLUDED_GROUP_KEY {
        return;
    }
    // Only a user's explicit choice reaches this helper. Revealing an account
    // from the dashboard changes expansion in memory without saving it.
    let accepted = WORKER.get().is_some_and(|worker| {
        worker.submit(async move {
            let result = qb_core::home().and_then(|home| {
                crate::tray_preferences::save(
                    &home,
                    crate::tray_preferences::Preferences {
                        excluded_expanded: expanded,
                    },
                )
                .map_err(Into::into)
            });
            if result.is_err() {
                tracing::warn!(event = "tray_preferences_save_failed");
            }
        })
    });
    if !accepted && !FIXTURE_MODE.load(Ordering::Relaxed) {
        tracing::warn!(event = "tray_preferences_save_unavailable");
    }
}
fn drain_intent(view: &v2::View, id: &str) -> Option<bool> {
    row_view(view, id).map(|row| !row.raw.drain)
}
// The chooser has no clock-derived content. Its periodic redraw still serves
// delayed tooltips, but must not retire otherwise unchanged UIA action tickets.
fn login_timer_invalidates_model(phase: LoginPhase) -> bool {
    phase != LoginPhase::Chooser
}

fn login_animation_needed(visible: bool, state: Option<&str>) -> bool {
    visible && state.is_some_and(|state| state.starts_with("login:"))
}
fn sync_login_animation(hwnd: HWND, visible: bool) {
    let active = login_animation_needed(
        visible,
        view_state()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_deref(),
    );
    LOGIN_ANIMATION_ACTIVE.with(|running| {
        if active == running.get() {
            return;
        }
        if active {
            running.set(unsafe { SetTimer(Some(hwnd), LOGIN_ANIMATION_TIMER, 50, None) } != 0);
        } else {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(hwnd),
                    LOGIN_ANIMATION_TIMER,
                );
            }
            running.set(false);
        }
    });
}
type MeasuredScene = (
    Rc<Renderer>,
    v2::View,
    geometry::Scene,
    BTreeSet<String>,
    Option<PendingCancel>,
);

fn measured_scene(hwnd: HWND) -> Result<MeasuredScene> {
    #[cfg(all(debug_assertions, feature = "testkit"))]
    let started = Instant::now();
    let state = view_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let core_ok = model().lock().unwrap_or_else(|e| e.into_inner()).2;
    #[cfg(feature = "testkit")]
    let perf_project = flyout_perf::start();
    let mut view = projected();
    #[cfg(feature = "testkit")]
    flyout_perf::phase("project_us", perf_project);
    #[cfg(feature = "testkit")]
    let perf_presentation = flyout_perf::start();
    let (mut p, errors, pending_cancel) = presentation(&mut view, state.as_deref(), core_ok);
    #[cfg(feature = "testkit")]
    flyout_perf::phase("presentation_us", perf_presentation);
    #[cfg(feature = "testkit")]
    let perf_renderer = flyout_perf::start();
    let dark = DARK.load(Ordering::Acquire);
    let renderer = VISIBLE_RENDERER.with(|slot| -> Result<Rc<Renderer>> {
        if let Some((theme, renderer)) = slot.borrow().as_ref()
            && *theme == dark
        {
            #[cfg(all(debug_assertions, feature = "testkit"))]
            FRAME_TIMINGS.with(|t| {
                t.borrow_mut().insert("renderer_reused", 1);
            });
            return Ok(renderer.clone());
        }
        let renderer = Rc::new(Renderer::new(dark)?);
        *slot.borrow_mut() = Some((dark, renderer.clone()));
        #[cfg(all(debug_assertions, feature = "testkit"))]
        FRAME_TIMINGS.with(|t| {
            t.borrow_mut().insert("renderer_reused", 0);
        });
        Ok(renderer)
    })?;
    #[cfg(all(debug_assertions, feature = "testkit"))]
    let created = started.elapsed().as_millis();
    #[cfg(feature = "testkit")]
    let perf_measure = {
        flyout_perf::phase("renderer_us", perf_renderer);
        if flyout_perf::enabled() {
            renderer.begin_flyout_phase_stats();
        }
        flyout_perf::start()
    };
    renderer.measure(&view, &mut p)?;
    #[cfg(feature = "testkit")]
    flyout_perf::phase("measure_us", perf_measure);
    #[cfg(all(debug_assertions, feature = "testkit"))]
    FRAME_TIMINGS.with(|t| {
        let mut t = t.borrow_mut();
        t.insert("renderer_create", created);
        t.insert("measure", started.elapsed().as_millis() - created);
    });
    #[cfg(feature = "testkit")]
    let perf_geometry = flyout_perf::start();
    let mut scene = geometry::Scene::build(&view, p.clone(), scene_cap(hwnd));
    if let Some(login_state) = state.as_deref().filter(|s| s.starts_with("login:")) {
        apply_login_buttons(&mut scene, legacy_login_view(login_state).buttons);
    }
    let reveal = INPUT.with(|i| {
        let mut i = i.borrow_mut();
        i.reveal
            .take()
            .map(HitTarget::Row)
            .or_else(|| i.reveal_disclosure.take().map(HitTarget::Disclosure))
    });
    if let Some(target) = reveal
        && let Some(rect) = reveal_bounds(&scene, &target)
    {
        p.offset = reveal_offset(&scene, rect);
        scene = geometry::Scene::build(&view, p, scene_cap(hwnd));
    }
    VIEWPORT.with(|v| {
        let mut v = v.borrow_mut();
        v.content = scene.content_height;
        v.extent = scene.list.bottom - scene.list.top;
        v.offset = scene.offset;
    });
    {
        let pending = session().lock().unwrap_or_else(|e| e.into_inner());
        pending_toggle_labels(&mut scene, &pending);
    }
    #[cfg(feature = "testkit")]
    flyout_perf::phase("geometry_us", perf_geometry);
    Ok((renderer, view, scene, errors, pending_cancel))
}
fn toggle_key(action: &MenuAction) -> Option<&'static str> {
    match action {
        MenuAction::ToggleCredits => Some("credits"),
        MenuAction::ToggleDrain => Some("drain"),
        _ => None,
    }
}
fn pending_toggle_labels(scene: &mut geometry::Scene, pending: &Session) {
    if let Some(popup) = &mut scene.popup {
        for item in &mut popup.items {
            if let HitTarget::Menu {
                id: Some(id),
                action,
            } = &item.target
                && let Some(key) = toggle_key(action)
                && pending.pending_action(id) == Some(key)
            {
                item.text = i18n::text("변경 중…").into_owned();
            }
        }
    }
}
fn window_scale(hwnd: HWND) -> f32 {
    dpi::effective(hwnd) as f32 / 96.0
}
fn client_pixel_size(client: RECT) -> D2D_SIZE_U {
    D2D_SIZE_U {
        width: (client.right - client.left).max(1) as u32,
        height: (client.bottom - client.top).max(1) as u32,
    }
}
fn resize_target(
    target: &ID2D1HwndRenderTarget,
    pixels: D2D_SIZE_U,
) -> windows::core::Result<bool> {
    unsafe {
        let current = target.GetPixelSize();
        if current.width == pixels.width && current.height == pixels.height {
            return Ok(false);
        }
        target.Resize(&pixels)?;
    }
    Ok(true)
}
unsafe fn work_area(hwnd: HWND) -> Option<RECT> {
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        GetMonitorInfoW(monitor, &mut info)
            .as_bool()
            .then_some(info.rcWork)
    }
}
unsafe fn resize_flyout(hwnd: HWND) {
    if !unsafe { IsWindowVisible(hwnd).as_bool() } {
        return;
    }
    let Ok((_, _, scene, _, _)) = measured_scene(hwnd) else {
        return;
    };
    let dpi = dpi::effective(hwnd) as f32;
    let width = pixel_ceil(360., dpi).max(1) as i32;
    let height = pixel_ceil(scene.rect.bottom, dpi).max(1) as i32;
    let mut window = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut window) }.is_ok() {
        let area = unsafe { work_area(hwnd) };
        let x = area.map_or(window.left, |r| {
            window.left.clamp(r.left, (r.right - width).max(r.left))
        });
        let bottom = area.map_or(window.bottom, |r| window.bottom.min(r.bottom));
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                x,
                bottom - height,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

unsafe fn position_flyout(hwnd: HWND) {
    let identifier = NOTIFYICONIDENTIFIER {
        cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    };
    let icon = unsafe { Shell_NotifyIconGetRect(&identifier) }.unwrap_or_else(|_| {
        let mut cursor = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut cursor);
        }
        RECT {
            left: cursor.x,
            top: cursor.y,
            right: cursor.x + 1,
            bottom: cursor.y + 1,
        }
    });
    let monitor = unsafe { MonitorFromRect(&icon, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut info).as_bool() } {
        return;
    }
    let dpi = dpi::effective(hwnd) as f32;
    let width = pixel_ceil(360.0, dpi).max(1) as i32;
    let height = measured_scene(hwnd)
        .map(|(_, _, scene, _, _)| pixel_ceil(scene.rect.bottom, dpi).max(1) as i32)
        .unwrap_or(298)
        .min(
            ((info.rcWork.bottom - info.rcWork.top) as f32 * 0.8)
                .floor()
                .max(1.) as i32,
        );
    let x = (icon.right - width).clamp(
        info.rcWork.left,
        (info.rcWork.right - width).max(info.rcWork.left),
    );
    let y = (icon.top - height).clamp(
        info.rcWork.top,
        (info.rcWork.bottom - height).max(info.rcWork.top),
    );
    unsafe {
        let _ = SetWindowPos(hwnd, None, x, y, width, height, SWP_NOACTIVATE);
    }
}

// UI calls only enqueue; health and state requests run on the dedicated worker.
fn update_status(_supervise: bool, _notification_hwnd: Option<HWND>) {
    if let Some(worker) = WORKER.get() {
        worker.refresh();
    }
}

fn submit_job(job: impl std::future::Future<Output = ()> + Send + 'static) -> bool {
    let accepted = WORKER.get().is_some_and(|worker| worker.submit(job));
    if !accepted {
        admission_error();
    }
    accepted
}

fn paint_window(hwnd: HWND) -> Result<()> {
    #[cfg(feature = "testkit")]
    flyout_perf::begin_frame();
    #[cfg(all(debug_assertions, feature = "testkit"))]
    let started = Instant::now();
    sync_login_animation(hwnd, unsafe { IsWindowVisible(hwnd).as_bool() });
    if !unsafe { IsWindowVisible(hwnd).as_bool() } {
        return Ok(());
    }
    let (_, version, _) = model().lock().unwrap_or_else(|e| e.into_inner()).clone();
    let (state, owner) = {
        let view = view_state().lock().unwrap_or_else(|e| e.into_inner());
        (view.clone(), view.owner())
    };
    let revision = REVISION.load(Ordering::Acquire);
    let (renderer, view, scene, errors, pending_cancel) = measured_scene(hwnd)?;
    #[cfg(feature = "testkit")]
    let perf_target = flyout_perf::start();
    unsafe {
        let mut client = RECT::default();
        GetClientRect(hwnd, &mut client)?;
        let pixels = client_pixel_size(client);
        let dpi = dpi::effective(hwnd);
        #[cfg(all(debug_assertions, feature = "testkit"))]
        let target_started = Instant::now();
        let target = RENDER_TARGET.with(|slot| -> Result<ID2D1HwndRenderTarget> {
            if let Some(target) = slot.borrow().as_ref() {
                let resized = resize_target(target, pixels)?;
                #[cfg(all(debug_assertions, feature = "testkit"))]
                FRAME_TIMINGS.with(|t| {
                    t.borrow_mut().insert("target_reused", u128::from(!resized));
                });
                #[cfg(not(all(debug_assertions, feature = "testkit")))]
                let _ = resized;
                return Ok(target.clone());
            }
            renderer.clear_target_resources();
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let properties = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                dpiX: dpi as f32,
                dpiY: dpi as f32,
                ..Default::default()
            };
            let hwnd_properties = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: pixels,
                // Present without blocking the UI thread on display refresh.
                presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
            };
            let target = factory.CreateHwndRenderTarget(&properties, &hwnd_properties)?;
            #[cfg(all(debug_assertions, feature = "testkit"))]
            FRAME_TIMINGS.with(|t| {
                t.borrow_mut().insert("target_reused", 0);
            });
            *slot.borrow_mut() = Some(target.clone());
            Ok(target)
        })?;
        target.SetDpi(dpi as f32, dpi as f32);
        dpi::record_target(hwnd, &target);
        #[cfg(all(debug_assertions, feature = "testkit"))]
        FRAME_TIMINGS.with(|t| {
            t.borrow_mut()
                .insert("target", target_started.elapsed().as_millis());
        });
        #[cfg(feature = "testkit")]
        flyout_perf::phase("target_us", perf_target);
        let offset = scene.offset;
        target.SetTransform(&Matrix3x2::identity());
        // A valid Cancel target can survive Checking -> choices. Compare the previous
        // raw painted scene for focus initialization only; action freshness still uses painted_frame.
        PAINTED.with(|previous| {
            let previous = previous.borrow();
            let previous_scene = previous
                .as_ref()
                .filter(|frame| frame.owner == owner)
                .map(|frame| &frame.scene);
            INPUT.with(|i| {
                let mut i = i.borrow_mut();
                i.focus = modal_focus_after_scene_change(previous_scene, &scene, i.focus.as_ref());
                i.focus = login_focus_after_change(&scene, i.focus.as_ref());
            });
        });
        let pointer = if INPUT.with(|i| i.borrow().pointer_mode) {
            let mut point = POINT::default();
            if GetCursorPos(&mut point).is_ok()
                && windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut point).as_bool()
            {
                Some((
                    point.x as f32 / (dpi as f32 / 96.),
                    point.y as f32 / (dpi as f32 / 96.),
                ))
            } else {
                None
            }
        } else {
            None
        };
        let (hover, focus, tooltip_source) = INPUT.with(|i| {
            let mut i = i.borrow_mut();
            if i.pointer_mode {
                let target = pointer
                    .and_then(|(x, y)| scene.hit_test(x, y).cloned())
                    .filter(|t| !matches!(t, HitTarget::Blocked));
                let hint = pointer.and_then(|(x, y)| tooltip_content(&view, &scene, x, y));
                if i.hover != target
                    || i.tooltip.as_ref().map(|(_, r)| r) != hint.as_ref().map(|(_, r)| r)
                {
                    i.since = Some(Instant::now());
                }
                i.hover = target;
                i.tooltip = hint;
            } else {
                i.tooltip = focus_tooltip(&view, &scene, i.focus.as_ref());
            }
            (
                i.hover.clone(),
                i.focus.clone(),
                i.tooltip.clone().filter(|_| tooltip_ready(i.since)),
            )
        });
        let tooltip = tooltip_source
            .as_ref()
            .and_then(|(text, anchor)| renderer.tooltip(text, *anchor, scene.rect).ok());
        let keyboard_focus = INPUT.with(|i| i.borrow().focus_visible);
        let login = state
            .as_deref()
            .filter(|s| s.starts_with("login:"))
            .map(legacy_login_view)
            .map(|view| LoginStatus {
                message: i18n::text(view.message).into_owned(),
                countdown: if view.buttons.countdown {
                    *LOGIN_DEADLINE.lock().unwrap_or_else(|e| e.into_inner())
                } else {
                    None
                }
                .map(|deadline| {
                    let seconds = deadline.saturating_duration_since(Instant::now()).as_secs();
                    format!("{}:{:02}", seconds / 60, seconds % 60)
                }),
                copy_ready: view.buttons.copy && !view.retry,
                retry: view.retry,
            });
        let last_success = *LAST_SUCCESS.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(all(debug_assertions, feature = "testkit"))]
        let draw_started = Instant::now();
        let core_note = (!scene.core_ok).then(|| i18n::text("코어 상태를 읽지 못했습니다"));
        #[cfg(feature = "testkit")]
        let perf_draw = flyout_perf::start();
        let result = renderer.paint(
            &target,
            &view,
            &scene,
            &RenderOptions {
                version: &version,
                now: SystemTime::now(),
                hover: hover.as_ref(),
                pressed: INPUT.with(|i| i.borrow().pressed.clone()).as_ref(),
                focus: focus.as_ref().filter(|_| keyboard_focus),
                core_note: core_note.as_deref(),
                last_success,
                errors: &errors,
                login: login.as_ref(),
                tooltip: tooltip.as_ref(),
                draw_window_border: false,
            },
        );
        #[cfg(all(debug_assertions, feature = "testkit"))]
        FRAME_TIMINGS.with(|t| {
            t.borrow_mut()
                .insert("draw", draw_started.elapsed().as_millis());
        });
        #[cfg(feature = "testkit")]
        flyout_perf::phase("draw_us", perf_draw);
        match result {
            Ok(()) => {
                #[cfg(feature = "testkit")]
                flyout_perf::end_draw();
                let epoch = FRAME_EPOCH.fetch_add(1, Ordering::AcqRel);
                assert!(epoch > 0 && epoch <= isize::MAX as usize);
                let mut frame = PaintedFrame {
                    #[cfg(all(debug_assertions, feature = "testkit"))]
                    tooltip_rect: tooltip.as_ref().map(|tip| tip.rect),
                    view,
                    scene,
                    state,
                    owner,
                    revision,
                    epoch,
                    login_generation: *LOGIN_GENERATION.lock().unwrap_or_else(|e| e.into_inner()),
                    pending_cancel,
                    pixels: (pixels.width, pixels.height),
                    dpi,
                    offset,
                    actions: Vec::new(),
                    elements: Vec::new(),
                };
                #[cfg(feature = "testkit")]
                let perf_uia = flyout_perf::start();
                publish_accessibility(hwnd, &mut frame);
                #[cfg(feature = "testkit")]
                flyout_perf::phase("uia_us", perf_uia);
                #[cfg(feature = "testkit")]
                let perf_publish = flyout_perf::start();
                PAINTED.with(|slot| *slot.borrow_mut() = Some(frame));
                #[cfg(feature = "testkit")]
                {
                    flyout_perf::phase("frame_store_us", perf_publish);
                    VIEWPORT.with(|v| {
                        let v = v.borrow();
                        flyout_perf::publish(
                            epoch,
                            offset,
                            v.max_offset(),
                            dpi,
                            (pixels.width, pixels.height),
                            renderer.flyout_phase_stats(),
                        );
                    });
                }
            }
            Err(error) => {
                PAINTED.with(|slot| *slot.borrow_mut() = None);
                if error.code().0 as u32 == 0x8899000C {
                    renderer.clear_target_resources();
                    RENDER_TARGET.with(|slot| *slot.borrow_mut() = None);
                } else {
                    return Err(error.into());
                }
            }
        }
    }
    #[cfg(all(debug_assertions, feature = "testkit"))]
    let drop_started = Instant::now();
    drop(renderer);
    #[cfg(all(debug_assertions, feature = "testkit"))]
    {
        FRAME_TIMINGS.with(|t| {
            t.borrow_mut()
                .insert("renderer_drop", drop_started.elapsed().as_millis());
        });
        FRAME_TIMINGS.with(|t| {
            t.borrow_mut()
                .insert("paint_total", started.elapsed().as_millis());
        });
        test_shell(hwnd, "paint", None);
    }
    Ok(())
}

fn row_view<'a>(view: &'a v2::View, id: &str) -> Option<&'a v2::AccountRow> {
    view.sections
        .iter()
        .flat_map(|s| s.rows.iter().chain(&s.disabled_rows))
        .find(|r| r.raw.id == id)
}
fn restore_origin(origin: ReturnTo, id: &str) {
    if matches!(origin, ReturnTo::List) {
        INPUT.with(|i| i.borrow_mut().focus = Some(HitTarget::Row(id.into())));
    }
    if let ReturnTo::Menu(state) = &origin
        && let Overlay::RowMenu(id) = overlay(Some(state))
    {
        INPUT.with(|i| {
            i.borrow_mut().focus = Some(HitTarget::Menu {
                id: Some(id),
                action: MenuAction::ToggleCredits,
            })
        });
    }
    set_view(match origin {
        ReturnTo::List => None,
        ReturnTo::Menu(s) => Some(s),
    });
}
fn ask_credits(id: &str, origin: ReturnTo) {
    let view = projected();
    if session()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .ask_credits(&view, id, origin)
    {
        set_view(Some(format!("confirm-credits:{id}")));
    }
}
fn reset_inventory_no_credits(inventory: &qb_proto::reset_credits::ResetCreditInventory) -> bool {
    use qb_proto::reset_credits::{ResetCreditRefusal, ResetCreditState};
    inventory.state == ResetCreditState::Fresh
        && inventory.available_count == Some(0)
        && matches!(
            inventory.refusal,
            None | Some(ResetCreditRefusal::NoCredits)
        )
}
fn reset_facts_changed(handle: isize) {
    invalidate_model();
    unsafe {
        let _ = PostMessageW(
            Some(HWND(handle as *mut c_void)),
            STATE_CHANGED,
            WPARAM(0),
            LPARAM(0),
        );
    }
}
fn dispatch_reset_credit(hwnd: HWND, id: String, refresh: bool) {
    dispatch_reset_credit_grant(hwnd, id, refresh, None);
}
fn dispatch_reset_credit_grant(hwnd: HWND, id: String, refresh: bool, grant_id: Option<String>) {
    let view = projected();
    let Some(row) = row_view(&view, &id) else {
        return;
    };
    if v2::reset_credit_account_refusal(&row.raw).is_some()
        || !model().lock().unwrap_or_else(|e| e.into_inner()).2
    {
        return;
    }
    let generation = {
        let mut state = session().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(grant) = &grant_id
            && !state.reset_credits.can_select(&id, grant)
        {
            return;
        }
        if state.pending(&id) {
            return;
        }
        let Some(generation) =
            state
                .reset_credits
                .begin_with_inventory(&id, refresh, row.raw.reset_credits.as_ref())
        else {
            return;
        };
        generation
    };
    set_view(Some(format!("reset-credits:{id}")));
    let handle = hwnd.0 as isize;
    let failed_id = id.clone();
    let provider = row.raw.provider.clone();
    let accepted = WORKER.get().is_some_and(|worker| {
        worker.submit(async move {
            use qb_tray::client::reset_credits::ActionError;
            let client = super::client::AdminClient::from_home();
            // One entry always obtains details inside the flow. This is read-only;
            // an old Unknown fence must be reconciled by core, never by UI inference.
            let inventory = match &client {
                Ok(client) => client.refresh_reset_credits(&id).await,
                Err(_) => Err(ActionError::Read(
                    super::client::ClientError::AccountAction(
                        "리셋권을 확인하지 못했습니다. 새로고침하세요.",
                    ),
                )),
            };
            {
                let mut state = session().lock().unwrap_or_else(|e| e.into_inner());
                if let Ok(inventory) = &inventory {
                    state.reset_credits.refreshed(&id, &provider, inventory);
                }
            }
            reset_facts_changed(handle);
            let result = match (&client, &inventory) {
                (Ok(client), Ok(_inventory)) if provider == "claude" && grant_id.is_some() => Some(
                    client
                        .preview_reset_credit_grant(&id, grant_id.as_deref())
                        .await,
                ),
                (Ok(client), Ok(inventory))
                    if provider == "claude"
                        && inventory.claude.as_ref().is_some_and(|i| {
                            i.eligible && i.grants.len() == 1 && i.grants[0].usable_now
                        }) =>
                {
                    let grant = &inventory.claude.as_ref().expect("checked above").grants[0];
                    Some(
                        client
                            .preview_reset_credit_grant(&id, Some(&grant.id))
                            .await,
                    )
                }
                (Ok(client), Ok(inventory))
                    if provider == "codex"
                        && qb_tray::client::reset_credits::inventory_line(
                            "codex",
                            Some(inventory),
                            chrono::Utc::now(),
                        )
                        .can_use =>
                {
                    Some(client.preview_reset_credit(&id).await)
                }
                _ => None,
            };
            {
                let mut state = session().lock().unwrap_or_else(|e| e.into_inner());
                let error = inventory
                    .as_ref()
                    .err()
                    .or_else(|| result.as_ref().and_then(|r| r.as_ref().err()));
                state.reset_credits.finish_read(&id, generation, error);
                if grant_id.is_none()
                    && let Ok(inventory) = &inventory
                {
                    state
                        .reset_credits
                        .offer_choices(&id, generation, inventory);
                }
                if inventory.as_ref().is_ok_and(reset_inventory_no_credits) {
                    state
                        .reset_credits
                        .messages
                        .insert(id.clone(), "사용 가능한 리셋권이 없습니다.");
                    state.reset_credits.terminal = true;
                }
                if let Ok(inventory) = &inventory
                    && !reset_inventory_no_credits(inventory)
                    && !qb_tray::client::reset_credits::inventory_line(
                        &provider,
                        Some(inventory),
                        chrono::Utc::now(),
                    )
                    .can_use
                {
                    state.reset_credits.detail_unavailable = true;
                }
                if let Some(Ok(preview)) = result {
                    let provider_matches = matches!(
                        (provider.as_str(), preview.grant.reset_type),
                        (
                            "codex",
                            qb_proto::reset_credits::ResetCreditType::CodexRateLimits
                        ) | (
                            "claude",
                            qb_proto::reset_credits::ResetCreditType::ClaudeRateLimits
                        )
                    );
                    if provider_matches {
                        state
                            .reset_credits
                            .ready(generation, preview, chrono::Utc::now());
                    } else {
                        state
                            .reset_credits
                            .messages
                            .insert(id.clone(), qb_tray::client::reset_credits::STALE);
                    }
                }
            }
            reset_facts_changed(handle);
            if let Ok(client) = client
                && let Ok(read) = client.read().await
            {
                let _ = publish_read(read);
            }
            invalidate_model();
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(handle as *mut c_void)),
                    STATE_CHANGED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        })
    });
    if !accepted {
        let error = qb_tray::client::reset_credits::ActionError::Read(
            super::client::ClientError::AccountAction(
                "리셋권을 확인하지 못했습니다. 새로고침하세요.",
            ),
        );
        session()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reset_credits
            .finish_read(&failed_id, generation, Some(&error));
        invalidate_model();
    }
}
fn confirm_reset_credit(hwnd: HWND, id: String) {
    let expected_view = format!("reset-credits:{id}");
    let owner = {
        let view = view_state().lock().unwrap_or_else(|e| e.into_inner());
        if view.as_deref() != Some(expected_view.as_str()) {
            return;
        }
        view.owner()
    };
    let (generation, preview) = {
        let state = session().lock().unwrap_or_else(|e| e.into_inner());
        let consent = &state.reset_credits;
        let Some(preview) = consent.preview.as_ref().filter(|p| p.account == id) else {
            return;
        };
        (consent.operation(), preview.clone())
    };
    // The native modal pumps messages. Never keep a UI lock across it, and
    // never let an answer authorize a replaced preview (even for the same ID).
    let answer = reset_confirm::ask(hwnd, &preview);
    if matches!(answer, reset_confirm::Answer::Cancel) {
        return;
    }
    {
        let view = view_state().lock().unwrap_or_else(|e| e.into_inner());
        if view.owner() != owner || view.as_deref() != Some(expected_view.as_str()) {
            return;
        }
    }
    let online = model().lock().unwrap_or_else(|e| e.into_inner()).2;
    if !online
        || row_view(&projected(), &id)
            .is_none_or(|row| v2::reset_credit_account_refusal(&row.raw).is_some())
    {
        return;
    }
    let (request, operation) = {
        let mut state = session().lock().unwrap_or_else(|e| e.into_inner());
        let consent = &mut state.reset_credits;
        if consent.operation() != generation || consent.preview.as_ref() != Some(&preview) {
            return;
        }
        if !matches!(answer, reset_confirm::Answer::Use) {
            drop(state);
            dispatch_reset_credit(hwnd, id, true);
            return;
        }
        let request = state.reset_credits.confirm(&id, chrono::Utc::now());
        (request, state.reset_credits.operation())
    };
    let Some(request) = request else {
        let stale = session()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reset_credits
            .messages
            .get(&id)
            .copied()
            == Some(qb_tray::client::reset_credits::STALE);
        if stale {
            dispatch_reset_credit(hwnd, id, true);
        }
        invalidate_model();
        return;
    };
    let handle = hwnd.0 as isize;
    let failed_id = id.clone();
    let accepted = WORKER.get().is_some_and(|worker| {
        worker.submit(async move {
            let client = super::client::AdminClient::from_home();
            let result = match &client {
                Ok(client) => client.commit_reset_credit(&id, request).await,
                Err(_) => Err(qb_tray::client::reset_credits::ActionError::Unknown),
            };
            session()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .reset_credits
                .result(&id, &result);
            reset_facts_changed(handle);
            let published = if let Ok(client) = client {
                if let Ok(read) = client.read().await {
                    publish_read(read).is_ok()
                } else {
                    false
                }
            } else {
                false
            };
            let limits_known = published
                && result.as_ref().is_ok_and(|r| {
                    matches!(
                        r.outcome,
                        qb_proto::reset_credit_action::ResetCreditOutcome::Reset
                            | qb_proto::reset_credit_action::ResetCreditOutcome::AlreadyRedeemed
                    ) && !r.refresh_failed
                });
            session()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .reset_credits
                .publish_limits(&id, operation, limits_known);
            invalidate_model();
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(handle as *mut c_void)),
                    STATE_CHANGED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        })
    });
    if !accepted {
        session()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reset_credits
            .result(
                &failed_id,
                &Err(qb_tray::client::reset_credits::ActionError::Unknown),
            );
        invalidate_model();
    }
}
fn dispatch_account(hwnd: HWND, id: String, action: MenuAction, ticket: Option<Ticket>) {
    if matches!(
        action,
        MenuAction::RefreshResetCredits | MenuAction::UseResetCredit
    ) {
        dispatch_reset_credit(hwnd, id, action == MenuAction::RefreshResetCredits);
        return;
    }
    let drain_target = if action == MenuAction::ToggleDrain {
        let Some(target) = painted_frame(hwnd).and_then(|frame| drain_intent(&frame.view, &id))
        else {
            return;
        };
        Some(target)
    } else {
        None
    };
    let current = projected();
    if !model().lock().unwrap_or_else(|e| e.into_inner()).2 || row_view(&current, &id).is_none() {
        if let Some(ticket) = ticket {
            session()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .complete(&ticket, true, elapsed());
        }
        return;
    }
    let row = row_view(&current, &id).expect("checked account");
    if action == MenuAction::Relogin {
        if row.menu.show_relogin {
            launch_login_for_account(hwnd, row.raw.provider.clone(), Some(row.raw.id.clone()));
        }
        return;
    }
    if action == MenuAction::Delete && ticket.is_none() {
        set_view(Some(format!("confirm-delete:{id}")));
        return;
    }
    if action == MenuAction::ToggleCredits && !row.raw.allow_credits && ticket.is_none() {
        let state = view_state()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        ask_credits(
            &id,
            state
                .filter(|s| s.starts_with("menu:"))
                .map_or(ReturnTo::List, ReturnTo::Menu),
        );
        return;
    }
    if ticket.is_none() && !matches!(action, MenuAction::ToggleCredits | MenuAction::ToggleDrain) {
        set_view(None);
    }
    let confirmed = ticket.is_some() && action == MenuAction::ToggleCredits;
    let ticket = match ticket.or_else(|| {
        session()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .begin(&id)
    }) {
        Some(t) => t,
        None => return,
    };
    if let Some(key) = toggle_key(&action) {
        session()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tag_action(&ticket, key);
    }
    let handle = hwnd.0 as isize;
    let completion = ticket.clone();
    let accepted = WORKER.get().is_some_and(|worker| {
        worker.submit(async move {
            let result: Result<()> = async {
                let client = super::client::AdminClient::from_home()?;
                let read = client.read().await?;
                let rows = super::client::layout_rows(&read, SystemTime::now())?;
                let view = v2::project(
                    rows.first()
                        .and_then(|r| r.view_input.as_deref())
                        .unwrap_or("{\"accounts\":[]}"),
                    SystemTime::now(),
                )?;
                let row = row_view(&view, &id).ok_or_else(|| anyhow::anyhow!("account removed"))?;
                anyhow::ensure!(
                    matches!(read.health, super::client::CoreHealth::Healthy(_)),
                    "core unavailable"
                );
                use super::client::{AccountAction as A, AccountPatch};
                match action {
                    MenuAction::ReleaseHold => {
                        anyhow::ensure!(row.menu.show_release_hold, "unavailable");
                        // Selecting this explicit action supplies the operator confirmation.
                        client.account_action(&id, A::ReleaseHold).await?;
                    }
                    MenuAction::RefreshUsage => {
                        anyhow::ensure!(row.menu.show_refresh_usage, "unavailable");
                        client.account_action(&id, A::RefreshUsage).await?;
                    }
                    MenuAction::RefreshToken => {
                        anyhow::ensure!(row.menu.show_refresh_token, "unavailable");
                        client.refresh_tokens(&id).await?;
                    }
                    MenuAction::ToggleCredits => {
                        anyhow::ensure!(row.raw.provider == "codex", "not Codex");
                        if confirmed {
                            anyhow::ensure!(!row.raw.allow_credits, "already enabled");
                        } else {
                            anyhow::ensure!(row.raw.allow_credits, "confirmation required");
                        }
                        client
                            .patch_account(
                                &id,
                                AccountPatch {
                                    allow_credits: Some(confirmed),
                                    ..Default::default()
                                },
                            )
                            .await?;
                    }
                    MenuAction::ToggleDrain => {
                        anyhow::ensure!(
                            matches!(row.raw.user_state.as_str(), "active" | "paused"),
                            "unavailable"
                        );
                        client
                            .patch_account(
                                &id,
                                AccountPatch {
                                    drain: Some(
                                        drain_target.ok_or_else(|| {
                                            anyhow::anyhow!("missing drain intent")
                                        })?,
                                    ),
                                    ..Default::default()
                                },
                            )
                            .await?;
                    }
                    MenuAction::Pause => {
                        anyhow::ensure!(row.raw.user_state == "active", "unavailable");
                        client.account_action(&id, A::Pause).await?;
                    }
                    MenuAction::Resume => {
                        anyhow::ensure!(row.raw.user_state == "paused", "unavailable");
                        client.account_action(&id, A::Resume).await?;
                    }
                    MenuAction::Disable => {
                        anyhow::ensure!(row.raw.user_state != "disabled", "unavailable");
                        client.account_action(&id, A::Disable).await?;
                    }
                    MenuAction::Enable => {
                        anyhow::ensure!(row.raw.user_state == "disabled", "unavailable");
                        client.account_action(&id, A::Enable).await?;
                    }
                    MenuAction::Delete => {
                        client.delete_account(&id).await?;
                    }
                    _ => anyhow::bail!("not an account action"),
                }
                publish_read(client.read().await?)?;
                Ok(())
            }
            .await;
            let failure = result.as_ref().err().map(|err| {
                match err.downcast_ref::<super::client::ClientError>() {
                    Some(super::client::ClientError::UsageWait(seconds)) => {
                        ActionFailure::UsageWait {
                            retry_at: seconds.map(|s| {
                                elapsed().saturating_add(std::time::Duration::from_secs(s))
                            }),
                        }
                    }
                    _ => ActionFailure::Failed,
                }
            });
            if result.is_err()
                && let Ok(client) = super::client::AdminClient::from_home()
                && let Ok(read) = client.read().await
            {
                let _ = publish_read(read);
            }
            session()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .complete_action(&ticket, failure, elapsed());
            invalidate_model();
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(handle as *mut c_void)),
                    STATE_CHANGED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        })
    });
    if !accepted {
        session()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .complete(&completion, true, elapsed());
    }
}
// Codex owns one start/status/cancellation task. Cancel never abandons its lease.
fn invalidate_login_press() {
    INPUT.with(|i| {
        let mut i = i.borrow_mut();
        if i.login_pointer_held {
            i.pressed = None;
            i.login_press = None;
        }
    });
}
fn request_login_cleanup() {
    codex_login_flow()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .request_close();
}
fn login_cleanup_pending() -> bool {
    codex_login_flow()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .leased
}
fn login_cleanup_unknown() -> bool {
    codex_login_flow()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .close_state()
        == LoginCloseState::Unresolved
}
/// The HWND and runtime remain alive while the admitted login job cancels/reconciles.
fn advance_tray_close(hwnd: HWND) {
    let disposition = {
        let flow = codex_login_flow().lock().unwrap_or_else(|e| e.into_inner());
        if !flow.close_requested {
            return;
        }
        flow.close_state()
    };
    match disposition {
        LoginCloseState::Waiting => {
            set_view(Some("codex-login".into()));
            invalidate_model();
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOW);
                resize_flyout(hwnd);
            }
            redraw_now(hwnd);
        }
        LoginCloseState::Unresolved => {
            // A bounded start with no ID is not cancellation evidence. Decline
            // this close attempt and leave the existing unresolved guidance visible.
            codex_login_flow()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .abandon_close();
            if let Some(worker) = WORKER.get() {
                worker.resume_admission();
            }
            set_view(Some("codex-login".into()));
            invalidate_model();
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOW);
                resize_flyout(hwnd);
            }
            redraw_now(hwnd);
        }
        LoginCloseState::Ready => {
            let _ = dashboard_window::close_now_on_ui_thread();
            sync_login_animation(hwnd, false);
            disconnect_accessibility();
            if let Some(worker) = WORKER.get() {
                worker.close();
            }
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

fn notify_codex_login(hwnd: isize) {
    invalidate_model();
    unsafe {
        let _ = PostMessageW(
            Some(HWND(hwnd as *mut c_void)),
            STATE_CHANGED,
            WPARAM(0),
            LPARAM(0),
        );
        let _ = PostMessageW(
            Some(HWND(hwnd as *mut c_void)),
            LOGIN_CLOSE_DRAIN,
            WPARAM(0),
            LPARAM(0),
        );
    }
}
fn start_codex_login(hwnd: HWND, method: LoginMethod) {
    invalidate_login_press();
    let generation = {
        let mut flow = codex_login_flow().lock().unwrap_or_else(|e| e.into_inner());
        let Some(generation) = flow.begin(method) else {
            return;
        };
        generation
    };
    invalidate_model();
    INPUT.with(|i| {
        let mut i = i.borrow_mut();
        i.popup_offset = 0.;
        i.focus = Some(HitTarget::CodexLogin(LoginAction::Cancel));
    });
    let handle = hwnd.0 as isize;
    let accepted = WORKER.get().is_some_and(|worker| {
        worker.submit(async move {
            let client = match super::client::AdminClient::from_home() {
                Ok(client) => client,
                Err(_) => {
                    codex_login_flow()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .start_failed(generation, LoginFailure::Unavailable);
                    notify_codex_login(handle);
                    return;
                }
            };
            let started = client.start_login_with_method("codex", method).await;
            // Receipt is captured before any shell action; device lifetime has no fallback.
            let received_at = elapsed();
            let id = match started {
                Ok(start) => {
                    let id = start.login_id.clone();
                    let auto_open = {
                        let mut flow = codex_login_flow().lock().unwrap_or_else(|e| e.into_inner());
                        flow.started(generation, start, received_at);
                        flow.auto_open(received_at)
                    };
                    if let Some(url) = auto_open {
                        let result = tokio::task::spawn_blocking(move || {
                            {
                                let flow =
                                    codex_login_flow().lock().unwrap_or_else(|e| e.into_inner());
                                if flow.generation != generation || !flow.interactive(elapsed()) {
                                    return None;
                                }
                            }
                            Some(
                                !qb_tray::client::login::trusted_url("codex", method, &url)
                                    || open_login_browser(&url).is_err(),
                            )
                        })
                        .await
                        .ok()
                        .flatten();
                        if let Some(failed) = result {
                            let mut flow =
                                codex_login_flow().lock().unwrap_or_else(|e| e.into_inner());
                            if flow.generation == generation && flow.interactive(elapsed()) {
                                flow.browser_failed = failed;
                            }
                        }
                    }
                    id
                }
                Err(error) => {
                    if let Some(id) = qb_tray::client::login::known_session(&error) {
                        codex_login_flow()
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .invalid_started(generation, id.to_owned());
                        id.to_owned()
                    } else {
                        codex_login_flow()
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .start_failed(generation, qb_tray::client::login::start_error(&error));
                        notify_codex_login(handle);
                        return;
                    }
                }
            };
            notify_codex_login(handle);
            let mut cancellation_sent = false;
            let mut expired = false;
            loop {
                let cancel = {
                    let mut flow = codex_login_flow().lock().unwrap_or_else(|e| e.into_inner());
                    expired |= flow.expire(elapsed());
                    flow.cancel_requested
                };
                if cancel && !cancellation_sent {
                    cancellation_sent = true;
                    // Void acknowledgement is not a terminal result. Always read status below.
                    let _ = client.cancel_login(&id).await;
                }
                match client.login_status(&id).await {
                    Ok(status) if status.status != LoginState::Pending => {
                        let terminal = if expired && status.status == LoginState::Cancelled {
                            LoginState::Expired
                        } else {
                            status.status
                        };
                        let completed = codex_login_flow()
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .terminal_with_account(generation, terminal, status.account_id.clone());
                        if completed {
                            // Account identity/collision/linked replacement stays entirely in core.
                            // Origin remains attached to this exact flow; no replace_linked field is sent.
                            if let Ok(read) = client.read().await {
                                let _ = publish_read(read);
                            }
                            update_status(false, None);
                        }
                        notify_codex_login(handle);
                        return;
                    }
                    Ok(_) => {
                        codex_login_flow()
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .status_uncertain = false;
                    }
                    Err(_) => {
                        codex_login_flow()
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .status_uncertain = true;
                        // Keep the exact session lease and retry read-only reconciliation.
                        // Never turn a status transport failure into another start.
                    }
                }
                notify_codex_login(handle);
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        })
    });
    if !accepted {
        // No request was admitted, so this failure is safe to retry explicitly.
        codex_login_flow()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .start_failed(generation, LoginFailure::Unavailable);
        invalidate_model();
    }
}
fn codex_login_action(hwnd: HWND, action: LoginAction) {
    invalidate_login_press();
    if view_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_deref()
        != Some("codex-login")
    {
        return;
    }
    match action {
        LoginAction::Web => start_codex_login(hwnd, LoginMethod::Web),
        LoginAction::Device => start_codex_login(hwnd, LoginMethod::Device),
        LoginAction::Retry => {
            let method = codex_login_flow()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .method;
            if let Some(method) = method {
                start_codex_login(hwnd, method);
            }
        }
        LoginAction::Change => {
            codex_login_flow()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cancel(true);
            invalidate_model();
        }
        LoginAction::Cancel => {
            codex_login_flow()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cancel(false);
            set_view(None);
            invalidate_model();
        }
        LoginAction::Open
        | LoginAction::CopyLink
        | LoginAction::CopyCode
        | LoginAction::CopyGuide => {
            let (generation, method, value, code) = {
                let flow = codex_login_flow().lock().unwrap_or_else(|e| e.into_inner());
                let Some(value) = flow.value(action, elapsed()) else {
                    return;
                };
                // Opening the device page also copies its code: the page asks for it next.
                let code = (action == LoginAction::Open)
                    .then(|| flow.value(LoginAction::CopyCode, elapsed()))
                    .flatten();
                (flow.generation, flow.method, value, code)
            };
            let Some(method) = method else { return };
            if !matches!(action, LoginAction::CopyCode | LoginAction::CopyGuide)
                && !qb_tray::client::login::trusted_url("codex", method, &value)
            {
                return;
            }
            let handle = hwnd.0 as isize;
            submit_job(async move {
                let work = tokio::task::spawn_blocking(move || {
                    {
                        let flow = codex_login_flow().lock().unwrap_or_else(|e| e.into_inner());
                        if flow.generation != generation || !flow.interactive(elapsed()) {
                            return None;
                        }
                    }
                    if action == LoginAction::Open {
                        let copied = code.as_deref().map(copy_to_clipboard);
                        // Copying waits on a child process: a cancel or a new
                        // login meanwhile must not open the old page.
                        {
                            let flow = codex_login_flow().lock().unwrap_or_else(|e| e.into_inner());
                            if flow.generation != generation || !flow.interactive(elapsed()) {
                                return None;
                            }
                        }
                        return Some((open_login_browser(&value).is_ok(), copied));
                    }
                    Some((copy_to_clipboard(&value), None))
                })
                .await
                .ok()
                .flatten();
                {
                    let mut flow = codex_login_flow().lock().unwrap_or_else(|e| e.into_inner());
                    if flow.generation == generation
                        && flow.interactive(elapsed())
                        && let Some(ok) = work
                    {
                        let (ok, code_copied) = ok;
                        // The clipboard holds only the last copy: show that one.
                        let mut copied_now = |code: bool| {
                            flow.copied = code;
                            flow.guide_copied = !code;
                        };
                        if action == LoginAction::Open {
                            if code_copied == Some(true) {
                                copied_now(true);
                            }
                            flow.browser_failed = !ok;
                        } else if action == LoginAction::CopyCode && ok {
                            copied_now(true);
                        } else if action == LoginAction::CopyGuide && ok {
                            copied_now(false);
                        }
                    }
                }
                notify_codex_login(handle);
            });
        }
    }
}

/// Script that reads stdin as raw UTF-8 bytes into `$t`. Windows PowerShell 5.1
/// decodes `[Console]::In` with the OEM code page (CP949 on Korean Windows),
/// which garbled Korean clipboard text; decoding the bytes explicitly avoids that.
const CLIPBOARD_READ_UTF8: &str = "$m = New-Object IO.MemoryStream; [Console]::OpenStandardInput().CopyTo($m); $t = [Text.Encoding]::UTF8.GetString($m.ToArray())";

/// Makes a failed `Set-Clipboard` end the script with a nonzero exit code;
/// without it a non-terminating error still exits 0 and reads as copied.
const CLIPBOARD_STRICT: &str = "$ErrorActionPreference = 'Stop'";

// Sensitive input is stdin, not shell source/arguments. Never schedule clearing.
fn copy_to_clipboard(value: &str) -> bool {
    if std::env::var_os("QB_TRAY_TEST_NO_CLIPBOARD").is_some() {
        return true;
    }
    run_powershell_stdin(
        &format!("{CLIPBOARD_STRICT}; {CLIPBOARD_READ_UTF8}; Set-Clipboard -Value $t"),
        value,
    )
}

fn run_powershell_stdin(script: &str, input: &str) -> bool {
    use std::io::Write;
    let child = Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW.0)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    match child {
        Ok(mut child) => {
            let written = child
                .stdin
                .take()
                .is_some_and(|mut stdin| stdin.write_all(input.as_bytes()).is_ok());
            let finished = child.wait().is_ok_and(|status| status.success());
            written && finished
        }
        Err(_) => false,
    }
}

#[cfg(test)]
#[test]
fn clipboard_script_reads_korean_stdin_as_utf8() {
    let out = std::env::temp_dir().join(format!("qb-tray-clip-{}.txt", std::process::id()));
    let text = "Codex 계정 연결 안내\n3. 이 코드를 입력하세요: X8YL-8GWU0\n";
    let script = format!(
        "{CLIPBOARD_READ_UTF8}; [IO.File]::WriteAllText('{}', $t, [Text.UTF8Encoding]::new($false))",
        out.display()
    );
    assert!(run_powershell_stdin(&script, text));
    let read = std::fs::read_to_string(&out).unwrap();
    let _ = std::fs::remove_file(&out);
    assert_eq!(read, text);
}

// The copy path hands the sign-in URL over stdin: `&`, `%`, `$` and quotes
// must arrive byte for byte (the old `$args[0]` command line broke on `&`).
// Writes to a temp file, never to the real clipboard.
#[cfg(test)]
#[test]
fn clipboard_script_keeps_sign_in_url_exact() {
    let out = std::env::temp_dir().join(format!("qb-tray-url-{}.txt", std::process::id()));
    let url = "https://claude.ai/oauth/authorize?code=true&client_id=a%2Fb&state=x$y'z\"&scope=user%3Aprofile";
    let script = format!(
        "{CLIPBOARD_STRICT}; {CLIPBOARD_READ_UTF8}; [IO.File]::WriteAllText('{}', $t, [Text.UTF8Encoding]::new($false))",
        out.display()
    );
    assert!(run_powershell_stdin(&script, url));
    let read = std::fs::read_to_string(&out).unwrap();
    let _ = std::fs::remove_file(&out);
    assert_eq!(read, url);
}

// A failing cmdlet must surface as a failed copy, not as "copied".
#[cfg(test)]
#[test]
fn clipboard_strict_mode_reports_failed_cmdlet() {
    let failing = "Get-Item -LiteralPath 'Z:\\qb-tray-missing-path'; $null = 1";
    assert!(
        run_powershell_stdin(failing, ""),
        "lenient exit hides the error"
    );
    assert!(!run_powershell_stdin(
        &format!("{CLIPBOARD_STRICT}; {CLIPBOARD_READ_UTF8}; {failing}"),
        ""
    ));
}

#[cfg(test)]
#[test]
fn legacy_login_message_follows_state_url_and_feedback() {
    use LoginFeedback::*;
    let ready = LoginUrl::Ready;
    let cases: [(&str, LoginUrl, Option<LoginFeedback>, &str); 11] = [
        (
            "login:claude",
            LoginUrl::Preparing,
            Some(Copied),
            "로그인 주소를 준비하고 있습니다",
        ),
        (
            "login:claude",
            ready,
            None,
            "주소를 복사하거나 브라우저를 열어 로그인하세요",
        ),
        (
            "login:claude",
            ready,
            Some(Copied),
            "주소를 복사했습니다. 브라우저에 붙여 넣어 로그인하세요.",
        ),
        (
            "login:claude",
            ready,
            Some(CopyFailed),
            "주소를 복사하지 못했습니다. 다시 복사하거나 브라우저를 열어 주세요.",
        ),
        (
            "login:claude",
            ready,
            Some(Opened),
            "브라우저에서 로그인을 마치세요",
        ),
        (
            "login:claude",
            ready,
            Some(OpenFailed),
            "브라우저를 열지 못했습니다. 주소를 복사하거나 다시 열어 주세요.",
        ),
        (
            "login:claude",
            LoginUrl::Expired,
            Some(Opened),
            "로그인 시간이 만료되었습니다",
        ),
        (
            "login:claude:expired",
            ready,
            Some(Copied),
            "로그인 시간이 만료되었습니다",
        ),
        ("login:claude:failed", ready, None, "로그인하지 못했습니다"),
        (
            "login:claude:completed",
            ready,
            Some(Copied),
            "로그인이 완료되었습니다.",
        ),
        (
            "login:claude:cancelled",
            ready,
            None,
            "로그인이 취소되었습니다.",
        ),
    ];
    for (state, url, feedback, expected) in cases {
        let message = legacy_login_message(state, url, feedback);
        assert_eq!(message, expected, "{state} {url:?} {feedback:?}");
        // Every status line has an English translation.
        let english =
            i18n::with_language(i18n::UiLanguage::En, || i18n::text(message).into_owned());
        assert_ne!(english, message, "missing EN for {message}");
    }
}

#[cfg(test)]
#[test]
fn login_url_is_ready_only_until_the_deadline() {
    let now = Instant::now();
    let later = now + std::time::Duration::from_secs(5);
    assert_eq!(url_state(false, Some(later), now), LoginUrl::Preparing);
    assert_eq!(url_state(true, Some(later), now), LoginUrl::Ready);
    assert_eq!(url_state(true, Some(now), now), LoginUrl::Expired);
    assert_eq!(url_state(true, None, now), LoginUrl::Ready);
    assert!(login_retry_state(Some("login:claude:expired")));
    assert!(login_retry_state(Some("login:claude:failed")));
    assert!(!login_retry_state(Some("login:claude")));
    assert!(!login_retry_state(None));
}

#[cfg(test)]
#[test]
fn ended_login_hides_countdown_and_disables_url_actions() {
    let live = |copy, open, countdown| LoginButtons {
        copy,
        open,
        countdown,
    };
    let ready = LoginUrl::Ready;
    assert_eq!(
        login_buttons("login:claude", LoginUrl::Preparing),
        live(false, false, false)
    );
    assert_eq!(login_buttons("login:claude", ready), live(true, true, true));
    assert_eq!(
        login_buttons("login:claude", LoginUrl::Expired),
        live(false, false, false)
    );
    // The core can report expiry before the local deadline: retry only, no time left shown.
    assert_eq!(
        login_buttons("login:claude:expired", ready),
        live(true, false, false)
    );
    assert_eq!(
        login_buttons("login:claude:failed", ready),
        live(true, false, false)
    );
    assert_eq!(
        login_buttons("login:claude:completed", ready),
        live(false, false, false)
    );
    assert_eq!(
        login_buttons("login:claude:cancelled", ready),
        live(false, false, false)
    );
}

#[cfg(test)]
#[test]
fn focus_leaves_a_sign_in_action_that_became_unavailable() {
    let mut scene = geometry::Scene::build(
        &v2::project("{\"accounts\":[]}", SystemTime::UNIX_EPOCH).unwrap(),
        geometry::Presentation {
            overlay: Overlay::Login("claude".into()),
            ..geometry::Presentation::default()
        },
        1000.,
    );
    let enabled = |scene: &geometry::Scene, target: HitTarget| {
        scene
            .targets
            .iter()
            .find(|h| h.target == target)
            .map(|h| h.enabled)
    };
    // Expired: Retry stays, Open is off in the scene targets used by paint,
    // Tab order, clicks and UIA, and focus on Open moves to Retry.
    apply_login_buttons(
        &mut scene,
        login_buttons("login:claude:expired", LoginUrl::Ready),
    );
    assert_eq!(enabled(&scene, HitTarget::LoginCopy), Some(true));
    assert_eq!(enabled(&scene, HitTarget::LoginOpen), Some(false));
    assert_eq!(enabled(&scene, HitTarget::LoginCancel), Some(true));
    let login = scene.login.as_ref().unwrap();
    assert!(
        !login
            .buttons
            .iter()
            .find(|b| b.target == HitTarget::LoginOpen)
            .unwrap()
            .enabled
    );
    assert_eq!(
        login_focus_after_change(&scene, Some(&HitTarget::LoginOpen)),
        Some(HitTarget::LoginCopy)
    );
    assert_eq!(
        login_focus_after_change(&scene, Some(&HitTarget::LoginCancel)),
        Some(HitTarget::LoginCancel)
    );
    // Completed: only Cancel is left to take focus.
    apply_login_buttons(
        &mut scene,
        login_buttons("login:claude:completed", LoginUrl::Ready),
    );
    assert_eq!(enabled(&scene, HitTarget::LoginCopy), Some(false));
    assert_eq!(
        login_focus_after_change(&scene, Some(&HitTarget::LoginCopy)),
        Some(HitTarget::LoginCancel)
    );
    assert_eq!(login_focus_after_change(&scene, None), None);
}

#[cfg(test)]
#[test]
fn login_feedback_ignores_stale_generations_and_late_older_clicks() {
    let copy = StoredFeedback {
        generation: 7,
        seq: 1,
        feedback: LoginFeedback::Copied,
    };
    let open = StoredFeedback {
        generation: 7,
        seq: 2,
        feedback: LoginFeedback::OpenFailed,
    };
    // Open (clicked second) finishes first; the slower copy must not replace it.
    assert_eq!(merge_feedback(Some(open), copy), open);
    assert_eq!(merge_feedback(Some(copy), open), open);
    // A new login generation always takes over.
    let next = StoredFeedback {
        generation: 8,
        seq: 1,
        feedback: LoginFeedback::Copied,
    };
    assert_eq!(merge_feedback(Some(open), next), next);
    // Feedback from a cancelled or replaced login is never shown.
    assert_eq!(feedback_for(8, Some(open)), None);
    assert_eq!(feedback_for(7, Some(open)), Some(LoginFeedback::OpenFailed));
    assert_eq!(feedback_for(7, None), None);
}

// Serialize generation checks with publishing, so cancellation cannot race a
// late start/status response into restoring a dismissed login dialog.
fn with_current_login(generation: u64, publish: impl FnOnce()) -> bool {
    let current = LOGIN_GENERATION.lock().unwrap_or_else(|e| e.into_inner());
    if *current != generation {
        return false;
    }
    publish();
    true
}

/// Result of the last explicit copy or open in the Claude sign-in box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoginFeedback {
    Copied,
    CopyFailed,
    Opened,
    OpenFailed,
}
/// Feedback tagged with its login generation and click order, so a late job
/// never colours a newer login and a slow copy never hides a later open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StoredFeedback {
    generation: u64,
    seq: u64,
    feedback: LoginFeedback,
}
static LOGIN_FEEDBACK: Mutex<Option<StoredFeedback>> = Mutex::new(None);
// Click order of copy/open requests; taken on the UI thread at click time.
static LOGIN_ACTION_SEQ: AtomicU64 = AtomicU64::new(0);

fn current_login_feedback() -> Option<LoginFeedback> {
    let generation = *LOGIN_GENERATION.lock().unwrap_or_else(|e| e.into_inner());
    let stored = *LOGIN_FEEDBACK.lock().unwrap_or_else(|e| e.into_inner());
    feedback_for(generation, stored)
}
fn feedback_for(generation: u64, stored: Option<StoredFeedback>) -> Option<LoginFeedback> {
    stored.and_then(|s| (s.generation == generation).then_some(s.feedback))
}
/// Keeps the result of the latest click: an older click finishing late loses.
fn merge_feedback(stored: Option<StoredFeedback>, next: StoredFeedback) -> StoredFeedback {
    match stored {
        Some(s) if s.generation == next.generation && s.seq > next.seq => s,
        _ => next,
    }
}

/// Availability of the validated sign-in URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoginUrl {
    Preparing,
    Ready,
    /// The local deadline passed before the core reported expiry.
    Expired,
}
// Each guard ends at its own statement: no nested login locks here.
fn login_url_state() -> LoginUrl {
    let present = login_url()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some();
    let deadline = *LOGIN_DEADLINE.lock().unwrap_or_else(|e| e.into_inner());
    url_state(present, deadline, Instant::now())
}
fn url_state(present: bool, deadline: Option<Instant>, now: Instant) -> LoginUrl {
    match (present, deadline) {
        (false, _) => LoginUrl::Preparing,
        (true, Some(deadline)) if now >= deadline => LoginUrl::Expired,
        (true, _) => LoginUrl::Ready,
    }
}

/// What the Claude sign-in box shows, computed once and shared by paint and UIA.
struct LegacyLoginView {
    message: &'static str,
    retry: bool,
    buttons: LoginButtons,
}
fn legacy_login_view(state: &str) -> LegacyLoginView {
    let url = login_url_state();
    let feedback = current_login_feedback();
    LegacyLoginView {
        message: legacy_login_message(state, url, feedback),
        retry: login_retry_state(Some(state)),
        buttons: login_buttons(state, url),
    }
}

/// Which sign-in box actions are live. Paint, focus, Tab order, clicks and UIA
/// all read this one answer through the scene's `enabled` flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LoginButtons {
    /// `주소 복사`, or `다시 시도` after expiry or failure.
    copy: bool,
    open: bool,
    /// The remaining-time line; hidden once the login has ended.
    countdown: bool,
}
fn login_buttons(state: &str, url: LoginUrl) -> LoginButtons {
    let ended = state.ends_with(":completed") || state.ends_with(":cancelled");
    if login_retry_state(Some(state)) {
        return LoginButtons {
            copy: true,
            open: false,
            countdown: false,
        };
    }
    let ready = !ended && url == LoginUrl::Ready;
    LoginButtons {
        copy: ready,
        open: ready,
        countdown: ready,
    }
}
fn apply_login_buttons(scene: &mut geometry::Scene, buttons: LoginButtons) {
    let enabled = |target: &HitTarget, current: bool| match target {
        HitTarget::LoginCopy => buttons.copy,
        HitTarget::LoginOpen => buttons.open,
        _ => current,
    };
    for hit in &mut scene.targets {
        hit.enabled = enabled(&hit.target, hit.enabled);
    }
    if let Some(login) = scene.login.as_mut() {
        for button in &mut login.buttons {
            button.enabled = enabled(&button.target, button.enabled);
        }
    }
}
// Keyboard focus never rests on an action that just became unavailable:
// it moves to the next live sign-in action (Retry, then Cancel).
fn login_focus_after_change(
    scene: &geometry::Scene,
    current: Option<&HitTarget>,
) -> Option<HitTarget> {
    let current = current?;
    let Some(login) = scene.login.as_ref() else {
        return Some(current.clone());
    };
    let disabled = scene
        .targets
        .iter()
        .any(|hit| &hit.target == current && !hit.enabled);
    if !disabled {
        return Some(current.clone());
    }
    login
        .buttons
        .iter()
        .find(|b| {
            scene
                .targets
                .iter()
                .any(|hit| hit.enabled && hit.target == b.target)
        })
        .map(|b| b.target.clone())
}

// The sign-in is still the one the user acted on: same generation, same URL,
// not expired. Runs `act` under the generation lock, like `with_current_login`.
fn with_live_legacy_login(generation: u64, url: &str, act: impl FnOnce()) -> bool {
    let current = LOGIN_GENERATION.lock().unwrap_or_else(|e| e.into_inner());
    let live = *current == generation
        && login_url()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_deref()
            == Some(url)
        && LOGIN_DEADLINE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|deadline| Instant::now() < deadline);
    if live {
        act();
    }
    live
}

fn login_retry_state(state: Option<&str>) -> bool {
    state.is_some_and(|s| s.ends_with(":expired") || s.ends_with(":failed"))
}

/// Status line of the Claude sign-in box. Terminal states win over feedback,
/// and feedback shows only while the validated URL is still available.
fn legacy_login_message(
    state: &str,
    url: LoginUrl,
    feedback: Option<LoginFeedback>,
) -> &'static str {
    if state.ends_with(":expired") || url == LoginUrl::Expired {
        "로그인 시간이 만료되었습니다"
    } else if state.ends_with(":failed") {
        "로그인하지 못했습니다"
    } else if state.ends_with(":completed") {
        "로그인이 완료되었습니다."
    } else if state.ends_with(":cancelled") {
        "로그인이 취소되었습니다."
    } else if url == LoginUrl::Preparing {
        "로그인 주소를 준비하고 있습니다"
    } else {
        match feedback {
            Some(LoginFeedback::Copied) => {
                "주소를 복사했습니다. 브라우저에 붙여 넣어 로그인하세요."
            }
            Some(LoginFeedback::CopyFailed) => {
                "주소를 복사하지 못했습니다. 다시 복사하거나 브라우저를 열어 주세요."
            }
            Some(LoginFeedback::Opened) => "브라우저에서 로그인을 마치세요",
            Some(LoginFeedback::OpenFailed) => {
                "브라우저를 열지 못했습니다. 주소를 복사하거나 다시 열어 주세요."
            }
            None => "주소를 복사하거나 브라우저를 열어 로그인하세요",
        }
    }
}

/// Copies or opens the validated Claude sign-in URL on explicit request only.
/// Nothing touches the clipboard or browser once the login was cancelled,
/// replaced or expired, and a late result never reaches a newer login.
fn legacy_login_url_action(hwnd: HWND, open: bool) {
    let state = view_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if login_retry_state(state.as_deref()) {
        return;
    }
    let Overlay::Login(provider) = overlay(state.as_deref()) else {
        return;
    };
    let generation = *LOGIN_GENERATION.lock().unwrap_or_else(|e| e.into_inner());
    let Some(url) = login_url()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    else {
        return;
    };
    if !qb_tray::client::login::trusted_url(&provider, LoginMethod::Web, &url) {
        return;
    }
    let seq = LOGIN_ACTION_SEQ.fetch_add(1, Ordering::AcqRel) + 1;
    let handle = hwnd.0 as isize;
    submit_job(async move {
        let work_url = url.clone();
        let ok = tokio::task::spawn_blocking(move || {
            if !with_live_legacy_login(generation, &work_url, || {}) {
                return None;
            }
            Some(if open {
                open_login_browser(&work_url).is_ok()
            } else {
                copy_to_clipboard(&work_url)
            })
        })
        .await
        .ok()
        .flatten();
        let Some(ok) = ok else { return };
        let feedback = match (open, ok) {
            (false, true) => LoginFeedback::Copied,
            (false, false) => LoginFeedback::CopyFailed,
            (true, true) => LoginFeedback::Opened,
            (true, false) => LoginFeedback::OpenFailed,
        };
        let recorded = with_live_legacy_login(generation, &url, || {
            let mut stored = LOGIN_FEEDBACK.lock().unwrap_or_else(|e| e.into_inner());
            *stored = Some(merge_feedback(
                *stored,
                StoredFeedback {
                    generation,
                    seq,
                    feedback,
                },
            ));
        });
        if recorded {
            invalidate_model();
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(handle as *mut c_void)),
                    STATE_CHANGED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    });
}

fn launch_login(hwnd: HWND, provider: String) {
    launch_login_for_account(hwnd, provider, None);
}
fn launch_login_for_account(hwnd: HWND, provider: String, origin: Option<String>) {
    if provider == "codex" {
        invalidate_login_press();
        if !cancel_login() {
            return;
        }
        codex_login_flow()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .chooser(origin);
        set_view(Some("codex-login".into()));
        invalidate_model();
        return;
    }
    let flow = codex_login_flow().lock().unwrap_or_else(|e| e.into_inner());
    if flow.leased || flow.phase == LoginPhase::Unknown {
        return;
    }
    drop(flow);
    launch_legacy_login(hwnd, provider);
}
fn launch_legacy_login(hwnd: HWND, provider: String) {
    if !cancel_login() {
        return;
    }
    let generation = *LOGIN_GENERATION.lock().unwrap_or_else(|e| e.into_inner());
    let owner = set_view(Some(format!("login:{provider}")));
    let hwnd_value = hwnd.0 as isize;
    submit_job(async move {
        let mut retry = false;
        let result: anyhow::Result<()> = async {
            let client = super::client::AdminClient::from_home()?;
            let start = client
                .start_login(&provider)
                .await
                .map_err(|e| anyhow::anyhow!(e))?;
            // Only a validated sign-in URL may reach the copy and open buttons.
            if qb_tray::client::login::validate_start(&provider, LoginMethod::Web, &start).is_err()
            {
                if qb_tray::client::login::valid_login_id(&start.login_id) {
                    let _ = client.cancel_login(&start.login_id).await;
                }
                anyhow::bail!("invalid sign-in start");
            }
            let current = with_current_login(generation, || {
                *LOGIN_DEADLINE.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(Instant::now() + std::time::Duration::from_secs(600));
                *login_id().lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(start.login_id.clone());
                *login_url().lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(start.auth_url.clone());
                if let Some(path) = std::env::var_os("QB_TRAY_TEST_LOGIN_LOG") {
                    let _ = std::fs::write(path, format!("pending {}\n", start.login_id));
                }
                view_state()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .publish(owner, Some(format!("login:{provider}")));
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_value as *mut c_void)),
                        STATE_CHANGED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            });
            if !current {
                let _ = client.cancel_login(&start.login_id).await;
                return Ok(());
            }
            // No browser opens here: the user picks "주소 복사" or "브라우저 열기".
            for _ in 0..600 {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                if *LOGIN_GENERATION.lock().unwrap_or_else(|e| e.into_inner()) != generation {
                    return Ok(());
                }
                let status = client
                    .login_status(&start.login_id)
                    .await
                    .map_err(|e| anyhow::anyhow!(e))?;
                if *LOGIN_GENERATION.lock().unwrap_or_else(|e| e.into_inner()) != generation {
                    return Ok(());
                }
                if matches!(
                    status.status,
                    LoginState::Completed
                        | LoginState::Failed
                        | LoginState::Expired
                        | LoginState::Cancelled
                ) {
                    retry = matches!(status.status, LoginState::Failed | LoginState::Expired);
                    with_current_login(generation, || {
                        view_state()
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .publish(
                                owner,
                                Some(format!("login:{provider}:{}", status.status.as_str())),
                            );
                        unsafe {
                            let _ = PostMessageW(
                                Some(HWND(hwnd_value as *mut c_void)),
                                STATE_CHANGED,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    });
                    break;
                }
            }
            Ok(())
        }
        .await;
        with_current_login(generation, || {
            *login_id().lock().unwrap_or_else(|e| e.into_inner()) = None;
            *login_url().lock().unwrap_or_else(|e| e.into_inner()) = None;
        });
        if retry {
            update_status(false, None);
            return;
        }
        // Serialize completion publication with cancellation just like start/status.
        // A dismissed login must not publish an error, even before the UI changes owner.
        if !with_current_login(generation, || {
            action_done(
                hwnd_value,
                owner,
                result
                    .err()
                    .map(|_| "error:로그인을 마치지 못했습니다".into()),
            );
        }) {
            update_status(false, None);
        }
    });
}

// Invalidate the old poller even on rejection, but retain its ID for retry.
// A start response not yet assigned an ID cancels itself inside its admitted job.
fn cancel_login() -> bool {
    codex_login_flow()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cancel(false);
    let mut generation = LOGIN_GENERATION.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(all(debug_assertions, feature = "testkit"))]
    let had_login = login_id()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some();
    *generation = generation
        .checked_add(1)
        .expect("login generation exhausted");
    let accepted = view_ownership::admit_cancellation(
        &mut login_id().lock().unwrap_or_else(|e| e.into_inner()),
        |id| {
            WORKER.get().is_some_and(|worker| {
                worker.submit_cancel(async move {
                    if let Ok(client) = super::client::AdminClient::from_home() {
                        let _ = client.cancel_login(&id).await;
                    }
                })
            })
        },
    );
    *login_url().lock().unwrap_or_else(|e| e.into_inner()) = None;
    *LOGIN_DEADLINE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *LOGIN_FEEDBACK.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if !accepted {
        admission_error();
        return false;
    }
    #[cfg(all(debug_assertions, feature = "testkit"))]
    if had_login && let Some(path) = std::env::var_os("QB_TRAY_TEST_LOGIN_LOG") {
        submit_job(async move {
            let _ = std::fs::write(path, "cancelled\n");
        });
    }
    true
}

fn shutdown_outcome(previous_supervision: bool, accepted: bool) -> (bool, bool) {
    (
        if accepted {
            false
        } else {
            previous_supervision
        },
        accepted,
    )
}
fn quit_all(hwnd: HWND) {
    if SHUTDOWN_PENDING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let previous = SUPERVISE_ENABLED.swap(false, Ordering::AcqRel);
    let owner = view_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .owner();
    let handle = hwnd.0 as isize;
    let accepted = WORKER.get().is_some_and(|worker| {
        worker.submit(async move {
            let result: Result<()> = async {
                let client = super::client::AdminClient::from_home()?;
                client
                    .shutdown(qb_tray::quit_phrase::QUIT_DRAIN_SECS)
                    .await?;
                Ok(())
            }
            .await;
            // No core listening counts as done: the tray-only close is gone, so
            // a tray whose core is down must still close on a confirmed quit.
            let core_absent = result.as_ref().err().is_some_and(|error| {
                error
                    .downcast_ref::<super::client::ClientError>()
                    .is_some_and(|error| error.core_absent())
            });
            let (supervise, close) = shutdown_outcome(previous, result.is_ok() || core_absent);
            SUPERVISE_ENABLED.store(supervise, Ordering::Release);
            if close && let Some(worker) = WORKER.get() {
                worker.disable_supervision();
            }
            SHUTDOWN_PENDING.store(false, Ordering::Release);
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(handle as *mut c_void)),
                    if close { WM_CLOSE } else { SHUTDOWN_FAILED },
                    WPARAM(owner),
                    LPARAM(0),
                );
            }
        })
    });
    if !accepted {
        SUPERVISE_ENABLED.store(previous, Ordering::Release);
        SHUTDOWN_PENDING.store(false, Ordering::Release);
        unsafe {
            let _ = PostMessageW(Some(hwnd), SHUTDOWN_FAILED, WPARAM(owner), LPARAM(0));
        }
    }
}
/// The footer [종료] and its UIA Invoke. Quitting needs the typed phrase in
/// a separate native window; nothing here can quit without it.
fn request_quit(hwnd: HWND) {
    if SHUTDOWN_PENDING.load(Ordering::Acquire)
        || codex_login_flow()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .close_requested
    {
        return;
    }
    if quit_confirm::bring_to_front() {
        return;
    }
    set_view(None);
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    // The native modal pumps messages. Never keep a UI lock across it.
    let answer = quit_confirm::ask(hwnd);
    if answer == quit_confirm::Answer::Quit && unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        quit_all(hwnd);
    }
}

fn update_paid_snapshot() {
    if FIXTURE_MODE.load(Ordering::Relaxed) {
        return;
    }
    let Ok(home) = qb_core::home() else { return };
    let keys = if !home.join("api-keys/state.json").exists() {
        Vec::new()
    } else {
        match qb_core::paid::PaidVault::new(&home).list() {
            Ok(keys) => keys,
            Err(_) => {
                // Keep emergency stop reachable when the vault cannot be read.
                for key in PAID_KEYS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter_mut()
                {
                    key.quarantined = true;
                }
                return;
            }
        }
    };
    *PAID_KEYS.lock().unwrap_or_else(|e| e.into_inner()) = keys;
}
fn disable_paid(hwnd: HWND, id: String) {
    let handle = hwnd.0 as isize;
    let Some(worker) = WORKER.get() else { return };
    if !worker.submit_cancel(async move {
        let success = tokio::task::spawn_blocking(move || {
            let result = qb_core::home().is_ok_and(|home| {
                qb_core::paid::PaidVault::new(&home)
                    .disable(Some(&id))
                    .is_ok()
            });
            update_paid_snapshot();
            result
        })
        .await
        .unwrap_or(false);
        worker.refresh();
        unsafe {
            let _ = PostMessageW(
                Some(HWND(handle as *mut c_void)),
                if success {
                    STATE_CHANGED
                } else {
                    PAID_STOP_FAILED
                },
                WPARAM(0),
                LPARAM(0),
            );
        }
    }) {
        admission_error();
    } else {
        set_view(None);
    }
}
fn settings_failed(hwnd: HWND) {
    set_view(Some(
        "error:설정을 열지 못했습니다. 트레이에서 다시 시도해 주세요.".into(),
    ));
    redraw_now(hwnd);
}

fn open_settings(hwnd: HWND, target: Option<String>) {
    if FIXTURE_MODE.load(Ordering::Relaxed) {
        return;
    }
    let Some(worker) = WORKER.get() else { return };
    let handle = hwnd.0 as isize;
    let post = move |message, value| unsafe {
        let _ = PostMessageW(
            Some(HWND(handle as *mut c_void)),
            message,
            WPARAM(value),
            LPARAM(0),
        );
    };
    // Keep the listener on the tray runtime, outside the bounded job queue.
    // Closing the tray drops the runtime and all outstanding page sessions.
    if !worker.submit(async move {
        tokio::spawn(async move {
            let Ok(client) = super::client::AdminClient::from_home() else {
                post(SETTINGS_FAILED, 0);
                return;
            };
            let result = super::client::settings_server::serve(
                client,
                move |request| post(SETTINGS_RESET, settings_request_code(request)),
                move || {
                    if let Ok(home) = qb_core::home()
                        && let Ok(config) = qb_core::config::Config::load(&home)
                    {
                        qb_tray::i18n::set_language(config.ui.language);
                        post(
                            SETTINGS_CHANGED,
                            usize::from(config.ui.language == qb_tray::i18n::UiLanguage::En),
                        );
                    }
                    worker.refresh();
                },
                move |mut url| {
                    if let Some(target) = target {
                        url.push('.');
                        url.push_str(&target);
                    }
                    tokio::task::spawn_blocking(move || {
                        if open_browser(&url).is_err() {
                            post(SETTINGS_FAILED, 0);
                        }
                    });
                },
            )
            .await;
            if result.is_err() {
                post(SETTINGS_FAILED, 0);
            }
        });
    }) {
        settings_failed(hwnd);
    } else {
        set_view(None);
    }
}

// Requests from the settings page travel as a window message code.
fn settings_request_code(request: super::client::settings_server::TrayRequest) -> usize {
    use super::client::settings_server::TrayRequest;
    match request {
        TrayRequest::ResetAutomation => 0,
        TrayRequest::AddAccount => 1,
        TrayRequest::Takeover => 2,
        TrayRequest::OpenConfig => 3,
        TrayRequest::OpenLogs => 4,
    }
}
/// Shows what the settings page asked for in the tray's own window. The page
/// cannot pass a path or a command: only these fixed tray actions exist.
fn open_settings_request(hwnd: HWND, code: usize) {
    let fixture = FIXTURE_MODE.load(Ordering::Relaxed);
    match code {
        3 => open_config(),
        4 => open_folder("logs"),
        // A running sign-in or an open confirmation stays; show it instead.
        0..=2 if !fixture && view_in_progress() => show_flyout_for_settings(hwnd),
        0 => open_reset_automation(hwnd),
        1 | 2 if !fixture => {
            set_view(Some(
                if code == 1 {
                    "add-menu"
                } else {
                    "takeover-providers"
                }
                .into(),
            ));
            show_flyout_for_settings(hwnd);
        }
        _ => {}
    }
}
fn view_in_progress() -> bool {
    view_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_deref()
        .is_some_and(|view| !replaceable_view(view))
}
/// Lists, menus and error text can be replaced; anything else has started work
/// or waits for an answer.
fn replaceable_view(view: &str) -> bool {
    matches!(view, "add" | "add-menu" | "settings" | "takeover-providers")
        || view.starts_with("menu:")
        || view.starts_with("error:")
}

// Same reveal as a dashboard handoff: the flyout opens on the requested view.
fn show_flyout_for_settings(hwnd: HWND) {
    unsafe {
        position_flyout(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetForegroundWindow(hwnd);
    }
    redraw_now(hwnd);
}

fn open_reset_automation(hwnd: HWND) {
    if !FIXTURE_MODE.load(Ordering::Relaxed) {
        set_view(None);
        reset_automation::open(hwnd);
    }
}

fn open_dashboard(hwnd: HWND) {
    let Some(worker) = WORKER.get() else { return };
    refresh_theme(hwnd, true);
    let initial =
        std::sync::Arc::new(qb_tray::dashboard_model::DashboardSnapshot::new(projected()));
    let bridge: std::sync::Arc<dyn dashboard_window::Bridge> = worker.dashboard.clone();
    if dashboard_window::open_or_focus(
        hwnd,
        bridge,
        initial,
        dashboard_io::clock(),
        DARK.load(Ordering::Acquire),
    )
    .is_ok()
    {
        set_view(None);
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    } else {
        set_view(Some(
            "error:대시보드 창을 열지 못했습니다. 잠시 후 다시 시도해 주세요.".into(),
        ));
        redraw_now(hwnd);
    }
}
fn dashboard_handoff(hwnd: HWND) {
    let Some(action) = WORKER
        .get()
        .and_then(|worker| worker.dashboard.take_handoff())
    else {
        return;
    };
    let view = projected();
    {
        let mut s = session().lock().unwrap_or_else(|e| e.into_inner());
        if s.open {
            s.update(&view);
        } else {
            s.show(&view);
        }
        if let dashboard_io::Handoff::Account(id) | dashboard_io::Handoff::ResetCredits(id) =
            &action
            && let Some(provider) = s
                .slots
                .iter()
                .find(|slot| &slot.id == id && slot.disabled_on_open)
                .map(|slot| slot.provider.clone())
        {
            s.expansion.insert(provider, true);
        }
    }
    match action {
        dashboard_io::Handoff::Account(id) => {
            set_view(None);
            INPUT.with(|i| i.borrow_mut().reveal = Some(id));
        }
        dashboard_io::Handoff::ResetCredits(id) => {
            dispatch_reset_credit(hwnd, id, true);
        }
        dashboard_io::Handoff::Add => {
            set_view(Some("add".into()));
        }
    }
    unsafe {
        position_flyout(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetForegroundWindow(hwnd);
    }
    redraw_now(hwnd);
}
fn activate_hit(hwnd: HWND, target: HitTarget) {
    let Some(frame) = painted_frame(hwnd) else {
        return;
    };
    if !frame
        .scene
        .targets
        .iter()
        .any(|h| h.enabled && h.target == target)
    {
        return;
    }
    if matches!(target, HitTarget::LoginCopy) && !login_copy_ready(frame.state.as_deref()) {
        return;
    }
    if matches!(target, HitTarget::LoginOpen) && !login_open_ready(frame.state.as_deref()) {
        return;
    }
    match target {
        HitTarget::Row(id) => {
            INPUT.with(|i| i.borrow_mut().focus = Some(HitTarget::Row(id.clone())));
            set_view(Some(format!("menu:{id}:0")));
        }
        HitTarget::Inline { id, action } => match action {
            v2::ActionKind::AllowCredits => ask_credits(&id, ReturnTo::List),
            v2::ActionKind::DisableCredits => {
                dispatch_account(hwnd, id, MenuAction::ToggleCredits, None)
            }
            v2::ActionKind::Enable => dispatch_account(hwnd, id, MenuAction::Enable, None),
            v2::ActionKind::Relogin => dispatch_account(hwnd, id, MenuAction::Relogin, None),
            v2::ActionKind::OpenLogs => open_folder("logs"),
        },
        HitTarget::Menu { id, action } => match action {
            MenuAction::OpenSettings => open_settings(hwnd, None),
            MenuAction::AddPaid => open_settings(hwnd, Some("add-key".into())),
            MenuAction::PaidSettings | MenuAction::PaidDisable => {
                if let Some(id) = id.and_then(|id| id.strip_prefix("paid-").map(str::to_owned))
                    && PAID_KEYS
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .iter()
                        .any(|k| k.id == id)
                {
                    if action == MenuAction::PaidSettings {
                        open_settings(hwnd, Some(id));
                    } else {
                        disable_paid(hwnd, id);
                    }
                }
            }
            MenuAction::OpenDashboard => open_dashboard(hwnd),
            MenuAction::OpenResetAutomation => open_reset_automation(hwnd),
            MenuAction::OpenConfig => open_config(),
            MenuAction::OpenLogs => open_folder("logs"),
            MenuAction::AddClaude => launch_login(hwnd, "claude".into()),
            MenuAction::AddCodex => launch_login(hwnd, "codex".into()),
            MenuAction::Takeover => {
                set_view(Some("takeover-providers".into()));
            }
            MenuAction::TakeoverCodex => windows_takeover::select(hwnd, "codex"),
            MenuAction::TakeoverClaude => windows_takeover::select(hwnd, "claude"),
            action => {
                if let Some(id) = id {
                    dispatch_account(hwnd, id, action, None);
                }
            }
        },
        HitTarget::TakeoverNext => windows_takeover::next(),
        HitTarget::TakeoverCommit => windows_takeover::commit(hwnd),
        HitTarget::ConfirmResetCredit(id) => confirm_reset_credit(hwnd, id),
        HitTarget::SelectResetCredit { id, grant_id } => {
            dispatch_reset_credit_grant(hwnd, id, false, Some(grant_id))
        }
        HitTarget::ConfirmCredits(id) => {
            let current = projected();
            let confirmed = session()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .confirm_credits(&current);
            if let Some((dialog, ticket)) = confirmed {
                if dialog.id == id {
                    restore_origin(dialog.return_to, &dialog.id);
                    dispatch_account(hwnd, id, MenuAction::ToggleCredits, Some(ticket));
                }
            } else {
                set_view(None);
            }
        }
        HitTarget::ConfirmDelete(id) => {
            let ticket = session()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .begin(&id);
            if let Some(ticket) = ticket {
                set_view(None);
                dispatch_account(hwnd, id, MenuAction::Delete, Some(ticket));
            }
        }
        HitTarget::CancelDialog => {
            session()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .reset_credits
                .cancel();
            let dialog = session()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cancel_credits();
            if let Some(dialog) = dialog {
                restore_origin(dialog.return_to, &dialog.id);
            } else {
                set_view(None);
            }
        }
        HitTarget::CodexLogin(action) => codex_login_action(hwnd, action),
        HitTarget::LoginCopy => {
            let state = view_state()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if state
                .as_deref()
                .is_some_and(|s| s.ends_with(":expired") || s.ends_with(":failed"))
            {
                if let Overlay::Login(provider) = overlay(state.as_deref()) {
                    launch_login(hwnd, provider);
                }
                return;
            }
            legacy_login_url_action(hwnd, false);
        }
        HitTarget::LoginOpen => legacy_login_url_action(hwnd, true),
        HitTarget::LoginCancel => {
            if cancel_login() {
                set_view(None);
            }
        }
        HitTarget::Footer(FooterAction::Quit) => request_quit(hwnd),
        HitTarget::Footer(FooterAction::Add) => {
            set_view(Some("add-menu".into()));
        }
        HitTarget::Footer(FooterAction::Settings) => {
            set_view(Some("settings".into()));
        }
        HitTarget::AddProvider(provider) => launch_login(hwnd, provider),
        HitTarget::Disclosure(provider) => {
            let Some(requested) = disclosure_intent(&frame.scene, &provider) else {
                return;
            };
            set_disclosure(&provider, requested);
        }
        HitTarget::DismissOverlay => {
            dismiss_overlay();
        }
        HitTarget::Blocked => return,
    }
    unsafe {
        resize_flyout(hwnd);
    }
    redraw_now(hwnd);
}
fn dismiss_overlay() {
    invalidate_login_press();
    if view_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_deref()
        == Some("codex-login")
    {
        codex_login_flow()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel(false);
        invalidate_model();
    }
    session()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .reset_credits
        .cancel();
    let state = view_state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if matches!(overlay(state.as_deref()), Overlay::CreditsConfirm(_)) {
        let dialog = session()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel_credits();
        if let Some(dialog) = dialog {
            restore_origin(dialog.return_to, &dialog.id);
            return;
        }
    }
    if let Overlay::RowMenu(id) = overlay(state.as_deref()) {
        INPUT.with(|i| i.borrow_mut().focus = Some(HitTarget::Row(id)));
    }
    set_view(None);
    INPUT.with(|i| i.borrow_mut().popup_offset = 0.);
}
fn open_folder(relative: &str) {
    let relative = relative.to_owned();
    submit_job(async move {
        let Ok(home) = qb_core::home() else { return };
        let path = home.join(relative);
        if let Some(log) = std::env::var_os("QB_TRAY_TEST_EXPLORER_LOG") {
            let _ = std::fs::write(log, path.to_string_lossy().as_bytes());
        } else if std::env::var_os("QB_TRAY_TEST_NO_EXPLORER").is_none() {
            let _ = Command::new("explorer.exe").arg(path).spawn();
        }
    });
}
fn open_config() {
    submit_job(async move {
        let result: Result<()> = (|| {
            let path = qb_core::home()?.join("config.toml");
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut f) => {
                    use std::io::Write;
                    f.write_all(crate::theme::COMMENTED_DEFAULTS.as_bytes())?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
            #[cfg(all(debug_assertions, feature = "testkit"))]
            if let Some(log) = std::env::var_os("QB_TRAY_TEST_FILE_LAUNCH_LOG") {
                use std::io::Write;
                let log = PathBuf::from(log);
                let parent = log
                    .parent()
                    .ok_or_else(|| anyhow::anyhow!("test hook parent"))?
                    .canonicalize()?;
                anyhow::ensure!(
                    parent.components().any(|c| c.as_os_str() == ".sandbox"),
                    "test hook must stay in sandbox"
                );
                let name = log
                    .file_name()
                    .ok_or_else(|| anyhow::anyhow!("test hook name"))?;
                let mut file = std::fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(parent.join(name))?;
                file.write_all(&serde_json::to_vec(&serde_json::json!({
                    "action":"open_config", "path":path
                }))?)?;
                return Ok(());
            }
            if open_browser(
                path.to_str()
                    .ok_or_else(|| anyhow::anyhow!("config path"))?,
            )
            .is_err()
            {
                Command::new("notepad.exe").arg(path).spawn()?;
            }
            Ok(())
        })();
        let _ = result;
    });
}

fn tooltip_delay() -> std::time::Duration {
    let mut millis = 400u32;
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(
            windows::Win32::UI::WindowsAndMessaging::SPI_GETMOUSEHOVERTIME,
            0,
            Some((&mut millis as *mut u32).cast()),
            Default::default(),
        );
    }
    std::time::Duration::from_millis(millis as u64)
}
fn tooltip_ready(since: Option<Instant>) -> bool {
    since.is_some_and(|t| t.elapsed() >= tooltip_delay())
}
fn contains(r: qb_tray::Rect, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}
fn excluded_tooltip(row: &v2::AccountRow) -> Option<String> {
    row.excluded_reason.map(|reason| {
        let reason = row.action_notice.as_deref().unwrap_or(reason);
        [Some(row.name.as_str()), row.plan.as_deref(), Some(reason)]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ")
    })
}
fn tooltip_content(
    view: &v2::View,
    scene: &geometry::Scene,
    x: f32,
    y: f32,
) -> Option<(String, qb_tray::Rect)> {
    if let Some(dialog) = &scene.dialog {
        return dialog
            .reset_title
            .then(|| {
                dialog
                    .buttons
                    .iter()
                    .find(|b| !b.enabled && contains(b.visual, x, y))
            })
            .flatten()
            .and_then(|b| {
                dialog
                    .takeover_body
                    .as_ref()
                    .map(|reason| (reason.clone(), b.visual))
            });
    }
    if let Some(popup) = &scene.popup {
        if let Some(item) = popup
            .items
            .iter()
            .find(|i| !i.enabled && contains(i.rect, x, y))
            && matches!(item.target, HitTarget::SelectResetCredit { .. })
        {
            return item.detail.clone().map(|text| (text, item.rect));
        }
        if let Some(item) = popup
            .items
            .iter()
            .find(|i| !i.enabled && contains(i.rect, x, y))
            && let HitTarget::Menu {
                id: Some(id),
                action: MenuAction::UseResetCredit,
            } = &item.target
        {
            let reason = if !scene.core_ok {
                i18n::static_text("코어에 연결할 수 없습니다")
            } else if let Some(reason) =
                row_view(view, id).and_then(|r| v2::reset_credit_account_refusal(&r.raw))
            {
                reason
            } else if row_view(view, id).is_some_and(|r| {
                r.raw.provider == "codex"
                    && r.raw
                        .reset_credits
                        .as_ref()
                        .is_some_and(|i| i.available_count == Some(0))
            }) {
                i18n::static_text("사용 가능한 리셋권이 없습니다.")
            } else {
                i18n::static_text("리셋권 확인 또는 사용 작업이 진행 중입니다.")
            };
            return Some((reason.into(), item.rect));
        }
        if !contains(popup.clip, x, y) {
            return None;
        }
        return popup.info.iter().find_map(|line| {
            (contains(line.rect, x, y))
                .then(|| line.tooltip.clone().map(|text| (text, line.rect)))
                .flatten()
        });
    }
    for (r, summary) in scene.header.summaries.iter().zip(&view.summaries) {
        if contains(*r, x, y) {
            return Some((summary.tooltip.clone(), *r));
        }
    }
    for (r, summary) in scene.header.forecasts.iter().zip(&view.summaries) {
        if contains(*r, x, y) {
            return Some((summary.forecast_line.clone(), *r));
        }
    }
    if !contains(scene.list, x, y) {
        return None;
    }
    for boxrow in scene
        .sections
        .iter()
        .flat_map(|s| s.rows.iter().chain(&s.disabled_rows))
    {
        let Some(row) = row_view(view, &boxrow.id) else {
            continue;
        };
        if boxrow.compact_reason.is_some()
            && contains(boxrow.rect, x, y)
            && let Some(text) = excluded_tooltip(row)
        {
            return Some((text, boxrow.rect));
        }
        if let Some(goal) = boxrow
            .usage_lines
            .iter()
            .filter_map(|line| line.goal.as_ref())
            .find(|goal| contains(goal.hit, x, y))
        {
            return Some((goal.tooltip.clone(), goal.hit));
        }
        if let Some(marker) = boxrow
            .usage_lines
            .iter()
            .flat_map(|line| &line.credit_markers)
            .find(|marker| contains(marker.hit, x, y))
        {
            return Some((marker.tooltip.clone(), marker.hit));
        }
        for (rect, text) in [
            (boxrow.chip, row.chip_tooltip.clone()),
            (
                boxrow.reset_credits,
                row.reset_credits.as_ref().map(|c| c.tooltip.clone()),
            ),
            (
                boxrow.credits,
                row.credits.as_ref().map(|c| c.tooltip.clone()),
            ),
            (boxrow.plan, row.plan_tooltip.clone()),
            (boxrow.outside_note, row.outside_note.clone()),
            (boxrow.forecast, Some(row.forecast_tooltip.clone())),
            (Some(boxrow.name), row.name_tooltip.clone()),
            (
                boxrow.usage,
                row.paid
                    .as_ref()
                    .map(|p| p.tooltip.clone())
                    .or_else(|| row.usage.as_ref().map(|u| u.tooltip.clone())),
            ),
            (
                boxrow.bar,
                row.paid
                    .as_ref()
                    .map(|p| p.tooltip.clone())
                    .or_else(|| row.usage.as_ref().map(|u| u.tooltip.clone())),
            ),
        ] {
            if let (Some(rect), Some(text)) = (rect, text)
                && contains(rect, x, y)
            {
                return Some((text, rect));
            }
        }
    }
    None
}
fn focus_tooltip(
    view: &v2::View,
    scene: &geometry::Scene,
    focus: Option<&HitTarget>,
) -> Option<(String, qb_tray::Rect)> {
    if scene.popup.is_some() || scene.dialog.is_some() || scene.login.is_some() {
        return None;
    }
    let HitTarget::Row(id) = focus? else {
        return None;
    };
    let row = row_view(view, id)?;
    if let Some(paid) = &row.paid {
        return Some((paid.tooltip.clone(), scene.row(id)?.rect));
    }
    if let Some(text) = excluded_tooltip(row) {
        return Some((text, scene.row(id)?.rect));
    }
    let mut text = row
        .usage
        .as_ref()
        .map(|usage| usage.tooltip.clone())
        .unwrap_or_default();
    if !row.forecast_tooltip.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&row.forecast_tooltip);
    }
    (!text.is_empty()).then_some((text, scene.row(id)?.forecast.or(scene.row(id)?.usage)?))
}
fn hover_pointer(hwnd: HWND, x: f32, y: f32) {
    let Some(frame) = painted_frame(hwnd) else {
        return;
    };
    let scale = frame.dpi as f32 / 96.;
    let target = frame
        .scene
        .hit_test(x / scale, y / scale)
        .cloned()
        .filter(|t| !matches!(t, HitTarget::Blocked));
    let tooltip = tooltip_content(&frame.view, &frame.scene, x / scale, y / scale);
    let changed = INPUT.with(|i| {
        let mut i = i.borrow_mut();
        i.pointer_mode = true;
        i.focus_visible = false;
        if i.hover == target && i.tooltip == tooltip {
            return false;
        }
        i.hover = target;
        i.tooltip = tooltip;
        i.since = Some(Instant::now());
        true
    });
    if changed {
        unsafe {
            SetTimer(
                Some(hwnd),
                4,
                tooltip_delay().as_millis().clamp(1, u32::MAX as u128) as u32,
                None,
            );
        }
        redraw_now(hwnd);
    }
}
fn focus_target(hwnd: HWND, target: HitTarget) {
    INPUT.with(|i| {
        let mut i = i.borrow_mut();
        i.pointer_mode = false;
        i.focus_visible = true;
    });
    let frame = painted_frame(hwnd);
    if let Some(popup) = frame.as_ref().and_then(|f| f.scene.popup.as_ref())
        && let Some(item) = popup.items.iter().find(|i| i.target == target)
    {
        let delta = if item.rect.top < popup.clip.top {
            item.rect.top - popup.clip.top
        } else if item.rect.bottom > popup.clip.bottom {
            item.rect.bottom - popup.clip.bottom
        } else {
            0.
        };
        INPUT.with(|i| {
            let mut i = i.borrow_mut();
            i.popup_offset = (i.popup_offset + delta).clamp(
                0.,
                (popup.content_height - (popup.clip.bottom - popup.clip.top)).max(0.),
            );
        });
    }
    INPUT.with(|i| {
        let mut i = i.borrow_mut();
        i.focus = Some(target.clone());
        i.since = Some(Instant::now());
        i.tooltip = frame.as_ref().and_then(|f| {
            if let HitTarget::Row(id) = &target {
                Some((
                    {
                        let row = row_view(&f.view, id)?;
                        row.paid
                            .as_ref()
                            .map(|p| p.tooltip.clone())
                            .or_else(|| row.usage.as_ref().map(|u| u.tooltip.clone()))?
                    },
                    f.scene.row(id)?.hover,
                ))
            } else {
                None
            }
        });
        if let HitTarget::Row(id) | HitTarget::Inline { id, .. } = &target {
            i.reveal = Some(id.clone());
        } else if let HitTarget::Disclosure(provider) = &target {
            i.reveal_disclosure = Some(provider.clone());
        }
    });
    redraw_now(hwnd);
}
fn keyboard(hwnd: HWND, key: u32) -> bool {
    let Some(frame) = painted_frame(hwnd) else {
        return false;
    };
    if let Some(d) = frame
        .scene
        .dialog
        .as_ref()
        .filter(|d| d.takeover_body.is_some())
        && matches!(key, 0x21..=0x24)
    {
        INPUT.with(|i| {
            let mut i = i.borrow_mut();
            let page = geometry::h(d.body).max(20.);
            let max = (d.body_height - page).max(0.);
            i.popup_offset = match key {
                0x21 => (i.popup_offset - page).max(0.),
                0x22 => (i.popup_offset + page).min(max),
                0x23 => max,
                _ => 0.,
            };
        });
        redraw_now(hwnd);
        return true;
    }
    let current = INPUT.with(|i| i.borrow().focus.clone());
    if key == 0x1b {
        if matches!(overlay(frame.state.as_deref()), Overlay::None) {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        } else if matches!(overlay(frame.state.as_deref()), Overlay::Login(_)) {
            if cancel_login() {
                set_view(None);
            }
        } else {
            dismiss_overlay();
        }
        unsafe {
            resize_flyout(hwnd);
        }
        redraw_now(hwnd);
        return true;
    }
    let modal = frame.scene.popup.is_some() || frame.scene.dialog.is_some();
    let mut targets: Vec<_> = frame
        .scene
        .targets
        .iter()
        .filter(|h| h.enabled)
        .map(|h| h.target.clone())
        .filter(|t| !matches!(t, HitTarget::Blocked | HitTarget::DismissOverlay))
        .collect();
    if let Some(popup) = &frame.scene.popup {
        targets = popup
            .items
            .iter()
            .filter(|i| i.enabled)
            .map(|i| i.target.clone())
            .collect();
    }
    if !modal && frame.scene.login.is_none() {
        targets.clear();
        for section in &frame.scene.sections {
            if let Some(button) = &section.add_button
                && button.enabled
            {
                targets.push(button.target.clone());
            }
            for row in &section.rows {
                targets.push(HitTarget::Row(row.id.clone()));
                if let Some(b) = &row.button
                    && b.enabled
                {
                    targets.push(b.target.clone());
                }
            }
            if section.disclosure.is_some() {
                targets.push(HitTarget::Disclosure(section.provider.clone()));
            }
            for row in &section.disabled_rows {
                targets.push(HitTarget::Row(row.id.clone()));
                if let Some(b) = &row.button
                    && b.enabled
                {
                    targets.push(b.target.clone());
                }
            }
        }
        if let Some(empty) = &frame.scene.empty {
            targets.extend(
                empty
                    .buttons
                    .iter()
                    .filter(|b| b.enabled)
                    .map(|b| b.target.clone()),
            );
        }
        targets.extend(
            frame
                .scene
                .footer
                .buttons
                .iter()
                .filter(|b| b.enabled)
                .map(|b| b.target.clone()),
        );
    }
    if matches!(key, 0x09 | 0x26 | 0x28 | 0x24 | 0x23) {
        let list: Vec<_> = targets
            .iter()
            .filter(|&t| {
                key == 0x09
                    || modal
                    || if matches!(key, 0x24 | 0x23) {
                        matches!(t, HitTarget::Row(_))
                    } else {
                        matches!(t, HitTarget::Row(_) | HitTarget::Disclosure(_))
                    }
            })
            .cloned()
            .collect();
        if list.is_empty() {
            return true;
        }
        let nav_current = if key != 0x09 {
            current.as_ref().map(|t| {
                if let HitTarget::Inline { id, .. } = t {
                    HitTarget::Row(id.clone())
                } else {
                    t.clone()
                }
            })
        } else {
            current.clone()
        };
        let position = nav_current
            .as_ref()
            .and_then(|t| list.iter().position(|a| a == t));
        let backwards = key == 0x26
            || (key == 0x09
                && unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x10) } < 0);
        let index = match key {
            0x24 => 0,
            0x23 => list.len() - 1,
            _ => position.map_or(if backwards { list.len() - 1 } else { 0 }, |i| {
                if backwards {
                    (i + list.len() - 1) % list.len()
                } else {
                    (i + 1) % list.len()
                }
            }),
        };
        focus_target(hwnd, list[index].clone());
        return true;
    }
    if let Some(HitTarget::Disclosure(provider)) = &current
        && matches!(key, 0x25 | 0x27)
    {
        set_disclosure(provider, key == 0x27);
        unsafe {
            resize_flyout(hwnd);
        }
        redraw_now(hwnd);
        return true;
    }
    if matches!(key, 0x0d | 0x20 | 0x79 | 0x5d) {
        if let Some(target) = current
            && targets.contains(&target)
        {
            activate_hit(hwnd, target);
        }
        return true;
    }
    false
}
fn element_name(frame: &PaintedFrame, target: &HitTarget) -> String {
    match target {
        HitTarget::Row(id) => row_view(&frame.view, id)
            .map(|r| r.accessible_name.clone())
            .unwrap_or_default(),
        HitTarget::Inline { id, .. } => row_view(&frame.view, id)
            .and_then(|r| r.action.as_ref())
            .map(|a| a.label.to_owned())
            .unwrap_or_default(),
        HitTarget::Disclosure(p) => frame
            .view
            .sections
            .iter()
            .find(|s| &s.provider == p)
            .and_then(|s| s.disclosure.clone())
            .unwrap_or_default(),
        HitTarget::Footer(a) => i18n::text(match a {
            FooterAction::Add => "계정 추가",
            FooterAction::Settings => "설정",
            FooterAction::Quit => "종료",
        })
        .into_owned(),
        HitTarget::AddProvider(p) => {
            i18n::format("{} 계정 추가", &[v2::provider_label(p).to_owned()])
        }
        HitTarget::Menu { .. } => {
            if let Some(item) = frame
                .scene
                .popup
                .as_ref()
                .and_then(|p| p.items.iter().find(|i| &i.target == target))
            {
                format!(
                    "{}{}{}",
                    item.text,
                    item.checked
                        .map(|b| i18n::text(if b { " · 켜짐" } else { " · 꺼짐" }))
                        .unwrap_or_default(),
                    item.detail
                        .as_ref()
                        .map(|s| format!(" · {s}"))
                        .unwrap_or_default()
                )
            } else if let Some(button) = frame
                .scene
                .dialog
                .as_ref()
                .and_then(|d| d.buttons.iter().find(|b| &b.target == target))
            {
                button.label.clone()
            } else {
                frame
                    .scene
                    .sections
                    .iter()
                    .flat_map(|s| s.rows.iter().chain(&s.disabled_rows))
                    .filter_map(|r| r.reset_credit_action.as_ref())
                    .find(|b| &b.target == target)
                    .map(|b| b.label.clone())
                    .unwrap_or_default()
            }
        }
        HitTarget::TakeoverNext | HitTarget::TakeoverCommit => frame
            .scene
            .dialog
            .as_ref()
            .and_then(|d| d.buttons.iter().find(|b| &b.target == target))
            .map(|b| b.label.clone())
            .unwrap_or_default(),
        HitTarget::CodexLogin(action) => frame
            .scene
            .dialog
            .as_ref()
            .and_then(|d| {
                d.buttons
                    .iter()
                    .find(|b| b.target == HitTarget::CodexLogin(*action))
            })
            .map(|b| b.label.clone())
            .unwrap_or_default(),
        HitTarget::ConfirmResetCredit(_) => i18n::text("사용 확인…").into_owned(),
        HitTarget::SelectResetCredit { .. } => frame
            .scene
            .popup
            .as_ref()
            .and_then(|p| p.items.iter().find(|i| &i.target == target))
            .map(|i| format!("{} {}", i.text, i.detail.as_deref().unwrap_or_default()))
            .unwrap_or_default(),
        HitTarget::ConfirmCredits(_) => i18n::text("크레딧 사용").into_owned(),
        HitTarget::ConfirmDelete(_) => i18n::text("계정 삭제").into_owned(),
        HitTarget::CancelDialog | HitTarget::LoginCancel => frame
            .scene
            .dialog
            .as_ref()
            .and_then(|d| d.buttons.iter().find(|b| &b.target == target))
            .map_or_else(|| i18n::text("취소").into_owned(), |b| b.label.clone()),
        HitTarget::LoginCopy => i18n::text(if login_retry_state(frame.state.as_deref()) {
            "다시 시도"
        } else {
            "주소 복사"
        })
        .into_owned(),
        HitTarget::LoginOpen => i18n::text("브라우저 열기").into_owned(),
        _ => String::new(),
    }
}
fn physical(rect: qb_tray::Rect, origin: POINT, scale: f64) -> [f64; 4] {
    [
        origin.x as f64 + rect.left as f64 * scale,
        origin.y as f64 + rect.top as f64 * scale,
        (rect.right - rect.left).max(0.) as f64 * scale,
        (rect.bottom - rect.top).max(0.) as f64 * scale,
    ]
}
fn stable_id(key: String) -> i32 {
    INPUT.with(|i| {
        let mut i = i.borrow_mut();
        if let Some(id) = i.ids.get(&key) {
            return *id;
        }
        i.next_id = i.next_id.checked_add(1).expect("UIA identity exhausted");
        let id = i.next_id;
        i.ids.insert(key, id);
        id
    })
}
fn login_copy_ready(state: Option<&str>) -> bool {
    state.is_some_and(|s| login_buttons(s, login_url_state()).copy)
}
// Opening needs the validated URL; after expiry or failure only retry remains.
fn login_open_ready(state: Option<&str>) -> bool {
    state.is_some_and(|s| login_buttons(s, login_url_state()).open)
}
// Necessary native-domain checks, before the provider's complete nonfocus
// snapshot comparison. Never resolve an old ticket against a changed action map.
fn same_action_frame(previous: &PaintedFrame, next: &PaintedFrame) -> bool {
    previous.owner == next.owner
        && previous.state == next.state
        && previous.revision == next.revision
        && previous.login_generation == next.login_generation
        && previous.pending_cancel == next.pending_cancel
        && previous.pixels == next.pixels
        && previous.dpi == next.dpi
        && previous.offset == next.offset
        && previous.actions == next.actions
        && previous.elements == next.elements
        && previous.scene.rect == next.scene.rect
        && previous.scene.list == next.scene.list
        && previous.scene.offset == next.scene.offset
        && previous.scene.core_ok == next.scene.core_ok
        && previous.scene.targets.len() == next.scene.targets.len()
        && previous
            .scene
            .targets
            .iter()
            .zip(&next.scene.targets)
            .all(|(a, b)| a.target == b.target && a.rect == b.rect && a.enabled == b.enabled)
}

fn pending_cancel_context(
    frame: &PaintedFrame,
    origin: POINT,
    elements: &[accessibility::Element],
) -> Option<accessibility::PendingCancelContext> {
    if frame.state.as_deref() != Some("codex-login") {
        return None;
    }
    let flow = frame.pending_cancel.clone()?;
    if codex_login_flow()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending_cancel(elapsed())
        .as_ref()
        != Some(&flow)
    {
        return None;
    }
    let id = frame
        .elements
        .iter()
        .find(|(_, target)| *target == HitTarget::CodexLogin(LoginAction::Cancel))?
        .0;
    let mut element = elements.iter().find(|e| e.id == id && e.enabled)?.clone();
    element.focused = false;
    let expires_at = STARTED
        .get_or_init(Instant::now)
        .checked_add(flow.deadline)?;
    Some(accessibility::PendingCancelContext {
        flow,
        owner: frame.owner,
        view: frame.state.clone()?,
        pixels: frame.pixels,
        dpi: frame.dpi,
        offset: frame.offset,
        root_bounds: physical(frame.scene.rect, origin, frame.dpi as f64 / 96.),
        element,
        expires_at,
    })
}

// Presentation revision/countdown text do not authorize Cancel. Exact session
// authority is checked separately under Flow's mutex, after these host checks.
fn pending_cancel_host_matches(
    context: &accessibility::PendingCancelContext,
    frame: &PaintedFrame,
    owner_view: (usize, Option<&str>),
    pixels: (u32, u32),
    dpi: u32,
    origin: POINT,
    offset: f32,
) -> bool {
    let (owner, state) = owner_view;
    if state != Some("codex-login")
        || state != Some(context.view.as_str())
        || owner != context.owner
        || frame.owner != owner
        || frame.state.as_deref() != state
        || frame.pending_cancel.as_ref() != Some(&context.flow)
        || frame.pixels != pixels
        || pixels != context.pixels
        || frame.dpi != dpi
        || dpi != context.dpi
        || frame.offset != offset
        || offset != context.offset
    {
        return false;
    }
    let target = HitTarget::CodexLogin(LoginAction::Cancel);
    frame
        .elements
        .iter()
        .any(|(id, t)| *id == context.element.id && *t == target)
        && context.element.enabled
        && context.element.kind == accessibility::Kind::Button
        && context.element.action.and_then(|i| frame.actions.get(i)) == Some(&target)
        && element_name(frame, &target) == context.element.name
        && frame.scene.targets.iter().any(|h| {
            h.enabled
                && h.target == target
                && physical(h.rect, origin, dpi as f64 / 96.) == context.element.bounds
        })
        && physical(frame.scene.rect, origin, dpi as f64 / 96.) == context.root_bounds
}

fn consume_pending_cancel(hwnd: HWND, context: accessibility::PendingCancelContext) -> bool {
    if !unsafe { IsWindowVisible(hwnd).as_bool() } {
        return false;
    }
    let Some(frame) = PAINTED.with(|slot| slot.borrow().clone()) else {
        return false;
    };
    let mut client = RECT::default();
    let mut origin = POINT::default();
    unsafe {
        if GetClientRect(hwnd, &mut client).is_err()
            || !windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut origin).as_bool()
        {
            return false;
        }
    }
    let pixels = client_pixel_size(client);
    let view = view_state().lock().unwrap_or_else(|e| e.into_inner());
    if !pending_cancel_host_matches(
        &context,
        &frame,
        (view.owner(), view.as_deref()),
        (pixels.width, pixels.height),
        dpi::effective(hwnd),
        origin,
        VIEWPORT.with(|v| v.borrow().offset),
    ) {
        return false;
    }
    // Do not unlock and dispatch the generic Cancel action: Completed can keep
    // this generation. Validate all live flow facts and mutate under one guard.
    let mut flow = codex_login_flow().lock().unwrap_or_else(|e| e.into_inner());
    flow.cancel_pending(&context.flow, elapsed())
}

fn publish_accessibility(hwnd: HWND, frame: &mut PaintedFrame) {
    use accessibility::{Element, Kind, Snapshot};
    let mut origin = POINT::default();
    unsafe {
        if !windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut origin).as_bool() {
            return;
        }
    }
    let scale = frame.dpi as f64 / 96.;
    let mut elements = Vec::new();
    if let Some(d) = frame.scene.dialog.as_ref()
        && let Some(body) = &d.takeover_body
    {
        elements.push(Element {
            parent: None,
            id: stable_id("takeover:body".into()),
            name: d
                .login_card
                .as_ref()
                .and_then(|card| card.code.as_ref())
                .map_or_else(|| body.clone(), |code| format!("{code}\n{body}")),
            kind: Kind::Text,
            bounds: physical(d.body, origin, scale),
            enabled: true,
            action: None,
            focusable: false,
            focused: false,
            value: None,
            selected: None,
            expanded: None,
        });
    }
    for (index, (rect, summary)) in frame
        .scene
        .header
        .summaries
        .iter()
        .zip(&frame.view.summaries)
        .enumerate()
    {
        elements.push(Element {
            parent: None,
            id: stable_id(format!("summary:{index}")),
            name: summary.accessible_name.clone(),
            kind: Kind::Text,
            bounds: physical(*rect, origin, scale),
            enabled: true,
            action: None,
            focusable: false,
            focused: false,
            value: None,
            selected: None,
            expanded: None,
        });
    }
    if frame.scene.popup.is_none() && frame.scene.dialog.is_none() && frame.scene.login.is_none() {
        for boxrow in frame
            .scene
            .sections
            .iter()
            .flat_map(|s| s.rows.iter().chain(&s.disabled_rows))
        {
            if let Some(rect) = boxrow
                .outside_note
                .and_then(|r| qb_tray::v2_geometry::intersection(r, frame.scene.list))
                && let Some(note) =
                    row_view(&frame.view, &boxrow.id).and_then(|row| row.outside_note.as_ref())
            {
                elements.push(Element {
                    parent: None,
                    id: stable_id(format!("outside-used:{}", boxrow.id)),
                    name: note.clone(),
                    kind: Kind::Text,
                    bounds: physical(rect, origin, scale),
                    enabled: true,
                    action: None,
                    focusable: false,
                    focused: false,
                    value: None,
                    selected: None,
                    expanded: None,
                });
            }
        }
    }
    if let Some(login) = frame.scene.login.as_ref()
        && let Some(state) = frame.state.as_deref().filter(|s| s.starts_with("login:"))
    {
        elements.push(Element {
            parent: None,
            id: stable_id("login:status".into()),
            name: i18n::text(legacy_login_view(state).message).into_owned(),
            kind: Kind::Text,
            bounds: physical(login.status, origin, scale),
            enabled: true,
            action: None,
            focusable: false,
            focused: false,
            value: None,
            selected: None,
            expanded: None,
        });
    }
    let focus = INPUT.with(|i| i.borrow().focus.clone());
    for h in &frame.scene.targets {
        if matches!(h.target, HitTarget::Blocked | HitTarget::DismissOverlay) {
            continue;
        }
        let id = stable_id(format!("target:{:?}", h.target));
        let index = frame.actions.len();
        frame.actions.push(h.target.clone());
        frame.elements.push((id, h.target.clone()));
        let enabled = h.enabled
            && (!matches!(h.target, HitTarget::LoginCopy)
                || login_copy_ready(frame.state.as_deref()))
            && (!matches!(h.target, HitTarget::LoginOpen)
                || login_open_ready(frame.state.as_deref()));
        let checked = frame.scene.popup.as_ref().and_then(|p| {
            p.items
                .iter()
                .find(|i| i.target == h.target)
                .and_then(|i| i.checked)
        });
        elements.push(Element {
            parent: None,
            id,
            name: element_name(frame, &h.target),
            kind: if matches!(h.target, HitTarget::Row(_)) {
                Kind::Row
            } else if checked.is_some() {
                Kind::Checkbox
            } else {
                Kind::Button
            },
            bounds: physical(h.rect, origin, scale),
            enabled,
            action: Some(index),
            focusable: enabled,
            focused: enabled && focus.as_ref() == Some(&h.target),
            value: None,
            selected: checked,
            expanded: None,
        });
    }
    let pending_cancel = pending_cancel_context(frame, origin, &elements);
    UIA.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = accessibility::create_root_provider(hwnd.0 as isize).ok();
        }
        if let Some(root) = slot.as_ref() {
            let snapshot = Snapshot {
                automation_id: "quota-baton.flyout",
                name: "quota-baton".into(),
                bounds: physical(frame.scene.rect, origin, scale),
                elements,
            };
            let reused = PAINTED.with(|slot| {
                let previous = slot.borrow();
                let previous = previous.as_ref()?;
                if !same_action_frame(previous, frame) {
                    return None;
                }
                let prepared = accessibility::prepare_snapshot(snapshot.clone()).ok()?;
                let reused = if let Some(context) = pending_cancel.as_ref() {
                    root.republish_pending_cancel_focus_prepared(
                        &prepared,
                        previous.epoch,
                        context.clone(),
                    )
                } else {
                    root.republish_focus_prepared(&prepared, previous.epoch)
                }
                .ok()?;
                if reused { Some(previous.epoch) } else { None }
            });
            if let Some(epoch) = reused {
                frame.epoch = epoch;
            } else if let Some(context) = pending_cancel {
                let _ = root.publish_pending_cancel(snapshot, frame.epoch, context);
            } else {
                let _ = root.publish(snapshot, frame.epoch);
            }
        }
    });
}
fn disconnect_accessibility() {
    UIA.with(|slot| {
        if let Some(root) = slot.borrow_mut().take() {
            let _ = root.disconnect_before_destroy();
        }
    });
}

// Synthetic shell failure is available only in an explicitly isolated native gate.
#[cfg(all(debug_assertions, feature = "testkit"))]
mod login_browser_fixture {
    pub(super) fn fail() -> bool {
        [
            "QB_TRAY_TEST_NO_BROWSER",
            "QB_TRAY_TEST_NO_CLIPBOARD",
            "QB_TRAY_TEST_BROWSER_FAIL",
        ]
        .iter()
        .all(|name| std::env::var(name).ok().as_deref() == Some("1"))
    }
}
#[cfg(not(all(debug_assertions, feature = "testkit")))]
mod login_browser_fixture {
    pub(super) fn fail() -> bool {
        false
    }
}
fn open_login_browser(url: &str) -> std::io::Result<()> {
    if login_browser_fixture::fail() {
        return Err(std::io::Error::other("synthetic browser launch failure"));
    }
    if std::env::var_os("QB_TRAY_TEST_NO_BROWSER").is_some() {
        return Ok(());
    }
    open_browser(url)
}

fn open_browser(url: &str) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            window: *mut c_void,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show: i32,
        ) -> *mut c_void;
    }
    let operation: Vec<u16> = "open\0".encode_utf16().collect();
    let file: Vec<u16> = std::ffi::OsStr::new(url)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
        )
    };
    if result as isize <= 32 {
        Err(std::io::Error::other("브라우저를 열지 못했습니다."))
    } else {
        Ok(())
    }
}

#[allow(unsafe_op_in_unsafe_fn)]
unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        // While the quit confirmation is open, an icon click brings it forward
        // instead of toggling the list or opening another window.
        TRAY_MESSAGE
            if matches!(
                lparam.0 as u32,
                WM_LBUTTONUP
                    | WM_RBUTTONUP
                    | windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDBLCLK
            ) && quit_confirm::bring_to_front() =>
        {
            LRESULT(0)
        }
        TRAY_MESSAGE
            if lparam.0 as u32 == windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDBLCLK =>
        {
            *DOUBLE_CLICK_RELEASE
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(
                Instant::now()
                    + std::time::Duration::from_millis(unsafe { GetDoubleClickTime() } as u64),
            );
            open_dashboard(hwnd);
            LRESULT(0)
        }
        TRAY_MESSAGE if lparam.0 as u32 == WM_LBUTTONUP || lparam.0 as u32 == WM_RBUTTONUP => {
            let suppressed = DOUBLE_CLICK_RELEASE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if lparam.0 as u32 == WM_LBUTTONUP
                && suppressed.is_some_and(|until| Instant::now() <= until)
            {
                return LRESULT(0);
            }
            if IsWindowVisible(hwnd).as_bool() {
                set_view(None);
                let _ = ShowWindow(hwnd, SW_HIDE);
                return LRESULT(0);
            }
            if !FIXTURE_MODE.load(Ordering::Relaxed) {
                update_status(SUPERVISE_ENABLED.load(Ordering::Relaxed), Some(hwnd));
            }
            refresh_theme(hwnd, true);
            position_flyout(hwnd);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetForegroundWindow(hwnd);
            LRESULT(0)
        }
        TRAY_MESSAGE
            if matches!(
                lparam.0 as u32,
                NIN_BALLOONHIDE | NIN_BALLOONTIMEOUT | NIN_BALLOONUSERCLICK
            ) =>
        {
            let target = notices().lock().unwrap_or_else(|e| e.into_inner()).finish();
            let clicked = lparam.0 as u32 == NIN_BALLOONUSERCLICK;
            if clicked && quit_confirm::bring_to_front() {
                return LRESULT(0);
            }
            if clicked && target == Some(notices::Target::ResetAutomation) {
                open_reset_automation(hwnd);
            } else if clicked && target.is_some() {
                let state = match target {
                    Some(notices::Target::Account(id))
                        if model()
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .0
                            .iter()
                            .any(|row| row.id == id) =>
                    {
                        let view = projected();
                        {
                            let mut session = session().lock().unwrap_or_else(|e| e.into_inner());
                            if !session.open {
                                session.show(&view);
                            } else {
                                session.update(&view);
                            }
                            if let Some(provider) = session
                                .slots
                                .iter()
                                .find(|s| s.id == id && s.disabled_on_open)
                                .map(|s| s.provider.clone())
                            {
                                session.expansion.insert(provider, true);
                            }
                        }
                        INPUT.with(|i| i.borrow_mut().reveal = Some(id));
                        None
                    }
                    _ => None,
                };
                VIEWPORT.with(|v| v.borrow_mut().offset = 0.);
                set_view(state);
                position_flyout(hwnd);
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                let _ = SetForegroundWindow(hwnd);
                redraw_now(hwnd);
            }
            flush_notices(hwnd);
            LRESULT(0)
        }
        DASHBOARD_HANDOFF => {
            dashboard_handoff(hwnd);
            LRESULT(0)
        }
        windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDOWN
            if IsWindowVisible(hwnd).as_bool() =>
        {
            let (x, y) = point_from_lparam(lparam);
            let target = hit_target(hwnd, x, y);
            let ticket = if let Some(HitTarget::CodexLogin(action)) = &target {
                Some(LoginPointerPress {
                    action: *action,
                    generation: codex_login_flow()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .generation,
                })
            } else {
                None
            };
            INPUT.with(|i| {
                let mut i = i.borrow_mut();
                i.pressed = target;
                i.login_pointer_held = ticket.is_some();
                i.login_press = ticket;
            });
            redraw_now(hwnd);
            LRESULT(0)
        }
        windows::Win32::UI::WindowsAndMessaging::WM_CANCELMODE
        | windows::Win32::UI::WindowsAndMessaging::WM_CAPTURECHANGED => {
            INPUT.with(|i| {
                let mut i = i.borrow_mut();
                i.pressed = None;
                i.login_press = None;
            });
            redraw_now(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONUP if IsWindowVisible(hwnd).as_bool() => {
            let (login_held, ticket) = INPUT.with(|i| {
                let mut i = i.borrow_mut();
                i.pressed = None;
                i.pointer_mode = true;
                i.focus_visible = false;
                let held = i.login_pointer_held;
                i.login_pointer_held = false;
                (held, i.login_press.take())
            });
            let (x, y) = point_from_lparam(lparam);
            let target = hit_target(hwnd, x, y);
            let released_login = match &target {
                Some(HitTarget::CodexLogin(action)) => Some(*action),
                _ => None,
            };
            if login_held || released_login.is_some() {
                let generation = codex_login_flow()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .generation;
                if !ticket
                    .zip(released_login)
                    .is_some_and(|(press, action)| press.matches(action, generation))
                {
                    redraw_now(hwnd);
                    return LRESULT(0);
                }
            }
            if let Some(target) = target {
                activate_hit(hwnd, target);
            } else if painted_frame(hwnd).is_some() {
                set_view(None);
                resize_flyout(hwnd);
                redraw_now(hwnd);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP if IsWindowVisible(hwnd).as_bool() => {
            INPUT.with(|i| {
                let mut i = i.borrow_mut();
                i.pointer_mode = true;
                i.focus_visible = false;
            });
            let (x, y) = point_from_lparam(lparam);
            if let Some(HitTarget::Row(id) | HitTarget::Inline { id, .. }) = hit_target(hwnd, x, y)
            {
                set_view(Some(format!("menu:{id}:0")));
                resize_flyout(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, true);
            } else {
                set_view(None);
                let _ = InvalidateRect(Some(hwnd), None, true);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE if IsWindowVisible(hwnd).as_bool() => {
            let mut tracking = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                ..Default::default()
            };
            let _ = TrackMouseEvent(&mut tracking);
            let (x, y) = point_from_lparam(lparam);
            hover_pointer(hwnd, x, y);
            let cursor = if hit_target(hwnd, x, y).is_some() {
                LoadCursorW(None, IDC_HAND)
            } else {
                LoadCursorW(None, IDC_ARROW)
            };
            if let Ok(cursor) = cursor {
                let _ = SetCursor(Some(cursor));
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE_MESSAGE => {
            INPUT.with(|i| {
                let mut i = i.borrow_mut();
                i.hover = None;
                i.pointer_mode = false;
                i.pressed = None;
                i.tooltip = None;
                i.since = None;
            });
            redraw_now(hwnd);
            let _ = SetCursor(LoadCursorW(None, IDC_ARROW).ok());
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            if std::env::var_os("QB_TRAY_TEST_KEEP_OPEN").is_none()
                && view_state()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_none()
            {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL if IsWindowVisible(hwnd).as_bool() => {
            #[cfg(feature = "testkit")]
            let perf_received = flyout_perf::start();
            let delta = ((wparam.0 >> 16) as u16 as i16) as f32;
            if let Some(frame) = painted_frame(hwnd) {
                if let Some(popup) = frame.scene.popup {
                    INPUT.with(|i| {
                        let mut i = i.borrow_mut();
                        i.popup_offset = (i.popup_offset - delta / 120. * 48.).clamp(
                            0.,
                            (popup.content_height - (popup.clip.bottom - popup.clip.top)).max(0.),
                        );
                    });
                } else if let Some(d) = frame.scene.dialog.filter(|d| d.takeover_body.is_some()) {
                    INPUT.with(|i| {
                        let mut i = i.borrow_mut();
                        i.popup_offset = (i.popup_offset - delta / 120. * 48.)
                            .clamp(0., (d.body_height - geometry::h(d.body)).max(0.));
                    });
                } else {
                    VIEWPORT.with(|slot| slot.borrow_mut().wheel_delta(delta, 72.));
                }
            }
            #[cfg(feature = "testkit")]
            VIEWPORT.with(|v| {
                let v = v.borrow();
                flyout_perf::wheel(perf_received, delta, v.offset, v.max_offset());
            });
            redraw_now(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN if repeated_activation(wparam.0 as u32, lparam.0) => LRESULT(0),
        WM_KEYDOWN if keyboard(hwnd, wparam.0 as u32) => LRESULT(0),
        windows::Win32::UI::WindowsAndMessaging::WM_SYSKEYDOWN
            if repeated_activation(wparam.0 as u32, lparam.0) =>
        {
            LRESULT(0)
        }
        windows::Win32::UI::WindowsAndMessaging::WM_SYSKEYDOWN
            if wparam.0 == 0x79 && keyboard(hwnd, 0x79) =>
        {
            LRESULT(0)
        }
        // Alt+F4 and every other user close gesture hide the list. The tray
        // keeps running; only a bare WM_CLOSE exits (see the WM_CLOSE arm).
        windows::Win32::UI::WindowsAndMessaging::WM_SYSCOMMAND
        | windows::Win32::UI::WindowsAndMessaging::WM_SYSKEYDOWN
            if dashboard_window::window_logic::flyout_close(message, wparam.0)
                == dashboard_window::window_logic::FlyoutClose::Hide =>
        {
            set_view(None);
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        windows::Win32::UI::WindowsAndMessaging::WM_GETOBJECT => {
            if painted_frame(hwnd).is_some()
                && let Some(result) = UIA.with(|p| {
                    p.borrow()
                        .as_ref()
                        .and_then(|p| p.handle_wm_getobject(wparam, lparam))
                })
            {
                return result;
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        accessibility::WM_UIA_PENDING_CANCEL => {
            let context = UIA.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .and_then(|root| root.take_pending_cancel(wparam, lparam).ok().flatten())
            });
            if let Some(context) = context
                && consume_pending_cancel(hwnd, context)
            {
                invalidate_login_press();
                set_view(None);
                invalidate_model();
                resize_flyout(hwnd);
                redraw_now(hwnd);
            }
            LRESULT(0)
        }
        accessibility::WM_UIA_INVOKE | accessibility::WM_UIA_FOCUS => {
            if let Some(frame) = painted_frame(hwnd)
                && lparam.0 > 0
                && lparam.0 as usize == frame.epoch
            {
                let target = if message == accessibility::WM_UIA_INVOKE {
                    frame.actions.get(wparam.0).cloned()
                } else {
                    frame
                        .elements
                        .iter()
                        .find(|(id, _)| *id as usize == wparam.0)
                        .map(|(_, t)| t.clone())
                };
                if let Some(target) = target
                    && frame
                        .scene
                        .targets
                        .iter()
                        .any(|h| h.enabled && h.target == target)
                {
                    if message == accessibility::WM_UIA_INVOKE {
                        activate_hit(hwnd, target);
                    } else {
                        focus_target(hwnd, target);
                    }
                }
            }
            LRESULT(0)
        }
        SHUTDOWN_FAILED => {
            // Fixed local copy only; no transport details, credentials, or bodies.
            let message: Vec<_> =
                i18n::text("코어를 종료하지 못했습니다. 트레이를 유지합니다. 다시 시도하세요.")
                    .encode_utf16()
                    .chain([0])
                    .collect();
            let _ = windows::Win32::UI::WindowsAndMessaging::MessageBoxW(
                Some(hwnd),
                PCWSTR(message.as_ptr()),
                w!("quota-baton"),
                windows::Win32::UI::WindowsAndMessaging::MB_OK
                    | windows::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
            );
            redraw_now(hwnd);
            LRESULT(0)
        }
        ACTION_DONE => {
            update_status(false, Some(hwnd));
            view_state()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .consume(wparam.0, lparam.0 != 0);
            resize_flyout(hwnd);
            let _ = InvalidateRect(Some(hwnd), None, true);
            LRESULT(0)
        }
        CORE_BURST_OBSERVED => {
            notices()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .burst(wparam.0 as u64, elapsed());
            flush_notices(hwnd);
            LRESULT(0)
        }
        CORE_RESTART_CONFIRMED => {
            notices()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .restarted(elapsed());
            flush_notices(hwnd);
            LRESULT(0)
        }
        SETTINGS_CHANGED => {
            use qb_tray::i18n::{self, UiLanguage};
            i18n::set_language(if wparam.0 == 1 {
                UiLanguage::En
            } else {
                UiLanguage::Ko
            });
            invalidate_model();
            refresh_theme(hwnd, true);
            LRESULT(0)
        }
        SETTINGS_RESET => {
            open_settings_request(hwnd, wparam.0);
            LRESULT(0)
        }
        PAID_STOP_FAILED => {
            set_view(Some(
                "error:API 키 사용을 중지하지 못했습니다. 설정에서 다시 확인하세요.".into(),
            ));
            redraw_now(hwnd);
            LRESULT(0)
        }
        SETTINGS_FAILED => {
            settings_failed(hwnd);
            LRESULT(0)
        }
        STATE_CHANGED => {
            sync_login_animation(hwnd, IsWindowVisible(hwnd).as_bool());
            resize_flyout(hwnd);
            flush_notices(hwnd);
            redraw_now(hwnd);
            LRESULT(0)
        }
        WM_SHOWWINDOW => {
            sync_login_animation(hwnd, wparam.0 != 0);
            if let Some(worker) = WORKER.get() {
                worker.visible(wparam.0 != 0);
            }
            #[cfg(all(debug_assertions, feature = "testkit"))]
            test_shell(hwnd, "visibility", None);
            if wparam.0 == 0 {
                invalidate_login_press();
                codex_login_flow()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .cancel(false);
                // Release the view guard before set_view takes it again.
                let takeover_open = view_state()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_deref()
                    .is_some_and(|s| s.starts_with("takeover-"));
                if takeover_open {
                    set_view(None);
                }
                disconnect_accessibility();
                session().lock().unwrap_or_else(|e| e.into_inner()).hide();
                INPUT.with(|i| {
                    let mut i = i.borrow_mut();
                    i.focus = None;
                    i.focus_visible = false;
                    i.hover = None;
                    i.pointer_mode = false;
                    i.pressed = None;
                    i.tooltip = None;
                    i.since = None;
                    i.popup_offset = 0.;
                    i.reveal_disclosure = None;
                });
                VIEWPORT.with(|v| v.borrow_mut().offset = 0.);
                RENDER_TARGET.with(|slot| *slot.borrow_mut() = None);
                VISIBLE_RENDERER.with(|slot| *slot.borrow_mut() = None);
                PAINTED.with(|slot| *slot.borrow_mut() = None);
            }
            // WM_SHOWWINDOW precedes the visibility change; publish after it.
            let _ = PostMessageW(Some(hwnd), STATE_CHANGED, WPARAM(0), LPARAM(0));
            LRESULT(0)
        }
        #[cfg(all(debug_assertions, feature = "testkit"))]
        message if message == WM_APP + 8 && wparam.0 == 0 && lparam.0 == 0 => {
            // Readiness only: no paths, config, credentials or I/O in this hook.
            LRESULT(if windows_takeover::synthetic_picker_ready() {
                0x5236
            } else {
                0
            })
        }
        #[cfg(all(debug_assertions, feature = "testkit"))]
        message if message == WM_APP + 6 && wparam.0 <= 1 => {
            crate::theme::set_test_dark(wparam.0 == 1);
            // WM_SETTINGCHANGE carries marshalled system-message parameters;
            // dispatch synchronously on this same UI thread (handler only queues I/O).
            let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                hwnd,
                WM_SETTINGCHANGE,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            );
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            refresh_theme(hwnd, false);
            flush_notices(hwnd);
            redraw_now(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if lparam.0 != 0 {
                let suggested = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    Default::default(),
                );
            }
            resize_flyout(hwnd);
            let _ = InvalidateRect(Some(hwnd), None, true);
            LRESULT(0)
        }
        WM_SIZE => {
            let mut client = RECT::default();
            if GetClientRect(hwnd, &mut client).is_ok() {
                RENDER_TARGET.with(|slot| {
                    if let Some(target) = slot.borrow().as_ref() {
                        let _ = resize_target(target, client_pixel_size(client));
                        let dpi = dpi::effective(hwnd) as f32;
                        target.SetDpi(dpi, dpi);
                        dpi::record_target(hwnd, target);
                    }
                });
            }
            let _ = InvalidateRect(Some(hwnd), None, true);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == 38 {
                if !FIXTURE_MODE.load(Ordering::Relaxed) {
                    reset_automation::tick();
                }
                return LRESULT(0);
            }
            if wparam.0 == LOGIN_ANIMATION_TIMER {
                let visible = IsWindowVisible(hwnd).as_bool();
                sync_login_animation(hwnd, visible);
                if LOGIN_ANIMATION_ACTIVE.with(|active| active.get()) {
                    redraw_now(hwnd);
                }
                return LRESULT(0);
            }
            if wparam.0 == 4 {
                let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(Some(hwnd), 4);
                redraw_now(hwnd);
            }
            if wparam.0 == 3 && IsWindowVisible(hwnd).as_bool() {
                // Refresh countdowns/error expiry and delayed tooltips without I/O.
                if view_state()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_deref()
                    == Some("codex-login")
                {
                    let phase = codex_login_flow()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .phase;
                    if login_timer_invalidates_model(phase) {
                        invalidate_model();
                    }
                }
                redraw_now(hwnd);
            }
            if wparam.0 == 1 {
                update_status(SUPERVISE_ENABLED.load(Ordering::Relaxed), Some(hwnd));
            }
            flush_notices(hwnd);
            LRESULT(0)
        }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut paint);
            let _ = paint_window(hwnd);
            let _ = EndPaint(hwnd, &paint);
            LRESULT(0)
        }
        windows::Win32::UI::WindowsAndMessaging::WM_NCDESTROY => {
            disconnect_accessibility();
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        // The programmatic exit: `install-with-rollback` `Close-Tray` posts a
        // bare WM_CLOSE, and so does a confirmed quit. Never change it to hide.
        WM_CLOSE => {
            invalidate_login_press();
            request_login_cleanup();
            if let Some(worker) = WORKER.get() {
                worker.quiesce();
            }
            advance_tray_close(hwnd);
            LRESULT(0)
        }
        LOGIN_CLOSE_DRAIN => {
            advance_tray_close(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            reset_automation::close();
            let _ = dashboard_window::close_now_on_ui_thread();
            sync_login_animation(hwnd, false);
            if let Some(worker) = WORKER.get() {
                worker.close();
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

struct UiApartment(std::marker::PhantomData<std::rc::Rc<()>>);
impl UiApartment {
    fn enter() -> Result<Self> {
        unsafe {
            windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            )
            .ok()?;
        }
        Ok(Self(std::marker::PhantomData))
    }
}
impl Drop for UiApartment {
    fn drop(&mut self) {
        disconnect_accessibility();
        RENDER_TARGET.with(|p| *p.borrow_mut() = None);
        VISIBLE_RENDERER.with(|p| *p.borrow_mut() = None);
        unsafe {
            windows::Win32::System::Com::CoUninitialize();
        }
    }
}
pub fn run(
    supervise: bool,
    open_flyout: bool,
    fixture: Option<PathBuf>,
    now: SystemTime,
) -> Result<()> {
    dpi::initialize(fixture.is_some())?;
    let _apartment = UiApartment::enter()?;
    #[cfg(feature = "testkit")]
    flyout_perf::init()?;
    SUPERVISE_ENABLED.store(supervise, Ordering::Relaxed);
    STARTED.get_or_init(Instant::now);
    DARK.store(false, Ordering::Release);
    if let Some(fixture) = fixture {
        let json = std::fs::read_to_string(fixture)?;
        let state: qb_tray::State = serde_json::from_str(&json)?;
        let rows = qb_tray::parse_state_at(&json, now)?;
        let snapshot: super::client::PresentationSnapshot = serde_json::from_str(&json)?;
        notices()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot(
                &snapshot,
                true,
                qb_tray::badge(&rows, true) != qb_tray::Badge::Normal,
                rows.len(),
                now,
                elapsed(),
            );
        *model().lock().unwrap_or_else(|e| e.into_inner()) = (rows, state.version, true);
        FIXTURE_MODE.store(true, Ordering::Relaxed);
    } else {
        FIXTURE_MODE.store(false, Ordering::Relaxed);
        // Worker starts once the HWND is ready; no admin I/O on the UI thread.
    }
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: WINDOW_CLASS,
            ..Default::default()
        };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            WINDOW_CLASS,
            w!("quota-baton"),
            WS_POPUP,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            360,
            298,
            None,
            Some(HMENU::default()),
            Some(instance),
            None::<*const c_void>,
        )?;
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const c_void,
            size_of_val(&corner) as u32,
        );
        apply_window_theme(hwnd, DARK.load(Ordering::Acquire));
        let presentation = notices()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .presentation();
        let size = icon_size(hwnd);
        let dark = DARK.load(Ordering::Acquire);
        let generated = NotifyIcon::new(size, dark, presentation.badge)?;
        let mut icon = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: TRAY_MESSAGE,
            hIcon: HICON(generated.as_raw()),
            ..Default::default()
        };
        icon.szTip = notices::shell_text(&presentation.tooltip);
        if !Shell_NotifyIconW(NIM_ADD, &icon).as_bool() {
            disconnect_accessibility();
            let _ = DestroyWindow(hwnd);
            anyhow::bail!("트레이 아이콘을 만들 수 없습니다");
        }
        SHELL_TOOLTIP.with(|slot| *slot.borrow_mut() = presentation.tooltip);
        SHELL_ICON
            .with(|slot| *slot.borrow_mut() = Some((size, dark, presentation.badge, generated)));
        if !FIXTURE_MODE.load(Ordering::Relaxed) {
            let worker = match tray_worker::Worker::start(hwnd.0 as isize, supervise) {
                Ok(worker) => worker,
                Err(error) => {
                    let _ = Shell_NotifyIconW(NIM_DELETE, &icon);
                    disconnect_accessibility();
                    let _ = DestroyWindow(hwnd);
                    return Err(error);
                }
            };
            if let Err(worker) = WORKER.set(worker) {
                // Outside all callbacks: even a failed installation owns a thread.
                worker.finish();
                let _ = Shell_NotifyIconW(NIM_DELETE, &icon);
                disconnect_accessibility();
                let _ = DestroyWindow(hwnd);
                anyhow::bail!("tray worker already started");
            }
        }
        refresh_theme(hwnd, true);
        // Replaying a captured flyout must never connect to the profile's admin API.
        if !FIXTURE_MODE.load(Ordering::Relaxed) {
            SetTimer(Some(hwnd), 38, 250, None);
        }
        SetTimer(Some(hwnd), 3, 1_000, None);
        SetTimer(Some(hwnd), 1, 60_000, None);
        SetTimer(Some(hwnd), 2, 10_000, None);
        if open_flyout {
            refresh_theme(hwnd, true);
            position_flyout(hwnd);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetForegroundWindow(hwnd);
        }
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            if reset_automation::preprocess(&message) {
                continue;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        if let Some(worker) = WORKER.get() {
            worker.close();
        }
        let _ = Shell_NotifyIconW(NIM_DELETE, &icon);
        SHELL_ICON.with(|slot| *slot.borrow_mut() = None);
        disconnect_accessibility();
        let destroyed = if IsWindow(Some(hwnd)).as_bool() {
            DestroyWindow(hwnd)
        } else {
            Ok(())
        };
        if let Some(worker) = WORKER.get() {
            worker.finish();
        }
        destroyed?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_page_requests_never_replace_a_sign_in_or_confirmation() {
        for view in [
            "add-menu",
            "takeover-providers",
            "settings",
            "menu:a:0",
            "error:x",
        ] {
            assert!(replaceable_view(view), "{view}");
        }
        for view in [
            "codex-login",
            "login:claude",
            "confirm-credits:a",
            "confirm-delete:a",
            "reset-credits:a",
        ] {
            assert!(!replaceable_view(view), "{view}");
        }
    }

    #[test]
    fn focus_epoch_reuse_requires_the_exact_native_action_domain() {
        let view = v2::project(r#"{"version":"test","accounts":[{"id":"focus-account","provider":"codex","user_state":"active","email":"sample@example.invalid","source":{"kind":"oauth"},"health":{"kind":"ready"}}]}"#, SystemTime::now()).unwrap();
        let scene = geometry::Scene::build(&view, geometry::Presentation::default(), 900.);
        let actions: Vec<_> = scene.targets.iter().map(|h| h.target.clone()).collect();
        assert!(actions.len() > 1);
        let previous = PaintedFrame {
            #[cfg(all(debug_assertions, feature = "testkit"))]
            tooltip_rect: None,
            view,
            scene,
            state: None,
            owner: 3,
            revision: 4,
            epoch: 6,
            login_generation: 8,
            pending_cancel: None,
            pixels: (360, 600),
            dpi: 96,
            offset: 0.,
            elements: actions
                .iter()
                .enumerate()
                .map(|(i, t)| (i as i32 + 1, t.clone()))
                .collect(),
            actions,
        };
        let mut repaint = previous.clone();
        repaint.epoch = 7; // Candidate publication epoch is not domain identity.
        assert!(same_action_frame(&previous, &repaint));
        type Change = (&'static str, fn(&mut PaintedFrame));
        let changes: &[Change] = &[
            ("owner", |f| f.owner += 1),
            ("revision", |f| f.revision += 1),
            ("state", |f| f.state = Some("menu:focus-account:0".into())),
            ("login generation", |f| f.login_generation += 1),
            ("rendered Pending authority", |f| {
                f.pending_cancel = Some(PendingCancel {
                    generation: 41,
                    id: "synthetic-session".into(),
                    method: LoginMethod::Device,
                    origin: None,
                    deadline: std::time::Duration::from_secs(1000),
                })
            }),
            ("pixels", |f| f.pixels.0 += 1),
            ("dpi", |f| f.dpi = 144),
            ("scroll", |f| f.offset = 1.),
            ("action order", |f| f.actions.swap(0, 1)),
            ("account target", |f| {
                f.actions[0] = HitTarget::Row("other-account".into())
            }),
            ("element identity", |f| f.elements[0].0 += 100),
            ("element target", |f| {
                f.elements[0].1 = HitTarget::Row("other-account".into())
            }),
            ("element order", |f| f.elements.swap(0, 1)),
            ("scene bounds", |f| f.scene.rect.bottom += 1.),
            ("list bounds", |f| f.scene.list.top += 1.),
            ("scene scroll", |f| f.scene.offset += 1.),
            ("health", |f| f.scene.core_ok = !f.scene.core_ok),
            ("hit geometry", |f| f.scene.targets[0].rect.left += 1.),
            ("hit enabled", |f| {
                f.scene.targets[0].enabled = !f.scene.targets[0].enabled
            }),
            ("hit target", |f| {
                f.scene.targets[0].target = HitTarget::Row("other-account".into())
            }),
            ("hit order", |f| f.scene.targets.swap(0, 1)),
            ("hit count", |f| {
                f.scene.targets.pop();
            }),
        ];
        for (name, change) in changes {
            let mut changed = repaint.clone();
            change(&mut changed);
            assert!(!same_action_frame(&previous, &changed), "{name}");
        }
    }

    #[test]
    fn pending_cancel_host_rechecks_owner_view_identity_and_physical_geometry() {
        let mut flow = CodexLoginFlow::default();
        flow.generation = 41;
        flow.phase = LoginPhase::Pending;
        flow.visible = true;
        flow.leased = true;
        flow.id = Some("synthetic-session".into());
        flow.method = Some(LoginMethod::Device);
        flow.origin = Some("synthetic-origin".into());
        flow.deadline = Some(std::time::Duration::from_secs(1000));

        let view = v2::project(r#"{"accounts":[]}"#, SystemTime::now()).unwrap();
        let scene = geometry::Scene::build(
            &view,
            geometry::Presentation {
                overlay: Overlay::CodexLogin(flow.card(std::time::Duration::ZERO)),
                ..Default::default()
            },
            900.,
        );
        let actions: Vec<_> = scene
            .targets
            .iter()
            .filter(|h| !matches!(h.target, HitTarget::Blocked | HitTarget::DismissOverlay))
            .map(|h| h.target.clone())
            .collect();
        let frame = PaintedFrame {
            #[cfg(all(debug_assertions, feature = "testkit"))]
            tooltip_rect: None,
            view,
            scene,
            state: Some("codex-login".into()),
            owner: 11,
            revision: 4,
            epoch: 6,
            login_generation: 7,
            pending_cancel: flow.pending_cancel(std::time::Duration::ZERO),
            pixels: (360, 600),
            dpi: 96,
            offset: 0.,
            elements: actions
                .iter()
                .enumerate()
                .map(|(i, t)| (i as i32 + 1, t.clone()))
                .collect(),
            actions,
        };
        let target = HitTarget::CodexLogin(LoginAction::Cancel);
        let index = frame.actions.iter().position(|t| *t == target).unwrap();
        let hit = frame
            .scene
            .targets
            .iter()
            .find(|h| h.target == target)
            .unwrap();
        let origin = POINT { x: 10, y: 20 };
        let context = accessibility::PendingCancelContext {
            flow: flow.pending_cancel(std::time::Duration::ZERO).unwrap(),
            owner: frame.owner,
            view: "codex-login".into(),
            pixels: frame.pixels,
            dpi: frame.dpi,
            offset: frame.offset,
            root_bounds: physical(frame.scene.rect, origin, 1.),
            element: accessibility::Element {
                id: frame.elements[index].0,
                parent: None,
                name: element_name(&frame, &target),
                kind: accessibility::Kind::Button,
                bounds: physical(hit.rect, origin, 1.),
                enabled: true,
                action: Some(index),
                focusable: true,
                focused: false,
                value: None,
                selected: None,
                expanded: None,
            },
            expires_at: Instant::now() + std::time::Duration::from_secs(1000),
        };
        let mut starting_frame = frame.clone();
        starting_frame.pending_cancel = None;
        assert!(flow.pending_cancel(std::time::Duration::ZERO).is_some());
        assert!(
            pending_cancel_context(
                &starting_frame,
                origin,
                std::slice::from_ref(&context.element)
            )
            .is_none()
        );
        let matches = |f: &PaintedFrame| {
            pending_cancel_host_matches(
                &context,
                f,
                (context.owner, Some("codex-login")),
                context.pixels,
                context.dpi,
                origin,
                context.offset,
            )
        };
        assert!(matches(&frame));
        let mut countdown = frame.clone();
        countdown.revision += 1;
        countdown.epoch += 1;
        assert!(
            matches(&countdown),
            "presentation changes do not replace Cancel authority"
        );
        type Change = (&'static str, fn(&mut PaintedFrame));
        let changes: &[Change] = &[
            ("owner", |f| f.owner += 1),
            ("view", |f| f.state = None),
            ("Starting frame", |f| f.pending_cancel = None),
            ("rendered flow generation", |f| {
                f.pending_cancel.as_mut().unwrap().generation += 1
            }),
            ("pixels", |f| f.pixels.0 += 1),
            ("dpi", |f| f.dpi = 144),
            ("scroll", |f| f.offset += 1.),
            ("root geometry", |f| f.scene.rect.left += 1.),
            ("Cancel identity", |f| {
                let (_, t) = f
                    .elements
                    .iter_mut()
                    .find(|(_, t)| *t == HitTarget::CodexLogin(LoginAction::Cancel))
                    .unwrap();
                *t = HitTarget::LoginCancel;
            }),
            ("Cancel action map", |f| {
                let t = f
                    .actions
                    .iter_mut()
                    .find(|t| **t == HitTarget::CodexLogin(LoginAction::Cancel))
                    .unwrap();
                *t = HitTarget::LoginCancel;
            }),
            ("Cancel enabled", |f| {
                f.scene
                    .targets
                    .iter_mut()
                    .find(|h| h.target == HitTarget::CodexLogin(LoginAction::Cancel))
                    .unwrap()
                    .enabled = false
            }),
            ("Cancel geometry", |f| {
                f.scene
                    .targets
                    .iter_mut()
                    .find(|h| h.target == HitTarget::CodexLogin(LoginAction::Cancel))
                    .unwrap()
                    .rect
                    .left += 1.
            }),
            ("Cancel name", |f| {
                f.scene
                    .dialog
                    .as_mut()
                    .unwrap()
                    .buttons
                    .iter_mut()
                    .find(|b| b.target == HitTarget::CodexLogin(LoginAction::Cancel))
                    .unwrap()
                    .label
                    .push('!')
            }),
        ];
        for (name, change) in changes {
            let mut changed = countdown.clone();
            change(&mut changed);
            assert!(!matches(&changed), "{name}");
        }
        assert!(!pending_cancel_host_matches(
            &context,
            &frame,
            (12, Some("codex-login")),
            context.pixels,
            context.dpi,
            origin,
            0.
        ));
        assert!(!pending_cancel_host_matches(
            &context,
            &frame,
            (11, None),
            context.pixels,
            context.dpi,
            origin,
            0.
        ));
        assert!(!pending_cancel_host_matches(
            &context,
            &frame,
            (11, Some("codex-login")),
            (361, 600),
            context.dpi,
            origin,
            0.
        ));
        assert!(!pending_cancel_host_matches(
            &context,
            &frame,
            (11, Some("codex-login")),
            context.pixels,
            144,
            origin,
            0.
        ));
        assert!(!pending_cancel_host_matches(
            &context,
            &frame,
            (11, Some("codex-login")),
            context.pixels,
            context.dpi,
            POINT { x: 11, y: 20 },
            0.
        ));
    }

    #[test]
    fn chooser_timer_keeps_the_retained_action_frame_domain() {
        let flow = CodexLoginFlow::default();
        let before = flow.card(std::time::Duration::ZERO);
        let after = flow.card(std::time::Duration::from_secs(1));
        assert_eq!(before, after);
        let view = v2::project(r#"{"accounts":[]}"#, SystemTime::now()).unwrap();
        let scene = geometry::Scene::build(
            &view,
            geometry::Presentation {
                overlay: Overlay::CodexLogin(before),
                ..Default::default()
            },
            900.,
        );
        assert!(
            scene
                .targets
                .iter()
                .any(|h| h.enabled && h.target == HitTarget::CodexLogin(LoginAction::Device))
        );
        let actions: Vec<_> = scene.targets.iter().map(|h| h.target.clone()).collect();
        let retained = PaintedFrame {
            #[cfg(all(debug_assertions, feature = "testkit"))]
            tooltip_rect: None,
            view,
            scene,
            state: Some("codex-login".into()),
            owner: 3,
            revision: 4,
            epoch: 6,
            login_generation: flow.generation,
            pending_cancel: None,
            pixels: (360, 600),
            dpi: 96,
            offset: 0.,
            elements: actions
                .iter()
                .enumerate()
                .map(|(i, t)| (i as i32 + 1, t.clone()))
                .collect(),
            actions,
        };
        let mut repaint = retained.clone();
        repaint.scene = geometry::Scene::build(
            &retained.view,
            geometry::Presentation {
                overlay: Overlay::CodexLogin(after),
                ..Default::default()
            },
            900.,
        );
        repaint.epoch += 1;
        // Counterexample: the former unconditional timer invalidation alone
        // rejects reuse despite the unchanged chooser card and hit geometry.
        repaint.revision += 1;
        assert!(!same_action_frame(&retained, &repaint));
        repaint.revision = retained.revision;
        if login_timer_invalidates_model(flow.phase) {
            repaint.revision += 1;
        }
        assert!(same_action_frame(&retained, &repaint));
        // Genuine invalidation still rejects this retained domain.
        repaint.revision += 1;
        assert!(!same_action_frame(&retained, &repaint));
    }

    #[test]
    fn login_timer_preserves_invalidation_for_every_other_phase() {
        assert!(!login_timer_invalidates_model(LoginPhase::Chooser));
        for phase in [
            LoginPhase::Starting,
            LoginPhase::Pending,
            LoginPhase::Cancelling,
            LoginPhase::Completed,
            LoginPhase::Failed,
            LoginPhase::Expired,
            LoginPhase::Cancelled,
            LoginPhase::Unknown,
        ] {
            assert!(login_timer_invalidates_model(phase));
        }
    }

    #[test]
    fn cancelled_login_generation_cannot_publish_a_late_completion() {
        let generation = *LOGIN_GENERATION.lock().unwrap_or_else(|e| e.into_inner());
        let mut view = view_ownership::ViewOwnership::default();
        let owner = view.set(Some("login:codex".into()));
        // The generation guard must reject even before cancellation changes the view owner.
        assert!(!with_current_login(generation.wrapping_sub(1), || {
            view.completion(owner, Some("error:late".into()));
        }));
        assert_eq!(view.as_deref(), Some("login:codex"));
        assert!(with_current_login(generation, || {
            view.completion(owner, Some("error:current".into()));
        }));
        assert_eq!(view.as_deref(), Some("error:current"));
    }

    #[test]
    fn render_target_size_is_the_current_client_rect() {
        for (width, height) in [(360, 192), (360, 412), (540, 700), (720, 552)] {
            let client = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            let pixels = client_pixel_size(client);
            assert_eq!((pixels.width, pixels.height), (width as u32, height as u32));
        }
    }
    #[test]
    fn state_adapter_uses_frozen_modal_and_login_variants() {
        assert_eq!(
            overlay(Some("menu:codex-id:3:pending")),
            Overlay::RowMenu("codex-id".into())
        );
        assert_eq!(
            overlay(Some("confirm-credits:codex-id")),
            Overlay::CreditsConfirm("codex-id".into())
        );
        assert_eq!(
            overlay(Some("confirm-delete:codex-id")),
            Overlay::DeleteConfirm("codex-id".into())
        );
        assert_eq!(
            overlay(Some("login:codex:expired")),
            Overlay::Login("codex".into())
        );
        assert_eq!(overlay(Some("settings")), Overlay::Settings);
    }
    #[test]
    fn native_accessibility_uses_physical_screen_bounds_and_stable_distinct_entities() {
        let r = qb_tray::Rect {
            left: 4.,
            top: 10.,
            right: 356.,
            bottom: 54.,
        };
        assert_eq!(
            physical(r, POINT { x: -1920, y: 100 }, 1.5),
            [-1914., 115., 528., 66.]
        );
        let row = stable_id("unrun-test:row:a".into());
        let button = stable_id("unrun-test:inline:a".into());
        assert_ne!(row, button);
        assert_eq!(stable_id("unrun-test:row:a".into()), row);
    }
    #[test]
    fn full_scene_row_button_precedence_and_offline_settings_use_the_same_targets() {
        let view=v2::project(r#"{"version":"test","pools":{"codex":{"eligible":0}},"accounts":[{"id":"native-test","provider":"codex","user_state":"active","email":"sample@example.invalid","source":{"kind":"oauth"},"health":{"kind":"cooling","reason":"quota","scope":"account","until":"2099-01-01T00:00:00Z"},"quota_credit_releasable":true,"credits":{"has_credits":true,"balance":12}}]}"#,SystemTime::now()).unwrap();
        let scene = geometry::Scene::build(&view, geometry::Presentation::default(), 900.);
        let row = scene.row("native-test").unwrap();
        assert_eq!(
            scene.hit_test(8., row.rect.top + 2.),
            Some(&HitTarget::Row("native-test".into()))
        );
        let b = row.button.as_ref().unwrap();
        assert_eq!(
            b.target,
            HitTarget::Inline {
                id: "native-test".into(),
                action: v2::ActionKind::AllowCredits
            }
        );
        assert_eq!(
            scene.hit_test(
                (b.hit.left + b.hit.right) / 2.,
                (b.hit.top + b.hit.bottom) / 2.
            ),
            Some(&b.target)
        );
        let offline = geometry::Scene::build(
            &view,
            geometry::Presentation {
                core_ok: false,
                overlay: Overlay::Settings,
                ..Default::default()
            },
            900.,
        );
        assert!(offline.targets.iter().any(|h| matches!(
            h.target,
            HitTarget::Menu {
                action: MenuAction::OpenSettings,
                ..
            }
        ) && !h.enabled));
        let config = offline
            .targets
            .iter()
            .find(|h| {
                matches!(
                    h.target,
                    HitTarget::Menu {
                        action: MenuAction::OpenConfig,
                        ..
                    }
                )
            })
            .unwrap();
        assert!(config.enabled);
    }
    #[test]
    fn only_the_requested_checkbox_label_becomes_pending() {
        let view = v2::project(
            r#"{"pools":{"codex":{"eligible":1}},"accounts":[{"id":"synthetic-checkbox","provider":"codex","user_state":"active","source":"oauth","health":{"kind":"ready"}}]}"#,
            SystemTime::now(),
        ).unwrap();
        let mut scene = geometry::Scene::build(
            &view,
            geometry::Presentation {
                overlay: Overlay::RowMenu("synthetic-checkbox".into()),
                ..Default::default()
            },
            900.,
        );
        let mut pending = Session::default();
        let ticket = pending.begin("synthetic-checkbox").unwrap();
        assert!(pending.tag_action(&ticket, "credits"));
        pending_toggle_labels(&mut scene, &pending);
        let items = &scene.popup.unwrap().items;
        for (action, expected) in [
            (MenuAction::ToggleCredits, "변경 중…"),
            (MenuAction::ToggleDrain, "새 대화 받지 않기"),
        ] {
            let item = items
                .iter()
                .find(|item| {
                    matches!(
                        &item.target, HitTarget::Menu { action: actual, .. } if actual == &action
                    )
                })
                .unwrap();
            assert_eq!(item.text, expected);
        }
    }
    #[test]
    fn r13_crowded_menu_hint_uses_visible_info_rect() {
        let view = v2::project(
            &serde_json::json!({"accounts":[{
                "id":"crowded", "provider":"codex", "user_state":"active",
                "active_sessions":5, "spread_threshold":5
            }]})
            .to_string(),
            SystemTime::now(),
        )
        .unwrap();
        let scene = geometry::Scene::build(
            &view,
            geometry::Presentation {
                overlay: geometry::Overlay::RowMenu("crowded".into()),
                ..Default::default()
            },
            900.,
        );
        let popup = scene.popup.as_ref().unwrap();
        let sessions_line = &row_view(&view, "crowded").unwrap().menu.sessions_line;
        let line = popup
            .info
            .iter()
            .find(|i| &i.text == sessions_line && i.tooltip.is_some())
            .unwrap();
        let x = line.rect.right - 1.;
        let y = (line.rect.top + line.rect.bottom) / 2.;
        let hint = tooltip_content(&view, &scene, x, y).unwrap();
        assert_eq!(
            hint.0,
            "분산 기준 5개에 도달해 새 세션은 다른 계정을 우선합니다. 제한이 아니며 세션은 계속 받습니다."
        );
        assert_eq!(hint.1, line.rect);
        assert!(tooltip_content(&view, &scene, x, popup.clip.bottom + 1.).is_none());
        assert!(tooltip_content(&view, &scene, x, line.rect.bottom).is_none());
    }
    #[test]
    fn credit_marker_hover_matches_each_window_and_groups_nearby_expiries() {
        let now = v2::timestamp("2026-12-12T12:00:00Z").unwrap();
        let grants:Vec<_> = ["13:00", "13:01", "16:00"].iter().enumerate().map(|(i,time)|serde_json::json!({
            "id":format!("private-{i}"), "status":"available","reset_type":"codex_rate_limits",
            "expires_at":{"type":"at","at":format!("2026-12-12T{time}:00Z")}
        })).collect();
        let input = serde_json::json!({"pools":{"codex":{"eligible":1}},"accounts":[{
            "id":"credit-tip","provider":"codex","user_state":"active","pool_eligible":true,
            "health":{"kind":"ready"},"windows":[
               {"name":"5h","used_pct":20,"reset_at":"2026-12-12T15:00:00Z"},
               {"name":"7d","used_pct":80,"reset_at":"2026-12-17T12:00:00Z"}],
            "reset_credits":{"state":"fresh","observed_at":now.to_rfc3339(),"available_count":3,"grants":grants}
        }]}).to_string();
        let view = v2::project(&input, now.into()).unwrap();
        let scene = geometry::Scene::build(&view, geometry::Presentation::default(), 900.);
        let lines = &scene.row("credit-tip").unwrap().usage_lines;
        assert_eq!(lines[0].credit_markers.len(), 1);
        assert_eq!(lines[1].credit_markers.len(), 2);
        for line in lines {
            for m in &line.credit_markers {
                let (tip, anchor) =
                    tooltip_content(&view, &scene, m.tick.left + 1., m.tick.top).unwrap();
                assert_eq!(tip, m.tooltip);
                assert_eq!(anchor, m.hit);
                assert!(!tip.contains("private-"));
            }
        }
        let first = &lines[0].credit_markers[0].tooltip;
        assert!(
            first.contains("66.7%") && first.contains("20%") && first.contains("66.3%"),
            "{first}"
        );
        let mut crowded: serde_json::Value = serde_json::from_str(&input).unwrap();
        let mut extra = crowded["accounts"][0].clone();
        extra["id"] = serde_json::json!("another-tip");
        crowded["accounts"].as_array_mut().unwrap().push(extra);
        let v = v2::project(&crowded.to_string(), now.into()).unwrap();
        let scrolled = geometry::Scene::build(
            &v,
            geometry::Presentation {
                offset: f32::MAX,
                ..Default::default()
            },
            420.,
        );
        assert!(scrolled.offset > 0.);
        let bar = scrolled
            .sections
            .iter()
            .flat_map(|s| &s.rows)
            .next_back()
            .unwrap()
            .usage_lines
            .last()
            .unwrap();
        let m = &bar.credit_markers[0];
        assert_eq!(m.tick.top, bar.bar.top - 2.);
        assert_eq!(
            tooltip_content(&v, &scrolled, m.tick.left + 1., m.tick.top)
                .unwrap()
                .0,
            m.tooltip
        );
        let mut marked = v.clone();
        let fraction = (m.tick.left + 1. - bar.bar.left) / (bar.bar.right - bar.bar.left);
        for row in marked.sections.iter_mut().flat_map(|s| &mut s.rows) {
            let Some(usage) = &mut row.usage else {
                continue;
            };
            if let Some(line) = usage.lines.last_mut() {
                line.window.goal = Some(qb_tray::weekly_goal::Pace {
                    fraction,
                    tooltip: "weekly goal".into(),
                });
            }
        }
        let shifted = geometry::Scene::build(
            &marked,
            geometry::Presentation {
                offset: f32::MAX,
                ..Default::default()
            },
            420.,
        );
        let tip = tooltip_content(&marked, &shifted, m.tick.left + 1., bar.bar.top - 2.)
            .unwrap()
            .0;
        assert!(tip.contains("weekly goal") && tip.contains(&m.tooltip));
        let later = v2::project(&input, (now + chrono::Duration::minutes(5)).into()).unwrap();
        let stale = geometry::Scene::build(&later, geometry::Presentation::default(), 900.);
        assert!(
            stale
                .row("credit-tip")
                .unwrap()
                .usage_lines
                .iter()
                .all(|l| l.credit_markers.is_empty())
        );
    }

    #[test]
    fn stationary_and_focused_tooltips_read_the_latest_snapshot() {
        let build = |used| {
            let view = v2::project(&serde_json::json!({
                "pools":{"codex":{"eligible":1}},"accounts":[{
                    "id":"synthetic-tip","provider":"codex","user_state":"active","pool_eligible":true,
                    "health":{"kind":"ready"},"windows":[{"name":"7d","used_pct":used,"reset_at":"2099-01-01T00:00:00Z"}]
                }]
            }).to_string(),SystemTime::now()).unwrap();
            let scene = geometry::Scene::build(&view, geometry::Presentation::default(), 900.);
            (view, scene)
        };
        let (old, old_scene) = build(25.);
        let (new, new_scene) = build(50.);
        let rect = old_scene.row("synthetic-tip").unwrap().usage.unwrap();
        let point = ((rect.left + rect.right) / 2., (rect.top + rect.bottom) / 2.);
        let old_hint = tooltip_content(&old, &old_scene, point.0, point.1).unwrap();
        let new_hint = tooltip_content(&new, &new_scene, point.0, point.1).unwrap();
        assert!(old_hint.0.contains("75% 남음"));
        assert!(new_hint.0.contains("50% 남음"));
        assert_eq!(old_hint.1, new_hint.1);
        let focus = HitTarget::Row("synthetic-tip".into());
        assert!(
            focus_tooltip(&new, &new_scene, Some(&focus))
                .unwrap()
                .0
                .contains("50% 남음")
        );
    }
    #[test]
    fn r21_healthy_tray_forecast_region_exposes_capacity_without_warning_or_layout_change() {
        for (language, estimate) in [
            (qb_tray::i18n::UiLanguage::Ko, "약 72만 토큰 남음 (추정)"),
            (
                qb_tray::i18n::UiLanguage::En,
                "about 720000 tokens remaining (estimate)",
            ),
        ] {
            qb_tray::i18n::with_language(language, || {
                let mut baseline = None;
                for capacity in [None, Some(720_000_u64)] {
                    let mut account = serde_json::json!({
                        "id":"sample-hover", "provider":"codex", "user_state":"active",
                        "pool_eligible":true, "health":{"kind":"ready"}, "source":"oauth",
                        "windows":[{"name":"5h","used_pct":20.,"reset_at":"2099-01-01T00:00:00Z"}]
                    });
                    if let Some(tokens) = capacity {
                        account["placement_capacity_tokens"] = serde_json::json!(tokens);
                    }
                    let view = v2::project(
                        &serde_json::json!({"accounts":[account]}).to_string(),
                        SystemTime::now(),
                    )
                    .unwrap();
                    let row = row_view(&view, "sample-hover").unwrap();
                    assert_eq!(row.state, v2::DisplayState::Ready);
                    assert!(!row.forecast_warning);
                    assert_eq!(row.raw.pool_eligible, Some(true));
                    let scene =
                        geometry::Scene::build(&view, geometry::Presentation::default(), 900.);
                    let bounds = scene
                        .row("sample-hover")
                        .unwrap()
                        .forecast
                        .expect("existing healthy forecast region");
                    let pointer = [
                        (bounds.left + bounds.right) / 2.,
                        (bounds.top + bounds.bottom) / 2.,
                    ];
                    let (text, hovered) =
                        tooltip_content(&view, &scene, pointer[0], pointer[1]).unwrap();
                    assert_eq!(hovered, bounds);
                    assert_eq!(text, row.forecast_tooltip);
                    if capacity.is_some() {
                        let (previous_bounds, lines, tooltip) = baseline.as_ref().unwrap();
                        assert_eq!(&bounds, previous_bounds);
                        assert_eq!(&row.forecast_lines, lines);
                        assert_eq!(text, format!("{tooltip} · {estimate}"));
                    } else {
                        assert!(!text.contains(estimate));
                        baseline = Some((bounds, row.forecast_lines.clone(), text));
                    }
                }
            });
        }
    }
    #[test]
    fn disclosure_click_inverts_the_painted_collapsed_default_without_a_manual_entry() {
        let view = v2::project(r#"{"pools":{"codex":{"eligible":0}},"accounts":[{"id":"off","provider":"codex","user_state":"disabled"}]}"#, SystemTime::now()).unwrap();
        let scene = geometry::Scene::build(&view, geometry::Presentation::default(), 900.);
        assert_eq!(
            disclosure_intent(&scene, v2::EXCLUDED_GROUP_KEY),
            Some(true)
        );
        let mut p = geometry::Presentation::default();
        p.expanded.insert(v2::EXCLUDED_GROUP_KEY.into(), true);
        let scene = geometry::Scene::build(&view, p, 900.);
        assert_eq!(
            disclosure_intent(&scene, v2::EXCLUDED_GROUP_KEY),
            Some(false)
        );
        assert_eq!(disclosure_intent(&scene, "missing"), None);
    }
    #[test]
    fn held_activation_cannot_confirm_a_new_dialog_but_navigation_can_repeat() {
        let repeated = 1isize << 30;
        for key in [0x0d, 0x20, 0x79, 0x5d] {
            assert!(!repeated_activation(key, 1));
            assert!(repeated_activation(key, repeated | 1));
        }
        for key in [0x09, 0x26, 0x28] {
            assert!(!repeated_activation(key, repeated | 1));
        }
    }
    #[test]
    fn delete_dialog_starts_on_cancel_and_credits_remains_explicit() {
        let view = v2::project(
            r#"{"accounts":[{"id":"delete-test","provider":"codex","user_state":"active"}]}"#,
            SystemTime::now(),
        )
        .unwrap();
        let scene = geometry::Scene::build(
            &view,
            geometry::Presentation {
                overlay: Overlay::DeleteConfirm("delete-test".into()),
                ..Default::default()
            },
            800.,
        );
        assert_eq!(modal_default_focus(&scene), Some(HitTarget::CancelDialog));
        let scene = geometry::Scene::build(
            &view,
            geometry::Presentation {
                overlay: Overlay::CreditsConfirm("delete-test".into()),
                ..Default::default()
            },
            800.,
        );
        assert_eq!(
            modal_default_focus(&scene),
            Some(HitTarget::ConfirmCredits("delete-test".into()))
        );
    }
    #[test]
    fn drain_intent_keeps_the_clicked_target_when_fresh_state_has_already_changed() {
        let view = |drain| {
            v2::project(&serde_json::json!({"accounts":[{"id":"drain-test","provider":"codex","user_state":"active","drain":drain}]}).to_string(),SystemTime::now()).unwrap()
        };
        for displayed in [false, true] {
            let intended = drain_intent(&view(displayed), "drain-test").unwrap();
            let fresh = view(!displayed);
            assert_eq!(row_view(&fresh, "drain-test").unwrap().raw.drain, intended);
            assert_eq!(intended, !displayed);
            assert_ne!(Some(intended), drain_intent(&fresh, "drain-test"));
        }
        assert_eq!(drain_intent(&view(false), "missing"), None);
    }
    #[test]
    fn shutdown_failure_restores_each_prior_mode_and_only_acceptance_closes() {
        for prior in [false, true] {
            assert_eq!(shutdown_outcome(prior, false), (prior, false));
            assert_eq!(shutdown_outcome(prior, true), (false, true));
        }
    }
    #[test]
    fn focused_offscreen_disclosure_is_revealed_inside_the_list() {
        let mut accounts:Vec<_>=(0..20).map(|n|serde_json::json!({"id":format!("row-{n:02}"),"provider":"codex","user_state":"active"})).collect();
        accounts.push(
            serde_json::json!({"id":"disabled-test","provider":"codex","user_state":"disabled"}),
        );
        let view = v2::project(
            &serde_json::json!({"accounts":accounts}).to_string(),
            SystemTime::now(),
        )
        .unwrap();
        let scene = geometry::Scene::build(&view, geometry::Presentation::default(), 400.);
        let target = HitTarget::Disclosure(v2::EXCLUDED_GROUP_KEY.into());
        let rect = reveal_bounds(&scene, &target).unwrap();
        assert!(rect.top >= scene.list.bottom);
        let scene = geometry::Scene::build(
            &view,
            geometry::Presentation {
                offset: reveal_offset(&scene, rect),
                ..Default::default()
            },
            400.,
        );
        let rect = reveal_bounds(&scene, &target).unwrap();
        assert!(rect.top >= scene.list.top && rect.bottom <= scene.list.bottom);
        assert_eq!(
            scene.hit_test((rect.left + rect.right) / 2., (rect.top + rect.bottom) / 2.),
            Some(&target)
        );
        assert_eq!(reveal_offset(&scene, rect), scene.offset);
    }
    #[test]
    fn login_animation_is_scoped_to_a_visible_login_panel() {
        for state in [
            None,
            Some("list"),
            Some("settings"),
            Some("login:codex"),
            Some("login:claude:failed"),
        ] {
            assert!(!login_animation_needed(false, state));
        }
        assert!(login_animation_needed(true, Some("login:codex")));
        assert!(!login_animation_needed(true, Some("list")));
    }
}

#[test]
fn r26_reset_credit_modal_always_defaults_to_cancel() {
    let view = v2::project("{\"accounts\":[]}", SystemTime::UNIX_EPOCH).unwrap();
    for ready in [true, false] {
        let scene = geometry::Scene::build(
            &view,
            geometry::Presentation {
                overlay: Overlay::ResetCredits {
                    id: "synthetic".into(),
                    body: "synthetic preview".into(),
                    ready,
                },
                ..Default::default()
            },
            800.,
        );
        assert_eq!(modal_default_focus(&scene), Some(HitTarget::CancelDialog));
    }
}

#[test]
fn r261_codex_chooser_and_prompt_default_to_cancel_and_escape_is_a_dismissal() {
    let view = v2::project("{\"accounts\":[]}", SystemTime::UNIX_EPOCH).unwrap();
    let mut flow = CodexLoginFlow::default();
    flow.chooser(Some("synthetic-account".into()));
    let scene = geometry::Scene::build(
        &view,
        geometry::Presentation {
            overlay: Overlay::CodexLogin(flow.card(elapsed())),
            ..Default::default()
        },
        480.,
    );
    assert_eq!(
        modal_default_focus(&scene),
        Some(HitTarget::CodexLogin(LoginAction::Cancel))
    );
    // Escape routes modal overlays through dismiss_overlay; hide independently calls cancel(false).
    assert!(!matches!(
        Overlay::CodexLogin(flow.card(elapsed())),
        Overlay::None | Overlay::Login(_)
    ));
    flow.cancel(false);
    assert!(flow.prompt.is_none() && flow.deadline.is_none());
}

#[test]
fn r27_zero_with_refusal_is_not_a_confirmed_no_credit_result() {
    use qb_proto::reset_credits::{ResetCreditInventory, ResetCreditRefusal, ResetCreditState};
    let mut inventory = ResetCreditInventory {
        state: ResetCreditState::Fresh,
        available_count: Some(0),
        refusal: None,
        ..Default::default()
    };
    assert!(reset_inventory_no_credits(&inventory));
    inventory.refusal = Some(ResetCreditRefusal::NoCredits);
    assert!(reset_inventory_no_credits(&inventory));
    inventory.refusal = Some(ResetCreditRefusal::Incomplete);
    assert!(
        !reset_inventory_no_credits(&inventory),
        "zero reported count does not erase refusal evidence"
    );
    inventory.refusal = None;
    inventory.state = ResetCreditState::Stale;
    assert!(!reset_inventory_no_credits(&inventory));
}

#[test]
fn r28_copy_polish_grant_list_focuses_recommended_choice_without_confirming() {
    let view = v2::project("{\"accounts\":[]}", SystemTime::UNIX_EPOCH).unwrap();
    for language in [i18n::UiLanguage::Ko, i18n::UiLanguage::En] {
        i18n::with_language(language, || {
            let scene = geometry::Scene::build(
                &view,
                geometry::Presentation {
                    overlay: Overlay::ResetCreditChoices {
                        id: "synthetic-account".into(),
                        rows: vec![geometry::ResetCreditChoice {
                            id: "hidden-grant".into(),
                            label: "Full".into(),
                            detail: "2".into(),
                            recommended: true,
                            enabled: true,
                        }],
                    },
                    ..Default::default()
                },
                480.,
            );
            assert_eq!(
                modal_default_focus(&scene),
                Some(HitTarget::SelectResetCredit {
                    id: "synthetic-account".into(),
                    grant_id: "hidden-grant".into(),
                })
            );
            assert!(
                scene
                    .targets
                    .iter()
                    .all(|h| !matches!(h.target, HitTarget::ConfirmResetCredit(_)))
            );
        });
    }
}

#[test]
fn r28_copy_polish_grant_list_focus_falls_back_to_cancel_without_usable_recommendation() {
    let view = v2::project("{\"accounts\":[]}", SystemTime::UNIX_EPOCH).unwrap();
    let scene = geometry::Scene::build(
        &view,
        geometry::Presentation {
            overlay: Overlay::ResetCreditChoices {
                id: "synthetic-account".into(),
                rows: vec![geometry::ResetCreditChoice {
                    id: "hidden-grant".into(),
                    label: "Full".into(),
                    detail: "Unavailable".into(),
                    recommended: true,
                    enabled: false,
                }],
            },
            ..Default::default()
        },
        480.,
    );
    assert_eq!(modal_default_focus(&scene), Some(HitTarget::CancelDialog));
}

#[test]
fn r28_copy_polish_checking_cancel_transitions_to_nonfirst_recommended_choice() {
    let view = v2::project("{\"accounts\":[]}", SystemTime::UNIX_EPOCH).unwrap();
    let checking = geometry::Scene::build(
        &view,
        geometry::Presentation {
            overlay: Overlay::ResetCreditStatus {
                id: "account-a".into(),
                body: "Checking".into(),
                retry: false,
            },
            ..Default::default()
        },
        480.,
    );
    let choices = geometry::Scene::build(
        &view,
        geometry::Presentation {
            overlay: Overlay::ResetCreditChoices {
                id: "account-a".into(),
                rows: vec![
                    geometry::ResetCreditChoice {
                        id: "full".into(),
                        label: "Full".into(),
                        detail: "Full scope".into(),
                        recommended: false,
                        enabled: true,
                    },
                    geometry::ResetCreditChoice {
                        id: "fable".into(),
                        label: "Fable".into(),
                        detail: "Model weekly".into(),
                        recommended: true,
                        enabled: true,
                    },
                ],
            },
            ..Default::default()
        },
        480.,
    );
    let cancel = HitTarget::CancelDialog;
    assert_eq!(modal_default_focus(&checking), Some(cancel.clone()));
    assert!(
        choices
            .targets
            .iter()
            .any(|hit| hit.enabled && hit.target == cancel),
        "old Cancel is still valid; invalid-focus repair alone cannot handle this transition"
    );
    assert!(
        matches!(&choices.popup.as_ref().unwrap().items[0].target, HitTarget::SelectResetCredit { grant_id, .. } if grant_id == "full")
    );
    assert_eq!(
        modal_focus_after_scene_change(Some(&checking), &choices, Some(&cancel)),
        Some(HitTarget::SelectResetCredit {
            id: "account-a".into(),
            grant_id: "fable".into()
        })
    );
}

#[test]
fn r28_copy_polish_unchanged_choices_keep_user_cancel_and_other_choice_focus() {
    let view = v2::project("{\"accounts\":[]}", SystemTime::UNIX_EPOCH).unwrap();
    let mut p = geometry::Presentation {
        overlay: Overlay::ResetCreditChoices {
            id: "account-a".into(),
            rows: vec![
                geometry::ResetCreditChoice {
                    id: "full".into(),
                    label: "Full".into(),
                    detail: "Full scope".into(),
                    recommended: false,
                    enabled: true,
                },
                geometry::ResetCreditChoice {
                    id: "fable".into(),
                    label: "Fable".into(),
                    detail: "Model weekly".into(),
                    recommended: true,
                    enabled: true,
                },
            ],
        },
        ..Default::default()
    };
    let previous = geometry::Scene::build(&view, p.clone(), 480.);
    if let Overlay::ResetCreditChoices { rows, .. } = &mut p.overlay {
        rows[1].detail = "A newer local expiry description".into();
    }
    let next = geometry::Scene::build(&view, p, 480.);
    assert!(!reset_choice_focus_context_changed(Some(&previous), &next));
    for current in [
        HitTarget::CancelDialog,
        HitTarget::SelectResetCredit {
            id: "account-a".into(),
            grant_id: "full".into(),
        },
    ] {
        assert_eq!(
            modal_focus_after_scene_change(Some(&previous), &next, Some(&current)),
            Some(current)
        );
    }
    let confirmation = geometry::Scene::build(
        &view,
        geometry::Presentation {
            overlay: Overlay::ResetCredits {
                id: "account-a".into(),
                body: "Confirm".into(),
                ready: true,
            },
            ..Default::default()
        },
        480.,
    );
    assert!(!reset_choice_focus_context_changed(
        Some(&next),
        &confirmation
    ));
    assert_eq!(
        modal_focus_after_scene_change(
            Some(&next),
            &confirmation,
            next.popup.as_ref().unwrap().preferred_focus.as_ref()
        ),
        Some(HitTarget::CancelDialog)
    );
}

#[test]
fn r28_copy_polish_new_account_or_choice_context_initializes_recommendation_once() {
    let view = v2::project("{\"accounts\":[]}", SystemTime::UNIX_EPOCH).unwrap();
    let p = geometry::Presentation {
        overlay: Overlay::ResetCreditChoices {
            id: "account-a".into(),
            rows: vec![
                geometry::ResetCreditChoice {
                    id: "full".into(),
                    label: "Full".into(),
                    detail: "Full scope".into(),
                    recommended: false,
                    enabled: true,
                },
                geometry::ResetCreditChoice {
                    id: "fable".into(),
                    label: "Fable".into(),
                    detail: "Model weekly".into(),
                    recommended: true,
                    enabled: true,
                },
            ],
        },
        ..Default::default()
    };
    let previous = geometry::Scene::build(&view, p.clone(), 480.);
    for change in ["account", "grant", "enabled", "recommendation"] {
        let mut next_p = p.clone();
        if let Overlay::ResetCreditChoices { id, rows } = &mut next_p.overlay {
            match change {
                "account" => *id = "account-b".into(),
                "grant" => rows[0].id = "different-full".into(),
                "enabled" => rows[0].enabled = false,
                "recommendation" => {
                    rows[0].recommended = true;
                    rows[1].recommended = false;
                }
                _ => unreachable!(),
            }
        }
        let next = geometry::Scene::build(&view, next_p, 480.);
        assert!(
            reset_choice_focus_context_changed(Some(&previous), &next),
            "{change}"
        );
        let expected = next.popup.as_ref().unwrap().preferred_focus.clone();
        assert_eq!(
            modal_focus_after_scene_change(Some(&previous), &next, Some(&HitTarget::CancelDialog)),
            expected,
            "{change}"
        );
        assert_eq!(
            modal_focus_after_scene_change(Some(&next), &next, Some(&HitTarget::CancelDialog)),
            Some(HitTarget::CancelDialog),
            "unchanged follow-up paint: {change}"
        );
    }
}
