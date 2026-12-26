"""앱 창의 조작을 실제 창(WebView2), 실제 코어, 가짜 제공자로 끝까지 해 본다.

    python -I crates/qb-tray/tests/hidden_desktop.py python crates/qb-tray/tests/app_act.py [이름 …]

먼저 testkit 기능으로 빌드한다. 계정은 앱의 로그인으로 만들고, 집 폴더는 .work/app-act에 새로 만든다.
제공자에게는 아무것도 보내지 않는다: 코어의 주소는 모두 이 파일의 서버이고, 실제 주소로만 가는
Claude API 키 확인과 브라우저 열기는 부르지 않는다. 클립보드도 건드리지 않는다.
"""
import base64
import ctypes
import hashlib
import http.server
import json
import os
import re
import socket
import subprocess
import sys
import threading
import time
import traceback
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timedelta, timezone
from pathlib import Path

from playwright.sync_api import Error, sync_playwright

ROOT = Path(__file__).resolve().parents[3]
BIN = ROOT / "target/debug"
OUT = ROOT / ".work/app-act"
PEOPLE = [("claude", "alex@one.invalid"), ("codex", "alex@one.invalid"), ("claude", "dev@one.invalid"),
          ("claude", "Dev@two.invalid"), ("claude", "research-team-alpha@one.invalid"),
          ("claude", "research-team-beta@one.invalid"), ("claude", "minji.kim@one.invalid"), ("claude", "ops@one.invalid"),
          ("codex", "studio@one.invalid"), ("codex", "studio@two.invalid"), ("codex", "infra-long-name-tokyo@one.invalid"),
          ("codex", "infra-long-name-seoul@one.invalid"), ("codex", "work@one.invalid"), ("codex", "night@one.invalid")]
OPEN = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def desktop():
    u = ctypes.WinDLL("user32")
    u.GetThreadDesktop.restype = ctypes.c_void_p
    name = ctypes.create_unicode_buffer(128)
    u.GetUserObjectInformationW(ctypes.c_void_p(u.GetThreadDesktop(ctypes.windll.kernel32.GetCurrentThreadId())), 2, name, 256, None)
    return name.value


def ahead(**k):
    return (datetime.now(timezone.utc) + timedelta(**k)).strftime("%Y-%m-%dT%H:%M:%SZ")


class Fake:
    """로그인, 사용량, 리셋권, 모델 요청에 답하는 가짜 제공자."""

    def __init__(self):
        self.training, self.training_takes = {}, True
        self.next, self.people, self.resets, self.device, self.seen = None, {}, {}, None, []
        self.first, self.second = ahead(days=2, minutes=1), ahead(days=20)
        fake = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def answer(self):
                size = int(self.headers.get("content-length") or 0)
                body = self.rfile.read(size)
                path = self.path.split("?")[0]
                who = (self.headers.get("authorization") or "").removeprefix("Bearer ")
                fake.seen.append(f"{self.command} {path}")
                code, out, kind = fake.reply(self.command, path, who, body)
                data = out.encode() if isinstance(out, str) else json.dumps(out).encode()
                self.send_response(code)
                self.send_header("content-type", kind)
                self.send_header("content-length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            do_GET = do_POST = do_PATCH = answer

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.server.server_port
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def reply(self, method, path, who, body):
        ok = "application/json"
        if path == "/token":
            provider, email = self.next
            token = f"synthetic-access-{len(self.people)}"
            self.people[token] = (provider, email, len(self.people))
            claims = {"email": email, "https://api.openai.com/auth": {"chatgpt_account_id": f"org-{email}", "chatgpt_user_id": f"user-{email}", "chatgpt_plan_type": "plus"}}
            jwt = "e30." + base64.urlsafe_b64encode(json.dumps(claims).encode()).decode().rstrip("=") + ".synthetic"
            return 200, {"access_token": token, "refresh_token": f"refresh-{token}", "id_token": jwt, "expires_in": 36000}, ok
        if path.endswith("/usercode"):
            return 200, {"device_auth_id": "synthetic-device", "user_code": "DEMO-0000", "interval": "1", "expires_in": 900}, ok
        if path.endswith("/deviceauth/token"):
            if self.device == "failed":
                return 400, {"error": "access_denied"}, ok
            if self.device != "done":
                return 403, {}, ok
            verifier = "v" * 50
            return 200, {"authorization_code": "synthetic-code", "code_verifier": verifier,
                         "code_challenge": base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).decode().rstrip("=")}, ok
        if who not in self.people:
            return 404, {}, ok
        provider, email, n = self.people[who]
        if path.endswith("/profile"):
            return 200, {"account": {"uuid": f"user-{email}", "email": email}, "organization": {"uuid": f"org-{email}"}}, ok
        if path.endswith("/account/settings"):
            if method == "PATCH" and self.training_takes:
                self.training[email] = json.loads(body)["grove_enabled"]
            return 200, {"grove_enabled": self.training.get(email), "grove_updated_at": "2025-09-07T00:00:00Z"}, ok
        if path.endswith("/rate-limit-reset-credits"):
            left = 2 - self.resets.get(email, 0)
            rows = [{"id": i, "reset_type": "codex_rate_limits", "status": s, "granted_at": "2026-12-01T00:00:00Z", "expires_at": at}
                    for i, s, at in (("first", "available" if left == 2 else "redeemed", self.first), ("second", "available", self.second))]
            return 200, {"available_count": left, "credits": rows}, ok
        if path.endswith("/consume"):
            self.resets[email] = self.resets.get(email, 0) + 1
            return 200, {"code": "reset", "windows_reset": 1}, ok
        used = (n * 13) % 97 if email != "ops@one.invalid" else 100
        if "usage" in path and provider == "claude":
            out = {"five_hour": {"utilization": used, "resets_at": ahead(hours=3)}, "seven_day": {"utilization": (n * 7) % 90, "resets_at": ahead(days=4)}}
            if n % 2 == 0:
                out |= {"seven_day_opus": {"utilization": 62, "resets_at": ahead(days=4)}, "seven_day_sonnet": {"utilization": 5, "resets_at": ahead(days=4)}}
            return 200, out, ok
        if "usage" in path:
            if self.resets.get(email):
                used = 0
            at = lambda s: int(time.time()) + s
            return 200, {"plan_type": "plus", "credits": {"has_credits": True, "balance": "42", "unlimited": False},
                         "rate_limit_reset_credits": {"available_count": 2 - self.resets.get(email, 0)},
                         "rate_limit": {"primary_window": {"used_percent": used, "limit_window_seconds": 18000, "reset_at": at(9000)},
                                        "secondary_window": {"used_percent": (n * 7) % 90, "limit_window_seconds": 604800, "reset_at": at(4 * 86400)}}}, ok
        if method == "POST" and provider == "claude":
            return 200, {"id": "msg_synthetic", "type": "message", "role": "assistant", "model": "claude-opus-5-6", "content": [], "stop_reason": "end_turn",
                         "usage": {"input_tokens": 120, "cache_read_input_tokens": 9000, "cache_creation_input_tokens": 400, "output_tokens": 210}}, ok
        if method == "POST":
            return 200, {"id": "resp_synthetic", "object": "response", "status": "completed", "model": "gpt-6.3-astra", "output": [],
                         "usage": {"input_tokens": 9000, "input_tokens_details": {"cached_tokens": 8000}, "output_tokens": 150}}, ok
        return 404, {}, ok


def port():
    while True:
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            if s.getsockname()[1] not in (10100, 10101):
                return s.getsockname()[1]


