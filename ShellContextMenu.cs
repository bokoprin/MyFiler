using System.Runtime.InteropServices;

namespace MyFiler;

/// <summary>
/// エクスプローラーと同じ Windows 標準の右クリックメニュー。
///  - 項目を右クリック → その項目のメニュー（開く・送る・プログラムから開く・各種アプリの追加項目など）
///  - 何もない所を右クリック → フォルダーの背景メニュー（新規作成・貼り付け・プロパティなど）
/// 末尾に MyFiler 独自の項目をサブメニューとして追加できる。
///
/// 注意: 他社製のシェル拡張がこのプロセス内に読み込まれる。拡張に不具合があると MyFiler ごと落ちることがあるため、
/// 表示メニューの「エクスプローラーと同じ右クリックメニュー」をオフにすると MyFiler 独自のメニューに戻せる。
/// </summary>
internal static class ShellContextMenu
{
    /// <summary>MyFiler 独自の追加項目。Text が "-" なら区切り線。</summary>
    public sealed record MenuExtra(string Text, Action? Action, bool Enabled = true)
    {
        public static MenuExtra Separator => new("-", null);
    }

    private const int ExtraBase = 0x8000; // シェルのコマンド番号（1～0x7FFF）と重ならない番号
    private static IContextMenu2? activeCm2;
    private static IContextMenu3? activeCm3;

    /// <summary>メニュー表示中、サブメニュー（新規作成・送る・プログラムから開く等）の描画メッセージを転送する。</summary>
    public static bool HandleMessage(ref Message m)
    {
        if (activeCm2 == null && activeCm3 == null) return false;
        const int WM_INITMENUPOPUP = 0x117, WM_DRAWITEM = 0x2B, WM_MEASUREITEM = 0x2C, WM_MENUCHAR = 0x120;
        if (m.Msg is not (WM_INITMENUPOPUP or WM_DRAWITEM or WM_MEASUREITEM or WM_MENUCHAR)) return false;
        try
        {
            if (activeCm3 != null && activeCm3.HandleMenuMsg2((uint)m.Msg, m.WParam, m.LParam, out var res) == 0)
            {
                m.Result = res;
                return true;
            }
            if (activeCm2 != null && activeCm2.HandleMenuMsg((uint)m.Msg, m.WParam, m.LParam) == 0)
            {
                m.Result = m.Msg == WM_INITMENUPOPUP ? IntPtr.Zero : (IntPtr)1;
                return true;
            }
        }
        catch { /* 拡張側の不具合は無視 */ }
        return false;
    }

