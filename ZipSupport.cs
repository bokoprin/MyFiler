using System.IO.Compression;
using System.Text;

namespace MyFiler;

/// <summary>
/// ZIP の中をフォルダーのように見るための処理（読み取り専用）。
/// パスは "C:\data\archive.zip\sub\dir" のように、ZIP ファイルのパスの後ろに中のパスを続けた形で表す。
/// </summary>
internal static class ZipSupport
{
    private static Encoding? nameEncoding;

    /// <summary>
    /// UTF-8 フラグの無いファイル名に使う文字コード。
    /// 日本語 Windows で作られた ZIP は Shift_JIS が多い（UTF-8 フラグ付きの ZIP は自動で UTF-8 になる）。
    /// </summary>
    public static Encoding NameEncoding
    {
        get
        {
            if (nameEncoding == null)
            {
                Encoding.RegisterProvider(CodePagesEncodingProvider.Instance);
                nameEncoding = Encoding.GetEncoding(932);
            }
            return nameEncoding;
        }
    }

    public static bool IsZip(string path) => path.EndsWith(".zip", StringComparison.OrdinalIgnoreCase);

    /// <summary>path が ZIP の中（または ZIP そのもの）を指していれば、ZIP ファイルと中のパスに分ける。</summary>
    public static bool TrySplit(string path, out string zipFile, out string inner)
    {
        zipFile = "";
        inner = "";
        int from = 0;
        while (true)
        {
            int i = path.IndexOf(".zip", from, StringComparison.OrdinalIgnoreCase);
            if (i < 0) return false;
            int end = i + 4;
            if (end == path.Length || path[end] == '\\')
            {
                var candidate = path[..end];
                if (File.Exists(candidate))
                {
                    zipFile = candidate;
                    inner = end == path.Length ? "" : path[(end + 1)..].Replace('\\', '/').Trim('/');
                    return true;
                }
            }
            from = end;
        }
    }

    // ---------- 目録のキャッシュ（同じ ZIP 内でフォルダー移動するたびに読み直さない） ----------
    private sealed record Item(string Name, bool IsDir, long Size, DateTime Modified);
    private sealed record Index(DateTime Stamp, long Length, DateTime ZipTime, List<Item> Items, long EstimatedBytes)
    {
        public long LastUse { get; set; }
    }
    private static readonly Dictionary<string, Index> cache = new(StringComparer.OrdinalIgnoreCase);
    private const long CacheBudget = 8 * 1024 * 1024;
    private static long cacheClock;

    private static Index GetIndex(string zipFile, CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
        var fi = new FileInfo(zipFile);
        lock (cache)
        {
            if (cache.TryGetValue(zipFile, out var c) && c.Stamp == fi.LastWriteTimeUtc && c.Length == fi.Length)
            {
                c.LastUse = ++cacheClock;
                return c;
            }
            cache.Remove(zipFile);
        }
        var items = new List<Item>();
        long estimatedBytes = 0;
        using (var za = ZipFile.Open(zipFile, ZipArchiveMode.Read, NameEncoding))
        {
            foreach (var e in za.Entries)
            {
                ct.ThrowIfCancellationRequested();
                var name = e.FullName.Replace('\\', '/');
                bool isDir = name.EndsWith('/');
                name = name.Trim('/');
                if (name.Length == 0) continue;
                items.Add(new Item(name, isDir, e.Length, e.LastWriteTime.DateTime));
                estimatedBytes += 96L + name.Length * 2L;
            }
        }
        var index = new Index(fi.LastWriteTimeUtc, fi.Length, fi.LastWriteTime, items, estimatedBytes);
        lock (cache)
        {
            ct.ThrowIfCancellationRequested();
            if (estimatedBytes <= CacheBudget)
            {
                cache.Remove(zipFile);
                while (cache.Count > 0 && (cache.Count >= 8 || cache.Values.Sum(x => x.EstimatedBytes) + estimatedBytes > CacheBudget))
                    cache.Remove(cache.MinBy(x => x.Value.LastUse).Key);
                index.LastUse = ++cacheClock;
                cache[zipFile] = index;
            }
        }
        return index;
    }

