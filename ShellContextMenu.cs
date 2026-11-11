using System.Runtime.InteropServices;

namespace MyFiler;

/// <summary>
/// Windows 標準の右クリックメニュー（Shift+右クリック時のみ使用）。
/// 他社製のシェル拡張がここで読み込まれるため、標準エクスプローラーが落ちる原因になりやすい。
/// 通常の右クリックでは使わず、明示的に呼んだときだけ使う。
/// </summary>
internal static class ShellContextMenu
{
    private static IContextMenu2? activeCm2;
    private static IContextMenu3? activeCm3;

    /// <summary>メニュー表示中、サブメニュー（送る・プログラムから開く等）の描画メッセージを転送する。</summary>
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

    /// <summary>メニューを表示して実行する。"rename" が選ばれたときは実行せず "rename" を返す。</summary>
    public static string? Show(IWin32Window owner, IReadOnlyList<string> paths, Point screenPos, bool extended)
    {
        var pidls = new List<IntPtr>();
        IntPtr parentPtr = IntPtr.Zero, cmPtr = IntPtr.Zero, hMenu = IntPtr.Zero;
        object? parentObj = null, cmObj = null;
        try
        {
            foreach (var p in paths)
            {
                if (SHParseDisplayName(p, IntPtr.Zero, out var pidl, 0, out _) != 0 || pidl == IntPtr.Zero) return null;
                pidls.Add(pidl);
            }
            if (pidls.Count == 0) return null;

            var iidFolder = typeof(IShellFolder).GUID;
            if (SHBindToParent(pidls[0], ref iidFolder, out parentPtr, out _) != 0) return null;
            parentObj = Marshal.GetObjectForIUnknown(parentPtr);
            var parent = (IShellFolder)parentObj;

            var children = pidls.Select(ILFindLastID).ToArray();
            var iidCm = typeof(IContextMenu).GUID;
            if (parent.GetUIObjectOf(owner.Handle, (uint)children.Length, children, ref iidCm, IntPtr.Zero, out cmPtr) != 0)
                return null;
            cmObj = Marshal.GetObjectForIUnknown(cmPtr);
            var cm = (IContextMenu)cmObj;

            hMenu = CreatePopupMenu();
            const uint CMF_NORMAL = 0, CMF_EXTENDEDVERBS = 0x100, CMF_CANRENAME = 0x10;
            cm.QueryContextMenu(hMenu, 0, 1, 0x7FFF, CMF_NORMAL | CMF_CANRENAME | (extended ? CMF_EXTENDEDVERBS : 0));

            activeCm2 = cmObj as IContextMenu2;
            activeCm3 = cmObj as IContextMenu3;
            const uint TPM_RETURNCMD = 0x100, TPM_RIGHTBUTTON = 0x2;
            int cmd = TrackPopupMenuEx(hMenu, TPM_RETURNCMD | TPM_RIGHTBUTTON, screenPos.X, screenPos.Y, owner.Handle, IntPtr.Zero);
            activeCm2 = null;
            activeCm3 = null;
            if (cmd <= 0) return null;

            var verb = GetVerb(cm, (uint)(cmd - 1));
            if (string.Equals(verb, "rename", StringComparison.OrdinalIgnoreCase)) return "rename";

            var info = new CMINVOKECOMMANDINFOEX
            {
                cbSize = Marshal.SizeOf<CMINVOKECOMMANDINFOEX>(),
                fMask = 0x4000 | 0x20000000, // CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE
                hwnd = owner.Handle,
                lpVerb = (IntPtr)(cmd - 1),
                lpVerbW = (IntPtr)(cmd - 1),
                lpDirectoryW = Path.GetDirectoryName(paths[0]),
                nShow = 1,
                ptInvoke = new POINT { X = screenPos.X, Y = screenPos.Y },
            };
            cm.InvokeCommand(ref info);
            return verb;
        }
        catch (Exception ex)
        {
            Program.Log(ex);
            return null;
        }
        finally
        {
            activeCm2 = null;
            activeCm3 = null;
            if (hMenu != IntPtr.Zero) DestroyMenu(hMenu);
            if (cmObj != null) Marshal.ReleaseComObject(cmObj);
            if (parentObj != null) Marshal.ReleaseComObject(parentObj);
            if (cmPtr != IntPtr.Zero) Marshal.Release(cmPtr);
            if (parentPtr != IntPtr.Zero) Marshal.Release(parentPtr);
            foreach (var p in pidls) Marshal.FreeCoTaskMem(p);
        }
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
