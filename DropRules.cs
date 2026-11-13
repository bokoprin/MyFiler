namespace MyFiler;

/// <summary>
/// ファイルのドラッグ＆ドロップの規則。一覧・フォルダーツリー・タブ見出しで共通に使う。
///  - 同じドライブなら移動、違うドライブならコピー（エクスプローラーと同じ）
///  - Ctrl でコピー、Shift で移動
///  - 自分自身や自分の中へは落とせない。同じフォルダーへの移動は何もしない
/// 実際のコピー・移動は FileOps 経由なので、元に戻す（Ctrl+Z）の履歴にも残る。
/// </summary>
internal static class DropRules
{
    /// <summary>ドラッグ中のデータに含まれるファイル（無ければ null）。</summary>
    public static string[]? Files(IDataObject? data) =>
        data?.GetData(DataFormats.FileDrop) is string[] { Length: > 0 } files ? files : null;

    public static DragDropEffects Decide(DragEventArgs e, string[] sources, string target) =>
        Decide(e.KeyState, e.AllowedEffect, sources, target);

    public static DragDropEffects Decide(int keyState, DragDropEffects allowed, string[] sources, string target)
    {
        foreach (var s in sources)
        {
            // 自分自身や自分の中へは不可
            if (FileOps.PathEquals(s, target) ||
                target.StartsWith(s.TrimEnd('\\') + "\\", StringComparison.OrdinalIgnoreCase))
                return DragDropEffects.None;
        }
        DragDropEffects effect;
        if ((keyState & 8) != 0) effect = DragDropEffects.Copy;        // Ctrl
        else if ((keyState & 4) != 0) effect = DragDropEffects.Move;   // Shift
        else
        {
            // エクスプローラーと同じ：同じドライブなら移動、違うドライブならコピー
            bool sameRoot = sources.All(s => string.Equals(Path.GetPathRoot(s), Path.GetPathRoot(target), StringComparison.OrdinalIgnoreCase));
            effect = sameRoot ? DragDropEffects.Move : DragDropEffects.Copy;
        }
        if ((allowed & effect) == 0)
            effect = (allowed & DragDropEffects.Copy) != 0 ? DragDropEffects.Copy : DragDropEffects.None;
        if (effect == DragDropEffects.Move && sources.All(s => FileOps.PathEquals(Path.GetDirectoryName(s), target)))
            return DragDropEffects.None;
        return effect;
    }

    /// <summary>
    /// ドロップを実行する。ドラッグ元（エクスプローラー等）を待たせないよう、
    /// ドロップの処理が終わってから（BeginInvoke で）コピー・移動する。
    /// </summary>
    public static void ExecuteLater(Control owner, DragDropEffects effect, string[] sources, string target, Action? done = null)
    {
        if (effect == DragDropEffects.None) return;
        owner.BeginInvoke(() =>
        {
            var window = (IWin32Window?)owner.FindForm() ?? owner;
            if (effect == DragDropEffects.Move) FileOps.Move(window, sources, target);
            else FileOps.Copy(window, sources, target);
            done?.Invoke();
        });
    }
}
