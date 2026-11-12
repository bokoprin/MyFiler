using System.Diagnostics;

namespace MyFiler;

/// <summary>メイン画面：左にフォルダーツリー、右に2つのタブ付きファイル一覧。</summary>
internal sealed class MainForm : Form
{
    private readonly Settings settings = Settings.Load();
    private readonly string? startupPath;
    private readonly bool isPrimary;
    private readonly MenuStrip menuStrip = new();
    private readonly SplitContainer mainSplit = new() { Dock = DockStyle.Fill, FixedPanel = FixedPanel.Panel1 };
    private readonly SplitContainer paneSplit = new() { Dock = DockStyle.Fill };
    private readonly ExplorerTreeView tree = new()
    {
        Dock = DockStyle.Fill, HideSelection = false, ShowLines = false, HotTracking = true,
        FullRowSelect = true, BorderStyle = BorderStyle.None,
    };
    private readonly ContextMenuStrip treeMenu = new();
    private readonly PaneGroup group1 = new() { Dock = DockStyle.Fill };
    private readonly PaneGroup group2 = new() { Dock = DockStyle.Fill };
    private readonly TreeNode favRoot = new("お気に入り");
    private PaneGroup activeGroup;
    private ToolStripMenuItem miDual = null!, miHorizontal = null!, miHidden = null!, miTree = null!, miFavorites = null!;
    private ToolStripMenuItem miExplorerMenu = null!;
    private static readonly object DummyTag = new();

    private static string Home => Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
    private FilePane ActivePane => activeGroup.Current;

    private const string HelpText =
        "【移動】\n" +
        "  Enter / ダブルクリック … 開く（ZIP は中を開く）\n" +
        "  Backspace / Alt+↑ … 上のフォルダー\n" +
        "  Alt+← / Alt+→ / マウスの戻る・進む … 戻る・進む\n" +
        "  Ctrl+L / Alt+D / F4 … アドレスバー\n" +
        "  Ctrl+F … 絞り込み（* ? 使用可、スペース区切りで AND）\n" +
        "  Tab … もう一方のペインへ\n" +
        "  文字キー … その文字で始まる項目へジャンプ\n\n" +
        "【タブ】\n" +
        "  Ctrl+T … 新しいタブ    Ctrl+W / タブを中クリック … タブを閉じる\n" +
        "  Ctrl+Tab / Ctrl+Shift+Tab … 次 / 前のタブ\n" +
        "  Ctrl+Shift+T … 閉じたタブを開く\n" +
        "  フォルダーを中クリック … 新しいタブで開く\n\n" +
        "【ファイル操作】\n" +
        "  Ctrl+C / Ctrl+X / Ctrl+V … コピー / 切り取り / 貼り付け\n" +
        "  Delete … ごみ箱へ    Shift+Delete … 完全に削除\n" +
        "  F2 … 名前の変更    Ctrl+Shift+N … 新しいフォルダー\n" +
        "  Ctrl+A … すべて選択    Ctrl+Shift+C … パスをコピー\n" +
        "  Alt+Enter … プロパティ\n" +
        "  ドラッグ＆ドロップ … 同じドライブは移動、別ドライブはコピー\n" +
        "                       （Ctrl でコピー、Shift で移動）\n\n" +
        "【ZIP】\n" +
        "  ZIP の中は読み取り専用。コピー・ドラッグ・もう一方のペインへ展開ができる\n" +
        "  ZIP を右クリック →「フォルダーに展開」で丸ごと展開\n\n" +
        "【表示】\n" +
        "  F5 … 最新の情報に更新    Ctrl+H … 隠しファイル表示\n" +
        "  Ctrl+D … お気に入りに追加\n\n" +
        "【右クリックメニュー】\n" +
        "  エクスプローラーと同じメニュー（Shift+右クリックで拡張メニュー）\n" +
        "  MyFiler 独自の項目は、メニュー末尾の「MyFiler」の中\n" +
        "  表示 →「エクスプローラーと同じ右クリックメニュー」をオフにすると軽い独自メニューになる\n" +
        "  （ZIP の中では常に独自メニュー）";

    public MainForm(string? startupPath, bool isPrimary)
    {
        this.startupPath = startupPath;
        this.isPrimary = isPrimary;
        Text = "MyFiler";
        try { Icon = Icon.ExtractAssociatedIcon(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "explorer.exe")); }
        catch { /* アイコンが取れなくても問題なし */ }
        Size = LogicalToDeviceUnits(new Size(1200, 750));
        activeGroup = group1;

