use qb_tray::{
    app::{
        Host, LIMIT, Route, Shell, TrayRequest,
        geometry::{self, Geometry},
        link,
    },
    i18n::{self, UiLanguage},
    tray_icon::{pixels::Badge, win_icon::NotifyIcon},
};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tauri::{
    AppHandle, Manager, Theme, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
    http::{Method, Request, Response, StatusCode, header},
    webview::{Color, NewWindowResponse},
};
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HLOCAL, HWND, LPARAM, LRESULT,
            LocalFree, RECT, WPARAM,
        },
        Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO,
            MonitorFromRect, MonitorFromWindow,
        },
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::CreateDirectoryW,
        System::{LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
        UI::{
            HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI},
            Shell::ShellExecuteW,
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, GetWindowPlacement, HWND_MESSAGE, ICON_BIG,
                ICON_SMALL, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW, RegisterClassW,
                SW_SHOWMAXIMIZED, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
                SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WINDOWPLACEMENT, WM_COPYDATA,
                WM_SETICON, WNDCLASSW,
            },
        },
    },
    core::{HSTRING, PCWSTR, w},
};

const ORIGIN: &str = "http://qb.localhost";
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; \
    connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
/// A second close within this time closes even when the page does not answer.
const INSIST: Duration = Duration::from_secs(5);

#[derive(clap::Parser)]
#[command(name = "quota-baton-app", version = qb_core::BUILD_VERSION)]
struct Args {
    /// Where to open, as the tray writes it.
    #[arg(long, value_parser = |text: &str| Route::parse(text).ok_or("unknown screen"))]
    route: Option<Route>,
}

struct Window {
    home: PathBuf,
    app: OnceLock<AppHandle>,
    dirty: AtomicBool,
    closing: AtomicBool,
    asked: Mutex<Option<Instant>>,
}
static WINDOW: OnceLock<(Arc<Window>, Arc<Host>)> = OnceLock::new();

impl Window {
    fn view(&self) -> Option<WebviewWindow> {
        self.app.get()?.get_webview_window("main")
    }
    /// A fixed event name without data; the page then asks for what it needs.
    fn wake(&self, event: &'static str) {
        if let Some(view) = self.view() {
            let _ = view.eval(format!("dispatchEvent(new Event(\"{event}\"))"));
        }
    }
    fn come_forward(&self) {
        if let Some(view) = self.view() {
            let _ = view.unminimize();
            let _ = view.set_focus();
        }
    }
    /// Whether the window may close now, or the page asks about its input first.
    fn may_close(&self) -> bool {
        if self.closing.load(Ordering::Acquire) || !self.dirty.load(Ordering::Acquire) {
            return true;
        }
        let now = Instant::now();
        let mut asked = self.asked.lock().unwrap_or_else(|e| e.into_inner());
        let insisted = asked.is_some_and(|t| now - t < INSIST);
        *asked = Some(now);
        insisted
    }
}

impl Shell for Window {
    fn settings_changed(&self, english: bool) {
        link::tell_changed(&self.home, english);
        if let Some(view) = self.view() {
            let theme = look(&self.home).0;
            let _ = view.set_theme(theme);
            let window = view.clone();
            let _ = view.run_on_main_thread(move || dress(&window, theme));
        }
    }
    fn open_tray(&self, request: TrayRequest) -> bool {
        link::ask_tray(&self.home, request)
    }
    fn open_url(&self, url: &str) -> bool {
        let result = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                &HSTRING::from(url),
                None,
                None,
                SW_SHOWNORMAL,
            )
        };
        result.0 as usize > 32
    }
    fn unsaved(&self, dirty: bool) {
        self.dirty.store(dirty, Ordering::Release);
    }
    fn close(&self) {
        self.closing.store(true, Ordering::Release);
        if let Some(view) = self.view() {
            let _ = view.close();
        }
    }
}

/// The saved theme and the colour shown before the page has painted.
fn look(home: &Path) -> (Option<Theme>, UiLanguage) {
    let config = qb_core::config::Config::load(home).unwrap_or_default();
    let theme = match serde_json::json!(config.tray.theme).as_str() {
        Some("light") => Some(Theme::Light),
        Some("dark") => Some(Theme::Dark),
        _ => None,
    };
    (theme, config.ui.language)
}