class Stage:
    def __init__(self, pw):
        self.fake = Fake()
        self.home = OUT / f"home-{int(time.time())}"
        self.admin, self.data, self.debug = port(), port(), port()
        for part in ("AppData/Local", "AppData/Roaming", "Documents", "Downloads"):
            (self.home / part).mkdir(parents=True)
        base = f"http://127.0.0.1:{self.fake.port}"
        (self.home / "config.toml").write_text(
            f"[server]\ndata_port={self.data}\nadmin_port={self.admin}\ndrain_timeout_secs=1\n[upstream]\n"
            + "".join(f"{k}='{base}'\n" for k in ("anthropic_base", "codex_base", "claude_usage_base", "codex_usage_base")) + "[tray]\ntheme=\"light\"\n", encoding="utf-8")
        user = os.environ["USERNAME"]
        subprocess.run(["icacls", str(self.home), "/inheritance:r", "/grant:r", f"{user}:(OI)(CI)F"], check=True, capture_output=True)
        home = str(self.home)
        self.env = {k: os.environ[k] for k in ("SystemRoot", "SystemDrive", "WINDIR")} | {
            "QB_HOME": home, "USERPROFILE": home, "HOME": home, "LOCALAPPDATA": home + "\\AppData\\Local", "APPDATA": home + "\\AppData\\Roaming", "TEMP": home, "TMP": home,
            "QB_TEST_LOGIN_BASE": base, "QB_TRAY_TEST_NO_BROWSER": "1", "QB_TRAY_TEST_NO_CLIPBOARD": "1",
            "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS": f"--remote-debugging-port={self.debug}"}
        self.core = self.app = None
        self.start_core()
        self.app = subprocess.Popen([BIN / "quota-baton-app.exe"], env=self.env)
        end = time.time() + 20
        while True:
            try:
                self.p = pw.chromium.connect_over_cdp(f"http://127.0.0.1:{self.debug}", timeout=2000).contexts[0].pages[0]
                break
            except Exception:
                if time.time() > end:
                    raise
                time.sleep(0.2)
        self.p.set_default_timeout(5000)
        self.errors = []
        self.p.on("console", lambda m: self.errors.append(m.text[:300]) if m.type in ("error", "warning") else None)
        self.p.on("pageerror", lambda e: self.errors.append(str(e)[:300]))
        while True:  # 첫 화면은 빈 문서에서 앱 주소로 한 번 옮겨 간다
            try:
                self.until("document.documentElement.dataset.ready==='1'")
                break
            except Error:
                time.sleep(0.1)
        # 브라우저를 여는 요청과 실제 Anthropic 주소로 가는 키 확인은 코어로 보내지 않는다.
        self.p.evaluate("""()=>{const o=QB.api.act;window.calls=[];window.tamper=null;QB.api.act=async(op,x)=>{calls.push([op,x]);
            if(['login_open','key_verify','key_enable','key_recover'].includes(op)||(op==='key_add'&&x.enable))return {ok:true,state:QB.state};
            if(window.tamper){const r=await tamper(op,x,o);if(r)return r}return o(op,x)};
            let state=QB.state;window.fake=null;Object.defineProperty(QB,'state',{get:()=>state,set:v=>{window.fake?.(v);state=v}})}""")

    def pretend(self, change, arg=None):
        """코어로는 만들 수 없는 모습을 화면에만 만든다. 그사이 코어의 새 상태가 와도 유지한다."""
        self.p.evaluate(f"x=>{{window.fake=s=>{{{change}}};QB.state=QB.state;QB.redraw()}}", arg)

    def pretend_no_more(self):
        self.p.evaluate("()=>{window.fake=null}")

    def start_core(self):
        log = open(self.home / "core.log", "ab")
        self.core = subprocess.Popen([BIN / "quota-baton.exe", "serve"], env=self.env, stdout=log, stderr=log)
        end = time.time() + 30
        while True:
            try:
                if self.api("GET", "/admin/v1/health")["pid"] == self.core.pid:
                    return
            except (OSError, ValueError, KeyError):
                pass
            if time.time() > end or self.core.poll() is not None:
                raise RuntimeError("core did not start: " + (self.home / "core.log").read_text("utf-8", "replace")[-600:])
            time.sleep(0.1)

    def end(self):
        for child in (self.app, self.core):
            if child:
                child.kill()
                child.wait()
        self.fake.server.shutdown()

    def api(self, method, path, body=None):
        token = (self.home / "admin.token").read_text().strip()
        ask = urllib.request.Request(f"http://127.0.0.1:{self.admin}{path}", method=method, data=body and json.dumps(body).encode(),
                                     headers={"authorization": f"Bearer {token}", "content-type": "application/json"})
        with OPEN.open(ask, timeout=10) as r:
            return json.loads(r.read())

    def talk(self, provider, session):
        """한 대화의 요청 한 건을 실제 데이터 포트로 보낸다."""
        path = "/v1/messages" if provider == "claude" else "/v1/responses"
        model = "claude-opus-5-6" if provider == "claude" else "gpt-6.3-astra"
        body = {"model": model, "max_tokens": 10, "messages": [{"role": "user", "content": "synthetic"}]} if provider == "claude" else {"model": model, "input": "synthetic"}
        ask = urllib.request.Request(f"http://127.0.0.1:{self.data}{path}", method="POST", data=json.dumps(body).encode(), headers={
            "authorization": "Bearer " + (self.home / "client.key").read_text().strip(), "content-type": "application/json",
            "session-id": session, "x-claude-code-session-id": session})
        try:
            with OPEN.open(ask, timeout=10) as r:
                return r.status
        except urllib.error.HTTPError as e:
            return e.code

    # 페이지의 CSP가 eval을 막으므로 Playwright의 기다리기 대신 직접 되풀이해 묻는다.
    def until(self, expression, seconds=8):
        end = time.time() + seconds
        while time.time() < end:
            if self.p.evaluate(expression):
                return
            time.sleep(0.05)
        raise AssertionError("never true: " + expression[:200])

    def k(self, key):
        return self.p.locator(f'[data-key="{key}"]')

    def note(self, text):
        self.until(f"document.getElementById('notice').textContent.includes({json.dumps(text)})")

    def go(self, **route):
        self.p.evaluate("()=>{QB.drafts.clear();document.getElementById('dialog').open&&document.getElementById('dialog').close()}")
        self.p.evaluate("r=>QB.go(r,true)", route)

    def account(self, id, expression):
        return self.p.evaluate("([i])=>{const a=QB.state.accounts.find(x=>x.id===i);return " + expression + "}", [id])

    def until_account(self, id, expression):
        self.until(f"(()=>{{const a=QB.state.accounts.find(x=>x.id==={json.dumps(id)});return !!({expression})}})()")

    def id(self, email, provider):
        return next(a["id"] for a in self.p.evaluate("QB.state.accounts") if a["name"]["email"] == email and a["provider"] == provider)

    def callback(self, url, other=None):
        """사용자의 브라우저가 로그인 뒤 돌아가는 주소."""
        q = dict(urllib.parse.parse_qsl(urllib.parse.urlsplit(url).query))
        back = q["redirect_uri"].replace("localhost", "127.0.0.1") + "?" + urllib.parse.urlencode({"code": "synthetic-code", "state": q["state"]})
        with OPEN.open(back, timeout=10) as r:
            return r.status

    def confirm(self):
        self.p.locator("#dialog .foot button").last.click()

    def shot(self, name):
        self.p.screenshot(path=str(OUT / f"{name}.png"))


TESTS = []
SETUP = ("sign_in_from_the_screen", "sign_in_with_a_code", "fourteen_accounts", "api_key")


def test(f):
    TESTS.append(f)
    return f