        BuildMenu();
        tree.ImageList = IconCache.Images;
        tree.ContextMenuStrip = treeMenu;
        tree.BeforeExpand += OnTreeBeforeExpand;
        tree.NodeMouseClick += OnTreeNodeMouseClick;
        tree.KeyDown += OnTreeKeyDown;
        tree.MouseDown += (s, e) =>
        {
            if (e.Button == MouseButtons.Right && tree.GetNodeAt(e.Location) is { } n) tree.SelectedNode = n;
        };
        treeMenu.Opening += OnTreeMenuOpening;

        mainSplit.Panel1.Controls.Add(tree);
        mainSplit.Panel2.Controls.Add(paneSplit);
        paneSplit.Panel1.Controls.Add(group1);
        paneSplit.Panel2.Controls.Add(group2);
        Controls.Add(mainSplit);
        Controls.Add(menuStrip);
        MainMenuStrip = menuStrip;

        foreach (var g in new[] { group1, group2 })
        {
            var group = g;
            group.ConfigurePane = pane =>
            {
                pane.GetOtherPane = () => OtherPane(pane);
                pane.AddFavorite = AddFavorite;
            };
            group.GroupActivated += (s, e) => SetActiveGroup(group);
            group.CurrentPathChanged += (s, e) =>
            {
                group.SetActive(group == activeGroup);
                if (group == activeGroup) UpdateTitle();
            };
        }

