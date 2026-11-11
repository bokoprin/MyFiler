namespace MyFiler;

internal static class Program
{
    [STAThread]
    private static void Main(string[] args)
    {
        // 引数 = 開くフォルダー（既定のファイラーとして呼ばれたとき等）
        var startPath = CleanArg(string.Join(" ", args));

        // 既に起動していれば、そちらにパスを渡して終了
        bool primary = SingleInstance.TryBecomePrimary();
        if (!primary && SingleInstance.SendToPrimary(startPath ?? "")) return;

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
        Application.Run(new MainForm(startPath, primary));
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
