using System.Runtime.InteropServices;

namespace MyFiler;

/// <summary>Shellが確定したコピー先・ごみ箱内の項目を取得するファイル操作。</summary>
internal static class ShellFileOperation
{
    internal sealed record Result(string Source, string? Destination, string? ShellPath = null);
    internal static bool Run(IntPtr owner, uint kind, IReadOnlyList<string> sources, string? destination,
        uint flags, out List<Result> completed)
    {
        var result = FileOperationThread.Execute(owner, () =>
        {
            var results = new List<Result>();
            try { bool ok = RunCore(owner, kind, sources, destination, flags, out results); return (ok, results, error: (Exception?)null); }
            catch (Exception ex) { return (ok: false, results, error: ex); }
        });
        completed = result.results;
        if (result.error != null) throw result.error;
        return result.ok;
    }
    private static bool RunCore(IntPtr owner, uint kind, IReadOnlyList<string> sources, string? destination,
        uint flags, out List<Result> completed)
    {
        var sink = new Sink(sources);
        var operation = (IOperation)Activator.CreateInstance(Type.GetTypeFromCLSID(new Guid("3AD05575-8857-4850-9277-11B85BDB8E09"))!)!;
        var items = new List<IItem>();
        IItem? folder = null;
        try
        {
            Marshal.ThrowExceptionForHR(operation.SetOwnerWindow(owner));
            Marshal.ThrowExceptionForHR(operation.SetOperationFlags(flags));
            if (destination != null)
                folder = Item(kind == NativeMethods.FO_RENAME ? Path.GetDirectoryName(destination)! : destination);
            foreach (var path in sources)
            {
                var item = Item(path); items.Add(item);
                int result = kind switch
                {
                    NativeMethods.FO_COPY => operation.CopyItem(item, folder!, null, sink),
                    NativeMethods.FO_MOVE => operation.MoveItem(item, folder!, null, sink),
                    NativeMethods.FO_RENAME => FileOps.PathEquals(Path.GetDirectoryName(path), Path.GetDirectoryName(destination))
                        ? operation.RenameItem(item, Path.GetFileName(destination)!, sink)
                        : operation.MoveItem(item, folder!, Path.GetFileName(destination)!, sink),
                    NativeMethods.FO_DELETE => operation.DeleteItem(item, sink),
                    _ => throw new ArgumentOutOfRangeException(nameof(kind)),
                };
                Marshal.ThrowExceptionForHR(result);
            }
            int hr = operation.PerformOperations();
            Marshal.ThrowExceptionForHR(operation.GetAnyOperationsAborted(out bool aborted));
            return hr >= 0 && !aborted;
        }
        finally
        {
            completed = sink.Completed;
            foreach (var item in items) Marshal.ReleaseComObject(item);
            if (folder != null) Marshal.ReleaseComObject(folder);
            Marshal.ReleaseComObject(operation);
        }
    }
    private static IItem Item(string path)
    {
        var id = typeof(IItem).GUID;
        Marshal.ThrowExceptionForHR(SHCreateItemFromParsingName(path, IntPtr.Zero, ref id, out var item));
        return item;
    }
    private static string? Name(IItem? item, uint format = 0x80058000)
    {
        if (item == null) return null;
        if (item.GetDisplayName(format, out var pointer) < 0) return null; // SIGDN_FILESYSPATH
        try { return Marshal.PtrToStringUni(pointer); } finally { Marshal.FreeCoTaskMem(pointer); }
    }
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    private static extern int SHCreateItemFromParsingName(string path, IntPtr binding, ref Guid id, out IItem item);

    [ComVisible(true), ClassInterface(ClassInterfaceType.None)]
    private sealed class Sink(IReadOnlyList<string> sources) : ISink
    {
        public List<Result> Completed { get; } = new();
        private readonly HashSet<string> targets = new(sources, StringComparer.OrdinalIgnoreCase);
        private void Done(IItem item, int hr, IItem? created)
        {
            try
            {
                var path = Name(item);
                if (hr >= 0 && path != null && targets.Contains(path) &&
                    (created != null || (!File.Exists(path) && !Directory.Exists(path))))
                    Completed.Add(new(path, Name(created), Name(created, 0x80028000)));
            }
            finally
            {
                // 完了通知で受け取った新規項目をSTAが生きている間に解放する。
                if (created != null) Marshal.ReleaseComObject(created);
            }
        }

