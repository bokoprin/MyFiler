namespace MyFiler;

/// <summary>Windows シェルの「PC」。デスクトップに表示され、ドライブの一覧を開く。</summary>
internal static class ComputerFolder
{
    public const string Path = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
    public const string Name = "PC";
    public static string Desktop { get; } = Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory);
    public static bool IsPath(string? path) => string.Equals(path, Path, StringComparison.OrdinalIgnoreCase);
    public static string DisplayPath(string path) => IsPath(path) ? Name : path;

    public sealed record DriveSnapshot(string Name, string Root, DriveType DriveType);

    private static Task<List<DriveSnapshot>>? prefetchedDrives;
    private static long prefetchedDrivesStamp;

    /// <summary>起動時にドライブ一覧とボリュームラベルを別スレッドで先読みしておく。</summary>
    public static void PrefetchDrives()
    {
        Volatile.Write(ref prefetchedDrivesStamp, Environment.TickCount64);
        Volatile.Write(ref prefetchedDrives, Task.Run(ReadDrives));
    }

    /// <summary>先読み中のドライブ一覧タスクを取り出す（5秒以内のものだけ、1回限り）。</summary>
    public static Task<List<DriveSnapshot>>? TakePrefetchedDrives()
    {
        var task = Interlocked.Exchange(ref prefetchedDrives, null);
        if (task == null || Environment.TickCount64 - Volatile.Read(ref prefetchedDrivesStamp) > 5000) return null;
        return task;
    }

    public static List<DriveSnapshot> ReadDrives()
    {
        var list = new List<DriveSnapshot>();
        foreach (var d in DriveInfo.GetDrives())
        {
            DriveType type;
            try { type = d.DriveType; } catch { type = DriveType.Unknown; }
            list.Add(new DriveSnapshot(DriveName(d, type), d.Name, type));
        }
        return list;
    }

    public static string DriveName(DriveInfo drive) => DriveName(drive, drive.DriveType);

    private static string DriveName(DriveInfo drive, DriveType type)
    {
        string label = type switch
        {
            DriveType.Fixed => VolumeLabel(drive) is { Length: > 0 } volume ? volume : "ローカル ディスク",
            DriveType.Network => "ネットワーク ドライブ",
            DriveType.Removable => "リムーバブル ディスク",
            DriveType.CDRom => "DVD ドライブ",
            _ => "ドライブ",
        };
        return $"{label} ({drive.Name.TrimEnd('\\')})";
    }

    // ネットワークや光学ドライブはラベルの取得で待たされることがある。
    private static string VolumeLabel(DriveInfo drive)
    {
        try { return drive.IsReady ? drive.VolumeLabel : ""; }
        catch (IOException) { return ""; }
        catch (UnauthorizedAccessException) { return ""; }
    }
}
