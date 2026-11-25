namespace MyFiler;

/// <summary>
/// タブは状態だけ保持し、表示用 FilePane はペインごとに1つだけ生成する。
///
/// タブ（TabControl）は見出しとしてだけ使い、FilePane は見出しの下の固定の置き場所（host）に置いたままにする。
/// タブページへ載せ替えると、そのたびに Windows が DPI の違う場所へ移ったと判断して
/// 文字サイズと列幅を作り直す（拡大率の高いモニターで重い）ため。
/// </summary>
internal sealed class PaneGroup : UserControl
{
    public event EventHandler? GroupActivated;
    public event EventHandler? CurrentPathChanged;
    /// <summary>タブ見出しへのドロップでコピー・移動が終わったあと（一覧の再読み込み用）。</summary>
    public Action? FilesDropped;
    public Action<FilePane>? ConfigurePane;
    public Func<string, string>? ShortcutLabel;
    private readonly HeaderTabControl tabs = new() { Dock = DockStyle.Top, ShowToolTips = true };
    private readonly Panel host = new() { Dock = DockStyle.Fill };
    private ContextMenuStrip? tabMenu;
    private readonly List<string> closedPaths = new();
    private FilePane? pane;
    private TabPage? displayed;
    private TabPage? dragPage;
    private Point dragStart;
    private readonly string dragToken = Guid.NewGuid().ToString("N");
    private TabPage? draggedPage;
    private bool showHidden, isActive, enabled = true, restoring;
    public int TabCount => tabs.TabCount;
    public int SelectedIndex => Math.Max(0, tabs.SelectedIndex);
    public IEnumerable<FilePane> Panes => pane == null ? [] : [pane];
    public FilePane Current { get { if (pane == null || displayed != tabs.SelectedTab || pane.IsPaused) ActivateSelected(); return pane!; } }

    public PaneGroup()
    {
        // Dock は後に追加したものが外側になる（見出しを上に、一覧をその下全体に）
        Controls.Add(host);
        Controls.Add(tabs);
        tabs.SelectedIndexChanged += (s, e) => { if (!restoring) ActivateSelected(); };
        tabs.MouseUp += OnTabsMouseUp;
        tabs.AllowDrop = true;
        tabs.MouseDown += (s, e) =>
        {
            dragPage = e.Button == MouseButtons.Left ? TabAt(e.Location) : null;
            dragStart = e.Location;
        };
        tabs.MouseMove += (s, e) =>
        {
            if (e.Button != MouseButtons.Left || dragPage == null) return;
            var threshold = new Rectangle(dragStart.X - SystemInformation.DragSize.Width / 2,
                dragStart.Y - SystemInformation.DragSize.Height / 2, SystemInformation.DragSize.Width, SystemInformation.DragSize.Height);
            if (threshold.Contains(e.Location)) return;
            var page = dragPage; dragPage = null;
            draggedPage = page;
            try { tabs.DoDragDrop(new DataObject("MyFiler.Tab", dragToken), DragDropEffects.Move); }
            finally { draggedPage = null; }
        };
        tabs.DragEnter += (s, e) => { dropPageCache = null; OnTabDragOver(s, e); };
        tabs.DragLeave += (s, e) => dropPageCache = null;
        tabs.DragOver += OnTabDragOver;
        tabs.DragDrop += OnTabDragDrop;
    }
    private TabPage? TabAt(Point point) => tabs.TabPages.Cast<TabPage>()
        .FirstOrDefault(page => tabs.GetTabRect(tabs.TabPages.IndexOf(page)).Contains(point));
    private bool IsTabDrag(IDataObject? data) => draggedPage != null &&
        data?.GetData("MyFiler.Tab") is string token && token == dragToken;
    private void OnTabDragOver(object? sender, DragEventArgs e)
    {
        if (!IsTabDrag(e.Data))
        {
            // ファイルのドロップ：そのタブのフォルダーへコピー・移動（規則は一覧と同じ）
            var dir = FileDropFolder(TabAt(tabs.PointToClient(new Point(e.X, e.Y))));
            e.Effect = dir != null && DropRules.Files(e.Data) is { } sources ? DropRules.Decide(e, sources, dir) : DragDropEffects.None;
            return;
        }
        e.Effect = TabAt(tabs.PointToClient(new Point(e.X, e.Y))) != null ? DragDropEffects.Move : DragDropEffects.None;
    }

    // ドラッグ中は同じタブを何度も調べるので、直前の結果を使い回す（ZIP かどうかの判定でディスクを読むため）
    private TabPage? dropPageCache;
    private string? dropFolderCache;

    /// <summary>タブ page へファイルを落としたときのコピー先（ZIP の中・未設定なら null）。</summary>
    private string? FileDropFolder(TabPage? page)
    {
        if (page == null) return null;
        if (page == dropPageCache) return dropFolderCache;
        string? dir;
        if (page == displayed && pane != null) dir = pane.WritableFolder;
        else
        {
            var state = State(page);
            dir = state.Zip != null || state.Path == "" || ComputerFolder.IsPath(state.Path) || ZipSupport.TrySplit(state.Path, out _, out _) ? null : state.Path;
        }
        dropPageCache = page;
        dropFolderCache = dir;
        return dir;
    }

