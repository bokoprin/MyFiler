using System.ComponentModel;
using System.Text.RegularExpressions;

namespace MyFiler;

/// <summary>
/// ファイル一覧の1ペイン（＝1タブ）。アドレスバー＋一覧＋ステータス。
///
/// 軽さのための工夫:
///  - 一覧は VirtualMode。画面に見えている行だけ作るので、数万件でも重くならない。
///  - フォルダーの読み込みは別スレッド。遅いドライブでも画面が固まらない。
///  - アイコンは拡張子ごとにキャッシュ。
///  - フォルダー監視による再読み込みは 0.5 秒にまとめて1回。裏のタブでは止める。
///
/// ZIP の中も「読み取り専用のフォルダー」として表示できる（ZipSupport.cs）。
/// </summary>
internal sealed class FilePane : UserControl
{
    public event EventHandler? PaneActivated;
    public event EventHandler? PathChanged;

    /// <summary>もう一方のペイン（1画面表示中は null）。MainForm が設定する。</summary>
    public Func<FilePane?>? GetOtherPane;
    /// <summary>お気に入り追加。MainForm が設定する。</summary>
    public Action<string>? AddFavorite;
    /// <summary>新しいタブで開く。PaneGroup が設定する。</summary>
    public Action<string>? OpenInNewTab;

