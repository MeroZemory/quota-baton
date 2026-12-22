"""Invoked from settings_browser.rs using a fresh, private synthetic QB_HOME."""
import json
import os
from pathlib import Path
import sys
import tomllib
import urllib.request
from playwright.sync_api import sync_playwright

home = Path(os.environ["QB_HOME"])
port = tomllib.loads((home / "config.toml").read_text())["server"]["admin_port"]
target = "http://127.0.0.1:%d/admin/v1/" % port
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def state(path="settings"):
    req = urllib.request.Request(target + path, headers={
        "Authorization": "Bearer " + (home / "admin.token").read_text().strip()
    })
    with opener.open(req, timeout=3) as response:
        return json.load(response)


def check():
    pid = int(os.environ["QB_TEST_PID"])
    assert pid == state("health")["pid"]
    assert not state("state")["accounts"]
    url = sys.stdin.read()
    origin = url.split("/#")[0]
    assert origin.startswith("http://127.0.0.1:")
    initial = state()
    secret = "sk-ant-" + "synthetic" * 4
    with sync_playwright() as p:
        browser = p.chromium.launch(channel="msedge", headless=True)
        page = browser.new_page()
        page.set_default_timeout(7000)
        page.route("**/*", lambda route: route.continue_() if route.request.url.startswith(origin + "/") else route.abort())
        sent = []
        page.on("request", lambda req: sent.append((req.post_data or "").find(secret) == -1))
        page.goto(url)
        page.wait_for_selector(".slist")
        assert not page.evaluate("location.hash")
        assert page.request.post(origin + "/api", data={"action":"read"}).status in (401,403)

        def save(selector="#save"):
            with page.expect_response(origin + "/api") as response:
                page.click(selector)
            data = response.value.json()
            assert data["ok"] and data["state"] and not data.get("warning")
            page.wait_for_selector('#content[aria-busy="false"]')

        def go(name):
            if page.is_visible("#back"):
                page.click("#back")
            page.click(f'[data-row="{name}"] .go')

        def choose(row, value):
            if not page.is_visible(f"#choice-{row}-{value}"):
                page.click(f'[data-row="{row}"] .go')
            save(f"#choice-{row}-{value}")

        choose("lang", "en")
        choose("theme", "dark")
        assert state()["limit_layout"] == "stacked" and state()["limit_text"] == "inline"
        choose("density", "above")
        assert state()["limit_text"] == "above"
        choose("density", "inline")
        assert state()["limit_text"] == "inline"
        assert page.get_attribute("html", "lang") == "en"
        assert page.get_attribute("html", "data-theme") == "dark"
        assert state()["revision"] != initial["revision"]
        go("burst")
        page.fill("#burst", "42")
        save("#save-burst")
        assert state()["runtime"]["burst_new_sessions"] == 42
        go("spread")
        page.fill("#default-threshold", "7")
        page.fill("#weekly-placement", "96.5")
        save()
        routing = state()
        assert routing["runtime"]["spread_threshold"] == 7
        assert routing["gate_weekly_pct"] == routing["runtime"]["gate_weekly_pct"] == 96.5
        assert routing["gate_weekly_near_reset_pct"] == initial["gate_weekly_near_reset_pct"]
        go("cost")
        page.click('[data-action="new_key"]')
        assert not page.input_value("#daily") and not page.is_checked("#activate")
        page.fill("#label", "demo")
        page.fill("#secret", secret)
        page.fill("#daily", "12.34")
        save()
        assert all(sent)
        assert pid == state("health")["pid"]
        assert secret.encode() not in (home / "api-keys/state.json").read_bytes()
        browser.close()
    print("Same core PID. Browser, authenticated settings, live thresholds and encrypted key registration passed.")


if __name__ == "__main__":
    check()
