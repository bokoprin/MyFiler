"""Windows + pywin32. Run after cargo build --release, without changing the active desktop."""
import os
from pathlib import Path
import tempfile
import time

import win32api
import win32event
import win32gui as gui
import win32process as process
import win32service

EXE = Path(__file__).resolve().parents[1] / "target/release/MyFiler.exe"
WM_COMMAND, NEW_TAB, CLOSE_TAB, UP, REFRESH = 273, 4003, 4004, 2003, 2004
LVM = 4096


def wait_for(label, check):
    start = time.monotonic()
    while time.monotonic() - start < 8:
        value = check()
        if value:
            print(label, round((time.monotonic() - start) * 1000), "ms")
            return value
        time.sleep(0.025)
    raise AssertionError(label)


def check_window(desktop, root):
    def controls():
        try:
            for hwnd in desktop.EnumDesktopWindows():
                if gui.GetClassName(hwnd) == "MyFilerMainWindow":
                    return hwnd, gui.GetDlgItem(hwnd, 2007), gui.GetDlgItem(hwnd, 2008)
        except win32api.error:
            return None

    main, listing, status = wait_for("window", controls)

    def command(cmd):
        gui.SendMessage(main, WM_COMMAND, cmd, 0)

    def count():
        return gui.SendMessage(listing, LVM + 4, 0, 0)

    def selection():
        return (gui.SendMessage(listing, LVM + 50, 0, 0),
                gui.SendMessage(listing, LVM + 12, -1, 1),
                gui.SendMessage(listing, LVM + 39, 0, 0))

    wait_for("initial", lambda: count() == 1 and "1 バイト" in gui.GetWindowText(status))
    f = root / "test.txt"
    f.write_bytes(b"x" * 8192)
    wait_for("overwrite", lambda: "8 KB" in gui.GetWindowText(status))
    command(NEW_TAB)
    wait_for("new tab", lambda: count() == 1 and "読み込み中" not in gui.GetWindowText(status))
    command(UP)
    wait_for("parent", lambda: count() == 2)
    command(CLOSE_TAB)
    wait_for("restore tab", lambda: count() == 1 and str(root) in gui.GetWindowText(main))
    time.sleep(0.4)
    assert str(root) in gui.GetWindowText(main)
    command(UP)
    wait_for("parent before failed back", lambda: count() == 2)
    moved = root.with_name("moved")
    root.rename(moved)
    command(2001)  # Back, now pointing at a missing folder
    dialog = wait_for("missing folder", lambda: next(
        (h for h in desktop.EnumDesktopWindows() if gui.GetClassName(h) == "#32770"
         and gui.GetWindowText(h) == "MyFiler"), None))
    time.sleep(0.25)
    gui.PostMessage(dialog, 16, 0, 0)  # WM_CLOSE
    wait_for("dismiss", lambda: not gui.IsWindow(dialog))
    moved.rename(root)
    command(2001)
    wait_for("back after retry", lambda: count() == 1 and str(root) in gui.GetWindowText(main))
    command(2002)
    wait_for("forward", lambda: count() == 2)
    command(2001)
    wait_for("back", lambda: count() == 1)
    time.sleep(0.25)
    folder = root / "追加"
    folder.mkdir()
    wait_for("folder", lambda: count() == 2)
    folder.rmdir()
    wait_for("remove folder", lambda: count() == 1)
    for i in range(150):
        (root / f"item{i:04}.txt").touch()
    wait_for("burst", lambda: count() == 151)
    for y in (48, 75, 100):
        point = (y << 16) + 80
        gui.PostMessage(listing, 513, 9, point)
        gui.PostMessage(listing, 514, 8, point)
    wait_for("multiple selection", lambda: selection()[0] >= 2)
    gui.SendMessage(listing, LVM + 19, 120, 0)
    original = selection()
    assert original[2] > 0
    (root / "zzz.txt").touch()
    wait_for("append", lambda: count() == 152)
    assert selection() == original, (original, selection())
    command(REFRESH)
    time.sleep(0.6)
    assert selection() == original, (original, selection())
    seen = set()
    for i in range(25):
        (root / f"zzz{i}").touch()
        time.sleep(0.05)
        seen.add(count())
    wait_for("continuous writes", lambda: count() == 177)
    assert len(seen) > 2 and selection() == original, (seen, original, selection())
    print("selection, focus, scroll", selection())


def main():
    name = f"MyFilerRegression-{os.getpid()}"
    desktop = win32service.CreateDesktop(name, 0, 0x1ff, None)
    startup = process.STARTUPINFO()
    startup.lpDesktop = name
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp) / "child"
        root.mkdir()
        (root / "test.txt").write_bytes(b"a")
        (root.parent / "other").touch()
        handle, _, _, _ = process.CreateProcess(
            str(EXE), f'"{EXE}" "{root}"', None, None, False, 0, None, None, startup)
        try:
            check_window(desktop, root)
        finally:
            # Only terminate our isolated instance, without saving test tabs to settings.
            if win32event.WaitForSingleObject(handle, 0) == win32event.WAIT_TIMEOUT:
                win32api.TerminateProcess(handle, 0)
                win32event.WaitForSingleObject(handle, 3000)


if __name__ == "__main__":
    main()
