using System.Runtime.InteropServices;

namespace MyFiler;

/// <summary>ちらつき防止＋エクスプローラー風の見た目の ListView。</summary>
internal sealed class FileListView : ListView
{
    internal Func<int, bool>? IsCutItem;
    internal bool ColumnsReady { get; private set; }
    internal event EventHandler? UserColumnWidthsChanged;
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
        // HDN_ENDTRACK / HDN_DIVIDERDBLCLICK (ANSI / Unicode)。自動DPI補正の幅変更は保存しない。
        bool resized = m.Msg == 0x4e && m.LParam != IntPtr.Zero &&
            System.Runtime.InteropServices.Marshal.PtrToStructure<HeaderNotify>(m.LParam).Code is -307 or -327 or -305 or -325;
        base.WndProc(ref m);
        // VirtualModeではCUT状態もアプリが返す。選択・フォーカス等の状態は変更しない。
        if (m.Msg == 0x204e && m.LParam != IntPtr.Zero &&
            Marshal.PtrToStructure<HeaderNotify>(m.LParam).Code is -177 or -150)
        {
            var info = Marshal.PtrToStructure<DisplayInfoState>(m.LParam);
            if ((info.Mask & 8) != 0 && (info.StateMask & 4) != 0)
            {
                uint state = IsCutItem?.Invoke(info.Item) == true ? info.State | 4u : info.State & ~4u;
                Marshal.WriteInt32(m.LParam, (int)Marshal.OffsetOf<DisplayInfoState>(nameof(DisplayInfoState.State)), (int)state);
            }
        }
        if (resized) UserColumnWidthsChanged?.Invoke(this, EventArgs.Empty);
    }
    [System.Runtime.InteropServices.StructLayout(System.Runtime.InteropServices.LayoutKind.Sequential)]
    private struct HeaderNotify { public IntPtr From, Id; public int Code; }

    [StructLayout(LayoutKind.Sequential)]
    private struct DisplayInfoState
    {
        public HeaderNotify Header;
        public uint Mask;
        public int Item, SubItem;
        public uint State, StateMask;
    }
    [DllImport("user32.dll")]
    private static extern IntPtr SendMessage(IntPtr hwnd, int message, IntPtr wparam, IntPtr lparam);

    protected override void OnHandleCreated(EventArgs e)
    {
        if (Thread.CurrentThread.GetApartmentState() != ApartmentState.STA)
        {
            throw new InvalidOperationException("一覧をUIスレッド以外で生成しようとしました。");
        }
        base.OnHandleCreated(e);
        NativeMethods.SetWindowTheme(Handle, "Explorer", null);
        var callbackMask = SendMessage(Handle, 0x100a, IntPtr.Zero, IntPtr.Zero);
        SendMessage(Handle, 0x100b, (IntPtr)((long)callbackMask | 4), IntPtr.Zero);
        ColumnsReady = true;
    }
    protected override void OnHandleDestroyed(EventArgs e)
    {
        ColumnsReady = false;
        base.OnHandleDestroyed(e);
    }
}

/// <summary>エクスプローラー風の見た目の TreeView。</summary>
internal class ExplorerTreeView : TreeView
{
    public ExplorerTreeView() => DoubleBuffered = true;

    protected override void OnHandleCreated(EventArgs e)
    {
        base.OnHandleCreated(e);
        NativeMethods.SetWindowTheme(Handle, "Explorer", null);
    }
}
