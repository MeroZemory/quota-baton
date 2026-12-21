"""Exercise the settings page with synthetic responses only. Requires Playwright, cryptography and Edge.

Run python -I crates/qb-tray/tests/settings_ui.py [--screenshots <evidence-dir>].
No production process, account, browser profile or network connection is used.
"""
import argparse
import time
from pathlib import Path
from urllib.parse import urlsplit

from playwright.sync_api import sync_playwright
from cryptography.hazmat.primitives.ciphers.aead import AESGCM

ASSETS = Path(__file__).resolve().parents[1] / "src" / "settings"
ORIGIN = "http://127.0.0.1:47891"
TOKEN = "a1" * 32
AES_KEY = bytes(range(32))
FRAGMENT = TOKEN + "." + AES_KEY.hex()
TEST_KEY = "sk-ant-" + "demo" * 9


def run(browser, language, theme, width, out):
    state = {
        "revision": "mock-v1", "language": language, "theme": theme,
        "paid_revision": "paid-v1", "expires_at": int(time.time()) + 7200,
        "burst_new_sessions": 30, "spread_threshold": 5, "keys": [],
        "gate_weekly_pct": 90, "gate_weekly_pct_max": 98,
        "accounts": [
            dict(id="cl-fixture", provider="claude", label="studio", reserve_5h=0, reserve_7d=15,
                 drain=False, enabled=True, allow_credits=False, spread_threshold=None),
            dict(id="cx-fixture", provider="codex", label="research", reserve_5h=10, reserve_7d=20,
                 drain=False, enabled=True, allow_credits=False, spread_threshold=4, credit_balance=102),
        ],
    }
    calls, errors, nonces = [], [], set()
    mock_error = None

    def route_mock(route):
        request = route.request
        path = urlsplit(request.url).path
        assert request.url == ORIGIN + path
        if path in ("/", "/settings.js", "/settings.css"):
            route.fulfill(path=ASSETS / (path[1:] or "index.html"), headers={
                "Content-Security-Policy": "default-src 'none'; style-src 'self'; script-src 'self'; connect-src 'self'; form-action 'none'",
            })
            return
        assert path == "/api" and request.method == "POST"
        assert request.headers.get("x-qb-session") == TOKEN
        assert AES_KEY.hex() not in str(request.headers) and AES_KEY.hex() not in request.post_data
        assert TEST_KEY not in request.post_data and TEST_KEY not in str(request.headers)
        assert request.headers.get("origin") == ORIGIN
        assert request.headers.get("content-type") == "application/json"
        body = request.post_data_json
        action = body["action"]
        calls.append(action)
        if action in ("add_key", "enable_key", "key_caps"):
            assert body["paid_revision"] == state["paid_revision"]
            assert body["caps"]["daily"] > 0
        if action == "recover_key":
            assert body == {"action":"recover_key", "id":"ck-abcdef",
                            "paid_revision":state["paid_revision"], "acknowledge":True}
        if action == "account":
            assert body["revision"] == state["revision"]
        if action == "add_key":
            encrypted = bytes.fromhex(body["secret"])
            nonce = encrypted[:12]
            assert nonce not in nonces
            nonces.add(nonce)
            assert AESGCM(AES_KEY).decrypt(nonce, encrypted[12:], None) == TEST_KEY.encode()
        if mock_error:
            if mock_error == "saved_unreadable":
                return route.fulfill(json={"ok": True, "state": None,
                    "warning": "Settings saved, but state refresh failed. Refresh to confirm."})
            if mock_error == "Key registered but not enabled":
                assert action == "add_key" and body["enable"] and body["accept_paid"]
            return route.fulfill(json={"ok": False, "error": mock_error})
        if action == "add_key":
            assert body["enable"] is False
            assert body["caps"]["daily"] == 20_000_000 and "accept_paid" not in body
            state["keys"].append(dict(id="ck-abcdef", label=body["label"], enabled=False,
                caps=body["caps"], effective_daily=None, effective_total=None, verified=False, shared_active=False,
                quarantined=False, in_flight=False, daily_spent=120_000))
        elif action == "verify_key":
            state["keys"][0].update(verified=True, effective_daily=20_000_000)
        elif action == "enable_key":
            assert body["accept_paid"] and body["caps"]["daily"] == 20_000_000
            state["keys"][0]["enabled"] = True
        elif action == "disable_key":
            state["keys"][0]["enabled"] = False
        elif action == "recover_key":
            assert all(k["quarantined"] for k in state["keys"])
            for key in state["keys"]:
                key.update(quarantined=False, enabled=False, shared_active=False)
        elif action == "key_caps":
            key = state["keys"][0]
            assert (key["enabled"] or key["shared_active"]) == bool(body.get("accept_paid"))
            assert "enable" not in body
            state["keys"][0]["caps"] = body["caps"]
        elif action == "account":
            account = next(a for a in state["accounts"] if a["id"] == body["id"])
            if body["operation"] == "credits_on":
                assert body["accept_paid"]
                account["allow_credits"] = True
            elif body["operation"] == "enable":
                assert account["paused"]
                account["paused"] = False
            else:
                assert body["operation"] == "credits_off"
                account["allow_credits"] = False
        elif action in ("reserve", "spread", "default_spread", "notifications", "display"):
            assert body["revision"] == state["revision"]
            if action == "reserve":
                assert body["reserve_7d"] == 16 and body["reserve_5h"] == 0
                state["accounts"][0]["reserve_7d"] = 16
            elif action == "spread":
                assert body["spread_threshold"] is None
            elif action == "default_spread":
                if "spread_threshold" in body:
                    assert body["spread_threshold"] == 6 and "gate_weekly_pct" not in body
                    state["spread_threshold"] = 6
                else:
                    assert body["gate_weekly_pct"] == 96.5
                    state["gate_weekly_pct"] = 96.5
            elif action == "notifications":
                assert body["burst_new_sessions"] == 42
            else:
                state["theme"] = body["theme"]
                state["language"] = body["language"]
        else:
            assert action in ("read", "reset_settings")
        if action in ("add_key", "key_caps", "enable_key", "recover_key"):
            state["paid_revision"] = f"paid-{len(calls)}"
        route.fulfill(json={"ok": True, "state": state})

    context = browser.new_context(viewport={"width": width, "height": 900},
                                  reduced_motion="reduce", service_workers="block")
    context.route("**/*", route_mock)
    page = context.new_page()
    page.set_default_timeout(5000)
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.on("console", lambda msg: errors.append(msg.type) if TEST_KEY in msg.text else None)
    page.goto(ORIGIN + "/#" + FRAGMENT)
    page.wait_for_selector("#navigation button")
    assert page.url == ORIGIN + "/"
    assert page.evaluate("localStorage.length + sessionStorage.length") == 0

    def capture(name):
        assert not page.evaluate("document.documentElement.scrollWidth > innerWidth"), (name, width)
        assert TEST_KEY not in page.locator("body").inner_text() and TEST_KEY not in page.content()
        if out:
            page.screenshot(path=out / f"{language}-{theme}-{width}-{name}.png", full_page=True)
        if width == 1024:
            page.evaluate("document.documentElement.style.fontSize = '200%'")
            if out:
                page.screenshot(path=out / f"scaled-{name}.png", full_page=True)
            assert not page.evaluate("document.documentElement.scrollWidth > innerWidth"), (name, "200%")
            page.evaluate("document.documentElement.style.removeProperty('font-size')")

    def go(name):
        page.click(f'[data-page="{name}"]')

    def click(name, index=None):
        which = "" if index is None else f'[data-index="{index}"]'
        page.click(f'[data-action="{name}"]{which}')

    def done():
        page.wait_for_selector('#content[aria-busy="false"]')
        assert not page.locator("#error").inner_text(), calls[-1]

    def confirm():
        # A native <dialog> queues its close event after the button click returns.
        page.wait_for_selector("#confirm[open]")
        assert page.evaluate("document.activeElement.id") == "cancel"
        if page.locator("#acknowledge").count():
            assert not page.is_checked("#acknowledge") and page.is_disabled("#accept")
            page.check("#acknowledge")
        with page.expect_response(ORIGIN + "/api"):
            page.click("#accept")

    capture("accounts")
    click("edit_account", 0)
    capture("account")
    page.fill("#reserve_7d", "101")
    page.click("#save")
    assert page.locator("#reserve_7d").get_attribute("aria-invalid") == "true"
    page.fill("#reserve_7d", "16")
    mock_error = "conflict"
    page.click("#save")
    page.wait_for_selector("#error")
    assert page.input_value("#reserve_7d") == "16"
    mock_error = None
    page.click("#save")
    done()
    click("edit_account", 1)
    click("account_credits_on")
    capture("credit-confirm")
    page.keyboard.press("Escape")
    assert "account" not in calls
    click("account_credits_on")
    confirm()
    done()
    state["accounts"][0]["paused"] = True
    page.click("#refresh")
    done()
    click("edit_account", 0)
    assert page.locator('[data-action="account_enable"]').count()
    click("account_enable")
    done()
    assert not state["accounts"][0]["paused"]
    go("keys")
    capture("keys-empty")
    click("new_key")
    assert page.input_value("#daily") == "" and not page.is_checked("#activate") and page.is_disabled("#activate")
    capture("add")
    page.fill("#label", "common")
    page.set_input_files("#keyfile", {"name":"multiple.txt", "mimeType":"text/plain",
                                      "buffer":(TEST_KEY + "\n" + TEST_KEY).encode()})
    page.wait_for_selector("#error")
    assert not page.input_value("#secret")
    page.set_input_files("#keyfile", {"name":"sample.txt", "mimeType":"text/plain",
                                      "buffer":("synthetic=" + TEST_KEY).encode()})
    page.wait_for_function("document.querySelector('#secret').value.length > 0")
    assert page.get_attribute("#secret", "type") == "password"
    for invalid in ["", "0", "1e3", "-1", "0.0000001"]:
        page.fill("#daily", invalid)
        page.click("#save")
        assert page.get_attribute("#daily", "aria-invalid") == "true" and "add_key" not in calls
    page.fill("#daily", "20.00")
    capture("daily")
    page.click("#save")
    done()
    capture("registered")
    assert not page.locator('[data-action="activate_key"]').count()
    click("edit_key")
    assert page.is_disabled("#activate")
    click("cancel")
    click("verify_key")
    done()
    capture("verified")
    click("edit_key")
    page.click("summary")
    page.fill("#per_request", "0.000001")
    capture("limits")
    page.click("#save")
    done()
    assert state["keys"][0]["caps"]["per_request"] == 1
    click("activate_key")
    page.click("#save")
    capture("paid-confirm")
    assert page.evaluate("document.activeElement.id") == "cancel"
    page.keyboard.press("Escape")
    assert "enable_key" not in calls
    page.click("#save")
    confirm()
    done()
    capture("active")
    click("edit_key")
    page.fill("#daily", "19")
    page.click("#save")
    page.keyboard.press("Escape")
    assert calls.count("key_caps") == 1
    page.click("#save")
    confirm()
    done()
    assert calls.count("key_caps") == 2
    click("disable_key")
    done()
    state["keys"][0].update(shared_active=True, effective_total=41_000_000)
    page.click("#refresh")
    done()
    assert "$41.00" in page.locator("#content").inner_text()
    click("edit_key")
    page.fill("#daily", "18")
    page.click("#save")
    capture("shared-confirm")
    assert not page.is_checked("#activate")
    page.keyboard.press("Escape")
    assert calls.count("key_caps") == 2
    mock_error = "API key settings changed. Refresh and try again."
    page.click("#save")
    confirm()
    page.wait_for_selector("#error")
    assert page.input_value("#daily") == "18"
    mock_error = None
    page.click("#save")
    confirm()
    done()
    assert not state["keys"][0]["enabled"] and calls.count("enable_key") == 1
    # A quarantined organization may still have enabled keys. Recovery must
    # leave every associated key disabled and preserve the previously set caps.
    state["keys"][0].update(quarantined=True, enabled=True, shared_active=True)
    state["keys"].append(dict(state["keys"][0],id="ck-abc123",label="same organization"))
    page.click("#refresh")
    done()
    assert page.locator('[data-action="recover_key"]').count() == 2
    assert page.locator('[data-action="disable_key"]').count() == 2
    assert not page.locator('[data-action="activate_key"]').count()
    if width == 1024:
        direct = context.new_page()
        direct.goto(ORIGIN + "/#" + FRAGMENT + ".ck-abcdef")
        direct.wait_for_selector('[data-action="recover_key"][data-index="0"]')
        assert not direct.locator("#key-form").count() and direct.url == ORIGIN + "/"
        direct.close()
    capture("quarantined")
    click("recover_key", 0)
    assert page.locator("#acknowledge").count() and page.is_disabled("#accept")
    capture("recover-confirm")
    page.keyboard.press("Escape")
    assert "recover_key" not in calls
    mock_error = "Cannot recover because the request charge is uncertain"
    click("recover_key", 0)
    confirm()
    page.wait_for_selector("#error")
    assert page.locator('[data-action="recover_key"]').count() == 2
    mock_error = None
    previous_caps = state["keys"][0]["caps"].copy()
    click("recover_key", 0)
    confirm()
    done()
    assert all(not key["enabled"] and not key["quarantined"] for key in state["keys"])
    assert state["keys"][0]["caps"] == previous_caps
    assert page.locator('[data-action="activate_key"]').count() == 2
    assert not page.locator('[data-action="recover_key"]').count()
    state["keys"].pop()
    page.click("#refresh")
    done()
    click("new_key")
    page.fill("#label", "second")
    page.fill("#secret", TEST_KEY)
    page.fill("#daily", "10")
    page.check("#activate")
    page.click("#save")
    page.keyboard.press("Escape")
    assert calls.count("add_key") == 1
    mock_error = "Key registered but not enabled"
    page.click("#save")
    confirm()
    page.wait_for_selector("#error")
    assert not page.locator("#secret").count() and not page.locator("#save").count()
    capture("partial")
    mock_error = None
    page.click("#refresh")
    done()
    go("switch")
    capture("switch")
    page.fill("#default-threshold", "6")
    click("edit_spread", 1)
    page.wait_for_selector("#confirm[open]")
    page.keyboard.press("Escape")
    assert page.input_value("#default-threshold") == "6"
    page.click("#save")
    done()
    assert state["spread_threshold"] == 6 and state["accounts"][1]["spread_threshold"] == 4
    assert page.input_value("#weekly-placement") == "90"
    page.fill("#weekly-placement", "99")
    before_save = len(calls)
    page.click("#save")
    assert len(calls) == before_save
    assert page.get_attribute("#weekly-placement", "aria-invalid") == "true"
    page.fill("#weekly-placement", "96.5")
    page.click("#save")
    done()
    assert page.input_value("#weekly-placement") == "96.5"
    click("edit_spread", 1)
    page.fill("#threshold", "")
    capture("spread")
    page.click("#save")
    done()
    go("reset")
    capture("reset")
    click("reset_settings")
    done()
    go("notifications")
    capture("notifications")
    page.fill("#burst", "42")
    mock_error = "saved_unreadable"
    page.click("#save")
    page.wait_for_selector("#error")
    assert not page.locator("#save,#navigation button").count()
    capture("saved-refresh")
    mock_error = None
    page.click("#refresh")
    done()
    page.fill("#burst", "42")
    page.click("#save")
    done()
    go("display")
    capture("display")
    page.select_option("#language", "en" if language == "ko" else "ko")
    page.select_option("#theme", "light" if theme == "dark" else "dark")
    page.click("#save")
    done()
    assert page.get_attribute("html", "lang") != language
    assert page.get_attribute("html", "data-theme") != theme
    state["accounts"][0]["label"] = "가나다" * 34 + "<svg onload=alert(1)>"
    page.click("#refresh")
    done()
    go("accounts")
    assert not page.locator("#content svg[onload]").count()
    capture("long-account")
    click("edit_account", 0)
    capture("long-title")
    if width == 360:
        assert page.locator("h1").bounding_box()["width"] >= page.locator("header").bounding_box()["width"] * 0.9
    go("keys")
    if width == 1024:
        for target, editor, new_key in [
            ("ck-abcdef", True, False),
            ("ck-000000", False, False),
            ("add-key", True, True),
        ]:
            direct = context.new_page()
            direct.goto(ORIGIN + "/#" + FRAGMENT + "." + target)
            direct.wait_for_selector('#navigation [data-page="keys"][aria-current="page"]')
            assert direct.url == ORIGIN + "/"
            assert bool(direct.locator("#key-form").count()) == editor
            assert bool(direct.locator("#secret").count()) == new_key
            if editor:
                direct.click("#refresh")
                direct.wait_for_selector('#content[aria-busy="false"]')
                assert not direct.locator("#key-form").count()
            direct.close()
        before = len(calls)
        invalid = context.new_page()
        invalid.goto(ORIGIN + "/#" + FRAGMENT + ".ck-invalid")
        invalid.wait_for_selector("#error")
        assert invalid.url == ORIGIN + "/" and len(calls) == before
        invalid.close()
    click("new_key")
    page.fill("#secret", TEST_KEY)
    page.fill("#label", "expired")
    page.fill("#daily", "9")
    before = len(calls)
    page.evaluate("Date.now = () => Number.MAX_SAFE_INTEGER")
    page.click("#save")
    page.wait_for_selector("#error")
    assert len(calls) == before and not page.locator("#secret,#save,#navigation button").count()
    assert len(nonces) == 2
    assert not errors, errors
    print(f"PASS {language} {theme} {width}px: {len(calls)} API calls", flush=True)
    context.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--screenshots", type=Path)
    options = parser.parse_args()
    if options.screenshots:
        options.screenshots.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as pw:
        edge = pw.chromium.launch(channel="msedge", headless=True, args=["--disable-background-networking"])
        for args in [("ko", "light", 1280), ("en", "dark", 360),
                     ("en", "light", 1024), ("ko", "dark", 360)]:
            run(edge, *args, options.screenshots)
        edge.close()
