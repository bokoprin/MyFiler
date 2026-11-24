using System.Diagnostics;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Text.Json;
using MyFiler;

internal static class ZoomChecks
{
    private const BindingFlags Private = BindingFlags.Instance | BindingFlags.NonPublic;
    private static T Field<T>(object target, string name) => (T)target.GetType().GetField(name, Private)!.GetValue(target)!;
    private static object? Call(object target, string name, params object?[] args) => target.GetType().GetMethod(name, Private)!.Invoke(target, args);
    private static void Check(bool ok, string label) { if (!ok) throw new Exception(label); Console.WriteLine("OK: " + label); }
    public static void Run(string root)
    {
        var legacy = JsonSerializer.Deserialize<Settings>("{\"ShortcutKeys\":{\"Filter\":131161,\"Address\":131148,\"AddressAlt\":0,\"AddressF4\":115},\"ContentZoomPercent\":150}")!;
        legacy.Normalize();
        Check(legacy.ShortcutKeys["Filter"].SequenceEqual([(int)(Keys.Control | Keys.Y)]), "legacy single binding migrated");
        Check(Shortcuts.KeysFor(legacy, Shortcuts.All.Single(x => x.Id == "Address")).SequenceEqual([Keys.Control | Keys.L, Keys.F4]), "legacy aliases folded into one action, disabled alias preserved");
        Check(legacy.ContentZoomPercent == 150 && legacy.ShortcutVersion == 2, "zoom and settings version restored");
        Check(JsonSerializer.Serialize(legacy).Contains("\"Filter\":[131161]"), "new settings write arrays");
        using var form = new MainForm(root, saveSettings: static (_, _, _, _) => { }, initialSettings: new Settings()); form.Show(); Application.DoEvents();
        var settings = Field<Settings>(form, "settings"); settings.ShortcutKeys.Clear();
        Call(form, "ApplyContentZoom", 100);
        var router = Field<ZoomInputRouter>(form, "zoomInput");
        var pane = Field<PaneGroup>(form, "group1").Current;
        var bounds = form.Bounds;
        Check(!router.ProcessWheel(120, Keys.Control, true) && settings.ContentZoomPercent == 100, "physical Ctrl+wheel does not zoom before registration");
        Check(!router.ProcessWheel(120, Keys.None, false) && settings.ContentZoomPercent == 100, "ordinary wheel remains scrolling");
        Check(router.ProcessWheel(120, Keys.Control, false) && settings.ContentZoomPercent == 110, "compatibility pinch works by default");
        Call(form, "ApplyContentZoom", 100);
        router.ProcessPinch(100, 1); router.ProcessPinch(150, 0);
        Check(settings.ContentZoomPercent == 150, "gesture pinch out enlarges text");
        router.ProcessPinch(80, 4);
        Check(settings.ContentZoomPercent == 80, "gesture pinch in reduces text");
        router.ProcessPinch(200, 1); router.ProcessPinch(300, 4);
        Check(settings.ContentZoomPercent == 120, "new pinch uses new starting scale");
        settings.ShortcutKeys["ZoomIn"] = [(int)(Keys.Control | Shortcuts.WheelUp), (int)(Keys.Control | Keys.F9)];
        settings.ShortcutKeys["ZoomOut"] = [(int)(Keys.Control | Shortcuts.WheelDown)];
        settings.ShortcutKeys["ZoomReset"] = [(int)(Keys.Control | Keys.D0)];
        Call(form, "ApplyContentZoom", 100);
        Check(router.ProcessWheel(60, Keys.Control, true) && settings.ContentZoomPercent == 100, "small registered wheel delta is consumed without scrolling");
        router.ProcessWheel(60, Keys.Control, true);
        Check(settings.ContentZoomPercent == 110, "high resolution wheel accumulates to one step");
        router.ProcessWheel(-120, Keys.Control, true);
        Check(settings.ContentZoomPercent == 100, "registered wheel down reduces text");
        Check((bool)Call(form, "TryShortcut", Keys.Control | Keys.F9)! && settings.ContentZoomPercent == 110, "keyboard and wheel both assigned to zoom in");
        var tree = Field<TreeView>(form, "tree"); var list = Field<ListView>(pane, "list");
        Check(Math.Abs(tree.Font.SizeInPoints - form.Font.SizeInPoints) < .02 && Math.Abs(list.Font.SizeInPoints - form.Font.SizeInPoints) < .02, "tree and file list fonts follow zoom");
        Check(form.Bounds == bounds, "font zoom does not resize window");
        Call(form, "ApplyContentZoom", 10); Check(settings.ContentZoomPercent == 50, "zoom lower limit");
        Call(form, "ApplyContentZoom", 1000); Check(settings.ContentZoomPercent == 300, "zoom upper limit");
        Check(Field<Button>(pane, "btnBack").Width >= pane.Font.Height && Field<Label>(pane, "lblStatus").Height >= pane.Font.Height, "large text keeps navigation and status readable");
        Call(form, "TryShortcut", Keys.Control | Keys.D0); Check(settings.ContentZoomPercent == 100, "registered reset restores standard size");
        settings.ShortcutKeys["Filter"] = [(int)(Keys.Control | Keys.F), (int)(Keys.Control | Keys.Shift | Keys.Y)];
        foreach (var key in new[] { Keys.Control | Keys.F, Keys.Control | Keys.Shift | Keys.Y })
        {
            pane.FocusList();
            Check((bool)Call(form, "TryShortcut", key)! && Field<TextBox>(pane, "txtFilter").Focused, "each filter shortcut works");
        }
        Check(Shortcuts.Validate(settings) == null, "multiple bindings valid");
        settings.ShortcutKeys["Refresh"] = [(int)(Keys.Control | Shortcuts.WheelUp)];
        Check(Shortcuts.Validate(settings) != null, "wheel duplicate across actions rejected"); settings.ShortcutKeys.Remove("Refresh");
        using (var dialog = new ShortcutDialog(settings))
        {
            dialog.Show(); Application.DoEvents();
            var grid = Field<DataGridView>(dialog, "grid");
            int row = Array.FindIndex(Shortcuts.All, x => x.Id == "ZoomIn"); grid.CurrentCell = grid.Rows[row].Cells[0];
            var capture = Field<TextBox>(dialog, "capture"); capture.Focus();
            SendMessage(capture.Handle, 0x20A, (IntPtr)((120 << 16) | 8), IntPtr.Zero);
            Check(Field<Keys>(dialog, "pending") == (Keys.Control | Shortcuts.WheelUp), "native wheel message captured by settings");
            Call(dialog, "Assign", Keys.Control | Keys.F10);
            Check(dialog.Bindings["ZoomIn"].Count == 3, "adding shortcut preserves existing bindings");
            var assigned = Field<ListBox>(dialog, "assigned"); assigned.SelectedIndex = 0; Call(dialog, "RemoveSelected");
            Check(dialog.Bindings["ZoomIn"].Count == 2 && dialog.Bindings["ZoomIn"].Contains((int)(Keys.Control | Keys.F10)), "remove only selected binding");
            using (var preview = new Bitmap(dialog.Width, dialog.Height))
            {
                dialog.DrawToBitmap(preview, new Rectangle(Point.Empty, dialog.Size));
                preview.Save(Path.Combine(AppContext.BaseDirectory, "shortcut-dialog-preview.png"));
            }
            Check(settings.ShortcutKeys["ZoomIn"].Count == 2 && !settings.ShortcutKeys["ZoomIn"].Contains((int)(Keys.Control | Keys.F10)), "dialog cancellation preserves original lists");
        }
        var roundTrip = JsonSerializer.Deserialize<Settings>(JsonSerializer.Serialize(settings))!; roundTrip.Normalize();
        Check(roundTrip.ShortcutKeys["ZoomIn"].Count == 2 && roundTrip.ShortcutKeys["Filter"].Count == 2, "multiple keyboard and wheel bindings survive JSON round trip");
        // Fontを繰り返し交換してもGDIオブジェクトが増え続けないことを確認する。
        for (int i = 0; i < 10; i++) { Call(form, "ApplyContentZoom", i % 2 == 0 ? 140 : 100); Application.DoEvents(); }
        using var process = Process.GetCurrentProcess();
        int before = GetGuiResources(process.Handle, 0);
        for (int i = 0; i < 100; i++) Call(form, "ApplyContentZoom", i % 2 == 0 ? 140 : 100);
        Application.DoEvents();
        int after = GetGuiResources(process.Handle, 0);
        Check(after - before < 15, $"repeated font zoom does not leak GDI objects ({before} -> {after})");
        Console.WriteLine("PASS: zoom and multiple shortcuts");
    }
    [DllImport("user32.dll")] private static extern IntPtr SendMessage(IntPtr window, int message, IntPtr wparam, IntPtr lparam);
    [DllImport("user32.dll")] private static extern int GetGuiResources(IntPtr process, int flags);
}
