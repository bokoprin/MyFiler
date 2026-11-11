using System.Runtime.InteropServices;
using static MyFiler.NativeMethods;

namespace MyFiler;

/// <summary>
/// アイコンと種類名のキャッシュ。
/// 基本は拡張子ごとに1回だけ取得するので、ファイル数が多くても軽い。
/// </summary>
internal static class IconCache
{
    public static readonly ImageList Images = new()
    {
        ColorDepth = ColorDepth.Depth32Bit,
        ImageSize = SystemInformation.SmallIconSize,
    };

    private static readonly Dictionary<string, int> iconMap = new(StringComparer.OrdinalIgnoreCase);
    private static readonly Dictionary<string, string> typeMap = new(StringComparer.OrdinalIgnoreCase);

    // 軽さ優先のため、アイコンは「拡張子ごと」に1回だけ取得する。
    // (.exe や .lnk の個別アイコンは実ファイルを読む必要があり重いので取得しない)

    public static int FolderIndex => Get("<dir>", "folder", FILE_ATTRIBUTE_DIRECTORY, true);

    public static int ForEntry(FileEntry e)
    {
        if (e.IsDir) return FolderIndex;
        var ext = Path.GetExtension(e.Name.AsSpan());
        if (iconMap.GetAlternateLookup<ReadOnlySpan<char>>().TryGetValue(ext, out int index)) return index;
        var key = ext.ToString();
        return Get(key, "x" + key, FILE_ATTRIBUTE_NORMAL, true);
    }

    /// <summary>ドライブや特殊フォルダーなど、実パスからアイコンを取得。</summary>
    public static int ForPath(string path) => Get("path:" + path, path, 0, false);

    public static string TypeName(FileEntry e)
    {
        if (e.IsDir) return "ファイル フォルダー";
        var extension = Path.GetExtension(e.Name.AsSpan());
        if (typeMap.GetAlternateLookup<ReadOnlySpan<char>>().TryGetValue(extension, out var name)) return name;
        var ext = extension.ToString();
        var info = new SHFILEINFO();
        SHGetFileInfo("x" + ext, FILE_ATTRIBUTE_NORMAL, ref info, (uint)Marshal.SizeOf<SHFILEINFO>(),
            SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES);
        name = string.IsNullOrEmpty(info.szTypeName)
            ? (ext.Length > 1 ? ext[1..].ToUpperInvariant() + " ファイル" : "ファイル")
            : info.szTypeName;
        typeMap[ext] = name;
        return name;
    }

    private static int Get(string key, string query, uint attr, bool useAttr)
    {
        if (iconMap.TryGetValue(key, out var idx)) return idx;
        idx = -1;
        var info = new SHFILEINFO();
        uint flags = SHGFI_ICON | SHGFI_SMALLICON | (useAttr ? SHGFI_USEFILEATTRIBUTES : 0);
        var r = SHGetFileInfo(query, attr, ref info, (uint)Marshal.SizeOf<SHFILEINFO>(), flags);
        if (r != IntPtr.Zero && info.hIcon != IntPtr.Zero)
        {
            try
            {
                using var icon = Icon.FromHandle(info.hIcon);
                Images.Images.Add(icon);
                idx = Images.Images.Count - 1;
            }
            finally { DestroyIcon(info.hIcon); }
        }
        iconMap[key] = idx;
        return idx;
    }
}
