using System.Diagnostics;
using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Text;

namespace MyFiler;

/// <summary>
/// 多重起動の防止。2つ目以降の起動では、開きたいフォルダーを1つ目に渡して終了する
/// （1つ目は新しいタブで開く）。フォルダーのダブルクリックで毎回ウィンドウが増えないようにするため。
/// </summary>
internal static class SingleInstance
{
    private static readonly string Id =
        $"MyFiler-{Environment.UserName}-{Process.GetCurrentProcess().SessionId}";
    private static Mutex? mutex;

    public static bool TryBecomePrimary()
    {
        mutex = new Mutex(true, @"Local\" + Id, out bool created);
        return created;
    }

    /// <summary>1つ目のインスタンスへパスを送る。送れなければ false。</summary>
    public static bool SendToPrimary(string path)
    {
        try
        {
            using var client = new NamedPipeClientStream(".", Id, PipeDirection.Out, PipeOptions.CurrentUserOnly);
            client.Connect(3000);
            AllowSetForegroundWindow(-1); // 1つ目のウィンドウを前面に出せるようにする
            using var writer = new StreamWriter(client, new UTF8Encoding(false));
            writer.WriteLine(path);
            writer.Flush();
            return true;
        }
        catch { return false; }
    }

    /// <summary>受信待ちを開始する。onMessage は別スレッドから呼ばれる。</summary>
    public static void StartServer(Action<string> onMessage)
    {
        var thread = new Thread(() =>
        {
            while (true)
            {
                try
                {
                    using var server = new NamedPipeServerStream(Id, PipeDirection.In, 1,
                        PipeTransmissionMode.Byte, PipeOptions.CurrentUserOnly);
                    server.WaitForConnection();
                    using var reader = new StreamReader(server, Encoding.UTF8);
                    onMessage(reader.ReadLine() ?? "");
                }
                catch (Exception ex)
                {
                    Program.Log(ex);
                    Thread.Sleep(1000);
                }
            }
        })
        { IsBackground = true, Name = "MyFiler single-instance" };
        thread.Start();
    }

    [DllImport("user32.dll")]
    private static extern bool AllowSetForegroundWindow(int dwProcessId);
}