    private const int ColName = 0, ColModified = 1, ColType = 2, ColSize = 3;
    private static readonly string[] ColumnTitles = { "名前", "更新日時", "種類", "サイズ" };
    private static string Home => Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);

    private readonly Panel activeBar = new() { Dock = DockStyle.Top, Height = 3 };
    private readonly TableLayoutPanel navBar = new()
    {
        Dock = DockStyle.Top, AutoSize = true, ColumnCount = 6, RowCount = 1, Padding = new Padding(1),
    };
    private readonly Button btnBack, btnForward, btnUp, btnRefresh;
    private readonly TextBox txtAddress = new() { Dock = DockStyle.Fill, Margin = new Padding(2) };
    private readonly TextBox txtFilter = new() { Dock = DockStyle.Fill, Margin = new Padding(2), PlaceholderText = "絞り込み (Ctrl+F)" };
    private readonly FileListView list = new();
    private readonly Label lblStatus = new() { Dock = DockStyle.Bottom, AutoSize = false, TextAlign = ContentAlignment.MiddleLeft };
    private readonly ContextMenuStrip menu = new();
    private readonly ToolTip tip = new();
    private readonly System.Windows.Forms.Timer reloadTimer = new() { Interval = 500 };
    private readonly System.Windows.Forms.Timer filterTimer = new() { Interval = 150 };
    private readonly Dictionary<int, ListViewItem> rowCache = new();
    private bool sortDirty = true;
    private int fsNotificationPending;

    private FileSystemWatcher? watcher;
    private CancellationTokenSource? loadCts;
    private List<FileEntry> allEntries = new();
    private List<FileEntry> view = new();
    private readonly List<string> backStack = new();
    private readonly List<string> forwardStack = new();
    private int dropHighlight = -1;
    private bool suppressFilter;
    private bool statusPending;
    private bool showHidden;
    private bool suspended;      // 裏のタブ（読み込み・監視による更新を止める）
    private bool dirty;          // 裏にいる間に変更があった
    private string? pendingPath; // まだ読み込んでいないタブの行き先
    private bool pendingStarted;
    private string? zipFile;     // ZIP の中を表示中なら、その ZIP ファイル

    public string CurrentPath { get; private set; } = "";
    /// <summary>表示中（未読み込みのタブなら行き先）のパス。</summary>
    public string DisplayPath => CurrentPath != "" ? CurrentPath : pendingPath ?? "";
    public int SortColumn { get; private set; } = ColName;
    public bool SortAscending { get; private set; } = true;
    public bool ListFocused => list.Focused;
    public bool InZip => zipFile != null;

    /// <summary>
    /// true: 右クリックでエクスプローラーと同じ Windows 標準のメニューを出す。
    /// false: MyFiler 独自の軽いメニュー（Shift+右クリックで標準メニュー）。MainForm が設定する。
    /// </summary>
    public static bool UseExplorerMenu = true;

    public FilePane()
    {
        btnBack = NavButton("←", "戻る (Alt+←)", (s, e) => GoBack());
        btnForward = NavButton("→", "進む (Alt+→)", (s, e) => GoForward());
        btnUp = NavButton("↑", "上のフォルダーへ (Alt+↑ / Backspace)", (s, e) => GoUp());
        btnRefresh = NavButton("↻", "最新の情報に更新 (F5)", (s, e) => Reload());

        for (int i = 0; i < 4; i++) navBar.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
        navBar.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
        navBar.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, LogicalToDeviceUnits(160)));
        navBar.Controls.Add(btnBack, 0, 0);
        navBar.Controls.Add(btnForward, 1, 0);
        navBar.Controls.Add(btnUp, 2, 0);
        navBar.Controls.Add(btnRefresh, 3, 0);
        navBar.Controls.Add(txtAddress, 4, 0);
        navBar.Controls.Add(txtFilter, 5, 0);

        list.Dock = DockStyle.Fill;
        list.View = View.Details;
        list.VirtualMode = true;
        list.FullRowSelect = true;
        list.HideSelection = false;
        list.AllowDrop = true;
        list.BorderStyle = BorderStyle.None;
        list.SmallImageList = IconCache.Images;
        list.ContextMenuRequested += OnContextMenuRequested;
        int[] widths = { 300, 130, 150, 90 };
        for (int i = 0; i < ColumnTitles.Length; i++)
        {
            list.Columns.Add(new ColumnHeader
            {
                Text = ColumnTitles[i],
                Width = LogicalToDeviceUnits(widths[i]),
                TextAlign = i == ColSize ? HorizontalAlignment.Right : HorizontalAlignment.Left,
            });
        }

        lblStatus.Height = Font.Height + LogicalToDeviceUnits(6);
        lblStatus.Padding = new Padding(LogicalToDeviceUnits(4), 0, 0, 0);

        // Dock は後に追加したものが外側になる
        Controls.Add(list);
        Controls.Add(navBar);
        Controls.Add(activeBar);
        Controls.Add(lblStatus);

        list.RetrieveVirtualItem += OnRetrieveVirtualItem;
        list.SearchForVirtualItem += OnSearchForVirtualItem;
        list.ColumnClick += (s, e) => SetSort(e.Column, e.Column == SortColumn ? !SortAscending : true, refresh: true);
        list.ItemActivate += (s, e) => OpenSelected();
        list.SelectedIndexChanged += (s, e) => UpdateStatusSoon();
        list.VirtualItemsSelectionRangeChanged += (s, e) => UpdateStatusSoon();
        list.MouseDown += OnListMouseDown;
        list.ItemDrag += OnItemDrag;
        list.DragEnter += OnDragOver;
        list.DragOver += OnDragOver;
        list.DragLeave += (s, e) => SetDropHighlight(-1);
        list.DragDrop += OnDragDrop;
        menu.Opening += OnMenuOpening;

        txtAddress.KeyDown += OnAddressKeyDown;
        txtFilter.TextChanged += (s, e) =>
        {
            if (suppressFilter) return;
            filterTimer.Stop();
            filterTimer.Start();
        };
        filterTimer.Tick += (s, e) => { filterTimer.Stop(); ApplyView(); };
        txtFilter.KeyDown += OnFilterKeyDown;

        reloadTimer.Tick += (s, e) => { reloadTimer.Stop(); Reload(); };

        SetActive(false);
        UpdateButtons();
        UpdateHeaders();
    }

    private Button NavButton(string text, string tipText, EventHandler onClick)
    {
        var b = new Button
        {
            Text = text,
            Width = LogicalToDeviceUnits(30),
            Dock = DockStyle.Fill,
            FlatStyle = FlatStyle.Flat,
            Margin = new Padding(1),
            TabStop = false,
        };
        b.FlatAppearance.BorderSize = 0;
        b.Click += onClick;
        tip.SetToolTip(b, tipText);
        return b;
    }

    // ================= 外部から呼ぶ操作 =================

    public void SetActive(bool active) =>
        activeBar.BackColor = active ? SystemColors.Highlight : SystemColors.Control;

    public void SetShowHidden(bool value)
    {
        if (showHidden == value) return;
        showHidden = value;
        Reload();
    }

    /// <summary>まだ読み込まないタブの行き先を設定する（タブが表に出たときに読み込む）。</summary>
    public void SetPendingPath(string path) => pendingPath = path;

    /// <summary>true = 裏のタブ。false にすると、必要なら読み込み・再読み込みする。</summary>
    public void SetSuspended(bool value)
    {
        suspended = value;
        if (value) return;
        if (CurrentPath == "" && pendingPath != null && !pendingStarted)
        {
            pendingStarted = true;
            _ = OpenPendingAsync(pendingPath);
        }
        else if (dirty)
        {
            dirty = false;
            Reload();
        }
    }

    private async Task OpenPendingAsync(string path)
    {
        if (await OpenPathAsync(path, quiet: true)) return;
        if (CurrentPath == "") await NavigateAsync(Home, quiet: true);
    }

    public void SetSort(int column, bool ascending, bool refresh = false)
    {
        SortColumn = Math.Clamp(column, 0, ColumnTitles.Length - 1);
        SortAscending = ascending;
        sortDirty = true;
        UpdateHeaders();
        if (refresh)
        {
            var sel = SelectedEntries().Select(x => x.Name).ToList();
            ApplyView(sel);
        }
    }

    public void FocusList()
    {
        list.Focus();
        if (list.VirtualListSize > 0 && list.SelectedIndices.Count == 0 && list.FocusedItem == null)
        {
            list.SelectedIndices.Add(0);
            list.Items[0].Focused = true;
        }
    }

    public void Navigate(string path) => _ = NavigateAsync(path);

    /// <summary>フォルダー（または ZIP の中）を開く。失敗したら現在の表示のまま false を返す。</summary>
    public async Task<bool> NavigateAsync(string path, bool pushHistory = true, string? selectName = null, bool quiet = false)
    {
        string target;
        try { target = NormalizePath(path); }
        catch (Exception ex)
        {
            if (!quiet) ShowError($"パスが正しくありません:\n{path}\n\n{ex.Message}");
            return false;
        }
        var prev = CurrentPath;
        bool ok = await LoadAsync(target, selectName == null ? null : new[] { selectName }, -1, quiet);
        if (ok && pushHistory && prev != "" && !FileOps.PathEquals(prev, target))
        {
            backStack.Add(prev);
            if (backStack.Count > 100) backStack.RemoveAt(0);
            forwardStack.Clear();
            UpdateButtons();
        }
        return ok;
    }

    /// <summary>
    /// アドレスバー等から開く。ファイルのパスならそのフォルダーを開いてファイルを選択する。
    /// </summary>
    public async Task<bool> OpenPathAsync(string input, bool quiet = false)
    {
        try
        {
            var full = NormalizePath(input);
            if (File.Exists(full) && !ZipSupport.IsZip(full))
                return await NavigateAsync(Path.GetDirectoryName(full)!, selectName: Path.GetFileName(full), quiet: quiet);
        }
        catch { /* 下の NavigateAsync でエラー表示 */ }
        return await NavigateAsync(input, quiet: quiet);
    }

    public void Reload()
    {
        if (CurrentPath == "") return;
        if (suspended) { dirty = true; return; }
        var sel = SelectedEntries().Select(x => x.Name).ToList();
        int top = list.VirtualListSize > 0 ? (list.TopItem?.Index ?? 0) : 0;
        _ = LoadAsync(CurrentPath, sel, top, quiet: true);
    }

    // ================= 読み込み =================

    private async Task<bool> LoadAsync(string path, ICollection<string>? select, int topIndex, bool quiet)
    {
        loadCts?.Cancel();
        var cts = new CancellationTokenSource();
        loadCts = cts;
        bool hidden = showHidden;
        int sortColumn = SortColumn;
        bool sortAscending = SortAscending;
        lblStatus.Text = "読み込み中...";

        (List<FileEntry> Entries, string? Zip) loaded;
        try
        {
            loaded = await Task.Run(() =>
            {
                List<FileEntry> entries;
                string? archive = null;
                if (ZipSupport.TrySplit(path, out var zip, out var inner))
                {
                    entries = ZipSupport.Enumerate(zip, inner, cts.Token);
                    archive = zip;
                }
                else entries = DirectoryReader.Read(path, hidden, cts.Token);
                // Shell の種類名取得を伴わないソートは UI を止めずに実行。
                if (sortColumn != ColType)
                    entries.Sort((a, b) => CompareEntries(a, b, sortColumn, sortAscending));
                cts.Token.ThrowIfCancellationRequested();
                return (entries, archive);
            }, cts.Token);
        }
        catch (OperationCanceledException) { return false; }
        catch (Exception ex)
        {
            if (loadCts != cts || IsDisposed) return false;
            UpdateStatus();
            if (!quiet) ShowError($"開けません:\n{path}\n\n{ex.Message}");
            else if (FileOps.PathEquals(path, CurrentPath)) lblStatus.Text = $"読み込みエラー: {ex.Message}";
            return false;
        }
        finally
        {
            if (loadCts == cts) loadCts = null;
            cts.Dispose();
        }
        if (cts.IsCancellationRequested || IsDisposed) return false;

        bool changed = !FileOps.PathEquals(CurrentPath, path);
        CurrentPath = path;
        zipFile = loaded.Zip;
        allEntries = loaded.Entries;
        sortDirty = sortColumn == ColType || sortColumn != SortColumn || sortAscending != SortAscending;
        pendingPath = null;
        if (changed)
        {
            suppressFilter = true;
            txtFilter.Text = "";
            suppressFilter = false;
            if (zipFile == null) StartWatcher(path);
            else StopWatcher();
        }
        txtAddress.Text = path;
        ApplyView(select, topIndex, scrollToTop: changed);
        UpdateButtons();
        if (changed) PathChanged?.Invoke(this, EventArgs.Empty);
        return true;
    }

    private void StopWatcher()
    {
        watcher?.Dispose();
        watcher = null;
    }

    private void StartWatcher(string path)
    {
        StopWatcher();
        try
        {
            var w = new FileSystemWatcher(path)
            {
                IncludeSubdirectories = false,
                NotifyFilter = NotifyFilters.FileName | NotifyFilters.DirectoryName | NotifyFilters.Size
                             | NotifyFilters.LastWrite | NotifyFilters.Attributes,
                InternalBufferSize = 32 * 1024,
            };
            w.Created += OnFsChanged;
            w.Deleted += OnFsChanged;
            w.Changed += OnFsChanged;
            w.Renamed += OnFsChanged;
            w.Error += (s, e) => OnFsChanged(s, EventArgs.Empty);
            w.EnableRaisingEvents = true;
            watcher = w;
        }
        catch { /* 監視できない場所（一部のネットワーク等）は F5 で更新 */ }
    }

    private void OnFsChanged(object? sender, EventArgs e)
    {
        if (!IsHandleCreated || IsDisposed) return;
        if (Interlocked.Exchange(ref fsNotificationPending, 1) != 0) return;
        try
        {
            // 連続した変更は 0.5 秒ごとに1回の再読み込みにまとめる。裏のタブは印を付けるだけ。
            BeginInvoke(() =>
            {
                Interlocked.Exchange(ref fsNotificationPending, 0);
                if (IsDisposed) return;
                if (suspended) dirty = true;
                else if (!reloadTimer.Enabled) reloadTimer.Start();
            });
        }
        catch (InvalidOperationException) { Interlocked.Exchange(ref fsNotificationPending, 0); }
    }

    // ================= 表示（絞り込み・並べ替え） =================

    private void ApplyView(ICollection<string>? selectNames = null, int topIndex = -1, bool scrollToTop = false)
    {
        filterTimer.Stop();
        if (sortDirty)
        {
            allEntries.Sort(Compare);
            sortDirty = false;
        }
        IEnumerable<FileEntry> q = allEntries;
        var filter = txtFilter.Text.Trim();
        if (filter.Length > 0)
        {
            var match = BuildMatcher(filter);
            q = q.Where(e => match(e.Name));
        }
        // 絞り込みはソート済み一覧の順序を保つ。未絞り込み時は配列も共有する。
        view = filter.Length == 0 ? allEntries : q.ToList();
        rowCache.Clear();

        list.BeginUpdate();
        try
        {
            list.SelectedIndices.Clear();
            list.VirtualListSize = view.Count;
            int first = -1;
            if (selectNames != null && selectNames.Count > 0)
            {
                var set = new HashSet<string>(selectNames, StringComparer.OrdinalIgnoreCase);
                for (int i = 0; i < view.Count; i++)
                {
                    if (!set.Contains(view[i].Name)) continue;
                    list.SelectedIndices.Add(i);
                    if (first < 0) first = i;
                }
                if (first >= 0) list.Items[first].Focused = true;
            }
            if (view.Count > 0)
            {
                if (topIndex >= 0 && topIndex < view.Count) list.TopItem = list.Items[topIndex];
                else if (first >= 0) list.EnsureVisible(first);
                else if (scrollToTop) list.EnsureVisible(0);
            }
        }
        finally { list.EndUpdate(); }
        list.Invalidate();
        UpdateStatus();
    }

    private static Func<string, bool> BuildMatcher(string filter)
    {
        // スペース区切りは AND。* ? を含む語はワイルドカード、それ以外は部分一致。
        var preds = filter.Split(' ', StringSplitOptions.RemoveEmptyEntries).Select(term =>
        {
            if (term.IndexOfAny(new[] { '*', '?' }) >= 0)
            {
                var rx = new Regex("^" + Regex.Escape(term).Replace("\\*", ".*").Replace("\\?", ".") + "$",
                    RegexOptions.IgnoreCase | RegexOptions.CultureInvariant);
                return (Func<string, bool>)rx.IsMatch;
            }
            return n => n.Contains(term, StringComparison.OrdinalIgnoreCase);
        }).ToArray();
        return name =>
        {
            foreach (var predicate in preds)
                if (!predicate(name)) return false;
            return true;
        };
    }

    private int Compare(FileEntry a, FileEntry b) => CompareEntries(a, b, SortColumn, SortAscending);

    private static int CompareEntries(FileEntry a, FileEntry b, int column, bool ascending)
    {
        if (a.IsDir != b.IsDir) return a.IsDir ? -1 : 1; // フォルダーは常に先頭
        int r = column switch
        {
            ColModified => a.Modified.CompareTo(b.Modified),
            ColType => string.Compare(IconCache.TypeName(a), IconCache.TypeName(b), StringComparison.CurrentCultureIgnoreCase),
            ColSize => a.Size.CompareTo(b.Size),
            _ => 0,
        };
        if (r == 0) r = NativeMethods.StrCmpLogicalW(a.Name, b.Name);
        return ascending ? r : -r;
    }

    private void UpdateHeaders()
    {
        for (int i = 0; i < list.Columns.Count; i++)
            list.Columns[i].Text = ColumnTitles[i] + (i == SortColumn ? (SortAscending ? " ▲" : " ▼") : "");
    }

    private void OnRetrieveVirtualItem(object? sender, RetrieveVirtualItemEventArgs e)
    {
        if (e.ItemIndex < 0 || e.ItemIndex >= view.Count)
        {
            e.Item = new ListViewItem(new[] { "", "", "", "" });
            return;
        }
        var f = view[e.ItemIndex];
        if (rowCache.TryGetValue(e.ItemIndex, out var cached))
        {
            e.Item = cached;
            return;
        }
        var item = new ListViewItem(f.Name, IconCache.ForEntry(f));
        item.SubItems.Add(f.Modified.ToString("yyyy/MM/dd HH:mm"));
        item.SubItems.Add(IconCache.TypeName(f));
        item.SubItems.Add(f.IsDir ? "" : $"{(f.Size + 1023) / 1024:N0} KB");
        if (f.IsHidden) item.ForeColor = SystemColors.GrayText;
        e.Item = item;
        // 再描画による行・文字列の再生成を減らし、巨大一覧でも保持数は固定上限。
        if (rowCache.Count >= 256) rowCache.Clear();
        rowCache[e.ItemIndex] = item;
    }

    /// <summary>キー入力で名前の先頭一致へジャンプ。</summary>
    private void OnSearchForVirtualItem(object? sender, SearchForVirtualItemEventArgs e)
    {
        int n = view.Count;
        if (string.IsNullOrEmpty(e.Text) || n == 0) return;
        for (int k = 0; k < n; k++)
        {
            int i = (e.StartIndex + k) % n;
            if (view[i].Name.StartsWith(e.Text, StringComparison.OrdinalIgnoreCase))
            {
                e.Index = i;
                return;
            }
        }
    }

    private List<FileEntry> SelectedEntries()
    {
        var result = new List<FileEntry>();
        foreach (int i in list.SelectedIndices)
            if (i >= 0 && i < view.Count) result.Add(view[i]);
        return result;
    }

    private List<string> SelectedPaths() => SelectedEntries().Select(e => e.FullPath).ToList();

    private void UpdateStatusSoon()
    {
        if (statusPending || !IsHandleCreated) return;
        statusPending = true;
        BeginInvoke(() => { statusPending = false; UpdateStatus(); });
    }

    private void UpdateStatus()
    {
        var s = InZip ? "[ZIP・読み取り専用]  " : "";
        s += $"{view.Count:N0} 個の項目";
        if (view.Count != allEntries.Count) s += $"（全 {allEntries.Count:N0} 個中）";
        int selCount = list.SelectedIndices.Count;
        if (selCount > 0)
        {
            long size = 0;
            foreach (int i in list.SelectedIndices)
                if (i < view.Count && !view[i].IsDir) size += view[i].Size;
            s += $"    {selCount:N0} 個選択    {HumanSize(size)}";
        }
        lblStatus.Text = s;
    }

    private static string HumanSize(long size)
    {
        string[] units = { "バイト", "KB", "MB", "GB", "TB" };
        double v = size;
        int u = 0;
        while (v >= 1024 && u < units.Length - 1) { v /= 1024; u++; }
        return u == 0 ? $"{size:N0} バイト" : $"{v:0.##} {units[u]}";
    }

    private void UpdateButtons()
    {
        btnBack.Enabled = backStack.Count > 0;
        btnForward.Enabled = forwardStack.Count > 0;
        btnUp.Enabled = CurrentPath != "" && Directory.GetParent(CurrentPath) != null;
    }

    // ================= 移動 =================

    private async void GoBack()
    {
        if (backStack.Count == 0) return;
        var target = backStack[^1];
        var cur = CurrentPath;
        if (await NavigateAsync(target, pushHistory: false))
        {
            if (backStack.Count > 0 && backStack[^1] == target) backStack.RemoveAt(backStack.Count - 1);
            forwardStack.Add(cur);
            UpdateButtons();
        }
    }

    private async void GoForward()
    {
        if (forwardStack.Count == 0) return;
        var target = forwardStack[^1];
        var cur = CurrentPath;
        if (await NavigateAsync(target, pushHistory: false))
        {
            if (forwardStack.Count > 0 && forwardStack[^1] == target) forwardStack.RemoveAt(forwardStack.Count - 1);
            backStack.Add(cur);
            UpdateButtons();
        }
    }

    private void GoUp()
    {
        if (CurrentPath == "") return;
        var parent = Directory.GetParent(CurrentPath);
        if (parent == null) return;
        // 上に移動したら、元いたフォルダー（ZIP なら ZIP ファイル）を選択状態にする
        _ = NavigateAsync(parent.FullName, selectName: Path.GetFileName(CurrentPath.TrimEnd('\\')));
    }

    private string NormalizePath(string input)
    {
        var p = Environment.ExpandEnvironmentVariables(input.Trim().Trim('"'));
        if (p.Length == 2 && p[1] == ':') p += "\\";
        if (!Path.IsPathFullyQualified(p) && CurrentPath != "") p = Path.Combine(CurrentPath, p);
        p = Path.GetFullPath(p);
        var root = Path.GetPathRoot(p);
        if (p.Length > 3 && p.EndsWith('\\') && !string.Equals(p, root, StringComparison.OrdinalIgnoreCase))
            p = p.TrimEnd('\\');
        return p;
    }

    private void OnAddressKeyDown(object? sender, KeyEventArgs e)
    {
        if (e.KeyCode == Keys.Enter)
        {
            e.SuppressKeyPress = true;
            NavigateFromAddress();
        }
        else if (e.KeyCode == Keys.Escape)
        {
            e.SuppressKeyPress = true;
            txtAddress.Text = CurrentPath;
            list.Focus();
        }
    }

    private async void NavigateFromAddress()
    {
        var input = txtAddress.Text;
        if (string.IsNullOrWhiteSpace(input)) return;
        if (await OpenPathAsync(input)) list.Focus();
    }

    private void OnFilterKeyDown(object? sender, KeyEventArgs e)
    {
        if (e.KeyCode == Keys.Escape)
        {
            e.SuppressKeyPress = true;
            txtFilter.Text = "";
            ApplyView();
            FocusList();
        }
        else if (e.KeyCode is Keys.Enter or Keys.Down)
        {
            e.SuppressKeyPress = true;
            if (filterTimer.Enabled) ApplyView();
            FocusList();
        }
    }

    // ================= ファイル操作 =================

    private IWin32Window Owner => (IWin32Window?)FindForm() ?? this;

    /// <summary>ZIP の中では書き込み系の操作をさせない。</summary>
    private bool RejectInZip(string what)
    {
        if (!InZip) return false;
        lblStatus.Text = $"ZIP の中では{what}できません（読み取り専用）";
        System.Media.SystemSounds.Beep.Play();
        return true;
    }

    /// <summary>ZIP 内の選択項目を一時フォルダーに展開し、そのパスを返す。</summary>
    private async Task<List<string>?> ExtractToTempAsync(List<FileEntry> entries)
    {
        if (zipFile == null || entries.Count == 0) return null;
        var zip = zipFile;
        var inners = entries.Select(e => e.ZipInner!).ToList();
        var dir = ZipSupport.NewTempDir();
        lblStatus.Text = "展開中...";
        UseWaitCursor = true;
        try
        {
            return await Task.Run(() => ZipSupport.Extract(zip, inners, dir));
        }
        catch (Exception ex)
        {
            ShowError($"展開できませんでした。\n\n{ex.Message}");
            return null;
        }
        finally
        {
            UseWaitCursor = false;
            UpdateStatus();
        }
    }

    private async void OpenSelected()
    {
        var sel = SelectedEntries();
        if (sel.Count == 0) return;
        if (sel.Count == 1 || sel.All(x => x.IsDir))
        {
            var e = sel[0];
            if (e.IsDir) { Navigate(e.FullPath); return; }
            if (ZipSupport.IsZip(e.Name))
            {
                if (!InZip) { Navigate(e.FullPath); return; }
                // ZIP の中の ZIP は、一時展開してから中を開く
                var x = await ExtractToTempAsync(new List<FileEntry> { e });
                if (x is { Count: > 0 }) Navigate(x[0]);
                return;
            }
            // フォルダーへのショートカットはこの中で開く
            if (!InZip && e.Ext.Equals(".lnk", StringComparison.OrdinalIgnoreCase))
            {
                var target = FileOps.ResolveShortcut(e.FullPath);
                if (!string.IsNullOrEmpty(target) && Directory.Exists(target)) { Navigate(target); return; }
            }
        }
        var files = sel.Where(x => !x.IsDir).ToList();
        if (files.Count == 0) return;
        if (files.Count > 10 &&
            MessageBox.Show(Owner, $"{files.Count} 個のファイルを開きますか？", "MyFiler", MessageBoxButtons.OKCancel) != DialogResult.OK)
            return;
        List<string> paths;
        if (InZip)
        {
            var x = await ExtractToTempAsync(files);
            if (x == null) return;
            paths = x;
        }
        else paths = files.Select(f => f.FullPath).ToList();
        foreach (var p in paths) FileOps.Open(Owner, p);
    }

    private async void CopySelected(bool cut)
    {
        var sel = SelectedEntries();
        if (sel.Count == 0) return;
        List<string> paths;
        if (InZip)
        {
            if (cut) { RejectInZip("切り取り"); return; }
            var x = await ExtractToTempAsync(sel);
            if (x == null) return;
            paths = x;
        }
        else paths = sel.Select(e => e.FullPath).ToList();
        FileOps.SetClipboardFiles(paths, cut);
        lblStatus.Text = $"{paths.Count} 個を{(cut ? "切り取り" : "コピーし")}ました";
    }

    private void Paste()
    {
        if (CurrentPath == "" || RejectInZip("貼り付け")) return;
        var (files, cut) = FileOps.GetClipboardFiles();
        if (files.Length == 0) return;
        bool ok = cut ? FileOps.Move(Owner, files, CurrentPath) : FileOps.Copy(Owner, files, CurrentPath);
        if (ok && cut) Clipboard.Clear();
        ReloadAndSelect(files.Select(Path.GetFileName).OfType<string>().ToList());
    }

    private void DeleteSelected(bool permanent)
    {
        if (RejectInZip("削除")) return;
        var paths = SelectedPaths();
        if (paths.Count == 0) return;
        int idx = list.SelectedIndices.Count > 0 ? list.SelectedIndices[0] : 0;
        if (!FileOps.Delete(Owner, paths, permanent)) { Reload(); return; }
        // 削除後は近くの項目を選択しておく
        var next = view.Skip(idx).Concat(view.Take(idx).Reverse())
            .FirstOrDefault(e => !paths.Contains(e.FullPath, StringComparer.OrdinalIgnoreCase));
        ReloadAndSelect(next == null ? null : new List<string> { next.Name });
    }

    private void RenameSelected()
    {
        if (RejectInZip("名前の変更")) return;
        var sel = SelectedEntries();
        if (sel.Count != 1) return;
        var e = sel[0];
        int selLen = e.IsDir ? e.Name.Length : Path.GetFileNameWithoutExtension(e.Name).Length;
        if (selLen == 0) selLen = e.Name.Length;
        var newName = InputDialog.Show(Owner, "名前の変更", "新しい名前:", e.Name, selLen);
        if (string.IsNullOrEmpty(newName) || newName == e.Name) return;
        if (newName.IndexOfAny(Path.GetInvalidFileNameChars()) >= 0)
        {
            ShowError("ファイル名に次の文字は使えません:\n\\ / : * ? \" < > |");
            return;
        }
        if (FileOps.Rename(Owner, e.FullPath, newName)) ReloadAndSelect(new List<string> { newName });
    }

    private void NewFolder()
    {
        if (CurrentPath == "" || RejectInZip("フォルダーの作成")) return;
        var name = "新しいフォルダー";
        for (int i = 2; Directory.Exists(Path.Combine(CurrentPath, name)) || File.Exists(Path.Combine(CurrentPath, name)); i++)
            name = $"新しいフォルダー ({i})";
        name = InputDialog.Show(Owner, "新しいフォルダー", "フォルダー名:", name) ?? "";
        if (name == "") return;
        try
        {
            var path = Path.Combine(CurrentPath, name);
            if (Directory.Exists(path)) { ShowError("同じ名前のフォルダーが既にあります。"); return; }
            Directory.CreateDirectory(path);
            ReloadAndSelect(new List<string> { name });
        }
        catch (Exception ex) { ShowError($"フォルダーを作成できませんでした。\n\n{ex.Message}"); }
    }

    /// <summary>ZIP ファイルを、同じ場所の同名フォルダーに展開する。</summary>
    private async void ExtractZipToFolder(FileEntry zip)
    {
        var baseName = Path.GetFileNameWithoutExtension(zip.Name);
        var dest = Path.Combine(CurrentPath, baseName);
        for (int i = 2; Directory.Exists(dest) || File.Exists(dest); i++)
            dest = Path.Combine(CurrentPath, $"{baseName} ({i})");
        lblStatus.Text = $"展開中: {zip.Name}";
        UseWaitCursor = true;
        try
        {
            await Task.Run(() => ZipSupport.ExtractAll(zip.FullPath, dest));
            ReloadAndSelect(new List<string> { Path.GetFileName(dest) });
        }
        catch (Exception ex)
        {
            ShowError($"展開できませんでした。\n\n{ex.Message}");
            Reload();
        }
        finally { UseWaitCursor = false; }
    }

    private void CopyPaths()
    {
        var paths = SelectedPaths();
        if (paths.Count == 0 && CurrentPath != "") paths.Add(CurrentPath);
        if (paths.Count == 0) return;
        Clipboard.SetText(string.Join("\r\n", paths));
        lblStatus.Text = "パスをコピーしました";
    }

    private void ShowProperties()
    {
        if (InZip) { FileOps.ShowProperties(Owner, zipFile!); return; }
        var paths = SelectedPaths();
        FileOps.ShowProperties(Owner, paths.Count > 0 ? paths[0] : CurrentPath);
    }

    private void SelectAll()
    {
        if (view.Count == 0) return;
        NativeMethods.SetItemState(list, -1, NativeMethods.LVIS_SELECTED, NativeMethods.LVIS_SELECTED);
        UpdateStatusSoon();
    }

    private async void TransferToOther(bool move)
    {
        var other = GetOtherPane?.Invoke();
        var sel = SelectedEntries();
        if (other == null || other.CurrentPath == "" || sel.Count == 0) return;
        if (other.InZip)
        {
            lblStatus.Text = "ZIP の中へはコピーできません（読み取り専用）";
            return;
        }
        List<string> paths;
        if (InZip)
        {
            if (move) { RejectInZip("移動"); return; }
            var x = await ExtractToTempAsync(sel);
            if (x == null) return;
            paths = x;
        }
        else paths = sel.Select(e => e.FullPath).ToList();
        if (move) FileOps.Move(Owner, paths, other.CurrentPath);
        else FileOps.Copy(Owner, paths, other.CurrentPath);
        Reload();
        other.Reload();
    }

    private void ReloadAndSelect(List<string>? names)
    {
        if (CurrentPath == "") return;
        int top = list.VirtualListSize > 0 ? (list.TopItem?.Index ?? 0) : 0;
        _ = LoadAsync(CurrentPath, names, names == null || names.Count == 0 ? top : -1, quiet: true);
    }

    // ================= 右クリックメニュー（エクスプローラーと同じ標準メニュー） =================

    /// <summary>右クリック・メニューキー・Shift+F10 のとき。</summary>
    private void OnContextMenuRequested(Point screenPos, bool keyboard)
    {
        if (keyboard) screenPos = KeyboardMenuPosition();
        bool shift = (ModifierKeys & Keys.Shift) != 0;
        bool hasSelection = list.SelectedIndices.Count > 0;
        // ZIP の中は Windows のメニューが使えないので、常に MyFiler のメニュー
        if (!InZip && CurrentPath != "" && (UseExplorerMenu || (shift && hasSelection)))
        {
            if (ShowExplorerMenu(screenPos, extended: shift && !keyboard)) return;
        }
        menu.Show(list, list.PointToClient(screenPos));
    }

    private Point KeyboardMenuPosition()
    {
        ListViewItem? item = null;
        try
        {
            item = list.FocusedItem;
            if (item == null && list.SelectedIndices.Count > 0) item = list.Items[list.SelectedIndices[0]];
        }
        catch { }
        if (item != null)
        {
            var r = item.Bounds;
            return list.PointToScreen(new Point(r.Left + LogicalToDeviceUnits(16), r.Bottom));
        }
        return list.PointToScreen(new Point(LogicalToDeviceUnits(8), LogicalToDeviceUnits(8)));
    }

    /// <summary>Windows 標準のメニューを出す。出せなかったら false。</summary>
    private bool ShowExplorerMenu(Point screenPos, bool extended)
    {
        if (InZip || CurrentPath == "") return false;
        var sel = SelectedEntries();
        var paths = sel.Select(e => e.FullPath).ToList();
        return ShellContextMenu.Show(Owner, CurrentPath, paths, screenPos, extended,
            BuildMyFilerExtras(sel), verb => InterceptShellVerb(verb, sel));
    }

    /// <summary>
    /// 標準メニューのコマンドのうち、MyFiler 内で処理した方が自然なもの。
    /// （フォルダーの「開く」を新しいウィンドウではなくこのタブで開く、など）
    /// </summary>
    private bool InterceptShellVerb(string verb, List<FileEntry> sel)
    {
        bool Enterable(FileEntry e) => e.IsDir || ZipSupport.IsZip(e.Name);
        switch (verb.ToLowerInvariant())
        {
            case "rename":
                RenameSelected();
                return true;
            case "open":
            case "explore":
            case "myfiler":
                // フォルダー・ZIP・フォルダーへのショートカットは、このタブ内で開く
                if (sel.Count == 1 && (Enterable(sel[0]) || sel[0].Ext.Equals(".lnk", StringComparison.OrdinalIgnoreCase)))
                {
                    OpenSelected();
                    return true;
                }
                if (sel.Count > 1 && sel.All(Enterable))
                {
                    foreach (var e in sel) OpenInNewTab?.Invoke(e.FullPath);
                    return true;
                }
                return false;
            case "opennewwindow":
            case "opennewtab":
            case "opennewprocess":
                var targets = sel.Where(Enterable).ToList();
                if (targets.Count == 0) return false;
                foreach (var e in targets) OpenInNewTab?.Invoke(e.FullPath);
                return true;
            default:
                return false;
        }
    }

    /// <summary>標準メニューの末尾に付ける「MyFiler」サブメニューの中身。</summary>
    private List<ShellContextMenu.MenuExtra> BuildMyFilerExtras(List<FileEntry> sel)
    {
        var x = new List<ShellContextMenu.MenuExtra>();
        var other = GetOtherPane?.Invoke();
        var single = sel.Count == 1 ? sel[0] : null;
        if (single != null && (single.IsDir || ZipSupport.IsZip(single.Name)))
        {
            x.Add(new("新しいタブで開く", () => OpenInNewTab?.Invoke(single.FullPath)));
            if (other != null) x.Add(new("もう一方のペインで開く", () => other.Navigate(single.FullPath)));
        }
        if (sel.Count == 0)
        {
            var here = CurrentPath;
            x.Add(new("このフォルダーを新しいタブで開く", () => OpenInNewTab?.Invoke(here)));
            if (other != null) x.Add(new("このフォルダーをもう一方のペインで開く", () => other.Navigate(here)));
        }
        if (sel.Count > 0 && other != null && !other.InZip)
        {
            x.Add(new("もう一方のペインへコピー", () => TransferToOther(false)));
            x.Add(new("もう一方のペインへ移動", () => TransferToOther(true)));
        }
        if (single != null && ZipSupport.IsZip(single.Name))
            x.Add(new("フォルダーに展開", () => ExtractZipToFolder(single)));
        if (x.Count > 0) x.Add(ShellContextMenu.MenuExtra.Separator);
        x.Add(new("パスをコピー\tCtrl+Shift+C", CopyPaths));
        var favTarget = single is { IsDir: true } ? single.FullPath : CurrentPath;
        x.Add(new("お気に入りに追加", () => AddFavorite?.Invoke(favTarget)));
        if (sel.Count == 0)
        {
            x.Add(new("新しいフォルダー（名前を付けて作成）\tCtrl+Shift+N", NewFolder));
            x.Add(new("最新の情報に更新\tF5", Reload));
        }
        return x;
    }

    private void ShowError(string message) =>
        MessageBox.Show(Owner, message, "MyFiler", MessageBoxButtons.OK, MessageBoxIcon.Warning);

    // ================= 右クリックメニュー =================

    private void OnMenuOpening(object? sender, CancelEventArgs e)
    {
        // MyFiler 独自のメニュー（ZIP の中、または標準メニューをオフにしているとき）
        var sel = SelectedEntries();
        menu.Items.Clear();
        bool has = sel.Count > 0;
        bool zip = InZip;
        var other = GetOtherPane?.Invoke();
        bool canPaste = false;
        if (!zip)
        {
            try { canPaste = Clipboard.ContainsFileDropList(); } catch { }
        }
        var single = sel.Count == 1 ? sel[0] : null;

        if (has)
        {
            Add("開く", OpenSelected, "Enter").Font = new Font(menu.Font, FontStyle.Bold);
            bool canEnter = single != null && (single.IsDir || (!zip && ZipSupport.IsZip(single.Name)));
            if (canEnter)
            {
                Add("新しいタブで開く", () => OpenInNewTab?.Invoke(single!.FullPath), "中クリック");
                if (other != null) Add("もう一方のペインで開く", () => other.Navigate(single!.FullPath));
            }
            if (!zip && single != null && ZipSupport.IsZip(single.Name))
            {
                Add("フォルダーに展開", () => ExtractZipToFolder(single));
                Add("関連付けられたアプリで開く", () => FileOps.Open(Owner, single.FullPath));
            }
            menu.Items.Add(new ToolStripSeparator());
            if (!zip) Add("切り取り", () => CopySelected(true), "Ctrl+X");
            Add("コピー", () => CopySelected(false), "Ctrl+C");
        }
        if (!zip) Add("貼り付け", Paste, "Ctrl+V").Enabled = canPaste;
        if (has && other != null && !other.InZip)
        {
            menu.Items.Add(new ToolStripSeparator());
            Add(zip ? "もう一方のペインへ展開" : "もう一方のペインへコピー", () => TransferToOther(false));
            if (!zip) Add("もう一方のペインへ移動", () => TransferToOther(true));
        }
        if (has && !zip)
        {
            menu.Items.Add(new ToolStripSeparator());
            Add("削除（ごみ箱へ）", () => DeleteSelected(false), "Delete");
            Add("名前の変更", RenameSelected, "F2").Enabled = sel.Count == 1;
        }
        menu.Items.Add(new ToolStripSeparator());
        Add("パスをコピー", CopyPaths, "Ctrl+Shift+C");
        if (!zip)
        {
            Add("新しいフォルダー", NewFolder, "Ctrl+Shift+N");
            Add("ここでターミナルを開く", () => { if (CurrentPath != "") FileOps.OpenTerminal(CurrentPath); });
            var favTarget = single is { IsDir: true } ? single.FullPath : CurrentPath;
            Add("お気に入りに追加", () => AddFavorite?.Invoke(favTarget));
        }
        menu.Items.Add(new ToolStripSeparator());
        if (!zip)
        {
            var pos = Cursor.Position;
            Add("Windows のメニュー...（Shift+右クリック）", () => BeginInvoke(() => ShowExplorerMenu(pos, extended: false)));
        }
        Add(zip ? "プロパティ（ZIP ファイル）" : "プロパティ", ShowProperties, "Alt+Enter");
        e.Cancel = false;

        ToolStripMenuItem Add(string text, Action action, string? keys = null)
        {
            var item = new ToolStripMenuItem(text, null, (s, a) => action()) { ShortcutKeyDisplayString = keys };
            menu.Items.Add(item);
            return item;
        }
    }

    private void OnListMouseDown(object? sender, MouseEventArgs e)
    {
        switch (e.Button)
        {
            case MouseButtons.XButton1: GoBack(); break;
            case MouseButtons.XButton2: GoForward(); break;
            case MouseButtons.Middle:
                // 中クリック: フォルダー（または ZIP）を新しいタブで開く
                var item = list.HitTest(e.Location).Item;
                if (item != null && item.Index < view.Count)
                {
                    var f = view[item.Index];
                    if (f.IsDir || (!InZip && ZipSupport.IsZip(f.Name))) OpenInNewTab?.Invoke(f.FullPath);
                }
                break;
            case MouseButtons.Right:
                // 何もない所の右クリックは選択解除（フォルダー自体へのメニュー）
                if (list.HitTest(e.Location).Item == null) list.SelectedIndices.Clear();
                break;
        }
    }

    // ================= ドラッグ＆ドロップ =================

    private void OnItemDrag(object? sender, ItemDragEventArgs e)
    {
        var sel = SelectedEntries();
        if (sel.Count == 0) return;
        List<string> paths;
        var allowed = DragDropEffects.Copy | DragDropEffects.Move | DragDropEffects.Link;
        if (InZip)
        {
            // ZIP の中からのドラッグは、一時フォルダーに展開してから渡す（コピーのみ）
            Cursor.Current = Cursors.WaitCursor;
            try
            {
                paths = ZipSupport.Extract(zipFile!, sel.Select(x => x.ZipInner!).ToList(), ZipSupport.NewTempDir());
            }
            catch (Exception ex)
            {
                ShowError($"展開できませんでした。\n\n{ex.Message}");
                return;
            }
            allowed = DragDropEffects.Copy;
        }
        else paths = sel.Select(x => x.FullPath).ToList();
        var data = new DataObject(DataFormats.FileDrop, paths.ToArray());
        list.DoDragDrop(data, allowed);
    }

    /// <summary>ドロップ先のフォルダー（フォルダーの上ならそのフォルダー、それ以外は現在のフォルダー）。</summary>
    private (string? Dir, int Index) DropTarget(DragEventArgs e)
    {
        if (CurrentPath == "" || InZip) return (null, -1);
        var hit = list.HitTest(list.PointToClient(new Point(e.X, e.Y)));
        if (hit.Item != null && hit.Item.Index < view.Count && view[hit.Item.Index].IsDir)
            return (view[hit.Item.Index].FullPath, hit.Item.Index);
        return (CurrentPath, -1);
    }

    private static DragDropEffects DecideEffect(DragEventArgs e, string[] sources, string target)
    {
        foreach (var s in sources)
        {
            // 自分自身や自分の中へは不可
            if (FileOps.PathEquals(s, target) ||
                target.StartsWith(s.TrimEnd('\\') + "\\", StringComparison.OrdinalIgnoreCase))
                return DragDropEffects.None;
        }
        DragDropEffects effect;
        if ((e.KeyState & 8) != 0) effect = DragDropEffects.Copy;        // Ctrl
        else if ((e.KeyState & 4) != 0) effect = DragDropEffects.Move;   // Shift
        else
        {
            // エクスプローラーと同じ：同じドライブなら移動、違うドライブならコピー
            bool sameRoot = sources.All(s => string.Equals(Path.GetPathRoot(s), Path.GetPathRoot(target), StringComparison.OrdinalIgnoreCase));
            effect = sameRoot ? DragDropEffects.Move : DragDropEffects.Copy;
        }
        if ((e.AllowedEffect & effect) == 0)
            effect = (e.AllowedEffect & DragDropEffects.Copy) != 0 ? DragDropEffects.Copy : DragDropEffects.None;
        if (effect == DragDropEffects.Move && sources.All(s => FileOps.PathEquals(Path.GetDirectoryName(s), target)))
            return DragDropEffects.None;
        return effect;
    }

    private void OnDragOver(object? sender, DragEventArgs e)
    {
        if (e.Data?.GetData(DataFormats.FileDrop) is not string[] sources || sources.Length == 0)
        {
            e.Effect = DragDropEffects.None;
            return;
        }
        var (dir, index) = DropTarget(e);
        e.Effect = dir == null ? DragDropEffects.None : DecideEffect(e, sources, dir);
        SetDropHighlight(e.Effect == DragDropEffects.None ? -1 : index);
    }

    private void OnDragDrop(object? sender, DragEventArgs e)
    {
        SetDropHighlight(-1);
        if (e.Data?.GetData(DataFormats.FileDrop) is not string[] sources || sources.Length == 0) return;
        var (dir, _) = DropTarget(e);
        if (dir == null) return;
        var effect = DecideEffect(e, sources, dir);
        if (effect == DragDropEffects.None) return;
        // ドラッグ元（エクスプローラー等）を待たせないよう、ドロップ処理が終わってから実行する
        BeginInvoke(() =>
        {
            if (effect == DragDropEffects.Move) FileOps.Move(Owner, sources, dir);
            else FileOps.Copy(Owner, sources, dir);
            Reload();
            GetOtherPane?.Invoke()?.Reload();
        });
    }

    private void SetDropHighlight(int index)
    {
        if (index == dropHighlight) return;
        if (dropHighlight >= 0 && dropHighlight < list.VirtualListSize)
            NativeMethods.SetItemState(list, dropHighlight, 0, NativeMethods.LVIS_DROPHILITED);
        if (index >= 0 && index < list.VirtualListSize)
            NativeMethods.SetItemState(list, index, NativeMethods.LVIS_DROPHILITED, NativeMethods.LVIS_DROPHILITED);
        dropHighlight = index;
    }

    // ================= キー操作・フォーカス =================

    protected override void OnEnter(EventArgs e)
    {
        base.OnEnter(e);
        PaneActivated?.Invoke(this, EventArgs.Empty);
    }

    private void FocusAddress()
    {
        txtAddress.Focus();
        txtAddress.SelectAll();
    }

    protected override bool ProcessCmdKey(ref Message msg, Keys keyData)
    {
        switch (keyData)
        {
            case Keys.Alt | Keys.Left: GoBack(); return true;
            case Keys.Alt | Keys.Right: GoForward(); return true;
            case Keys.Alt | Keys.Up: GoUp(); return true;
            case Keys.F5: Reload(); return true;
            case Keys.Control | Keys.L:
            case Keys.Alt | Keys.D:
            case Keys.F4: FocusAddress(); return true;
            case Keys.Control | Keys.F: txtFilter.Focus(); txtFilter.SelectAll(); return true;
        }
        if (list.Focused)
        {
            switch (keyData)
            {
                case Keys.Back: GoUp(); return true;
                case Keys.F2: RenameSelected(); return true;
                case Keys.Delete: DeleteSelected(false); return true;
                case Keys.Shift | Keys.Delete: DeleteSelected(true); return true;
                case Keys.Control | Keys.C: CopySelected(false); return true;
                case Keys.Control | Keys.X: CopySelected(true); return true;
                case Keys.Control | Keys.V: Paste(); return true;
                case Keys.Control | Keys.A: SelectAll(); return true;
                case Keys.Control | Keys.Shift | Keys.N: NewFolder(); return true;
                case Keys.Control | Keys.Shift | Keys.C: CopyPaths(); return true;
                case Keys.Alt | Keys.Enter: ShowProperties(); return true;
            }
        }
        return base.ProcessCmdKey(ref msg, keyData);
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            loadCts?.Cancel();
            watcher?.Dispose();
            reloadTimer.Dispose();
            filterTimer.Dispose();
            menu.Dispose();
            rowCache.Clear();
            tip.Dispose();
        }
        base.Dispose(disposing);
    }
}

