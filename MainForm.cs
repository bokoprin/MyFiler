using System.Diagnostics;

namespace MyFiler;

/// <summary>メイン画面：左にフォルダーツリー、右に2つのタブ付きファイル一覧。</summary>
internal sealed class MainForm : Form, IMessageFilter
{
    private readonly Settings settings;
    private readonly Action<bool, bool, bool> persistSettings;
    private bool columnWidthsDirty, zoomDirty;
    private readonly string? startupPath;
    private readonly System.Windows.Forms.Timer appearanceSaveTimer = new() { Interval = 250 };
    private readonly Font zoomBaseFont;
    private Font? zoomFont;
    private Font? menuFont;
    private Icon? windowIcon;
    private ZoomInputRouter? zoomInput;
    private ToolStripMenuItem zoomValue = null!;
    // 文字の拡大・縮小（入力が続く間は画面の作り直しをまとめる）
    private int appliedZoom = -1;                 // 画面に反映済みの倍率（zoomFont の倍率）
    private int? pendingZoom;                     // まだ画面に反映していない倍率
    private long lastZoomApplied;                 // 最後に画面へ反映した時刻（TickCount64）
    private const int ZoomApplyInterval = 90;     // 入力が続く間の反映間隔（ミリ秒）
    private readonly System.Windows.Forms.Timer zoomTimer = new() { Interval = ZoomApplyInterval };
    private readonly System.Windows.Forms.Timer iconSizeTimer = new() { Interval = 250 };
    private bool deferIconSize;                   // 入力中はアイコンの作り直しを後回しにする
    private readonly MenuStrip menuStrip = new();
    private readonly SplitContainer mainSplit = new() { Dock = DockStyle.Fill, FixedPanel = FixedPanel.Panel1 };
    private readonly SplitContainer paneSplit = new() { Dock = DockStyle.Fill };
    private readonly FolderTree tree = new();
    private bool treeBuildPending; // ツリーをまだ作っていない（非表示または初回描画後に遅延）
    private bool group2Restored;   // 第2ペインのタブをまだ復元していない（1画面起動時は開くまで遅延）
    private bool menusBuilt;       // サブメニュー項目をまだ作っていない（初回描画後または開く直前に構築）
    private ToolStripMenuItem fileMenu = null!, viewMenu = null!, optionsMenu = null!, helpMenu = null!;
    private readonly PaneGroup group1 = new() { Dock = DockStyle.Fill };
    private readonly PaneGroup group2 = new() { Dock = DockStyle.Fill };
    private PaneGroup activeGroup;
    private ToolStripMenuItem? miDual, miHorizontal, miHidden, miTree, miExplorerMenu, miOverlays;
    private ToolStripMenuItem miFavorites = null!;

    private static string Home => Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
    private FilePane ActivePane => activeGroup.Current;

    private void ShowHelp()
    {
        var lines = Shortcuts.All.Select(x => $"{Shortcuts.Label(settings, x.Id), -22} {x.Name}{(x.ListOnly ? "（一覧上）" : "")}").Concat(["Ctrl+＋  メニューバーを拡大", "Ctrl+－  メニューバーを縮小"]);
        MessageBox.Show(this, string.Join("\n", lines) +
            "\n\nEnter / ダブルクリック：開く\nフォルダーを中クリック：新しいタブ\nタブを中クリック：閉じる\n\nキーの変更：オプション → ショートカットキーの設定", "キー操作一覧");
    }

    public MainForm(string? startupPath, Action<Settings, bool, bool, bool>? saveSettings = null, Settings? initialSettings = null, Rectangle? startupBounds = null)
    {
        settings = initialSettings ?? Settings.Load();
        this.startupPath = startupPath;
        persistSettings = saveSettings == null
            ? (shortcuts, columns, zoom) => settings.Save(shortcuts, columns, zoom)
            : (shortcuts, columns, zoom) => saveSettings(settings, shortcuts, columns, zoom);
        // コントロールを足すたびの配置計算を、組み立ての最後にまとめる。
        Control[] layout = [this, mainSplit, mainSplit.Panel1, mainSplit.Panel2,
            paneSplit, paneSplit.Panel1, paneSplit.Panel2, group1, group2];
        foreach (var control in layout) control.SuspendLayout();
        zoomBaseFont = Font;
        // 親のFont変更を自動継承せず、遅延反映中も有効な専用フォントを保持する。
        menuFont = (Font)zoomBaseFont.Clone();
        menuStrip.Font = menuFont;
        AutoScaleMode = AutoScaleMode.Dpi;
        Text = "MyFiler";
        Size = LogicalToDeviceUnits(new Size(1200, 750));
        activeGroup = group1;

        appearanceSaveTimer.Tick += (s, e) => FlushAppearance();
        BuildMenu();
        tree.Favorites = () => settings.Favorites;
        tree.ShowHidden = () => settings.ShowHidden;
        tree.OpenHere = (path, focusList) =>
        {
            ActivePane.Navigate(path);
            if (focusList) ActivePane.FocusList();
        };
        tree.OpenInNewTab = (path, select) => activeGroup.AddTab(path, select);
        tree.OpenInNewWindow = OpenFolderWindow;
        tree.OtherPaneOpener = () => OtherPane(ActivePane) is { } other ? other.Navigate : null;
        tree.AddFavorite = AddFavorite;
        tree.RemoveFavorite = RemoveFavorite;
        tree.FilesDropped = ReloadVisiblePanes;

        // 最初のハンドル生成より前に隠す。非表示のツリーや第2ペインの生成を避ける。
        mainSplit.Panel1Collapsed = !settings.ShowTree;
        paneSplit.Panel2Collapsed = !settings.DualPane;
        paneSplit.Orientation = settings.Horizontal ? Orientation.Horizontal : Orientation.Vertical;
        group2.SetVisiblePane(settings.DualPane);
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
            group.FilesDropped = ReloadVisiblePanes;
            group.CurrentPathChanged += (s, e) =>
            {
                group.SetActive(group == activeGroup);
                if (group == activeGroup)
                {
                    UpdateTitle();
                    SyncTree();
                }
            };
        }

