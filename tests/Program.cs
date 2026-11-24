using System.Diagnostics;
using System.IO.Compression;
using System.Reflection;
using MyFiler;

internal static partial class Checks
{
    private const BindingFlags Private = BindingFlags.NonPublic | BindingFlags.Instance;
    private static int assertions;
    private static void Check(bool value, string label)
    {
        assertions++;
        if (!value) throw new Exception(label);
    }
    private static T Field<T>(object target, string name) => (T)target.GetType().GetField(name, Private)!.GetValue(target)!;
    private static void Apply(FilePane pane) => typeof(FilePane).GetMethod("ApplyView", Private)!.Invoke(pane, [null, -1, false]);
    private static void Pump(Task task)
    {
        var timeout = Stopwatch.StartNew();
        while (!task.IsCompleted)
        {
            if (timeout.Elapsed > TimeSpan.FromSeconds(30)) throw new TimeoutException();
            Application.DoEvents();
            Thread.Sleep(1);
        }
        task.GetAwaiter().GetResult();
    }

    [STAThread]
    private static void Main(string[] args)
    {
        Application.SetUnhandledExceptionMode(UnhandledExceptionMode.ThrowException, threadScope: false);
        Application.SetHighDpiMode(HighDpiMode.PerMonitorV2);
        Application.EnableVisualStyles();
        Application.SetCompatibleTextRenderingDefault(false);
        if (SystemFonts.MessageBoxFont is { } messageFont) Application.SetDefaultFont(messageFont);
        var root = Path.Combine(Path.GetTempPath(), "MyFiler-checks-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(root);
        try
        {
            if (args.Contains("--computer-folder")) { CheckComputerFolder(root); return; }
            if (args.Contains("--cut-display")) { CutDisplayChecks.Run(root); return; }
            if (args.Contains("--menu-zoom")) { MenuZoomChecks.Run(root); return; }
            if (args.Contains("--startup")) { StartupChecks.Run(root); return; }
            if (args.Contains("--appearance-restart")) { AppearanceRestartChecks.Run(root); return; }
            if (args.Contains("--appearance-process")) { AppearanceRestartChecks.Child(root, args[1], int.Parse(args[2])); return; }
            if (args.Contains("--focus-widths")) { FocusWidthChecks.Run(root); return; }
            if (args.Contains("--zoom")) { ZoomChecks.Run(root); return; }
            if (args.Contains("--undo-tabs")) { UndoTabChecks.Run(root); return; }
            if (args.Contains("--tab-memory")) { TabMemory.Run(args[1], root); return; }
            if (args.Contains("--lifecycle")) { LifecycleChecks.Run(root); return; }
            if (args.Contains("--shortcuts"))
            {
                ShortcutChecks.Run(root, args.Contains("--everything"));
                return;
            }
            if (args.Contains("--windows"))
            {
                WindowChecks.Run(root);
                return;
            }
            var data = Path.Combine(root, "一覧テスト");
            Directory.CreateDirectory(data);
            File.WriteAllText(Path.Combine(data, "file2.txt"), "abc");
            File.WriteAllText(Path.Combine(data, "file10.txt"), "123456");
            File.WriteAllText(Path.Combine(data, "日本語.txt"), "text");
            File.WriteAllText(Path.Combine(data, "hidden.txt"), "hidden");
            File.SetAttributes(Path.Combine(data, "hidden.txt"), FileAttributes.Hidden);
            Directory.CreateDirectory(Path.Combine(data, "folder"));
            var original = BaselineRead(data, true);
            var current = DirectoryReader.Read(data, true, default);
            Check(current.Count == original.Count, "enumeration count");
            foreach (var e in current)
            {
                var old = original.Single(o => o.Name == e.Name);
                Check(e.FullPath == old.FullPath && e.Size == old.Size && e.Modified == old.Modified &&
                      e.Attributes == old.Attributes && e.IsDir == old.IsDir, "metadata: " + e.Name);
            }
            Check(DirectoryReader.Read(data, false, default).All(e => !e.IsHidden), "hidden exclusion");
            using var cancelled = new CancellationTokenSource();
            cancelled.Cancel();
            try { DirectoryReader.Read(data, true, cancelled.Token); throw new Exception("cancel failed"); }
            catch (OperationCanceledException) { assertions++; }

            using (var pane = new FilePane())
            {
                _ = pane.Handle;
                Pump(pane.NavigateAsync(data));
                var view = Field<List<FileEntry>>(pane, "view");
                Check(view[0].IsDir, "directories first");
                Check(view.FindIndex(x => x.Name == "file2.txt") < view.FindIndex(x => x.Name == "file10.txt"), "natural ordering");
                Check(ReferenceEquals(view, Field<List<FileEntry>>(pane, "allEntries")), "unfiltered list shared");
                var filter = Field<TextBox>(pane, "txtFilter");
                filter.Text = "*.txt file";
                Apply(pane);
                Check(Field<List<FileEntry>>(pane, "view").Select(e => e.Name).SequenceEqual(["file2.txt", "file10.txt"]), "wildcard AND filter");
                pane.SetSort(3, false, true);
                Pump(Field<Task>(pane, "viewTask"));
                Check(Field<List<FileEntry>>(pane, "view")[0].Name == "file10.txt", "size descending");
                filter.Text = "";
                Apply(pane);
                Check(Field<List<FileEntry>>(pane, "view").Count == 4, "clear filter");
                var retrieve = typeof(FilePane).GetMethod("OnRetrieveVirtualItem", Private)!;
                var first = new RetrieveVirtualItemEventArgs(1);
                var second = new RetrieveVirtualItemEventArgs(1);
                retrieve.Invoke(pane, [null, first]);
                retrieve.Invoke(pane, [null, second]);
                Check(ReferenceEquals(first.Item, second.Item), "row reuse");
                pane.SetSort(0, true, true);
                Pump(Field<Task>(pane, "viewTask"));
                retrieve.Invoke(pane, [null, second]);
                Check(!ReferenceEquals(first.Item, second.Item), "row invalidation");
                filter.Text = "file2";
                typeof(FilePane).GetMethod("OnFilterKeyDown", Private)!.Invoke(pane, [null, new KeyEventArgs(Keys.Enter)]);
                Check(Field<List<FileEntry>>(pane, "view").Single().Name == "file2.txt", "Enter applies pending filter");
                typeof(FilePane).GetMethod("OnFilterKeyDown", Private)!.Invoke(pane, [null, new KeyEventArgs(Keys.Escape)]);
                Check(Field<List<FileEntry>>(pane, "view").Count == 4, "Escape clears filter immediately");
                var notify = typeof(FilePane).GetMethod("OnFsChanged", Private)!;
                for (int i = 0; i < 10_000; i++) notify.Invoke(pane, [null, EventArgs.Empty]);
                Check(Field<int>(pane, "fsNotificationPending") == 1, "filesystem burst coalesced");
                Application.DoEvents();
                Check(Field<int>(pane, "fsNotificationPending") == 0, "filesystem notification delivered");
                var abandoned = pane.NavigateAsync(data);
                var latest = pane.NavigateAsync(root);
                Pump(Task.WhenAll(abandoned, latest));
                Check(pane.CurrentPath == root, "latest navigation wins");
            }

            var archive = Path.Combine(root, "test.zip");
            using (var zip = ZipFile.Open(archive, ZipArchiveMode.Create))
            {
                zip.CreateEntry("implicit/子/file.txt");
                zip.CreateEntry("empty/");
                using var writer = new StreamWriter(zip.CreateEntry("root.txt").Open());
                writer.Write("hello");
            }
            var zipRoot = ZipSupport.Enumerate(archive, "", default);
            Check(zipRoot.Count == 3 && zipRoot.Count(e => e.IsDir) == 2, "zip implicit and empty directories");
            var child = ZipSupport.Enumerate(archive, "implicit/子", default).Single();
            Check(child.ZipInner == "implicit/子/file.txt" && child.FullPath == archive + "\\implicit\\子\\file.txt", "zip paths");
            try { ZipSupport.Enumerate(archive, "missing", default); throw new Exception("zip missing directory"); }
            catch (DirectoryNotFoundException) { assertions++; }
            try { ZipSupport.Enumerate(archive, "", cancelled.Token); throw new Exception("zip cancel failed"); }
            catch (OperationCanceledException) { assertions++; }
            using (var zip = ZipFile.Open(archive, ZipArchiveMode.Update)) { zip.CreateEntry("new.txt"); }
            Check(ZipSupport.Enumerate(archive, "", default).Count == 4, "zip cache refresh");

            for (int i = 0; i < 10; i++)
            {
                var smallZip = Path.Combine(root, $"small{i}.zip");
                using (var zip = ZipFile.Open(smallZip, ZipArchiveMode.Create)) zip.CreateEntry("item.txt");
                ZipSupport.Enumerate(smallZip, "", default);
            }
            var cache = (System.Collections.IDictionary)typeof(ZipSupport).GetField("cache", BindingFlags.Static | BindingFlags.NonPublic)!.GetValue(null)!;
            Check(cache.Count <= 8 && !cache.Contains(archive), "zip LRU count bound");
            var largeZip = Path.Combine(root, "large.zip");
            using (var zip = ZipFile.Open(largeZip, ZipArchiveMode.Create))
                for (int i = 0; i < 900; i++) zip.CreateEntry(new string('a', 5000) + i + ".txt");
            Check(ZipSupport.Enumerate(largeZip, "", default).Count == 900, "oversized zip readable");
            Check(!cache.Contains(largeZip), "oversized zip not retained");

            if (args.Contains("--functional"))
            {
                FilterBenchmark(measure: false);
                Console.WriteLine($"PASS: {assertions} assertions");
                return;
            }

            var bench = Path.Combine(root, "benchmark");
            Directory.CreateDirectory(bench);
            Console.WriteLine("Creating 20,000 files...");
            for (int i = 0; i < 20_000; i++) File.WriteAllText(Path.Combine(bench, $"file{i:D6}.txt"), "");
            Measure("enumerate before", () => BaselineRead(bench, true));
            Measure("enumerate after", () => DirectoryReader.Read(bench, true, default));
            Retained("enumerate before", () => BaselineRead(bench, true));
            Retained("enumerate after", () => DirectoryReader.Read(bench, true, default));
            FilterBenchmark();
            Console.WriteLine($"PASS: {assertions} assertions");
        }
        finally
        {
            // 削除対象はこの実行が作成した一意のテスト用ディレクトリだけ。
            Directory.Delete(root, true);
        }
    }

    private static void FilterBenchmark(bool measure = true)
    {
        using var pane = new FilePane();
        _ = pane.Handle;
        var entries = Field<List<FileEntry>>(pane, "allEntries");
        for (int i = 99_999; i >= 0; i--)
            entries.Add(new FileEntry { Name = $"file{i}.txt", ParentPath = @"C:\benchmark", Size = i });
        Apply(pane);
        var retrieve = typeof(FilePane).GetMethod("OnRetrieveVirtualItem", Private)!;
        for (int i = 0; i < 600; i++) retrieve.Invoke(pane, [null, new RetrieveVirtualItemEventArgs(i)]);
        Check(Field<Dictionary<int, ListViewItem>>(pane, "rowCache").Count <= 256, "row cache bounded");
        if (!measure) return;
        Field<TextBox>(pane, "txtFilter").Text = "file";
        var compare = (Comparison<FileEntry>)typeof(FilePane).GetMethod("Compare", Private)!.CreateDelegate(typeof(Comparison<FileEntry>), pane);
        Measure("filter before (100k)", () =>
        {
            var result = entries.Where(e => e.Name.Contains("file", StringComparison.OrdinalIgnoreCase)).ToList();
            result.Sort(compare);
            return result;
        });
        Measure("filter after (100k, includes UI update)", () => { Apply(pane); return Field<List<FileEntry>>(pane, "view"); });
        Check(Field<List<FileEntry>>(pane, "view").Count == entries.Count, "large filter count");
    }

    private static void Measure<T>(string label, Func<T> action)
    {
        action();
        var timings = new List<double>();
        var allocations = new List<long>();
        for (int i = 0; i < 7; i++)
        {
            GC.Collect(); GC.WaitForPendingFinalizers(); GC.Collect();
            long start = GC.GetAllocatedBytesForCurrentThread();
            var watch = Stopwatch.StartNew();
            var value = action();
            watch.Stop();
            allocations.Add(GC.GetAllocatedBytesForCurrentThread() - start);
            timings.Add(watch.Elapsed.TotalMilliseconds);
            GC.KeepAlive(value);
        }
        timings.Sort(); allocations.Sort();
        Console.WriteLine($"{label}: median {timings[3]:F2} ms; allocated {allocations[3] / 1024.0:F1} KiB");
    }

    private static void Retained<T>(string label, Func<T> action)
    {
        long before = GC.GetTotalMemory(true);
        var value = action();
        long after = GC.GetTotalMemory(true);
        GC.KeepAlive(value);
        Console.WriteLine($"{label}: retained managed heap {(after - before) / 1024.0:F1} KiB");
    }

    // 初期コミットの列挙方法とデータ構造を比較用に保持。
    private sealed class OldEntry
    {
        public required string Name { get; init; }
        public required string FullPath { get; init; }
        public bool IsDir { get; init; }
        public long Size { get; init; }
        public DateTime Modified { get; init; }
        public FileAttributes Attributes { get; init; }
        public string? ZipInner { get; init; }
    }
    private static List<OldEntry> BaselineRead(string path, bool hidden)
    {
        var result = new List<OldEntry>();
        var opts = new EnumerationOptions { IgnoreInaccessible = false, RecurseSubdirectories = false, AttributesToSkip = 0, ReturnSpecialDirectories = false };
        foreach (var fsi in new DirectoryInfo(path).EnumerateFileSystemInfos("*", opts))
        {
            var attr = fsi.Attributes;
            if (!hidden && (attr & FileAttributes.Hidden) != 0) continue;
            bool dir = (attr & FileAttributes.Directory) != 0;
            result.Add(new OldEntry { Name = fsi.Name, FullPath = fsi.FullName, IsDir = dir, Size = dir ? 0 : ((FileInfo)fsi).Length, Modified = fsi.LastWriteTime, Attributes = attr });
        }
        return result;
    }
}
