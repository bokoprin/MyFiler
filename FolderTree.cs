using System.ComponentModel;
using System.Runtime.InteropServices;

namespace MyFiler;

/// <summary>
/// 左のフォルダーツリー（お気に入り / デスクトップ / ドキュメント / ダウンロード / ホーム / PC）。
///
///  - 子フォルダーは開いたときに別スレッドで読み込む（遅いドライブでも固まらない）
///  - 一覧で開いているフォルダーに追従して、ツリー上の場所を開いて選択する（SyncTo）
///  - フォルダーへファイルをドロップしてコピー・移動できる（規則は一覧と同じ DropRules）
///  - 固定ディスクには空き容量をツールチップで出す
///
/// 実際の移動・タブ操作などは MainForm が設定する処理を呼ぶ。
/// </summary>
internal sealed class FolderTree : ExplorerTreeView
{
    // ---------- MainForm が設定する処理 ----------
    public Func<IReadOnlyList<string>> Favorites = () => Array.Empty<string>();
    public Func<bool> ShowHidden = () => false;
    /// <summary>操作中のペインで開く（第2引数: 開いたあと一覧にフォーカスを移すか）。</summary>
    public Action<string, bool>? OpenHere;
    /// <summary>新しいタブで開く（第2引数: そのタブを選ぶか）。</summary>
    public Action<string, bool>? OpenInNewTab;
    public Action<string>? OpenInNewWindow;
    /// <summary>もう一方のペインで開く処理（1画面表示中は null）。</summary>
    public Func<Action<string>?>? OtherPaneOpener;
    public Action<string>? AddFavorite, RemoveFavorite;
    /// <summary>ドロップでコピー・移動が終わったあと（一覧の再読み込み用）。</summary>
    public Action? FilesDropped;

    private static readonly object DummyTag = new();
    private readonly ContextMenuStrip menu = new();
    private readonly TreeNode favRoot = new("お気に入り");
    private TreeNode? pcRoot;
    private Task? drivesLoadTask;
    private readonly Dictionary<TreeNode, Task> loading = new();
    private int syncVersion;
    // ドロップ中に同じフォルダーの上で止まったら、そのフォルダーを開く
    private readonly System.Windows.Forms.Timer hoverExpand = new() { Interval = 800 };
    private TreeNode? hoverNode, dropNode;

    public FolderTree()
    {
        Dock = DockStyle.Fill;
        HideSelection = false;
        ShowLines = false;
        HotTracking = true;
        FullRowSelect = true;
        BorderStyle = BorderStyle.None;
        ShowNodeToolTips = true;
        AllowDrop = true;
        IconCache.InitializeUiThread();
        ImageList = IconCache.Images;
        IconCache.Changed += OnIconsChanged;
        ContextMenuStrip = menu;

        BeforeExpand += (s, e) => { if (e.Node != null) _ = EnsureChildrenAsync(e.Node); };
        NodeMouseClick += OnNodeMouseClick;
        KeyDown += OnKeyDown;
        MouseDown += (s, e) =>
        {
            if (e.Button == MouseButtons.Right && GetNodeAt(e.Location) is { } n) SelectedNode = n;
        };
        menu.Opening += OnMenuOpening;
        DragEnter += OnFileDragOver;
        DragOver += OnFileDragOver;
        DragLeave += (s, e) => EndDropFeedback();
        DragDrop += OnFileDragDrop;
        hoverExpand.Tick += (s, e) =>
        {
            hoverExpand.Stop();
            if (hoverNode != null && !hoverNode.IsExpanded) hoverNode.Expand();
        };
    }

    private int iconRefreshPending;
    private void OnIconsChanged()
    {
        if (IsDisposed || !IsHandleCreated || Interlocked.Exchange(ref iconRefreshPending, 1) != 0) return;
        try { BeginInvoke(() =>
        {
            Interlocked.Exchange(ref iconRefreshPending, 0);
            if (!IsDisposed && Nodes.Count > 0) RefreshIcons();
        }); }
        catch (InvalidOperationException) { Interlocked.Exchange(ref iconRefreshPending, 0); }
    }

    // ================= 作成 =================

