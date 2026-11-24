using System.Collections.Concurrent;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using static MyFiler.NativeMethods;

namespace MyFiler;

/// <summary>
/// アイコンと種類名のキャッシュ。
/// 基本は拡張子ごとに1回だけ取得するので、ファイル数が多くても軽い。
///
/// アイコンの大きさは文字サイズとモニターの拡大率に合わせて MainForm が SetIconSize で決める。
/// Windows からは必要な大きさ以上のアイコン（16 / 32 / 48 ピクセル）を取得し、縮小して使う（拡大によるぼやけを避ける）。
/// </summary>
internal static class IconCache
{
    public const int MinIconSize = 16, MaxIconSize = 48;

    /// <summary>アイコンが増えた・作り直されたとき（表示側は描き直す）。</summary>
    public static event Action? Changed;
    private static readonly HashSet<string> pending = new(StringComparer.OrdinalIgnoreCase);
    public static readonly ImageList Images = new()
    {
        ColorDepth = ColorDepth.Depth32Bit,
        ImageSize = SystemInformation.SmallIconSize,
    };

    private static readonly Dictionary<string, int> iconMap = new(StringComparer.OrdinalIgnoreCase);
    private static readonly ConcurrentDictionary<string, string> typeMap = new(StringComparer.OrdinalIgnoreCase);
    // 大きさを変えたら増える番号。変更前に始めた取得の結果は捨てる。
    private static int generation;
    private static int uiThreadId;
    private static SynchronizationContext? uiContext;

    // DoEvents後などでCurrentが空になっても、画像の変更は必ず最初のUIスレッドへ戻す。
    public static void InitializeUiThread()
    {
        if (uiContext != null) return;
        if (Thread.CurrentThread.GetApartmentState() != ApartmentState.STA)
            throw new InvalidOperationException("アイコンの初期化はUIスレッドで行ってください。");
        uiContext = SynchronizationContext.Current as WindowsFormsSynchronizationContext
            ?? new WindowsFormsSynchronizationContext();
        uiThreadId = Environment.CurrentManagedThreadId;
    }

    internal static bool PostToUi(Action action)
    {
        try { uiContext!.Post(_ => action(), null); return true; }
        catch (InvalidOperationException) { return false; } // UIスレッドが終了した
    }

    // 軽さ優先のため、アイコンは「拡張子ごと」に1回だけ取得する。
    // (.exe や .lnk の個別アイコンは実ファイルを読む必要があり重いので取得しない)

    public static int IconSize => Images.ImageSize.Width;

    /// <summary>
    /// アイコンの大きさ（ピクセル）を変える。変わったら全アイコンを作り直し、番号も変わるので
    /// 表示側は Changed で描き直し、アイコン番号を持っている所（フォルダーツリー）は番号を取り直すこと。
    /// </summary>
    /// <returns>大きさが変わったら true</returns>
    public static bool SetIconSize(int size)
    {
        size = Math.Clamp(size, MinIconSize, MaxIconSize);
        if (Images.ImageSize.Width == size) return false;
        generation++;
        iconMap.Clear();
        overlayMap.Clear();
        pending.RemoveWhere(p => p.StartsWith("icon:", StringComparison.Ordinal));
        Images.Images.Clear();
        foreach (var bitmap in baseBitmaps.Values) bitmap.Dispose();
        baseBitmaps.Clear();
        Images.ImageSize = new Size(size, size);
        Changed?.Invoke();
        return true;
    }

    public static int FolderIndex => Get("<dir>", "folder", FILE_ATTRIBUTE_DIRECTORY, true);

    public static int ForEntry(FileEntry e)
    {
        if (e.LocationPath is { } location) return ForPath(location);
        if (e.IsDir) return FolderIndex;
        var ext = Path.GetExtension(e.Name.AsSpan());
        if (iconMap.GetAlternateLookup<ReadOnlySpan<char>>().TryGetValue(ext, out int index)) return index;
        var key = ext.ToString();
        return Get(key, "x" + key, FILE_ATTRIBUTE_NORMAL, true);
    }