fn complain(language: UiLanguage, ko: &str, en: &str) {
    let text = if language == UiLanguage::En { en } else { ko };
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            w!("quota-baton"),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}

pub fn main() -> ExitCode {
    let args = match <Args as clap::Parser>::try_parse() {
        Ok(args) => args,
        Err(error) if error.kind() == clap::error::ErrorKind::DisplayVersion => {
            return if error.print().is_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }
        // 임의의 실행 인자가 진단에 노출되지 않도록 기존 오류 처리를 유지한다.
        Err(_) => return ExitCode::FAILURE,
    };
    let route = args.route.unwrap_or_else(Route::dashboard);
    let Ok(home) = qb_core::home() else {
        return ExitCode::FAILURE;
    };
    let (theme, language) = look(&home);
    i18n::set_language(language);
    let _only = match Only::claim(&home) {
        Ok(Some(only)) => only,
        // Another start of the same home is running or about to show its window.
        Ok(None) => {
            return if link::deliver_soon(&home, &route, Duration::from_secs(10)) {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }
        Err(_) => return ExitCode::FAILURE,
    };
    let window = Arc::new(Window {
        home: home.clone(),
        app: OnceLock::new(),
        dirty: AtomicBool::new(false),
        closing: AtomicBool::new(false),
        asked: Mutex::new(None),
    });
    let host = Arc::new(Host::new(home.clone(), Some(route), window.clone()));
    if WINDOW.set((window.clone(), host.clone())).is_err() || listen(&home).is_err() {
        return ExitCode::FAILURE;
    }
    if tauri::webview_version().is_err() {
        complain(
            language,
            "창을 열려면 Microsoft Edge WebView2 런타임이 필요합니다.\n\nMicrosoft 사이트에서 'WebView2 Runtime'을 설치한 뒤 다시 열어 주세요. 트레이와 중계는 그대로 작동합니다.",
            "This window needs the Microsoft Edge WebView2 Runtime.\n\nInstall \"WebView2 Runtime\" from Microsoft's site, then open the window again. The tray and the relay keep working.",
        );
        return ExitCode::FAILURE;
    }
    qb_tray::weekly_goal::load(&home);
    if run(window, host, theme).is_err() {
        complain(
            language,
            "창을 열지 못했습니다. 잠시 후 트레이에서 다시 열어 주세요.",
            "The window could not be opened. Try again from the tray in a moment.",
        );
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// WebView2's own folder. The folders of the data home grant only their owner and pass
/// nothing on, while WebView2 adds a grant for its sandbox that does pass on. Inside such
/// a folder the user would lose access to what the sandbox creates, so this one passes
/// the owner's access on as well.
fn browser_folder(home: &Path) -> PathBuf {
    let folder = home.join("state").join("app-webview");
    let _ = qb_core::ensure_private_dir_all(&home.join("state"));
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;FA;;;OW)(A;OICIIO;FA;;;CO)"),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
        .is_ok()
        {
            // An existing folder stays as it is; without this one WebView2 creates its own.
            let _ = CreateDirectoryW(
                &HSTRING::from(folder.as_path()),
                Some(&SECURITY_ATTRIBUTES {
                    nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                    lpSecurityDescriptor: descriptor.0,
                    bInheritHandle: false.into(),
                }),
            );
            LocalFree(Some(HLOCAL(descriptor.0)));
        }
    }
    folder
}

fn run(window: Arc<Window>, host: Arc<Host>, theme: Option<Theme>) -> tauri::Result<()> {
    let api = host.clone();
    let shown = window.clone();
    tauri::Builder::default()
        .register_asynchronous_uri_scheme_protocol("qb", move |context, request, responder| {
            if request.uri().path() == "/api" {
                if !from_page(&request) {
                    return responder.respond(plain(StatusCode::FORBIDDEN));
                }
                let host = api.clone();
                tauri::async_runtime::spawn(async move {
                    let reply = host.api(request.into_body()).await;
                    responder.respond(answer("application/json", reply.to_string().into_bytes()));
                });
                return;
            }
            let asset = (request.method() == Method::GET)
                .then(|| {
                    context
                        .app_handle()
                        .asset_resolver()
                        .get(request.uri().path().to_owned())
                })
                .flatten();
            responder.respond(match asset {
                Some(asset) => answer(&asset.mime_type, asset.bytes),
                None => plain(StatusCode::NOT_FOUND),
            });
        })
        .setup(move |app| {
            let _ = shown.app.set(app.handle().clone());
            let dark = is_dark(theme);
            let view = WebviewWindowBuilder::new(
                app,
                "main",
                WebviewUrl::CustomProtocol("qb://localhost/".parse()?),
            )
            .title("quota-baton")
            .inner_size(1260., 900.)
            .min_inner_size(420., 480.)
            .visible(false)
            .theme(theme)
            .background_color(if dark {
                Color(24, 26, 30, 255)
            } else {
                Color(250, 250, 251, 255)
            })
            .data_directory(browser_folder(&shown.home))
            .incognito(true)
            .browser_extensions_enabled(false)
            .general_autofill_enabled(false)
            .zoom_hotkeys_enabled(true)
            .devtools(false)
            .on_navigation(|url| url.as_str().starts_with("http://qb.localhost/"))
            .on_new_window(|_, _| NewWindowResponse::Deny)
            .build()?;
            let frame = HWND(view.hwnd()?.0 as _);
            let maximized = place(frame, geometry::load(&shown.home));
            if maximized {
                view.maximize()?;
            }
            dress(&view, theme);
            view.show()?;
            view.set_focus()?;
            tauri::async_runtime::spawn(async move {
                host.watch(|| shown.wake("qb:changed")).await;
            });
            Ok(())
        })
        .on_window_event(move |view, event| {
            if let WindowEvent::ThemeChanged(_) = event
                && let Some(view) = window.view()
            {
                dress(&view, look(&window.home).0);
            }
            let WindowEvent::CloseRequested { api, .. } = event else {
                return;
            };
            if window.may_close() {
                if let Ok(frame) = view.hwnd()
                    && let Some(geometry) = placed(HWND(frame.0 as _))
                {
                    let _ = geometry::save(&window.home, geometry);
                }
            } else {
                api.prevent_close();
                window.wake("qb:close-request");
            }
        })
        .build(tauri::generate_context!())?
        .run(|_, _| {});
    Ok(())
}

/// Only the bundled page of this window may ask for anything.
fn from_page(request: &Request<Vec<u8>>) -> bool {
    let is = |name, value: &str| {
        request
            .headers()
            .get(name)
            .is_some_and(|v| v.as_bytes() == value.as_bytes())
    };
    request.method() == Method::POST
        && is(header::ORIGIN, ORIGIN)
        && is(header::CONTENT_TYPE, "application/json")
        && request.body().len() <= LIMIT + 1
}

fn answer(kind: &str, body: Vec<u8>) -> Response<Vec<u8>> {
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CONTENT_TYPE, kind),
        (header::CONTENT_SECURITY_POLICY, CSP),
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
    ] {
        if let Ok(value) = value.parse() {
            headers.insert(name, value);
        }
    }
    response
}
fn plain(status: StatusCode) -> Response<Vec<u8>> {
    let mut response = answer("text/plain", Vec::new());
    *response.status_mut() = status;
    response
}

