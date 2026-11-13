using System.Reflection;
using MyFiler;

internal static class UndoTabChecks
{
    private static void Check(bool ok, string label) { if (!ok) throw new Exception(label); Console.WriteLine("OK: " + label); }
    private static void Undo(IWin32Window owner)
    { Check(UndoHistory.TryUndo(owner, out var error), "undo succeeded: " + error); }
    public static void Run(string root)
    {
        using var form = new Form { Width = 1100 }; form.Show();
        UndoHistory.Clear();
        var a = Path.Combine(root, "日本語 空白 A"); var b = Path.Combine(root, "B");
        Directory.CreateDirectory(a); Directory.CreateDirectory(b);
        var file = Path.Combine(a, "元.txt"); File.WriteAllText(file, "original");
        Check(FileOps.Rename(form, file, "変更.txt"), "rename");
        Check(UndoHistory.CanUndo, "rename recorded"); Undo(form);
        Check(File.ReadAllText(file) == "original" && !File.Exists(Path.Combine(a, "変更.txt")), "rename undone");
        Check(FileOps.Move(form, [file], b), "move"); Undo(form);
        Check(File.ReadAllText(file) == "original" && !File.Exists(Path.Combine(b, "元.txt")), "move undone");
        Check(FileOps.Copy(form, [file], b), "copy"); Undo(form);
        Check(File.Exists(file) && !File.Exists(Path.Combine(b, "元.txt")), "copy undone");
        Check(FileOps.Delete(form, [file], false), "delete to recycle bin");
        Check(!File.Exists(file) && UndoHistory.CanUndo, "recycle location recorded");
        var history = (System.Collections.IList)typeof(UndoHistory).GetField("history", BindingFlags.Static | BindingFlags.NonPublic)!.GetValue(null)!;
        var last = history[history.Count - 1]!;
        var steps = (List<UndoHistory.Step>)last.GetType().GetProperty("Steps")!.GetValue(last)!;
        var recycledPath = steps[0].Path;
        var recycleInfo = Path.Combine(Path.GetDirectoryName(recycledPath)!, "$I" + Path.GetFileName(recycledPath)[2..]);
        Undo(form);
        var recycleWait = System.Diagnostics.Stopwatch.StartNew();
        while (File.Exists(recycleInfo) && recycleWait.Elapsed.TotalSeconds < 5) { Application.DoEvents(); Thread.Sleep(20); }
        Check(!File.Exists(recycleInfo), "recycle metadata removed on restore");
        Check(File.ReadAllText(file) == "original", "deleted file restored");
        Check(FileOps.Copy(form, [file], a), "copy to same folder");
        Check(Directory.GetFiles(a).Length == 2, "shell generated duplicate name"); Undo(form);
        Check(Directory.GetFiles(a).Length == 1 && File.Exists(file), "duplicate copy undone");
        var created = Path.Combine(a, "created"); Directory.CreateDirectory(created); UndoHistory.RecordCreatedFolder(created); Undo(form);
        Check(!Directory.Exists(created), "new folder undone");
        Check(FileOps.Copy(form, [file], b), "copy before modification");
        var copy = Path.Combine(b, "元.txt"); File.AppendAllText(copy, "changed");
        Check(!UndoHistory.TryUndo(form, out _) && File.ReadAllText(copy).EndsWith("changed"), "modified copy protected");
        UndoHistory.Clear();
        var dir = Path.Combine(a, "dir"); Directory.CreateDirectory(dir); File.WriteAllText(Path.Combine(dir, "child.txt"), "child");
        Check(FileOps.Move(form, [dir], b), "directory move"); Undo(form);
        Check(File.ReadAllText(Path.Combine(dir, "child.txt")) == "child", "directory move undone");
        var deletion = Path.Combine(a, "deleteDir"); Directory.CreateDirectory(deletion);
        File.WriteAllText(Path.Combine(deletion, "nested.txt"), "nested");
        Check(FileOps.Delete(form, [deletion], false), "directory recycled"); Undo(form);
        Check(File.ReadAllText(Path.Combine(deletion, "nested.txt")) == "nested", "directory restored");
        var first = Path.Combine(a, "batch1.txt"); var second = Path.Combine(a, "batch2.txt");
        File.WriteAllText(first, "one"); File.WriteAllText(second, "two");
        Check(FileOps.Copy(form, [first, second], b), "batch copy"); Undo(form);
        Check(!File.Exists(Path.Combine(b, "batch1.txt")) && !File.Exists(Path.Combine(b, "batch2.txt")) && File.Exists(first) && File.Exists(second), "batch undone together");
        var conflict = Path.Combine(a, "conflict.txt"); File.WriteAllText(conflict, "old");
        Check(FileOps.Move(form, [conflict], b), "move before conflict"); File.WriteAllText(conflict, "new");
        Check(!UndoHistory.TryUndo(form, out _) && File.ReadAllText(conflict) == "new" && File.ReadAllText(Path.Combine(b, "conflict.txt")) == "old", "restore conflict preserves both files");
        UndoHistory.Clear();
        for (int i = 0; i < 23; i++) { var folder = Path.Combine(a, "history" + i); Directory.CreateDirectory(folder); UndoHistory.RecordCreatedFolder(folder); }
        for (int i = 0; i < 20; i++)
            if (!UndoHistory.TryUndo(form, out var failure)) throw new Exception(failure);
        Check(Application.OleRequired() == ApartmentState.STA, "UI remains STA after repeated shell operations");
        Check(!UndoHistory.CanUndo && Directory.Exists(Path.Combine(a, "history0")), "history bounded to 20 operations");
        using var group = new PaneGroup { Dock = DockStyle.Fill }; form.Controls.Add(group);
        group.Restore([new() { Path = a }, new() { Path = b }, new() { Path = root }], 0, root);
        var pane = group.Current;
        var original = group.GetState().Select(s => s.Path).ToArray();
        form.PerformLayout(); Application.DoEvents();
        var tabs = (TabControl)typeof(PaneGroup).GetField("tabs", BindingFlags.Instance | BindingFlags.NonPublic)!.GetValue(group)!;
        typeof(PaneGroup).GetField("draggedPage", BindingFlags.Instance | BindingFlags.NonPublic)!.SetValue(group, tabs.TabPages[0]);
        var token = (string)typeof(PaneGroup).GetField("dragToken", BindingFlags.Instance | BindingFlags.NonPublic)!.GetValue(group)!;
        var rectangle = tabs.GetTabRect(2); var point = tabs.PointToScreen(new Point(rectangle.Right - 2, rectangle.Top + rectangle.Height / 2));
        var drag = new DragEventArgs(new DataObject("MyFiler.Tab", token), 1, point.X, point.Y, DragDropEffects.Move, DragDropEffects.None);
        typeof(PaneGroup).GetMethod("OnTabDragOver", BindingFlags.Instance | BindingFlags.NonPublic)!.Invoke(group, [tabs, drag]);
        Check(drag.Effect == DragDropEffects.Move, "tab drag accepted");
        typeof(PaneGroup).GetMethod("OnTabDragDrop", BindingFlags.Instance | BindingFlags.NonPublic)!.Invoke(group, [tabs, drag]);
        typeof(PaneGroup).GetField("draggedPage", BindingFlags.Instance | BindingFlags.NonPublic)!.SetValue(group, null);
        Check(group.GetState().Select(s => s.Path).SequenceEqual([original[1], original[2], original[0]]), "tab moved to end");
        Check(group.SelectedIndex == 2 && ReferenceEquals(group.Current, pane), "selected tab and shared pane preserved");
        group.MoveTab(2, 0);
        Check(group.GetState().Select(s => s.Path).SequenceEqual(original), "tab moved back");
        using var restored = new PaneGroup(); restored.Restore(group.GetState(), group.SelectedIndex, root);
        Check(restored.GetState().Select(s => s.Path).SequenceEqual(original), "tab order persists through restore");
        using var main = new MainForm(a, saveSettings: static (_, _, _, _) => { }); main.Show(); Application.DoEvents();
        var group1 = (PaneGroup)typeof(MainForm).GetField("group1", BindingFlags.Instance | BindingFlags.NonPublic)!.GetValue(main)!;
        var settings = (Settings)typeof(MainForm).GetField("settings", BindingFlags.Instance | BindingFlags.NonPublic)!.GetValue(main)!;
        settings.ShortcutKeys.Clear(); group1.Current.FocusList();
        var shortcutFolder = Path.Combine(a, "shortcutUndo"); Directory.CreateDirectory(shortcutFolder); UndoHistory.RecordCreatedFolder(shortcutFolder);
        object?[] keys = [new Message(), Keys.Control | Keys.Z];
        Check((bool)typeof(MainForm).GetMethod("ProcessCmdKey", BindingFlags.Instance | BindingFlags.NonPublic)!.Invoke(main, keys)! && !Directory.Exists(shortcutFolder), "Ctrl+Z dispatches file undo");
        UndoHistory.Clear();
        Console.WriteLine("PASS: undo and tab reorder");
    }
}
