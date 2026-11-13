using System.Collections.Concurrent;
using System.Runtime.InteropServices;

namespace MyFiler;

/// <summary>
/// ドライブの空き容量。ネットワークドライブで待たされても画面を止めないよう別スレッドで取得し、
/// 同じドライブは 10 秒間使い回す（フォルダー移動のたびに問い合わせない）。
/// </summary>
internal static class DriveSpace
{
    private sealed record Entry(Task<(long Free, long Total)?> Value, long Stamp);
    private static readonly ConcurrentDictionary<string, Entry> cache = new(StringComparer.OrdinalIgnoreCase);
    private const long ReuseMilliseconds = 10_000;

    /// <summary>path があるドライブ（UNC なら共有）の空き容量。取れなければ null。</summary>
    public static Task<(long Free, long Total)?> GetAsync(string path)
    {
        string? root;
        try { root = Path.GetPathRoot(path); } catch { root = null; }
        if (string.IsNullOrEmpty(root)) return Task.FromResult<(long, long)?>(null);
        long now = Environment.TickCount64;
        if (cache.TryGetValue(root, out var entry) && now - entry.Stamp < ReuseMilliseconds) return entry.Value;
        var task = Task.Run(() => Read(root));
        cache[root] = new Entry(task, now);
        return task;
    }

    /// <summary>次の取得で問い合わせ直す（コピー・削除の後など）。</summary>
    public static void Invalidate(string path)
    {
        try { if (Path.GetPathRoot(path) is { Length: > 0 } root) cache.TryRemove(root, out _); } catch { }
    }

    public static string Describe((long Free, long Total) space) =>
        $"空き {Format.Size(space.Free)} / {Format.Size(space.Total)}";

    private static (long Free, long Total)? Read(string root)
    {
        // DriveInfo は UNC パスに使えないので API を直接使う
        if (!GetDiskFreeSpaceEx(root.EndsWith('\\') ? root : root + "\\", out var free, out var total, out _)) return null;
        return ((long)free, (long)total);
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetDiskFreeSpaceEx(string lpDirectoryName, out ulong lpFreeBytesAvailable,
        out ulong lpTotalNumberOfBytes, out ulong lpTotalNumberOfFreeBytes);
}
