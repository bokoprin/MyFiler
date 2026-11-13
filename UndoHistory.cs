using System.Security.Cryptography;
using System.Text;
using System.Runtime.InteropServices;
using System.Diagnostics;

namespace MyFiler;

/// <summary>ファイル本体の複製を持たない、ウィンドウ（プロセス）単位の最大20操作の履歴。</summary>
internal static class UndoHistory
{
    internal sealed record Step(string Path, string? RestoreTo, string Fingerprint, string? ShellPath = null);
    private sealed record Entry(string Label, List<Step> Steps, string? Reason = null);
    private static readonly List<Entry> history = new();
    public static bool CanUndo => history.Count > 0 && history[^1].Reason == null;
    public static string Description => history.Count == 0 ? "元に戻す" : history[^1].Reason is { } reason
        ? "元に戻せません（" + reason + "）" : "元に戻す：" + history[^1].Label;
    private static long Estimate(Entry entry) => 128L + entry.Steps.Sum(s => 160L +
        2L * (s.Path.Length + (s.RestoreTo?.Length ?? 0) + (s.ShellPath?.Length ?? 0) + s.Fingerprint.Length));
    private static void Add(Entry entry)
    {
        const long budget = 2 * 1024 * 1024;
        if (Estimate(entry) > budget) { history.Clear(); history.Add(new("", new(), "履歴サイズの上限")); return; }
        history.Add(entry);
        while (history.Count > 20 || history.Sum(Estimate) > budget) history.RemoveAt(0);
    }
    internal static void Clear() => history.Clear();
    internal static void Barrier(string reason) { history.Clear(); Add(new("", new(), reason)); }
    internal static void Record(uint kind, IReadOnlyList<ShellFileOperation.Result> results, bool collision)
    {
        if (results.Count == 0) return;
        if (collision) { Barrier("上書き・フォルダーの結合"); return; }
        if (results.Count > 10_000) { Barrier("履歴の確認範囲を超えた操作"); return; }
        var steps = new List<Step>();
        int remaining = 10_000;
        try
        {
            foreach (var result in results)
            {
                if (result.Destination == null)
                { Barrier("復元先を取得できない操作"); return; }
                var fingerprint = Fingerprint(result.Destination, remaining, out int used);
                remaining -= used;
                steps.Add(new(result.Destination, kind == NativeMethods.FO_COPY ? null : result.Source, fingerprint, result.ShellPath));
            }
            Add(new(kind switch { NativeMethods.FO_COPY => "コピー", NativeMethods.FO_MOVE => "移動", NativeMethods.FO_DELETE => "削除", _ => "名前の変更" }, steps));
        }
        catch (Exception ex) { Program.Log(ex); Barrier("履歴の確認範囲を超えた操作"); }
    }
    internal static void RecordCreatedFolder(string path)
    {
        try { Add(new("フォルダーの作成", [new(path, null, Fingerprint(path))])); }
        catch (Exception ex) { Program.Log(ex); Barrier("履歴を記録できない操作"); }
    }
    // 中身を読まず、名前・サイズ・日時・属性で外部変更を検知する。
    // 大きなツリーは履歴化を断念し、追加の常駐メモリや無制限の走査を避ける。
    internal static string Fingerprint(string path) => Fingerprint(path, 10_000, out _);
    private static string Fingerprint(string path, int maxItems, out int itemCount)
    {
        using var digest = IncrementalHash.CreateHash(HashAlgorithmName.SHA256);
        int count = 0;
        void Read(string item, string relative, int depth = 0)
        {
            if (depth > 128) throw new IOException("履歴の確認範囲を超えました。");
            if (++count > maxItems) throw new IOException("履歴の確認は1操作あたり1万項目までです。");
            var attributes = File.GetAttributes(item);
            bool directory = (attributes & FileAttributes.Directory) != 0;
            long length = directory ? 0 : new FileInfo(item).Length;
            var value = $"{relative}\0{(uint)attributes}\0{length}\0{File.GetLastWriteTimeUtc(item).Ticks}\n";
            digest.AppendData(Encoding.UTF8.GetBytes(value));
            if (directory && (attributes & FileAttributes.ReparsePoint) == 0)
            {
                var children = Directory.EnumerateFileSystemEntries(item).Take(maxItems + 1 - count).ToArray();
                if (children.Length + count > maxItems) throw new IOException("履歴の確認範囲を超えました。");
                Array.Sort(children, StringComparer.OrdinalIgnoreCase);
                foreach (var child in children) Read(child, Path.Combine(relative, Path.GetFileName(child)), depth + 1);
            }
        }
        Read(path, "");
        itemCount = count;
        return Convert.ToHexString(digest.GetHashAndReset());
    }
    private static bool RestoreRecycled(string recyclePath, string target) =>
        FileOperationThread.Execute(IntPtr.Zero, () => RestoreRecycledCore(recyclePath, target));
    private static bool RestoreRecycledCore(string recyclePath, string target)
    {
        object? shell = null, folder = null, items = null;
        try
        {
            shell = Activator.CreateInstance(Type.GetTypeFromProgID("Shell.Application")!);
            folder = ((dynamic)shell!).NameSpace(10);
            items = ((dynamic)folder!).Items();
            int count = ((dynamic)items).Count;
            for (int i = 0; i < count; i++)
            {
                object item = ((dynamic)items).Item(i);
                try
                {
                    if (!FileOps.PathEquals((string)((dynamic)item).Path, recyclePath)) continue;
                    ((dynamic)item).InvokeVerb("undelete");
                    var timer = Stopwatch.StartNew();
                    while (timer.Elapsed < TimeSpan.FromSeconds(30))
                    {
                        if (!File.Exists(recyclePath) && !Directory.Exists(recyclePath) && (File.Exists(target) || Directory.Exists(target)))
                        { RemoveRestoredMetadata(recyclePath, target); return true; }
                        Application.DoEvents(); Thread.Sleep(20);
                    }
                    return false;
                }
                finally { Marshal.ReleaseComObject(item); }
            }
            return false;
        }
        finally
        {
            if (items != null) Marshal.ReleaseComObject(items);
            if (folder != null) Marshal.ReleaseComObject(folder);
            if (shell != null) Marshal.ReleaseComObject(shell);
        }
    }
    private static void RemoveRestoredMetadata(string recycled, string target)
    {
        // Shellの復元後に$Iが残る環境への対処。今回復元した項目の対だけを扱う。
        // $Rがまだ存在する場合、元パスが一致しない場合、未知の形式では何も消さない。
        try
        {
            string name = Path.GetFileName(recycled);
            if (!name.StartsWith("$R", StringComparison.Ordinal) || File.Exists(recycled) || Directory.Exists(recycled)) return;
            var info = Path.Combine(Path.GetDirectoryName(recycled)!, "$I" + name[2..]);
            if (!File.Exists(info) || new FileInfo(info).Length > 128 * 1024) return;
            var bytes = File.ReadAllBytes(info);
            if (bytes.Length < 28) return;
            ulong version = BitConverter.ToUInt64(bytes, 0);
            int offset = version == 1 ? 24 : version == 2 ? 28 : -1;
            if (offset < 0 || (bytes.Length - offset) % 2 != 0) return;
            var original = Encoding.Unicode.GetString(bytes, offset, bytes.Length - offset).TrimEnd('\0');
            if (FileOps.PathEquals(original, target)) File.Delete(info);
        }
        catch (Exception ex) { Program.Log(ex); }
    }
    private static bool busy;
    internal static bool TryUndo(IWin32Window owner, out string? error)
    {
        error = null;
        if (busy) { error = "元に戻す処理を実行中です。"; return false; }
        if (!CanUndo) { error = Description; return false; }
        var entry = history[^1];
        busy = true;
        var window = owner as Control;
        bool enabled = window?.Enabled ?? true;
        if (window != null) window.Enabled = false;
        try
        {
            // 全項目を先に検証し、別のファイルや編集済みのコピーを削除しない。
            int remaining = 10_000;
            foreach (var step in entry.Steps)
            {
                var fingerprint = Fingerprint(step.Path, remaining, out int used); remaining -= used;
                if (fingerprint != step.Fingerprint)
                    throw new IOException("操作後に変更されています。元に戻す処理を中止しました。\n" + step.Path);
                if (step.RestoreTo is { } target && !FileOps.PathEquals(target, step.Path) && (File.Exists(target) || Directory.Exists(target)))
                    throw new IOException("元の場所に同名の項目があります。上書きせず中止しました。\n" + target);
                if (step.RestoreTo is { } destination && !Directory.Exists(Path.GetDirectoryName(destination)))
                    throw new IOException("元のフォルダーが見つかりません。\n" + destination);
            }
            while (entry.Steps.Count > 0)
            {
                var step = entry.Steps[^1];
                bool ok = step.RestoreTo != null && step.Path.Contains(@"\$Recycle.Bin\", StringComparison.OrdinalIgnoreCase)
                    ? RestoreRecycled(step.Path, step.RestoreTo)
                    : step.RestoreTo == null
                    ? ShellFileOperation.Run(owner.Handle, NativeMethods.FO_DELETE, [step.Path], null, 0x80000 | 0x40 | 0x10, out _)
                    : ShellFileOperation.Run(owner.Handle, NativeMethods.FO_RENAME, [step.ShellPath ?? step.Path], step.RestoreTo, 0x40, out _);
                if (!ok) { error = "元に戻す処理が中断されました。残りの項目は再実行できます。"; return false; }
                entry.Steps.RemoveAt(entry.Steps.Count - 1);
            }
            history.Remove(entry);
            return true;
        }
        catch (Exception ex) { Program.Log(ex); error = ex.Message; return false; }
        finally { busy = false; if (window != null && !window.IsDisposed) window.Enabled = enabled; }
    }
}