    /// <summary>ZIP 内のフォルダー（inner = "" ならルート）の直下の項目を返す。</summary>
    public static List<FileEntry> Enumerate(string zipFile, string inner, CancellationToken ct)
    {
        var index = GetIndex(zipFile, ct);
        string prefix = inner.Length == 0 ? "" : inner + "/";
        string basePath = inner.Length == 0 ? zipFile : zipFile + "\\" + inner.Replace('/', '\\');
        var dirs = new Dictionary<string, (DateTime Time, bool Explicit)>(StringComparer.OrdinalIgnoreCase);
        var result = new List<FileEntry>();
        bool found = inner.Length == 0;

        foreach (var it in index.Items)
        {
            ct.ThrowIfCancellationRequested();
            if (inner.Length > 0 && it.Name.Equals(inner, StringComparison.OrdinalIgnoreCase) && it.IsDir)
            {
                found = true;
                continue;
            }
            if (!it.Name.StartsWith(prefix, StringComparison.OrdinalIgnoreCase)) continue;
            found = true;
            var rest = it.Name.AsSpan(prefix.Length);
            int slash = rest.IndexOf('/');
            if (slash >= 0 || it.IsDir)
            {
                // サブフォルダー（明示的なフォルダー項目が無い ZIP もあるので、ファイルのパスからも作る）
                var dn = (slash >= 0 ? rest[..slash] : rest).ToString();
                bool isExplicit = slash < 0;
                if (!dirs.TryGetValue(dn, out var d) || (isExplicit && !d.Explicit))
                    dirs[dn] = (isExplicit ? it.Modified : index.ZipTime, isExplicit);
            }
            else
            {
                result.Add(new FileEntry
                {
                    Name = rest.ToString(),
                    ParentPath = basePath,
                    Size = it.Size,
                    Modified = it.Modified,
                    Attributes = FileAttributes.Normal,
                    ZipInner = it.Name,
                });
            }
            if ((result.Count & 1023) == 0) ct.ThrowIfCancellationRequested();
        }
        if (!found) throw new DirectoryNotFoundException($"ZIP の中にフォルダーが見つかりません: {inner}");

        foreach (var (name, d) in dirs)
        {
            result.Add(new FileEntry
            {
                Name = name,
                ParentPath = basePath,
                IsDir = true,
                Modified = d.Time,
                Attributes = FileAttributes.Directory,
                ZipInner = prefix + name,
            });
        }
        return result;
    }

    /// <summary>
    /// ZIP 内の項目（ファイル・フォルダー）を destDir に展開し、展開したトップレベルのパスを返す。
    /// </summary>
    public static List<string> Extract(string zipFile, IReadOnlyList<string> innerPaths, string destDir)
    {
        Directory.CreateDirectory(destDir);
        var destRoot = Path.GetFullPath(destDir).TrimEnd('\\') + "\\";
        var result = new List<string>();
        using var za = ZipFile.Open(zipFile, ZipArchiveMode.Read, NameEncoding);
        var entries = za.Entries.Select(e => (Entry: e, Name: e.FullName.Replace('\\', '/'))).ToList();

        foreach (var inner in innerPaths)
        {
            int cut = inner.LastIndexOf('/') + 1; // 選択した項目の名前から下を展開する
            result.Add(Path.Combine(destDir, inner[cut..].Replace('/', '\\')));
            foreach (var (entry, name) in entries)
            {
                var n = name.TrimEnd('/');
                if (!n.Equals(inner, StringComparison.OrdinalIgnoreCase) &&
                    !n.StartsWith(inner + "/", StringComparison.OrdinalIgnoreCase))
                    continue;
                var target = Path.GetFullPath(Path.Combine(destDir, n[cut..].Replace('/', '\\')));
                if (!target.StartsWith(destRoot, StringComparison.OrdinalIgnoreCase)) continue; // 不正なパス（../ など）は無視
                if (name.EndsWith('/'))
                {
                    Directory.CreateDirectory(target);
                    continue;
                }
                Directory.CreateDirectory(Path.GetDirectoryName(target)!);
                entry.ExtractToFile(target, overwrite: true);
            }
            // 中身が空のフォルダー項目しか無い場合もフォルダーは作る
            var top = result[^1];
            if (!File.Exists(top) && !Directory.Exists(top)) Directory.CreateDirectory(top);
        }
        return result;
    }

    /// <summary>ZIP 全体をフォルダーに展開する。</summary>
    public static void ExtractAll(string zipFile, string destDir) =>
        ZipFile.ExtractToDirectory(zipFile, destDir, NameEncoding, overwriteFiles: false);

    private static string TempRoot => Path.Combine(Path.GetTempPath(), "MyFiler");

    /// <summary>ZIP から開く・コピーするときの一時展開先。</summary>
    public static string NewTempDir() =>
        Path.Combine(TempRoot, DateTime.Now.ToString("yyyyMMdd-HHmmss-") + Guid.NewGuid().ToString("N")[..6]);

    /// <summary>1日以上前の一時展開フォルダーを削除する（起動時に裏で実行）。</summary>
    public static void CleanupTemp()
    {
        try
        {
            if (!Directory.Exists(TempRoot)) return;
            foreach (var d in Directory.EnumerateDirectories(TempRoot))
            {
                try
                {
                    if (Directory.GetLastWriteTime(d) < DateTime.Now.AddDays(-1)) Directory.Delete(d, true);
                }
                catch { /* 使用中なら次回 */ }
            }
        }
        catch { }
    }
}
