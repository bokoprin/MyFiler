namespace MyFiler;

/// <summary>一覧に表示する1項目（ファイルまたはフォルダー）。</summary>
internal sealed class FileEntry
{
    public required string Name { get; init; }
    // 同じ一覧の親パスを共有し、操作時だけフルパスを組み立てる。
    public required string ParentPath { get; init; }
    public string FullPath => Path.Combine(ParentPath, Name);
    public bool IsDir { get; init; }
    public long Size { get; init; }
    public DateTime Modified { get; init; }
    public FileAttributes Attributes { get; init; }
    /// <summary>ZIP の中の項目なら、ZIP 内でのパス（"dir/file.txt"）。通常のファイルは null。</summary>
    public string? ZipInner { get; init; }

    public string Ext => IsDir ? "" : Path.GetExtension(Name);
    public bool IsHidden => (Attributes & FileAttributes.Hidden) != 0;
}