    private static async Task ReadIconAsync(string key, string query, uint attr, bool useAttr)
    {
        int requested = generation, size = IconSize;
        Bitmap? bitmap = null;
        try
        {
            // フォルダー・ドライブも含め、シェルへの問い合わせはUIスレッドで行わない。
            bitmap = await ShellWorker.Run(() => LoadBitmap(query, attr, useAttr, size)).ConfigureAwait(false);
        }
        catch (Exception ex) { Program.Log(ex); }
        if (!PostToUi(() =>
        {
            if (requested != generation) { bitmap?.Dispose(); return; }
            try
            {
                iconMap[key] = bitmap == null ? -1 : AddBitmap(bitmap);
                Changed?.Invoke();
            }
            finally { pending.Remove("icon:" + key); }
        })) bitmap?.Dispose();
    }

    /// <summary>ドライブや特殊フォルダーなど、実パスからアイコンを取得。</summary>
    public static int ForPath(string path) => Get("path:" + path, path, 0, false);

    public static string TypeName(FileEntry e)
    {
        if (e.IsComputer) return "システム フォルダー";
        if (e.LocationPath != null) return "ドライブ";
        if (e.IsDir) return "ファイル フォルダー";
        var extension = Path.GetExtension(e.Name.AsSpan());
        if (typeMap.GetAlternateLookup<ReadOnlySpan<char>>().TryGetValue(extension, out var cached)) return cached;
        var ext = extension.ToString();
        if (Environment.CurrentManagedThreadId == uiThreadId)
        {
            if (pending.Count < 512 && pending.Add("type:" + ext)) _ = ReadTypeAsync(ext);
            return ext.Length > 1 ? ext[1..].ToUpperInvariant() + " ファイル" : "ファイル";
        }
        return ShellWorker.Run(() => ReadType(ext)).GetAwaiter().GetResult();
    }
    private static string ReadType(string ext)
    {
        if (typeMap.TryGetValue(ext, out var cached)) return cached;
        // Windowsが遅くても、UIのキャッシュ参照を待たせるロックは保持しない。
        var info = new SHFILEINFO();
        SHGetFileInfo("x" + ext, FILE_ATTRIBUTE_NORMAL, ref info, (uint)Marshal.SizeOf<SHFILEINFO>(), SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES);
        var name = string.IsNullOrEmpty(info.szTypeName) ? ext + " ファイル" : info.szTypeName;
        if (typeMap.Count < 1024) typeMap.TryAdd(ext, name);
        return name;
    }
    private static async Task ReadTypeAsync(string ext)
    {
        try { await ShellWorker.Run(() => ReadType(ext)).ConfigureAwait(false); }
        catch (Exception ex) { Program.Log(ex); }
        PostToUi(() => { pending.Remove("type:" + ext); Changed?.Invoke(); });
    }

    private static int Get(string key, string query, uint attr, bool useAttr)
    {
        InitializeUiThread();
        if (iconMap.TryGetValue(key, out var idx)) return idx;
        if (iconMap.Count + pending.Count >= 512) return -1;
        if (pending.Add("icon:" + key)) _ = ReadIconAsync(key, query, attr, useAttr);
        return -1;
    }

    // ================= Windows からの取得と縮小 =================

    private static readonly Dictionary<int, IntPtr> systemLists = new();

    /// <summary>size ピクセル以上の画像を持つシステムイメージリスト（16 / 32 / 48）。</summary>
    private static IntPtr SystemList(int size)
    {
        const int SHIL_LARGE = 0, SHIL_SMALL = 1, SHIL_EXTRALARGE = 2;
        int kind = size <= SystemInformation.SmallIconSize.Width ? SHIL_SMALL
                 : size <= SystemInformation.IconSize.Width ? SHIL_LARGE
                 : SHIL_EXTRALARGE;
        lock (systemLists)
        {
            if (systemLists.TryGetValue(kind, out var cached)) return cached;
            var iid = IID_IImageList;
            // 戻り値の IImageList はそのまま HIMAGELIST として使える（プロセス終了まで保持）
            var list = SHGetImageList(kind, ref iid, out var ptr) == 0 ? ptr : IntPtr.Zero;
            if (list != IntPtr.Zero) systemLists[kind] = list;
            return list;
        }
    }