    /// <summary>
    /// メニューを表示して、選ばれたコマンドを実行する。
    /// </summary>
    /// <param name="folder">表示中のフォルダー（背景メニューの対象）</param>
    /// <param name="items">右クリックした項目（空なら背景メニュー）。すべて folder 直下であること。</param>
    /// <param name="interceptVerb">シェルのコマンドを MyFiler 側で処理したいとき true を返す（"open" "rename" など）</param>
    /// <returns>メニューを表示できなかったとき false（呼び出し側で代わりのメニューを出す）</returns>
    public static bool Show(IWin32Window owner, string folder, IReadOnlyList<string> items, Point screenPos,
        bool extended, IReadOnlyList<MenuExtra> extras, Func<string, bool>? interceptVerb)
    {
        var pidls = new List<IntPtr>();
        var comObjects = new List<object>();
        var rawPtrs = new List<IntPtr>();
        IntPtr hMenu = IntPtr.Zero;
        bool shown = false;
        try
        {
            var cm = items.Count > 0
                ? GetItemMenu(owner, items, pidls, comObjects, rawPtrs)
                : GetBackgroundMenu(owner, folder, pidls, comObjects, rawPtrs);
            if (cm == null) return false;

            hMenu = CreatePopupMenu();
            const uint CMF_NORMAL = 0, CMF_CANRENAME = 0x10, CMF_ITEMMENU = 0x80, CMF_EXTENDEDVERBS = 0x100;
            uint flags = CMF_NORMAL | CMF_CANRENAME
                       | (items.Count > 0 ? CMF_ITEMMENU : 0)
                       | (extended ? CMF_EXTENDEDVERBS : 0);
            if (cm.QueryContextMenu(hMenu, 0, 1, 0x7FFF, flags) < 0) return false;

            // MyFiler 独自の項目を末尾にサブメニューとして追加（サブメニューは hMenu と一緒に破棄される）
            if (extras.Count > 0)
            {
                const uint MF_STRING = 0, MF_GRAYED = 0x1, MF_POPUP = 0x10, MF_SEPARATOR = 0x800;
                var sub = CreatePopupMenu();
                for (int i = 0; i < extras.Count; i++)
                {
                    var x = extras[i];
                    if (x.Text == "-") AppendMenu(sub, MF_SEPARATOR, UIntPtr.Zero, null);
                    else AppendMenu(sub, MF_STRING | (x.Enabled ? 0 : MF_GRAYED), (UIntPtr)(uint)(ExtraBase + i), x.Text);
                }
                AppendMenu(hMenu, MF_SEPARATOR, UIntPtr.Zero, null);
                AppendMenu(hMenu, MF_POPUP, (UIntPtr)(ulong)sub.ToInt64(), "MyFiler");
            }

            activeCm2 = cm as IContextMenu2;
            activeCm3 = cm as IContextMenu3;
            const uint TPM_RETURNCMD = 0x100, TPM_RIGHTBUTTON = 0x2;
            // 所有ウィンドウが前面でないと、メニューがすぐ閉じたり外側クリックで閉じなかったりする
            SetForegroundWindow(owner.Handle);
            int cmd = TrackPopupMenuEx(hMenu, TPM_RETURNCMD | TPM_RIGHTBUTTON, screenPos.X, screenPos.Y, owner.Handle, IntPtr.Zero);
            shown = true;
            activeCm2 = null;
            activeCm3 = null;
            if (cmd <= 0) return true;

            if (cmd >= ExtraBase)
            {
                int i = cmd - ExtraBase;
                if (i < extras.Count) extras[i].Action?.Invoke();
                return true;
            }

            var verb = GetVerb(cm, (uint)(cmd - 1));
            if (verb != null && interceptVerb != null && interceptVerb(verb)) return true;

            var info = new CMINVOKECOMMANDINFOEX
            {
                cbSize = Marshal.SizeOf<CMINVOKECOMMANDINFOEX>(),
                fMask = 0x4000 | 0x20000000, // CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE
                hwnd = owner.Handle,
                lpVerb = (IntPtr)(cmd - 1),
                lpVerbW = (IntPtr)(cmd - 1),
                lpDirectoryW = folder,
                nShow = 1,
                ptInvoke = new POINT { X = screenPos.X, Y = screenPos.Y },
            };
            if ((Control.ModifierKeys & Keys.Control) != 0) info.fMask |= 0x40000000; // CMIC_MASK_CONTROL_DOWN
            if ((Control.ModifierKeys & Keys.Shift) != 0) info.fMask |= 0x10000000;   // CMIC_MASK_SHIFT_DOWN
            cm.InvokeCommand(ref info);
            return true;
        }
        catch (Exception ex)
        {
            Program.Log(ex);
            return shown;
        }
        finally
        {
            activeCm2 = null;
            activeCm3 = null;
            if (hMenu != IntPtr.Zero) DestroyMenu(hMenu);
            foreach (var o in comObjects)
            {
                try { Marshal.ReleaseComObject(o); } catch { }
            }
            foreach (var p in rawPtrs) Marshal.Release(p);
            foreach (var p in pidls) Marshal.FreeCoTaskMem(p);
        }
    }

    /// <summary>選択項目のメニュー。</summary>
    private static IContextMenu? GetItemMenu(IWin32Window owner, IReadOnlyList<string> paths,
        List<IntPtr> pidls, List<object> comObjects, List<IntPtr> rawPtrs)
    {
        foreach (var p in paths)
        {
            if (SHParseDisplayName(p, IntPtr.Zero, out var pidl, 0, out _) != 0 || pidl == IntPtr.Zero) return null;
            pidls.Add(pidl);
        }
        var iidFolder = typeof(IShellFolder).GUID;
        if (SHBindToParent(pidls[0], ref iidFolder, out var parentPtr, out _) != 0) return null;
        rawPtrs.Add(parentPtr);
        var parent = (IShellFolder)Track(Marshal.GetObjectForIUnknown(parentPtr), comObjects);

        var children = pidls.Select(ILFindLastID).ToArray();
        var iidCm = typeof(IContextMenu).GUID;
        if (parent.GetUIObjectOf(owner.Handle, (uint)children.Length, children, ref iidCm, IntPtr.Zero, out var cmPtr) != 0)
            return null;
        rawPtrs.Add(cmPtr);
        return (IContextMenu)Track(Marshal.GetObjectForIUnknown(cmPtr), comObjects);
    }

