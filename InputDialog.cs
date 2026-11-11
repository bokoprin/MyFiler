namespace MyFiler;

/// <summary>1行入力ダイアログ（名前の変更・新しいフォルダー用）。</summary>
internal static class InputDialog
{
    public static string? Show(IWin32Window? owner, string title, string prompt, string initial, int selectLength = -1)
    {
        using var form = new Form
        {
            Text = title,
            FormBorderStyle = FormBorderStyle.FixedDialog,
            StartPosition = FormStartPosition.CenterParent,
            MinimizeBox = false,
            MaximizeBox = false,
            ShowInTaskbar = false,
            AutoSize = true,
            AutoSizeMode = AutoSizeMode.GrowAndShrink,
            Padding = new Padding(10),
        };
        var layout = new TableLayoutPanel { ColumnCount = 1, AutoSize = true, Dock = DockStyle.Fill };
        var label = new Label { Text = prompt, AutoSize = true };
        var text = new TextBox { Text = initial, Width = form.LogicalToDeviceUnits(400) };
        var buttons = new FlowLayoutPanel { FlowDirection = FlowDirection.RightToLeft, AutoSize = true, Dock = DockStyle.Fill };
        var cancel = new Button { Text = "キャンセル", DialogResult = DialogResult.Cancel, AutoSize = true };
        var ok = new Button { Text = "OK", DialogResult = DialogResult.OK, AutoSize = true };
        buttons.Controls.Add(cancel);
        buttons.Controls.Add(ok);
        layout.Controls.Add(label);
        layout.Controls.Add(text);
        layout.Controls.Add(buttons);
        form.Controls.Add(layout);
        form.AcceptButton = ok;
        form.CancelButton = cancel;
        form.Shown += (s, e) =>
        {
            text.Focus();
            if (selectLength >= 0) text.Select(0, selectLength);
            else text.SelectAll();
        };
        return form.ShowDialog(owner) == DialogResult.OK ? text.Text.Trim() : null;
    }
}
