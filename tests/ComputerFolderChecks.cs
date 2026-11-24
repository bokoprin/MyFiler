using System.Runtime.InteropServices;
using System.Text;
using MyFiler;

internal static partial class Checks
{
    private static void CheckComputerFolder(string root)
    {
        using var form = new MainForm(null, saveSettings: (_, _, _, _) => { },
            initialSettings: new Settings { ShowTree = true, Pane1 = new Settings.PaneState { Path = root } });
        form.Show();
        var group = Field<PaneGroup>(form, "group1");
        var pane = group.Current;
        var list = Field<ListView>(pane, "list");
        var tree = Field<FolderTree>(form, "tree");
        var treeMenu = tree.ContextMenuStrip!;

        Pump(pane.NavigateAsync(root, quiet: true));
        Check(!Field<List<FileEntry>>(pane, "view").Any(e => e.IsComputer), "ordinary folders have no PC item");
        Pump(pane.NavigateAsync(ComputerFolder.Desktop, quiet: true));
        var desktop = Field<List<FileEntry>>(pane, "view");
        int computerIndex = desktop.FindIndex(e => e.IsComputer);
        Check(computerIndex >= 0 && !desktop[computerIndex].IsDir, "desktop PC is a shell item");
        list.SelectedIndices.Clear();
        list.SelectedIndices.Add(computerIndex);
        list.Items[computerIndex].Focused = true;
        list.EnsureVisible(computerIndex);
        Check(list.Items[computerIndex].Text == "PC" && list.Items[computerIndex].SubItems[1].Text == "",
            "desktop PC row displays its name without a file timestamp");
        WaitUntil(() => list.Items[computerIndex].ImageIndex >= 0);

        var pcNode = tree.Nodes.Cast<TreeNode>().Single(n => n.Text == "PC");
        tree.SelectedNode = pcNode;
        treeMenu.Show(tree, pcNode.Bounds.Location);
        Check(treeMenu.Items.Cast<ToolStripItem>().Select(i => i.Text).SequenceEqual(["ツリーを最新の情報に更新"]),
            "left PC keeps the tree menu");
        treeMenu.Close();

        bool previousMenuSetting = FilePane.UseExplorerMenu;
        FilePane.UseExplorerMenu = false;
        try
        {
            // WM_CONTEXTMENU routes through the list's normal message handler.
            var bounds = list.Items[computerIndex].Bounds;
            var point = list.PointToScreen(new Point(bounds.Left + 16, bounds.Top + bounds.Height / 2));
            string[] labels = CapturePopupLabels(() => NativeMethods.SendMessage(list.Handle, 0x007B, list.Handle,
                (IntPtr)((point.Y & 0xFFFF) << 16 | (point.X & 0xFFFF))));
            Check(labels.Any(s => s.Contains("管理") || s.Contains("Manage", StringComparison.OrdinalIgnoreCase)),
                "right PC shows native Manage even when the ordinary Explorer menu is disabled");
            Check(!labels.Contains("MyFiler") && !labels.Contains("ツリーを最新の情報に更新"), "right PC uses its own system menu");
            Console.WriteLine("PC system menu: " + string.Join(" | ", labels));
        }
        finally { FilePane.UseExplorerMenu = previousMenuSetting; }

        typeof(FilePane).GetMethod("OpenSelected", Private)!.Invoke(pane, null);
        WaitUntil(() => ComputerFolder.IsPath(pane.CurrentPath) && pane.CaptureSession().Entries is { Count: > 0 });
        var drives = Field<List<FileEntry>>(pane, "view");
        Check(drives.Select(e => e.FullPath).ToHashSet(StringComparer.OrdinalIgnoreCase)
            .SetEquals(DriveInfo.GetDrives().Select(d => d.Name)), "opening PC shows the installed drives");
        Check(pane.WritableFolder == null && tree.SelectedNode == pcNode &&
            Field<TextBox>(pane, "txtAddress").Text == "PC", "PC address, tree selection and file operation guard");
        Check(Field<TabControl>(group, "tabs").SelectedTab?.Text == "PC", "PC tab label");
        var localDrive = Path.GetPathRoot(root)!;
        int driveIndex = drives.FindIndex(e => FileOps.PathEquals(e.FullPath, localDrive));
        list.SelectedIndices.Clear();
        list.SelectedIndices.Add(driveIndex);
        typeof(FilePane).GetMethod("OpenSelected", Private)!.Invoke(pane, null);
        WaitUntil(() => FileOps.PathEquals(pane.CurrentPath, localDrive));
        pane.ExecuteShortcut("Up");
        WaitUntil(() => ComputerFolder.IsPath(pane.CurrentPath) && pane.CaptureSession().Selected.Contains(localDrive));
        pane.ExecuteShortcut("Up");
        WaitUntil(() => FileOps.PathEquals(pane.CurrentPath, ComputerFolder.Desktop) &&
            pane.CaptureSession().Selected.Contains(ComputerFolder.Path));
        WaitUntil(() => pane.CaptureSession().Back.LastOrDefault() == ComputerFolder.Path);
        pane.ExecuteShortcut("Back");
        WaitUntil(() => ComputerFolder.IsPath(pane.CurrentPath));
        group.AddTab(root, true);
        WaitUntil(() => FileOps.PathEquals(pane.CurrentPath, root));
        Field<TabControl>(group, "tabs").SelectedIndex = 0;
        WaitUntil(() => ComputerFolder.IsPath(pane.CurrentPath) && pane.CaptureSession().Entries is { Count: > 0 });
        Check(Field<TabControl>(group, "tabs").SelectedTab?.Text == "PC", "PC tab restores its drive list");
        Console.WriteLine("PASS: " + assertions + " PC checks");
    }