        public int StartOperations() => 0;
        public int FinishOperations(int hr) => 0;
        public int PreRenameItem(uint flags, IItem item, string name) => 0;
        public int PostRenameItem(uint flags, IItem item, string name, int hr, IItem? created) { Done(item, hr, created); return 0; }
        public int PreMoveItem(uint flags, IItem item, IItem folder, string? name) => 0;
        public int PostMoveItem(uint flags, IItem item, IItem folder, string? name, int hr, IItem? created) { Done(item, hr, created); return 0; }
        public int PreCopyItem(uint flags, IItem item, IItem folder, string? name) => 0;
        public int PostCopyItem(uint flags, IItem item, IItem folder, string? name, int hr, IItem? created) { Done(item, hr, created); return 0; }
        public int PreDeleteItem(uint flags, IItem item) => 0;
        public int PostDeleteItem(uint flags, IItem item, int hr, IItem? created) { Done(item, hr, created); return 0; }
        public int PreNewItem(uint flags, IItem folder, string name) => 0;
        public int PostNewItem(uint flags, IItem folder, string name, string? template, uint attributes, int hr, IItem? created) => 0;
        public int UpdateProgress(uint total, uint done) => 0;
        public int ResetTimer() => 0;
        public int PauseTimer() => 0;
        public int ResumeTimer() => 0;
    }
    [ComImport, Guid("43826D1E-E718-42EE-BC55-A1E261C37BFE"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    internal interface IItem
    {
        [PreserveSig] int BindToHandler(IntPtr context, ref Guid handler, ref Guid id, out IntPtr result);
        [PreserveSig] int GetParent(out IItem parent);
        [PreserveSig] int GetDisplayName(uint format, out IntPtr name);
        [PreserveSig] int GetAttributes(uint mask, out uint attributes);
        [PreserveSig] int Compare(IItem other, uint hint, out int order);
    }
    [ComVisible(true), Guid("04B0F1A7-9490-44BC-96E1-4296A31252E2"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    internal interface ISink
    {
        [PreserveSig] int StartOperations();
        [PreserveSig] int FinishOperations(int hr);
        [PreserveSig] int PreRenameItem(uint flags, IItem item, [MarshalAs(UnmanagedType.LPWStr)] string name);
        [PreserveSig] int PostRenameItem(uint flags, IItem item, [MarshalAs(UnmanagedType.LPWStr)] string name, int hr, IItem? created);
        [PreserveSig] int PreMoveItem(uint flags, IItem item, IItem folder, [MarshalAs(UnmanagedType.LPWStr)] string? name);
        [PreserveSig] int PostMoveItem(uint flags, IItem item, IItem folder, [MarshalAs(UnmanagedType.LPWStr)] string? name, int hr, IItem? created);
        [PreserveSig] int PreCopyItem(uint flags, IItem item, IItem folder, [MarshalAs(UnmanagedType.LPWStr)] string? name);
        [PreserveSig] int PostCopyItem(uint flags, IItem item, IItem folder, [MarshalAs(UnmanagedType.LPWStr)] string? name, int hr, IItem? created);
        [PreserveSig] int PreDeleteItem(uint flags, IItem item);
        [PreserveSig] int PostDeleteItem(uint flags, IItem item, int hr, IItem? created);
        [PreserveSig] int PreNewItem(uint flags, IItem folder, [MarshalAs(UnmanagedType.LPWStr)] string name);
        [PreserveSig] int PostNewItem(uint flags, IItem folder, [MarshalAs(UnmanagedType.LPWStr)] string name, [MarshalAs(UnmanagedType.LPWStr)] string? template, uint attributes, int hr, IItem? created);
        [PreserveSig] int UpdateProgress(uint total, uint done);
        [PreserveSig] int ResetTimer();
        [PreserveSig] int PauseTimer();
        [PreserveSig] int ResumeTimer();
    }
    [ComImport, Guid("947AAB5F-0A5C-4C13-B4D6-4BF7836FC9F8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IOperation
    {
        [PreserveSig] int Advise(ISink sink, out uint cookie);
        [PreserveSig] int Unadvise(uint cookie);
        [PreserveSig] int SetOperationFlags(uint flags);
        [PreserveSig] int SetProgressMessage([MarshalAs(UnmanagedType.LPWStr)] string message);
        [PreserveSig] int SetProgressDialog([MarshalAs(UnmanagedType.IUnknown)] object dialog);
        [PreserveSig] int SetProperties([MarshalAs(UnmanagedType.IUnknown)] object properties);
        [PreserveSig] int SetOwnerWindow(IntPtr owner);
        [PreserveSig] int ApplyPropertiesToItem(IItem item);
        [PreserveSig] int ApplyPropertiesToItems([MarshalAs(UnmanagedType.IUnknown)] object items);
        [PreserveSig] int RenameItem(IItem item, [MarshalAs(UnmanagedType.LPWStr)] string name, ISink? sink);
        [PreserveSig] int RenameItems([MarshalAs(UnmanagedType.IUnknown)] object items, [MarshalAs(UnmanagedType.LPWStr)] string name);
        [PreserveSig] int MoveItem(IItem item, IItem folder, [MarshalAs(UnmanagedType.LPWStr)] string? name, ISink? sink);
        [PreserveSig] int MoveItems([MarshalAs(UnmanagedType.IUnknown)] object items, IItem folder);
        [PreserveSig] int CopyItem(IItem item, IItem folder, [MarshalAs(UnmanagedType.LPWStr)] string? name, ISink? sink);
        [PreserveSig] int CopyItems([MarshalAs(UnmanagedType.IUnknown)] object items, IItem folder);
        [PreserveSig] int DeleteItem(IItem item, ISink? sink);
        [PreserveSig] int DeleteItems([MarshalAs(UnmanagedType.IUnknown)] object items);
        [PreserveSig] int NewItem(IItem folder, uint attributes, [MarshalAs(UnmanagedType.LPWStr)] string name, [MarshalAs(UnmanagedType.LPWStr)] string? template, ISink? sink);
        [PreserveSig] int PerformOperations();
        [PreserveSig] int GetAnyOperationsAborted([MarshalAs(UnmanagedType.Bool)] out bool aborted);
    }
}
