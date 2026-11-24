namespace MyFiler;

/// <summary>Windows シェルの「PC」。デスクトップに表示され、ドライブの一覧を開く。</summary>
internal static class ComputerFolder
{
    public const string Path = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
    public const string Name = "PC";
    public static string Desktop { get; } = Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory);
    public static bool IsPath(string? path) => string.Equals(path, Path, StringComparison.OrdinalIgnoreCase);
    public static string DisplayPath(string path) => IsPath(path) ? Name : path;

    public static string DriveName(DriveInfo drive)
    {
        string label = drive.DriveType switch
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
