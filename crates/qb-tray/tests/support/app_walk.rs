//! The app window as the user meets it: opened from the real tray, on a real
//! core with synthetic accounts. The page is watched over the debug port that
//! only this test asks for.
use super::*;
use qb_tray::app::{Route, link};
use std::io::{BufRead, BufReader};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_STYLE, GetWindowLongW, ICON_BIG, ICON_SMALL, IsIconic, IsWindowVisible, PostMessageW,
    SendMessageW, WM_CLOSE, WM_GETICON, WS_CAPTION,
};

struct Checks {
    out: PathBuf,
    rows: Vec<Value>,
}
impl Checks {
    fn new(name: &str) -> Result<Self> {
        let out = evidence()?.join(name);
        fs::create_dir_all(&out)?;
        Ok(Self { out, rows: vec![] })
    }
    fn need(&mut self, label: &str, pass: bool, seen: impl serde::Serialize) {
        let seen = json!(seen);
        println!("{} {label}  {seen}", if pass { "ok  " } else { "FAIL" });
        self.rows
            .push(json!({"label":label,"pass":pass,"seen":seen}));
        let _ = fs::write(
            self.out.join("checks.json"),
            serde_json::to_vec_pretty(&self.rows).unwrap(),
        );
    }
    fn end(self) -> Result<()> {
        let failed: Vec<_> = self.rows.iter().filter(|r| r["pass"] == false).collect();
        ensure!(failed.is_empty(), "failed: {failed:#?}");
        Ok(())
    }
}

/// Eyes on the page and on the processes. Dropping it ends the app window it
/// was watching, and nothing else.
struct Eyes {
    child: Child,
    to: std::process::ChildStdin,
    from: BufReader<std::process::ChildStdout>,
    app: Option<u32>,
}
impl Eyes {
    fn open() -> Result<Self> {
        let mut child = Command::new("python")
            .args(["-I", "-u", "-X", "utf8"])
            .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/app_window.py"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        Ok(Self {
            to: child.stdin.take().context("stdin")?,
            from: BufReader::new(child.stdout.take().context("stdout")?),
            child,
            app: None,
        })
    }
    fn ask(&mut self, what: Value) -> Result<Value> {
        writeln!(self.to, "{what}")?;
        self.to.flush()?;
        let mut line = String::new();
        self.from.read_line(&mut line)?;
        let answer: Value = serde_json::from_str(&line).context("helper answer")?;
        ensure!(answer.get("error").is_none(), "{what}: {}", answer["error"]);
        Ok(answer["value"].clone())
    }
    fn js(&mut self, code: &str) -> Result<Value> {
        self.ask(json!({"js":code}))
    }
    fn wait(&mut self, code: &str) -> bool {
        self.ask(json!({"wait":code})).is_ok_and(|v| v == true)
    }
    fn click(&mut self, what: &str) -> Result<()> {
        self.ask(json!({"click":what})).map(|_| ())
    }
    fn act(&mut self, op: &str, args: Value) -> Result<Value> {
        self.js(&format!("QB.api.act({},{args})", json!(op)))
    }
    /// Waits for the app window of this home and attaches to its page.
    fn attach(&mut self, live: &mut Live) -> Result<HWND> {
        let window = app_window(live)?;
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        self.app = Some(pid);
        self.ask(json!({"connect":live.debug}))?;
        ensure!(
            self.wait("document.documentElement.dataset.ready === '1'"),
            "page never showed its first state"
        );
        Ok(window)
    }
    fn went(&mut self, live: &mut Live, route: &Route) -> bool {
        live.started = Instant::now();
        self.wait(&format!(
            "JSON.stringify(QB.route) === JSON.stringify({route})"
        ))
    }
    fn tree(&mut self, pid: u32) -> Result<Value> {
        self.ask(json!({"tree":pid}))
    }
}
impl Drop for Eyes {
    fn drop(&mut self) {
        if let Some(pid) = self.app.take() {
            let _ = Command::new("taskkill")
                .args(["/F", "/PID", &pid.to_string()])
                .output();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const KEEP: &str = "#dialog .foot button >> nth=0";
const DISCARD: &str = "#dialog .foot button >> nth=1";

fn visible(pid: u32) -> Option<HWND> {
    let mut after = None;
    loop {
        let h = unsafe { FindWindowExW(None, after, None, None) }.ok()?;
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut owner)) };
        let framed = unsafe { GetWindowLongW(h, GWL_STYLE) } as u32 & WS_CAPTION.0 == WS_CAPTION.0;
        if owner == pid && framed && unsafe { IsWindowVisible(h).as_bool() } {
            return Some(h);
        }
        after = Some(h);
    }
}
fn app_window(live: &mut Live) -> Result<HWND> {
    let mut found = None;
    live.until(Duration::from_secs(20), "app window", |s| {
        found = link::app(&s.home).and_then(|h| {
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
            visible(pid)
        });
        Ok(found.is_some())
    })?;
    found.context("app window")
}
/// The tray hides when it opens the window; a click on its icon brings it back.
fn show_tray(live: &mut Live) -> Result<()> {
    live.started = Instant::now();
    live.overlay = g::Overlay::None;
    let h = live.hwnd()?;
    if !unsafe { IsWindowVisible(h).as_bool() } {
        send(h, WM_APP + 1, WPARAM(0), LPARAM(WM_LBUTTONUP as isize))?;
    }
    live.until(WAIT, "tray shown", |s| {
        let t = s.trace()?;
        Ok(unsafe { IsWindowVisible(h).as_bool() } && t["state"] == "list")
    })?;
    live.repaint()?;
    Ok(())
}
fn menu_of(live: &mut Live, id: &str) -> Result<()> {
    show_tray(live)?;
    live.click(
        g::Target::Row(id.into()),
        g::Overlay::RowMenu(id.into()),
        "menu",
    )
}
fn choose(live: &mut Live, id: &str, action: g::MenuAction) -> Result<()> {
    menu_of(live, id)?;
    live.hit(
        g::Target::Menu {
            id: Some(id.into()),
            action,
        },
        false,
    )
}
fn gone(live: &Live) -> bool {
    link::app(&live.home).is_none()
}

