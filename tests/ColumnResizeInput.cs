using System.Runtime.InteropServices;

internal static class ColumnResizeInput
{
    public static void Resize(ListView list, int index, int width)
    {
        list.Columns[index].Width = width;
        var item = new HeaderItem { Mask = 1, Width = width };
        var itemPointer = Marshal.AllocHGlobal(Marshal.SizeOf<HeaderItem>());
        var notificationPointer = Marshal.AllocHGlobal(Marshal.SizeOf<Notification>());
        try
        {
            Marshal.StructureToPtr(item, itemPointer, false);
            var notification = new Notification
            {
                Header = new Header { From = SendMessage(list.Handle, 0x101f, IntPtr.Zero, IntPtr.Zero), Code = -327 },
                Index = index, Item = itemPointer,
            };
            Marshal.StructureToPtr(notification, notificationPointer, false);
            SendMessage(list.Handle, 0x4e, IntPtr.Zero, notificationPointer);
        }
        finally { Marshal.FreeHGlobal(itemPointer); Marshal.FreeHGlobal(notificationPointer); }
    }
    [StructLayout(LayoutKind.Sequential)] private struct Header { public IntPtr From, Id; public int Code; }
    [StructLayout(LayoutKind.Sequential)] private struct Notification { public Header Header; public int Index, Button; public IntPtr Item; }
    [StructLayout(LayoutKind.Sequential)] private struct HeaderItem
    {
        public uint Mask; public int Width; public IntPtr Text, Bitmap; public int TextLength, Format; public IntPtr Data;
        public int Image, Order; public uint Type; public IntPtr Filter; public uint State;
    }
    [DllImport("user32.dll")] private static extern IntPtr SendMessage(IntPtr window, int message, IntPtr wparam, IntPtr lparam);
}