    public void Build()
    {
        BeginUpdate();
        Nodes.Clear();
        loading.Clear();
        int folder = IconCache.FolderIndex;
        favRoot.ImageIndex = favRoot.SelectedImageIndex = folder;
        Nodes.Add(favRoot);
        RebuildFavorites();

        var profile = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        AddSpecial("デスクトップ", ComputerFolder.Desktop);
        AddSpecial("ドキュメント", Environment.GetFolderPath(Environment.SpecialFolder.MyDocuments));
        AddSpecial("ダウンロード", Path.Combine(profile, "Downloads"));
        AddSpecial(Path.GetFileName(profile), profile);

        var pc = new TreeNode(ComputerFolder.Name) { ImageIndex = folder, SelectedImageIndex = folder };
        Nodes.Add(pc);
        pcRoot = pc;
        var prefetched = ComputerFolder.TakePrefetchedDrives();
        if (prefetched is { IsCompletedSuccessfully: true })
        {
            PopulateDrives(pc, prefetched.Result, folder);
            drivesLoadTask = null;
        }
        else
        {
            drivesLoadTask = LoadDrivesAsync(pc, prefetched ?? Task.Run(ComputerFolder.ReadDrives));
        }
        favRoot.Expand();
        pc.Expand();
        EndUpdate();

        void AddSpecial(string text, string path)
        {
            if (string.IsNullOrEmpty(path)) return;
            Nodes.Add(MakeFolderNode(text, path, folder));
        }
    }

    private void PopulateDrives(TreeNode pc, List<ComputerFolder.DriveSnapshot> drives, int folder)
    {
        foreach (var d in drives)
        {
            int img = d.DriveType == DriveType.Fixed ? IconCache.ForPath(d.Root) : folder;
            var node = MakeFolderNode(d.Name, d.Root, img);
            pc.Nodes.Add(node);
            if (d.DriveType == DriveType.Fixed) ShowFreeSpaceTip(node, d.Root);
        }
    }

    private async Task LoadDrivesAsync(TreeNode pc, Task<List<ComputerFolder.DriveSnapshot>> task)
    {
        List<ComputerFolder.DriveSnapshot> drives;
        try { drives = await task; }
        catch { return; }
        if (IsDisposed || pc != pcRoot || pc.TreeView != this) return;
        BeginUpdate();
        try
        {
            pc.Nodes.Clear();
            PopulateDrives(pc, drives, IconCache.FolderIndex);
            pc.Expand();
        }
        finally { EndUpdate(); }
    }

    /// <summary>固定ディスクの空き容量をツールチップに出す（別スレッドで取得）。</summary>
    private async void ShowFreeSpaceTip(TreeNode node, string root)
    {
        var space = await DriveSpace.GetAsync(root);
        if (space != null && !IsDisposed && node.TreeView == this) node.ToolTipText = DriveSpace.Describe(space.Value);
    }

    public void RebuildFavorites()
    {
        favRoot.Nodes.Clear();
        foreach (var f in Favorites())
        {
            var name = Path.GetFileName(f.TrimEnd('\\'));
            if (string.IsNullOrEmpty(name)) name = f;
            var node = MakeFolderNode(name, f, IconCache.FolderIndex);
            node.ToolTipText = f;
            favRoot.Nodes.Add(node);
        }
        favRoot.Expand();
    }

    private static TreeNode MakeFolderNode(string text, string path, int image)
    {
        var n = new TreeNode(text) { Tag = path, ImageIndex = image, SelectedImageIndex = image };
        n.Nodes.Add(new TreeNode("") { Tag = DummyTag }); // 展開矢印を出すためのダミー
        return n;
    }

    /// <summary>アイコンの大きさが変わってアイコン番号が振り直されたとき、番号を取り直す（開閉状態は保つ）。</summary>
    public void RefreshIcons()
    {
        BeginUpdate();
        try { RefreshIcons(Nodes); }
        finally { EndUpdate(); }
    }

    private static void RefreshIcons(TreeNodeCollection nodes)
    {
        foreach (TreeNode node in nodes)
        {
            if (node.Tag == DummyTag) continue;
            // Build と同じ決め方：固定ディスクのルートはドライブのアイコン、それ以外はフォルダーのアイコン
            int image = node.Tag is string path && IsFixedDriveRoot(path) ? IconCache.ForPath(path) : IconCache.FolderIndex;
            node.ImageIndex = node.SelectedImageIndex = image;
            RefreshIcons(node.Nodes);
        }

        static bool IsFixedDriveRoot(string path)
        {
            if (path.Length != 3 || path[1] != ':' || path[2] != '\\') return false;
            try { return new DriveInfo(path).DriveType == DriveType.Fixed; } catch { return false; }
        }
    }

    // ================= 子フォルダーの読み込み =================