    private void OnTabDragDrop(object? sender, DragEventArgs e)
    {
        if (!IsTabDrag(e.Data))
        {
            var page = TabAt(tabs.PointToClient(new Point(e.X, e.Y)));
            var dir = FileDropFolder(page);
            dropPageCache = null;
            if (dir == null || DropRules.Files(e.Data) is not { } sources) return;
            DropRules.ExecuteLater(this, DropRules.Decide(e, sources, dir), sources, dir, () => FilesDropped?.Invoke());
            return;
        }
        var point = tabs.PointToClient(new Point(e.X, e.Y));
        var target = TabAt(point);
        if (target == null) return;
        int from = tabs.TabPages.IndexOf(draggedPage!), insertion = tabs.TabPages.IndexOf(target);
        var rect = tabs.GetTabRect(insertion);
        if (point.X > rect.Left + rect.Width / 2) insertion++;
        if (insertion > from) insertion--;
        MoveTab(from, insertion);
    }
    internal void MoveTab(int from, int to)
    {
        if (from == to || from < 0 || to < 0 || from >= tabs.TabCount || to >= tabs.TabCount) return;
        var selected = tabs.SelectedTab;
        var page = tabs.TabPages[from];
        restoring = true;
        try
        {
            tabs.TabPages.Remove(page);
            tabs.TabPages.Insert(to, page);
            tabs.SelectedTab = selected;
        }
        finally { restoring = false; }
    }

