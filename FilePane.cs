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
    public Action<int[]>? ColumnWidthsChanged;
    private int[] logicalColumnWidths = [300, 130, 150, 90];
    private bool applyingColumnWidths, columnRestorePending;

    /// <summary>もう一方のペイン（1画面表示中は null）。MainForm が設定する。</summary>
    public Func<FilePane?>? GetOtherPane;
    /// <summary>お気に入り追加。MainForm が設定する。</summary>
    public Action<string>? AddFavorite;
    /// <summary>新しいタブで開く。PaneGroup が設定する。</summary>
    public Action<string>? OpenInNewTab;
    /// <summary>新しいウィンドウで開く。MainForm が設定する。</summary>
    public Action<string>? OpenInNewWindow;
    public Action? UndoFileOperation;
    public Func<Keys, bool>? HandleShortcut;
    public Func<string, string>? ShortcutLabel;

    private string KeyLabel(string id) => ShortcutLabel?.Invoke(id) ?? Shortcuts.Label(new Settings(), id);

    public void UpdateShortcutHints()
    {
        txtFilter.PlaceholderText = "絞り込み (" + KeyLabel("Filter") + ")";
        if (tip != null) ApplyToolTips();
    }

    private void EnsureToolTips()
    {
        if (tip != null) return;
        tip = new ToolTip();
        ApplyToolTips();
    }

    private void ApplyToolTips()
    {
        if (tip == null) return;
        tip.SetToolTip(btnBack, "戻る (" + KeyLabel("Back") + ")");
        tip.SetToolTip(btnForward, "進む (" + KeyLabel("Forward") + ")");
        tip.SetToolTip(btnUp, "上のフォルダーへ (" + KeyLabel("Up") + ")");
        tip.SetToolTip(btnRefresh, "最新の情報に更新 (" + KeyLabel("Refresh") + ")");
    }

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
    private ContextMenuStrip? menu;
    private ToolTip? tip;
    private readonly System.Windows.Forms.Timer reloadTimer = new() { Interval = 500 };
    private readonly System.Windows.Forms.Timer filterTimer = new() { Interval = 150 };
    private readonly Dictionary<int, ListViewItem> rowCache = new();
    private HashSet<string> cutPaths = new(StringComparer.OrdinalIgnoreCase);
    private readonly System.Windows.Forms.Timer clipboardRetry = new() { Interval = 100 };
    private int clipboardAttempts;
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
    private bool InComputer => ComputerFolder.IsPath(CurrentPath);
    public string? WritableFolder => CurrentPath == "" || InZip || InComputer ? null : CurrentPath;

    /// <summary>
    /// true: 右クリックでエクスプローラーと同じ Windows 標準のメニューを出す。
    /// false: MyFiler 独自の軽いメニュー（Shift+右クリックで標準メニュー）。MainForm が設定する。
    /// </summary>
    public static bool UseExplorerMenu = true;

    /// <summary>Git・SVN などの状態マーク（アイコンオーバーレイ）を表示する。MainForm が設定する。</summary>
    public static bool ShowOverlays = true;

    // 状態マーク：名前 → システムイメージリスト上のマーク画像番号（マークなしは -1）。表示中フォルダーの分だけ持つ。
    private readonly Dictionary<string, int> overlays = new(StringComparer.OrdinalIgnoreCase);
    private readonly HashSet<string> overlayPending = new(StringComparer.OrdinalIgnoreCase);
    private readonly List<string> overlayBatch = new();
    private readonly System.Windows.Forms.Timer overlayTimer = new() { Interval = 3000 };
    private string overlayFolder = "";
    private int overlayToken;
    private bool overlayFlushScheduled;

    public FilePane()
    {
        IconCache.InitializeUiThread();
        SuspendLayout();
        navBar.SuspendLayout();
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
        var headers = new ColumnHeader[ColumnTitles.Length];
        for (int i = 0; i < ColumnTitles.Length; i++)
        {
            headers[i] = new ColumnHeader
            {
                Text = ColumnTitles[i],
                Width = LogicalToDeviceUnits(widths[i]),
                TextAlign = i == ColSize ? HorizontalAlignment.Right : HorizontalAlignment.Left,
            };
        }
        list.Columns.AddRange(headers);

        list.UserColumnWidthsChanged += (s, e) =>
        {
            if (applyingColumnWidths || !list.ColumnsReady) return;
            int dpi = NativeMethods.GetDpiForWindow(list.Handle);
            logicalColumnWidths = list.Columns.Cast<ColumnHeader>()
                .Select(c => Math.Clamp((int)Math.Round(c.Width * 96d / Math.Max(96, dpi)), 0, 5000)).ToArray();
            ColumnWidthsChanged?.Invoke((int[])logicalColumnWidths.Clone());
        };
        list.HandleCreated += (s, e) => QueueColumnWidthRestore();

        lblStatus.Height = Font.Height + LogicalToDeviceUnits(6);
        lblStatus.Padding = new Padding(LogicalToDeviceUnits(4), 0, 0, 0);

        // Dock は後に追加したものが外側になる
        Controls.Add(list);
        Controls.Add(navBar);
        Controls.Add(activeBar);
        Controls.Add(lblStatus);

        list.IsCutItem = index => !InZip && index >= 0 && index < view.Count &&
            view[index].LocationPath == null && cutPaths.Contains(Path.TrimEndingDirectorySeparator(view[index].FullPath));
        clipboardRetry.Tick += (s, e) => UpdateCutClipboard();
        list.RetrieveVirtualItem += OnRetrieveVirtualItem;
        list.SearchForVirtualItem += OnSearchForVirtualItem;
        list.ColumnClick += (s, e) => SetSort(e.Column, e.Column == SortColumn ? !SortAscending : true, refresh: true);
        list.ItemActivate += (s, e) => OpenSelected();
        list.BeforeLabelEdit += OnBeforeLabelEdit;
        list.AfterLabelEdit += OnAfterLabelEdit;
        list.SelectedIndexChanged += (s, e) => UpdateStatusSoon();
        list.VirtualItemsSelectionRangeChanged += (s, e) => UpdateStatusSoon();
        list.MouseDown += OnListMouseDown;
        list.ItemDrag += OnItemDrag;
        list.DragEnter += OnDragOver;
        list.DragOver += OnDragOver;
        list.DragLeave += (s, e) => SetDropHighlight(-1);
        list.DragDrop += OnDragDrop;

        txtAddress.KeyDown += OnAddressKeyDown;
        txtFilter.TextChanged += (s, e) =>
        {
            if (suppressFilter) return;
            filterTimer.Stop();
            filterTimer.Start();
        };
        filterTimer.Tick += (s, e) => { filterTimer.Stop(); BeginApplyView(); };
        txtFilter.KeyDown += OnFilterKeyDown;

        reloadTimer.Tick += (s, e) => { reloadTimer.Stop(); Reload(); };

        IconCache.Changed += OnIconsChanged;
        iconRedrawTimer.Tick += (s, e) => RedrawAfterIcons();
        overlayFlushTimer.Tick += (s, e) => FlushOverlays();
        // 状態マークの確認し直し（MyFiler が前面にあるときだけ。見えている行のみ）
        // マークが1つも無いフォルダー（Git・SVN の管理外）では定期確認しない。
        // 管理下になった場合はフォルダー監視の再読み込み・ウィンドウ切り替えで確認し直される。
        overlayTimer.Tick += (s, e) => { if (anyOverlay && Form.ActiveForm != null && Form.ActiveForm == FindForm()) RefreshOverlays(); };
        overlayTimer.Start();
        SetActive(false);
        UpdateButtons();
        UpdateHeaders();
        navBar.ResumeLayout(false);
        ResumeLayout(true);
    }

    // アイコン・種類名は拡張子ごとに少しずつ届くので、描き直しを短い間隔でまとめて1回にする
    // （大きなウィンドウでは一覧全体の描き直し1回が数十ミリ秒かかるため）
    private readonly System.Windows.Forms.Timer iconRedrawTimer = new() { Interval = 30 };

    private void OnIconsChanged()
    {
        if (IsDisposed || !IsHandleCreated) return;
        if (InvokeRequired)
        {
            try { BeginInvoke(OnIconsChanged); } catch (InvalidOperationException) { }
            return;
        }
        if (!iconRedrawTimer.Enabled) iconRedrawTimer.Start();
    }

    private void RedrawAfterIcons()
    {
        iconRedrawTimer.Stop();
        if (IsDisposed) return;
        rowCache.Clear();
        list.Invalidate();
    }

    public void SetColumnWidths(int[]? widths)
    {
        if (widths is { Length: 4 } && widths.All(w => w is >= 0 and <= 5000)) logicalColumnWidths = (int[])widths.Clone();
        ApplyColumnWidths();
        QueueColumnWidthRestore();
    }
    private void ApplyColumnWidths()
    {
        if (!list.IsHandleCreated || IsDisposed) return;
        int dpi = Math.Max(96, NativeMethods.GetDpiForWindow(list.Handle));
        applyingColumnWidths = true;
        try
        {
            for (int i = 0; i < list.Columns.Count; i++)
            {
                // 同じ幅の再設定でも見出しの描き直しが起きるので、変わるときだけ設定する
                int width = (int)Math.Round(logicalColumnWidths[i] * dpi / 96d);
                if (list.Columns[i].Width != width) list.Columns[i].Width = width;
            }
        }
        finally { applyingColumnWidths = false; }
    }
    private void QueueColumnWidthRestore()
    {
        if (columnRestorePending || !IsHandleCreated || IsDisposed) return;
        columnRestorePending = true;
        BeginInvoke(() =>
        {
            columnRestorePending = false;
            if (!IsDisposed) ApplyColumnWidths();
        });
    }
    protected override void OnHandleCreated(EventArgs e)
    {
        base.OnHandleCreated(e);
        AddClipboardFormatListener(Handle);
        BeginInvoke(() => { if (!IsDisposed) { clipboardAttempts = 0; UpdateCutClipboard(); } });
        QueueColumnWidthRestore();
    }
    [System.Runtime.InteropServices.DllImport("user32.dll")]
    private static extern bool AddClipboardFormatListener(IntPtr window);
    [System.Runtime.InteropServices.DllImport("user32.dll")]
    private static extern bool RemoveClipboardFormatListener(IntPtr window);

    protected override void OnHandleDestroyed(EventArgs e)
    {
        RemoveClipboardFormatListener(Handle);
        clipboardRetry.Stop();
        base.OnHandleDestroyed(e);
    }
    protected override void WndProc(ref Message m)
    {
        base.WndProc(ref m);
        if (m.Msg == 0x31d) { clipboardAttempts = 0; UpdateCutClipboard(); }
    }
    private void UpdateCutClipboard()
    {
        clipboardRetry.Stop();
        if (IsDisposed) return;
        if (!FileOps.TryGetClipboardFiles(out var clipboard))
        {
            if (++clipboardAttempts <= 10) clipboardRetry.Start();
            return;
        }
        var paths = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        if (clipboard.Cut)
            foreach (var path in clipboard.Files)
                try { paths.Add(Path.TrimEndingDirectorySeparator(Path.GetFullPath(path))); }
                catch (ArgumentException) { }
        if (cutPaths.SetEquals(paths)) return;
        cutPaths = paths;
        list.Invalidate();
    }

    protected override void OnDpiChangedAfterParent(EventArgs e)
    {
        base.OnDpiChangedAfterParent(e);
        QueueColumnWidthRestore();
    }

    protected override void OnFontChanged(EventArgs e)
    {
        base.OnFontChanged(e);
        if (lblStatus != null) lblStatus.Height = Font.Height + LogicalToDeviceUnits(6);
        foreach (var button in new[] { btnBack, btnForward, btnUp, btnRefresh })
            if (button != null) button.Width = Math.Max(LogicalToDeviceUnits(30), Font.Height + LogicalToDeviceUnits(12));
        rowCache?.Clear();
        if (list?.IsHandleCreated == true) list.Invalidate();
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
        b.MouseEnter += (s, e) => EnsureToolTips();
        return b;
    }

    // ================= 外部から呼ぶ操作 =================

    internal sealed class Session
    {
        public string Path = "", Filter = "";
        public string? Zip;
        public long Bytes, LastUse;
        public int Column, Top;
        public bool Ascending = true;
        public List<FileEntry>? Entries;
        public string[] Selected = [], Back = [], Forward = [];
        public long EstimatedBytes => Entries == null ? 0 : Bytes;
        public void DropData() => Entries = null;
    }
    private long entryBytes;
    private int navigationVersion, viewVersion;
    private CancellationTokenSource? viewCts;
    private Task viewTask = Task.CompletedTask;
    private static readonly SemaphoreSlim workSlots = new(2);
    private void BeginApplyView(ICollection<string>? names = null) => viewTask = ApplyViewAsync(names);
    public bool IsPaused => suspended;
    public bool UndoTextInput()
    {
        foreach (var text in new[] { txtAddress, txtFilter })
            if (text.Focused) { if (text.CanUndo) text.Undo(); return true; }
        return false;
    }
    public Session CaptureSession() => new()
    {
        Path = DisplayPath, Filter = txtFilter.Text, Column = SortColumn, Ascending = SortAscending,
        Top = list.VirtualListSize > 0 ? list.TopItem?.Index ?? 0 : 0,
        Entries = allEntries, Bytes = entryBytes, Zip = zipFile, LastUse = Environment.TickCount64, Selected = SelectedEntries().Select(x => x.SelectionKey).ToArray(),
        Back = backStack.ToArray(), Forward = forwardStack.ToArray(),
    };
    public void Pause()
    {
        suspended = true; navigationVersion++; viewVersion++;
        viewCts?.Cancel();
        loadCts?.Cancel(); StopWatcher(); filterTimer.Stop(); reloadTimer.Stop();
        folderSizeCts?.Cancel();                     // 裏に回ったタブのサイズ計算は中止
        driveSpaceVersion++; driveSpaceText = "";   // 別のタブの空き容量を出さない
    }
    public void RestoreSession(Session state)
    {
        Pause(); suspended = false; pendingStarted = true; pendingPath = state.Path;
        CurrentPath = state.Entries == null ? "" : state.Path;
        zipFile = state.Zip;
        entryBytes = state.Bytes;
        backStack.Clear(); backStack.AddRange(state.Back);
        forwardStack.Clear(); forwardStack.AddRange(state.Forward);
        SortColumn = state.Column; SortAscending = state.Ascending;
        suppressFilter = true; txtFilter.Text = state.Filter; suppressFilter = false;
        txtAddress.Text = ComputerFolder.DisplayPath(state.Path);
        // コピーしてから並べ替えるため、キャッシュ済み一覧を変更しない。
        allEntries = state.Entries ?? new(); sortDirty = false;
        bool readyPrefetch = DirectoryReader.HasReadyPrefetch(state.Path, showHidden);
        if (!readyPrefetch) ApplyView(state.Selected, state.Top);
        UpdateHeaders(); UpdateButtons();
        // 未表示のコントロールでも、非同期の継続をUIメッセージループへ確実に戻す。
        // 破棄・タブ変更後に残った復元要求は実行しない。
        _ = Handle;
        int restoreVersion = navigationVersion;
        if (readyPrefetch)
        {
            // 起動時の先読みが読み終わっているときは、その場で開いて最初の描画に間に合わせる
            // （先読みが無い・まだのとき、タブ切り替えなどは従来どおり後回しにする）
            _ = RestorePathAsync(state, navigationVersion + 1);
            return;
        }
        BeginInvoke(() =>
        {
            if (!IsDisposed && !suspended && restoreVersion == navigationVersion)
                _ = RestorePathAsync(state, navigationVersion + 1);
        });
    }
    private async Task RestorePathAsync(Session state, int version)
    {
        if (!await OpenPathAsync(state.Path, quiet: true))
        {
            if (version == navigationVersion && CurrentPath == "" && !IsDisposed && !suspended)
                await NavigateAsync(Home, quiet: true);
            return;
        }
        if (version != navigationVersion || IsDisposed) return;
        suppressFilter = true; txtFilter.Text = state.Filter; suppressFilter = false;
        await ApplyViewAsync(state.Selected, state.Top);
    }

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
        if (value) { Pause(); return; }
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
        // 起動時の読み込みが別の移動でキャンセルされた場合、その移動を邪魔しない。
        if (CurrentPath == "" && loadCts == null && !IsDisposed) await NavigateAsync(Home, quiet: true);
    }

    public void SetSort(int column, bool ascending, bool refresh = false)
    {
        SortColumn = Math.Clamp(column, 0, ColumnTitles.Length - 1);
        SortAscending = ascending;
        sortDirty = true;
        UpdateHeaders();
        if (refresh)
        {
            var sel = SelectedEntries().Select(x => x.SelectionKey).ToList();
            BeginApplyView(sel);
        }
    }

    public void FocusList()
    {
        list.Focus();
        if (list.VirtualListSize == 0) return;
        if (list.SelectedIndices.Count == 0) { list.SelectedIndices.Add(0); list.Items[0].Focused = true; }
        if (list.FocusedItem == null) list.Items[list.SelectedIndices[0]].Focused = true;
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
        var focusAtStart = NativeMethods.GetFocus();
        navigationVersion++;
        var prev = CurrentPath;
        bool ok = await LoadAsync(target, selectName == null ? null : new[] { selectName }, -1, quiet);
        if (ok && pushHistory && prev != "" && !FileOps.PathEquals(prev, target))
        {
            backStack.Add(prev);
            if (backStack.Count > 100) backStack.RemoveAt(0);
            forwardStack.Clear();
            UpdateButtons();
        }
        // ツリーやアドレス欄からの明示的な移動は、読込後に一覧でキー操作できるようにする。
        // 読込中に別の入力欄・ウィンドウへ移った場合や裏タブの復元ではフォーカスを奪わない。
        if (ok && !quiet && FindForm()?.ContainsFocus == true && NativeMethods.GetFocus() == focusAtStart)
            FocusList();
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
        if (renameEntry != null)
        {
            // 名前の編集中に読み込み直すと編集が閉じてしまうので、編集が終わるまで待つ
            reloadTimer.Stop();
            reloadTimer.Start();
            return;
        }
        var sel = SelectedEntries().Select(x => x.SelectionKey).ToList();
        int top = list.VirtualListSize > 0 ? (list.TopItem?.Index ?? 0) : 0;
        _ = LoadAsync(CurrentPath, sel, top, quiet: true);
    }

    // ================= 読み込み =================

    private async Task<bool> LoadAsync(string path, ICollection<string>? select, int topIndex, bool quiet)
    {
        loadCts?.Cancel();
        var cts = new CancellationTokenSource();
        loadCts = cts;
        int version = navigationVersion;
        bool hidden = showHidden;
        int sortColumn = SortColumn;
        bool sortAscending = SortAscending;
        lblStatus.Text = "読み込み中...";

        (List<FileEntry> Entries, string? Zip, long Bytes) loaded;
        try
        {
            // 起動時の先読み（Program.Main）が終わっていれば、待たずにそのまま使う。
            // 最初の描画に一覧の中身を間に合わせ、「空の一覧を描いてから中身を描き直す」を省く。
            var prefetched = DirectoryReader.TakePrefetched(path, hidden);
            if (prefetched is { IsCompletedSuccessfully: true }) loaded = Prepare(prefetched.Result, null);
            else
            {
                await workSlots.WaitAsync(cts.Token);
                try { loaded = await Task.Run(() =>
                {
                    if (prefetched != null) return Prepare(prefetched.GetAwaiter().GetResult(), null);
                    if (ZipSupport.TrySplit(path, out var zip, out var inner))
                        return Prepare(ZipSupport.Enumerate(zip, inner, cts.Token), zip);
                    return Prepare(DirectoryReader.Read(path, hidden, cts.Token), null);
                }, cts.Token); } finally { workSlots.Release(); }
            }

            (List<FileEntry>, string?, long) Prepare(List<FileEntry> entries, string? archive)
            {
                // Shell の種類名取得を伴わないソートは UI を止めずに実行。
                if (sortColumn != ColType)
                    entries.Sort((a, b) => CompareEntries(a, b, sortColumn, sortAscending));
                cts.Token.ThrowIfCancellationRequested();
                return (entries, archive, entries.Sum(x => 96L + x.Name.Length * 2L));
            }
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
        if (cts.IsCancellationRequested || IsDisposed || version != navigationVersion || suspended) return false;

        bool changed = !FileOps.PathEquals(CurrentPath, path);
        CurrentPath = path;
        zipFile = loaded.Zip;
        allEntries = loaded.Entries;
        entryBytes = loaded.Bytes;
        sortDirty = sortColumn == ColType || sortColumn != SortColumn || sortAscending != SortAscending;
        pendingPath = null;
        if (changed)
        {
            suppressFilter = true;
            txtFilter.Text = "";
            suppressFilter = false;
            StopWatcher();
            folderSizeCts?.Cancel(); // 前のフォルダーのサイズ計算は中止
        }
        txtAddress.Text = ComputerFolder.DisplayPath(path);
        await ApplyViewAsync(select, topIndex, scrollToTop: changed);
        if (version != navigationVersion || IsDisposed) return false;
        if (zipFile == null && watcher == null) ScheduleWatcher(path, version);
        UpdateButtons();
        RefreshDriveSpace(forceRead: !changed);
        if (changed) PathChanged?.Invoke(this, EventArgs.Empty);
        else RefreshOverlays(); // 同じフォルダーの再読み込み（ファイル変更時など）は状態マークも確認し直す
        return true;
    }

    private void ScheduleWatcher(string path, int version)
    {
        if (IsHandleCreated)
        {
            BeginInvoke(() =>
            {
                if (!IsDisposed && !suspended && version == navigationVersion && zipFile == null &&
                    watcher == null && FileOps.PathEquals(CurrentPath, path))
                    StartWatcher(path);
            });
        }
        else StartWatcher(path);
    }

    private void StopWatcher()
    {
        watcher?.Dispose();
        watcher = null;
    }

    private void StartWatcher(string path)
    {
        StopWatcher();
        if (ComputerFolder.IsPath(path)) return;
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
        viewVersion++;
        viewCts?.Cancel();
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

        PublishView(selectNames, topIndex, scrollToTop);
    }

    private async Task ApplyViewAsync(ICollection<string>? selectNames = null, int topIndex = -1, bool scrollToTop = false)
    {
        filterTimer.Stop();
        int request = ++viewVersion;
        var source = allEntries;
        int column = SortColumn; bool ascending = SortAscending, sort = sortDirty;
        string filter = txtFilter.Text.Trim();
        viewCts?.Cancel();
        if (!sort && filter.Length == 0)
        {
            // 並べ替えも絞り込みも不要なら別スレッドに渡す仕事が無いので、待たずにそのまま反映する
            // （別スレッドとの往復の分だけ表示が遅れるのを避ける）
            viewCts = null;
            if (IsDisposed || suspended) return;
            sortDirty = false; view = source; rowCache.Clear();
            PublishView(selectNames, topIndex, scrollToTop);
            return;
        }
        using var cancellation = new CancellationTokenSource();
        viewCts = cancellation;
        var token = cancellation.Token;
        try
        {
        await workSlots.WaitAsync(token);
        (List<FileEntry> ordered, List<FileEntry> filtered) result;
        try { result = await Task.Run(() =>
        {
            var ordered = sort ? new List<FileEntry>(source) : source;
            if (sort) ordered.Sort((a, b) => { token.ThrowIfCancellationRequested(); return CompareEntries(a, b, column, ascending); });
            var matcher = filter.Length == 0 ? null : BuildMatcher(filter);
            var filtered = matcher == null ? ordered : ordered.Where(x => { token.ThrowIfCancellationRequested(); return matcher(x.Name); }).ToList();
            return (ordered, filtered);
        }, token); } finally { workSlots.Release(); }
        if (IsDisposed || suspended || request != viewVersion || source != allEntries) return;
        allEntries = result.ordered; view = result.filtered; sortDirty = false; rowCache.Clear();
        PublishView(selectNames, topIndex, scrollToTop);
        }
        catch (Exception) when (token.IsCancellationRequested) { }
        catch (Exception ex) { Program.Log(ex); if (!IsDisposed && request == viewVersion) lblStatus.Text = "表示の更新に失敗しました。F5で再読み込みできます。"; }
        finally { if (viewCts == cancellation) viewCts = null; }
    }

    private void PublishView(ICollection<string>? selectNames, int topIndex, bool scrollToTop)
    {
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
                    if (!set.Contains(view[i].SelectionKey)) continue;
                    list.SelectedIndices.Add(i);
                    if (first < 0) first = i;
                }
                if (first >= 0) list.Items[first].Focused = true;
            }
            if (view.Count > 0)
            {
                if (first < 0)
                {
                    first = 0;
                    list.SelectedIndices.Add(0);
                    list.Items[0].Focused = true;
                }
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
        if (a.CanNavigate != b.CanNavigate) return a.CanNavigate ? -1 : 1; // フォルダーは常に先頭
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
        {
            // 見出しの書き換えは列情報ごと更新され描き直しが起きるので、文字が変わる列だけ書き換える
            var text = ColumnTitles[i] + (i == SortColumn ? (SortAscending ? " ▲" : " ▼") : "");
            if (list.Columns[i].Text != text) list.Columns[i].Text = text;
        }
    }

    private void OnRetrieveVirtualItem(object? sender, RetrieveVirtualItemEventArgs e)
    {
        if (e.ItemIndex < 0 || e.ItemIndex >= view.Count)
        {
            e.Item = new ListViewItem(new[] { "", "", "", "" });
            return;
        }
        var f = view[e.ItemIndex];
        int overlay = OverlayFor(f);
        if (rowCache.TryGetValue(e.ItemIndex, out var cached))
        {
            e.Item = cached;
            return;
        }
        var item = new ListViewItem(f.Name, IconCache.WithOverlay(IconCache.ForEntry(f), overlay));
        item.SubItems.Add(f.LocationPath == null ? f.Modified.ToString("yyyy/MM/dd HH:mm") : "");
        item.SubItems.Add(IconCache.TypeName(f));
        item.SubItems.Add(f.LocationPath != null ? "" : f.IsDir ? (FolderSize(f) is long folderSize ? Format.ColumnSize(folderSize) : "") : Format.ColumnSize(f.Size));
        if (f.IsHidden) item.ForeColor = SystemColors.GrayText;
        e.Item = item;
        // 再描画による行・文字列の再生成を減らし、巨大一覧でも保持数は固定上限。
        if (rowCache.Count >= 256) rowCache.Clear();
        rowCache[e.ItemIndex] = item;
    }

    // ================= 状態マーク（Git・SVN 等のアイコンオーバーレイ） =================

    /// <summary>描画する行の状態マーク。まだ分からなければ問い合わせを予約して -1（マークなし）を返す。</summary>
    private int OverlayFor(FileEntry f)
    {
        if (!ShowOverlays || zipFile != null || CurrentPath == "" || f.LocationPath != null) return -1;
        if (!FileOps.PathEquals(overlayFolder, CurrentPath)) ResetOverlays();
        if (overlays.TryGetValue(f.Name, out var icon)) return icon;
        QueueOverlay(f.Name);
        return -1;
    }

    private bool anyOverlay; // 表示中のフォルダーにマーク付きの項目が1つでもあるか

    private void ResetOverlays()
    {
        overlayToken++;
        anyOverlay = false;
        overlays.Clear();
        overlayPending.Clear();
        overlayBatch.Clear();
        overlayFolder = CurrentPath;
    }

    private void QueueOverlay(string name)
    {
        if (!overlayPending.Add(name)) return;
        overlayBatch.Add(name);
        if (overlayFlushScheduled || !IsHandleCreated) return;
        overlayFlushScheduled = true;
        // 描画で必要になった行をまとめて問い合わせる。フォルダーを開いた直後の描画が終わってから始め、
        // 移動直後の忙しい時間に判定処理（他社製）と画面の処理が取り合わないようにする。
        overlayFlushTimer.Start();
    }

    private readonly System.Windows.Forms.Timer overlayFlushTimer = new() { Interval = 60 };

    private void FlushOverlays()
    {
        overlayFlushTimer.Stop();
        overlayFlushScheduled = false;
        if (overlayBatch.Count == 0) return;
        var names = overlayBatch.ToArray();
        overlayBatch.Clear();
        if (!ShowOverlays || zipFile != null || CurrentPath == "" || suspended || IsDisposed)
        {
            foreach (var n in names) overlayPending.Remove(n);
            return;
        }
        int token = overlayToken;
        OverlayService.Query(overlayFolder, names,
            () => Volatile.Read(ref overlayToken) == token && !IsDisposed,
            results =>
            {
                if (IsDisposed || !IsHandleCreated) return;
                try { BeginInvoke(() => ApplyOverlays(token, names, results)); }
                catch (InvalidOperationException) { /* 終了中 */ }
            });
    }

    private void ApplyOverlays(int token, string[] names, List<(string Name, int Icon)>? results)
    {
        if (token != overlayToken || IsDisposed) return;
        foreach (var n in names) overlayPending.Remove(n);
        if (results == null) return; // 処理されなかった分は、次に描画されたときに問い合わせ直す
        HashSet<string>? changed = null;
        foreach (var (name, icon) in results)
        {
            if (icon > 0) anyOverlay = true;
            bool known = overlays.TryGetValue(name, out var old);
            if (known && old == icon) continue;
            overlays[name] = icon;
            if (known || icon > 0) (changed ??= new(StringComparer.OrdinalIgnoreCase)).Add(name);
        }
        // 見た目が変わった行だけ作り直して描き直す
        // （大きなウィンドウでは一覧全体の描き直しが重いため、全体は描き直さない）
        if (changed != null) RedrawRows(changed);
    }

    /// <summary>名前が names に含まれる行の表示を作り直す（見えている行だけ描き直す）。</summary>
    private void RedrawRows(HashSet<string> names)
    {
        foreach (var index in rowCache.Keys.Where(i => i < view.Count && names.Contains(view[i].Name)).ToList())
            rowCache.Remove(index);
        if (!list.IsHandleCreated || view.Count == 0) return;
        int top = Math.Clamp(list.TopItem?.Index ?? 0, 0, view.Count - 1);
        int rowHeight = Math.Max(1, list.GetItemRect(top).Height);
        int end = Math.Min(view.Count - 1, top + list.ClientSize.Height / rowHeight + 1);
        for (int i = top; i <= end; i++)
            if (names.Contains(view[i].Name)) list.RedrawItems(i, i, invalidateOnly: true);
    }

    /// <summary>見えている行の状態マークを確認し直す（コミット後などの変化を反映）。</summary>
    public void RefreshOverlays()
    {
        if (!ShowOverlays || suspended || zipFile != null || CurrentPath == "" || view.Count == 0 || !IsHandleCreated || !Visible) return;
        if (!FileOps.PathEquals(overlayFolder, CurrentPath))
        {
            ResetOverlays();
            list.Invalidate();
            return;
        }
        try
        {
            int top = Math.Clamp(list.TopItem?.Index ?? 0, 0, view.Count - 1);
            int rowHeight = Math.Max(1, list.GetItemRect(top).Height);
            int end = Math.Min(view.Count, top + list.ClientSize.Height / rowHeight + 2);
            for (int i = top; i < end; i++)
                if (view[i].LocationPath == null) QueueOverlay(view[i].Name);
        }
        catch (Exception ex) { Program.Log(ex); }
    }

    /// <summary>表示メニューで状態マークのオン・オフを切り替えたとき。</summary>
    public void OnOverlaySettingChanged()
    {
        ResetOverlays();
        rowCache.Clear();
        list.Invalidate();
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

    private List<FileEntry> SelectedFileOperationEntries() =>
        SelectedEntries().Where(e => e.LocationPath == null).ToList();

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
                if (i < view.Count && !view[i].CanNavigate) size += view[i].Size;
            s += $"    {selCount:N0} 個選択    {Format.Size(size)}";
        }
        if (driveSpaceText != "") s += "    " + driveSpaceText;
        lblStatus.Text = s;
    }

    // ================= ドライブの空き容量（ステータス欄） =================

    private string driveSpaceText = "";
    private int driveSpaceVersion;

    /// <summary>表示中のフォルダーがあるドライブの空き容量を、別スレッドで取得してステータス欄に出す。</summary>
    private async void RefreshDriveSpace(bool forceRead)
    {
        int version = ++driveSpaceVersion;
        var path = zipFile ?? CurrentPath;
        if (path == "" || InComputer)
        {
            driveSpaceText = "";
            UpdateStatusSoon();
            return;
        }
        if (forceRead) DriveSpace.Invalidate(path); // ファイルが増減した後は読み直す
        var space = await DriveSpace.GetAsync(path);
        if (version != driveSpaceVersion || IsDisposed) return;
        var text = space == null ? "" : DriveSpace.Describe(space.Value);
        if (text == driveSpaceText) return;
        driveSpaceText = text;
        UpdateStatusSoon();
    }

    // ================= フォルダーのサイズ（求めたときだけ計算） =================

    private readonly Dictionary<string, long> folderSizes = new(StringComparer.OrdinalIgnoreCase);
    private string folderSizeFolder = "";
    private CancellationTokenSource? folderSizeCts;

    /// <summary>計算済みのフォルダーのサイズ（このフォルダーで計算したものだけ）。</summary>
    private long? FolderSize(FileEntry f) =>
        f.IsDir && FileOps.PathEquals(folderSizeFolder, CurrentPath) && folderSizes.TryGetValue(f.Name, out var size) ? size : null;

    /// <summary>
    /// 選択中のフォルダー（何も選んでいなければ表示中のフォルダー全体）のサイズを、別スレッドで計算する。
    /// 結果は「サイズ」列とステータス欄に出す。別のフォルダーへ移ると中止する。
    /// </summary>
    private async void CalculateFolderSizes()
    {
        if (WritableFolder == null) return;
        var sel = SelectedEntries();
        bool wholeFolder = sel.Count == 0;
        var targets = wholeFolder
            ? new List<(string Name, string Path)> { ("", CurrentPath) }
            : sel.Where(e => e.IsDir && e.LocationPath == null).Select(e => (e.Name, e.FullPath)).ToList();
        if (targets.Count == 0) return;

        folderSizeCts?.Cancel();
        var cts = new CancellationTokenSource();
        folderSizeCts = cts;
        var folder = CurrentPath;
        var progress = new Progress<(long Bytes, long Files)>(p =>
        {
            if (!cts.IsCancellationRequested) lblStatus.Text = $"サイズを計算中… {Format.Size(p.Bytes)}（{p.Files:N0} 個のファイル）";
        });
        try
        {
            var result = await Task.Run(() => SumSizes(targets, progress, cts.Token), cts.Token);
            if (cts.IsCancellationRequested || IsDisposed || !FileOps.PathEquals(folder, CurrentPath)) return;
            if (!FileOps.PathEquals(folderSizeFolder, folder)) { folderSizes.Clear(); folderSizeFolder = folder; }
            foreach (var (name, bytes) in result.Each) if (name != "") folderSizes[name] = bytes;
            rowCache.Clear();
            list.Invalidate();
            string what = wholeFolder ? "このフォルダー" : targets.Count == 1 ? targets[0].Name : $"{targets.Count} 個のフォルダー";
            lblStatus.Text = $"{what} のサイズ: {Format.Size(result.Bytes)}（{result.Files:N0} 個のファイル）";
        }
        catch (OperationCanceledException) { }
        catch (Exception ex)
        {
            Program.Log(ex);
            if (!IsDisposed) lblStatus.Text = "サイズを計算できませんでした: " + ex.Message;
        }
        finally
        {
            if (folderSizeCts == cts) folderSizeCts = null;
            cts.Dispose();
        }
    }

    private static (List<(string Name, long Bytes)> Each, long Bytes, long Files) SumSizes(
        List<(string Name, string Path)> targets, IProgress<(long, long)> progress, CancellationToken token)
    {
        var each = new List<(string, long)>(targets.Count);
        long bytes = 0, files = 0;
        var reported = System.Diagnostics.Stopwatch.StartNew();
        var options = new EnumerationOptions { RecurseSubdirectories = true, IgnoreInaccessible = true, AttributesToSkip = 0 };
        foreach (var (name, path) in targets)
        {
            long one = 0;
            // 長さだけを読む（FileInfo を作らない）。ジャンクション等の先はたどらない（二重計上・無限ループ防止）
            var entries = new System.IO.Enumeration.FileSystemEnumerable<long>(path,
                (ref System.IO.Enumeration.FileSystemEntry e) => e.IsDirectory ? -1 : e.Length, options)
            {
                ShouldRecursePredicate = (ref System.IO.Enumeration.FileSystemEntry e) => (e.Attributes & FileAttributes.ReparsePoint) == 0,
            };
            foreach (var length in entries)
            {
                token.ThrowIfCancellationRequested();
                if (length < 0) continue;
                one += length;
                bytes += length;
                files++;
                if (reported.ElapsedMilliseconds >= 200)
                {
                    progress.Report((bytes, files));
                    reported.Restart();
                }
            }
            each.Add((name, one));
        }
        return (each, bytes, files);
    }

    private void UpdateButtons()
    {
        btnBack.Enabled = backStack.Count > 0;
        btnForward.Enabled = forwardStack.Count > 0;
        btnUp.Enabled = ParentLocation() != null;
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
        var parent = ParentLocation();
        if (parent == null) return;
        // 上に移動したら、元いた項目を選択する。
        var selection = InComputer || ComputerFolder.IsPath(parent)
            ? CurrentPath
            : Path.GetFileName(CurrentPath.TrimEnd('\\'));
        _ = NavigateAsync(parent, selectName: selection);
    }

    private string? ParentLocation()
    {
        if (CurrentPath == "") return null;
        if (InComputer) return ComputerFolder.Desktop;
        if (CurrentPath.Length == 3 && CurrentPath[1] == ':' && CurrentPath[2] == '\\') return ComputerFolder.Path;
        return Path.GetDirectoryName(CurrentPath);
    }

    private string NormalizePath(string input)
    {
        var p = Environment.ExpandEnvironmentVariables(input.Trim().Trim('"'));
        if (ComputerFolder.IsPath(p) || (InComputer && p == ComputerFolder.Name)) return ComputerFolder.Path;
        if (p.Length == 2 && p[1] == ':') p += "\\";
        if (!Path.IsPathFullyQualified(p) && CurrentPath != "" && !InComputer) p = Path.Combine(CurrentPath, p);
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
            txtAddress.Text = ComputerFolder.DisplayPath(CurrentPath);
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
            if (allEntries.Count <= 2048) ApplyView(); else BeginApplyView();
            FocusList();
        }
        else if (e.KeyCode is Keys.Enter or Keys.Down)
        {
            e.SuppressKeyPress = true;
            if (filterTimer.Enabled) { if (allEntries.Count <= 2048) ApplyView(); else BeginApplyView(); }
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

    private void OpenSelected() => OpenEntries(SelectedEntries());

    private async void OpenEntries(List<FileEntry> sel)
    {
        if (sel.Count == 0) return;
        if (sel.Count == 1 || sel.All(x => x.CanNavigate))
        {
            var e = sel[0];
            if (e.CanNavigate) { Navigate(e.FullPath); return; }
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
        var files = sel.Where(x => !x.CanNavigate).ToList();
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
        var sel = SelectedFileOperationEntries();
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
        if (RejectInZip("貼り付け") || WritableFolder is not { } folder) return;
        var (files, cut) = FileOps.GetClipboardFiles();
        if (files.Length == 0) return;
        bool ok = cut ? FileOps.Move(Owner, files, folder) : FileOps.Copy(Owner, files, folder);
        if (ok && cut) Clipboard.Clear();
        ReloadAndSelect(files.Select(Path.GetFileName).OfType<string>().ToList());
    }

    private void DeleteSelected(bool permanent)
    {
        if (RejectInZip("削除")) return;
        var paths = SelectedFileOperationEntries().Select(e => e.FullPath).ToList();
        if (paths.Count == 0) return;
        int idx = list.SelectedIndices.Count > 0 ? list.SelectedIndices[0] : 0;
        if (!FileOps.Delete(Owner, paths, permanent)) { Reload(); return; }
        // 削除後は近くの項目を選択しておく
        var next = view.Skip(idx).Concat(view.Take(idx).Reverse())
            .FirstOrDefault(e => !paths.Contains(e.FullPath, StringComparer.OrdinalIgnoreCase));
        ReloadAndSelect(next == null ? null : new List<string> { next.SelectionKey });
    }

    // ---------- 名前の変更（一覧上でそのまま編集） ----------
    private FileEntry? renameEntry; // 編集中の項目（編集していなければ null）

    /// <summary>選択中の1項目の名前を、一覧上でそのまま編集し始める（F2・右クリックの「名前の変更」）。</summary>
    private void RenameSelected()
    {
        if (RejectInZip("名前の変更")) return;
        if (list.SelectedIndices.Count != 1 || !list.IsHandleCreated) return;
        int index = list.SelectedIndices[0];
        if (index < 0 || index >= view.Count || view[index].LocationPath != null) return;
        renameEntry = view[index];
        list.EnsureVisible(index);
        // 操作で始めたときだけ編集できるようにする（クリックしただけで編集状態になる誤操作を防ぐ）
        list.LabelEdit = true;
        list.Items[index].BeginEdit();
    }

    private void OnBeforeLabelEdit(object? sender, LabelEditEventArgs e)
    {
        var entry = renameEntry;
        if (entry == null || e.Item < 0 || e.Item >= view.Count || view[e.Item] != entry)
        {
            e.CancelEdit = true;
            list.LabelEdit = false;
            renameEntry = null;
            return;
        }
        // エクスプローラーと同じく、拡張子より前を選んだ状態で始める
        int length = entry.IsDir ? entry.Name.Length : Path.GetFileNameWithoutExtension(entry.Name).Length;
        if (length == 0) length = entry.Name.Length;
        BeginInvoke(() =>
        {
            var edit = NativeMethods.SendMessage(list.Handle, NativeMethods.LVM_GETEDITCONTROL, IntPtr.Zero, IntPtr.Zero);
            if (edit != IntPtr.Zero) NativeMethods.SendMessage(edit, NativeMethods.EM_SETSEL, IntPtr.Zero, length);
        });
    }

    private void OnAfterLabelEdit(object? sender, LabelEditEventArgs e)
    {
        // 仮想一覧なので一覧の文字は書き換えない（名前を変えたら読み込み直して反映する）
        e.CancelEdit = true;
        list.LabelEdit = false;
        var entry = renameEntry;
        renameEntry = null;
        if (entry == null || e.Label == null) return; // Esc で取り消し
        var newName = e.Label.Trim();
        // 編集欄が閉じてから実行する（エラー表示や再読み込みが編集の後始末とぶつからないように）
        BeginInvoke(() => CommitRename(entry, newName));
    }

    private void CommitRename(FileEntry entry, string newName)
    {
        if (string.IsNullOrEmpty(newName) || newName == entry.Name) return;
        if (newName.IndexOfAny(Path.GetInvalidFileNameChars()) >= 0)
        {
            ShowError("ファイル名に次の文字は使えません:\n\\ / : * ? \" < > |");
            return;
        }
        if (FileOps.Rename(Owner, entry.FullPath, newName)) ReloadAndSelect(new List<string> { newName });
    }

    private void NewFolder()
    {
        if (RejectInZip("フォルダーの作成") || WritableFolder == null) return;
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
            UndoHistory.RecordCreatedFolder(path);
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
            UndoHistory.RecordCreatedFolder(dest);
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
        var selected = SelectedEntries();
        var paths = selected.Where(e => !e.IsComputer).Select(e => e.FullPath).ToList();
        if (selected.Count == 0 && CurrentPath != "" && !InComputer) paths.Add(CurrentPath);
        if (paths.Count == 0) return;
        Clipboard.SetText(string.Join("\r\n", paths));
        lblStatus.Text = "パスをコピーしました";
    }

    private void ShowProperties()
    {
        if (InZip) { FileOps.ShowProperties(Owner, zipFile!); return; }
        var path = SelectedEntries().FirstOrDefault()?.FullPath ?? CurrentPath;
        if (path != "") FileOps.ShowProperties(Owner, path);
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
        var sel = SelectedFileOperationEntries();
        if (other == null || sel.Count == 0) return;
        if (other.InZip)
        {
            lblStatus.Text = "ZIP の中へはコピーできません（読み取り専用）";
            return;
        }
        if (other.WritableFolder is not { } destination) return;
        List<string> paths;
        if (InZip)
        {
            if (move) { RejectInZip("移動"); return; }
            var x = await ExtractToTempAsync(sel);
            if (x == null) return;
            paths = x;
        }
        else paths = sel.Select(e => e.FullPath).ToList();
        if (move) FileOps.Move(Owner, paths, destination);
        else FileOps.Copy(Owner, paths, destination);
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
        var item = keyboard
            ? list.FocusedItem ?? (list.SelectedIndices.Count > 0 ? list.Items[list.SelectedIndices[0]] : null)
            : list.HitTest(list.PointToClient(screenPos)).Item;
        bool extended = shift && !keyboard;
        var entry = item != null && item.Index >= 0 && item.Index < view.Count ? view[item.Index] : null;
        if (entry?.LocationPath is { } location)
        {
            if (!ShellContextMenu.Show(Owner, CurrentPath, [location], screenPos, extended, [],
                verb => InterceptShellOpen(verb, [entry])))
            {
                EnsureMenu().Show(list, list.PointToClient(screenPos));
            }
            return;
        }
        bool hasSelection = list.SelectedIndices.Count > 0;
        // ZIP の中は Windows のメニューが使えないので、常に MyFiler のメニュー
        if (!InZip && CurrentPath != "" && (UseExplorerMenu || (shift && hasSelection)))
        {
            if (ShowExplorerMenu(screenPos, extended)) return;
        }
        EnsureMenu().Show(list, list.PointToClient(screenPos));
    }

    private ContextMenuStrip EnsureMenu()
    {
        if (menu == null)
        {
            menu = new ContextMenuStrip();
            menu.Opening += OnMenuOpening;
        }
        return menu;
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
        if (InComputer) return ShellContextMenu.Show(Owner, CurrentPath, [], screenPos, extended, [], null);
        var sel = SelectedFileOperationEntries();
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
        switch (verb.ToLowerInvariant())
        {
            case "copy": CopySelected(false); return true;
            case "cut": CopySelected(true); return true;
            case "paste": Paste(); return true;
            case "delete": DeleteSelected((ModifierKeys & Keys.Shift) != 0); return true;
            case "undo": UndoFileOperation?.Invoke(); return true;
            case "rename":
                RenameSelected();
                return true;
            default:
                return InterceptShellOpen(verb, sel);
        }
    }

    private bool InterceptShellOpen(string verb, List<FileEntry> sel)
    {
        static bool Enterable(FileEntry e) => e.CanNavigate || ZipSupport.IsZip(e.Name);

        switch (verb.ToLowerInvariant())
        {
            case "open":
            case "explore":
            case "myfiler":
                // フォルダー・ZIP・フォルダーへのショートカットは、このタブ内で開く
                if (sel.Count == 1 && (Enterable(sel[0]) || sel[0].Ext.Equals(".lnk", StringComparison.OrdinalIgnoreCase)))
                {
                    OpenEntries(sel);
                    return true;
                }
                if (sel.Count > 1 && sel.All(Enterable))
                {
                    foreach (var e in sel) OpenInNewTab?.Invoke(e.FullPath);
                    return true;
                }
                return false;
            case "opennewwindow":
            case "opennewprocess":
                var windows = sel.Where(Enterable).ToList();
                if (windows.Count == 0) return false;
                foreach (var e in windows) OpenInNewWindow?.Invoke(e.FullPath);
                return true;
            case "opennewtab":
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
        var x = new List<ShellContextMenu.MenuExtra>
        { new(UndoHistory.Description + "\t" + KeyLabel("Undo"), () => UndoFileOperation?.Invoke(), UndoHistory.CanUndo) };
        var other = GetOtherPane?.Invoke();
        var single = sel.Count == 1 ? sel[0] : null;
        if (single != null && (single.IsDir || ZipSupport.IsZip(single.Name)))
        {
            x.Add(new("新しいタブで開く", () => OpenInNewTab?.Invoke(single.FullPath)));
            x.Add(new("新しいウィンドウで開く", () => OpenInNewWindow?.Invoke(single.FullPath)));
            if (other != null) x.Add(new("もう一方のペインで開く", () => other.Navigate(single.FullPath)));
        }
        if (sel.Count == 0)
        {
            var here = CurrentPath;
            x.Add(new("このフォルダーを新しいタブで開く", () => OpenInNewTab?.Invoke(here)));
            x.Add(new("新しいウィンドウで開く", () => OpenInNewWindow?.Invoke(here)));
            if (other != null) x.Add(new("このフォルダーをもう一方のペインで開く", () => other.Navigate(here)));
        }
        if (sel.Count > 0 && other?.WritableFolder != null)
        {
            x.Add(new("もう一方のペインへコピー", () => TransferToOther(false)));
            x.Add(new("もう一方のペインへ移動", () => TransferToOther(true)));
        }
        if (single != null && ZipSupport.IsZip(single.Name))
            x.Add(new("フォルダーに展開", () => ExtractZipToFolder(single)));
        if (x.Count > 0) x.Add(ShellContextMenu.MenuExtra.Separator);
        x.Add(new("パスをコピー\t" + KeyLabel("CopyPaths"), CopyPaths));
        if (sel.Count == 0 || sel.Any(e => e.IsDir))
            x.Add(new(sel.Count == 0 ? "このフォルダーのサイズを計算" : "フォルダーのサイズを計算", CalculateFolderSizes));
        var favTarget = single is { IsDir: true } ? single.FullPath : CurrentPath;
        x.Add(new("お気に入りに追加", () => AddFavorite?.Invoke(favTarget)));
        if (sel.Count == 0)
        {
            x.Add(new("新しいフォルダー（名前を付けて作成）\t" + KeyLabel("NewFolder"), NewFolder));
            x.Add(new("最新の情報に更新\t" + KeyLabel("Refresh"), Reload));
        }
        return x;
    }

    private void ShowError(string message) =>
        MessageBox.Show(Owner, message, "MyFiler", MessageBoxButtons.OK, MessageBoxIcon.Warning);

    // ================= 右クリックメニュー =================

    private void OnMenuOpening(object? sender, CancelEventArgs e)
    {
        if (menu == null) return;
        // MyFiler 独自のメニュー（ZIP の中、または標準メニューをオフにしているとき）
        var sel = SelectedEntries();
        menu.Items.Clear();
        if (InComputer || sel is [{ IsComputer: true }])
        {
            if (sel.Count > 0) Add("開く", OpenSelected, "Enter");
            Add("最新の情報に更新", Reload, KeyLabel("Refresh"));
            Add("プロパティ", ShowProperties, KeyLabel("Properties"));
            e.Cancel = false;
            return;
        }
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
                Add("新しいウィンドウで開く", () => OpenInNewWindow?.Invoke(single!.FullPath));
                if (other != null) Add("もう一方のペインで開く", () => other.Navigate(single!.FullPath));
            }
            if (!zip && single != null && ZipSupport.IsZip(single.Name))
            {
                Add("フォルダーに展開", () => ExtractZipToFolder(single));
                Add("関連付けられたアプリで開く", () => FileOps.Open(Owner, single.FullPath));
            }
            menu.Items.Add(new ToolStripSeparator());
            if (!zip) Add("切り取り", () => CopySelected(true), KeyLabel("Cut"));
            Add("コピー", () => CopySelected(false), KeyLabel("Copy"));
        }
        if (!has) Add("新しいウィンドウで開く", () => OpenInNewWindow?.Invoke(CurrentPath));
        if (!zip) Add("貼り付け", Paste, KeyLabel("Paste")).Enabled = canPaste;
        if (has && other?.WritableFolder != null)
        {
            menu.Items.Add(new ToolStripSeparator());
            Add(zip ? "もう一方のペインへ展開" : "もう一方のペインへコピー", () => TransferToOther(false));
            if (!zip) Add("もう一方のペインへ移動", () => TransferToOther(true));
        }
        if (has && !zip)
        {
            menu.Items.Add(new ToolStripSeparator());
            Add("削除（ごみ箱へ）", () => DeleteSelected(false), KeyLabel("Delete"));
            Add("名前の変更", RenameSelected, KeyLabel("Rename")).Enabled = sel.Count == 1;
        }
        menu.Items.Add(new ToolStripSeparator());
        Add("パスをコピー", CopyPaths, KeyLabel("CopyPaths"));
        if (!zip && (!has || sel.Any(x => x.IsDir)))
            Add(has ? "フォルダーのサイズを計算" : "このフォルダーのサイズを計算", CalculateFolderSizes);
        if (!zip)
        {
            Add("新しいフォルダー", NewFolder, KeyLabel("NewFolder"));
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
        Add(zip ? "プロパティ（ZIP ファイル）" : "プロパティ", ShowProperties, KeyLabel("Properties"));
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
                    if (f.CanNavigate || (!InZip && ZipSupport.IsZip(f.Name))) OpenInNewTab?.Invoke(f.FullPath);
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
        var sel = SelectedFileOperationEntries();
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
        if (hit.Item != null && hit.Item.Index < view.Count)
        {
            var entry = view[hit.Item.Index];
            if (entry.IsComputer) return (null, -1);
            if (entry.IsDir) return (entry.FullPath, hit.Item.Index);
        }
        return (WritableFolder, -1);
    }

    private void OnDragOver(object? sender, DragEventArgs e)
    {
        if (DropRules.Files(e.Data) is not { } sources)
        {
            e.Effect = DragDropEffects.None;
            return;
        }
        var (dir, index) = DropTarget(e);
        e.Effect = dir == null ? DragDropEffects.None : DropRules.Decide(e, sources, dir);
        SetDropHighlight(e.Effect == DragDropEffects.None ? -1 : index);
    }

    private void OnDragDrop(object? sender, DragEventArgs e)
    {
        SetDropHighlight(-1);
        if (DropRules.Files(e.Data) is not { } sources) return;
        var (dir, _) = DropTarget(e);
        if (dir == null) return;
        DropRules.ExecuteLater(this, DropRules.Decide(e, sources, dir), sources, dir, () =>
        {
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
        if (HandleShortcut?.Invoke(keyData) == true) return true;
        return base.ProcessCmdKey(ref msg, keyData);
    }

    public bool ExecuteShortcut(string id)
    {
        switch (id)
        {
            case "Back": GoBack(); break;
            case "Forward": GoForward(); break;
            case "Up": case "UpList": GoUp(); break;
            case "Refresh": Reload(); break;
            case "Address": case "AddressAlt": case "AddressF4": FocusAddress(); break;
            case "Filter": txtFilter.Focus(); txtFilter.SelectAll(); break;
            case "Rename": RenameSelected(); break;
            case "Delete": DeleteSelected(false); break;
            case "DeletePermanently": DeleteSelected(true); break;
            case "Copy": CopySelected(false); break;
            case "Cut": CopySelected(true); break;
            case "Paste": Paste(); break;
            case "SelectAll": SelectAll(); break;
            case "NewFolder": NewFolder(); break;
            case "CopyPaths": CopyPaths(); break;
            case "Properties": ShowProperties(); break;
            default: return false;
        }
        return true;
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            clipboardRetry.Dispose();
            IconCache.Changed -= OnIconsChanged;
            overlayTimer.Dispose();
            iconRedrawTimer.Dispose();
            overlayFlushTimer.Dispose();
            folderSizeCts?.Cancel();
            driveSpaceVersion++;
            overlayToken++;
            navigationVersion++; viewVersion++;
            viewCts?.Cancel();
            loadCts?.Cancel();
            watcher?.Dispose();
            reloadTimer.Dispose();
            filterTimer.Dispose();
            menu?.Dispose();
            rowCache.Clear();
            tip?.Dispose();
        }
        base.Dispose(disposing);
    }
}
