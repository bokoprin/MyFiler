using System.Diagnostics;
using System.Reflection;
using MyFiler;

internal static class WindowChecks
{
    private const BindingFlags Private = BindingFlags.Instance | BindingFlags.NonPublic;

    public static void Run(string root)
    {
        // Ctrl+N が起動する製品 DLL を dotnet ホストから検証する。
        if (!string.Equals(Path.GetFileNameWithoutExtension(Environment.ProcessPath), "dotnet", StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException("dotnet tests/bin/Release/net10.0-windows/MyFiler.Checks.dll --windows で実行してください。");

        var first = Path.Combine(root, "日本語 空白あり");
        var second = Path.Combine(root, "別のフォルダー");
        Directory.CreateDirectory(first);
        Directory.CreateDirectory(second);
        var children = new List<Process>();
        try
        {
            // 外部から2回起動しても、どちらも独立したウィンドウとして残る。
            foreach (var path in new[] { first, second })
            {
                var start = new ProcessStartInfo(Path.ChangeExtension(typeof(MyFiler.Program).Assembly.Location, ".exe"))
                    { UseShellExecute = false };
                start.ArgumentList.Add(path);
                var child = Process.Start(start)!;
                children.Add(child);
                try { Wait(() => { child.Refresh(); return child.MainWindowHandle != IntPtr.Zero && child.MainWindowTitle == path + " - MyFiler"; }); }
                catch { Console.WriteLine($"Child {child.Id}: exited={child.HasExited}, title={child.MainWindowTitle}, expected={path}"); throw; }
            }
            Require(children.All(p => !p.HasExited), "外部から2回の起動で2ウィンドウを維持");

            // Show は実際の OnLoad と非同期のフォルダー読み込みも通す。
            // Close は呼ばず Dispose し、ユーザーの保存済み設定は変更しない。
            using var form = new MainForm(first, saveSettings: static (_, _, _, _) => { });
            form.Show();
            form.WindowState = FormWindowState.Normal;
            var work = Screen.FromControl(form).WorkingArea;
            form.Bounds = new Rectangle(work.X + 40, work.Y + 40, 640, 420);
            Wait(() => form.Text == first + " - MyFiler");
            var group = (PaneGroup)typeof(MainForm).GetField("group1", Private)!.GetValue(form)!;
            Require(group.TabCount == 1, "指定フォルダーを最初の1タブに表示");
            var menu = (MenuStrip)typeof(MainForm).GetField("menuStrip", Private)!.GetValue(form)!;
            var file = (ToolStripMenuItem)menu.Items[0];
            var openWindow = file.DropDownItems.OfType<ToolStripMenuItem>().Single(x => x.Text!.StartsWith("新しいウィンドウで開く"));
            var shortcut = typeof(MainForm).GetMethod("ProcessCmdKey", Private)!;

            CheckLaunch(() => openWindow.PerformClick(), first, children);
            CheckLaunch(() =>
            {
                object?[] arguments = [new Message(), Keys.Control | Keys.N];
                Require((bool)shortcut.Invoke(form, arguments)!, "Ctrl+N を処理");
            }, first, children);
            Require(GetWindowRect(children[^1].MainWindowHandle, out var bounds) &&
                bounds.Left > form.Left && bounds.Top > form.Top,
                "Ctrl+N opens below and to the right of the source");
            form.Location = new Point(work.Right - form.Width, work.Bottom - form.Height);
            CheckLaunch(() => openWindow.PerformClick(), first, children);
            Require(GetWindowRect(children[^1].MainWindowHandle, out var edge) &&
                edge.Left < form.Left && edge.Top < form.Top &&
                work.Contains(Rectangle.FromLTRB(edge.Left, edge.Top, edge.Right, edge.Bottom)),
                "a source near the bottom-right corner opens an offset window inside the work area");
            Require(group.TabCount == 1 && group.Current.CurrentPath == first, "新規ウィンドウを開いても元のタブは維持");

            // シェルの別ウィンドウと別タブを、それぞれ正しいコールバックへ振り分ける。
            using var pane = new FilePane();
            string? windowPath = null, tabPath = null;
            pane.OpenInNewWindow = p => windowPath = p;
            pane.OpenInNewTab = p => tabPath = p;
            var entries = DirectoryReader.Read(root, true, default).Where(e => e.IsDir).Take(1).ToList();
            var verb = typeof(FilePane).GetMethod("InterceptShellVerb", Private)!;
            foreach (var name in new[] { "opennewwindow", "opennewprocess" })
            {
                windowPath = null;
                Require((bool)verb.Invoke(pane, [name, entries])! && windowPath == entries[0].FullPath && tabPath == null,
                    name + " は別ウィンドウ");
            }
            windowPath = null;
            Require((bool)verb.Invoke(pane, ["opennewtab", entries])! && tabPath == entries[0].FullPath && windowPath == null,
                "opennewtab は別タブ");
            object?[] tabArguments = [new Message(), Keys.Control | Keys.T];
            Require((bool)shortcut.Invoke(form, tabArguments)! && group.TabCount == 2, "Ctrl+T は同じウィンドウにタブ追加");
            Console.WriteLine("PASS: 外部起動・ファイルメニュー・Ctrl+N・日本語と空白を含むパス・右クリックの振り分け・Ctrl+T");
        }
        finally
        {
            // この検証が起動したプロセスだけを終了。設定は保存させない。
            foreach (var child in children)
            {
                if (!child.HasExited) { child.Kill(); child.WaitForExit(); }
                child.Dispose();
            }
        }
    }

    private static void CheckLaunch(Action action, string path, List<Process> children)
    {
        var before = Process.GetProcessesByName("dotnet").Select(p => { using (p) return p.Id; }).ToHashSet();
        action();
        Process? launched = null;
        Wait(() =>
        {
            foreach (var p in Process.GetProcessesByName("dotnet"))
            {
                if (!before.Contains(p.Id) && p.MainWindowTitle == path + " - MyFiler") { launched = p; return true; }
                p.Dispose();
            }
            return false;
        });
        children.Add(launched!);
    }

    private static void Wait(Func<bool> ready)
    {
        var watch = Stopwatch.StartNew();
        while (!ready())
        {
            if (watch.Elapsed > TimeSpan.FromSeconds(20)) throw new TimeoutException("ウィンドウの起動確認がタイムアウトしました。");
            Application.DoEvents();
            Thread.Sleep(10);
        }
    }

    [System.Runtime.InteropServices.StructLayout(System.Runtime.InteropServices.LayoutKind.Sequential)]
    private struct WindowRect
    {
        public int Left, Top, Right, Bottom;
    }

    [System.Runtime.InteropServices.DllImport("user32.dll")]
    private static extern bool GetWindowRect(IntPtr window, out WindowRect rect);

    private static void Require(bool condition, string label)
    {
        if (!condition) throw new Exception(label);
        Console.WriteLine("OK: " + label);
    }
}
