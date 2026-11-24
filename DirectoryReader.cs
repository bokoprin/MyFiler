using System.IO.Enumeration;

namespace MyFiler;

internal static class DirectoryReader
{
    public static List<FileEntry> Read(string path, bool showHidden, CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
        if (ComputerFolder.IsPath(path))
        {
            var drives = new List<FileEntry>();
            foreach (var drive in DriveInfo.GetDrives())
            {
                ct.ThrowIfCancellationRequested();
                drives.Add(new FileEntry
                {
                    Name = ComputerFolder.DriveName(drive),
                    ParentPath = ComputerFolder.Path,
                    LocationPath = drive.Name,
                    IsDir = true,
                    Attributes = FileAttributes.Directory,
                });
            }
            return drives;
        }
        var parent = Path.GetFullPath(path);
        var options = new EnumerationOptions
        {
            IgnoreInaccessible = false,
            AttributesToSkip = showHidden ? 0 : FileAttributes.Hidden,
            RecurseSubdirectories = false,
            ReturnSpecialDirectories = false,
        };
        // OS が列挙したメタデータを直接使い、FileInfo とフルパスの生成を省く。
        var entries = new FileSystemEnumerable<FileEntry>(parent, (ref FileSystemEntry e) => new FileEntry
        {
            Name = e.FileName.ToString(),
            ParentPath = parent,
            IsDir = e.IsDirectory,
            Size = e.IsDirectory ? 0 : e.Length,
            Modified = e.LastWriteTimeUtc.LocalDateTime,
            Attributes = e.Attributes,
        }, options);
        entries.ShouldIncludePredicate = (ref FileSystemEntry e) =>
        {
            ct.ThrowIfCancellationRequested();
            return true;
        };
        var result = new List<FileEntry>(entries);
        if (FileOps.PathEquals(parent, ComputerFolder.Desktop))
            result.Add(new FileEntry { Name = ComputerFolder.Name, ParentPath = parent, LocationPath = ComputerFolder.Path });
        return result;
    }

    // ---------- 起動時の先読み ----------
    // 起動直後に、最初に開くフォルダーを画面の準備と並行して読み取っておく（Program.Main から呼ぶ）。
    // 一覧はこの結果を1回だけ使う。同じフォルダー・同じ隠しファイル設定で、5秒以内のときだけ使う。
    private sealed record Prefetched(string Key, bool ShowHidden, long Stamp, Task<List<FileEntry>> Entries);
    private static Prefetched? prefetched;

    public static void Prefetch(string path, bool showHidden)
    {
        try
        {
            var key = Key(path);
            var task = Task.Run(() => Read(path, showHidden, CancellationToken.None));
            Volatile.Write(ref prefetched, new Prefetched(key, showHidden, Environment.TickCount64, task));
        }
        catch { /* 先読みできなくても通常の読み込みで開く */ }
    }

    /// <summary>path の先読みが読み終わっていて、そのまま使える状態か（取り出さずに確認するだけ）。</summary>
    public static bool HasReadyPrefetch(string path, bool showHidden)
    {
        var p = Volatile.Read(ref prefetched);
        if (p == null || !p.Entries.IsCompletedSuccessfully || p.ShowHidden != showHidden || Environment.TickCount64 - p.Stamp > 5000) return false;
        try { return string.Equals(p.Key, Key(path), StringComparison.OrdinalIgnoreCase); }
        catch { return false; }
    }

    /// <summary>先読みの結果があれば取り出す（以後は使えない）。無い・条件が違えば null。</summary>
    public static Task<List<FileEntry>>? TakePrefetched(string path, bool showHidden)
    {
        var p = Interlocked.Exchange(ref prefetched, null);
        if (p == null) return null;
        try
        {
            if (p.ShowHidden != showHidden || Environment.TickCount64 - p.Stamp > 5000 ||
                !string.Equals(p.Key, Key(path), StringComparison.OrdinalIgnoreCase)) return null;
        }
        catch { return null; }
        return p.Entries;
    }

    private static string Key(string path)
    {
        if (ComputerFolder.IsPath(path)) return ComputerFolder.Path;
        var full = Path.GetFullPath(path);
        return full.Length > 3 ? full.TrimEnd('\\') : full;
    }
}