@test
def sign_in_from_the_screen(s):
    s.until("QB.state.accounts.length===0")
    s.p.get_by_text("계정을 추가하면 시작됩니다").wait_for()
    for page in ("conversations", "usage", "activity", "settings"):
        s.go(page=page)
    s.shot("empty-settings")
    s.fake.next = PEOPLE[0]
    s.go(page="accounts", add="subscription")
    s.k("m:claude").click()
    s.k("flow:open").wait_for()
    s.callback(s.p.locator(".url").inner_text())
    s.p.get_by_text("로그인을 마쳤습니다.", exact=True).last.wait_for()
    s.k("flow:done").click()
    s.until("QB.state.accounts.length===1 && QB.route.account===QB.state.accounts[0].id")


@test
def sign_in_with_a_code(s):
    for how, text in (("failed", "로그인하지 못했습니다"), ("done", "로그인을 마쳤습니다.")):
        s.fake.device, s.fake.next = None, PEOPLE[1]
        s.go(page="accounts", add="subscription")
        s.k("m:device").click()
        s.k("flow:open").wait_for()
        assert "DEMO-0000" in s.p.locator(".detail").inner_text()
        s.fake.device = how
        s.p.get_by_text(text).last.wait_for(timeout=9000)
        s.k("flow:back" if how == "failed" else "flow:done").click()
    s.until("QB.state.accounts.length===2")
    # 유료 잔액이 있어도 새 계정은 사용자가 직접 동의하기 전까지 구독만 쓴다.
    id = s.id(PEOPLE[1][1], "codex")
    s.until_account(id, "a.credits?.allowed===false")
    row = next(a for a in s.api("GET", "/admin/v1/state")["accounts"] if a["id"] == id)
    assert row["allow_credits"] is False


@test
def fourteen_accounts(s):
    for provider, email in PEOPLE[2:]:
        s.fake.next = (provider, email)
        r = s.p.evaluate("p=>QB.api.act('login_start',{provider:p,method:'browser'})", provider)
        assert r["ok"], r
        s.callback(r["login"]["url"])
        end = time.time() + 10
        while (now := s.p.evaluate("id=>QB.api.act('login_status',{id})", r["login"]["id"]))["login"]["status"] == "pending" and time.time() < end:
            time.sleep(0.1)
        assert now["login"]["status"] == "completed", now
    s.until("QB.state.accounts.length===14")
    s.until("QB.state.accounts.filter(a=>a.windows.some(w=>w.remaining_pct!==null)).length>=13", 90)
    for n in range(9):
        provider = "claude" if n % 3 else "codex"
        s.talk(provider, f"00000000-0000-4000-8000-{n:012d}")
    s.until("QB.state.conversations.length>=9", 20)
    s.p.set_viewport_size({"width": 1260, "height": 900})
    s.go(page="accounts")
    time.sleep(0.4)
    s.shot("fourteen-1260")
    fits = s.p.evaluate("()=>{const r=[...document.querySelectorAll('.acct')].map(e=>e.getBoundingClientRect());return [r.length,Math.max(...r.map(x=>x.bottom)),innerHeight]}")
    assert fits[0] >= 14 and fits[1] <= fits[2], fits


@test
def names_never_look_alike(s):
    for width in (1440, 1260, 1024, 768, 420):
        s.p.set_viewport_size({"width": width, "height": 900})
        s.go(page="accounts")
        time.sleep(0.3)
        rows = s.p.evaluate("""()=>[...document.querySelectorAll('.acct .who .name')].map(e=>{const b=e.querySelector('b');const c=document.createElement('canvas').getContext('2d');const s=getComputedStyle(b);c.font=`${s.fontWeight} ${s.fontSize} ${s.fontFamily}`;let v=b.textContent;if(b.scrollWidth>b.clientWidth){while(v&&c.measureText(v+'…').width>b.clientWidth)v=v.slice(0,-1)}const g=e.querySelector('.tag');const t=g?.getBoundingClientRect();const box=e.closest('.who').getBoundingClientRect();return [e.closest('.acct').dataset.key,v.toLowerCase(),g?.textContent||'',!t||t.right<=box.right+1]})""")
        ids = {a["id"]: a["provider"] for a in s.p.evaluate("QB.state.accounts")}
        rows = [r for r in rows if r[0].removeprefix("acct:") in ids]
        assert len(rows) == len(ids) >= 13, (width, len(rows))
        seen = {(ids[r[0].removeprefix("acct:")], r[1], r[2]) for r in rows}
        assert len(seen) == len(ids) and all(r[3] for r in rows), (width, rows)
    s.p.set_viewport_size({"width": 1260, "height": 900})


@test
def route_puts_focus_on_the_account(s):
    for provider, email in PEOPLE[:4]:
        id = s.id(email, provider)
        s.go(page="accounts", account=id)
        s.until("document.activeElement.id==='detail-title'")
        assert id in s.p.locator(".detail .dhead").inner_text()
    s.go(page="accounts", account="cl-000000")
    s.p.get_by_text("계정을 찾지 못했습니다").wait_for()


@test
def keep_unused(s):
    id = s.id("dev@one.invalid", "claude")
    s.go(page="accounts", account=id)
    s.k(f"keep:{id}:5h").fill("90")
    s.k("keep:save").click()
    s.note("저장")
    assert next(a for a in s.api("GET", "/admin/v1/state")["accounts"] if a["id"] == id)["reserve_5h"] == 90
    s.until_account(id, "a.state==='reserve'")
    assert "남겨 둘 양" in s.p.locator(".detail").inner_text()
    s.note("90%")
    s.k("main").click()
    s.until_account(id, "a.user_state==='paused'")
    s.k("main").click()
    s.note("일시정지를 해제")
    s.note("90%")
    s.until_account(id, "a.user_state==='active' && a.state==='reserve'")
    s.shot("reserve-reached")
    s.k(f"keep:{id}:5h").fill("101")
    assert s.k("keep:save").is_disabled()
    s.k("keep:undo").click()
    s.k(f"keep:{id}:5h").fill("0")
    s.k("keep:save").click()
    s.until_account(id, "a.reserve_5h===0 && a.state!=='reserve'")


@test
def shared_codex_reset(s):
    s.go(page="settings")
    field = "set:codex_reset_at"
    date = time.strftime("%Y-%m-%dT%H:%M", time.localtime(time.time()+7200))
    s.k(field).fill(date)
    s.k(field+":save").click()
    s.until("QB.state.settings.codex_reset_at > Date.now()/1000 && !QB.drafts.size")
    expected = int(time.mktime(time.strptime(date, "%Y-%m-%dT%H:%M")))
    settings = s.api("GET", "/admin/v1/settings")
    assert settings["codex_reset_at"] == settings["runtime"]["codex_reset_at"] == expected
    s.go(page="accounts", account=s.id("work@one.invalid", "codex"))
    assert s.p.locator(".shared-time").is_visible()
    s.go(page="accounts", account=s.id("dev@one.invalid", "claude"))
    assert not s.p.locator(".shared-time").count()
    s.go(page="settings")
    assert s.k(field).input_value() == date
    peer = "set:claude_reset_at"
    other = time.strftime("%Y-%m-%dT%H:%M", time.localtime(time.time()+3600))
    s.k(peer).fill(other)
    s.k(peer+":save").click()
    s.until("QB.state.runtime.claude_reset_at > Date.now()/1000 && !QB.drafts.size")
    assert s.p.locator("#s-placement .reset-count").count() == 2
    assert s.k(field).input_value() == date
    s.go(page="accounts", summary=True)
    assert s.p.locator(".prov-sum .reset-plan").count() == 2
    s.k("deadline:claude").click()
    s.until("document.activeElement.dataset.key==='set:claude_reset_at'")
    assert s.k(peer).input_value() == other
    s.k(peer+":clear").click()
    s.until("QB.state.runtime.claude_reset_at === 0 && !QB.drafts.size")
    assert s.api("GET", "/admin/v1/settings")["runtime"]["codex_reset_at"] == expected
    s.k(field+":clear").click()
    s.until("QB.state.settings.codex_reset_at === 0")
    assert s.api("GET", "/admin/v1/settings")["runtime"]["codex_reset_at"] == 0


