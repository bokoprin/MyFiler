namespace MyFiler;

internal sealed class ShortcutDialog : Form
{
    private readonly DataGridView grid = new()
    {
        Dock = DockStyle.Fill, ReadOnly = true, AllowUserToAddRows = false, AllowUserToDeleteRows = false,
        AllowUserToResizeRows = false, MultiSelect = false, SelectionMode = DataGridViewSelectionMode.FullRowSelect,
        RowHeadersVisible = false, AutoSizeColumnsMode = DataGridViewAutoSizeColumnsMode.Fill,
    };
    private readonly ShortcutCaptureBox capture = new();
    private readonly ListBox assigned = new() { Dock = DockStyle.Fill, IntegralHeight = false };
    private readonly TextBox everything = new() { Dock = DockStyle.Fill };
    private readonly Label hint = new() { AutoSize = true, Text = "入力欄でキー／修飾キー＋ホイールを入力し、「追加」を押してください。" };
    private readonly Settings draft;
    private Keys pending;
    public Dictionary<string, List<int>> Bindings => draft.ShortcutKeys;
    public string EverythingPath => everything.Text.Trim().Trim('"');
    private readonly TextBox neovim = new() { Dock = DockStyle.Fill };
    public string NeovimPath => neovim.Text.Trim().Trim('"');

