using System.Collections.Concurrent;
using System.Runtime.InteropServices;

namespace MyFiler;

/// <summary>
/// Git・SVN などの状態マーク（アイコンオーバーレイ）の取得。
/// エクスプローラーと同じく、Windows に登録された判定処理（TortoiseGit・TortoiseSVN・OneDrive など）に
/// フォルダー経由で問い合わせる（IShellIconOverlay）。
///
/// 軽さのための工夫:
///  - 問い合わせは専用スレッド1本で行う。一覧の表示やアイコン取得（ShellWorker）は待たせない。
///  - 直前に問い合わせたフォルダーは開いたまま再利用する。
///  - 依頼元が不要になった依頼（フォルダー移動後など）は処理せずに捨てる。
///
/// 注意: 判定処理（他社製）はこのプロセス内で動く。不具合時は表示メニューからオフにできる。
/// </summary>
internal static class OverlayService
{
    private sealed record Request(string Folder, string[] Names, Func<bool> IsWanted, Action<List<(string Name, int Icon)>?> Done);

    private static readonly BlockingCollection<Request> queue = new(256);

    static OverlayService()
    {
        var thread = new Thread(Run) { IsBackground = true, Name = "MyFiler overlay" };
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
    }

    /// <summary>
    /// folder 直下の names の状態マークを問い合わせる。done は別スレッドから呼ばれる。
    /// 結果の Icon はシステムイメージリスト上のマーク画像の番号（マークなしは -1）。
    /// 処理しなかった場合（不要になった・混雑）は null。
    /// </summary>
    public static void Query(string folder, string[] names, Func<bool> isWanted, Action<List<(string Name, int Icon)>?> done)
    {
        if (!queue.TryAdd(new Request(folder, names, isWanted, done))) done(null);
    }

    private static void Run()
    {
        Application.OleRequired();
        string? currentFolder = null;
        object? folderObject = null;
        foreach (var request in queue.GetConsumingEnumerable())
        {
            List<(string, int)>? results = null;
            try
            {
                if (request.IsWanted())
                {
                    if (currentFolder == null || !string.Equals(currentFolder, request.Folder, StringComparison.OrdinalIgnoreCase))
                    {
                        Release(ref folderObject);
                        currentFolder = request.Folder;
                        folderObject = BindFolder(request.Folder);
                    }
                    results = Lookup(folderObject, request);
                }
            }
            catch (Exception ex)
            {
                Program.Log(ex);
                Release(ref folderObject);
                currentFolder = null;
            }
            try { request.Done(results); }
            catch (Exception ex) { Program.Log(ex); }
        }
    }

    private static List<(string, int)>? Lookup(object? folderObject, Request request)
    {
        var shellFolder = folderObject as IShellFolder;
        var overlay = folderObject as IShellIconOverlay;
        var results = new List<(string, int)>(request.Names.Length);
        foreach (var name in request.Names)
        {
            if (!request.IsWanted()) return null;
            int icon = -1;
            if (shellFolder != null && overlay != null)
            {
                uint attributes = 0;
                if (shellFolder.ParseDisplayName(IntPtr.Zero, IntPtr.Zero, name, out _, out var pidl, ref attributes) == 0 && pidl != IntPtr.Zero)
                {
                    try
                    {
                        int index = 0; // OI_DEFAULT（同期で判定）
                        if (overlay.GetOverlayIconIndex(pidl, ref index) == 0 && index > 0) icon = index;
                    }
                    finally { Marshal.FreeCoTaskMem(pidl); }
                }
            }
            results.Add((name, icon));
        }
        return results;
    }

    private static IShellFolder? desktop;

    private static object? BindFolder(string path)
    {
        if (desktop == null)
        {
            if (SHGetDesktopFolder(out var desktopPtr) != 0 || desktopPtr == IntPtr.Zero) return null;
            desktop = (IShellFolder)Marshal.GetObjectForIUnknown(desktopPtr);
            Marshal.Release(desktopPtr);
        }
        uint attributes = 0;
        if (desktop.ParseDisplayName(IntPtr.Zero, IntPtr.Zero, path, out _, out var pidl, ref attributes) != 0 || pidl == IntPtr.Zero)
            return null;
        try
        {
            var iid = typeof(IShellFolder).GUID;
            if (desktop.BindToObject(pidl, IntPtr.Zero, ref iid, out var folderPtr) != 0 || folderPtr == IntPtr.Zero) return null;
            var folder = Marshal.GetObjectForIUnknown(folderPtr);
            Marshal.Release(folderPtr);
            return folder;
        }
        finally { Marshal.FreeCoTaskMem(pidl); }
    }

    private static void Release(ref object? o)
    {
        if (o != null)
        {
            try { Marshal.ReleaseComObject(o); } catch { }
        }
        o = null;
    }

    // ---------- COM 定義 ----------
    [DllImport("shell32.dll")]
    private static extern int SHGetDesktopFolder(out IntPtr ppshf);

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

    [ComImport, Guid("7D688A70-C613-11D0-999B-00C04FD655E1"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IShellIconOverlay
    {
        [PreserveSig] int GetOverlayIndex(IntPtr pidl, ref int pIndex);
        [PreserveSig] int GetOverlayIconIndex(IntPtr pidl, ref int pIconIndex);
    }
}
