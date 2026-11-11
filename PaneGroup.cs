namespace MyFiler;

/// <summary>
/// タブの集まり（左右それぞれに1つ）。各タブが1つの FilePane。
///
/// 軽さのための工夫:
///  - 起動時に復元したタブは、選択されるまでフォルダーを読み込まない。
///  - 裏にあるタブはフォルダー監視による再読み込みを止め、表に出たときに必要なら1回だけ読み直す。
/// </summary>
internal sealed class PaneGroup : UserControl
{
    public event EventHandler? GroupActivated;
    public event EventHandler? CurrentPathChanged;
    /// <summary>新しいタブ（FilePane）を作ったときの追加設定。MainForm が設定する。</summary>
    public Action<FilePane>? ConfigurePane;

    private readonly TabControl tabs = new() { Dock = DockStyle.Fill, ShowToolTips = true };
    private readonly ContextMenuStrip tabMenu = new();
    private readonly List<string> closedPaths = new();
    private bool showHidden;
    private bool isActive;

    public PaneGroup()
    {
        Controls.Add(tabs);
        tabs.SelectedIndexChanged += (s, e) =>
        {
            ActivateSelected();
            if (tabs.Focused) BeginInvoke(() => Current.FocusList());
            CurrentPathChanged?.Invoke(this, EventArgs.Empty);
        };
        tabs.MouseUp += OnTabsMouseUp;
    }

    public FilePane Current => PaneOf(tabs.SelectedTab ?? tabs.TabPages[0]);
    public int SelectedIndex => Math.Max(0, tabs.SelectedIndex);
    public IEnumerable<FilePane> Panes => tabs.TabPages.Cast<TabPage>().Select(PaneOf);

    private static FilePane PaneOf(TabPage page) => (FilePane)page.Controls[0];

    protected override void OnEnter(EventArgs e)
    {
        base.OnEnter(e);
        GroupActivated?.Invoke(this, EventArgs.Empty);
    }

    // ================= タブ操作 =================

    /// <summary>タブを追加する。select = false のタブは選択されるまで読み込まない。</summary>
    public FilePane AddTab(string? path, bool select, int sortColumn = 0, bool sortAscending = true)
    {
        var pane = new FilePane { Dock = DockStyle.Fill };
        pane.SetSort(sortColumn, sortAscending);
        pane.SetShowHidden(showHidden);
        pane.SetSuspended(true);
        if (path != null) pane.SetPendingPath(path);
        pane.OpenInNewTab = p => AddTab(p, select: false, pane.SortColumn, pane.SortAscending);
        ConfigurePane?.Invoke(pane);

        var page = new TabPage { UseVisualStyleBackColor = true };
        page.Controls.Add(pane);
        pane.PaneActivated += (s, e) => GroupActivated?.Invoke(this, EventArgs.Empty);
        pane.PathChanged += (s, e) =>
        {
            UpdateTabText(page);
            if (tabs.SelectedTab == page) CurrentPathChanged?.Invoke(this, EventArgs.Empty);
        };
        UpdateTabText(page);

        // 現在のタブの右隣に追加（ハンドル作成前の Insert は不安定なので末尾に追加）
        if (tabs.IsHandleCreated && tabs.TabCount > 0) tabs.TabPages.Insert(tabs.SelectedIndex + 1, page);
        else tabs.TabPages.Add(page);

        if (select)
        {
            tabs.SelectedTab = page;
            ActivateSelected();
        }
        return pane;
    }

    public void DuplicateCurrent(string fallback)
    {
        var cur = Current;
        var path = cur.DisplayPath == "" ? fallback : cur.DisplayPath;
        AddTab(path, select: true, cur.SortColumn, cur.SortAscending);
        Current.FocusList();
    }

    public void CloseTab(FilePane pane)
    {
        if (tabs.TabCount <= 1 || pane.Parent is not TabPage page) return;
        int i = tabs.TabPages.IndexOf(page);
        if (pane.DisplayPath != "")
        {
            closedPaths.Add(pane.DisplayPath);
            if (closedPaths.Count > 20) closedPaths.RemoveAt(0);
        }
        if (tabs.SelectedTab == page) tabs.SelectedIndex = i > 0 ? i - 1 : 1;
        tabs.TabPages.Remove(page);
        page.Dispose();
        ActivateSelected();
        Current.FocusList();
    }