    /// <summary>フォルダーの背景（何もない所）のメニュー。</summary>
    private static IContextMenu? GetBackgroundMenu(IWin32Window owner, string folder,
        List<IntPtr> pidls, List<object> comObjects, List<IntPtr> rawPtrs)
    {
        if (SHParseDisplayName(folder, IntPtr.Zero, out var pidl, 0, out _) != 0 || pidl == IntPtr.Zero) return null;
        pidls.Add(pidl);
        var iidFolder = typeof(IShellFolder).GUID;
        if (SHBindToParent(pidl, ref iidFolder, out var parentPtr, out var last) != 0) return null;
        rawPtrs.Add(parentPtr);
        var parent = (IShellFolder)Track(Marshal.GetObjectForIUnknown(parentPtr), comObjects);

        if (parent.BindToObject(last, IntPtr.Zero, ref iidFolder, out var folderPtr) != 0) return null;
        rawPtrs.Add(folderPtr);
        var shellFolder = (IShellFolder)Track(Marshal.GetObjectForIUnknown(folderPtr), comObjects);

        var iidCm = typeof(IContextMenu).GUID;
        if (shellFolder.CreateViewObject(owner.Handle, ref iidCm, out var cmPtr) != 0) return null;
        rawPtrs.Add(cmPtr);
        return (IContextMenu)Track(Marshal.GetObjectForIUnknown(cmPtr), comObjects);
    }

    private static object Track(object o, List<object> list)
    {
        list.Add(o);
        return o;
    }

    private static string? GetVerb(IContextMenu cm, uint id)
    {
        const uint GCS_VERBW = 4;
        var buf = Marshal.AllocHGlobal(512 * 2);
        try
        {
            Marshal.WriteInt16(buf, 0);
            return cm.GetCommandString((UIntPtr)id, GCS_VERBW, IntPtr.Zero, buf, 512) == 0
                ? Marshal.PtrToStringUni(buf)
                : null;
        }
        catch { return null; }
        finally { Marshal.FreeHGlobal(buf); }
    }

    // ---------- COM / Win32 定義 ----------
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    private static extern int SHParseDisplayName(string pszName, IntPtr pbc, out IntPtr ppidl, uint sfgaoIn, out uint psfgaoOut);

    [DllImport("shell32.dll")]
    private static extern int SHBindToParent(IntPtr pidl, ref Guid riid, out IntPtr ppv, out IntPtr ppidlLast);

    [DllImport("shell32.dll")]
    private static extern IntPtr ILFindLastID(IntPtr pidl);

    [DllImport("user32.dll")]
    private static extern IntPtr CreatePopupMenu();

    [DllImport("user32.dll")]
    private static extern bool DestroyMenu(IntPtr hMenu);

    [DllImport("user32.dll")]
    private static extern bool SetForegroundWindow(IntPtr hWnd);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern bool AppendMenu(IntPtr hMenu, uint uFlags, UIntPtr uIDNewItem, string? lpNewItem);

    [DllImport("user32.dll")]
    private static extern int TrackPopupMenuEx(IntPtr hmenu, uint fuFlags, int x, int y, IntPtr hwnd, IntPtr lptpm);

