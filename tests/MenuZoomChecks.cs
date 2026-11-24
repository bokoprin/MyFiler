using System.Diagnostics;
using System.Reflection;
using MyFiler;

internal static class MenuZoomChecks
{
    private const BindingFlags Private = BindingFlags.Instance | BindingFlags.NonPublic;
    private static T Field<T>(object value, string name) => (T)value.GetType().GetField(name, Private)!.GetValue(value)!;
    private static void Pump(int ms)
    {
        var watch = Stopwatch.StartNew();
        while (watch.ElapsedMilliseconds < ms) { Application.DoEvents(); Thread.Sleep(2); }
    }
    private static void Check(bool ok, string label)
    {
        if (!ok) throw new Exception(label);
        Console.WriteLine("OK: " + label);
    }
    public static void Run(string root)
    {
        using var form = new MainForm(root, (_, _, _, _) => { }, new Settings
        { ContentZoomPercent = 100, ShowTree = false, DualPane = false, WindowBounds = [30, 30, 1400, 850] });
        form.Show(); Pump(200);
        var menu = Field<MenuStrip>(form, "menuStrip");
        var view = (ToolStripMenuItem)menu.Items[1];
        view.ShowDropDown(); Pump(30);
        var settings = Field<Settings>(form, "settings");
        var shortcut = typeof(MainForm).GetMethod("TryShortcut", Private)!;
        float baseMenu = menu.Font.SizeInPoints;
        float baseContent = form.Font.SizeInPoints;
        Check((bool)shortcut.Invoke(form, [Keys.Control | Keys.Shift | Keys.Oemplus])!, "Ctrl+Shift+plus enlarges menu");
        Check(settings.MenuZoomPercent == 110 && menu.Font.SizeInPoints > baseMenu &&
            form.Font.SizeInPoints == baseContent, "menu zoom leaves content scale intact");
        Check((bool)shortcut.Invoke(form, [Keys.Control | Keys.Subtract])! && settings.MenuZoomPercent == 100,
            "Ctrl+numpad-minus shrinks menu");
        foreach (int zoom in new[] { 200, 300, 100, 250, 80, 150, 100 })
        {
            typeof(MainForm).GetMethod("RequestZoom", Private)!.Invoke(form, [zoom]);
            Pump(420);
            view.ShowDropDown(); Pump(20);
            foreach (var item in view.DropDownItems.OfType<ToolStripMenuItem>())
            {
                int needed = TextRenderer.MeasureText(item.Text, item.Font).Height;
                Check(item.Height >= needed, $"zoom={zoom}: menu row contains text ({item.Text}, height={item.Height}, needed={needed})");
                Check(Math.Abs(item.Font.SizeInPoints - baseMenu) < .02, "content zoom leaves menu font intact");
            }
            var fontMenu = view.DropDownItems.OfType<ToolStripMenuItem>().Single(x => x.Text == "文字サイズ");
            fontMenu.ShowDropDown(); Pump(20);
            foreach (var item in fontMenu.DropDownItems.OfType<ToolStripMenuItem>())
                Check(item.Height >= TextRenderer.MeasureText(item.Text, item.Font).Height, "nested menu row contains text");
            fontMenu.HideDropDown();
        }
        for (int i = 0; i < 25; i++) shortcut.Invoke(form, [Keys.Control | Keys.Add]);
        Check(settings.MenuZoomPercent == 300 && menu.Font.SizeInPoints > baseMenu * 2.9f, "menu zoom upper limit");
        foreach (var item in view.DropDownItems.OfType<ToolStripMenuItem>())
            Check(item.Height >= TextRenderer.MeasureText(item.Text, item.Font).Height, "enlarged menu row contains text");
        view.HideDropDown();
        Console.WriteLine("PASS: open and nested menus resize after repeated zoom changes");
    }
}