    /// <summary>まだ読み込んでいなければ子フォルダーを読み込む（同じフォルダーの読み込みは1回にまとめる）。</summary>
    private Task EnsureChildrenAsync(TreeNode node)
    {
        if (node.Nodes.Count != 1 || node.Nodes[0].Tag != DummyTag || node.Tag is not string) return Task.CompletedTask;
        if (loading.TryGetValue(node, out var running)) return running;
        var task = LoadChildrenAsync(node);
        if (!task.IsCompleted) loading[node] = task;
        return task;
    }

    private async Task LoadChildrenAsync(TreeNode node)
    {
        if (node.Tag is not string path) return;
        node.Nodes[0].Text = "読み込み中...";
        bool hidden = ShowHidden();
        List<string> dirs;
        try
        {
            // 子フォルダーの列挙は別スレッドで（遅いドライブでも固まらない）
            dirs = await Task.Run(() =>
            {
                var opts = new EnumerationOptions
                {
                    IgnoreInaccessible = true,
                    AttributesToSkip = hidden ? 0 : FileAttributes.Hidden,
                };
                var l = Directory.EnumerateDirectories(path, "*", opts).ToList();
                l.Sort((a, b) => NativeMethods.StrCmpLogicalW(Path.GetFileName(a), Path.GetFileName(b)));
                return l;
            });
        }
        catch
        {
            node.Nodes.Clear();
            return;
        }
        finally { loading.Remove(node); }
        if (IsDisposed || node.TreeView != this) return;
        BeginUpdate();
        node.Nodes.Clear();
        int folder = IconCache.FolderIndex;
        foreach (var d in dirs) node.Nodes.Add(MakeFolderNode(Path.GetFileName(d), d, folder));
        EndUpdate();
    }

    // ================= 今のフォルダーへの追従 =================

    /// <summary>
    /// path のフォルダーをツリー上で開いて選択する（PC の下のドライブからたどる）。
    /// 途中で見つからない階層（隠しフォルダー・ZIP の中など）があれば、たどれた所までを選ぶ。
    /// 別の SyncTo が呼ばれたら古い方は途中でやめる。一覧へのフォーカスは奪わない。
    /// </summary>
    public async void SyncTo(string? path)
    {
        int version = ++syncVersion;
        if (string.IsNullOrEmpty(path) || pcRoot == null) return;
        try
        {
            if (ComputerFolder.IsPath(path))
            {
                SelectedNode = pcRoot;
                pcRoot.EnsureVisible();
                return;
            }
            var root = Path.GetPathRoot(path);
            if (string.IsNullOrEmpty(root)) return;
            if (drivesLoadTask is { IsCompleted: false } pendingDrives)
            {
                await pendingDrives;
                if (version != syncVersion || IsDisposed || pcRoot == null) return;
            }
            var node = pcRoot.Nodes.Cast<TreeNode>().FirstOrDefault(n => n.Tag is string p && FileOps.PathEquals(p, root));
            if (node == null) return; // UNC パスなど、ツリーに無い場所
            foreach (var part in path[root.Length..].Split('\\', StringSplitOptions.RemoveEmptyEntries))
            {
                await EnsureChildrenAsync(node);
                if (version != syncVersion || IsDisposed) return;
                var child = node.Nodes.Cast<TreeNode>().FirstOrDefault(n =>
                    n.Tag is string && string.Equals(n.Text, part, StringComparison.OrdinalIgnoreCase));
                if (child == null)
                {
                    // 隠しフォルダーなど、ツリーに出していないフォルダーの中を開いているときは、その場所だけ足す
                    // （エクスプローラーと同じ）。ZIP の中など実在しない階層ならそこで止める。
                    if (node.Tag is not string parentPath) break;
                    var childPath = Path.Combine(parentPath, part);
                    bool exists = await Task.Run(() => Directory.Exists(childPath));
                    if (version != syncVersion || IsDisposed) return;
                    if (!exists) break;
                    child = MakeFolderNode(part, childPath, IconCache.FolderIndex);
                    int position = 0;
                    while (position < node.Nodes.Count && NativeMethods.StrCmpLogicalW(node.Nodes[position].Text, part) < 0) position++;
                    node.Nodes.Insert(position, child);
                }
                node = child;
            }
            if (version != syncVersion || IsDisposed || SelectedNode == node) return;
            BeginUpdate();
            try
            {
                for (var p = node.Parent; p != null; p = p.Parent) if (!p.IsExpanded) p.Expand();
                SelectedNode = node;
            }
            finally { EndUpdate(); }
            node.EnsureVisible();
        }
        catch (Exception ex) { Program.Log(ex); }
    }