        // ウィンドウ位置の復元（画面外になる場合は既定位置）
        if (settings.WindowBounds is { Length: 4 } b)
        {
            var rect = new Rectangle(b[0], b[1], b[2], b[3]);
            if (rect.Width > 200 && rect.Height > 150 && Screen.AllScreens.Any(s => s.WorkingArea.IntersectsWith(rect)))
            {
                StartPosition = FormStartPosition.Manual;
                Bounds = rect;
            }
        }
        if (settings.Maximized) WindowState = FormWindowState.Maximized;
    }

    protected override async void OnLoad(EventArgs e)
    {
        base.OnLoad(e);
        try { mainSplit.SplitterDistance = Math.Clamp(settings.TreeWidth, 50, Math.Max(50, ClientSize.Width - 200)); } catch { }
        mainSplit.Panel1Collapsed = !settings.ShowTree;
        miTree.Checked = settings.ShowTree;
        miHidden.Checked = settings.ShowHidden;
        miExplorerMenu.Checked = settings.ExplorerContextMenu;
        FilePane.UseExplorerMenu = settings.ExplorerContextMenu;
        SetHorizontal(settings.Horizontal);
        SetDual(settings.DualPane);
        BuildTree();

        group1.SetShowHidden(settings.ShowHidden);
        group2.SetShowHidden(settings.ShowHidden);
        // タブの復元（表に出ているタブだけ読み込む）
        group1.Restore(settings.Tabs1 ?? Legacy(settings.Pane1), settings.TabIndex1, Home);
        group2.Restore(settings.Tabs2 ?? Legacy(settings.Pane2), settings.TabIndex2, Home);
        SetActiveGroup(group1);
        group1.Current.FocusList();

        if (startupPath != null) await OpenExternalAsync(startupPath);

        static List<Settings.PaneState> Legacy(Settings.PaneState? p) => p == null ? new() : new() { p };
    }

    protected override void OnShown(EventArgs e)
    {
        base.OnShown(e);
        // 2つ目以降の起動から送られてくるフォルダーを受け取る
        if (isPrimary)
        {
            SingleInstance.StartServer(path =>
            {
                try { BeginInvoke(() => OpenFromOtherInstance(path)); }
                catch (InvalidOperationException) { /* 終了中 */ }
            });
        }
    }

    private async void OpenFromOtherInstance(string path)
    {
        if (WindowState == FormWindowState.Minimized) WindowState = FormWindowState.Normal;
        Activate();
        if (!string.IsNullOrWhiteSpace(path)) await OpenExternalAsync(path);
    }

    /// <summary>外部（フォルダーのダブルクリック等）から渡されたパスを新しいタブで開く。</summary>
    private async Task OpenExternalAsync(string raw)
    {
        var path = Program.CleanArg(raw);
        if (path == null) return;
        bool exists = Directory.Exists(path) || File.Exists(path) || ZipSupport.TrySplit(path, out _, out _);
        if (!exists)
        {
            // 特殊なフォルダー（コントロールパネル等）は標準エクスプローラーに任せる
            try { Process.Start("explorer.exe", $"\"{path}\""); } catch { }
            return;
        }
        if (FileOps.PathEquals(ActivePane.CurrentPath, path))
        {
            ActivePane.FocusList();
            return;
        }
        var pane = activeGroup.AddTab(null, select: true);
        if (await pane.OpenPathAsync(path)) pane.FocusList();
        else activeGroup.CloseTab(pane);
    }

    protected override void OnFormClosing(FormClosingEventArgs e)
    {
        base.OnFormClosing(e);
        var r = WindowState == FormWindowState.Normal ? Bounds : RestoreBounds;
        settings.WindowBounds = new[] { r.X, r.Y, r.Width, r.Height };
        settings.Maximized = WindowState == FormWindowState.Maximized;
        if (!mainSplit.Panel1Collapsed) settings.TreeWidth = mainSplit.SplitterDistance;
        if (!paneSplit.Panel2Collapsed)
        {
            double total = paneSplit.Orientation == Orientation.Vertical ? paneSplit.Width : paneSplit.Height;
            if (total > 0) settings.PaneRatio = paneSplit.SplitterDistance / total;
        }
        settings.Tabs1 = group1.GetState();
        settings.TabIndex1 = group1.SelectedIndex;
        settings.Tabs2 = group2.GetState();
        settings.TabIndex2 = group2.SelectedIndex;
        settings.Pane1 = null;
        settings.Pane2 = null;
        settings.Save();
    }

    protected override void WndProc(ref Message m)
    {
        // Windows 標準メニュー表示中のサブメニュー描画用
        if (ShellContextMenu.HandleMessage(ref m)) return;
        base.WndProc(ref m);
    }

    protected override bool ProcessCmdKey(ref Message msg, Keys keyData)
    {
        switch (keyData)
        {
            case Keys.Tab when miDual.Checked && ActivePane.ListFocused:
                var other = activeGroup == group1 ? group2 : group1;
                SetActiveGroup(other);
                other.Current.FocusList();
                return true;
            case Keys.Control | Keys.T:
                activeGroup.DuplicateCurrent(Home);
                return true;
            case Keys.Control | Keys.W:
                activeGroup.CloseTab(ActivePane);
                return true;
            case Keys.Control | Keys.Tab:
                activeGroup.SelectNext(1);
                return true;
            case Keys.Control | Keys.Shift | Keys.Tab:
                activeGroup.SelectNext(-1);
                return true;
            case Keys.Control | Keys.Shift | Keys.T:
                activeGroup.ReopenClosed();
                return true;
        }
        return base.ProcessCmdKey(ref msg, keyData);
    }

    // ================= ペイン =================

    private FilePane? OtherPane(FilePane p)
    {
        if (!miDual.Checked) return null;
        return group1.Contains(p) ? group2.Current : group1.Current;
    }

    private void SetActiveGroup(PaneGroup g)
    {
        activeGroup = g;
        group1.SetActive(g == group1);
        group2.SetActive(g == group2);
        UpdateTitle();
    }

    private void UpdateTitle()
    {
        var path = ActivePane.DisplayPath;
        Text = string.IsNullOrEmpty(path) ? "MyFiler" : $"{path} - MyFiler";
    }

    private void SetDual(bool dual)
    {
        miDual.Checked = dual;
        settings.DualPane = dual;
        paneSplit.Panel2Collapsed = !dual;
        if (dual) ApplyPaneRatio();
        else if (activeGroup == group2)
        {
            SetActiveGroup(group1);
            group1.Current.FocusList();
        }
    }

    private void SetHorizontal(bool horizontal)
    {
        miHorizontal.Checked = horizontal;
        settings.Horizontal = horizontal;
        paneSplit.Orientation = horizontal ? Orientation.Horizontal : Orientation.Vertical;
        ApplyPaneRatio();
    }

    private void ApplyPaneRatio()
    {
        int total = paneSplit.Orientation == Orientation.Vertical ? paneSplit.Width : paneSplit.Height;
        if (total <= 100) return;
        try { paneSplit.SplitterDistance = (int)(total * Math.Clamp(settings.PaneRatio, 0.1, 0.9)); } catch { }
    }

    // ================= メニュー =================

    private void BuildMenu()
    {
        var file = new ToolStripMenuItem("ファイル(&F)");
        file.DropDownItems.Add(new ToolStripMenuItem("新しいタブ(&T)", null, (s, e) => activeGroup.DuplicateCurrent(Home))
            { ShortcutKeyDisplayString = "Ctrl+T" });
        file.DropDownItems.Add(new ToolStripMenuItem("タブを閉じる(&W)", null, (s, e) => activeGroup.CloseTab(ActivePane))
            { ShortcutKeyDisplayString = "Ctrl+W" });
        file.DropDownItems.Add(new ToolStripMenuItem("閉じたタブを開く(&R)", null, (s, e) => activeGroup.ReopenClosed())
            { ShortcutKeyDisplayString = "Ctrl+Shift+T" });
        file.DropDownItems.Add(new ToolStripSeparator());
        file.DropDownItems.Add(new ToolStripMenuItem("設定フォルダーを開く(&S)", null,
            (s, e) => { Directory.CreateDirectory(Settings.Dir); ActivePane.Navigate(Settings.Dir); }));
        file.DropDownItems.Add(new ToolStripSeparator());
        file.DropDownItems.Add(new ToolStripMenuItem("終了(&X)", null, (s, e) => Close()));

        var viewMenu = new ToolStripMenuItem("表示(&V)");
        miDual = new ToolStripMenuItem("2画面表示(&D)", null, (s, e) => SetDual(!miDual.Checked))
            { ShortcutKeys = Keys.Control | Keys.Shift | Keys.D };
        miHorizontal = new ToolStripMenuItem("上下に並べる(&O)", null, (s, e) => SetHorizontal(!miHorizontal.Checked));
        miTree = new ToolStripMenuItem("フォルダーツリー(&T)", null, (s, e) =>
        {
            miTree.Checked = !miTree.Checked;
            settings.ShowTree = miTree.Checked;
            mainSplit.Panel1Collapsed = !miTree.Checked;
        }) { ShortcutKeys = Keys.Control | Keys.Shift | Keys.E };
        miHidden = new ToolStripMenuItem("隠しファイルを表示(&H)", null, (s, e) =>
        {
            miHidden.Checked = !miHidden.Checked;
            settings.ShowHidden = miHidden.Checked;
            group1.SetShowHidden(miHidden.Checked);
            group2.SetShowHidden(miHidden.Checked);
        }) { ShortcutKeys = Keys.Control | Keys.H };
        miExplorerMenu = new ToolStripMenuItem("エクスプローラーと同じ右クリックメニュー(&M)", null, (s, e) =>
        {
            miExplorerMenu.Checked = !miExplorerMenu.Checked;
            settings.ExplorerContextMenu = miExplorerMenu.Checked;
            FilePane.UseExplorerMenu = miExplorerMenu.Checked;
        });
        viewMenu.DropDownItems.AddRange(new ToolStripItem[]
        {
            miDual, miHorizontal, miTree, new ToolStripSeparator(), miHidden, new ToolStripSeparator(), miExplorerMenu,
        });

        miFavorites = new ToolStripMenuItem("お気に入り(&A)");
        miFavorites.DropDownOpening += (s, e) => RebuildFavoritesMenu();
        RebuildFavoritesMenu();

        var help = new ToolStripMenuItem("ヘルプ(&H)");
        help.DropDownItems.Add(new ToolStripMenuItem("キー操作一覧(&K)", null,
            (s, e) => MessageBox.Show(this, HelpText, "キー操作一覧")) { ShortcutKeys = Keys.F1 });

        menuStrip.Items.AddRange(new ToolStripItem[] { file, viewMenu, miFavorites, help });
    }

    private void RebuildFavoritesMenu()
    {
        miFavorites.DropDownItems.Clear();
        miFavorites.DropDownItems.Add(new ToolStripMenuItem("現在のフォルダーを追加(&A)", null,
            (s, e) => AddFavorite(ActivePane.CurrentPath)) { ShortcutKeys = Keys.Control | Keys.D });
        if (settings.Favorites.Count > 0) miFavorites.DropDownItems.Add(new ToolStripSeparator());
        foreach (var fav in settings.Favorites)
        {
            var path = fav;
            miFavorites.DropDownItems.Add(new ToolStripMenuItem(path, null, (s, e) => ActivePane.Navigate(path)));
        }
    }

    private void AddFavorite(string path)
    {
        if (string.IsNullOrEmpty(path)) return;
        if (settings.Favorites.Any(f => FileOps.PathEquals(f, path))) return;
        settings.Favorites.Add(path);
        settings.Save();
        RebuildFavoriteNodes();
    }

    private void RemoveFavorite(string path)
    {
        settings.Favorites.RemoveAll(f => FileOps.PathEquals(f, path));
        settings.Save();
        RebuildFavoriteNodes();
    }

    // ================= フォルダーツリー =================

    private void BuildTree()
    {
        tree.BeginUpdate();
        tree.Nodes.Clear();
        int folder = IconCache.FolderIndex;
        favRoot.ImageIndex = favRoot.SelectedImageIndex = folder;
        tree.Nodes.Add(favRoot);
        RebuildFavoriteNodes();

        var profile = Home;
        AddSpecial("デスクトップ", Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory));
        AddSpecial("ドキュメント", Environment.GetFolderPath(Environment.SpecialFolder.MyDocuments));
        AddSpecial("ダウンロード", Path.Combine(profile, "Downloads"));
        AddSpecial(Path.GetFileName(profile), profile);

        var pc = new TreeNode("PC") { ImageIndex = folder, SelectedImageIndex = folder };
        foreach (var d in DriveInfo.GetDrives())
        {
            var name = d.Name.TrimEnd('\\');
            string label = d.DriveType switch
            {
                // 固定ディスクだけラベルを読む（ネットワークや光学ドライブは待たされることがあるため）
                DriveType.Fixed => SafeLabel(d) is { Length: > 0 } l ? l : "ローカル ディスク",
                DriveType.Network => "ネットワーク ドライブ",
                DriveType.Removable => "リムーバブル ディスク",
                DriveType.CDRom => "DVD ドライブ",
                _ => "ドライブ",
            };
            int img = d.DriveType == DriveType.Fixed ? IconCache.ForPath(d.Name) : folder;
            pc.Nodes.Add(MakeFolderNode($"{label} ({name})", d.Name, img));
        }
        tree.Nodes.Add(pc);
        favRoot.Expand();
        pc.Expand();
        tree.EndUpdate();

        void AddSpecial(string text, string path)
        {
            if (string.IsNullOrEmpty(path)) return;
            tree.Nodes.Add(MakeFolderNode(text, path, folder));
        }
    }

    private static string SafeLabel(DriveInfo d)
    {
        try { return d.IsReady ? d.VolumeLabel : ""; }
        catch { return ""; }
    }

    private void RebuildFavoriteNodes()
    {
        favRoot.Nodes.Clear();
        foreach (var f in settings.Favorites)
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

    private async void OnTreeBeforeExpand(object? sender, TreeViewCancelEventArgs e)
    {
        var node = e.Node;
        if (node == null || node.Nodes.Count != 1 || node.Nodes[0].Tag != DummyTag) return;
        if (node.Tag is not string path) return;
        node.Nodes[0].Text = "読み込み中...";
        bool hidden = settings.ShowHidden;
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
        tree.BeginUpdate();
        node.Nodes.Clear();
        int folder = IconCache.FolderIndex;
        foreach (var d in dirs) node.Nodes.Add(MakeFolderNode(Path.GetFileName(d), d, folder));
        tree.EndUpdate();
    }

    private void OnTreeNodeMouseClick(object? sender, TreeNodeMouseClickEventArgs e)
    {
        if (e.Node?.Tag is not string path) return;
        var hit = tree.HitTest(e.Location);
        if (hit.Location == TreeViewHitTestLocations.PlusMinus) return;
        if (e.Button == MouseButtons.Left) ActivePane.Navigate(path);
        else if (e.Button == MouseButtons.Middle) activeGroup.AddTab(path, select: false);
    }

    private void OnTreeKeyDown(object? sender, KeyEventArgs e)
    {
        if (e.KeyCode == Keys.Enter && tree.SelectedNode?.Tag is string path)
        {
            e.SuppressKeyPress = true;
            ActivePane.Navigate(path);
            ActivePane.FocusList();
        }
    }

    private void OnTreeMenuOpening(object? sender, System.ComponentModel.CancelEventArgs e)
    {
        treeMenu.Items.Clear();
        var node = tree.SelectedNode;
        if (node?.Tag is string path)
        {
            treeMenu.Items.Add("開く", null, (s, a) => ActivePane.Navigate(path));
            treeMenu.Items.Add("新しいタブで開く", null, (s, a) => activeGroup.AddTab(path, select: true));
            if (OtherPane(ActivePane) is { } other)
                treeMenu.Items.Add("もう一方のペインで開く", null, (s, a) => other.Navigate(path));
            if (node.Parent == favRoot)
                treeMenu.Items.Add("お気に入りから削除", null, (s, a) => RemoveFavorite(path));
            else
                treeMenu.Items.Add("お気に入りに追加", null, (s, a) => AddFavorite(path));
            treeMenu.Items.Add("パスをコピー", null, (s, a) => Clipboard.SetText(path));
            treeMenu.Items.Add(new ToolStripSeparator());
        }
        treeMenu.Items.Add("ツリーを最新の情報に更新", null, (s, a) => BuildTree());
        e.Cancel = false;
    }
}
