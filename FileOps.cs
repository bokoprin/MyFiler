using System.Collections.Specialized;
using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using static MyFiler.NativeMethods;

namespace MyFiler;

/// <summary>
/// ファイル操作。コピー・移動・削除・名前変更は Windows 標準の処理（IFileOperation）を使うので、
/// 進捗ダイアログ・上書き確認・ごみ箱を利用し、成功した操作をMyFilerの履歴に記録する。
/// </summary>
internal static class FileOps
{
    public static void Open(IWin32Window owner, string path)
    {
        try
        {
            Process.Start(new ProcessStartInfo(path)
            {
                UseShellExecute = true,
                WorkingDirectory = Path.GetDirectoryName(path) ?? "",
                ErrorDialog = true, // 関連付けが無いときは「アプリを選択」画面を出す
                ErrorDialogParentHandle = owner.Handle,
            });
        }
        catch (Win32Exception ex) when (ex.NativeErrorCode == 1223) { /* ユーザーがキャンセル */ }
        catch (Exception ex)
        {
            MessageBox.Show(owner, $"開けませんでした:\n{path}\n\n{ex.Message}", "MyFiler",
                MessageBoxButtons.OK, MessageBoxIcon.Warning);
        }
    }

    /// <summary>ショートカット(.lnk)のリンク先を取得。失敗時は null。</summary>
    public static string? ResolveShortcut(string lnkPath)
    {
        object? shell = null, shortcut = null;
        try
        {
            var t = Type.GetTypeFromProgID("WScript.Shell");
            if (t == null) return null;
            shell = Activator.CreateInstance(t);
            dynamic sh = shell!;
            shortcut = sh.CreateShortcut(lnkPath);
            dynamic sc = shortcut!;
            return (string)sc.TargetPath;
        }
        catch { return null; }
        finally
        {
            if (shortcut != null) Marshal.FinalReleaseComObject(shortcut);
            if (shell != null) Marshal.FinalReleaseComObject(shell);
        }
    }

    public static bool Copy(IWin32Window owner, IReadOnlyList<string> sources, string destDir)
    {
        if (sources.Count == 0) return false;
        // 同じフォルダーへの貼り付けは「- コピー」を付けて複製する
        bool sameDir = sources.All(s => PathEquals(Path.GetDirectoryName(s), destDir));
        ushort flags = FOF_ALLOWUNDO;
        if (sameDir) flags |= FOF_RENAMEONCOLLISION;
        return Run(owner, FO_COPY, sources, destDir, flags);
    }

    public static bool Move(IWin32Window owner, IReadOnlyList<string> sources, string destDir)
    {
        var list = sources.Where(s => !PathEquals(Path.GetDirectoryName(s), destDir)).ToList();
        if (list.Count == 0) return false;
        return Run(owner, FO_MOVE, list, destDir, FOF_ALLOWUNDO);
    }

    public static bool Delete(IWin32Window owner, IReadOnlyList<string> paths, bool permanent)
    {
        if (paths.Count == 0) return false;
        // ごみ箱へは確認なし（エクスプローラーと同じ）。完全削除は確認あり。
        ushort flags = permanent
            ? FOF_WANTNUKEWARNING
            : (ushort)(FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING);
        return Run(owner, FO_DELETE, paths, null, flags);
    }

    public static bool Rename(IWin32Window owner, string path, string newName)
    {
        var dir = Path.GetDirectoryName(path) ?? "";
        return Run(owner, FO_RENAME, new[] { path }, Path.Combine(dir, newName), FOF_ALLOWUNDO);
    }

    private static bool Run(IWin32Window owner, uint func, IReadOnlyList<string> from, string? to, ushort flags)
    {
        bool collision = func == FO_RENAME ? to != null && !PathEquals(from[0], to) && (File.Exists(to) || Directory.Exists(to)) :
            to != null && from.Any(path => (File.Exists(Path.Combine(to, Path.GetFileName(path))) || Directory.Exists(Path.Combine(to, Path.GetFileName(path)))) &&
                !(func == FO_COPY && (flags & FOF_RENAMEONCOLLISION) != 0));
        var completed = new List<ShellFileOperation.Result>();
        try
        {
            uint shellFlags = flags;
            if (func == FO_DELETE && (flags & FOF_ALLOWUNDO) != 0) shellFlags |= 0x80000; // recycle
            bool ok = ShellFileOperation.Run(owner.Handle, func, from, to, shellFlags, out completed);
            return ok;
        }
        catch (Exception ex)
        {
            Program.Log(ex);
            MessageBox.Show(owner, "ファイル操作に失敗しました。\n" + ex.Message, "MyFiler");
            return false;
        }
        finally
        {
            // キャンセル前に完了した項目も履歴へ残す。
            if (func == FO_DELETE && (flags & FOF_ALLOWUNDO) == 0 && completed.Count > 0) UndoHistory.Barrier("完全削除");
            else UndoHistory.Record(func, completed, collision);
        }
    }

    public static void ShowProperties(IWin32Window owner, string path)
    {
        var info = new SHELLEXECUTEINFO
        {
            cbSize = Marshal.SizeOf<SHELLEXECUTEINFO>(),
            fMask = SEE_MASK_INVOKEIDLIST,
            hwnd = owner.Handle,
            lpVerb = "properties",
            lpFile = path,
            nShow = 1,
        };
        ShellExecuteEx(ref info);
    }

    public static void OpenTerminal(string dir)
    {
        try
        {
            // Windows Terminal があればそれを使う（"C:\" の末尾 \ が引用符を壊さないように "." を付ける）
            var d = dir.EndsWith('\\') ? dir + "." : dir;
            Process.Start(new ProcessStartInfo("wt.exe", $"-d \"{d}\"") { UseShellExecute = true });
        }
        catch
        {
            Process.Start(new ProcessStartInfo("powershell.exe") { WorkingDirectory = dir, UseShellExecute = true });
        }
    }

    // ---------- クリップボード（エクスプローラーと相互にコピペできる形式） ----------
    public static void SetClipboardFiles(IReadOnlyList<string> paths, bool cut)
    {
        var data = new DataObject();
        var sc = new StringCollection();
        sc.AddRange(paths.ToArray());
        data.SetFileDropList(sc);
        data.SetData("Preferred DropEffect", new MemoryStream(BitConverter.GetBytes(cut ? 2 : 5)));
        Clipboard.SetDataObject(data, true);
    }

    public static (string[] Files, bool Cut) GetClipboardFiles() =>
        TryGetClipboardFiles(out var result) ? result : (Array.Empty<string>(), false);

    internal static bool TryGetClipboardFiles(out (string[] Files, bool Cut) result)
    {
        result = (Array.Empty<string>(), false);
        try
        {
            var data = Clipboard.GetDataObject();
            if (data == null || !data.GetDataPresent(DataFormats.FileDrop)) return true;
            var files = data.GetData(DataFormats.FileDrop) as string[] ?? Array.Empty<string>();
            bool cut = false;
            try
            {
                if (data.GetData("Preferred DropEffect") is MemoryStream ms && ms.Length >= 4)
                {
                    var b = new byte[4];
                    ms.Position = 0;
                    ms.ReadExactly(b);
                    cut = (BitConverter.ToInt32(b) & 2) != 0;
                }
            }
            catch { /* 判定できなければコピー扱い（安全側） */ }
            result = (files, cut);
            return true;
        }
        catch (ExternalException) { return false; }
    }

    public static bool PathEquals(string? a, string? b) =>
        a != null && b != null &&
        string.Equals(a.TrimEnd('\\'), b.TrimEnd('\\'), StringComparison.OrdinalIgnoreCase);
}
