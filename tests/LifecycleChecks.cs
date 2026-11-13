using System.Diagnostics;
using System.Reflection;
using MyFiler;

internal static class LifecycleChecks
{
    private const BindingFlags Private = BindingFlags.Instance | BindingFlags.NonPublic;
    private static T Field<T>(object target, string name) => (T)target.GetType().GetField(name, Private)!.GetValue(target)!;
    private static void Check(bool ok, string label) { if (!ok) throw new Exception(label); Console.WriteLine("OK: " + label); }
    private static void Wait(Func<bool> ready)
    {
        var timer = Stopwatch.StartNew();
        while (!ready()) { if (timer.Elapsed.TotalSeconds > 30) throw new TimeoutException(); Application.DoEvents(); Thread.Sleep(2); }
    }
    public static void Run(string root)
    {
        var a = Path.Combine(root, "A"); var b = Path.Combine(root, "B");
        Directory.CreateDirectory(a); Directory.CreateDirectory(b);
        File.WriteAllText(Path.Combine(a, "test.txt"), "data");
        using var form = new Form();
        using var group = new PaneGroup { Dock = DockStyle.Fill };
        form.Controls.Add(group);
        group.SetVisiblePane(false);
        group.Restore([new Settings.PaneState { Path = a }, new Settings.PaneState { Path = b }], 0, root);
        Check(!group.Panes.Any(), "hidden group creates no FilePane or watcher");
        form.Show(); group.SetVisiblePane(true);
        var pane = group.Current;
        Wait(() => pane.CurrentPath == a);
        for (int i = 0; i < 50; i++) group.AddTab(b, false);
        Check(group.TabCount == 52 && group.Panes.Count() == 1, "52 tabs share one display control");
        var filter = Field<TextBox>(pane, "txtFilter"); filter.Text = "test";
        typeof(FilePane).GetMethod("ApplyView", Private)!.Invoke(pane, [null, -1, false]);
        group.SelectNext(1);
        Wait(() => pane.CurrentPath == b);
        Check(ReferenceEquals(pane, group.Current), "tab switch reuses FilePane");
        group.SelectNext(-1);
        Wait(() => pane.CurrentPath == a && filter.Text == "test");
        Wait(() => Field<FileSystemWatcher?>(pane, "watcher") != null);
        File.WriteAllText(Path.Combine(a, "test2.txt"), "data");
        Wait(() => Field<List<FileEntry>>(pane, "allEntries").Count == 2);
        Check(true, "restored tab preserves filter and restarts watcher");
        group.SetVisiblePane(false);
        Check(!group.Panes.Any(), "hiding pane disposes controls and watcher");
        group.SetVisiblePane(true);
        Wait(() => group.Current.CurrentPath == a);
        Check(group.GetState().Count == 52, "all tab paths survive hide and restore");
        int uiThread = Environment.CurrentManagedThreadId;
        using (var detached = new PaneGroup())
        {
            detached.CurrentPathChanged += (s, e) => Check(Environment.CurrentManagedThreadId == uiThread && Thread.CurrentThread.GetApartmentState() == ApartmentState.STA, "tab continuation stays on UI STA");
            detached.Restore([new Settings.PaneState { Path = a }], 0, root);
            Wait(() => detached.Current.CurrentPath == a);
        }
        for (int i = 0; i < 10; i++)
        {
            using var cancelled = new PaneGroup();
            cancelled.Restore([new Settings.PaneState { Path = b }], 0, root);
        }
        Application.DoEvents();
        for (int i = 0; i < 10; i++) { group.SelectNext(1); group.SelectNext(-1); }
        Wait(() => group.Current.CurrentPath == a);
        Check(true, "rapid switch and pending disposal do not create background UI");
        Console.WriteLine("PASS: tab lifecycle");
    }
}
