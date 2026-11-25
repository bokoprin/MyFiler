using System.Diagnostics;

namespace MyFiler;

/// <summary>
/// 現在のフォルダーを外部アプリ（Neovim・ターミナル・WSL）で開く。
/// ショートカットキーは Shortcuts.All の OpenNeovim / OpenTerminal / OpenWsl で割り当てる（オプション → ショートカットキーの設定）。
/// </summary>
internal static class ExternalApps
{
    public static string? FindNeovim(string configured)
    {
        if (!string.IsNullOrWhiteSpace(configured)) return File.Exists(configured) ? configured : null;
        if (FindInPath("nvim.exe") is { } found) return found;
        foreach (var root in new[] { Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles),
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData) })
        {
            var candidate = Path.Combine(root, "Neovim", "bin", "nvim.exe");
            if (File.Exists(candidate)) return candidate;
        }
        return null;
    }

    /// <summary>
    /// nvim を対象フォルダーを作業フォルダーにして起動する。MyFiler はコンソールを持たないため、
    /// Windows が新しいコンソール（既定のターミナル。Windows 11 では Windows Terminal に設定可）を割り当てる。
    /// </summary>
    internal static ProcessStartInfo CreateNeovimStartInfo(string executable, string folder)
    {
        var start = new ProcessStartInfo(executable) { UseShellExecute = false, WorkingDirectory = folder };
        start.ArgumentList.Add(".");
        return start;
    }

    /// <summary>
    /// フォルダーを WSL 側の nvim で開く。普段使う WSL の Neovim 設定（grep・定義ジャンプ・セッション等）をそのまま使うため。
    /// WSL 内のフォルダー（\\wsl.localhost\ディストリビューション\...）は、そのディストリビューションの Linux パスで開く。
    /// 通常の Windows フォルダーは、既定のディストリビューションで wsl --cd に Windows のパスを渡す（/mnt/c/... に変換される）。
    /// ログインシェル経由で起動し、普段 WSL のターミナルで nvim を使うときと同じ環境変数にする。
    /// nvim は新しい tmux セッションの中で起動する。Neovim の Pi・Cline 連携は tmux のペインを分割して起動するため。
    /// nvim を終了すると tmux セッションも終わる。
    /// </summary>
    internal const string NeovimInTmux = "exec tmux new-session nvim .";

    internal static ProcessStartInfo CreateWslNeovimStartInfo(string wsl, string folder)
    {
        var start = new ProcessStartInfo(wsl) { UseShellExecute = false };
        if (TryParseWslPath(folder, out var distribution, out var linuxFolder))
        {
            start.ArgumentList.Add("-d");
            start.ArgumentList.Add(distribution);
            folder = linuxFolder;
        }
        foreach (var argument in new[] { "--cd", folder, "--exec", "bash", "-lic", NeovimInTmux })
            start.ArgumentList.Add(argument);
        return start;
    }

    /// <summary>
    /// WSL 側の nvim で開けるフォルダーか。ドライブ文字のフォルダーと WSL 内のフォルダーは開ける。
    /// \\server\share のようなネットワーク共有は WSL の --cd で開けないため、Windows 版 nvim で開く。
    /// </summary>
    internal static bool CanOpenInWsl(string folder) =>
        TryParseWslPath(folder, out _, out _) || (folder.Length >= 2 && char.IsAsciiLetter(folder[0]) && folder[1] == ':');

    public static void OpenNeovim(IWin32Window owner, string configured, FilePane pane)
    {
        const string title = "Neovim";
        try
        {
            if (CurrentFolder(owner, pane, title) is not { } folder) return;
            var wsl = Path.Combine(Environment.SystemDirectory, "wsl.exe");
            if (CanOpenInWsl(folder))
            {
                if (File.Exists(wsl))
                {
                    using var wslProcess = Process.Start(CreateWslNeovimStartInfo(wsl, folder));
                    return;
                }
                if (TryParseWslPath(folder, out _, out _))
                { MessageBox.Show(owner, "wsl.exeが見つかりません。WSLがインストールされているか確認してください。", title); return; }
                // WSL が無い環境では、従来どおり Windows 版 nvim で開く。
            }
            var executable = FindNeovim(configured);
            if (executable == null)
            { MessageBox.Show(owner, "nvim.exeが見つかりません。オプション → ショートカットキーの設定 で場所を指定してください。", title); return; }
            using var process = Process.Start(CreateNeovimStartInfo(executable, folder));
        }
        catch (Exception ex)
        {
            Program.Log(ex);
            MessageBox.Show(owner, "Neovimを起動できませんでした。\n" + ex.Message, title);
        }
    }

    /// <summary>Windows Terminal（wt.exe）。無ければ null。</summary>
    public static string? FindWindowsTerminal()
    {
        var alias = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Microsoft", "WindowsApps", "wt.exe");
        if (File.Exists(alias)) return alias;
        return FindInPath("wt.exe");
    }

    /// <summary>Windows Terminal が無いときに使うシェル。PowerShell 7 → Windows PowerShell の順。</summary>
    public static string FindShell() => FindInPath("pwsh.exe") ??
        Path.Combine(Environment.SystemDirectory, "WindowsPowerShell", "v1.0", "powershell.exe");

    /// <summary>
    /// Windows Terminal を対象フォルダーで開く。wt は引数中の「;」をコマンド区切りとして扱うため「\;」にする。
    /// </summary>
    internal static ProcessStartInfo CreateTerminalStartInfo(string? windowsTerminal, string shell, string folder)
    {
        if (windowsTerminal != null)
        {
            var start = new ProcessStartInfo(windowsTerminal) { UseShellExecute = false };
            start.ArgumentList.Add("-d");
            start.ArgumentList.Add(folder.Replace(";", "\\;"));
            return start;
        }
        return new ProcessStartInfo(shell) { UseShellExecute = false, WorkingDirectory = folder };
    }

    public static void OpenTerminal(IWin32Window owner, FilePane pane)
    {
        const string title = "ターミナル";
        try
        {
            if (CurrentFolder(owner, pane, title) is not { } folder) return;
            using var process = Process.Start(CreateTerminalStartInfo(FindWindowsTerminal(), FindShell(), folder));
        }
        catch (Exception ex)
        {
            Program.Log(ex);
            MessageBox.Show(owner, "ターミナルを起動できませんでした。\n" + ex.Message, title);
        }
    }

    /// <summary>
    /// WSL を対象フォルダーで開く。通常のフォルダーは wsl --cd に Windows のパスを渡す（/mnt/c/... に変換される）。
    /// \\wsl.localhost\ディストリビューション\... は、そのディストリビューションの Linux パスで開く。
    /// </summary>
    internal static ProcessStartInfo CreateWslStartInfo(string wsl, string folder)
    {
        var start = new ProcessStartInfo(wsl) { UseShellExecute = false };
        if (TryParseWslPath(folder, out var distribution, out var linuxFolder))
        {
            start.ArgumentList.Add("-d");
            start.ArgumentList.Add(distribution);
            start.ArgumentList.Add("--cd");
            start.ArgumentList.Add(linuxFolder);
        }
        else
        {
            start.ArgumentList.Add("--cd");
            start.ArgumentList.Add(folder);
        }
        return start;
    }

    public static void OpenWsl(IWin32Window owner, FilePane pane)
    {
        const string title = "WSL";
        try
        {
            if (CurrentFolder(owner, pane, title) is not { } folder) return;
            var wsl = Path.Combine(Environment.SystemDirectory, "wsl.exe");
            if (!File.Exists(wsl))
            { MessageBox.Show(owner, "wsl.exeが見つかりません。WSLがインストールされているか確認してください。", title); return; }
            using var process = Process.Start(CreateWslStartInfo(wsl, folder));
        }
        catch (Exception ex)
        {
            Program.Log(ex);
            MessageBox.Show(owner, "WSLを起動できませんでした。\n" + ex.Message, title);
        }
    }

    /// <summary>\\wsl.localhost\Ubuntu\home\me（\\wsl$\... も可）を ("Ubuntu", "/home/me") に分ける。</summary>
    internal static bool TryParseWslPath(string folder, out string distribution, out string linuxFolder)
    {
        distribution = linuxFolder = "";
        if (!folder.StartsWith(@"\\")) return false;
        var parts = folder.TrimStart('\\').Split('\\', StringSplitOptions.RemoveEmptyEntries);
        if (parts.Length < 2 || !(parts[0].Equals("wsl$", StringComparison.OrdinalIgnoreCase) ||
            parts[0].Equals("wsl.localhost", StringComparison.OrdinalIgnoreCase))) return false;
        distribution = parts[1];
        linuxFolder = "/" + string.Join('/', parts.Skip(2));
        return true;
    }

    private static string? FindInPath(string fileName)
    {
        foreach (var folder in (Environment.GetEnvironmentVariable("PATH") ?? "").Split(Path.PathSeparator))
        {
            if (string.IsNullOrWhiteSpace(folder)) continue;
            try
            {
                var candidate = Path.Combine(folder.Trim().Trim('"'), fileName);
                if (File.Exists(candidate)) return candidate;
            }
            catch (ArgumentException) { }
        }
        return null;
    }

    private static string? CurrentFolder(IWin32Window owner, FilePane pane, string title)
    {
        if (pane.InZip)
        { MessageBox.Show(owner, "ZIP内のフォルダーは開けません。通常のフォルダーに移動してください。", title); return null; }
        var folder = pane.CurrentPath;
        if (!Directory.Exists(folder))
        { MessageBox.Show(owner, "開くフォルダーが読み込まれていません。", title); return null; }
        return folder;
    }
}
