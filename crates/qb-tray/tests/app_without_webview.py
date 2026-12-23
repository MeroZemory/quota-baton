"""WebView2가 없는 PC에서 앱 창이 이유를 말하고 끝나는지 본다.

hidden_desktop.py로 실행한다: python -I hidden_desktop.py python app_without_webview.py <quota-baton-app.exe>
"""
import ctypes
import os
import subprocess
import sys
import tempfile
import time
from ctypes import wintypes

user32 = ctypes.WinDLL("user32", use_last_error=True)
user32.GetThreadDesktop.restype = wintypes.HANDLE
user32.GetDlgItem.restype = wintypes.HWND
user32.GetDlgItem.argtypes = [wintypes.HWND, ctypes.c_int]
user32.EnumDesktopWindows.argtypes = [wintypes.HANDLE, ctypes.c_void_p, wintypes.LPARAM]
user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
user32.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
WM_CLOSE = 0x0010


def windows_of(pid):
    found = []

    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def see(hwnd, _):
        owner = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
        if owner.value == pid and user32.IsWindowVisible(hwnd):
            found.append(hwnd)
        return True

    user32.EnumDesktopWindows(user32.GetThreadDesktop(ctypes.windll.kernel32.GetCurrentThreadId()), see, 0)
    return found


def text(hwnd):
    out = ctypes.create_unicode_buffer(1024)
    user32.GetWindowTextW(hwnd, out, 1024)
    return out.value


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    with tempfile.TemporaryDirectory() as home, tempfile.TemporaryDirectory() as empty:
        env = {**os.environ, "QB_HOME": home, "WEBVIEW2_BROWSER_EXECUTABLE_FOLDER": empty}
        app = subprocess.Popen([sys.argv[1]], env=env)
        try:
            end = time.monotonic() + 15
            while not (shown := windows_of(app.pid)) and app.poll() is None and time.monotonic() < end:
                time.sleep(0.1)
            assert len(shown) == 1, f"windows: {len(shown)}, exit: {app.poll()}"
            said = text(user32.GetDlgItem(shown[0], 0xFFFF))
            assert "WebView2" in said, said
            user32.PostMessageW(shown[0], WM_CLOSE, 0, 0)
            assert app.wait(10) == 1, app.returncode
            print("ok: " + said.replace("\n", " "))
        finally:
            if app.poll() is None:
                app.kill()


main()
