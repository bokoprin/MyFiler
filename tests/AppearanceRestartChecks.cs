using System.Diagnostics;
using System.Reflection;
using System.Text.Json;
using MyFiler;

internal static class AppearanceRestartChecks
{
    private const BindingFlags Private = BindingFlags.Instance | BindingFlags.NonPublic;
    private static T Field<T>(object value, string name) => (T)value.GetType().GetField(name, Private)!.GetValue(value)!;
    private static void Check(bool ok, string label)
    {
        if (!ok) throw new Exception(label);
        Console.WriteLine("OK: " + label);
    }
    private static void Pump(int milliseconds)
    {
        var watch = Stopwatch.StartNew();
        while (watch.ElapsedMilliseconds < milliseconds) { Application.DoEvents(); Thread.Sleep(5); }
    }
    public static void Run(string root)
    {
        // 各回を独立したプロセスで起動し、実際の初期DPI切り替えを通す。ユーザー設定は変更しない。
        foreach (var monitor in Screen.AllScreens)
        {
            Console.WriteLine($"MONITOR: {monitor.DeviceName}, bounds={monitor.Bounds}");
            var preferences = Path.Combine(root, "appearance.json");
            var screen = monitor.WorkingArea;
            File.WriteAllText(preferences, JsonSerializer.Serialize(new Settings
            {
                ContentZoomPercent = 250, MenuZoomPercent = 130, ListColumnWidths = [480, 220, 180, 120], DualPane = false,
                WindowBounds = [screen.X + 20, screen.Y + 20, Math.Min(1200, screen.Width - 40), Math.Min(800, screen.Height - 40)],
            }));
            for (int iteration = 0; iteration < 4; iteration++)
            {
                var start = new ProcessStartInfo(Environment.ProcessPath!) { UseShellExecute = false, RedirectStandardOutput = true, RedirectStandardError = true };
                if (Path.GetFileNameWithoutExtension(start.FileName).Equals("dotnet", StringComparison.OrdinalIgnoreCase))
                    start.ArgumentList.Add(typeof(AppearanceRestartChecks).Assembly.Location);
                start.ArgumentList.Add("--appearance-process"); start.ArgumentList.Add(preferences); start.ArgumentList.Add(iteration.ToString());
                using var child = Process.Start(start)!;
                var stdout = child.StandardOutput.ReadToEndAsync(); var stderr = child.StandardError.ReadToEndAsync();
                var timeout = Stopwatch.StartNew();
                while (!child.WaitForExit(10))
                {
                    if (timeout.Elapsed.TotalSeconds > 30) { child.Kill(); throw new TimeoutException("appearance restart"); }
                    Application.DoEvents();
                }
                Console.Write(stdout.GetAwaiter().GetResult());
                Check(child.ExitCode == 0, $"restart process {iteration}: {stderr.GetAwaiter().GetResult()}");
            }
        }
        Console.WriteLine("PASS: appearance survives four independent startups on each monitor");
    }
    public static void Child(string root, string preferences, int iteration)
    {
        var saved = JsonSerializer.Deserialize<Settings>(File.ReadAllText(preferences))!; saved.Normalize();
        int expectedZoom = saved.ContentZoomPercent;
        var expectedWidths = (int[])saved.ListColumnWidths!.Clone();
        int appearanceWrites = 0;
        using var form = new MainForm(root, (state, keys, columns, zoom) =>
        {
            if (columns || zoom) appearanceWrites++;
            var latest = JsonSerializer.Deserialize<Settings>(File.ReadAllText(preferences));
            File.WriteAllText(preferences, state.SerializeForSave(latest, keys, columns, zoom));
        }, saved);
        form.Show(); Pump(600);
        var list = Field<ListView>(Field<PaneGroup>(form, "group1").Current, "list");
        var menu = Field<MenuStrip>(form, "menuStrip");
        Check(Math.Abs(menu.Font.SizeInPoints - Field<Font>(form, "zoomBaseFont").SizeInPoints * saved.MenuZoomPercent / 100f) < .02,
            "startup restores independent menu scale");
        int dpi = NativeMethods.GetDpiForWindow(list.Handle);
        float expectedFont = Field<Font>(form, "zoomBaseFont").SizeInPoints * expectedZoom / 100f;
        Check(Math.Abs(form.Font.SizeInPoints - expectedFont) < .02 && Math.Abs(list.Font.SizeInPoints - expectedFont) < .02,
            $"startup {iteration}: DPI={dpi}, zoom={expectedZoom}%, font={list.Font.SizeInPoints}pt (expected {expectedFont}pt)");
        Check(list.Columns.Cast<ColumnHeader>().Select(c => c.Width).SequenceEqual(expectedWidths.Select(w => (int)Math.Round(w * dpi / 96d))),
            $"startup {iteration}: restored widths={string.Join(',', list.Columns.Cast<ColumnHeader>().Select(c => c.Width))}");
        Check(appearanceWrites == 0, "startup and DPI layout do not overwrite appearance preferences");
        if (iteration == 1)
        {
            var originalBounds = form.Bounds;
            foreach (var monitor in Screen.AllScreens)
            {
                var area = monitor.WorkingArea;
                form.Bounds = new Rectangle(area.X + 20, area.Y + 20, Math.Min(1200, area.Width - 40), Math.Min(800, area.Height - 40));
                Pump(300);
                int movedDpi = NativeMethods.GetDpiForWindow(list.Handle);
                Check(Math.Abs(list.Font.SizeInPoints - expectedFont) < .02 &&
                    list.Columns.Cast<ColumnHeader>().Select(c => c.Width).SequenceEqual(expectedWidths.Select(w => (int)Math.Round(w * movedDpi / 96d))),
                    $"moving between monitors preserves font and logical widths (DPI={movedDpi}, managed={list.DeviceDpi}, font={list.Font.SizeInPoints}, widths={string.Join(',', list.Columns.Cast<ColumnHeader>().Select(c => c.Width))})");
            }
            form.Bounds = originalBounds; Pump(300);
            Check(appearanceWrites == 0, "monitor DPI changes do not save scaled column widths");
        }
        if (iteration == 0)
        {
            typeof(MainForm).GetMethod("ApplyContentZoom", Private)!.Invoke(form, [150]);
            typeof(MainForm).GetMethod("TryShortcut", Private)!.Invoke(form, [Keys.Control | Keys.OemMinus]);
            ColumnResizeInput.Resize(list, 0, (int)Math.Round(720 * dpi / 96d));
            ColumnResizeInput.Resize(list, 1, (int)Math.Round(260 * dpi / 96d));
            Pump(600);
            var changed = JsonSerializer.Deserialize<Settings>(File.ReadAllText(preferences))!;
            Check(changed.ContentZoomPercent == 150 && changed.MenuZoomPercent == 120 && changed.ListColumnWidths!.SequenceEqual(new[] { 720, 260, 180, 120 }),
                "edited font and all four column widths saved without DPI drift");
        }
        form.Close(); Pump(50);
    }
}