    private static Bitmap? LoadBitmap(string query, uint attr, bool useAttr, int size)
    {
        var info = new SHFILEINFO();
        uint flags = SHGFI_SYSICONINDEX | (useAttr ? SHGFI_USEFILEATTRIBUTES : 0);
        uint infoSize = (uint)Marshal.SizeOf<SHFILEINFO>();
        if (ComputerFolder.IsPath(query))
        {
            if (SHParseDisplayName(query, IntPtr.Zero, out var pidl, 0, out _) != 0 || pidl == IntPtr.Zero) return null;
            try
            {
                if (SHGetFileInfo(pidl, 0, ref info, infoSize, flags | SHGFI_PIDL) == IntPtr.Zero) return null;
            }
            finally { Marshal.FreeCoTaskMem(pidl); }
        }
        else if (SHGetFileInfo(query, attr, ref info, infoSize, flags) == IntPtr.Zero) return null;
        return FromSystemList(info.iIcon, size);
    }

    /// <summary>システムイメージリストの index 番目の画像を、size ピクセルの透明度付き画像にする。</summary>
    private static Bitmap? FromSystemList(int index, int size)
    {
        var list = SystemList(size);
        if (list == IntPtr.Zero) return null;
        var hIcon = ImageList_GetIcon(list, index, ILD_TRANSPARENT);
        if (hIcon == IntPtr.Zero) return null;
        try
        {
            using var icon = Icon.FromHandle(hIcon);
            using var source = icon.ToBitmap();
            var result = new Bitmap(size, size, PixelFormat.Format32bppArgb);
            using var g = Graphics.FromImage(result);
            g.InterpolationMode = InterpolationMode.HighQualityBicubic;
            g.PixelOffsetMode = PixelOffsetMode.HighQuality;
            g.CompositingQuality = CompositingQuality.HighQuality;
            g.DrawImage(source, new Rectangle(0, 0, size, size));
            return result;
        }
        finally { DestroyIcon(hIcon); }
    }

    // ================= 状態マーク（Git・SVN 等のオーバーレイ）付きアイコン =================

    // 元のアイコンの画像（透明度付き）。ImageList から取り出すと透明度が失われるため別に持つ。
    private static readonly Dictionary<int, Bitmap> baseBitmaps = new();
    private static readonly Dictionary<long, int> overlayMap = new();

    private static int AddBitmap(Bitmap bitmap)
    {
        Images.Images.Add(bitmap);
        int index = Images.Images.Count - 1;
        baseBitmaps[index] = bitmap;
        return index;
    }

    /// <summary>
    /// アイコン baseIndex に状態マーク（システムイメージリスト上の overlayIcon 番目の画像）を重ねたアイコン。
    /// 組み合わせごとに1回だけ作る。マークなし・作れないときは baseIndex をそのまま返す。
    /// </summary>
    public static int WithOverlay(int baseIndex, int overlayIcon)
    {
        if (baseIndex < 0 || overlayIcon <= 0) return baseIndex;
        long key = ((long)baseIndex << 32) | (uint)overlayIcon;
        if (overlayMap.TryGetValue(key, out var cached)) return cached;
        int result = baseIndex;
        if (overlayMap.Count < 512 && baseBitmaps.TryGetValue(baseIndex, out var baseBitmap))
        {
            try
            {
                int size = IconSize;
                // マーク画像は、どの大きさのシステムイメージリストでも同じ番号にある
                using var overlay = FromSystemList(overlayIcon, size);
                if (overlay != null)
                {
                    var composite = new Bitmap(size, size, PixelFormat.Format32bppArgb);
                    using (var g = Graphics.FromImage(composite))
                    {
                        g.DrawImage(baseBitmap, new Rectangle(0, 0, size, size));
                        g.DrawImage(overlay, new Rectangle(0, 0, size, size));
                    }
                    result = AddBitmap(composite);
                }
            }
            catch (Exception ex) { Program.Log(ex); }
        }
        overlayMap[key] = result;
        return result;
    }
}
