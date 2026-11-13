using System.Diagnostics;

namespace MyFiler;

internal static class Program
{
    [STAThread]
    private static void Main(string[] args)
    {
        // 引数 = 開くフォルダー（既定のファイラーとして呼ばれたとき等）
        var startPath = CleanArg(string.Join(" ", args));

        // 想定外のエラーでアプリごと落ちないようにする（内容は error.log に残す）
        Application.SetUnhandledExceptionMode(UnhandledExceptionMode.CatchException);
        Application.ThreadException += (s, e) => ReportError(e.Exception);
        AppDomain.CurrentDomain.UnhandledException += (s, e) =>
        {
            if (e.ExceptionObject is Exception ex) Log(ex);
        };

        ApplicationConfiguration.Initialize();
        if (SystemFonts.MessageBoxFont is { } font) Application.SetDefaultFont(font);
        Task.Run(ZipSupport.CleanupTemp);
        Application.Run(new MainForm(startPath));
    }

    /// <summary>現在と同じ実行ファイルで、独立したウィンドウを開く。</summary>
    public static void OpenNewWindow(string path)
    {
        try
        {
            var executable = Environment.ProcessPath ?? throw new InvalidOperationException("実行ファイルの場所を取得できません。");
            var start = new ProcessStartInfo(executable) { UseShellExecute = false };
            // dotnet MyFiler.dll で起動した場合にも対応する。
            if (Path.GetFileNameWithoutExtension(executable).Equals("dotnet", StringComparison.OrdinalIgnoreCase))
                start.ArgumentList.Add(typeof(Program).Assembly.Location);
            start.ArgumentList.Add(path);
            using var process = Process.Start(start);
        }
        catch (Exception ex) { ReportError(ex); }
    }

    /// <summary>
    /// コマンドライン引数を整える。"C:\" は引数の解釈で C:" になってしまうので戻す。
    /// </summary>
    public static string? CleanArg(string? arg)
    {
        if (string.IsNullOrWhiteSpace(arg)) return null;
        var s = arg.Trim().Trim('"').Trim();
        if (s.Length == 2 && s[1] == ':') s += "\\";
        return s.Length == 0 ? null : s;
    }

    public static string LogPath => Path.Combine(Settings.Dir, "error.log");

    public static void Log(Exception ex)
    {
        try
        {
            Directory.CreateDirectory(Settings.Dir);
            File.AppendAllText(LogPath, $"[{DateTime.Now:yyyy-MM-dd HH:mm:ss}] {ex}\r\n\r\n");
        }
        catch { /* ログ書き込み失敗は無視 */ }
    }

    private static void ReportError(Exception ex)
    {
        Log(ex);
        MessageBox.Show(
            $"エラーが発生しました（アプリは動作を続けます）。\n\n{ex.Message}\n\n詳細: {LogPath}",
            "MyFiler", MessageBoxButtons.OK, MessageBoxIcon.Error);
    }
}
