using System.Diagnostics;
using System.Reflection;
using MyFiler;

internal static class StartupChecks
{
    private static void Check(bool ok, string label)
    {
        if (!ok) throw new Exception(label);
        Console.WriteLine("OK: " + label);
    }

    private static void Pump(Task task)
    {
        var timeout = Stopwatch.StartNew();
        while (!task.IsCompleted)
        {
            if (timeout.Elapsed.TotalSeconds > 15) throw new TimeoutException();
            Application.DoEvents(); Thread.Sleep(1);
        }
        task.GetAwaiter().GetResult();
    }

    public static void Run(string root)
    {
        using var control = new Control();
        _ = control.Handle;
        IconCache.InitializeUiThread();
        var cached = new FileEntry { Name = "cached.txt", ParentPath = root };
        var warm = Task.Run(() => IconCache.TypeName(cached));
        Pump(warm);
        // DoEvents後に同期コンテキストが外れても、UIスレッドの判定と反映先を維持する。
        SynchronizationContext.SetSynchronizationContext(null);
        int uiThread = Environment.CurrentManagedThreadId;
        bool callbacksOnUi = true;
        Action observe = () => callbacksOnUi &= Environment.CurrentManagedThreadId == uiThread;
        IconCache.Changed += observe;
        using var started = new ManualResetEventSlim();
        using var release = new ManualResetEventSlim();
        // シェルが応答しない場合でも、最初のウィンドウと一覧を操作可能にする。
        var blocked = ShellWorker.Run(() =>
        {
            started.Set();
            if (!release.Wait(TimeSpan.FromSeconds(10))) throw new TimeoutException("shell stall");
            return true;
        });
        Check(started.Wait(TimeSpan.FromSeconds(5)), "shell worker entered stalled request");
        try
        {
            var watch = Stopwatch.StartNew();
            Check(IconCache.TypeName(cached) == warm.Result, "cached type remains available during shell stall");
            IconCache.TypeName(new FileEntry { Name = "unknown.myfilerstartupcheck", ParentPath = root });
            Check(IconCache.FolderIndex == -1, "folder icon is deferred while shell is stalled");
            Check(IconCache.ForPath(Path.GetPathRoot(root)!) == -1, "drive icon is deferred while shell is stalled");
            Check(watch.ElapsedMilliseconds < 500, "metadata lookup does not wait for shell worker");

            File.WriteAllText(Path.Combine(root, "first.txt"), "test");
            DirectoryReader.Prefetch(root, false);
            var settings = new Settings { ShowTree = true, ShowOverlays = false, DualPane = false };
            using var form = new MainForm(root, (_, _, _, _) => { }, settings);
            form.Show();
            var group = (PaneGroup)typeof(MainForm).GetField("group1", BindingFlags.Instance | BindingFlags.NonPublic)!.GetValue(form)!;
            var timeout = Stopwatch.StartNew();
            while (group.Current.CurrentPath != root)
            {
                if (timeout.Elapsed.TotalSeconds > 3) throw new TimeoutException("folder opens before shell returns");
                Application.DoEvents(); Thread.Sleep(1);
            }
            var pane = group.Current;
            var list = (ListView)typeof(FilePane).GetField("list", BindingFlags.Instance | BindingFlags.NonPublic)!.GetValue(pane)!;
            Check(form.Visible && list.VirtualListSize == 1 && !blocked.IsCompleted,
                "window and folder contents are available before shell responds");
            bool messageProcessed = false;
            form.BeginInvoke(() => messageProcessed = true);
            Application.DoEvents();
            Check(messageProcessed, "window processes input during shell stall");
            release.Set();
            Pump(blocked);
            var deadline = Stopwatch.StartNew();
            while (IconCache.FolderIndex < 0 && deadline.Elapsed.TotalSeconds < 5)
            { Application.DoEvents(); Thread.Sleep(1); }
            Check(callbacksOnUi, "asynchronous icon updates run on the original UI thread");
            Check(IconCache.FolderIndex >= 0, "folder icon arrives after shell recovers");
            var tree = (FolderTree)typeof(MainForm).GetField("tree", BindingFlags.Instance | BindingFlags.NonPublic)!.GetValue(form)!;
            Application.DoEvents();
            Check(tree.Nodes[0].ImageIndex == IconCache.FolderIndex, "tree adopts the icon returned asynchronously");
        }
        finally { release.Set(); Pump(blocked); IconCache.Changed -= observe; }
        Console.WriteLine("PASS: startup remains responsive when Windows shell metadata is delayed");
    }
}