    private static void WaitUntil(Func<bool> condition)
    {
        var timeout = System.Diagnostics.Stopwatch.StartNew();
        while (!condition())
        {
            if (timeout.Elapsed > TimeSpan.FromSeconds(10)) throw new TimeoutException();
            Application.DoEvents();
            Thread.Sleep(5);
        }
        Application.DoEvents();
    }

    private static string[] CapturePopupLabels(Action show)
    {
        var labels = new List<string>();
        using var timer = new System.Windows.Forms.Timer { Interval = 50 };
        timer.Tick += (_, _) =>
        {
            EnumThreadWindows(GetCurrentThreadId(), (hwnd, _) =>
            {
                var className = new StringBuilder(32);
                GetClassName(hwnd, className, className.Capacity);
                if (className.ToString() != "#32768") return true;
                const int MN_GETHMENU = 0x01E1;
                var menu = NativeMethods.SendMessage(hwnd, MN_GETHMENU, IntPtr.Zero, IntPtr.Zero);
                for (uint i = 0; i < GetMenuItemCount(menu); i++)
                {
                    var label = new StringBuilder(256);
                    const uint MF_BYPOSITION = 0x0400;
                    if (GetMenuString(menu, i, label, label.Capacity, MF_BYPOSITION) > 0) labels.Add(label.ToString());
                }
                EndMenu();
                return false;
            }, IntPtr.Zero);
        };
        var timeout = System.Diagnostics.Stopwatch.StartNew();
        timer.Tick += (_, _) => { if (timeout.Elapsed > TimeSpan.FromSeconds(5)) EndMenu(); };
        timer.Start();
        show();
        return labels.ToArray();
    }

    private delegate bool EnumComputerWindowsProc(IntPtr hwnd, IntPtr parameter);
    [DllImport("kernel32.dll")] private static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] private static extern bool EnumThreadWindows(uint threadId, EnumComputerWindowsProc callback, IntPtr parameter);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetClassName(IntPtr hwnd, StringBuilder name, int count);
    [DllImport("user32.dll")] private static extern int GetMenuItemCount(IntPtr menu);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetMenuString(IntPtr menu, uint item, StringBuilder text, int count, uint flags);
    [DllImport("user32.dll")] private static extern bool EndMenu();
}
