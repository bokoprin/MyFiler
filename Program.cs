using System.Diagnostics;

namespace MyFiler;

internal static class Program
{
    private const string WindowBoundsOption = "--new-window-bounds";

    [STAThread]
    private static void Main(string[] args)
    {
        // 引数 = 開くフォルダー（既定のファイラーとして呼ばれたとき等）
        Rectangle? windowBounds = null;
        if (args is [WindowBoundsOption, var left, var top, var width, var height, _] &&
            int.TryParse(left, out int x) && int.TryParse(top, out int y) &&
            int.TryParse(width, out int w) && int.TryParse(height, out int h) && w > 0 && h > 0)
        {
            windowBounds = new Rectangle(x, y, w, h);
        }
        var startPath = CleanArg(windowBounds.HasValue ? args[5] : string.Join(" ", args));
        // 設定ファイルの読み込みと、最初に開くフォルダーの読み取りを、画面の準備と並行して別スレッドで始める
        var startup = Task.Run(() => LoadSettingsAndPrefetch(startPath));

        // 想定外のエラーでアプリごと落ちないようにする（内容は error.log に残す）
        Application.SetUnhandledExceptionMode(UnhandledExceptionMode.CatchException);
        Application.ThreadException += (s, e) => ReportError(e.Exception);
        AppDomain.CurrentDomain.UnhandledException += (s, e) =>
        {
            if (e.ExceptionObject is Exception ex) Log(ex);
        };

        ApplicationConfiguration.Initialize();
        if (SystemFonts.MessageBoxFont is { } font) Application.SetDefaultFont(font);
        Application.Run(new MainForm(startPath, initialSettings: startup.GetAwaiter().GetResult(), startupBounds: windowBounds));
    }

    private static Settings LoadSettingsAndPrefetch(string? startPath)
    {
        var settings = Settings.Load();
        if (settings.ShowTree) ComputerFolder.PrefetchDrives();
        // 最初に表示するのは、パス指定があればそのフォルダー、無ければ前回の左（上）側で選ばれていたタブ
        var first = startPath ?? settings.Tabs1?.ElementAtOrDefault(settings.TabIndex1)?.Path ?? settings.Pane1?.Path;
        if (!string.IsNullOrEmpty(first) && !first.Contains(".zip", StringComparison.OrdinalIgnoreCase))
            DirectoryReader.Prefetch(first, settings.ShowHidden);
        if (settings.DualPane)
        {
            var second = settings.Tabs2?.ElementAtOrDefault(settings.TabIndex2)?.Path ?? settings.Pane2?.Path;
            if (!string.IsNullOrEmpty(second) && !second.Contains(".zip", StringComparison.OrdinalIgnoreCase))
                DirectoryReader.Prefetch(second, settings.ShowHidden);
        }
        return settings;
    }

    /// <summary>現在と同じ実行ファイルで、独立したウィンドウを開く。</summary>
    public static void OpenNewWindow(string path, Rectangle bounds)
    {
        try
        {
            var executable = Environment.ProcessPath ?? throw new InvalidOperationException("実行ファイルの場所を取得できません。");
            var start = new ProcessStartInfo(executable) { UseShellExecute = false };
            // dotnet MyFiler.dll で起動した場合にも対応する。
            if (Path.GetFileNameWithoutExtension(executable).Equals("dotnet", StringComparison.OrdinalIgnoreCase))
                start.ArgumentList.Add(typeof(Program).Assembly.Location);
            start.ArgumentList.Add(WindowBoundsOption);
            start.ArgumentList.Add(bounds.X.ToString(System.Globalization.CultureInfo.InvariantCulture));
            start.ArgumentList.Add(bounds.Y.ToString(System.Globalization.CultureInfo.InvariantCulture));
            start.ArgumentList.Add(bounds.Width.ToString(System.Globalization.CultureInfo.InvariantCulture));
            start.ArgumentList.Add(bounds.Height.ToString(System.Globalization.CultureInfo.InvariantCulture));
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
