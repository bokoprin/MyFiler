using System.Text.Encodings.Web;
using System.Text.Json;
using System.Text.Json.Serialization;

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
    /// <summary>Git・SVN などの状態マーク（アイコンオーバーレイ）を表示する。</summary>
    public bool ShowOverlays { get; set; } = true;
    public int[]? WindowBounds { get; set; }
    public bool Maximized { get; set; }
    public int TreeWidth { get; set; } = 220;
    public double PaneRatio { get; set; } = 0.5;
    public int[]? ListColumnWidths { get; set; }
    [JsonConverter(typeof(ShortcutBindingsConverter))]
    public Dictionary<string, List<int>> ShortcutKeys { get; set; } = new();
    public int ShortcutVersion { get; set; }
    public int ContentZoomPercent { get; set; } = 100;
    public int MenuZoomPercent { get; set; } = 100;
    /// <summary>文字の拡大・縮小1回あたりの幅（%）。キー・メニュー・タッチパッドの互換ピンチに使う。</summary>
    public int ZoomStep { get; set; } = 10;
    public static readonly int[] ZoomSteps = [10, 20, 25, 50];
    public string EverythingPath { get; set; } = "";
    /// <summary>nvim.exe の場所。空欄なら PATH などから自動検出。</summary>
    public string NeovimPath { get; set; } = "";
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

    private static readonly SettingsJsonContext jsonContext = new(jsonOptions);

    public static Settings Load()
    {
        try
        {
            if (File.Exists(FilePath))
            {
                var loaded = JsonSerializer.Deserialize(File.ReadAllBytes(FilePath), jsonContext.Settings) ?? new();
                loaded.Normalize();
                return loaded;
            }
        }
        catch (Exception ex) { Program.Log(ex); }
        return new();
    }

    internal void Normalize()
    {
        ShortcutKeys ??= new();
        if (ShortcutKeys.Count > 0)
        {
            foreach (var id in ShortcutKeys.Keys.ToArray()) ShortcutKeys[id] ??= new();
            if (ShortcutVersion < 2)
            {
                if (ShortcutKeys.ContainsKey("Address") || ShortcutKeys.ContainsKey("AddressAlt") || ShortcutKeys.ContainsKey("AddressF4"))
                {
                    ShortcutKeys["Address"] = new[] { ("Address", Keys.Control | Keys.L), ("AddressAlt", Keys.Alt | Keys.D), ("AddressF4", Keys.F4) }
                        .SelectMany(x => ShortcutKeys.TryGetValue(x.Item1, out var keys) ? keys : [(int)x.Item2]).Distinct().ToList();
                }
                ShortcutKeys.Remove("AddressAlt"); ShortcutKeys.Remove("AddressF4");
            }
            // 新しい既定キーより、保存済みのカスタム割り当てを優先する。
            foreach (var keys in ShortcutKeys.Values) keys.RemoveAll(k => Shortcuts.MenuZoomDirection((Keys)k) != 0);
            var explicitKeys = ShortcutKeys.Values.SelectMany(x => x).ToHashSet();
            foreach (var item in Shortcuts.All)
                if (!ShortcutKeys.ContainsKey(item.Id) && Shortcuts.Defaults(item).Any(k => explicitKeys.Contains((int)k)))
                    ShortcutKeys[item.Id] = Shortcuts.Defaults(item).Where(k => !explicitKeys.Contains((int)k)).Select(k => (int)k).ToList();
            if (Shortcuts.Validate(this) != null) ShortcutKeys.Clear();
        }
        ShortcutVersion = 2;
        if (ListColumnWidths is not { Length: 4 } || ListColumnWidths.Any(w => w is < 0 or > 5000)) ListColumnWidths = null;
        ContentZoomPercent = Math.Clamp(ContentZoomPercent, 50, 300);
        MenuZoomPercent = Math.Clamp(MenuZoomPercent, 50, 300);
        if (!ZoomSteps.Contains(ZoomStep)) ZoomStep = 10;
    }

    internal string SerializeForSave(Settings? latest, bool saveShortcuts = false, bool saveColumnWidths = false, bool saveZoom = false)
    {
        ShortcutVersion = 2;
        var document = JsonSerializer.SerializeToNode(this, jsonOptions)!;
        // 別ウィンドウで変更された設定を、終了時の古い値で戻さない。
        if (latest != null)
        {
            if (!saveShortcuts)
            {
                document[nameof(ShortcutKeys)] = JsonSerializer.SerializeToNode(latest.ShortcutKeys);
                document[nameof(ShortcutVersion)] = 2;
                document[nameof(EverythingPath)] = latest.EverythingPath;
                document[nameof(NeovimPath)] = latest.NeovimPath;
            }
            if (!saveZoom)
            {
                document[nameof(ContentZoomPercent)] = latest.ContentZoomPercent;
                document[nameof(MenuZoomPercent)] = latest.MenuZoomPercent;
            }
            if (!saveColumnWidths) document[nameof(ListColumnWidths)] = JsonSerializer.SerializeToNode(latest.ListColumnWidths);
        }
        return document.ToJsonString(jsonOptions);
    }

    public void Save(bool saveShortcuts = false, bool saveColumnWidths = false, bool saveZoom = false)
    {
        string? temporary = null;
        try
        {
            var json = SerializeForSave(File.Exists(FilePath) ? Load() : null, saveShortcuts, saveColumnWidths, saveZoom);
            Directory.CreateDirectory(Dir);
            // 複数ウィンドウで保存が重なっても、書きかけの JSON を読ませない。
            temporary = Path.Combine(Dir, $"settings-{Guid.NewGuid():N}.tmp");
            File.WriteAllText(temporary, json);
            File.Move(temporary, FilePath, overwrite: true);
        }
        catch (Exception ex) { Program.Log(ex); }
        finally
        {
            if (temporary != null)
            {
                try { File.Delete(temporary); } catch { }
            }
        }
    }
}

// 初回起動で設定の型をリフレクション解析しない。
[JsonSerializable(typeof(Settings))]
internal partial class SettingsJsonContext : JsonSerializerContext { }