fn is_dark(theme: Option<Theme>) -> bool {
    match theme {
        Some(theme) => theme == Theme::Dark,
        None => !system_is_light(w!("AppsUseLightTheme")),
    }
}

/// The caption icon sits on the window's own colour, the large one on the taskbar.
fn dress(view: &WebviewWindow, theme: Option<Theme>) {
    thread_local! {
        // The window borrows its icons, so they live until the next pair is set.
        static ICONS: RefCell<Option<[NotifyIcon; 2]>> = const { RefCell::new(None) };
    }
    let Ok(frame) = view.hwnd() else { return };
    let frame = HWND(frame.0 as _);
    let size = match unsafe { GetDpiForWindow(frame) }.max(96) {
        0..=108 => 16,
        109..=132 => 20,
        133..=168 => 24,
        _ => 32,
    };
    let taskbar_dark = !system_is_light(w!("SystemUsesLightTheme"));
    let (Ok(small), Ok(big)) = (
        NotifyIcon::new(size, is_dark(theme), Badge::Normal),
        NotifyIcon::new(32, taskbar_dark, Badge::Normal),
    ) else {
        return;
    };
    for (kind, icon) in [(ICON_SMALL, &small), (ICON_BIG, &big)] {
        unsafe {
            SendMessageW(
                frame,
                WM_SETICON,
                Some(WPARAM(kind as usize)),
                Some(LPARAM(icon.as_raw() as isize)),
            );
        }
    }
    ICONS.with(|kept| *kept.borrow_mut() = Some([small, big]));
}