    // ================= 操作 =================

    private void OnNodeMouseClick(object? sender, TreeNodeMouseClickEventArgs e)
    {
        if (e.Node == null) return;
        var path = NavigationPath(e.Node);
        if (path == null) return;
        var hit = HitTest(e.Location);
        if (hit.Location == TreeViewHitTestLocations.PlusMinus) return;
        if (e.Button == MouseButtons.Left) OpenHere?.Invoke(path, false);
        else if (e.Button == MouseButtons.Middle) OpenInNewTab?.Invoke(path, false);
    }

    private void OnKeyDown(object? sender, KeyEventArgs e)
    {
        if (e.KeyCode == Keys.Enter && SelectedNode is { } node && NavigationPath(node) is { } path)
        {
            e.SuppressKeyPress = true;
            OpenHere?.Invoke(path, true);
        }
    }

    private string? NavigationPath(TreeNode node) => node == pcRoot ? ComputerFolder.Path : node.Tag as string;

    private void OnMenuOpening(object? sender, CancelEventArgs e)
    {
        menu.Items.Clear();
        var node = SelectedNode;
        if (node?.Tag is string path)
        {
            menu.Items.Add("開く", null, (s, a) => OpenHere?.Invoke(path, false));
            menu.Items.Add("新しいウィンドウで開く", null, (s, a) => OpenInNewWindow?.Invoke(path));
            menu.Items.Add("新しいタブで開く", null, (s, a) => OpenInNewTab?.Invoke(path, true));
            if (OtherPaneOpener?.Invoke() is { } other)
                menu.Items.Add("もう一方のペインで開く", null, (s, a) => other(path));
            if (node.Parent == favRoot)
                menu.Items.Add("お気に入りから削除", null, (s, a) => RemoveFavorite?.Invoke(path));
            else
                menu.Items.Add("お気に入りに追加", null, (s, a) => AddFavorite?.Invoke(path));
            menu.Items.Add("パスをコピー", null, (s, a) => Clipboard.SetText(path));
            menu.Items.Add(new ToolStripSeparator());
        }
        menu.Items.Add("ツリーを最新の情報に更新", null, (s, a) => Build());
        e.Cancel = false;
    }

    // ================= ドラッグ＆ドロップ =================

    private (TreeNode? Node, string? Dir) DropTarget(DragEventArgs e)
    {
        var node = GetNodeAt(PointToClient(new Point(e.X, e.Y)));
        return node?.Tag is string path ? (node, path) : (node, null);
    }

    private void OnFileDragOver(object? sender, DragEventArgs e)
    {
        var (node, dir) = DropTarget(e);
        var sources = DropRules.Files(e.Data);
        e.Effect = sources == null || dir == null ? DragDropEffects.None : DropRules.Decide(e, sources, dir);
        SetDropHighlight(e.Effect == DragDropEffects.None ? null : node);
        if (node != hoverNode)
        {
            hoverNode = node;
            hoverExpand.Stop();
            if (node != null && !node.IsExpanded && node.Nodes.Count > 0) hoverExpand.Start();
        }
    }

    private void OnFileDragDrop(object? sender, DragEventArgs e)
    {
        EndDropFeedback();
        var (_, dir) = DropTarget(e);
        if (dir == null || DropRules.Files(e.Data) is not { } sources) return;
        DropRules.ExecuteLater(this, DropRules.Decide(e, sources, dir), sources, dir, () => FilesDropped?.Invoke());
    }

    private void EndDropFeedback()
    {
        hoverExpand.Stop();
        hoverNode = null;
        SetDropHighlight(null);
    }

    /// <summary>ドロップ先のフォルダーを強調表示する（選択は変えない）。</summary>
    private void SetDropHighlight(TreeNode? node)
    {
        if (node == dropNode || !IsHandleCreated) return;
        dropNode = node;
        const int TVM_SELECTITEM = 0x110B, TVGN_DROPHILITE = 0x8;
        SendMessage(Handle, TVM_SELECTITEM, TVGN_DROPHILITE, node?.Handle ?? IntPtr.Zero);
    }

    [DllImport("user32.dll")]
    private static extern IntPtr SendMessage(IntPtr hWnd, int msg, IntPtr wParam, IntPtr lParam);

    protected override void Dispose(bool disposing)
    {
        if (disposing) IconCache.Changed -= OnIconsChanged;
        if (disposing)
        {
            syncVersion++;
            hoverExpand.Dispose();
            menu.Dispose();
        }
        base.Dispose(disposing);
    }
}