    public void CloseOthers(FilePane keep)
    {
        foreach (var pane in Panes.Where(p => p != keep).ToList()) CloseTab(pane);
    }

    public void ReopenClosed()
    {
        if (closedPaths.Count == 0) return;
        var path = closedPaths[^1];
        closedPaths.RemoveAt(closedPaths.Count - 1);
        AddTab(path, select: true);
        Current.FocusList();
    }

    public void SelectNext(int direction)
    {
        int n = tabs.TabCount;
        if (n <= 1) return;
        tabs.SelectedIndex = ((tabs.SelectedIndex + direction) % n + n) % n;
        Current.FocusList();
    }

    /// <summary>選択中のタブだけを動かし、裏のタブは休ませる。</summary>
    public void ActivateSelected()
    {
        var cur = tabs.SelectedTab;
        foreach (TabPage p in tabs.TabPages)
        {
            var pane = PaneOf(p);
            pane.SetSuspended(p != cur);
            pane.SetActive(isActive && p == cur);
        }
    }

    public void SetActive(bool active)
    {
        isActive = active;
        foreach (TabPage p in tabs.TabPages) PaneOf(p).SetActive(active && p == tabs.SelectedTab);
    }

    public void SetShowHidden(bool value)
    {
        showHidden = value;
        foreach (var pane in Panes) pane.SetShowHidden(value);
    }

    private static void UpdateTabText(TabPage page)
    {
        var path = PaneOf(page).DisplayPath;
        var name = Path.GetFileName(path.TrimEnd('\\'));
        if (name == "") name = path;
        if (name.Length > 24) name = name[..23] + "…";
        page.Text = name == "" ? "(新しいタブ)" : name;
        page.ToolTipText = path;
    }

    private void OnTabsMouseUp(object? sender, MouseEventArgs e)
    {
        int index = -1;
        for (int i = 0; i < tabs.TabCount; i++)
        {
            if (tabs.GetTabRect(i).Contains(e.Location)) { index = i; break; }
        }
        if (index < 0) return;
        var pane = PaneOf(tabs.TabPages[index]);

        if (e.Button == MouseButtons.Middle)
        {
            CloseTab(pane);
        }
        else if (e.Button == MouseButtons.Right)
        {
            tabMenu.Items.Clear();
            tabMenu.Items.Add(new ToolStripMenuItem("タブを閉じる", null, (s, a) => CloseTab(pane)) { ShortcutKeyDisplayString = "Ctrl+W", Enabled = tabs.TabCount > 1 });
            tabMenu.Items.Add(new ToolStripMenuItem("他のタブを閉じる", null, (s, a) => CloseOthers(pane)) { Enabled = tabs.TabCount > 1 });
            tabMenu.Items.Add(new ToolStripMenuItem("タブを複製", null, (s, a) =>
                AddTab(pane.DisplayPath, select: true, pane.SortColumn, pane.SortAscending)));
            tabMenu.Items.Add(new ToolStripSeparator());
            tabMenu.Items.Add(new ToolStripMenuItem("閉じたタブを開く", null, (s, a) => ReopenClosed())
                { ShortcutKeyDisplayString = "Ctrl+Shift+T", Enabled = closedPaths.Count > 0 });
            tabMenu.Show(tabs, e.Location);
        }
    }

    // ================= 設定の保存・復元 =================

    public List<Settings.PaneState> GetState() =>
        Panes.Select(p => new Settings.PaneState
        {
            Path = p.DisplayPath,
            SortColumn = p.SortColumn,
            SortAscending = p.SortAscending,
        }).ToList();

    public void Restore(IEnumerable<Settings.PaneState> states, int selectedIndex, string home)
    {
        foreach (var s in states)
            AddTab(string.IsNullOrEmpty(s.Path) ? home : s.Path, select: false, s.SortColumn, s.SortAscending);
        if (tabs.TabCount == 0) AddTab(home, select: false);
        tabs.SelectedIndex = Math.Clamp(selectedIndex, 0, tabs.TabCount - 1);
        ActivateSelected();
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing) tabMenu.Dispose();
        base.Dispose(disposing);
    }
}
