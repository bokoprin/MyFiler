using System.Text.Encodings.Web;
using System.Text.Json;

namespace MyFiler;

/// <summary>%APPDATA%\MyFiler\settings.json に保存される設定。</summary>
internal sealed class Settings
{
    /// <summary>左（上）側のタブ一覧と選択中のタブ。</summary>
    public List<PaneState>? Tabs1 { get; set; }
    public int TabIndex1 { get; set; }
    /// <summary>右（下）側のタブ一覧と選択中のタブ。</summary>
    public List<PaneState>? Tabs2 { get; set; }
    public int TabIndex2 { get; set; }
    // 旧バージョン（タブ無し）の設定。読み込み時の引き継ぎ用。
    public PaneState? Pane1 { get; set; }
    public PaneState? Pane2 { get; set; }
    public bool DualPane { get; set; } = true;
    public bool Horizontal { get; set; }
    public bool ShowHidden { get; set; }
    public bool ShowTree { get; set; } = true;
    /// <summary>右クリックでエクスプローラーと同じ Windows 標準のメニューを出す。</summary>
    public bool ExplorerContextMenu { get; set; } = true;
    public int[]? WindowBounds { get; set; }
    public bool Maximized { get; set; }
    public int TreeWidth { get; set; } = 220;
    public double PaneRatio { get; set; } = 0.5;
    public List<string> Favorites { get; set; } = new();

    public sealed class PaneState
    {
        public string? Path { get; set; }
        public int SortColumn { get; set; }
        public bool SortAscending { get; set; } = true;
    }

    public static string Dir =>
        Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "MyFiler");

    public static string FilePath => Path.Combine(Dir, "settings.json");

    private static readonly JsonSerializerOptions jsonOptions = new()
    {
        WriteIndented = true,
        Encoder = JavaScriptEncoder.UnsafeRelaxedJsonEscaping, // 日本語をそのまま書く
    };

    public static Settings Load()
    {
        try
        {
            if (File.Exists(FilePath))
                return JsonSerializer.Deserialize<Settings>(File.ReadAllText(FilePath), jsonOptions) ?? new();
        }
        catch (Exception ex) { Program.Log(ex); }
        return new();
    }

    public void Save()
    {
        try
        {
            Directory.CreateDirectory(Dir);
            File.WriteAllText(FilePath, JsonSerializer.Serialize(this, jsonOptions));
        }
        catch (Exception ex) { Program.Log(ex); }
    }
}
