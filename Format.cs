namespace MyFiler;

/// <summary>画面に出す数値の書式（ステータス欄・空き容量・フォルダーのサイズで共通）。</summary>
internal static class Format
{
    /// <summary>"1.23 GB" のような読みやすいサイズ。1KB 未満は "123 バイト"。</summary>
    public static string Size(long size)
    {
        string[] units = { "バイト", "KB", "MB", "GB", "TB" };
        double v = size;
        int u = 0;
        while (v >= 1024 && u < units.Length - 1) { v /= 1024; u++; }
        return u == 0 ? $"{size:N0} バイト" : $"{v:0.##} {units[u]}";
    }

    /// <summary>一覧の「サイズ」列の書式（エクスプローラーと同じ KB 単位・切り上げ）。</summary>
    public static string ColumnSize(long size) => $"{(size + 1023) / 1024:N0} KB";
}