#[test]
#[ignore = "manual desktop walk: spawned synthetic core/tray/app and Python Playwright; run alone"]
fn app_window_from_the_tray() -> Result<()> {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let _dpi = Dpi::enter()?;
    let mut c = Checks::new("app-window")?;
    let mut live = Live::start("walk")?;
    let mut eyes = Eyes::open()?;
    let tray = live.tray.as_ref().context("tray")?.id();
    let before = eyes.tree(tray)?;

    // One click after the menu opens the account that was clicked.
    let mut window = HWND::default();
    for (n, name) in ["research-1", "research-2", "studio", "work"]
        .iter()
        .enumerate()
    {
        let id = live.ids[*name].clone();
        choose(&mut live, &id, g::MenuAction::OpenAccount)?;
        if n == 0 {
            window = eyes.attach(&mut live)?;
        }
        let ok = eyes.went(&mut live, &Route::account(&id));
        c.need(
            &format!("account settings opens {name}"),
            ok,
            eyes.js("QB.route")?["account"] == json!(id),
        );
        c.need(
            &format!("{name}: the same window"),
            app_window(&mut live)? == window,
            n,
        );
    }
    let url = eyes.js("location.href")?;
    c.need(
        "page is the bundled one",
        url == "http://qb.localhost/",
        &url,
    );
    // A hidden desktop has no foreground window. Whether the window comes to the
    // front of the user's own desktop is checked with the user, never here.
    let shown = !unsafe { IsIconic(window).as_bool() };
    c.need("window is shown, not minimized", shown, shown);
    let names = eyes.tree(tray)?;
    let strangers: Vec<_> = names
        .as_array()
        .context("tree")?
        .iter()
        .filter_map(|p| p["name"].as_str())
        .filter(|n| {
            ![
                "quota-baton-tray.exe",
                "quota-baton-app.exe",
                "msedgewebview2.exe",
            ]
            .contains(n)
        })
        .map(str::to_owned)
        .collect();
    c.need(
        "no browser or other program started",
        strangers.is_empty(),
        &strangers,
    );

    // What was typed stays while the tray sends the window elsewhere: the page
    // asks, and only the user's own "discard" loses it.
    let work = live.ids["work"].clone();
    let field = format!("[data-key=\"keep:{work}:5h\"]");
    let value = format!("document.querySelector({}).value", json!(field));
    eyes.ask(json!({"fill":field,"text":"17"}))?;
    show_tray(&mut live)?;
    live.hit(g::Target::Footer(g::FooterAction::Settings), false)?;
    let asked = eyes.wait("document.getElementById('dialog').open");
    eyes.click(KEEP)?;
    let kept = eyes.js(&value)?;
    c.need(
        "typed text survives a route from the tray",
        asked && kept == "17",
        &kept,
    );
    show_tray(&mut live)?;
    live.hit(g::Target::Footer(g::FooterAction::Settings), false)?;
    eyes.wait("document.getElementById('dialog').open");
    eyes.click(DISCARD)?;
    let ok = eyes.went(&mut live, &Route::settings());
    c.need("gear opens general settings", ok, eyes.js("QB.route")?);

    show_tray(&mut live)?;
    live.hit(g::Target::Dashboard, false)?;
    let ok = eyes.went(&mut live, &Route::dashboard());
    c.need("header opens the accounts", ok, eyes.js("QB.route")?);
    for (action, route) in [
        (g::MenuAction::AddPaid, Route::add_key()),
        (
            g::MenuAction::AddClaude,
            Route::add_subscription(Some(qb_tray::app::Provider::Claude)),
        ),
        (
            g::MenuAction::AddCodex,
            Route::add_subscription(Some(qb_tray::app::Provider::Codex)),
        ),
    ] {
        show_tray(&mut live)?;
        live.click(
            g::Target::Footer(g::FooterAction::Add),
            g::Overlay::Add,
            "add-menu",
        )?;
        live.hit(g::Target::Menu { id: None, action }, false)?;
        let ok = eyes.went(&mut live, &route);
        c.need(&format!("add menu: {route}"), ok, eyes.js("QB.route")?);
    }

    let talk = eyes.js("QB.state.conversations[0]?.id")?;
    let talk = talk.as_str().context("conversation")?.to_owned();
    show_tray(&mut live)?;
    live.switch_view(true)?;
    // The harness models the account list only, so the first row is pressed by its place.
    let hwnd = live.hwnd()?;
    mouse(
        hwnd,
        windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDOWN,
        120.,
        180.,
    )?;
    mouse(hwnd, WM_LBUTTONUP, 120., 180.)?;
    let route = Route::conversation(&talk);
    let ok = eyes.went(&mut live, &route);
    c.need(
        "a conversation row opens that conversation",
        ok,
        eyes.js("QB.route")?,
    );
    show_tray(&mut live)?;
    if live.trace()?["scene"]["conversation_home"] == true {
        live.switch_view(false)?;
    }
    let id = live.ids["studio"].clone();
    choose(&mut live, &id, g::MenuAction::Relogin)?;
    let ok = eyes.went(&mut live, &Route::relogin(&id));
    c.need("sign in again names the account", ok, eyes.js("QB.route")?);

    // Facts and changes: each reaches the core, and the page hears of others' changes.
    let state = eyes.js("QB.state")?;
    let text = state.to_string();
    let token = fs::read_to_string(live.home.join("admin.token"))?;
    c.need(
        "state arrives",
        state["accounts"].as_array().map(Vec::len) == Some(4),
        state["accounts"].as_array().map(Vec::len),
    );
    c.need(
        "no admin token in the page",
        !text.contains(token.trim()),
        "absent",
    );
    let one = live.ids["research-1"].clone();
    let reply = eyes.act(
        "reserve",
        json!({"id":one,"reserve_5h":30,"reserve_7d":5,"revision":state["revision"]}),
    )?;
    let core = live.account(&one)?["reserve_5h"].clone();
    c.need(
        "a reserve reaches the core",
        reply["ok"] == true && core == 30,
        json!([reply["ok"], reply["error"], core]),
    );
    live.api(
        "PATCH",
        &format!("/admin/v1/accounts/{one}"),
        Some(json!({"reserve_5h":22})),
    )?;
    live.started = Instant::now();
    let told = eyes.wait(&format!(
        "QB.state.accounts.find(a => a.id === '{one}').reserve_5h === 22"
    ));
    c.need("a change made elsewhere arrives by itself", told, told);
    let stale = eyes.act("placement", json!({"gate_weekly_pct":70,"revision":"old"}))?;
    c.need(
        "an old revision is refused",
        stale["ok"] == false,
        &stale["error"],
    );
    let refused = eyes.js(
        "fetch('/api',{method:'POST',headers:{'content-type':'text/plain'},body:'{\"op\":\"read\"}'}).then(r=>r.status)",
    )?;
    c.need(
        "a request of another kind is refused",
        refused == 403,
        &refused,
    );
    let out = eyes.js("fetch('http://127.0.0.1:1/').then(()=>'sent',e=>'blocked')")?;
    c.need("the page cannot call anything else", out == "blocked", &out);
    let ipc = eyes.js("window.__TAURI_INTERNALS__ ? window.__TAURI_INTERNALS__.invoke('plugin:event|listen',{}).then(()=>'open',()=>'closed') : 'none'")?;
    c.need("no general command bridge", ipc != "open", &ipc);

    // Theme and language: saved by the page, shown by the tray at once.
    show_tray(&mut live)?;
    for theme in ["dark", "light"] {
        let revision = eyes.act("read", json!({}))?["state"]["revision"].clone();
        let reply = eyes.act("display", json!({"theme":theme,"revision":revision}))?;
        live.started = Instant::now();
        let ok = live
            .until(WAIT, "tray theme", |s| {
                Ok(s.trace()?["dark"] == (theme == "dark"))
            })
            .is_ok();
        c.need(&format!("tray turns {theme}"), ok, &reply["error"]);
    }
    for language in ["en", "ko"] {
        let revision = eyes.act("read", json!({}))?["state"]["revision"].clone();
        let reply = eyes.act("display", json!({"language":language,"revision":revision}))?;
        live.started = Instant::now();
        let ok = live
            .until(WAIT, "tray language", |s| {
                let korean = s.trace()?["tooltip"]
                    .as_str()
                    .is_some_and(|t| t.chars().any(|c| ('가'..='힣').contains(&c)));
                Ok(korean == (language == "ko"))
            })
            .is_ok();
        c.need(
            &format!("tray speaks {language}"),
            ok,
            json!([reply["error"], live.trace()?["tooltip"]]),
        );
    }
    let icons = [ICON_SMALL, ICON_BIG].map(|kind| {
        unsafe { SendMessageW(window, WM_GETICON, Some(WPARAM(kind as usize)), None) }.0 != 0
    });
    c.need("the window has both icons", icons == [true; 2], icons);
    for (kind, file) in [("config", "file-launch.json"), ("logs", "launch.log")] {
        let _ = eyes.act("open_file", json!({"which":kind}))?;
        live.started = Instant::now();
        let ok = live
            .until(WAIT, kind, |s| Ok(s.home.join(file).exists()))
            .is_ok();
        c.need(&format!("{kind} opens through the tray"), ok, ok);
    }
    let _ = eyes.act("open_tray", json!({"which":"takeover"}))?;
    let ok = live
        .until(WAIT, "takeover", |s| {
            Ok(s.trace()?["state"] == "takeover-providers")
        })
        .is_ok();
    c.need("takeover opens in the tray", ok, ok);
    send(live.hwnd()?, WM_KEYDOWN, WPARAM(0x1b), LPARAM(0))?;

    // Closing asks about typed text; keeping it keeps the window.
    choose(&mut live, &work, g::MenuAction::OpenAccount)?;
    eyes.went(&mut live, &Route::account(&work));
    eyes.ask(json!({"fill":field,"text":"18"}))?;
    unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0))? };
    let asked = eyes.wait("document.getElementById('dialog').open");
    c.need(
        "closing asks about typed text",
        asked && !gone(&live),
        asked,
    );
    thread::sleep(Duration::from_millis(5200));
    live.started = Instant::now();
    eyes.click(KEEP)?;
    let kept = eyes.js(&value)?;
    c.need("keeping it keeps the window", kept == "18", &kept);
    eyes.click("[data-key=\"menu:settings\"]")?;
    eyes.click(DISCARD)?;
    thread::sleep(Duration::from_millis(300));
    close_and_check(&mut c, &mut live, &mut eyes, window, "closing")?;

    // Opened again it starts clean, and loses the core without losing the facts.
    let id = live.ids["studio"].clone();
    choose(&mut live, &id, g::MenuAction::OpenAccount)?;
    let window = eyes.attach(&mut live)?;
    let ok = eyes.went(&mut live, &Route::account(&id));
    c.need("opens again at the account", ok, ok);
    if let Some(mut core) = live.core.take() {
        core.kill()?;
        core.wait()?;
    }
    live.started = Instant::now();
    let lost = eyes
        .ask(json!({"wait":"!!document.querySelector('.banner.bad')","ms":20000}))
        .is_ok_and(|v| v == true);
    c.need("a stopped core is noticed", lost, lost);
    let kept = eyes.js("QB.state.accounts.length")?;
    c.need("the last facts stay", kept == 4, &kept);
    close_and_check(
        &mut c,
        &mut live,
        &mut eyes,
        window,
        "closing without the core",
    )?;
    let after = eyes.tree(tray)?;
    c.need(
        "tray memory after the window",
        true,
        json!({"before":before[0]["private_mb"],"after":after[0]["private_mb"]}),
    );
    c.end()
}

/// Closes the window; 5 seconds later none of its processes may be left.
fn close_and_check(
    c: &mut Checks,
    live: &mut Live,
    eyes: &mut Eyes,
    window: HWND,
    label: &str,
) -> Result<()> {
    let tree = eyes.tree(eyes.app.context("app")?)?;
    unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0))? };
    let at = Instant::now();
    live.started = at;
    let mut left = json!([]);
    while at.elapsed() < Duration::from_secs(5) {
        left = eyes.ask(json!({"alive":tree}))?;
        if left.as_array().is_some_and(Vec::is_empty) {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let clean = left.as_array().is_some_and(Vec::is_empty);
    if clean {
        eyes.app = None;
    }
    c.need(
        &format!("{label} leaves no process"),
        clean && gone(live),
        json!({"processes":tree.as_array().map(Vec::len),"left":left,"seconds":at.elapsed().as_secs_f32()}),
    );
    Ok(())
}