    [StructLayout(LayoutKind.Sequential)]
    private struct POINT { public int X, Y; }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct CMINVOKECOMMANDINFOEX
    {
        public int cbSize;
        public uint fMask;
        public IntPtr hwnd;
        public IntPtr lpVerb;
        [MarshalAs(UnmanagedType.LPStr)] public string? lpParameters;
        [MarshalAs(UnmanagedType.LPStr)] public string? lpDirectory;
        public int nShow;
        public uint dwHotKey;
        public IntPtr hIcon;
        [MarshalAs(UnmanagedType.LPStr)] public string? lpTitle;
        public IntPtr lpVerbW;
        [MarshalAs(UnmanagedType.LPWStr)] public string? lpParametersW;
        [MarshalAs(UnmanagedType.LPWStr)] public string? lpDirectoryW;
        [MarshalAs(UnmanagedType.LPWStr)] public string? lpTitleW;
        public POINT ptInvoke;
    }

    [ComImport, Guid("000214E6-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IShellFolder
    {
        [PreserveSig] int ParseDisplayName(IntPtr hwnd, IntPtr pbc, [MarshalAs(UnmanagedType.LPWStr)] string pszDisplayName, out uint pchEaten, out IntPtr ppidl, ref uint pdwAttributes);
        [PreserveSig] int EnumObjects(IntPtr hwnd, int grfFlags, out IntPtr ppenumIDList);
        [PreserveSig] int BindToObject(IntPtr pidl, IntPtr pbc, ref Guid riid, out IntPtr ppv);
        [PreserveSig] int BindToStorage(IntPtr pidl, IntPtr pbc, ref Guid riid, out IntPtr ppv);
        [PreserveSig] int CompareIDs(IntPtr lParam, IntPtr pidl1, IntPtr pidl2);
        [PreserveSig] int CreateViewObject(IntPtr hwndOwner, ref Guid riid, out IntPtr ppv);
        [PreserveSig] int GetAttributesOf(uint cidl, [MarshalAs(UnmanagedType.LPArray)] IntPtr[] apidl, ref uint rgfInOut);
        [PreserveSig] int GetUIObjectOf(IntPtr hwndOwner, uint cidl, [MarshalAs(UnmanagedType.LPArray)] IntPtr[] apidl, ref Guid riid, IntPtr rgfReserved, out IntPtr ppv);
        [PreserveSig] int GetDisplayNameOf(IntPtr pidl, uint uFlags, IntPtr pName);
        [PreserveSig] int SetNameOf(IntPtr hwnd, IntPtr pidl, [MarshalAs(UnmanagedType.LPWStr)] string pszName, uint uFlags, out IntPtr ppidlOut);
    }

    [ComImport, Guid("000214E4-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IContextMenu
    {
        [PreserveSig] int QueryContextMenu(IntPtr hmenu, uint indexMenu, uint idCmdFirst, uint idCmdLast, uint uFlags);
        [PreserveSig] int InvokeCommand(ref CMINVOKECOMMANDINFOEX pici);
        [PreserveSig] int GetCommandString(UIntPtr idCmd, uint uType, IntPtr pReserved, IntPtr pszName, uint cchMax);
    }

    [ComImport, Guid("000214F4-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IContextMenu2
    {
        [PreserveSig] int QueryContextMenu(IntPtr hmenu, uint indexMenu, uint idCmdFirst, uint idCmdLast, uint uFlags);
        [PreserveSig] int InvokeCommand(ref CMINVOKECOMMANDINFOEX pici);
        [PreserveSig] int GetCommandString(UIntPtr idCmd, uint uType, IntPtr pReserved, IntPtr pszName, uint cchMax);
        [PreserveSig] int HandleMenuMsg(uint uMsg, IntPtr wParam, IntPtr lParam);
    }

    [ComImport, Guid("BCFCE0A0-EC17-11D0-8D10-00A0C90F2719"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IContextMenu3
    {
        [PreserveSig] int QueryContextMenu(IntPtr hmenu, uint indexMenu, uint idCmdFirst, uint idCmdLast, uint uFlags);
        [PreserveSig] int InvokeCommand(ref CMINVOKECOMMANDINFOEX pici);
        [PreserveSig] int GetCommandString(UIntPtr idCmd, uint uType, IntPtr pReserved, IntPtr pszName, uint cchMax);
        [PreserveSig] int HandleMenuMsg(uint uMsg, IntPtr wParam, IntPtr lParam);
        [PreserveSig] int HandleMenuMsg2(uint uMsg, IntPtr wParam, IntPtr lParam, out IntPtr plResult);
    }
}
