#!/usr/bin/env python3
"""The portable copy's window, for upgrade-portable.ps1. Windows only.

  portable.py start FOLDER           open FOLDER's "Start Lodestar.cmd" in a window of its own; prints its process id
  portable.py stop WINDOW PROGRAM    press Ctrl+C in that window; PROGRAM must then end by itself, with 0

A program can only press Ctrl+C in its own console, so `stop` leaves its own and joins the window's. PROGRAM is never
killed: that would hide a fault in its clean stop. What's left then is the launcher's cmd.exe, waiting for a key
("Lodestar stopped."), and that's closed as a person closes the window.
"""
import ctypes
import os
import subprocess
import sys

STOP_WAIT = 90  # seconds: longer than Lodestar's own limit for a full stop
CREATE_NEW_CONSOLE = 0x10
PROCESS_TERMINATE, PROCESS_QUERY_LIMITED_INFORMATION, SYNCHRONIZE = 0x1, 0x1000, 0x100000


def windows():
    from ctypes import wintypes as w
    k = ctypes.WinDLL("kernel32", use_last_error=True)
    k.OpenProcess.restype = w.HANDLE
    k.OpenProcess.argtypes = [w.DWORD, w.BOOL, w.DWORD]
    k.QueryFullProcessImageNameW.argtypes = [w.HANDLE, w.DWORD, w.LPWSTR, ctypes.POINTER(w.DWORD)]
    k.WaitForSingleObject.argtypes = [w.HANDLE, w.DWORD]
    k.GetExitCodeProcess.argtypes = [w.HANDLE, ctypes.POINTER(w.DWORD)]
    k.TerminateProcess.argtypes = [w.HANDLE, w.UINT]
    k.SetConsoleCtrlHandler.argtypes = [ctypes.c_void_p, w.BOOL]
    return k


def need(ok, what):
    if not ok:
        raise SystemExit(f"::error::{what} (Windows error {ctypes.get_last_error()})")
    return ok


def start(folder):
    k = windows()
    # A CI runner may have Ctrl+C switched off, and a new process inherits that.
    need(k.SetConsoleCtrlHandler(None, False), "couldn't allow Ctrl+C")
    window = subprocess.Popen(["cmd.exe", "/c", "Start Lodestar.cmd"], cwd=folder, creationflags=CREATE_NEW_CONSOLE)
    print(window.pid)


def image(k, process):
    size = ctypes.c_ulong(32768)
    name = ctypes.create_unicode_buffer(size.value)
    need(k.QueryFullProcessImageNameW(process, 0, name, ctypes.byref(size)), "couldn't read a process's name")
    return os.path.normcase(os.path.realpath(name.value))


def stop(window, program):
    k = windows()
    k.FreeConsole()
    need(k.AttachConsole(window), "couldn't join the launcher's window")
    need(k.SetConsoleCtrlHandler(None, True), "couldn't ignore our own Ctrl+C")
    ids = (ctypes.c_ulong * 64)()
    n = need(k.GetConsoleProcessList(ids, 64), "couldn't list the window's processes")
    want, found = os.path.normcase(os.path.realpath(program)), []
    for pid in ids[:n]:
        process = k.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, False, pid)
        if process and image(k, process) == want:
            found.append(process)
    if len(found) != 1:
        raise SystemExit(f"::error::{len(found)} copies of the program run in the launcher's window, not 1")
    need(k.GenerateConsoleCtrlEvent(0, 0), "couldn't press Ctrl+C")
    if k.WaitForSingleObject(found[0], STOP_WAIT * 1000) != 0:
        raise SystemExit(f"::error::Lodestar still runs {STOP_WAIT} s after Ctrl+C")
    code = ctypes.c_ulong()
    need(k.GetExitCodeProcess(found[0], ctypes.byref(code)), "couldn't read how Lodestar ended")
    k.FreeConsole()
    if code.value != 0:
        raise SystemExit(f"::error::Lodestar ended with {code.value} after Ctrl+C")
    launcher = k.OpenProcess(PROCESS_TERMINATE | SYNCHRONIZE, False, window)
    if launcher:  # it may have ended by itself
        k.TerminateProcess(launcher, 0)
        k.WaitForSingleObject(launcher, 10_000)
    print("stopped with Ctrl+C, exit code 0")


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "start":
        start(sys.argv[2])
    elif len(sys.argv) == 4 and sys.argv[1] == "stop":
        stop(int(sys.argv[2]), sys.argv[3])
    else:
        raise SystemExit(__doc__)
