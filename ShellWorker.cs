using System.Collections.Concurrent;

namespace MyFiler;

/// <summary>シェル情報取得はCOM初期化済みの専用STAで直列実行する。</summary>
internal static class ShellWorker
{
    private static readonly BlockingCollection<Action> queue = new(512);
    static ShellWorker()
    {
        var thread = new Thread(() => { Application.OleRequired(); foreach (var action in queue.GetConsumingEnumerable()) action(); })
            { IsBackground = true, Name = "MyFiler shell metadata" };
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
    }
    public static Task<T> Run<T>(Func<T> read)
    {
        var completion = new TaskCompletionSource<T>(TaskCreationOptions.RunContinuationsAsynchronously);
        Action action = () => { try { completion.SetResult(read()); } catch (Exception ex) { completion.SetException(ex); } };
        if (!queue.TryAdd(action)) completion.SetException(new InvalidOperationException("シェル情報取得の待機上限に達しました。"));
        return completion.Task;
    }
}
