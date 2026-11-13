using System.Diagnostics;

namespace MyFiler;

/// <summary>メイン画面：左にフォルダーツリー、右に2つのタブ付きファイル一覧。</summary>
internal sealed class MainForm : Form
{
    private readonly Settings settings;
    private readonly Action<bool, bool, bool> persistSettings;
    private bool columnWidthsDirty, zoomDirty;
    private readonly string? startupPath;
    private readonly System.Windows.Forms.Timer appearanceSaveTimer = new() { Interval = 250 };
    private readonly Font zoomBaseFont;
    private Font? zoomFont;
    private ZoomInputRouter? zoomInput;
    private ToolStripMenuItem zoomValue = null!;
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
    private ToolStripMenuItem miExplorerMenu = null!, miOverlays = null!;
    private static readonly object DummyTag = new();

    private static string Home => Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
    private FilePane ActivePane => activeGroup.Current;

    private void ShowHelp()
    {
        var lines = Shortcuts.All.Select(x => $"{Shortcuts.Label(settings, x.Id), -22} {x.Name}{(x.ListOnly ? "（一覧上）" : "")}");
        MessageBox.Show(this, string.Join("\n", lines) +
            "\n\nEnter / ダブルクリック：開く\nフォルダーを中クリック：新しいタブ\nタブを中クリック：閉じる\n\nキーの変更：オプション → ショートカットキーの設定", "キー操作一覧");
    }

    public MainForm(string? startupPath, Action<Settings, bool, bool, bool>? saveSettings = null, Settings? initialSettings = null)
    {
        settings = initialSettings ?? Settings.Load();
        this.startupPath = startupPath;
        persistSettings = saveSettings == null
            ? (shortcuts, columns, zoom) => settings.Save(shortcuts, columns, zoom)
            : (shortcuts, columns, zoom) => saveSettings(settings, shortcuts, columns, zoom);
        zoomBaseFont = Font;
        AutoScaleMode = AutoScaleMode.Dpi;
        Text = "MyFiler";
        try { Icon = Icon.ExtractAssociatedIcon(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "explorer.exe")); }
        catch { /* アイコンが取れなくても問題なし */ }
        Size = LogicalToDeviceUnits(new Size(1200, 750));
        activeGroup = group1;

