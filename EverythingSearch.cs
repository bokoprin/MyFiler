using System.Diagnostics;
using Microsoft.Win32;

namespace MyFiler;

internal static class EverythingSearch
{
    public static string? FindExecutable(string configured)
    {
        if (!string.IsNullOrWhiteSpace(configured)) return File.Exists(configured) ? configured : null;
        foreach (var folder in new[] { Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles),
            Environment.GetFolderPath(Environment.SpecialFolder.ProgramFilesX86), AppContext.BaseDirectory })
            foreach (var relative in new[] { @"Everything\Everything.exe", @"Everything 1.5a\Everything64.exe", "Everything.exe" })
            {
                var candidate = Path.Combine(folder, relative);
                if (File.Exists(candidate)) return candidate;
            }
        foreach (var hive in new[] { Registry.CurrentUser, Registry.LocalMachine })
        {
            using var key = hive.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\App Paths\Everything.exe");
            if (key?.GetValue("") is string candidate && File.Exists(candidate)) return candidate;
        }
        foreach (var folder in (Environment.GetEnvironmentVariable("PATH") ?? "").Split(Path.PathSeparator))
        {
            var candidate = Path.Combine(folder.Trim().Trim('"'), "Everything.exe");
            if (File.Exists(candidate)) return candidate;
        }
        return null;
    }

    internal static ProcessStartInfo CreateStartInfo(string executable, string folder)
    {
        var start = new ProcessStartInfo(executable) { UseShellExecute = false };
        start.ArgumentList.Add("-newwindow");
        start.ArgumentList.Add("-path");
        start.ArgumentList.Add(folder);
        return start;
    }

    public static void Open(IWin32Window owner, string configured, FilePane pane)
    {
        try
        {
            if (pane.InZip)
            { MessageBox.Show(owner, "ZIP内のフォルダーはEverythingで検索できません。通常のフォルダーに移動してください。", "Everything"); return; }
            var folder = pane.CurrentPath;
            if (!Directory.Exists(folder))
            { MessageBox.Show(owner, "検索するフォルダーが読み込まれていません。", "Everything"); return; }
            var executable = FindExecutable(configured);
            if (executable == null)
            { MessageBox.Show(owner, "Everything.exeが見つかりません。オプション → ショートカットキーの設定 で場所を指定してください。", "Everything"); return; }
            using var process = Process.Start(CreateStartInfo(executable, folder));
        }
        catch (Exception ex)
        {
            Program.Log(ex);
            MessageBox.Show(owner, "Everythingを起動できませんでした。\n" + ex.Message, "Everything");
        }
    }
}