@test
def flexible_limits_and_boost(s):
    id = s.id("work@one.invalid", "codex")
    s.go(page="accounts", account=id)
    assert s.k("mode:5h:soft").get_attribute("aria-pressed") == "true"
    for mode in ("hard", "soft"):
        option = s.k("mode:5h:" + mode)
        option.hover()
        assert option.locator(".mode-tip").is_visible()
        s.p.mouse.move(0, 0)
        option.focus()
        s.p.keyboard.press("Shift+Tab")
        s.p.keyboard.press("Tab")
        assert option.locator(".mode-tip").is_visible()
        s.p.keyboard.press("Escape")
        assert not option.locator(".mode-tip").is_visible()
        assert s.k("mode:5h:soft").get_attribute("aria-pressed") == "true"
    s.k("mode:5h:hard").click()
    s.k(f"keep:{id}:5h").fill("10")
    s.k(f"keep:{id}:7d").fill("15")
    s.k("boost:manual").click()
    assert s.k("keep:save").is_disabled()
    s.k("boost:date").fill(time.strftime("%Y-%m-%dT%H:%M", time.localtime(time.time()+7200)))
    s.k("keep:save").click()
    s.until_account(id, "a.quota_policy?.boost_until>Date.now()/1000 && !a.quota_policy.soft_5h && a.quota_policy.soft_7d")
    s.k("boost:existing").click()
    s.k("boost:expiry").click()
    s.k("keep:save").click()
    s.until_account(id, "a.quota_policy?.boost_expiry && a.quota_policy.boost_until===0 && a.quota_policy.boost_existing")
    s.shot("flexible-limits")
    s.k("boost:off").click()
    for name in ["5h", "7d"]:
        s.k(f"keep:{id}:{name}").fill("0")
    s.k("keep:save").click()
    s.until_account(id, "a.reserve_5h===0 && a.reserve_7d===0 && !a.quota_policy.boost_expiry && !a.quota_policy.boost_existing")


@test
def keep_edit_during_save(s):
    id = s.id("dev@one.invalid", "claude")
    s.go(page="accounts", account=id)
    field = s.k(f"keep:{id}:5h")
    # 첫 저장 응답만 붙잡아, 저장 전 값으로 되돌려 입력한 경우도 검사한다.
    s.p.evaluate("""()=>{ window.finishSave=null; window.tamper=async(op,args,send)=>{
        if(op!=='reserve')return;
        window.tamper=null;
        const reply=await send(op,args);
        await new Promise(resolve=>window.finishSave=resolve);
        return reply;
    }}""")
    field.fill("15")
    s.k("keep:save").click()
    s.until("typeof window.finishSave==='function'")
    try:
        field.fill("0")
    finally:
        s.p.evaluate("window.finishSave()")
    s.note("새 입력")
    assert field.input_value() == "0"
    s.k("keep:save").click()
    s.until_account(id, "a.reserve_5h===0 && !QB.drafts.has('keep:'+a.id)")


@test
def typed_text_is_guarded(s):
    id = s.id("dev@one.invalid", "claude")
    s.go(page="accounts", account=id)
    s.k(f"keep:{id}:7d").fill("9")
    s.k("menu:usage").click()
    s.p.get_by_text("계속 편집").click()
    assert s.k(f"keep:{id}:7d").input_value() == "9"
    s.k("menu:usage").click()
    s.p.get_by_text("버리기", exact=True).click()
    s.until("QB.route.page==='usage'")


@test
def changed_elsewhere(s):
    id = s.id("dev@one.invalid", "claude")
    s.go(page="accounts", account=id)
    s.k(f"keep:{id}:5h").fill("10")
    revision = s.api("GET", "/admin/v1/settings")["revision"]
    s.api("PATCH", "/admin/v1/settings", {"revision": revision, "gate_weekly_pct": 71})
    s.k("keep:save").click()
    s.note("다른 곳에서")
    assert s.k(f"keep:{id}:5h").input_value() == "10"
    s.k("keep:save").click()
    s.note("저장")
    s.until_account(id, "a.reserve_5h===10")


@test
def result_unknown(s):
    id = s.id("dev@one.invalid", "claude")
    s.go(page="accounts", account=id)
    s.p.evaluate("()=>{window.tamper=async op=>{if(op==='account'){tamper=null;throw Object.assign(new Error('unknown'),{code:'unknown_result'})}}}")
    s.k("main").click()
    s.note("다시 보내지 않고")


@test
def pause_and_resume(s):
    id = s.id("dev@one.invalid", "claude")
    s.go(page="accounts", account=id)
    s.k("main").click()
    s.note("일시정지")
    s.until_account(id, "a.state==='paused'")
    s.k("main").click()
    s.note("다시 시작")
    s.until_account(id, "a.user_state==='active'")
    # 앞 요청이 끝나기 전에 누른 것도 버리지 않고, 같은 것을 두 번 누르면 한 번만 보낸다.
    n = s.p.evaluate("calls.length")
    s.p.evaluate("()=>{const d=document.querySelector('[data-key=drain]'),m=document.querySelector('[data-key=main]');m.click();m.click();d.click()}")
    s.until_account(id, "a.drain && a.state==='paused'")
    assert s.p.evaluate("n=>calls.slice(n).filter(c=>c[0]==='account').length", n) == 2
    s.p.evaluate("()=>{const d=document.querySelector('[data-key=drain]'),m=document.querySelector('[data-key=main]');m.click();d.click()}")
    s.until_account(id, "!a.drain && a.user_state==='active'")


@test
def credits_need_consent(s):
    id = s.id("work@one.invalid", "codex")
    s.go(page="accounts", account=id)
    s.k("credits").click()
    ok = s.p.locator("#dialog .foot button").last
    assert ok.is_disabled() and s.p.evaluate("document.activeElement.textContent") == "취소"
    s.p.locator("#ack").check()
    ok.click()
    s.until_account(id, "a.credits.allowed")
    s.k("credits").click()
    s.until_account(id, "!a.credits.allowed")


@test
def reset_credit(s):
    id = s.id("work@one.invalid", "codex")
    s.go(page="accounts", account=id)
    if s.k("reset:check").count():
        s.k("reset:check").click()
    s.until_account(id, "a.reset.count===2")
    s.k("reset:use").click()
    ok = s.p.locator("#dialog .foot button").last
    ok.wait_for()
    if s.p.locator("#dialog input[type=radio]").count():
        ok.click()
    phrase = s.p.locator("#phrase")
    phrase.wait_for()
    blocked = s.p.evaluate("()=>{const e=new Event('paste',{bubbles:true,cancelable:true});return !document.getElementById('phrase').dispatchEvent(e)}")
    assert blocked and ok.is_disabled()
    s.shot("reset-consent")
    phrase.fill("동의합니다")
    ok.click()
    s.note("리셋권 1개")
    s.until_account(id, "a.reset.count===1")
    assert s.fake.resets == {"work@one.invalid": 1}


@test
def reset_automation(s):
    id = s.id("studio@one.invalid", "codex")
    s.go(page="accounts", account=id)
    if s.k("reset:check").count():
        s.k("reset:check").click()
    s.until_account(id, "a.reset.auto?.allowed")
    s.k("reset:auto").click()
    s.p.locator("#phrase").fill("동의합니다")
    s.confirm()
    s.until_account(id, "a.reset.auto.enabled")
    s.go(page="settings")
    s.k("stop:reset").click()
    s.until("!QB.state.accounts.some(a=>a.reset?.auto?.enabled)")
    # The record of every account, and why it stopped, are read here as well.
    s.until("(QB.state.reset_auto?.events||[]).some(e=>e.kind==='stopped')")
    log = s.p.locator('[data-key="autolog"]')
    assert "사용자가 모두 중지함" in log.text_content(), log.text_content()
    s.pretend("s.reset_auto={...s.reset_auto,warning:'rapid_stop',blocked_until:new Date(Date.now()+3600e3).toISOString()}")
    said = s.p.locator("#s-stop [role=alert]").text_content()
    assert "두 번째 시도" in said and "다시 켤 수 있음" in said, said
    s.pretend_no_more()
    s.p.evaluate("()=>QB.run('read',{},'')")