    protected override void OnEnter(EventArgs e) { base.OnEnter(e); GroupActivated?.Invoke(this, EventArgs.Empty); }
    private static FilePane.Session State(TabPage page) => (FilePane.Session)page.Tag!;
    public void AddTab(string? path, bool select, int sortColumn = 0, bool sortAscending = true)
    {
        var page = new TabPage { UseVisualStyleBackColor = true, Tag = new FilePane.Session
            { Path = path ?? "", Column = sortColumn, Ascending = sortAscending } };
        UpdateText(page);
        if (tabs.IsHandleCreated && tabs.TabCount > 0) tabs.TabPages.Insert(tabs.SelectedIndex + 1, page);
        else tabs.TabPages.Add(page);
        if (select) tabs.SelectedTab = page;
        if (!restoring) ActivateSelected();
        if (select && !restoring && enabled) pane?.FocusList();
    }
    public void DuplicateCurrent(string fallback)
    {
        var current = Current;
        AddTab(current.DisplayPath == "" ? fallback : current.DisplayPath, true, current.SortColumn, current.SortAscending);
        Current.FocusList();
    }
    public void CloseTab(FilePane unused) { if (tabs.SelectedTab is { } page) Close(page); }
    private void Close(TabPage page)
    {
        if (tabs.TabCount <= 1) return;
        SaveDisplayed();
        var path = State(page).Path;
        if (path != "") { closedPaths.Add(path); if (closedPaths.Count > 20) closedPaths.RemoveAt(0); }
        if (displayed == page) displayed = null;
        tabs.TabPages.Remove(page);
        page.Dispose();
        ActivateSelected();
        pane?.FocusList();
    }
    private void CloseOthers(TabPage keep)
    { foreach (var page in tabs.TabPages.Cast<TabPage>().Where(x => x != keep).ToArray()) Close(page); }
    public void ReopenClosed()
    {
        if (closedPaths.Count == 0) return;
        var path = closedPaths[^1]; closedPaths.RemoveAt(closedPaths.Count - 1);
        AddTab(path, true); Current.FocusList();
    }
    public void SelectNext(int direction)
    {
        if (tabs.TabCount <= 1) return;
        tabs.SelectedIndex = (tabs.SelectedIndex + direction + tabs.TabCount) % tabs.TabCount;
        Current.FocusList();
    }
    private void SaveDisplayed()
    {
        if (pane == null || displayed == null) return;
        displayed.Tag = pane.CaptureSession(); UpdateText(displayed);
    }
    public void SetVisiblePane(bool visible)
    {
        if (enabled == visible) return;
        enabled = visible;
        if (visible) ActivateSelected();
        else if (pane != null) { SaveDisplayed(); pane.Parent = null; pane.Dispose(); pane = null; displayed = null; }
    }
    public void ActivateSelected()
    {
        if (!enabled || restoring || tabs.SelectedTab == null) return;
        if (pane == null)
        {
            pane = new FilePane { Dock = DockStyle.Fill };
            host.Controls.Add(pane); // 以後、タブを切り替えても載せ替えない
            pane.SetShowHidden(showHidden);
            pane.OpenInNewTab = p => AddTab(p, false, pane.SortColumn, pane.SortAscending);
            ConfigurePane?.Invoke(pane);
            pane.PaneActivated += (s, e) => GroupActivated?.Invoke(this, EventArgs.Empty);
            pane.PathChanged += (s, e) => { if (displayed != null) { UpdateText(displayed, pane.DisplayPath); CurrentPathChanged?.Invoke(this, EventArgs.Empty); } };
        }
        if (displayed != tabs.SelectedTab)
        {
            SaveDisplayed();
            displayed = tabs.SelectedTab;
            pane.RestoreSession(State(displayed));
            State(displayed).DropData();
            // 裏タブの一覧キャッシュはペイン全体で8MiBまで。容量を超えた分は表示時に再読込。
            long budget = 8 * 1024 * 1024;
            foreach (var page in tabs.TabPages.Cast<TabPage>().Where(p => p != displayed).OrderByDescending(p => State(p).LastUse))
            {
                var state = State(page);
                if (state.EstimatedBytes <= budget) budget -= state.EstimatedBytes;
                else state.DropData();
            }
        }
        else if (pane.IsPaused) pane.RestoreSession(State(displayed));
        pane.SetActive(isActive);
        CurrentPathChanged?.Invoke(this, EventArgs.Empty);
    }
    public void SetActive(bool active) { isActive = active; pane?.SetActive(active); }
    public void SetShowHidden(bool value)
    {
        if (showHidden == value) return;
        showHidden = value;
        foreach (TabPage page in tabs.TabPages) State(page).DropData();
        pane?.SetShowHidden(value);
    }
    private static void UpdateText(TabPage page, string? path = null)
    {
        path ??= State(page).Path;
        var name = System.IO.Path.GetFileName(ComputerFolder.DisplayPath(path).TrimEnd('\\'));
        if (name == "") name = path;
        page.Text = name == "" ? "(新しいタブ)" : name.Length > 24 ? name[..23] + "…" : name;
        page.ToolTipText = ComputerFolder.DisplayPath(path);
    }
    private void OnTabsMouseUp(object? sender, MouseEventArgs e)
    {
        var page = tabs.TabPages.Cast<TabPage>().FirstOrDefault(p => tabs.GetTabRect(tabs.TabPages.IndexOf(p)).Contains(e.Location));
        if (page == null) return;
        if (e.Button == MouseButtons.Left) pane?.FocusList();
        else if (e.Button == MouseButtons.Middle) Close(page);
        else if (e.Button == MouseButtons.Right)
        {
            SaveDisplayed();
            tabMenu ??= new ContextMenuStrip();
            foreach (ToolStripItem item in tabMenu.Items.Cast<ToolStripItem>().ToArray()) item.Dispose();
            tabMenu.Items.Clear();
            tabMenu.Items.Add(new ToolStripMenuItem("タブを閉じる", null, (s, a) => Close(page)) { ShortcutKeyDisplayString = ShortcutLabel?.Invoke("CloseTab"), Enabled = tabs.TabCount > 1 });
            tabMenu.Items.Add("他のタブを閉じる", null, (s, a) => CloseOthers(page));
            tabMenu.Items.Add("タブを複製", null, (s, a) => { var state = State(page); AddTab(state.Path, true, state.Column, state.Ascending); });
            tabMenu.Items.Add(new ToolStripMenuItem("閉じたタブを開く", null, (s, a) => ReopenClosed()) { Enabled = closedPaths.Count > 0 });
            tabMenu.Show(tabs, e.Location);
        }
    }
    public List<Settings.PaneState> GetState()
    {
        SaveDisplayed();
        return tabs.TabPages.Cast<TabPage>().Select(p => new Settings.PaneState { Path = State(p).Path, SortColumn = State(p).Column, SortAscending = State(p).Ascending }).ToList();
    }
    public void Restore(IEnumerable<Settings.PaneState> states, int selectedIndex, string home)
    {
        restoring = true;
        foreach (var state in states) AddTab(string.IsNullOrEmpty(state.Path) ? home : state.Path, false, state.SortColumn, state.SortAscending);
        if (tabs.TabCount == 0) AddTab(home, false);
        tabs.SelectedIndex = Math.Clamp(selectedIndex, 0, tabs.TabCount - 1);
        restoring = false;
        ActivateSelected();
    }
    protected override void Dispose(bool disposing)
    {
        if (disposing) { tabMenu?.Dispose(); pane?.Dispose(); }
        base.Dispose(disposing);
    }
}

/// <summary>見出し部分だけを表示する TabControl（高さを見出しの高さに合わせる）。</summary>
internal sealed class HeaderTabControl : TabControl
{
    protected override void OnHandleCreated(EventArgs e) { base.OnHandleCreated(e); FitHeight(); }
    protected override void OnFontChanged(EventArgs e) { base.OnFontChanged(e); FitHeight(); }
    protected override void OnDpiChangedAfterParent(EventArgs e) { base.OnDpiChangedAfterParent(e); FitHeight(); }
    protected override void OnControlAdded(ControlEventArgs e) { base.OnControlAdded(e); if (TabCount == 1) FitHeight(); }

    private void FitHeight()
    {
        if (!IsHandleCreated) return;
        // DisplayRectangle.Top = 見出しの下端（ページ領域の開始位置）
        int height = Math.Max(1, DisplayRectangle.Top);
        if (Height != height) Height = height;
    }
}
