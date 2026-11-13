namespace MyFiler;

internal sealed class ShortcutCaptureBox : TextBox
{
    public Action<Keys>? Captured;
    public ShortcutCaptureBox() { ReadOnly = true; Width = 240; }
    protected override void WndProc(ref Message message)
    {
        if (message.Msg == 0x20A && Focused)
        {
            int word = unchecked((int)message.WParam.ToInt64());
            int delta = (short)(word >> 16);
            var modifiers = ((word & 8) != 0 ? Keys.Control : Keys.None) |
                ((word & 4) != 0 ? Keys.Shift : Keys.None) | (ModifierKeys & Keys.Alt);
            if (delta != 0) Captured?.Invoke(modifiers | (delta > 0 ? Shortcuts.WheelUp : Shortcuts.WheelDown));
            message.Result = IntPtr.Zero;
            return;
        }
        base.WndProc(ref message);
    }
}