        appearanceSaveTimer.Tick += (s, e) => FlushAppearance();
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
                pane.SetColumnWidths(settings.ListColumnWidths);
                pane.ColumnWidthsChanged = RememberColumnWidths;
                pane.GetOtherPane = () => OtherPane(pane);
                pane.AddFavorite = AddFavorite;
                pane.OpenInNewWindow = OpenFolderWindow;
                pane.UndoFileOperation = UndoFileOperation;
                pane.HandleShortcut = TryShortcut;
                pane.ShortcutLabel = id => Shortcuts.Label(settings, id);
                pane.UpdateShortcutHints();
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
        ApplyContentZoom(settings.ContentZoomPercent);
        zoomInput = new ZoomInputRouter(this, TryShortcut, () => settings.ContentZoomPercent, ApplyContentZoom, key => Shortcuts.All.Any(x =>
            Shortcuts.KeysFor(settings, x).Contains(key) && (!x.ListOnly || activeGroup.Panes.Any(p => p.ListFocused))));
    }

    protected override void OnShown(EventArgs e)
    {
        base.OnShown(e);
        RestoreAppearanceAfterDpi();
    }
    protected override void OnDpiChanged(DpiChangedEventArgs e)
    {
        base.OnDpiChanged(e);
        if (IsHandleCreated) BeginInvoke(() => { if (!IsDisposed) RestoreAppearanceAfterDpi(); });
    }
    private void RestoreAppearanceAfterDpi()
    {
        // WinForms の初回DPI補正は Font も拡大する。ポイント単位の保存倍率を補正完了後に戻す。
        ApplyContentZoomCore(settings.ContentZoomPercent, true);
        foreach (var pane in group1.Panes.Concat(group2.Panes)) pane.SetColumnWidths(settings.ListColumnWidths);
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
        miOverlays.Checked = settings.ShowOverlays;
        FilePane.ShowOverlays = settings.ShowOverlays;
        SetHorizontal(settings.Horizontal);
        SetDual(settings.DualPane);
        BuildTree();

        group1.ShortcutLabel = group2.ShortcutLabel = id => Shortcuts.Label(settings, id);
        group1.SetShowHidden(settings.ShowHidden);
        group2.SetShowHidden(settings.ShowHidden);
        // タブの復元（表に出ているタブだけ読み込む）
        // パス指定での起動は、そのフォルダーを最初のタブに表示する。
        // パス指定がない起動では、これまでどおり前回のタブを復元する。
        group1.Restore(startupPath == null ? settings.Tabs1 ?? Legacy(settings.Pane1) : new() { new Settings.PaneState { Path = startupPath } },
            startupPath == null ? settings.TabIndex1 : 0, Home);
        group2.Restore(settings.Tabs2 ?? Legacy(settings.Pane2), settings.TabIndex2, Home);
        SetActiveGroup(group1);
        // 一覧を作った直後は、DPI 補正が拡大済みの文字にさらに掛かっていることがある。
        // 画面に表示する前に直しておく（表示後に作り直すと、その間ちらつき・待ちが見える）。
        // ここで直せば OnShown の再適用は「変化なし」でほぼ時間がかからない。
        RestoreAppearanceAfterDpi();
        group1.Current.FocusList();

        await Task.CompletedTask;

        static List<Settings.PaneState> Legacy(Settings.PaneState? p) => p == null ? new() : new() { p };
    }

    /// <summary>起動時に指定されたパスを、このウィンドウの最初のタブで開く。</summary>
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
        var pane = ActivePane;
        if (await pane.OpenPathAsync(path)) pane.FocusList();
    }

    protected override void OnFormClosing(FormClosingEventArgs e)
    {
        base.OnFormClosing(e);
        FlushAppearance();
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
        persistSettings(false, false, false);
    }

    protected override void OnDeactivate(EventArgs e)
    {
        base.OnDeactivate(e);
        if (!Disposing && !IsDisposed) FlushAppearance();
    }

    protected override void OnActivated(EventArgs e)
    {
        base.OnActivated(e);
        // 他のアプリ（TortoiseGit のコミット画面など）から戻ってきたら、状態マークを確認し直す
        foreach (var pane in group1.Panes.Concat(group2.Panes)) pane.RefreshOverlays();
    }

    protected override void WndProc(ref Message m)
    {
        // Windows 標準メニュー表示中のサブメニュー描画用
        if (ShellContextMenu.HandleMessage(ref m)) return;
        base.WndProc(ref m);
    }

    protected override bool ProcessCmdKey(ref Message msg, Keys keyData)
    {
        if (TryShortcut(keyData)) return true;
        return base.ProcessCmdKey(ref msg, keyData);
    }

    private bool TryShortcut(Keys keyData)
    {
        var item = Shortcuts.All.FirstOrDefault(x => Shortcuts.KeysFor(settings, x).Contains(keyData));
        if (item == null || (item.ListOnly && !ActivePane.ListFocused)) return false;
        switch (item.Id)
        {
            case "ZoomIn": ApplyContentZoom(settings.ContentZoomPercent + 10); break;
            case "ZoomOut": ApplyContentZoom(settings.ContentZoomPercent - 10); break;
            case "ZoomReset": ApplyContentZoom(100); break;
            case "Undo": UndoFileOperation(); break;
            case "NewWindow": OpenNewWindow(); break;
            case "NewTab": activeGroup.DuplicateCurrent(Home); break;
            case "CloseTab": activeGroup.CloseTab(ActivePane); break;
            case "NextTab": activeGroup.SelectNext(1); break;
            case "PreviousTab": activeGroup.SelectNext(-1); break;
            case "ReopenTab": activeGroup.ReopenClosed(); break;
            case "OtherPane":
                if (!miDual.Checked) return false;
                var other = activeGroup == group1 ? group2 : group1;
                SetActiveGroup(other);
                other.Current.FocusList();
                break;
            case "DualPane": miDual.PerformClick(); break;
            case "Horizontal": miHorizontal.PerformClick(); break;
            case "Tree": miTree.PerformClick(); break;
            case "Hidden": miHidden.PerformClick(); break;
            case "Favorite": AddFavorite(ActivePane.CurrentPath); break;
            case "Help": ShowHelp(); break;
            case "Everything": EverythingSearch.Open(this, settings.EverythingPath, ActivePane); break;
            default: return ActivePane.ExecuteShortcut(item.Id);
        }
        return true;
    }

    private void ApplyContentZoom(int percent) => ApplyContentZoomCore(percent, false);
    private void ApplyContentZoomCore(int percent, bool force)
    {
        percent = Math.Clamp(percent, 50, 300);
        if (!force && percent == settings.ContentZoomPercent && zoomFont != null) return;
        bool changed = settings.ContentZoomPercent != percent;
        var previous = zoomFont;
        var desired = new Font(zoomBaseFont.FontFamily, zoomBaseFont.SizeInPoints * percent / 100f,
            zoomBaseFont.Style, GraphicsUnit.Point);
        if (previous != null && desired.Equals(previous))
        {
            // 同じ大きさなら今のフォントをそのまま使う。
            // （同じ値の新しい Font を代入しても各部品は古い Font を使い続けるため、古い方を破棄すると壊れる）
            desired.Dispose();
            desired = previous;
            previous = null;
        }
        zoomFont = desired;
        settings.ContentZoomPercent = percent;
        SuspendLayout();
        try
        {
            Font = zoomFont;
            ApplyChildFonts(this, zoomFont);
            // アイコンも文字サイズ・モニターの拡大率に合わせる（文字の高さの1.2倍まで、最大48ピクセル）
            int iconSize = (int)Math.Round(16 * DeviceDpi / 96d * percent / 100d);
            iconSize = Math.Min(iconSize, Math.Max(IconCache.MinIconSize, (int)(Font.Height * 1.2)));
            if (IconCache.SetIconSize(iconSize)) RefreshTreeIcons(tree.Nodes);
            tree.ItemHeight = Math.Clamp(Math.Max(Font.Height + LogicalToDeviceUnits(4), IconCache.Images.ImageSize.Height + 2), 1, 255);
            if (zoomValue != null) zoomValue.Text = percent + "%";
        }
        finally { ResumeLayout(true); previous?.Dispose(); }
        if (changed)
        {
            zoomDirty = true;
            appearanceSaveTimer.Stop(); appearanceSaveTimer.Start();
        }
    }

    private static void ApplyChildFonts(Control parent, Font font)
    {
        // PerMonitorV2 は子コントロールにもDPI別フォントを保持するため、親だけの変更では戻らない。
        foreach (Control child in parent.Controls)
        {
            child.Font = font;
            ApplyChildFonts(child, font);
        }
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing) { appearanceSaveTimer.Dispose(); zoomInput?.Dispose(); }
        base.Dispose(disposing);
        if (disposing) { zoomFont?.Dispose(); zoomFont = null; }
    }

    private void UndoFileOperation()
    {
        // アドレス・絞り込み欄のCtrl+Zは文字入力のUndoを優先する。
        if (ActivePane.UndoTextInput()) return;
        if (!UndoHistory.CanUndo && UndoHistory.Description == "元に戻す") return;
        if (!UndoHistory.TryUndo(this, out var error) && error != null)
            MessageBox.Show(this, error, "元に戻す");
        foreach (var pane in group1.Panes.Concat(group2.Panes)) pane.Reload();
    }

    private void ConfigureShortcuts()
    {
        using var dialog = new ShortcutDialog(settings);
        if (dialog.ShowDialog(this) != DialogResult.OK) return;
        settings.ShortcutKeys = Shortcuts.Copy(dialog.Bindings);
        settings.ShortcutVersion = 2;
        settings.EverythingPath = dialog.EverythingPath;
        persistSettings(true, false, false);
        UpdateShortcutLabels();
        foreach (var pane in group1.Panes.Concat(group2.Panes)) pane.UpdateShortcutHints();
    }

    private void UpdateShortcutLabels()
    {
        var names = new Dictionary<string, string>
        {
            ["新しいウィンドウで開く"] = "NewWindow", ["新しいタブ"] = "NewTab",
            ["タブを閉じる"] = "CloseTab", ["閉じたタブを開く"] = "ReopenTab",
            ["2画面表示"] = "DualPane", ["上下に並べる"] = "Horizontal",
            ["フォルダーツリー"] = "Tree", ["隠しファイルを表示"] = "Hidden",
            ["現在のフォルダーを追加"] = "Favorite", ["キー操作一覧"] = "Help",
            ["Everythingで現在のフォルダーを検索"] = "Everything",
        };
        void Update(ToolStripItemCollection items)
        {
            foreach (var item in items.OfType<ToolStripMenuItem>())
            {
                item.ShortcutKeys = Keys.None;
                var label = (item.Text ?? "").Split('(')[0];
                if (item.Tag is string zoomId && zoomId.StartsWith("Zoom")) item.ShortcutKeyDisplayString = Shortcuts.Label(settings, zoomId);
                else if (names.TryGetValue(label, out var id)) item.ShortcutKeyDisplayString = Shortcuts.Label(settings, id);
                Update(item.DropDownItems);
            }
        }
        Update(menuStrip.Items);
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
        group2.SetVisiblePane(dual);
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

    private void RememberColumnWidths(int[] widths)
    {
        settings.ListColumnWidths = (int[])widths.Clone();
        columnWidthsDirty = true;
        foreach (var pane in group1.Panes.Concat(group2.Panes)) pane.SetColumnWidths(widths);
        appearanceSaveTimer.Stop(); appearanceSaveTimer.Start();
    }
    private void FlushAppearance()
    {
        if (!appearanceSaveTimer.Enabled) return;
        appearanceSaveTimer.Stop();
        persistSettings(false, columnWidthsDirty, zoomDirty);
        columnWidthsDirty = zoomDirty = false;
    }
    private void OpenFolderWindow(string path)
    {
        FlushAppearance();
        Program.OpenNewWindow(path);
    }
    private void OpenNewWindow() => OpenFolderWindow(ActivePane.DisplayPath == "" ? Home : ActivePane.DisplayPath);

    private void BuildMenu()
    {
        var file = new ToolStripMenuItem("ファイル(&F)");
        var undo = new ToolStripMenuItem("元に戻す(&U)", null, (s, e) => UndoFileOperation());
        file.DropDownOpening += (s, e) => { undo.Text = UndoHistory.Description; undo.Enabled = UndoHistory.CanUndo; undo.ShortcutKeyDisplayString = Shortcuts.Label(settings, "Undo"); };
        file.DropDownItems.Add(undo);
        file.DropDownItems.Add(new ToolStripSeparator());
        file.DropDownItems.Add(new ToolStripMenuItem("新しいウィンドウで開く(&N)", null, (s, e) => OpenNewWindow())
            { ShortcutKeyDisplayString = "Ctrl+N" });
        file.DropDownItems.Add(new ToolStripMenuItem("新しいタブ(&T)", null, (s, e) => activeGroup.DuplicateCurrent(Home))
            { ShortcutKeyDisplayString = "Ctrl+T" });
        file.DropDownItems.Add(new ToolStripMenuItem("タブを閉じる(&W)", null, (s, e) => activeGroup.CloseTab(ActivePane))
            { ShortcutKeyDisplayString = "Ctrl+W" });
        file.DropDownItems.Add(new ToolStripMenuItem("閉じたタブを開く(&R)", null, (s, e) => activeGroup.ReopenClosed())
            { ShortcutKeyDisplayString = "Ctrl+Shift+T" });
        file.DropDownItems.Add(new ToolStripMenuItem("Everythingで現在のフォルダーを検索", null,
            (s, e) => EverythingSearch.Open(this, settings.EverythingPath, ActivePane)));
        file.DropDownItems.Add(new ToolStripSeparator());
        file.DropDownItems.Add(new ToolStripMenuItem("設定フォルダーを開く(&S)", null,
            (s, e) => { Directory.CreateDirectory(Settings.Dir); ActivePane.Navigate(Settings.Dir); }));
        file.DropDownItems.Add(new ToolStripSeparator());
        file.DropDownItems.Add(new ToolStripMenuItem("終了(&X)", null, (s, e) => Close()));

        var viewMenu = new ToolStripMenuItem("表示(&V)");
        miDual = new ToolStripMenuItem("2画面表示(&D)", null, (s, e) => SetDual(!miDual.Checked))
            { ShortcutKeyDisplayString = "" };
        miHorizontal = new ToolStripMenuItem("上下に並べる(&O)", null, (s, e) => SetHorizontal(!miHorizontal.Checked));
        miTree = new ToolStripMenuItem("フォルダーツリー(&T)", null, (s, e) =>
        {
            miTree.Checked = !miTree.Checked;
            settings.ShowTree = miTree.Checked;
            mainSplit.Panel1Collapsed = !miTree.Checked;
        });
        miHidden = new ToolStripMenuItem("隠しファイルを表示(&H)", null, (s, e) =>
        {
            miHidden.Checked = !miHidden.Checked;
            settings.ShowHidden = miHidden.Checked;
            group1.SetShowHidden(miHidden.Checked);
            group2.SetShowHidden(miHidden.Checked);
        });
        miExplorerMenu = new ToolStripMenuItem("エクスプローラーと同じ右クリックメニュー(&M)", null, (s, e) =>
        {
            miExplorerMenu.Checked = !miExplorerMenu.Checked;
            settings.ExplorerContextMenu = miExplorerMenu.Checked;
            FilePane.UseExplorerMenu = miExplorerMenu.Checked;
        });
        miOverlays = new ToolStripMenuItem("Git・SVN の状態マーク(&G)", null, (s, e) =>
        {
            miOverlays.Checked = !miOverlays.Checked;
            settings.ShowOverlays = miOverlays.Checked;
            FilePane.ShowOverlays = miOverlays.Checked;
            foreach (var pane in group1.Panes.Concat(group2.Panes)) pane.OnOverlaySettingChanged();
        });
        viewMenu.DropDownItems.AddRange(new ToolStripItem[]
        {
            miDual, miHorizontal, miTree, new ToolStripSeparator(), miHidden, miOverlays, new ToolStripSeparator(), miExplorerMenu,
        });

        var fontMenu = new ToolStripMenuItem("文字サイズ");
        zoomValue = new ToolStripMenuItem(settings.ContentZoomPercent + "%") { Enabled = false };
        fontMenu.DropDownItems.Add(zoomValue);
        foreach (var id in new[] { "ZoomIn", "ZoomOut", "ZoomReset" })
        {
            string command = id;
            var definition = Shortcuts.All.Single(x => x.Id == id);
            fontMenu.DropDownItems.Add(new ToolStripMenuItem(definition.Name, null, (s, e) =>
            {
                ApplyContentZoom(command == "ZoomReset" ? 100 : settings.ContentZoomPercent + (command == "ZoomIn" ? 10 : -10));
            }) { Tag = id });
        }
        viewMenu.DropDownItems.Add(fontMenu);

        miFavorites = new ToolStripMenuItem("お気に入り(&A)");
        miFavorites.DropDownOpening += (s, e) => RebuildFavoritesMenu();
        RebuildFavoritesMenu();

        var help = new ToolStripMenuItem("ヘルプ(&H)");
        help.DropDownItems.Add(new ToolStripMenuItem("キー操作一覧(&K)", null,
            (s, e) => ShowHelp()));

        var options = new ToolStripMenuItem("オプション(&O)");
        options.DropDownItems.Add(new ToolStripMenuItem("ショートカットキーの設定(&K)", null, (s, e) => ConfigureShortcuts()));
        menuStrip.Items.AddRange(new ToolStripItem[] { file, viewMenu, miFavorites, options, help });
        UpdateShortcutLabels();
    }

    private void RebuildFavoritesMenu()
    {
        miFavorites.DropDownItems.Clear();
        miFavorites.DropDownItems.Add(new ToolStripMenuItem("現在のフォルダーを追加(&A)", null,
            (s, e) => AddFavorite(ActivePane.CurrentPath)));
        UpdateShortcutLabels();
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
        persistSettings(false, false, false);
        RebuildFavoriteNodes();
    }

    private void RemoveFavorite(string path)
    {
        settings.Favorites.RemoveAll(f => FileOps.PathEquals(f, path));
        persistSettings(false, false, false);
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

    /// <summary>アイコンの大きさが変わってアイコン番号が振り直されたとき、ツリーの番号を取り直す（開閉状態は保つ）。</summary>
    private void RefreshTreeIcons(TreeNodeCollection nodes)
    {
        if (nodes == tree.Nodes) tree.BeginUpdate();
        try
        {
            foreach (TreeNode node in nodes)
            {
                if (node.Tag == DummyTag) continue;
                // BuildTree と同じ決め方：固定ディスクのルートはドライブのアイコン、それ以外はフォルダーのアイコン
                int image = node.Tag is string path && IsFixedDriveRoot(path) ? IconCache.ForPath(path) : IconCache.FolderIndex;
                node.ImageIndex = node.SelectedImageIndex = image;
                RefreshTreeIcons(node.Nodes);
            }
        }
        finally { if (nodes == tree.Nodes) tree.EndUpdate(); }

        static bool IsFixedDriveRoot(string path)
        {
            if (path.Length != 3 || path[1] != ':' || path[2] != '\\') return false;
            try { return new DriveInfo(path).DriveType == DriveType.Fixed; } catch { return false; }
        }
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
            treeMenu.Items.Add("新しいウィンドウで開く", null, (s, a) => OpenFolderWindow(path));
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