@test
def conversations_at_once(s):
    id = s.id("dev@one.invalid", "claude")
    s.go(page="accounts", account=id)
    s.k("spread:own").click()
    s.k(f"spread:{id}").fill("3")
    s.k("spread:save").click()
    s.until_account(id, "a.spread_threshold===3")
    s.k("spread:all").click()
    s.until_account(id, "a.spread_threshold===null")


@test
def renew_and_refresh(s):
    id = s.id("dev@one.invalid", "claude")
    s.go(page="accounts", account=id)
    for key in ("ref:usage", "ref:token"):
        if s.k(key).count() and s.k(key).is_enabled():
            s.p.evaluate("()=>{document.getElementById('notice').textContent=''}")
            s.k(key).click()
            s.until("document.getElementById('notice').textContent.trim()!==''")


@test
def drain_off_delete(s):
    id = s.id("night@one.invalid", "codex")
    s.go(page="accounts", account=id)
    s.k("drain").click()
    s.until_account(id, "a.drain")
    s.k("off").click()
    s.confirm()
    s.until_account(id, "a.user_state==='disabled'")
    s.k("off").click()
    s.until_account(id, "a.user_state==='active'")
    s.k("delete").click()
    s.confirm()
    s.until("QB.state.accounts.length===13 && !QB.route.account")


@test
def sign_in_again_as_someone_else(s):
    id = s.id("dev@one.invalid", "claude")
    s.fake.next = PEOPLE[6]
    s.go(page="accounts", account=id, add="relogin")
    s.k("m:claude").click()
    s.k("flow:open").wait_for()
    s.k("menu:settings").click()
    s.k("menu:accounts").click()
    s.go(page="accounts", account=id, add="relogin")
    s.k("flow:open").wait_for()
    s.callback(s.p.locator(".url").inner_text())
    s.p.get_by_text("다른 계정으로 로그인되었습니다").wait_for()
    s.p.get_by_text("다시 시도").wait_for()
    s.k("flow:done").click()
    s.until(f"QB.route.account==={json.dumps(s.id(PEOPLE[6][1], 'claude'))}")


@test
def cancel_sign_in(s):
    s.go(page="accounts", add="subscription")
    s.k("m:claude").click()
    s.k("flow:cancel").click()
    s.k("m:claude").wait_for()


@test
def news_never_disturbs_the_hand(s):
    """코어 소식으로 화면을 다시 그려도 넣던 키, 누르던 단추, 조합하던 글자가 그대로다."""
    def news(value):
        s.api("PATCH", "/admin/v1/settings", {"revision": s.api("GET", "/admin/v1/settings")["revision"], "gate_weekly_pct": value})
        s.p.evaluate("()=>dispatchEvent(new Event('qb:changed'))")
        s.until(f"QB.state.settings.gate_weekly_pct==={value}")

    s.go(page="accounts", add="key")
    s.p.locator("#key-secret").fill("sk-ant-api03-synthetic")
    news(72)
    assert s.p.evaluate("document.activeElement.id") == "key-secret"
    assert s.p.locator("#key-secret").input_value() == "sk-ant-api03-synthetic"
    s.go(page="settings")
    time.sleep(0.5)
    box = s.k("theme:light").bounding_box()
    s.p.evaluate("()=>{window.kept=document.querySelector('[data-key=\"theme:light\"]')}")
    s.p.mouse.move(box["x"] + 20, box["y"] + 10)
    s.p.mouse.down()
    news(73)
    assert s.p.evaluate("kept.isConnected")
    s.p.mouse.up()
    s.until("!kept.isConnected")
    s.go(page="conversations")
    s.k("search").focus()
    ime = s.p.context.new_cdp_session(s.p)
    ime.send("Input.imeSetComposition", {"text": "하", "selectionStart": 1, "selectionEnd": 1})
    s.p.evaluate("()=>{window.kept=document.getElementById('search')}")
    news(74)
    assert s.p.evaluate("kept.isConnected")
    ime.send("Input.insertText", {"text": "한"})
    s.until("document.getElementById('search').value==='한'")
    s.k("search").fill("")


@test
def api_key(s):
    s.go(page="accounts", add="key")
    s.k("key-label").fill("시험")
    s.p.locator("#key-secret").fill("sk-ant-api03-" + "x" * 30)
    s.k("key:addon").click()
    assert "하루 한도" in s.p.locator(".error").inner_text()
    s.k("cap-daily").fill("5")
    s.k("key:addon").click()
    s.p.locator("#ack").check()
    s.p.locator("#dialog .foot button").first.click()
    s.k("key:save").click()
    s.until("QB.state.keys.length===1 && !!QB.route.key")
    assert "sk-ant" not in s.p.content() and s.p.evaluate("QB.drafts.size") == 0
    s.shot("api-key")
    s.k("cap-daily").fill("7.5")
    s.k("key:save").click()
    s.until("QB.state.keys[0].caps.daily===7500000")
    s.k("main").click()
    s.until("calls.some(c=>c[0]==='key_verify')")
    s.go(page="settings")
    # 키는 확인을 거쳐야 켜지고 확인은 실제 Anthropic으로 가므로, 켜진 모습은 화면에만 만들고 끄는 요청은 코어로 보낸다.
    s.p.evaluate("()=>{QB.state.keys[0].enabled=true;QB.redraw()}")
    s.k("stop:keys").click()
    s.note("모든 API 키를 껐습니다")
    s.until("QB.state.keys.every(k=>!k.enabled)")


@test
def conversations(s):
    s.go(page="conversations")
    rows = s.p.locator(".crow:not(.chead)")
    assert rows.count() >= 9
    s.shot("conversations")
    first = s.p.evaluate("QB.state.conversations.find(c=>c.urgent===false).id")
    s.k(f"urgent:{first}").click()
    s.until(f"QB.state.conversations.find(c=>c.id==={json.dumps(first)}).urgent===true")
    s.k(f"wait:{first}").click()
    s.until(f"QB.state.conversations.find(c=>c.id==={json.dumps(first)}).urgent===false")
    s.k("search").fill("zzzz")
    s.until("document.querySelectorAll('.crow:not(.chead)').length===0")
    assert s.p.evaluate("document.activeElement.id") == "search"
    s.k("search").fill("")
    s.k("cgroup").check()
    s.until("document.querySelectorAll('.cgroup').length>1")
    s.k("cgroup").uncheck()
    s.k("cprov:codex").click()
    s.until("document.querySelectorAll('.crow:not(.chead)').length===QB.state.conversations.filter(c=>c.provider==='codex').length")
    s.k("cprov:all").click()
    s.k(f"conv:{first}").click()
    s.until("!!QB.route.conversation")
    s.shot("conversation")
    s.p.keyboard.press("Escape")
    s.until("!QB.route.conversation")