/// <summary>ちらつき防止＋エクスプローラー風の見た目の ListView。</summary>
internal sealed class FileListView : ListView
{
    /// <summary>右クリック・メニューキー・Shift+F10。引数は (画面座標, キーボード操作か)。</summary>
    public event Action<Point, bool>? ContextMenuRequested;

    public FileListView() => DoubleBuffered = true;

    protected override void WndProc(ref Message m)
    {
        const int WM_CONTEXTMENU = 0x7B;
        // 列見出しの右クリック（wParam が見出しのハンドル）は対象外
        if (m.Msg == WM_CONTEXTMENU && m.WParam == Handle && ContextMenuRequested != null)
        {
            int lp = unchecked((int)(long)m.LParam);
            bool keyboard = lp == -1;
            var pt = keyboard ? Point.Empty : new Point((short)(lp & 0xFFFF), (short)((lp >> 16) & 0xFFFF));
            ContextMenuRequested(pt, keyboard);
            return;
        }
        base.WndProc(ref m);
    }

    protected override void OnHandleCreated(EventArgs e)
    {
        base.OnHandleCreated(e);
        NativeMethods.SetWindowTheme(Handle, "Explorer", null);
    }
}

/// <summary>エクスプローラー風の見た目の TreeView。</summary>
internal sealed class ExplorerTreeView : TreeView
{
    public ExplorerTreeView() => DoubleBuffered = true;

    protected override void OnHandleCreated(EventArgs e)
    {
        base.OnHandleCreated(e);
        NativeMethods.SetWindowTheme(Handle, "Explorer", null);
    }
}