fn system_is_light(name: PCWSTR) -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let mut value = 1u32;
    let mut size = 4;
    let _ = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            name,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut _ as *mut _),
            Some(&mut size),
        )
    };
    value != 0
}

/// Puts the window where it was, or in the middle of the screen the first time.
/// Returns whether it was maximized.
fn place(window: HWND, saved: Option<Geometry>) -> bool {
    unsafe {
        let old = saved.map(|g| RECT {
            left: g.left,
            top: g.top,
            right: g.left.saturating_add_unsigned(g.width),
            bottom: g.top.saturating_add_unsigned(g.height),
        });
        let monitor = old
            .map(|r| MonitorFromRect(&r, MONITOR_DEFAULTTONULL))
            .filter(|m| !m.is_invalid())
            .unwrap_or_else(|| MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST));
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (mut dpi, mut dpi_y) = (96, 96);
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return false;
        }
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
        let work = info.rcWork;
        let first = Geometry {
            left: 0,
            top: 0,
            width: 1276,
            height: 939,
            dpi: 96,
            maximized: false,
        };
        let Some(mut to) = saved
            .unwrap_or(first)
            .restore([work.left, work.top, work.right, work.bottom], dpi)
        else {
            return false;
        };
        if saved.is_none() {
            let (width, height) = (to[2] - to[0], to[3] - to[1]);
            to[0] = work.left + (work.right - work.left - width) / 2;
            to[1] = work.top + (work.bottom - work.top - height) / 2;
            to[2] = to[0] + width;
            to[3] = to[1] + height;
        }
        // Twice: the first move may change the DPI and with it the size.
        for _ in 0..2 {
            let _ = SetWindowPos(
                window,
                None,
                to[0],
                to[1],
                to[2] - to[0],
                to[3] - to[1],
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
    saved.is_some_and(|g| g.maximized)
}

fn placed(window: HWND) -> Option<Geometry> {
    let mut p = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(window, &mut p) }.ok()?;
    // Normal positions are relative to the work area, not to the screen.
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    unsafe { GetMonitorInfoW(monitor, &mut info) }.ok().ok()?;
    let r = p.rcNormalPosition;
    Some(Geometry {
        left: r.left + info.rcWork.left - info.rcMonitor.left,
        top: r.top + info.rcWork.top - info.rcMonitor.top,
        width: u32::try_from(r.right - r.left).ok()?,
        height: u32::try_from(r.bottom - r.top).ok()?,
        dpi: unsafe { GetDpiForWindow(window) }.max(48),
        maximized: p.showCmd == SW_SHOWMAXIMIZED.0 as u32,
    })
}

/// One window per data home and user session.
struct Only(HANDLE);
impl Only {
    fn claim(home: &Path) -> windows::core::Result<Option<Self>> {
        let name = HSTRING::from(format!("Local\\QuotaBatonApp-{:x}", link::home_mark(home)));
        unsafe {
            let handle = CreateMutexW(None, true, &name)?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return Ok(None);
            }
            Ok(Some(Self(handle)))
        }
    }
}
impl Drop for Only {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The message-only window that takes routes from the tray and later starts.
fn listen(home: &Path) -> windows::core::Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(on_message),
            hInstance: instance,
            lpszClassName: link::APP_CLASS,
            ..Default::default()
        };
        RegisterClassW(&class);
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            link::APP_CLASS,
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance),
            None,
        )?;
        link::mark(window, home)
    }
}

unsafe extern "system" fn on_message(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_COPYDATA {
        let route = unsafe { link::received(lparam) };
        return LRESULT(match (route, WINDOW.get()) {
            (Some(route), Some((window, host))) => {
                host.go(route);
                // Not from inside this call: the web view may be mid-event.
                tauri::async_runtime::spawn(async move {
                    window.wake("qb:route");
                    window.come_forward();
                });
                1
            }
            _ => 0,
        });
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}