@test
def limits_of_a_shared_organization(s):
    """키를 확인할 수 없으므로 같은 조직의 두 번째 키가 켜진 모습은 화면에만 만들고, 보내는 값을 본다."""
    s.until("QB.state.keys.length===1")
    id = s.p.evaluate("QB.state.keys[0].id")
    end = int(time.time()) + 86400 * 3
    s.go(page="accounts", key=id)
    s.pretend("const k=s.keys[0];k.verified=k.shared_active=true;k.caps.expires_at=x", end)
    s.p.evaluate("()=>{window.tamper=async op=>op==='key_caps'?{ok:true,state:QB.state}:null}")
    s.k("cap-daily").fill("")
    s.k("key:save").click()
    assert "하루 한도" in s.p.locator(".error").inner_text() and s.p.evaluate("document.activeElement.id") == "cap-daily"
    s.k("cap-daily").fill("9")
    s.k("key:save").click()
    s.until("document.getElementById('dialog').open")
    text = s.p.locator("#dialog").inner_text()
    assert "→ $9.00" in text and "이 키는 계속 꺼져 있습니다" in text and "기한 없앰" not in text, text
    s.p.locator("#ack").check()
    s.p.locator("#dialog .foot button").last.click()
    s.until("calls.some(c=>c[0]==='key_caps'&&c[1].caps.daily===9000000)")
    sent = s.p.evaluate("calls.filter(c=>c[0]==='key_caps').at(-1)[1]")
    assert sent["accept_paid"] is True and sent["caps"]["expires_at"] == end, sent
    s.until("QB.drafts.size===0")
    s.p.locator("details[data-key='key:more']").evaluate("d=>d.open=true")
    s.p.locator("#cap-expires").fill("")
    s.until("!document.getElementById('dialog').open")
    s.k("key:save").click()
    s.until("document.getElementById('dialog').open&&document.getElementById('dialog').textContent.includes('→ 기한')")
    text = s.p.locator("#dialog").inner_text()
    assert "→ 기한 없앰" in text, text
    s.p.locator("#dialog .foot button").first.click()
    s.p.evaluate("()=>{window.tamper=null}")
    s.pretend_no_more()
    s.k("key:cancel").click()
    s.go(page="accounts", add="key")
    s.p.locator("#key-secret").fill("sk-ant-api03-" + "y" * 30)
    assert s.p.evaluate("QB.drafts.size") == 1 and "yyy" not in s.p.evaluate("JSON.stringify([...QB.drafts.values()])")
    s.p.locator("#key-secret").evaluate("()=>QB.go({page:'accounts'},true)")
    s.p.evaluate("()=>{QB.state.keys_unreadable=true;QB.state.keys=[];QB.go({page:'settings'},true)}")
    assert s.k("stop:keys").is_enabled() and s.k("unread:keys").is_enabled()
    s.p.evaluate("()=>QB.run('read',{},'')")
    s.until("QB.state.keys_unreadable===false&&QB.state.keys.length===1")


@test
def finding_and_coming_back(s):
    s.go(page="conversations")
    c = s.p.evaluate("QB.state.conversations[0]")
    email = s.p.evaluate("QB.state.accounts.find(a=>a.id===QB.state.conversations[0].account).name.email")
    for word in (c["id"], c["account"], email):
        s.k("search").fill(word)
        s.until(f"!!document.querySelector('[data-key=\"conv:{c['id']}\"]')")
    s.k("search").fill("")
    for key in ("status", "client", "notes", "last"):
        s.k("csort").select_option(key)
        s.p.wait_for_timeout(50)
        assert s.k("csort").input_value() == key
    rows = s.p.locator('[data-key^="conv:"]')
    rows.first.focus()
    s.p.keyboard.press("ArrowDown")
    assert rows.nth(1).evaluate("e=>e===document.activeElement")
    s.p.keyboard.press("ArrowUp")
    assert rows.first.evaluate("e=>e===document.activeElement")
    # 집계가 빠진 대화, 오래 걸리는 요청, git 밖, 원래 세션 번호
    s.p.wait_for_timeout(1100)  # 방금 읽은 상세는 1초 동안 다시 읽지 않는다
    s.p.evaluate("""id=>{const o=QB.api.conversation;QB.api.conversation=async x=>({...await o(x),raw_prefix:'1a2b3c4d'});const c=QB.state.conversations.find(c=>c.id===id);
        Object.assign(c,{requests_today:null,counters_complete:false,failures_today:null,outside_git:true,inflight:{requests:1,since:new Date(Date.now()-3*60000-5000).toISOString()}});QB.go({page:'conversations',conversation:id})}""", c["id"])
    s.p.locator("details[data-key='conv:facts'] summary").click()
    s.until("document.querySelector('.convs .detail').textContent.includes('1a2b3c4d')")
    text = s.p.locator(".convs .detail").text_content()
    for part in ("1a2b3c4d", c["id"], "3분째", "오늘 요청 —", "git 저장소 밖"):
        assert part in text, (part, text)
    assert "null" not in s.p.locator("main").inner_text()
    s.p.evaluate("()=>{QB.state.conversations.forEach(c=>c.last_used_at='2026-01-01T00:00:00Z');QB.state.conversations.forEach(c=>{c.active=false;c.inflight=null});QB.go({page:'conversations'})}")
    s.k("crange").select_option("hour")
    s.k("cwide").wait_for()
    assert "최근 1시간" in s.p.locator(".ctable").inner_text() and "마지막 대화" in s.p.locator(".ctable").inner_text()
    s.k("cwide").click()
    s.until("document.querySelectorAll('.crow:not(.chead)').length===QB.state.conversations.length")
    s.p.evaluate("()=>QB.run('read',{},'')")
    # 기록에서 연 계정은 기록의 보던 자리로 돌아간다
    s.p.set_viewport_size({"width": 1260, "height": 420})
    s.go(page="activity")
    s.p.locator(".event").first.wait_for()
    s.k("ekind:all").click()
    one = s.p.locator(".event:has([data-key^='eacct:'])").last
    one.locator("summary").click()
    link = one.locator("[data-key^='eacct:']")
    link.scroll_into_view_if_needed()
    was = s.p.evaluate("document.getElementById('main').scrollTop")
    link.click()
    s.until("QB.route.page==='accounts'")
    s.shot("came-from-activity")
    s.k("back").click()
    s.until("QB.route.page==='activity'")
    now = s.p.evaluate("document.getElementById('main').scrollTop")
    assert was > 0 and abs(now - was) < 2 and link.is_visible(), (was, now)
    s.k("search").fill(s.p.evaluate("QB.state.accounts[0].id"))
    s.until("document.querySelectorAll('.event').length>0")
    s.k("search").fill("")
    s.p.set_viewport_size({"width": 1260, "height": 900})


