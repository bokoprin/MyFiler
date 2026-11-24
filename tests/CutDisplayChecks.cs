using System.Diagnostics;
using System.Reflection;
using System.Runtime.InteropServices;
using MyFiler;

internal static class CutDisplayChecks
{
    private static T Field<T>(object o,string n) => (T)o.GetType().GetField(n,BindingFlags.Instance|BindingFlags.NonPublic)!.GetValue(o)!;
    [DllImport("user32.dll")] private static extern IntPtr SendMessage(IntPtr h,int m,IntPtr w,IntPtr l);
    private static void Check(bool value,string label) { if(!value)throw new Exception(label); Console.WriteLine("OK: "+label); }
    private static void Pump(Func<bool> done)
    {
        var watch=Stopwatch.StartNew();
        while(!done()) {if(watch.ElapsedMilliseconds>8000)throw new TimeoutException();Application.DoEvents();Thread.Sleep(5);}
        Application.DoEvents();
    }
    private static bool Cut(FilePane pane,string name)
    {
        var view=Field<List<FileEntry>>(pane,"view");int i=view.FindIndex(x=>x.Name==name);
        return i>=0 && ((long)SendMessage(Field<ListView>(pane,"list").Handle,0x102c,(IntPtr)i,(IntPtr)4)&4)!=0;
    }
    public static void Run(string root)
    {
        var previous=Clipboard.GetDataObject();
        try
        {
            string src=Path.Combine(root,"source"),dest=Path.Combine(root,"dest");Directory.CreateDirectory(src);Directory.CreateDirectory(dest);
            File.WriteAllText(Path.Combine(src,"file.txt"),"test");Directory.CreateDirectory(Path.Combine(src,"folder"));File.WriteAllText(Path.Combine(src,"z.txt"),"other");
            using var form=new Form{Width=1000,Height=600};
            using var a=new FilePane{Dock=DockStyle.Left,Width=480};using var b=new FilePane{Dock=DockStyle.Fill};form.Controls.Add(b);form.Controls.Add(a);form.Show();
            var load=Task.WhenAll(a.NavigateAsync(src),b.NavigateAsync(src));Pump(()=>load.IsCompleted);load.GetAwaiter().GetResult();
            FileOps.SetClipboardFiles([Path.Combine(src,"file.txt"),Path.Combine(src,"folder")],true);
            Pump(()=>Cut(a,"file.txt")&&Cut(a,"folder")&&Cut(b,"file.txt"));
            Check(Cut(b,"folder"),"files and folders show native cut state in both panes");
            var list=Field<ListView>(a,"list");list.SelectedIndices.Clear();list.SelectedIndices.Add(0);
            Check(list.SelectedIndices.Count==1,"cut state preserves selection");
            a.SetSort(0,false,true);Pump(()=>Field<List<FileEntry>>(a,"view")[1].Name=="z.txt" && Cut(a,"file.txt")&&Cut(a,"folder"));
            Check(Cut(a,"file.txt"),"cut state follows paths after sorting");
            var filter=Field<TextBox>(a,"txtFilter");filter.Text="file";Pump(()=>Field<List<FileEntry>>(a,"view").Count==1);
            Check(Cut(a,"file.txt"),"cut appearance survives filtering");filter.Clear();Pump(()=>Field<List<FileEntry>>(a,"view").Count==3);
            FileOps.SetClipboardFiles([Path.Combine(src,"file.txt")],false);Pump(()=>!Cut(a,"file.txt")&&!Cut(a,"folder")&&!Cut(b,"folder"));
            Check(!Cut(a,"file.txt"),"copy clears previous cut display");
            list.SelectedIndices.Clear();list.SelectedIndices.Add(Field<List<FileEntry>>(a,"view").FindIndex(x=>x.Name=="file.txt"));a.ExecuteShortcut("Cut");Pump(()=>Cut(a,"file.txt")&&Cut(b,"file.txt"));
            Check(!Cut(a,"folder"),"Ctrl+X marks only selected items");
            Clipboard.SetText("different clipboard content");Pump(()=>!Cut(a,"file.txt")&&!Cut(b,"file.txt"));
            Check(!Cut(b,"file.txt"),"text copied by another application clears cut display");
            FileOps.SetClipboardFiles([Path.Combine(src,"file.txt")],true);Pump(()=>Cut(a,"file.txt"));
            var move=b.NavigateAsync(dest);Pump(()=>move.IsCompleted);move.GetAwaiter().GetResult();b.ExecuteShortcut("Paste");
            Pump(()=>File.Exists(Path.Combine(dest,"file.txt"))&&!Cut(a,"file.txt"));
            Check(!File.Exists(Path.Combine(src,"file.txt")),"paste moves file and clears cut display");
        }
        finally {if(previous!=null)Clipboard.SetDataObject(previous,true);else Clipboard.Clear();}
        Console.WriteLine("PASS: clipboard-driven cut appearance and paste reset");
    }
}
