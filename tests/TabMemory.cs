using System.Reflection;
using System.Runtime.Loader;
using System.Diagnostics;

internal static class TabMemory
{
    public static void Run(string assemblyPath, string root)
    {
        var context = new AssemblyLoadContext("memory-probe", true);
        var assembly = context.LoadFromAssemblyPath(Path.GetFullPath(assemblyPath));
        var type = assembly.GetType("MyFiler.PaneGroup")!;
        using var group = (Control)Activator.CreateInstance(type)!;
        using var form = new Form(); form.Controls.Add(group); form.Show();
        var add = type.GetMethod("AddTab")!;
        add.Invoke(group, [root, true, 0, true]);
        for (int i = 0; i < 100; i++) { Application.DoEvents(); Thread.Sleep(5); }
        long before = GC.GetTotalMemory(true);
        using var process = Process.GetCurrentProcess(); process.Refresh();
        long privateBefore = process.PrivateMemorySize64; int handlesBefore = process.HandleCount;
        for (int i = 0; i < 49; i++) add.Invoke(group, [root, false, 0, true]);
        Application.DoEvents();
        long after = GC.GetTotalMemory(true); process.Refresh();
        Console.WriteLine($"49 background tabs: managed +{(after-before)/1024.0:F1} KiB; private +{(process.PrivateMemorySize64-privateBefore)/1024.0:F1} KiB; handles +{process.HandleCount-handlesBefore}");
        GC.KeepAlive(group);
    }
}
