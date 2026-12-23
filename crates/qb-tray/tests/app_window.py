"""app_walk.rs의 손: 앱 창의 페이지와 프로세스를 들여다본다.

한 줄에 요청 하나(JSON), 한 줄에 답 하나. 시험이 띄운 창에만 붙는다.
"""
import json
import sys
import time

import psutil
from playwright.sync_api import sync_playwright


def tree(pid):
    root = psutil.Process(pid)
    rows = []
    for p in [root, *root.children(recursive=True)]:
        try:
            m = p.memory_full_info()
            rows.append({"pid": p.pid, "name": p.name(), "started": p.create_time(),
                         "private_mb": round(m.private / 2**20, 1), "uss_mb": round(m.uss / 2**20, 1)})
        except psutil.NoSuchProcess:
            pass
    return rows


def alive(rows):
    left = []
    for r in rows:
        try:
            if psutil.Process(r["pid"]).create_time() == r["started"]:
                left.append(r["name"])
        except psutil.NoSuchProcess:
            pass
    return left


def main():
    page = None
    with sync_playwright() as pw:
        for line in sys.stdin:
            ask = json.loads(line)
            try:
                if "connect" in ask:
                    end = time.monotonic() + 15
                    while True:
                        try:
                            browser = pw.chromium.connect_over_cdp(f"http://127.0.0.1:{ask['connect']}", timeout=2000)
                            page = next(p for c in browser.contexts for p in c.pages)
                            break
                        except Exception:
                            if time.monotonic() > end:
                                raise
                            time.sleep(0.1)
                    out = page.url
                elif "js" in ask:
                    out = page.evaluate(ask["js"])
                elif "wait" in ask:
                    # Playwright의 기다리기는 eval을 쓰는데, 이 페이지의 CSP는 eval을 막는다.
                    end = time.monotonic() + ask.get("ms", 10000) / 1000
                    while not (out := bool(page.evaluate(ask["wait"]))) and time.monotonic() < end:
                        time.sleep(0.05)
                elif "fill" in ask:
                    page.fill(ask["fill"], ask["text"])
                    out = True
                elif "click" in ask:
                    page.click(ask["click"], timeout=5000)
                    out = True
                elif "shot" in ask:
                    page.screenshot(path=ask["shot"])
                    out = True
                elif "tree" in ask:
                    out = tree(ask["tree"])
                elif "alive" in ask:
                    out = alive(ask["alive"])
                else:
                    raise ValueError("unknown request")
                answer = {"value": out}
            except Exception as e:  # noqa: BLE001
                answer = {"error": str(e).splitlines()[0] if str(e) else type(e).__name__}
            print(json.dumps(answer, ensure_ascii=False), flush=True)


main()
