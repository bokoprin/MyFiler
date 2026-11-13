using System.Runtime.InteropServices;

namespace MyFiler;

/// <summary>ウィンドウ内だけの入力処理。グローバルフック・ポーリングは使わない。</summary>
internal sealed class ZoomInputRouter : IDisposable
{
    private readonly Form owner;
    private readonly Func<Keys, bool> shortcut;
    private readonly Func<Keys, bool> registered;
    private readonly Func<int> currentZoom;
    private readonly Action<int> zoom;
    private readonly Dictionary<Control, Hook> hooks = new();
    /// <summary>互換ピンチ1回あたりの拡大・縮小の幅（%）。MainForm が設定から渡す。</summary>
    public Func<int> Step = () => 10;
    private int wheelRemainder;
    private Keys lastWheel;
    private bool lastPinch;
    private ulong startDistance;
    private int startZoom;
    private bool disposed;

    public ZoomInputRouter(Form owner, Func<Keys, bool> shortcut, Func<int> currentZoom, Action<int> zoom, Func<Keys, bool> registered)
    {
        this.owner = owner; this.shortcut = shortcut; this.currentZoom = currentZoom; this.zoom = zoom; this.registered = registered;
        Attach(owner);
    }
    private void Attach(Control control)
    {
        if (disposed || hooks.ContainsKey(control)) return;
        var hook = new Hook(this, control); hooks.Add(control, hook);
        foreach (Control child in control.Controls) Attach(child);
    }
    private void Added(object? sender, ControlEventArgs e) { if (e.Control != null) Attach(e.Control); }
    private void Removed(object? sender, EventArgs e)
    {
        if (sender is Control control && hooks.Remove(control, out var hook)) hook.Dispose();
    }
    internal bool ProcessWheel(int delta, Keys modifiers, bool controlKeyDown)
    {
        // Windowsの互換ピンチ入力は、Ctrlのメッセージフラグだけを伴う。
        // 実際にCtrlキーが下がっている場合はユーザーが登録したホイール操作として扱う。
        bool pinch = (modifiers & Keys.Control) != 0 && !controlKeyDown;
        var key = modifiers | (delta > 0 ? Shortcuts.WheelUp : Shortcuts.WheelDown);
        if (delta == 0) return false;
        if (!pinch && !registered(key)) { wheelRemainder = 0; return false; }
        if (pinch != lastPinch || (key & Keys.Modifiers) != (lastWheel & Keys.Modifiers)) wheelRemainder = 0;
        lastPinch = pinch; lastWheel = key;
        wheelRemainder += delta;
        bool handled = true;
        while (Math.Abs(wheelRemainder) >= 120)
        {
            int direction = Math.Sign(wheelRemainder);
            wheelRemainder -= direction * 120;
            if (pinch) zoom(currentZoom() + direction * Step());
            else handled |= shortcut(modifiers | (direction > 0 ? Shortcuts.WheelUp : Shortcuts.WheelDown));
        }
        // 小さいホイール差分でも、登録された操作なら通常スクロールへ二重に渡さない。
        return handled;
    }
    internal void ProcessPinch(ulong distance, uint flags)
    {
        if ((flags & 1) != 0 || startDistance == 0)
        { startDistance = distance; startZoom = currentZoom(); }
        else if (distance > 0)
            zoom((int)Math.Clamp(Math.Round(startZoom * ((double)distance / startDistance)), 50, 300));
        if ((flags & 4) != 0) startDistance = 0;
    }
    private bool Handle(ref Message message, Hook hook)
    {
        if (disposed || !owner.Enabled || hook.Control.FindForm() != owner) return false;
        if (message.Msg == 0x20A) // WM_MOUSEWHEEL
        {
            int value = unchecked((int)message.WParam.ToInt64());
            Keys modifiers = ((value & 8) != 0 ? Keys.Control : Keys.None) |
                ((value & 4) != 0 ? Keys.Shift : Keys.None) | (Control.ModifierKeys & Keys.Alt);
            bool ctrlDown = (GetAsyncKeyState(0x11) & 0x8000) != 0 || (GetKeyState(0x11) & 0x8000) != 0;
            return ProcessWheel((short)(value >> 16), modifiers, ctrlDown);
        }
        if (message.Msg == 0x119) // WM_GESTURE
        {
            var info = new GestureInfo { Size = (uint)Marshal.SizeOf<GestureInfo>() };
            if (GetGestureInfo(message.LParam, ref info) && info.Id == 3) // GID_ZOOM
            {
                try { ProcessPinch(info.Arguments & 0xffffffff, info.Flags); }
                finally { CloseGestureInfoHandle(message.LParam); }
                return true;
            }
            // 未処理のジェスチャは標準処理へ渡し、OSにハンドルを解放させる。
        }
        return false;
    }
    public void Dispose()
    {
        if (disposed) return;
        disposed = true;
        foreach (var hook in hooks.Values.ToArray()) hook.Dispose();
        hooks.Clear();
    }
    private sealed class Hook : NativeWindow, IDisposable
    {
        private readonly ZoomInputRouter router;
        public Control Control { get; }
        public Hook(ZoomInputRouter router, Control control)
        {
            this.router = router; Control = control;
            control.HandleCreated += Created; control.HandleDestroyed += Destroyed;
            control.ControlAdded += router.Added; control.Disposed += router.Removed;
            if (control.IsHandleCreated) Created(control, EventArgs.Empty);
        }
        private void Created(object? sender, EventArgs e)
        {
            AssignHandle(Control.Handle);
            var config = new GestureConfig { Id = 3, Want = 1 };
            SetGestureConfig(Handle, 0, 1, ref config, (uint)Marshal.SizeOf<GestureConfig>());
        }
        private void Destroyed(object? sender, EventArgs e) { if (Handle != IntPtr.Zero) ReleaseHandle(); }
        protected override void WndProc(ref Message message)
        {
            if (router.Handle(ref message, this)) { message.Result = IntPtr.Zero; return; }
            base.WndProc(ref message);
        }
        public void Dispose()
        {
            Control.HandleCreated -= Created; Control.HandleDestroyed -= Destroyed;
            Control.ControlAdded -= router.Added; Control.Disposed -= router.Removed;
            if (Handle != IntPtr.Zero) ReleaseHandle();
        }
    }
    [StructLayout(LayoutKind.Sequential)]
    private struct GestureConfig { public uint Id, Want, Block; }
    [StructLayout(LayoutKind.Sequential)]
    private struct GestureInfo
    {
        public uint Size, Flags, Id;
        public IntPtr Target;
        public short X, Y;
        public uint Instance, Sequence;
        public ulong Arguments;
        public uint ExtraSize;
    }
    [DllImport("user32.dll")] private static extern short GetAsyncKeyState(int key);
    [DllImport("user32.dll")] private static extern short GetKeyState(int key);
    [DllImport("user32.dll")] [return: MarshalAs(UnmanagedType.Bool)] private static extern bool GetGestureInfo(IntPtr gesture, ref GestureInfo info);
    [DllImport("user32.dll")] [return: MarshalAs(UnmanagedType.Bool)] private static extern bool CloseGestureInfoHandle(IntPtr gesture);
    [DllImport("user32.dll")] [return: MarshalAs(UnmanagedType.Bool)] private static extern bool SetGestureConfig(IntPtr window, uint reserved, uint count, ref GestureConfig config, uint size);
}
