namespace MyFiler;

/// <summary>一覧に表示する1項目。</summary>
internal sealed class FileEntry
{
    public required string Name { get; init; }
    // 同じ一覧の親パスを共有し、操作時だけフルパスを組み立てる。
    public required string ParentPath { get; init; }
    // PC やドライブは、表示名から場所を組み立てられない。
    public string? LocationPath { get; init; }
    public string FullPath => LocationPath ?? Path.Combine(ParentPath, Name);
    public string SelectionKey => LocationPath ?? Name;
    public bool IsComputer => ComputerFolder.IsPath(LocationPath);
    public bool CanNavigate => IsDir || IsComputer;
    public bool IsDir { get; init; }
    public long Size { get; init; }
    public DateTime Modified { get; init; }
    public FileAttributes Attributes { get; init; }
    /// <summary>ZIP の中の項目なら、ZIP 内でのパス（"dir/file.txt"）。通常のファイルは null。</summary>
    public string? ZipInner { get; init; }

    public string Ext => CanNavigate ? "" : Path.GetExtension(Name);
    public bool IsHidden => (Attributes & FileAttributes.Hidden) != 0;
}
