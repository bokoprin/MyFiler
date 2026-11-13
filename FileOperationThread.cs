namespace MyFiler;

/// <summary>Shell操作のOLE状態・拡張機能を画面スレッドから分離する。</summary>
internal static class FileOperationThread
{
    private static int busy;
    [ThreadStatic] private static bool worker;
    public static T Execute<T>(IntPtr owner, Func<T> action)
    {
        if (worker) return action();
        if (Interlocked.Exchange(ref busy, 1) != 0) throw new InvalidOperationException("ファイル操作を実行中です。");
        var window = Control.FromHandle(owner);
        bool enabled = window?.Enabled ?? false;
        var completion = new TaskCompletionSource<T>(TaskCreationOptions.RunContinuationsAsynchronously);
        try
        {
            if (window != null) window.Enabled = false;
            var thread = new Thread(() =>
            {
                worker = true;
                try
                {
                    if (Application.OleRequired() != ApartmentState.STA) throw new InvalidOperationException("STAスレッドを初期化できません。");
                    completion.SetResult(action());
                }
                catch (Exception ex) { completion.SetException(ex); }
            }) { IsBackground = true, Name = "MyFiler file operation" };
            thread.SetApartmentState(ApartmentState.STA);
            thread.Start();
            while (!completion.Task.IsCompleted) { Application.DoEvents(); Thread.Sleep(10); }
            return completion.Task.GetAwaiter().GetResult();
        }
        finally
        {
            if (window != null && !window.IsDisposed) window.Enabled = enabled;
            Interlocked.Exchange(ref busy, 0);
        }
    }
}
