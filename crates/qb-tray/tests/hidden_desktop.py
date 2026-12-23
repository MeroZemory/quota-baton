"""명령 하나를 보이지 않는 Win32 데스크톱에서 실행한다.

사용자 화면에 창을 띄우거나 포커스를 가져가지 않으려고 쓴다. 자식 프로세스는 같은
데스크톱을 물려받고, 명령이 끝나면 남은 자식까지 함께 끝난다. SwitchDesktop은 부르지 않는다.

    python -I crates/qb-tray/tests/hidden_desktop.py cargo test -p qb-tray ...
"""
import ctypes
import ctypes.wintypes as w
import os
import shutil
import subprocess
import sys
import threading

k = ctypes.WinDLL("kernel32", use_last_error=True)
u = ctypes.WinDLL("user32", use_last_error=True)
P = ctypes.c_void_p


class Startup(ctypes.Structure):
    _fields_ = [("cb", w.DWORD), ("reserved", w.LPWSTR), ("desktop", w.LPWSTR), ("title", w.LPWSTR),
                *[(n, w.DWORD) for n in ("x", "y", "cx", "cy", "chars_x", "chars_y", "fill", "flags")],
                ("show", w.WORD), ("reserved_size", w.WORD), ("reserved2", P),
                ("stdin", w.HANDLE), ("stdout", w.HANDLE), ("stderr", w.HANDLE)]


class Process(ctypes.Structure):
    _fields_ = [("process", w.HANDLE), ("thread", w.HANDLE), ("pid", w.DWORD), ("tid", w.DWORD)]


class Limits(ctypes.Structure):
    _fields_ = [("process_time", ctypes.c_int64), ("job_time", ctypes.c_int64), ("flags", w.DWORD),
                ("min_ws", ctypes.c_size_t), ("max_ws", ctypes.c_size_t), ("active", w.DWORD),
                ("affinity", ctypes.c_size_t), ("priority", w.DWORD), ("scheduling", w.DWORD),
                ("io", ctypes.c_uint64 * 6), ("memory", ctypes.c_size_t * 4)]


def must(ok, what):
    if not ok:
        raise ctypes.WinError(ctypes.get_last_error(), what)
    return ok


for f, args in ((u.CreateDesktopW, (w.LPCWSTR, P, P, w.DWORD, w.DWORD, P)), (k.CreateJobObjectW, (P, w.LPCWSTR)),
                (k.GetStdHandle, (w.DWORD,))):
    f.restype, f.argtypes = P, args
u.SetThreadDesktop.argtypes = (P,)
u.DefWindowProcW.restype, u.DefWindowProcW.argtypes = ctypes.c_ssize_t, (P, w.UINT, ctypes.c_size_t, ctypes.c_ssize_t)
u.CreateWindowExW.restype = P
u.CreateWindowExW.argtypes = (w.DWORD, w.LPCWSTR, w.LPCWSTR, w.DWORD, *[ctypes.c_int] * 4, P, P, P, P)
k.SetInformationJobObject.argtypes = (P, ctypes.c_int, P, w.DWORD)
k.AssignProcessToJobObject.argtypes = (P, w.HANDLE)
k.SetHandleInformation.argtypes = (P, w.DWORD, w.DWORD)
k.CreateProcessW.argtypes = (w.LPCWSTR, w.LPWSTR, P, P, w.BOOL, w.DWORD, P, w.LPCWSTR, P, P)


Proc = ctypes.WINFUNCTYPE(ctypes.c_ssize_t, P, w.UINT, ctypes.c_size_t, ctypes.c_ssize_t)


class Class(ctypes.Structure):
    _fields_ = [("style", w.UINT), ("proc", Proc), ("a", ctypes.c_int), ("b", ctypes.c_int), ("instance", P),
                ("icon", P), ("cursor", P), ("brush", P), ("menu", w.LPCWSTR), ("name", w.LPCWSTR)]


def taskbar(desktop, ready):
    """트레이는 아이콘을 등록하지 못하면 끝난다. 새 데스크톱에는 작업 표시줄이 없으므로,
    등록(COPYDATA 1)만 받아 주고 아이콘 위치 같은 나머지는 모른다고 답하는 창을 둔다."""
    must(u.SetThreadDesktop(desktop), "SetThreadDesktop")

    @Proc
    def answer(window, message, wparam, lparam):
        if message == 0x4A:  # WM_COPYDATA
            return int(ctypes.cast(lparam, ctypes.POINTER(ctypes.c_size_t))[0] == 1)
        return u.DefWindowProcW(window, message, wparam, lparam)

    kind = Class(proc=answer, name="Shell_TrayWnd")
    must(u.RegisterClassW(ctypes.byref(kind)), "RegisterClassW")
    must(u.CreateWindowExW(0, "Shell_TrayWnd", None, 0, 0, 0, 0, 0, None, None, None, None), "taskbar")
    ready.set()
    message = w.MSG()
    while u.GetMessageW(ctypes.byref(message), None, 0, 0) > 0:
        u.DispatchMessageW(ctypes.byref(message))


def main(command):
    if not command:
        sys.exit(__doc__)
    name = f"qb-test-{os.getpid()}"
    desktop = must(u.CreateDesktopW(name, None, None, 0, 0x10000000, None), "CreateDesktopW")  # GENERIC_ALL
    ready = threading.Event()
    threading.Thread(target=taskbar, args=(desktop, ready), daemon=True).start()
    if not ready.wait(10):
        sys.exit("no taskbar on the hidden desktop")
    job = must(k.CreateJobObjectW(None, None), "CreateJobObjectW")
    limits = Limits(flags=0x2000)  # KILL_ON_JOB_CLOSE
    must(k.SetInformationJobObject(job, 9, ctypes.byref(limits), ctypes.sizeof(limits)), "job limits")
    start = Startup(cb=ctypes.sizeof(Startup), desktop=name, flags=0x100)  # USESTDHANDLES
    for field, which in (("stdin", -10), ("stdout", -11), ("stderr", -12)):
        handle = k.GetStdHandle(which & 0xFFFFFFFF)
        k.SetHandleInformation(handle, 1, 1)
        setattr(start, field, handle)
    program = shutil.which(command[0]) or command[0]
    line = ctypes.create_unicode_buffer(subprocess.list2cmdline([program, *command[1:]]))
    made = Process()
    must(k.CreateProcessW(None, line, None, None, True, 0x4, None, None, ctypes.byref(start), ctypes.byref(made)), program)
    must(k.AssignProcessToJobObject(job, made.process), "AssignProcessToJobObject")
    k.ResumeThread(made.thread)
    k.WaitForSingleObject(made.process, 0xFFFFFFFF)
    code = w.DWORD()
    k.GetExitCodeProcess(made.process, ctypes.byref(code))
    return code.value


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
