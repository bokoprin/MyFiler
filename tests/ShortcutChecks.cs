using System.Diagnostics;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;
using MyFiler;

internal static class ShortcutChecks
{
    private const BindingFlags Private = BindingFlags.Instance | BindingFlags.NonPublic;
    private static void Check(bool value, string label)
    { if (!value) throw new Exception(label); Console.WriteLine("OK: " + label); }
    private static T Field<T>(object target, string name) => (T)target.GetType().GetField(name, Private)!.GetValue(target)!;
    private static object? Call(object target, string name, params object?[] arguments) => target.GetType().GetMethod(name, Private)!.Invoke(target, arguments);
    private static void Wait(Func<bool> ready)
    {
        var timer = Stopwatch.StartNew();
        while (!ready())
        {
            if (timer.Elapsed > TimeSpan.FromSeconds(20)) throw new TimeoutException();
            Application.DoEvents(); Thread.Sleep(10);
        }
    }

    public static void Run(string root, bool everything)
    {
        Check(Shortcuts.Validate(new Settings()) == null, "all defaults valid and unique");
        var config = new Settings();
        config.ShortcutKeys["Filter"] = [(int)(Keys.Control | Keys.Shift | Keys.D)];
        Check(Shortcuts.Validate(config) != null, "duplicate rejected");
        config.ShortcutKeys["Filter"] = [];
        Check(Shortcuts.Validate(config) == null, "unassigned allowed");
        Check(!Shortcuts.IsAllowed(Keys.A) && !Shortcuts.IsAllowed(Keys.Alt | Keys.F4), "typing and system keys protected");
        config.ShortcutKeys["Filter"] = [(int)(Keys.Control | Keys.Shift | Keys.Y)];
        var restored = JsonSerializer.Deserialize<Settings>(JsonSerializer.Serialize(config))!;
        Check(Shortcuts.Label(restored, "Filter") == Shortcuts.Label(Keys.Control | Keys.Shift | Keys.Y), "settings round trip");
        using (var dialog = new ShortcutDialog(config))
        {
            dialog.Show();
            var grid = Field<DataGridView>(dialog, "grid");
            int index = Array.FindIndex(Shortcuts.All, x => x.Id == "Filter");
            grid.CurrentCell = grid.Rows[index].Cells[0];
            Field<TextBox>(dialog, "capture").Focus();
            Application.DoEvents();
            object?[] key = [new Message(), Keys.Control | Keys.Shift | Keys.K];
            Call(dialog, "ProcessCmdKey", key);
            Call(dialog, "Assign", Keys.Control | Keys.Shift | Keys.K);
            Check(dialog.Bindings["Filter"].Contains((int)(Keys.Control | Keys.Shift | Keys.K)), "dialog captures key combination");
            Call(dialog, "Assign", Keys.None);
            Check(dialog.Bindings["Filter"].Count == 0, "dialog clears binding");
            Check(config.ShortcutKeys["Filter"].SequenceEqual([(int)(Keys.Control | Keys.Shift | Keys.Y)]), "cancel leaves original unchanged");
        }
        var folder = Path.Combine(root, "日本語 空白あり");
        Directory.CreateDirectory(folder);
        using var form = new MainForm(folder, saveSettings: static (_, _, _, _) => { });
        form.Show();
        Wait(() => form.Text == folder + " - MyFiler");
        var settings = Field<Settings>(form, "settings");
        settings.ShortcutKeys = Shortcuts.Copy(config.ShortcutKeys);
        Call(form, "UpdateShortcutLabels");
        var pane = Field<PaneGroup>(form, "group1").Current;
        pane.FocusList();
        Check(!(bool)Call(form, "TryShortcut", Keys.Control | Keys.F)!, "old filter key removed");
        object?[] message = [new Message(), Keys.Control | Keys.Shift | Keys.Y];
        Check((bool)Call(pane, "ProcessCmdKey", message)! && Field<TextBox>(pane, "txtFilter").Focused, "new filter key works through pane");
        settings.ShortcutKeys["DualPane"] = [(int)(Keys.Control | Keys.Shift | Keys.K)];
        var split = Field<SplitContainer>(form, "paneSplit");
        bool collapsed = split.Panel2Collapsed;
        Check((bool)Call(form, "TryShortcut", Keys.Control | Keys.Shift | Keys.K)! && split.Panel2Collapsed != collapsed, "remapped dual pane key works");
        Check(!(bool)Call(form, "TryShortcut", Keys.Control | Keys.Shift | Keys.D)!, "old dual pane key removed");
        Call(form, "UpdateShortcutLabels");
        var menu = Field<MenuStrip>(form, "menuStrip");
        Check(menu.Items.OfType<ToolStripMenuItem>().Any(x => x.Text!.StartsWith("オプション")), "options menu exists");
        Check(Field<ToolStripMenuItem>(form, "miDual").ShortcutKeys == Keys.None &&
            Field<ToolStripMenuItem>(form, "miDual").ShortcutKeyDisplayString == Shortcuts.Label(Keys.Control | Keys.Shift | Keys.K), "menu shows new binding without old accelerator");
        settings.ShortcutKeys["Filter"] = [];
        Check(!(bool)Call(form, "TryShortcut", Keys.Control | Keys.Shift | Keys.Y)!, "disabled shortcut stops executing");
        var start = EverythingSearch.CreateStartInfo("Everything.exe", folder);
        Check(!start.UseShellExecute && start.ArgumentList.SequenceEqual(new[] { "-newwindow", "-path", folder }), "Everything receives folder as one argument");
        Check(EverythingSearch.FindExecutable(Path.Combine(root, "missing.exe")) == null, "missing configured executable detected");
        var nvim = ExternalApps.CreateNeovimStartInfo("nvim.exe", folder);
        Check(!nvim.UseShellExecute && nvim.WorkingDirectory == folder && nvim.ArgumentList.SequenceEqual(new[] { "." }), "Neovim opens in current folder");
        Check(ExternalApps.FindNeovim(Path.Combine(root, "missing-nvim.exe")) == null, "missing configured nvim detected");
        Check(Shortcuts.KeysFor(new Settings(), Shortcuts.All.Single(x => x.Id == "OpenNeovim")).SequenceEqual([Keys.Control | Keys.Alt | Keys.N]), "Neovim default key is Ctrl+Alt+N");
        Check(Shortcuts.Validate(new Settings()) == null, "default shortcuts have no conflicts");
        var wt = ExternalApps.CreateTerminalStartInfo("wt.exe", "pwsh.exe", @"C:\a;b");
        Check(wt.FileName == "wt.exe" && wt.ArgumentList.SequenceEqual(new[] { "-d", @"C:\a\;b" }), "Windows Terminal opens folder, ';' escaped");
        var shell = ExternalApps.CreateTerminalStartInfo(null, "pwsh.exe", folder);
        Check(shell.FileName == "pwsh.exe" && shell.WorkingDirectory == folder && shell.ArgumentList.Count == 0, "shell fallback opens in folder");
        Check(ExternalApps.CreateWslStartInfo("wsl.exe", folder).ArgumentList.SequenceEqual(new[] { "--cd", folder }), "WSL opens Windows folder");
        Check(ExternalApps.CreateWslStartInfo("wsl.exe", @"\\wsl.localhost\Ubuntu\home\me\src").ArgumentList
            .SequenceEqual(new[] { "-d", "Ubuntu", "--cd", "/home/me/src" }), "WSL UNC path opens in its distribution");
        Check(ExternalApps.CreateWslStartInfo("wsl.exe", @"\\wsl$\Ubuntu").ArgumentList
            .SequenceEqual(new[] { "-d", "Ubuntu", "--cd", "/" }), "WSL distribution root");
        Check(ExternalApps.TryParseWslPath(@"\\wsl.localhost\Ubuntu\home\me\src", out var distro, out var linux) && distro == "Ubuntu" && linux == "/home/me/src" &&
            !ExternalApps.TryParseWslPath(@"\\server\share\dir", out _, out _) && !ExternalApps.TryParseWslPath(folder, out _, out _), "WSL folder detection");
        Check(ExternalApps.CreateWslNeovimStartInfo("wsl.exe", @"\\wsl.localhost\Ubuntu\home\me\src").ArgumentList
            .SequenceEqual(new[] { "-d", "Ubuntu", "--cd", "/home/me/src", "--exec", "bash", "-lic", "exec tmux new-session nvim ." }), "WSL folder opens WSL nvim");
        Check(ExternalApps.CreateWslNeovimStartInfo("wsl.exe", @"C:\work\a b").ArgumentList
            .SequenceEqual(new[] { "--cd", @"C:\work\a b", "--exec", "bash", "-lic", "exec tmux new-session nvim ." }), "Windows folder opens WSL nvim in default distribution");
        Check(ExternalApps.CanOpenInWsl(folder) && ExternalApps.CanOpenInWsl(@"\\wsl$\Ubuntu\home") &&
            !ExternalApps.CanOpenInWsl(@"\\server\share\dir"), "drive and WSL folders use WSL nvim, network shares do not");
        if (everything)
        {
            var before = Windows();
            IntPtr launched = IntPtr.Zero;
            try
            {
                Check((bool)Call(form, "TryShortcut", Keys.Control | Keys.Shift | Keys.F)!, "Everything shortcut dispatched");
                Wait(() => { launched = Windows().Except(before).FirstOrDefault(); return launched != IntPtr.Zero; });
                string query = "";
                Wait(() =>
                {
                    EnumChildWindows(launched, (child, _) =>
                    {
                        var cls = new StringBuilder(256); GetClassName(child, cls, cls.Capacity);
                        if (cls.ToString() == "Edit")
                        {
                            var text = new StringBuilder(4096); SendMessage(child, 0xD, (IntPtr)text.Capacity, text);
                            if (text.ToString().Contains(folder)) query = text.ToString();
                        }
                        return true;
                    }, IntPtr.Zero);
                    return query.Contains(folder);
                });
                Console.WriteLine("Everything query: " + query);
                Check(query.Contains(folder), "real Everything window searches current folder");
            }
            finally { if (launched != IntPtr.Zero) PostMessage(launched, 0x10, IntPtr.Zero, IntPtr.Zero); }
        }
        Console.WriteLine("PASS: shortcuts" + (everything ? " and real Everything integration" : ""));
        // Dispose only: do not overwrite the user's settings.
    }

    private static HashSet<IntPtr> Windows()
    {
        var windows = new HashSet<IntPtr>();
        EnumWindows((window, _) =>
        {
            var cls = new StringBuilder(256); GetClassName(window, cls, cls.Capacity);
            if (cls.ToString() == "EVERYTHING" && IsWindowVisible(window)) windows.Add(window);
            return true;
        }, IntPtr.Zero);
        return windows;
    }
    private delegate bool EnumProc(IntPtr window, IntPtr param);
    [DllImport("user32.dll")] private static extern bool EnumWindows(EnumProc callback, IntPtr param);
    [DllImport("user32.dll")] private static extern bool EnumChildWindows(IntPtr window, EnumProc callback, IntPtr param);
    [DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetClassName(IntPtr window, StringBuilder text, int count);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern IntPtr SendMessage(IntPtr window, int msg, IntPtr wparam, StringBuilder text);
    [DllImport("user32.dll")] private static extern bool PostMessage(IntPtr window, int msg, IntPtr wparam, IntPtr lparam);
}