@test
def usage(s):
    """한 달 쓴 기록을 원장에 넣고, 코어가 셈한 값과 그래프를 여기서 따로 셈한 값에 대조한다."""
    live = s.api("GET", "/admin/v1/consumption?range=24h")
    assert live["rows"] and all(r["output"] and r["tools"] == 0 for r in live["rows"]), live["rows"]
    line = next(x for f in (s.home / "ledger").glob("*.jsonl") for x in f.read_text("utf-8").splitlines() if '"cache_usage":{' in x)
    ids = [(a["id"], a["provider"]) for a in s.p.evaluate("QB.state.accounts")]
    s.core.kill()
    s.core.wait()
    today = datetime.now().astimezone().replace(hour=0, minute=0, second=0, microsecond=0)
    want = {}
    for back in range(1, 30):
        day = today - timedelta(days=back)
        for n, (id, provider) in enumerate(ids):
            if (back + n) % 4 == 0:
                continue
            row = json.loads(line)
            at = day + timedelta(hours=10, minutes=n)
            old = back > 12
            cached, fresh, output, tools = 1_000_000 * (n + 1) + back * 50_000, 20_000 + n, 3_000 + back, back % 5
            row |= {"ts": at.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.000000000+00:00"), "account": id, "family": provider, "req": f"synthetic-{back}-{n}",
                    "model": ("claude-opus-5-6", "claude-haiku-5-5")[n % 2] if provider == "claude" else "gpt-6.3-astra", "tool_calls": tools,
                    "cache_usage": {"input_tokens": fresh + (cached if provider == "codex" else 0), "cached_tokens": cached, "cache_creation_input_tokens": 0, "output_tokens": output}}
            if old:
                del row["tool_calls"], row["cache_usage"]["output_tokens"]
            with open(s.home / "ledger" / f"{at.astimezone(timezone.utc):%Y-%m-%d}.jsonl", "a", encoding="utf-8") as f:
                f.write(json.dumps(row) + "\n")
            key = f"{day:%Y-%m-%d}"
            have = want.setdefault(key, [0, 0, 0])
            have[0] += cached + fresh + (0 if old else output)
            have[1] += 1
            have[2] += 0 if old else tools
    s.errors.clear()
    s.start_core()
    end = time.time() + 10
    while (month := s.api("GET", "/admin/v1/consumption?range=30d"))["incomplete"] and time.time() < end:
        time.sleep(0.2)
    got = {}
    for r in month["rows"]:
        have = got.setdefault(r["at"][:10], [0, 0, 0])
        have[0] += r["cached"] + r["fresh"] + r["written"] + (r["output"] or 0)
        have[1] += r["requests"]
        have[2] += r["tools"] or 0
    got.pop(f"{today:%Y-%m-%d}", None)
    assert got == want, [(k, want[k], got.get(k)) for k in want if want[k] != got.get(k)][:3]
    s.until("!document.querySelector('.banner.bad')", 30)
    end = time.time() + 40  # 처음에 본 빈 그래프는 30초 동안 다시 읽지 않는다
    while not s.k("umetric:tools").count() and time.time() < end:
        s.go(page="usage")
        time.sleep(1)
    s.p.locator(".colslot").first.wait_for()
    s.p.locator(".charts").first.wait_for()
    for width in (1260, 420):
        s.p.set_viewport_size({"width": width, "height": 900})
        for span, columns in (("24h", 24), ("7d", 7), ("30d", 30)):
            s.k(f"urange:{span}").click()
            s.until(f"document.querySelectorAll('.colslot').length==={columns}")
            for metric in ("requests", "tools", "tokens"):
                s.k(f"umetric:{metric}").click()
                s.until(f"document.querySelector('[data-key=\"umetric:{metric}\"]').getAttribute('aria-pressed')==='true'")
                clash = s.p.evaluate("""()=>{const r=[...document.querySelectorAll('.colslot .when span,.colslot .cap span,.lines small span')].map(e=>[e.textContent,e.getBoundingClientRect()]).filter(x=>x[0]&&x[1].width);
                    const hit=[];for(let i=0;i<r.length;i++)for(let j=i+1;j<r.length;j++){const [a,b]=[r[i][1],r[j][1]];if(a.left<b.right-1&&b.left<a.right-1&&a.top<b.bottom-1&&b.top<a.bottom-1)hit.push(r[i][0]+' / '+r[j][0])}return hit}""")
                assert not clash, (width, span, metric, clash)
                s.shot(f"usage-{width}-{span}-{metric}")
            if width == 1260 and span == "30d":
                table = s.p.evaluate("[...document.querySelectorAll('.used table tbody tr')].map(r=>[...r.children].slice(1).reduce((n,x)=>n+Number(x.textContent.replace(/[^0-9]/g,'')),0))")
                assert table[:-1] == [want.get(f"{today - timedelta(days=d):%Y-%m-%d}", [0])[0] for d in range(29, 0, -1)], table
    note = s.p.locator(".used").text_content()
    assert "출력 토큰은 기록되지 않은 요청" in note, note[:300]
    s.p.set_viewport_size({"width": 1260, "height": 900})
    s.k("uby:model").click()
    s.p.get_by_text("gpt-6.3-astra").first.wait_for()
    s.k("upart:cached").click()
    s.shot("usage-without-cache")
    s.k("upart:cached").click()
    s.k("uby:account").click()
    # 숫자표는 펼칠 때 채우고, 로그인이 끊긴 계정은 마지막 값을 지금 값처럼 보이지 않는다
    box = s.p.locator(".chartbox.small:has(details.numbers)").first
    box.locator("details.numbers summary").click()
    s.until("[...document.querySelectorAll('.chartbox.small details[open] tbody tr')].length>0")
    s.pretend("s.accounts.find(a=>a.windows.some(w=>w.observed_at)).login.ok=false")
    s.p.get_by_text("부터 확인 못 함").first.wait_for()
    assert "5시간" in s.p.locator(".chartbox.small thead").first.text_content()
    s.shot("usage-signed-out")
    s.pretend_no_more()
    s.p.evaluate("()=>QB.run('read',{},'')")


@test
def activity(s):
    s.go(page="activity")
    s.p.locator(".event").first.wait_for()
    s.shot("activity")
    assert "undefined" not in s.p.locator("body").inner_text()
    s.p.locator(".event summary").first.click()
    link = s.p.locator(".event details[open] .links button, .event[open] .links button").first
    if link.count():
        link.click()
        s.until("QB.route.page!=='activity'")


@test
def settings(s):
    s.go(page="settings")
    s.k("lang:en").click()
    s.until("document.documentElement.lang==='en'")
    assert s.k("menu:accounts").inner_text().startswith("Accounts")
    s.shot("settings-en")
    s.k("lang:ko").click()
    s.until("document.documentElement.lang==='ko'")
    s.k("theme:dark").click()
    s.until("document.documentElement.dataset.theme==='dark'")
    s.shot("settings-dark")
    s.k("theme:light").click()
    s.k("layout:side").click()
    s.p.locator(".plines.side").wait_for()
    x = s.k("set:gate_weekly_pct")
    x.fill("99")
    assert s.k("set:gate_weekly_pct:save").is_disabled()
    x.fill("80")
    s.k("set:gate_weekly_pct:save").click()
    s.until("QB.state.settings.gate_weekly_pct===80")
    for key, value in (("spread_threshold", 7), ("burst_new_sessions", 0)):
        s.k(f"set:{key}").fill(str(value))
        s.k(f"set:{key}:save").click()
        s.until(f"QB.state.settings.{key}==={value}")
    saved = s.api("GET", "/admin/v1/settings")
    assert saved["gate_weekly_pct"] == 80 and saved["spread_threshold"] == 7, saved


@test
def training_is_chosen_per_account(s):
    """실제 값을 보여 주고, 허용할 때만 먼저 묻고, 받아들여지지 않으면 바뀐 척하지 않는다."""
    fake = s.fake
    id = next(a["id"] for a in s.p.evaluate("QB.state.accounts") if a["provider"] == "claude")
    email = s.account(id, "a.name.email")
    on = lambda: s.p.evaluate("[...document.querySelectorAll('[data-key^=\"training:\"]')].map(b=>b.getAttribute('aria-pressed'))")
    shows = lambda *want: s.until(f"JSON.stringify([...document.querySelectorAll('[data-key^=\"training:\"]')].map(b=>b.getAttribute('aria-pressed')))==={json.dumps(json.dumps(want, separators=(',', ':')))}")
    s.go(page="accounts", account=id)
    shows("false", "false")   # 아직 고르지 않은 계정은 어느 쪽도 고른 것으로 보이지 않는다.
    s.k("training:false").click()
    s.note("쓰지 않게 했습니다")
    shows("true", "false")
    assert fake.training[email] is False
    s.k("training:false").scroll_into_view_if_needed()
    s.shot("training")
    s.k("training:true").click()
    assert s.p.evaluate("document.activeElement.textContent") == "취소"
    s.shot("training-ask")
    s.p.locator("#dialog .foot button").first.click()
    assert fake.training[email] is False and on() == ["true", "false"]
    s.k("training:true").click()
    s.confirm()
    s.note("쓰도록 허용했습니다")
    shows("false", "true")
    assert fake.training[email] is True
    fake.training_takes = False
    s.k("training:false").click()
    s.note("받아들이지 않았습니다")
    shows("false", "true")
    fake.training_takes = True
    s.k("training:false").click()
    shows("true", "false")
    # 화면은 자주 다시 그려지지만 그때마다 제공자에게 묻지는 않는다.
    before = sum(x.endswith("/account/settings") for x in fake.seen)
    for _ in range(5):
        s.p.evaluate("QB.redraw()")
        time.sleep(0.05)
    assert sum(x.endswith("/account/settings") for x in fake.seen) == before
    s.go(page="accounts", account=s.id("studio@one.invalid", "codex"))
    assert on() == []