    public ShortcutDialog(Settings settings)
    {
        draft = new Settings { ShortcutVersion = 2, ShortcutKeys = Shortcuts.All.ToDictionary(x => x.Id, x => Shortcuts.KeysFor(settings, x).Select(k => (int)k).ToList()) };
        Text = "ショートカットキーの設定";
        StartPosition = FormStartPosition.CenterParent;
        Size = new Size(850, 850); MinimumSize = new Size(710, 680);
        grid.Columns.Add("command", "機能（［一覧上］の操作はファイル一覧で有効）");
        grid.Columns.Add("key", "登録済みのキー・ホイール操作");
        grid.Columns[0].FillWeight = 60; grid.Columns[1].FillWeight = 40;
        foreach (var item in Shortcuts.All) grid.Rows.Add(item.Name + (item.ListOnly ? "［一覧上］" : ""), Shortcuts.Label(draft, item.Id));
        grid.SelectionChanged += (s, e) => RefreshAssigned();
        capture.PreviewKeyDown += (s, e) => e.IsInputKey = true;
        capture.KeyDown += (s, e) => { e.SuppressKeyPress = true; CaptureInput(e.KeyData); };
        capture.Captured = CaptureInput;
        var edit = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 2, RowCount = 2, Height = 155 };
        edit.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 48)); edit.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 52));
        edit.RowStyles.Add(new RowStyle(SizeType.Absolute, 100)); edit.RowStyles.Add(new RowStyle(SizeType.AutoSize));
        edit.Controls.Add(assigned, 0, 0);
        var input = new FlowLayoutPanel { Dock = DockStyle.Fill };
        input.Controls.Add(capture); input.Controls.Add(Button("追加", () => { if (pending != Keys.None) Assign(pending); }));
        edit.Controls.Add(input, 1, 0);
        var remove = new FlowLayoutPanel { Dock = DockStyle.Fill, AutoSize = true };
        remove.Controls.Add(Button("選択した割り当てを削除", RemoveSelected));
        remove.Controls.Add(Button("この動作をすべて解除", () => Assign(Keys.None)));
        edit.Controls.Add(remove, 0, 1); edit.SetColumnSpan(remove, 2);
        remove.Controls.Add(Button("すべて初期値に戻す", () =>
        {
            draft.ShortcutKeys.Clear();
            foreach (var item in Shortcuts.All) draft.ShortcutKeys[item.Id] = Shortcuts.Defaults(item).Select(k => (int)k).ToList();
            RefreshRows(); RefreshAssigned();
        }));
        everything.Text = settings.EverythingPath;
        var path = new TableLayoutPanel { Dock = DockStyle.Fill, AutoSize = true, ColumnCount = 2 };
        path.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100)); path.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
        path.Controls.Add(everything, 0, 0);
        path.Controls.Add(Button("参照…", () =>
        {
            using var picker = new OpenFileDialog { Filter = "Everything 実行ファイル (*.exe)|*.exe", FileName = "Everything.exe" };
            if (picker.ShowDialog(this) == DialogResult.OK) everything.Text = picker.FileName;
        }), 1, 0);
        neovim.Text = settings.NeovimPath;
        var nvimPath = new TableLayoutPanel { Dock = DockStyle.Fill, AutoSize = true, ColumnCount = 2 };
        nvimPath.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100)); nvimPath.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
        nvimPath.Controls.Add(neovim, 0, 0);
        nvimPath.Controls.Add(Button("参照…", () =>
        {
            using var picker = new OpenFileDialog { Filter = "Neovim 実行ファイル (nvim.exe)|nvim.exe|実行ファイル (*.exe)|*.exe", FileName = "nvim.exe" };
            if (picker.ShowDialog(this) == DialogResult.OK) neovim.Text = picker.FileName;
        }), 1, 0);
        var actions = new FlowLayoutPanel { Dock = DockStyle.Fill, AutoSize = true, FlowDirection = FlowDirection.RightToLeft };
        var cancel = Button("キャンセル", () => DialogResult = DialogResult.Cancel); actions.Controls.Add(cancel);
        actions.Controls.Add(Button("保存", () =>
        {
            var error = Shortcuts.Validate(draft);
            if (error != null) { MessageBox.Show(this, error, "割り当てを確認してください"); return; }
            if (EverythingPath != "" && !File.Exists(EverythingPath)) { MessageBox.Show(this, "Everythingのパスを修正するか空欄にしてください。"); return; }
            if (NeovimPath != "" && !File.Exists(NeovimPath)) { MessageBox.Show(this, "Neovimのパスを修正するか空欄にしてください。"); return; }
            DialogResult = DialogResult.OK;
        }));
        CancelButton = cancel;
        var layout = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 1, RowCount = 10, Padding = new Padding(10) };
        layout.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
        layout.RowStyles.Add(new RowStyle(SizeType.AutoSize)); layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 155));
        for (int i = 3; i < 10; i++) layout.RowStyles.Add(new RowStyle(SizeType.AutoSize));
        layout.Controls.Add(grid, 0, 0); layout.Controls.Add(hint, 0, 1); layout.Controls.Add(edit, 0, 2);
        layout.Controls.Add(new Label { Text = "ピンチで文字拡大・縮小は標準動作です。Ctrl＋ホイールは「文字を拡大／縮小」に登録すると使えます。", AutoSize = true, MaximumSize = new Size(780, 0) }, 0, 3);
        layout.Controls.Add(new Label { Text = "Everything.exe の場所（空欄なら自動検出）", AutoSize = true }, 0, 4);
        layout.Controls.Add(path, 0, 5);
        layout.Controls.Add(new Label { Text = "nvim.exe の場所（空欄なら PATH から自動検出）", AutoSize = true }, 0, 6);
        layout.Controls.Add(nvimPath, 0, 7);
        layout.Controls.Add(new Label { Text = "保存後、このウィンドウに即時反映し、次回起動時も使用します。", AutoSize = true }, 0, 8);
        layout.Controls.Add(actions, 0, 9); Controls.Add(layout);
        RefreshAssigned();
    }
    protected override bool ProcessCmdKey(ref Message message, Keys keys)
    {
        if (capture.Focused) { CaptureInput(keys); return true; }
        return base.ProcessCmdKey(ref message, keys);
    }
    private void CaptureInput(Keys key)
    {
        if ((key & Keys.KeyCode) is Keys.ControlKey or Keys.ShiftKey or Keys.Menu) return;
        if (!Shortcuts.IsAllowed(key) || key == Keys.None)
        { hint.Text = "Ctrl・Altとの組み合わせ、ファンクションキー、修飾キー＋ホイールを指定してください。"; return; }
        pending = key; capture.Text = Shortcuts.Label(key); hint.Text = "「追加」で登録します。既存の割り当ては残ります。";
    }
    private static Button Button(string text, Action action)
    {
        var button = new Button { Text = text, AutoSize = true }; button.Click += (s, e) => action(); return button;
    }
    private void RefreshRows()
    { for (int i = 0; i < Shortcuts.All.Length; i++) grid.Rows[i].Cells[1].Value = Shortcuts.Label(draft, Shortcuts.All[i].Id); }
    private void RefreshAssigned()
    {
        assigned.Items.Clear(); pending = Keys.None; capture.Text = "";
        if (grid.CurrentRow is not { } row) return;
        foreach (int key in draft.ShortcutKeys[Shortcuts.All[row.Index].Id]) assigned.Items.Add(Shortcuts.Label((Keys)key));
        if (assigned.Items.Count > 0) assigned.SelectedIndex = 0;
    }
    private void Assign(Keys key)
    {
        if (grid.CurrentRow is not { } row) return;
        var keys = draft.ShortcutKeys[Shortcuts.All[row.Index].Id];
        if (key == Keys.None) keys.Clear(); else if (!keys.Contains((int)key)) keys.Add((int)key);
        RefreshRows(); RefreshAssigned();
    }
    private void RemoveSelected()
    {
        if (grid.CurrentRow is not { } row || assigned.SelectedIndex < 0) return;
        draft.ShortcutKeys[Shortcuts.All[row.Index].Id].RemoveAt(assigned.SelectedIndex);
        RefreshRows(); RefreshAssigned();
    }
}