        // ウィンドウ位置の復元（画面外になる場合は既定位置）
        if (startupBounds is { } requested && Screen.FromRectangle(requested).WorkingArea.IntersectsWith(requested))
        {
            StartPosition = FormStartPosition.Manual;
            Bounds = requested;
        }
        else if (settings.WindowBounds is { Length: 4 } b)
        {
            var rect = new Rectangle(b[0], b[1], b[2], b[3]);
            if (rect.Width > 200 && rect.Height > 150 && Screen.AllScreens.Any(s => s.WorkingArea.IntersectsWith(rect)))
            {
                StartPosition = FormStartPosition.Manual;
                Bounds = rect;
            }
        }
        if (!startupBounds.HasValue && settings.Maximized) WindowState = FormWindowState.Maximized;
        ApplyContentZoom(settings.ContentZoomPercent);
        zoomTimer.Tick += (s, e) => { if (pendingZoom is int p) ApplyRequestedZoom(p); else zoomTimer.Stop(); };
        iconSizeTimer.Tick += (s, e) => { iconSizeTimer.Stop(); ApplySettledZoom(); };
        for (int i = layout.Length - 1; i >= 0; i--) layout[i].ResumeLayout(false);
        PerformLayout();
        Application.AddMessageFilter(this);
    }

    protected override void OnShown(EventArgs e)
    {
        base.OnShown(e);
        RestoreAppearanceAfterDpi();
        LoadWindowIcon();
        Task.Run(ZipSupport.CleanupTemp);
        // 最初の描画を終えてから、ツリー・サブメニュー・ズーム入力を組み立てる
        BeginInvoke(() =>
        {
            if (IsDisposed) return;
            EnsureMenusBuilt();
            if (settings.ShowTree && treeBuildPending)
            {
                treeBuildPending = false;
                tree.Build();
                SyncTree();
            }
            zoomInput ??= new ZoomInputRouter(this, TryShortcut, () => settings.ContentZoomPercent, RequestZoom, key => Shortcuts.All.Any(x =>
                Shortcuts.KeysFor(settings, x).Contains(key) && (!x.ListOnly || activeGroup.Panes.Any(p => p.ListFocused))))
            { Step = () => settings.ZoomStep };
        });
    }

    private async void LoadWindowIcon()
    {
        try
        {
            var icon = await ShellWorker.Run(() => Icon.ExtractAssociatedIcon(
                Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "explorer.exe"))).ConfigureAwait(false);
            if (!IconCache.PostToUi(() =>
            {
                if (IsDisposed) { icon?.Dispose(); return; }
                windowIcon = icon;
                Icon = icon;
            })) icon?.Dispose();
        }
        catch (Exception ex) { Program.Log(ex); }
    }

    protected override void OnDpiChanged(DpiChangedEventArgs e)
    {
        base.OnDpiChanged(e);
        if (IsHandleCreated) BeginInvoke(() => { if (!IsDisposed) RestoreAppearanceAfterDpi(forceMenu: true); });
    }
    private void RestoreAppearanceAfterDpi(bool forceMenu = false)
    {
        // WinForms の初回DPI補正は Font も拡大する。ポイント単位の保存倍率を補正完了後に戻す。
        ApplyContentZoomCore(settings.ContentZoomPercent, true);
        ApplyMenuZoom(forceMenu);
        foreach (var pane in group1.Panes.Concat(group2.Panes)) pane.SetColumnWidths(settings.ListColumnWidths);
    }

    protected override async void OnLoad(EventArgs e)
    {
        base.OnLoad(e);
        try { mainSplit.SplitterDistance = Math.Clamp(settings.TreeWidth, 50, Math.Max(50, ClientSize.Width - 200)); } catch { }
        mainSplit.Panel1Collapsed = !settings.ShowTree;
        if (miTree != null) miTree.Checked = settings.ShowTree;
        if (miHidden != null) miHidden.Checked = settings.ShowHidden;
        if (miExplorerMenu != null) miExplorerMenu.Checked = settings.ExplorerContextMenu;
        FilePane.UseExplorerMenu = settings.ExplorerContextMenu;
        if (miOverlays != null) miOverlays.Checked = settings.ShowOverlays;
        FilePane.ShowOverlays = settings.ShowOverlays;
        SetHorizontal(settings.Horizontal);
        SetDual(settings.DualPane);
        // ツリーは初回描画後（または表示切り替え時）に組み立て、最初のウィンドウ表示を優先する
        treeBuildPending = true;

        group1.ShortcutLabel = group2.ShortcutLabel = id => Shortcuts.Label(settings, id);
        group1.SetShowHidden(settings.ShowHidden);
        group2.SetShowHidden(settings.ShowHidden);
        // タブの復元（表に出ているタブだけ読み込む）
        // パス指定での起動は、そのフォルダーを最初のタブに表示する。
        // パス指定がない起動では、これまでどおり前回のタブを復元する。
        group1.Restore(startupPath == null ? settings.Tabs1 ?? Legacy(settings.Pane1) : new() { new Settings.PaneState { Path = startupPath } },
            startupPath == null ? settings.TabIndex1 : 0, Home);
        if (settings.DualPane) RestoreGroup2();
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
        bool exists = ComputerFolder.IsPath(path) || Directory.Exists(path) || File.Exists(path) || ZipSupport.TrySplit(path, out _, out _);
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
        if (group2Restored)
        {
            settings.Tabs2 = group2.GetState();
            settings.TabIndex2 = group2.SelectedIndex;
        }
        settings.Pane1 = null;
        settings.Pane2 = null;
        persistSettings(false, false, false);
    }

    private void RestoreGroup2()
    {
        if (group2Restored) return;
        group2Restored = true;
        group2.Restore(settings.Tabs2 ?? (settings.Pane2 == null ? new() : new() { settings.Pane2 }), settings.TabIndex2, Home);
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

    bool IMessageFilter.PreFilterMessage(ref Message message) =>
        message.Msg == 0x0100 && ActiveForm == this && Enabled &&
        TryMenuZoom((Keys)(int)message.WParam | ModifierKeys);

    private bool TryMenuZoom(Keys keyData)
    {
        int direction = Shortcuts.MenuZoomDirection(keyData);
        if (direction == 0) return false;
        int percent = Math.Clamp(settings.MenuZoomPercent + direction * settings.ZoomStep, 50, 300);
        if (percent != settings.MenuZoomPercent)
        {
            settings.MenuZoomPercent = percent;
            ApplyMenuZoom();
            zoomDirty = true;
            appearanceSaveTimer.Stop();
            appearanceSaveTimer.Start();
        }
        return true;
    }

    private void ApplyMenuZoom(bool force = true)
    {
        using var font = new Font(zoomBaseFont.FontFamily, zoomBaseFont.SizeInPoints * settings.MenuZoomPercent / 100f,
            zoomBaseFont.Style, GraphicsUnit.Point);
        SetMenuFont(font, force);
    }

    private bool TryShortcut(Keys keyData)
    {
        if (TryMenuZoom(keyData)) return true;
        var item = Shortcuts.All.FirstOrDefault(x => Shortcuts.KeysFor(settings, x).Contains(keyData));
        if (item == null || (item.ListOnly && !ActivePane.ListFocused)) return false;
        switch (item.Id)
        {
            case "ZoomIn": RequestZoom(settings.ContentZoomPercent + settings.ZoomStep); break;
            case "ZoomOut": RequestZoom(settings.ContentZoomPercent - settings.ZoomStep); break;
            case "ZoomReset": RequestZoom(100); break;
            case "Undo": UndoFileOperation(); break;
            case "NewWindow": OpenNewWindow(); break;
            case "NewTab": activeGroup.DuplicateCurrent(Home); break;
            case "CloseTab": activeGroup.CloseTab(ActivePane); break;
            case "NextTab": activeGroup.SelectNext(1); break;
            case "PreviousTab": activeGroup.SelectNext(-1); break;
            case "ReopenTab": activeGroup.ReopenClosed(); break;
            case "OtherPane":
                if (!settings.DualPane) return false;
                var other = activeGroup == group1 ? group2 : group1;
                SetActiveGroup(other);
                other.Current.FocusList();
                break;
            case "DualPane": SetDual(!settings.DualPane); break;
            case "Horizontal": SetHorizontal(!settings.Horizontal); break;
            case "Tree": ToggleTree(); break;
            case "Hidden": ToggleHidden(); break;
            case "Favorite": AddFavorite(ActivePane.CurrentPath); break;
            case "Help": ShowHelp(); break;
            case "Everything": EverythingSearch.Open(this, settings.EverythingPath, ActivePane); break;
            case "OpenNeovim": ExternalApps.OpenNeovim(this, settings.NeovimPath, ActivePane); break;
            case "OpenTerminal": ExternalApps.OpenTerminal(this, ActivePane); break;
            case "OpenWsl": ExternalApps.OpenWsl(this, ActivePane); break;
            default: return ActivePane.ExecuteShortcut(item.Id);
        }
        return true;
    }

    /// <summary>
    /// 入力（ピンチ・ホイール・キー・メニュー）による拡大・縮小。
    /// 倍率の値（設定・表示の「○%」）はすぐ更新し、重い画面の作り直しは、最初の1回はすぐ、
    /// 入力が続く間は ZoomApplyInterval ごとに1回にまとめる（最後の値は必ず反映する）。
    /// </summary>
    private void RequestZoom(int percent)
    {
        percent = Math.Clamp(percent, 50, 300);
        bool idle = !zoomTimer.Enabled && Environment.TickCount64 - lastZoomApplied >= ZoomApplyInterval;
        if (idle)
        {
            ApplyRequestedZoom(percent);
            return;
        }
        if (percent != settings.ContentZoomPercent)
        {
            settings.ContentZoomPercent = percent;
            zoomDirty = true;
            appearanceSaveTimer.Stop(); appearanceSaveTimer.Start();
        }
        if (zoomValue != null) zoomValue.Text = percent + "%";
        pendingZoom = percent;
        if (!zoomTimer.Enabled) zoomTimer.Start();
    }

    private void ApplyRequestedZoom(int percent)
    {
        // 入力中はアイコンを作り直さず、入力が落ち着いてから1回だけ作り直す
        deferIconSize = true;
        try { ApplyContentZoom(percent); }
        finally { deferIconSize = false; }
        iconSizeTimer.Stop();
        iconSizeTimer.Start();
    }

    private void ApplyContentZoom(int percent) => ApplyContentZoomCore(percent, false);
    private void ApplyContentZoomCore(int percent, bool force)
    {
        // 予約中の反映は不要になる（この呼び出しで最新の値を反映する）
        zoomTimer.Stop();
        pendingZoom = null;
        percent = Math.Clamp(percent, 50, 300);
        if (percent == appliedZoom && zoomFont != null && (!force || ContentFontMatches(this, zoomFont)))
        {
            if (settings.ContentZoomPercent != percent) { settings.ContentZoomPercent = percent; zoomDirty = true; }
            if (zoomValue != null) zoomValue.Text = percent + "%";
            if (force) { UpdateIconSize(layout: false); tree.ItemHeight = TreeItemHeight(); }
            return;
        }
        // 起動直後（100%・初回）はすでに親フォントを継承済みなので、全コントロールの再レイアウトを省く
        if (appliedZoom < 0 && percent == 100 && !force)
        {
            zoomFont = (Font)zoomBaseFont.Clone();
            appliedZoom = 100;
            if (!deferIconSize) UpdateIconSize(layout: false);
            tree.ItemHeight = TreeItemHeight();
            if (zoomValue != null) zoomValue.Text = "100%";
            lastZoomApplied = Environment.TickCount64;
            return;
        }
        bool changed = appliedZoom >= 0 ? appliedZoom != percent || settings.ContentZoomPercent != percent : settings.ContentZoomPercent != percent;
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
        appliedZoom = percent;
        settings.ContentZoomPercent = percent;
        // 文字を変える間はすべての部品の配置計算を止め、最後に1回ずつ行う
        // （部品ごとに文字を変えるたびに親の配置計算が走るのを防ぐ）
        var suspended = new List<Control>();
        SuspendAll(this, suspended);
        try
        {
            Font = zoomFont;
            ApplyChildFonts(this, zoomFont, skip: menuStrip);
            if (!deferIconSize) UpdateIconSize(layout: false);
            tree.ItemHeight = TreeItemHeight();
            if (zoomValue != null) zoomValue.Text = percent + "%";
        }
        finally
        {
            // 子から順に再開して、各部品の配置計算を1回だけにする
            for (int i = suspended.Count - 1; i >= 0; i--) suspended[i].ResumeLayout(true);
            previous?.Dispose();
            // 作り直しが終わった時刻から次の反映までの間隔を数える（作り直し自体に時間がかかっても入力をまとめられるように）
            lastZoomApplied = Environment.TickCount64;
        }
        if (changed)
        {
            zoomDirty = true;
            appearanceSaveTimer.Stop(); appearanceSaveTimer.Start();
        }
    }

    /// <summary>アイコンも文字サイズ・モニターの拡大率に合わせる（文字の高さの1.2倍まで、最大48ピクセル）。</summary>
    private void UpdateIconSize(bool layout = true)
    {
        if (IsDisposed || appliedZoom < 0) return;
        int iconSize = (int)Math.Round(16 * DeviceDpi / 96d * appliedZoom / 100d);
        iconSize = Math.Min(iconSize, Math.Max(IconCache.MinIconSize, (int)(Font.Height * 1.2)));
        if (!IconCache.SetIconSize(iconSize)) return;
        tree.RefreshIcons();
        if (layout) tree.ItemHeight = TreeItemHeight();
    }

    private int TreeItemHeight() =>
        Math.Clamp(Math.Max(Font.Height + LogicalToDeviceUnits(4), IconCache.Images.ImageSize.Height + 2), 1, 255);

    private static void SuspendAll(Control control, List<Control> suspended)
    {
        control.SuspendLayout();
        suspended.Add(control);
        foreach (Control child in control.Controls) SuspendAll(child, suspended);
    }

    private static bool ContentFontMatches(Control control, Font font)
    {
        if (control is MenuStrip) return true;
        if (!control.Font.Equals(font)) return false;
        foreach (Control child in control.Controls)
            if (!ContentFontMatches(child, font)) return false;
        return true;
    }

    private static void ApplyChildFonts(Control parent, Font font, Control? skip = null)
    {
        // PerMonitorV2 は子コントロールにもDPI別フォントを保持するため、親だけの変更では戻らない。
        foreach (Control child in parent.Controls)
        {
            if (child == skip) continue;
            child.Font = font;
            ApplyChildFonts(child, font, skip);
        }
    }

    /// <summary>拡大・縮小の入力が落ち着いたら、後回しにしたアイコンを反映する。</summary>
    private void ApplySettledZoom()
    {
        if (IsDisposed || zoomFont == null) return;
        UpdateIconSize();
    }

    /// <summary>メニューバーの文字サイズを変える。サブメニューの配置計算は最後に1回ずつにまとめる。</summary>
    private void SetMenuFont(Font font, bool force = true)
    {
        // バーのFontが同じでも、DPI変更や開いているサブメニューの行高を再計算する。
        var previous = menuFont;
        var desired = previous != null && previous.Equals(font) ? previous : (Font)font.Clone();
        menuFont = desired;
        var dropDowns = new List<ToolStrip>();
        void Collect(ToolStripItemCollection items)
        {
            foreach (var item in items.OfType<ToolStripDropDownItem>())
            {
                if (!item.HasDropDownItems) continue;
                dropDowns.Add(item.DropDown);
                Collect(item.DropDownItems);
            }
        }
        Collect(menuStrip.Items);
        if (!force && ReferenceEquals(previous, desired) && menuStrip.Font.Equals(desired) &&
            dropDowns.All(d => d.Font.Equals(desired)))
        {
            return;
        }
        menuStrip.SuspendLayout();
        foreach (var d in dropDowns) d.SuspendLayout();
        try
        {
            menuStrip.Font = desired;
            foreach (var d in dropDowns) d.Font = desired;
        }
        finally
        {
            for (int i = dropDowns.Count - 1; i >= 0; i--)
            {
                dropDowns[i].ResumeLayout(true);
                dropDowns[i].PerformLayout();
                dropDowns[i].Invalidate(true);
            }
            menuStrip.ResumeLayout(true);
            menuStrip.Invalidate(true);
            if (!ReferenceEquals(previous, desired)) previous?.Dispose();
        }
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing) { Application.RemoveMessageFilter(this); appearanceSaveTimer.Dispose(); zoomInput?.Dispose(); zoomTimer.Dispose(); iconSizeTimer.Dispose(); }
        base.Dispose(disposing);
        if (disposing) { zoomFont?.Dispose(); zoomFont = null; menuFont?.Dispose(); menuFont = null; windowIcon?.Dispose(); windowIcon = null; }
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
        settings.NeovimPath = dialog.NeovimPath;
        persistSettings(true, false, false);
        UpdateShortcutLabels();
        foreach (var pane in group1.Panes.Concat(group2.Panes)) pane.UpdateShortcutHints();
    }

    private static readonly Dictionary<string, string> ShortcutMenuNames = new()
    {
        ["新しいウィンドウで開く"] = "NewWindow", ["新しいタブ"] = "NewTab",
        ["タブを閉じる"] = "CloseTab", ["閉じたタブを開く"] = "ReopenTab",
        ["2画面表示"] = "DualPane", ["上下に並べる"] = "Horizontal",
        ["フォルダーツリー"] = "Tree", ["隠しファイルを表示"] = "Hidden",
        ["現在のフォルダーを追加"] = "Favorite", ["キー操作一覧"] = "Help",
        ["Everythingで現在のフォルダーを検索"] = "Everything",
        ["Neovimで現在のフォルダーを開く"] = "OpenNeovim",
        ["ターミナルで現在のフォルダーを開く"] = "OpenTerminal",
        ["WSLで現在のフォルダーを開く"] = "OpenWsl",
    };

    private void UpdateShortcutLabels()
    {
        EnsureMenusBuilt();
        void Update(ToolStripItemCollection items)
        {
            foreach (var item in items.OfType<ToolStripMenuItem>())
            {
                item.ShortcutKeys = Keys.None;
                var label = (item.Text ?? "").Split('(')[0];
                if (item.Tag is string zoomId && zoomId.StartsWith("Zoom")) item.ShortcutKeyDisplayString = Shortcuts.Label(settings, zoomId);
                else if (ShortcutMenuNames.TryGetValue(label, out var id)) item.ShortcutKeyDisplayString = Shortcuts.Label(settings, id);
                if (item.HasDropDownItems) Update(item.DropDownItems);
            }
        }
        Update(menuStrip.Items);
    }

    // ================= ペイン =================

    private FilePane? OtherPane(FilePane p)
    {
        if (!settings.DualPane) return null;
        return group1.Contains(p) ? group2.Current : group1.Current;
    }

    private void SetActiveGroup(PaneGroup g)
    {
        bool changed = activeGroup != g;
        activeGroup = g;
        group1.SetActive(g == group1);
        group2.SetActive(g == group2);
        UpdateTitle();
        if (changed) SyncTree();
    }

    private void UpdateTitle()
    {
        var path = ActivePane.DisplayPath;
        Text = string.IsNullOrEmpty(path) ? "MyFiler" : $"{ComputerFolder.DisplayPath(path)} - MyFiler";
    }

    private void SetDual(bool dual)
    {
        if (miDual != null) miDual.Checked = dual;
        settings.DualPane = dual;
        paneSplit.Panel2Collapsed = !dual;
        if (dual && !group2Restored && IsHandleCreated) RestoreGroup2();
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
        if (miHorizontal != null) miHorizontal.Checked = horizontal;
        settings.Horizontal = horizontal;
        paneSplit.Orientation = horizontal ? Orientation.Horizontal : Orientation.Vertical;
        ApplyPaneRatio();
    }

    private void ToggleTree()
    {
        settings.ShowTree = !settings.ShowTree;
        if (miTree != null) miTree.Checked = settings.ShowTree;
        mainSplit.Panel1Collapsed = !settings.ShowTree;
        if (settings.ShowTree && treeBuildPending) { treeBuildPending = false; tree.Build(); }
        SyncTree();
    }

    private void ToggleHidden()
    {
        settings.ShowHidden = !settings.ShowHidden;
        if (miHidden != null) miHidden.Checked = settings.ShowHidden;
        group1.SetShowHidden(settings.ShowHidden);
        group2.SetShowHidden(settings.ShowHidden);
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
        var work = Screen.FromControl(this).WorkingArea;
        var source = WindowState == FormWindowState.Normal ? Bounds : RestoreBounds;
        var offset = LogicalToDeviceUnits(new Size(28, 40));
        int width = Math.Min(source.Width, Math.Max(1, work.Width - offset.Width));
        int height = Math.Min(source.Height, Math.Max(1, work.Height - offset.Height));
        int x = OffsetWindowCoordinate(source.Left, work.Left, work.Right - width, offset.Width);
        int y = OffsetWindowCoordinate(source.Top, work.Top, work.Bottom - height, offset.Height);
        Program.OpenNewWindow(path, new Rectangle(x, y, width, height));
    }
    private static int OffsetWindowCoordinate(int position, int minimum, int maximum, int offset) =>
        Math.Clamp(position + offset <= maximum ? position + offset : position - offset, minimum, maximum);

    private void OpenNewWindow() => OpenFolderWindow(ActivePane.DisplayPath == "" ? Home : ActivePane.DisplayPath);

    private void BuildMenu()
    {
        menuStrip.SuspendLayout();
        fileMenu = new ToolStripMenuItem("ファイル(&F)");
        viewMenu = new ToolStripMenuItem("表示(&V)");
        miFavorites = new ToolStripMenuItem("お気に入り(&A)");
        optionsMenu = new ToolStripMenuItem("オプション(&O)");
        helpMenu = new ToolStripMenuItem("ヘルプ(&H)");
        fileMenu.DropDownOpening += (s, e) => EnsureMenusBuilt();
        viewMenu.DropDownOpening += (s, e) => EnsureMenusBuilt();
        miFavorites.DropDownOpening += (s, e) => { EnsureMenusBuilt(); RebuildFavoritesMenu(); };
        optionsMenu.DropDownOpening += (s, e) => EnsureMenusBuilt();
        helpMenu.DropDownOpening += (s, e) => EnsureMenusBuilt();
        // 開く矢印・DropDownOpening を発火させるための軽量プレースホルダー
        foreach (var top in new[] { fileMenu, viewMenu, miFavorites, optionsMenu, helpMenu })
            top.DropDownItems.Add(new ToolStripMenuItem(""));
        menuStrip.Items.AddRange(new ToolStripItem[] { fileMenu, viewMenu, miFavorites, optionsMenu, helpMenu });
        menuStrip.ResumeLayout(true);
    }

    private void EnsureMenusBuilt()
    {
        if (menusBuilt) return;
        menusBuilt = true;
        var dropDowns = new List<ToolStripDropDown>();
        void Prepare(ToolStripMenuItem item)
        {
            item.DropDown.SuspendLayout();
            item.DropDownItems.Clear();
            dropDowns.Add(item.DropDown);
        }
        ToolStripMenuItem SubMenu(string text)
        {
            var item = new ToolStripMenuItem(text);
            item.DropDown.SuspendLayout();
            dropDowns.Add(item.DropDown);
            return item;
        }

        Prepare(fileMenu);
        var undo = new ToolStripMenuItem("元に戻す(&U)", null, (s, e) => UndoFileOperation());
        fileMenu.DropDownOpening += (s, e) => { undo.Text = UndoHistory.Description; undo.Enabled = UndoHistory.CanUndo; undo.ShortcutKeyDisplayString = Shortcuts.Label(settings, "Undo"); };
        fileMenu.DropDownItems.Add(undo);
        fileMenu.DropDownItems.Add(new ToolStripSeparator());
        fileMenu.DropDownItems.Add(new ToolStripMenuItem("新しいウィンドウで開く(&N)", null, (s, e) => OpenNewWindow())
            { ShortcutKeyDisplayString = "Ctrl+N" });
        fileMenu.DropDownItems.Add(new ToolStripMenuItem("新しいタブ(&T)", null, (s, e) => activeGroup.DuplicateCurrent(Home))
            { ShortcutKeyDisplayString = "Ctrl+T" });
        fileMenu.DropDownItems.Add(new ToolStripMenuItem("タブを閉じる(&W)", null, (s, e) => activeGroup.CloseTab(ActivePane))
            { ShortcutKeyDisplayString = "Ctrl+W" });
        fileMenu.DropDownItems.Add(new ToolStripMenuItem("閉じたタブを開く(&R)", null, (s, e) => activeGroup.ReopenClosed())
            { ShortcutKeyDisplayString = "Ctrl+Shift+T" });
        fileMenu.DropDownItems.Add(new ToolStripMenuItem("Everythingで現在のフォルダーを検索", null,
            (s, e) => EverythingSearch.Open(this, settings.EverythingPath, ActivePane)));
        fileMenu.DropDownItems.Add(new ToolStripMenuItem("Neovimで現在のフォルダーを開く", null,
            (s, e) => ExternalApps.OpenNeovim(this, settings.NeovimPath, ActivePane)));
        fileMenu.DropDownItems.Add(new ToolStripMenuItem("ターミナルで現在のフォルダーを開く", null,
            (s, e) => ExternalApps.OpenTerminal(this, ActivePane)));
        fileMenu.DropDownItems.Add(new ToolStripMenuItem("WSLで現在のフォルダーを開く", null,
            (s, e) => ExternalApps.OpenWsl(this, ActivePane)));
        fileMenu.DropDownItems.Add(new ToolStripSeparator());
        fileMenu.DropDownItems.Add(new ToolStripMenuItem("設定フォルダーを開く(&S)", null,
            (s, e) => { Directory.CreateDirectory(Settings.Dir); ActivePane.Navigate(Settings.Dir); }));
        fileMenu.DropDownItems.Add(new ToolStripSeparator());
        fileMenu.DropDownItems.Add(new ToolStripMenuItem("終了(&X)", null, (s, e) => Close()));

        Prepare(viewMenu);
        miDual = new ToolStripMenuItem("2画面表示(&D)", null, (s, e) => SetDual(!settings.DualPane))
            { ShortcutKeyDisplayString = "", Checked = settings.DualPane };
        miHorizontal = new ToolStripMenuItem("上下に並べる(&O)", null, (s, e) => SetHorizontal(!settings.Horizontal))
            { Checked = settings.Horizontal };
        miTree = new ToolStripMenuItem("フォルダーツリー(&T)", null, (s, e) => ToggleTree())
            { Checked = settings.ShowTree };
        miHidden = new ToolStripMenuItem("隠しファイルを表示(&H)", null, (s, e) => ToggleHidden())
            { Checked = settings.ShowHidden };
        miExplorerMenu = new ToolStripMenuItem("エクスプローラーと同じ右クリックメニュー(&M)", null, (s, e) =>
        {
            settings.ExplorerContextMenu = !settings.ExplorerContextMenu;
            miExplorerMenu!.Checked = settings.ExplorerContextMenu;
            FilePane.UseExplorerMenu = settings.ExplorerContextMenu;
        }) { Checked = settings.ExplorerContextMenu };
        miOverlays = new ToolStripMenuItem("Git・SVN の状態マーク(&G)", null, (s, e) =>
        {
            settings.ShowOverlays = !settings.ShowOverlays;
            miOverlays!.Checked = settings.ShowOverlays;
            FilePane.ShowOverlays = settings.ShowOverlays;
            foreach (var pane in group1.Panes.Concat(group2.Panes)) pane.OnOverlaySettingChanged();
        }) { Checked = settings.ShowOverlays };
        viewMenu.DropDownItems.AddRange(new ToolStripItem[]
        {
            miDual, miHorizontal, miTree, new ToolStripSeparator(), miHidden, miOverlays, new ToolStripSeparator(), miExplorerMenu,
        });

        var fontMenu = SubMenu("文字サイズ");
        zoomValue = new ToolStripMenuItem(settings.ContentZoomPercent + "%") { Enabled = false };
        fontMenu.DropDownItems.Add(zoomValue);
        foreach (var id in new[] { "ZoomIn", "ZoomOut", "ZoomReset" })
        {
            string command = id;
            var definition = Shortcuts.All.Single(x => x.Id == id);
            fontMenu.DropDownItems.Add(new ToolStripMenuItem(definition.Name, null, (s, e) =>
            {
                RequestZoom(command == "ZoomReset" ? 100 : settings.ContentZoomPercent + (command == "ZoomIn" ? settings.ZoomStep : -settings.ZoomStep));
            }) { Tag = id });
        }
        // 見たい大きさへ一度で移る
        fontMenu.DropDownItems.Add(new ToolStripSeparator());
        foreach (var size in new[] { 100, 125, 150, 200, 250, 300 })
        {
            int percent = size;
            var item = new ToolStripMenuItem(percent + "%", null, (s, e) => RequestZoom(percent));
            fontMenu.DropDownItems.Add(item);
        }
        // 拡大・縮小1回あたりの幅（キー・メニュー・タッチパッドの互換ピンチ）
        fontMenu.DropDownItems.Add(new ToolStripSeparator());
        var stepMenu = SubMenu("拡大・縮小の幅");
        foreach (var step in Settings.ZoomSteps)
        {
            int value = step;
            stepMenu.DropDownItems.Add(new ToolStripMenuItem(value + "%", null, (s, e) =>
            {
                settings.ZoomStep = value;
                persistSettings(false, false, false);
            }) { Tag = value });
        }
        stepMenu.DropDownOpening += (s, e) =>
        {
            foreach (var item in stepMenu.DropDownItems.OfType<ToolStripMenuItem>()) item.Checked = item.Tag is int v && v == settings.ZoomStep;
        };
        fontMenu.DropDownItems.Add(stepMenu);
        fontMenu.DropDownOpening += (s, e) =>
        {
            foreach (var item in fontMenu.DropDownItems.OfType<ToolStripMenuItem>())
                if (item != zoomValue && item.Tag == null && item.Text?.EndsWith('%') == true)
                    item.Checked = item.Text == settings.ContentZoomPercent + "%";
        };
        viewMenu.DropDownItems.Add(fontMenu);

        Prepare(helpMenu);
        helpMenu.DropDownItems.Add(new ToolStripMenuItem("キー操作一覧(&K)", null,
            (s, e) => ShowHelp()));

        Prepare(optionsMenu);
        optionsMenu.DropDownItems.Add(new ToolStripMenuItem("ショートカットキーの設定(&K)", null, (s, e) => ConfigureShortcuts()));

        UpdateShortcutLabels();
        foreach (var dropDown in dropDowns)
        {
            if (menuFont != null) dropDown.Font = menuFont;
            dropDown.ResumeLayout(false);
        }
    }

    private void RebuildFavoritesMenu()
    {
        miFavorites.DropDownItems.Clear();
        miFavorites.DropDownItems.Add(new ToolStripMenuItem("現在のフォルダーを追加(&A)", null,
            (s, e) => AddFavorite(ActivePane.CurrentPath))
        {
            ShortcutKeyDisplayString = Shortcuts.Label(settings, "Favorite"),
        });
        if (settings.Favorites.Count > 0) miFavorites.DropDownItems.Add(new ToolStripSeparator());
        foreach (var fav in settings.Favorites)
        {
            var path = fav;
            miFavorites.DropDownItems.Add(new ToolStripMenuItem(path, null, (s, e) => ActivePane.Navigate(path)));
        }
    }

    private void AddFavorite(string path)
    {
        if (string.IsNullOrEmpty(path) || ComputerFolder.IsPath(path)) return;
        if (settings.Favorites.Any(f => FileOps.PathEquals(f, path))) return;
        settings.Favorites.Add(path);
        persistSettings(false, false, false);
        tree.RebuildFavorites();
    }

    private void RemoveFavorite(string path)
    {
        settings.Favorites.RemoveAll(f => FileOps.PathEquals(f, path));
        persistSettings(false, false, false);
        tree.RebuildFavorites();
    }

    // ================= フォルダーツリー（本体は FolderTree.cs） =================

    /// <summary>操作中のペインのフォルダーにツリーを追従させる（ツリーを表示しているときだけ）。</summary>
    private void SyncTree()
    {
        if (mainSplit.Panel1Collapsed || !IsHandleCreated) return;
        tree.SyncTo(ActivePane.DisplayPath);
    }

    /// <summary>ツリーやタブへのドロップでファイルが増減したとき、表示中の一覧を読み直す。</summary>
    private void ReloadVisiblePanes()
    {
        foreach (var pane in group1.Panes.Concat(group2.Panes)) pane.Reload();
    }
}
