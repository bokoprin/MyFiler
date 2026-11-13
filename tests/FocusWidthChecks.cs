using System.Diagnostics;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Text.Json;
using MyFiler;

internal static class FocusWidthChecks
{
    private const BindingFlags Private = BindingFlags.Instance | BindingFlags.NonPublic;
    private static T Field<T>(object target, string name) => (T)target.GetType().GetField(name, Private)!.GetValue(target)!;
    private static void Check(bool ok, string label) { if (!ok) throw new Exception(label); Console.WriteLine("OK: " + label); }
    private static void Pump(Task task)
    {
        var watch = Stopwatch.StartNew();
        while (!task.IsCompleted) { if (watch.Elapsed.TotalSeconds > 30) throw new TimeoutException(); Application.DoEvents(); Thread.Sleep(2); }
        task.GetAwaiter().GetResult();
    }
    public static void Run(string root)
    {
        var a = Path.Combine(root, "A"); var b = Path.Combine(root, "B"); var empty = Path.Combine(root, "Empty");
        Directory.CreateDirectory(a); Directory.CreateDirectory(b); Directory.CreateDirectory(empty);
        Directory.CreateDirectory(Path.Combine(a, "先頭フォルダー"));
        File.WriteAllText(Path.Combine(a, "a.txt"), "a"); File.WriteAllText(Path.Combine(a, "b.txt"), "b");
        File.WriteAllText(Path.Combine(b, "1.txt"), "1"); File.WriteAllText(Path.Combine(b, "2.txt"), "2");
        using var form = new Form { Width = 1000, Height = 700 };
        var panel = new Panel { Dock = DockStyle.Top, Height = 30 };
        var otherInput = new TextBox { Dock = DockStyle.Fill }; panel.Controls.Add(otherInput);
        using var pane = new FilePane { Dock = DockStyle.Fill };
        form.Controls.Add(pane); form.Controls.Add(panel); form.Show();
        var list = Field<ListView>(pane, "list");
        otherInput.Focus(); Pump(pane.NavigateAsync(a));
        Check(list.Focused && list.SelectedIndices.Cast<int>().SequenceEqual([0]) && list.FocusedItem?.Index == 0, "opening folder selects and focuses first item");
        SendMessage(list.Handle, 0x100, (IntPtr)Keys.Down, IntPtr.Zero);
        Check(list.SelectedIndices.Cast<int>().SequenceEqual([1]) && list.FocusedItem?.Index == 1, "Down immediately moves selection to second item");
        SendMessage(list.Handle, 0x100, (IntPtr)Keys.Up, IntPtr.Zero);
        Check(list.SelectedIndices.Cast<int>().SequenceEqual([0]), "Up moves selection back to first item");
        Pump(pane.NavigateAsync(b));
        Check(list.SelectedIndices.Cast<int>().SequenceEqual([0]) && list.FocusedItem?.Index == 0, "next folder resets selection and item focus to first row");
        Pump(pane.NavigateAsync(a, selectName: "b.txt"));
        Check(list.SelectedIndices.Cast<int>().SequenceEqual([2]) && list.FocusedItem?.Index == 2, "explicit selected item takes priority over first row");
        otherInput.Focus();
        var load = typeof(FilePane).GetMethod("LoadAsync", Private)!;
        Pump((Task)load.Invoke(pane, [a, new[] { "b.txt" }, 0, true])!);
        Check(otherInput.Focused && list.SelectedIndices.Cast<int>().SequenceEqual([2]), "background reload preserves selection and does not steal input focus");
        var navigating = pane.NavigateAsync(b); otherInput.Focus(); Field<TextBox>(pane, "txtFilter").Focus(); Pump(navigating);
        Check(Field<TextBox>(pane, "txtFilter").Focused, "focus changed during loading is preserved");
        Pump(pane.NavigateAsync(empty));
        Check(list.VirtualListSize == 0 && list.FocusedItem == null, "empty folder has no invalid selected row");
        var settings = new Settings(); int changes = 0;
        pane.ColumnWidthsChanged = widths => { settings.ListColumnWidths = widths; changes++; };
        pane.SetColumnWidths([480, 220, 180, 120]);
        Check(changes == 0, "restoring saved widths does not trigger preference write");
        ColumnResizeInput.Resize(list, 0, (int)Math.Round(650 * list.DeviceDpi / 96d));
        ColumnResizeInput.Resize(list, 1, (int)Math.Round(260 * list.DeviceDpi / 96d));
        Check(changes >= 2 && settings.ListColumnWidths![0] == 650 && settings.ListColumnWidths[1] == 260, "column resize reports DPI independent widths");
        Pump(pane.NavigateAsync(a)); Pump(pane.NavigateAsync(b));
        Check(list.Columns[0].Width == (int)Math.Round(650 * list.DeviceDpi / 96d), "column widths retained between folders");
        var restored = JsonSerializer.Deserialize<Settings>(JsonSerializer.Serialize(settings))!; restored.Normalize();
        using var nextPane = new FilePane(); nextPane.SetColumnWidths(restored.ListColumnWidths);
        var nextList = Field<ListView>(nextPane, "list");
        _ = nextPane.Handle; _ = nextList.Handle; Application.DoEvents();
        Check(nextList.Columns[0].Width == (int)Math.Round(650 * nextList.DeviceDpi / 96d) && nextList.Columns[1].Width == (int)Math.Round(260 * nextList.DeviceDpi / 96d), "new pane restores widths after settings round trip");
        using var group = new PaneGroup { Dock = DockStyle.Fill };
        group.ConfigurePane = p => p.SetColumnWidths(restored.ListColumnWidths);
        form.Controls.Add(group); group.BringToFront();
        group.Restore([new Settings.PaneState { Path = a }, new Settings.PaneState { Path = b }], 0, root);
        group.SetVisiblePane(false); group.SetVisiblePane(true); Application.DoEvents();
        Check(Field<ListView>(group.Current, "list").Columns[0].Width == (int)Math.Round(650 * group.Current.DeviceDpi / 96d), "recreated pane restores saved widths");
        group.AddTab(b, true);
        var openWait = Stopwatch.StartNew();
        var tabList = Field<ListView>(group.Current, "list");
        while (group.Current.CurrentPath != b || tabList.VirtualListSize != 2)
        { if (openWait.Elapsed.TotalSeconds > 10) throw new TimeoutException(); Application.DoEvents(); Thread.Sleep(5); }
        Check(tabList.Focused && tabList.SelectedIndices.Cast<int>().SequenceEqual([0]) && tabList.FocusedItem?.Index == 0, "new selected tab is immediately ready for arrow keys");
        restored.ListColumnWidths = [1, -1, 3, 4]; restored.Normalize();
        Check(restored.ListColumnWidths == null, "invalid saved widths fall back to defaults");
        var preferences = Path.Combine(root, "appearance.json");
        using (var main = new MainForm(a, saveSettings: (state, shortcuts, columns, zoom) =>
        {
            var latest = File.Exists(preferences) ? JsonSerializer.Deserialize<Settings>(File.ReadAllText(preferences)) : null;
            File.WriteAllText(preferences, state.SerializeForSave(latest, shortcuts, columns, zoom));
        }))
        {
            main.Show(); Application.DoEvents();
            int wantedZoom = Field<Settings>(main, "settings").ContentZoomPercent == 150 ? 160 : 150;
            typeof(MainForm).GetMethod("ApplyContentZoom", Private)!.Invoke(main, [wantedZoom]);
            var mainPane = Field<PaneGroup>(main, "group1").Current;
            var mainList = Field<ListView>(mainPane, "list");
            ColumnResizeInput.Resize(mainList, 0, (int)Math.Round(720 * mainList.DeviceDpi / 96d));
            var timer = Stopwatch.StartNew();
            while (!File.Exists(preferences))
            { if (timer.Elapsed.TotalSeconds > 10) throw new TimeoutException(); Application.DoEvents(); Thread.Sleep(5); }
            var saved = JsonSerializer.Deserialize<Settings>(File.ReadAllText(preferences))!;
            Check(saved.ContentZoomPercent == wantedZoom && saved.ListColumnWidths![0] == 720, "zoom and column widths autosave before closing");
            var staleWindow = new Settings { ContentZoomPercent = 100, ListColumnWidths = [300, 130, 150, 90] };
            var merged = JsonSerializer.Deserialize<Settings>(staleWindow.SerializeForSave(saved))!;
            Check(merged.ContentZoomPercent == wantedZoom && merged.ListColumnWidths![0] == 720, "closing stale window preserves latest appearance");
            staleWindow.ListColumnWidths = [800, 130, 150, 90];
            var independent = JsonSerializer.Deserialize<Settings>(staleWindow.SerializeForSave(saved, saveColumnWidths: true))!;
            Check(independent.ContentZoomPercent == wantedZoom && independent.ListColumnWidths![0] == 800, "changing widths does not overwrite saved font zoom");
            saved.Normalize();
            using var restoredMain = new MainForm(b, saveSettings: static (_, _, _, _) => { }, initialSettings: saved);
            var restoredSettings = Field<Settings>(restoredMain, "settings");
            restoredMain.Show(); Application.DoEvents();
            var restoredList = Field<ListView>(Field<PaneGroup>(restoredMain, "group1").Current, "list");
            Check(restoredSettings.ContentZoomPercent == wantedZoom && restoredList.Columns[0].Width == (int)Math.Round(720 * restoredList.DeviceDpi / 96d), "saved appearance is applied to a newly created window");
        }
        Console.WriteLine("PASS: initial focus and persistent appearance");
    }
    [DllImport("user32.dll")] private static extern IntPtr SendMessage(IntPtr window, int message, IntPtr wparam, IntPtr lparam);
}
