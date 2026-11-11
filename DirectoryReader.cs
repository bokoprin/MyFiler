using System.IO.Enumeration;

namespace MyFiler;

internal static class DirectoryReader
{
    public static List<FileEntry> Read(string path, bool showHidden, CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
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
        return new List<FileEntry>(entries);
    }
}