@test
def names_can_be_hidden(s):
    """켜면 화면과 화면이 받은 상태 어디에도 원래 이름이 없고, 껐다 켜도 같은 모양이다."""
    names = "Object.fromEntries(QB.state.accounts.map(a=>[a.id,[a.provider,a.name.email]]))"
    was = s.p.evaluate(names)

    def turn(on):
        s.go(page="settings")
        s.k("private").click()
        s.until(f"QB.state.settings.private_names==={json.dumps(on)} && QB.state.accounts.some(a=>a.name.email.includes('***'))==={json.dumps(on)}")

    turn(True)
    hidden = s.p.evaluate(names)
    names_never_look_alike(s)
    places = [{"page": p} for p in ("accounts", "conversations", "usage", "activity", "settings")] + [{"page": "accounts", "account": i} for i in was]
    secret = {part for _, email in PEOPLE for part in (email.lower(), email.split("@")[0].lower()) if len(part) > 4 or "@" in part}
    for place in places:
        s.go(**place)
        time.sleep(0.5 if place["page"] == "usage" else 0.1)
        seen = (s.p.evaluate("document.body.outerHTML+JSON.stringify(QB.state)")).lower()
        assert not (told := [x for x in secret if x in seen]), (place, told)
    # 리셋권을 쓰기 전에 묻는 창은 코어가 따로 보내는 이름을 쓴다. 누르지는 않는다.
    s.go(page="accounts", account=next(i for i, (_, email) in was.items() if email == "studio@one.invalid"))
    if s.k("reset:check").count():
        s.k("reset:check").click()
    s.k("reset:use").click()
    s.p.locator("#dialog .foot button").last.wait_for()
    seen = s.p.evaluate("document.getElementById('dialog').outerHTML").lower()
    assert not (told := [x for x in secret if x in seen]), ("reset dialog", told)
    s.shot("names-hidden-reset")
    s.go(page="accounts")
    s.shot("names-hidden")
    turn(False)
    assert s.p.evaluate(names) == was
    turn(True)
    assert s.p.evaluate(names) == hidden
    turn(False)


@test
def keyboard(s):
    s.go(page="accounts")
    s.p.evaluate("document.activeElement.blur()")
    seen = []
    for _ in range(60):
        s.p.keyboard.press("Tab")
        seen.append(s.p.evaluate("(()=>{const e=document.activeElement;const c=getComputedStyle(e);return [e.dataset.key||e.id,c.outlineStyle!='none'&&parseFloat(c.outlineWidth)>=2]})()"))
    assert not [x for x in seen if x[0] and not x[1]], seen
    keys = [x[0] for x in seen]
    assert "menu:conversations" in keys and any(k.startswith("acct:c") for k in keys), keys
    rows = s.p.evaluate("[...document.querySelectorAll('[data-key^=\"acct:c\"]')].map(e=>e.dataset.key)")
    s.k(rows[0]).focus()
    s.p.keyboard.press("ArrowDown")
    s.p.keyboard.press("Enter")
    s.until(f"'acct:'+QB.route.account==={json.dumps(rows[1])}")


@test
def contrast_mode_and_zoom(s):
    id = s.id("alex@one.invalid", "claude")
    s.p.emulate_media(forced_colors="active")
    s.go(page="accounts", account=id)
    time.sleep(0.3)
    s.shot("forced-colors")
    s.p.emulate_media(forced_colors="none")
    s.p.set_viewport_size({"width": 1440, "height": 900})
    time.sleep(0.3)
    s.shot("account-1440")
    tall = s.p.evaluate("[...document.querySelectorAll('.lrow.model .lname')].map(e=>[e.textContent,e.getBoundingClientRect().height,parseFloat(getComputedStyle(e).lineHeight)||20])")
    assert tall and all(h < 1.6 * line for _, h, line in tall), tall
    s.go(page="settings")
    time.sleep(0.3)
    s.shot("settings-1440")
    s.go(page="accounts")
    time.sleep(0.3)
    s.shot("summary-1440")
    s.p.set_viewport_size({"width": 630, "height": 450})
    for route in ({"page": "accounts", "account": id}, {"page": "settings"}, {"page": "conversations"}, {"page": "usage"}, {"page": "activity"}):
        s.go(**route)
        time.sleep(0.2)
        assert s.p.evaluate("document.documentElement.scrollWidth") <= 630, route
    s.p.set_viewport_size({"width": 1260, "height": 700})
    for route in ({"page": "accounts"}, {"page": "accounts", "account": id}, {"page": "settings"}, {"page": "conversations"}, {"page": "usage"}, {"page": "activity"}):
        s.go(**route)
        time.sleep(0.3)
        assert s.p.evaluate("document.documentElement.scrollHeight") <= 700, ("second scroll bar", route)
    s.p.set_viewport_size({"width": 1260, "height": 900})


@test
def core_stops_and_returns(s):
    id = s.id("alex@one.invalid", "claude")
    s.go(page="accounts", account=id)
    s.core.kill()
    s.core.wait()
    s.until("!!document.querySelector('.banner.bad')", 20)
    s.errors.clear()
    assert s.k("main").is_disabled() and s.k(f"keep:{id}:5h").is_disabled()
    s.shot("core-stopped")
    s.k("menu:settings").click()
    assert s.k("file:logs").is_enabled() and s.k("theme:dark").is_disabled()
    s.p.evaluate("()=>{QB.state.keys.push({...QB.state.keys[0],id:'ck-000000',enabled:true});QB.redraw()}")
    s.k("lost:keys").click()
    s.until("document.getElementById('notice').textContent.trim()!==''")
    print("     while the core is stopped:", s.p.locator("#notice").inner_text())
    s.start_core()
    s.until("!document.querySelector('.banner.bad')", 30)
    s.go(page="accounts", account=id)
    s.until("!document.querySelector('[data-key=main]').disabled")


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    if not desktop().startswith("qb-test-"):
        sys.exit("run this through hidden_desktop.py")
    OUT.mkdir(parents=True, exist_ok=True)
    failed = 0
    with sync_playwright() as pw:
        s = Stage(pw)
        try:
            for f in [t for t in TESTS if not sys.argv[1:] or t.__name__ in SETUP or t.__name__ in sys.argv[1:]]:
                s.errors.clear()
                s.pretend_no_more()
                try:
                    f(s)
                    assert not s.errors, s.errors
                    print("ok  ", f.__name__, flush=True)
                except Exception as e:  # noqa: BLE001
                    failed += 1
                    where = [x for x in traceback.extract_tb(e.__traceback__) if x.filename.endswith("app_act.py")]
                    print("FAIL", f.__name__, f"line {where[-1].lineno if where[0].name != 'main' or len(where) == 1 else where[1].lineno}", repr(e)[:700], flush=True)
                    s.shot(f"fail-{f.__name__}")
        finally:
            s.end()
    away = [x for x in s.fake.seen if "consume" in x]
    print(f"{len(TESTS) - failed} / {len(TESTS)}; reset credits used on the fake provider: {len(away)}")
    return failed


if __name__ == "__main__":
    sys.exit(main())
