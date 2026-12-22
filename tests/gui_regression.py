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


def wait_for(label, check, timeout=8):
    start = time.monotonic()
    while time.monotonic() - start < timeout:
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
    check_edits(main, listing, root, count)
    check_hidden_in_tree(main)


def check_edits(main, listing, root, count):
    """名前の変更とアドレス欄。編集中に一覧の行がずれても、選んだファイルの名前が変わること。"""
    def key(hwnd, vk):
        gui.PostMessage(hwnd, 256, vk, 0)

    def rename_edit():
        return gui.SendMessage(listing, LVM + 24, 0, 0)

    gui.SendMessage(listing, 7, 0, 0)
    point = (48 << 16) + 80
    gui.PostMessage(listing, 513, 1, point)
    gui.PostMessage(listing, 514, 0, point)
    wait_for("single selection", lambda: gui.SendMessage(listing, LVM + 50, 0, 0) == 1)
    before = {p.name for p in root.iterdir()}
    row = gui.SendMessage(listing, LVM + 12, -1, 2)
    key(listing, 113)  # F2
    edit = wait_for("rename edit", rename_edit)
    target = gui.GetWindowText(edit) or None
    (root / "aaa-new-first.txt").touch()
    time.sleep(0.6)
    assert rename_edit() == edit, "編集が中断された"
    gui.SendMessage(edit, 12, 0, "renamed.txt")
    key(edit, 13)
    # シェルのファイル操作は、高負荷時に 8 秒近くかかることがある
    wait_for("rename", lambda: (root / "renamed.txt").exists(), timeout=30)
    after = {p.name for p in root.iterdir()}
    gone = before - after
    assert len(gone) == 1 and after - before == {"renamed.txt", "aaa-new-first.txt"}, (row, target, gone)
    wait_for("reload after rename", lambda: count() == len(after))
    print("renamed", gone)

    address, crumb = gui.GetDlgItem(main, 2005), None
    key(listing, 115)  # F4
    wait_for("address edit", lambda: gui.IsWindowVisible(address))
    gui.SendMessage(address, 12, 0, str(root.parent))
    key(address, 13)
    wait_for("address enter", lambda: count() == 2 and not gui.IsWindowVisible(address))


def check_hidden_in_tree(main):
    tree = gui.GetDlgItem(main, 1001)
    if not gui.IsWindowVisible(tree):
        return

    def settled():
        value = gui.SendMessage(tree, 0x1105, 0, 0)
        while True:
            time.sleep(0.4)
            current = gui.SendMessage(tree, 0x1105, 0, 0)
            if current == value:
                return value
            value = current

    counts = [settled()]
    for _ in range(2):
        gui.SendMessage(main, WM_COMMAND, 4104, 0)
        counts.append(settled())
    assert counts[0] != counts[1], counts
    print("tree items (toggle hidden)", counts)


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
