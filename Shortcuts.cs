namespace MyFiler;

internal sealed record Shortcut(string Id, string Name, Keys Default, bool ListOnly = false, Keys[]? Alternatives = null);

internal static class Shortcuts
{
    public static readonly Shortcut[] All =
    [
        new("ZoomIn", "文字を拡大", Keys.None),
        new("ZoomOut", "文字を縮小", Keys.None),
        new("ZoomReset", "文字サイズを標準に戻す", Keys.None),
        new("Undo", "元に戻す", Keys.Control | Keys.Z),
        new("NewWindow", "新しいウィンドウで開く", Keys.Control | Keys.N),
        new("NewTab", "新しいタブ", Keys.Control | Keys.T),
        new("CloseTab", "タブを閉じる", Keys.Control | Keys.W),
        new("NextTab", "次のタブ", Keys.Control | Keys.Tab),
        new("PreviousTab", "前のタブ", Keys.Control | Keys.Shift | Keys.Tab),
        new("ReopenTab", "閉じたタブを開く", Keys.Control | Keys.Shift | Keys.T),
        new("OtherPane", "もう一方のペインへ", Keys.Tab, true),
        new("DualPane", "2画面表示を切り替え", Keys.Control | Keys.Shift | Keys.D),
        new("Horizontal", "上下・左右の配置を切り替え", Keys.None),
        new("Tree", "フォルダーツリーを表示・非表示", Keys.Control | Keys.Shift | Keys.E),
        new("Hidden", "隠しファイルを表示・非表示", Keys.Control | Keys.H),
        new("Favorite", "お気に入りに追加", Keys.Control | Keys.D),
        new("Help", "キー操作一覧", Keys.F1),
        new("Everything", "Everythingで現在のフォルダーを検索", Keys.Control | Keys.Shift | Keys.F),
        new("OpenNeovim", "Neovimで現在のフォルダーを開く", Keys.Control | Keys.Alt | Keys.N),
        new("OpenTerminal", "ターミナルで現在のフォルダーを開く", Keys.Control | Keys.Alt | Keys.T),
        new("OpenWsl", "WSLで現在のフォルダーを開く", Keys.Control | Keys.Alt | Keys.W),
        new("Back", "戻る", Keys.Alt | Keys.Left),
        new("Forward", "進む", Keys.Alt | Keys.Right),
        new("Up", "上のフォルダー", Keys.Alt | Keys.Up),
        new("UpList", "上のフォルダー（一覧上）", Keys.Back, true),
        new("Refresh", "最新の情報に更新", Keys.F5),
        new("Address", "アドレスバーへ", Keys.Control | Keys.L, Alternatives: [Keys.Alt | Keys.D, Keys.F4]),
        new("Filter", "絞り込み欄へ", Keys.Control | Keys.F),
        new("Rename", "名前の変更", Keys.F2, true),
        new("Delete", "ごみ箱へ削除", Keys.Delete, true),
        new("DeletePermanently", "完全に削除", Keys.Shift | Keys.Delete, true),
        new("Copy", "コピー", Keys.Control | Keys.C, true),
        new("Cut", "切り取り", Keys.Control | Keys.X, true),
        new("Paste", "貼り付け", Keys.Control | Keys.V, true),
        new("SelectAll", "すべて選択", Keys.Control | Keys.A, true),
        new("NewFolder", "新しいフォルダー", Keys.Control | Keys.Shift | Keys.N, true),
        new("CopyPaths", "パスをコピー", Keys.Control | Keys.Shift | Keys.C, true),
        new("Properties", "プロパティ", Keys.Alt | Keys.Enter, true),
    ];

    private static readonly Dictionary<string, Shortcut> ById = All.ToDictionary(x => x.Id, StringComparer.Ordinal);
    private static KeysConverter? keyConverter;

    public const Keys WheelUp = (Keys)0x1000, WheelDown = (Keys)0x1001;
    public static IEnumerable<Keys> Defaults(Shortcut item) => new[] { item.Default }
        .Concat(item.Alternatives ?? []).Where(x => x != Keys.None).Distinct();
    public static IEnumerable<Keys> KeysFor(Settings settings, Shortcut item) =>
        settings.ShortcutKeys.TryGetValue(item.Id, out var keys) ? keys.Select(x => (Keys)x).Where(x => x != Keys.None).Distinct() : Defaults(item);
    public static Keys Key(Settings settings, Shortcut item) => KeysFor(settings, item).FirstOrDefault();
    public static string Label(Keys key)
    {
        if (key == Keys.None) return "";
        var code = key & Keys.KeyCode;
        var modifiers = key & Keys.Modifiers;
        string prefix = ((modifiers & Keys.Control) != 0 ? "Ctrl+" : "") +
            ((modifiers & Keys.Alt) != 0 ? "Alt+" : "") + ((modifiers & Keys.Shift) != 0 ? "Shift+" : "");
        // よく使うキーは KeysConverter（日本語リソース読み込み）を通さずに直接文字列化する
        string? fast = code switch
        {
            WheelUp => "ホイール上", WheelDown => "ホイール下",
            Keys.Oemplus => "＋", Keys.OemMinus => "－",
            Keys.Add => "テンキー＋", Keys.Subtract => "テンキー－", Keys.Multiply => "テンキー×", Keys.Divide => "テンキー÷",
            Keys.Decimal => "テンキー小数点",
            >= Keys.A and <= Keys.Z => ((char)code).ToString(),
            >= Keys.D0 and <= Keys.D9 => ((char)code).ToString(),
            >= Keys.F1 and <= Keys.F24 => "F" + ((int)code - (int)Keys.F1 + 1),
            Keys.Tab => "Tab",
            Keys.Return => "Enter",
            Keys.Delete => "Delete",
            Keys.Left => "Left",
            Keys.Right => "Right",
            Keys.Up => "Up",
            Keys.Down => "Down",
            _ => null,
        };
        if (fast != null) return prefix + fast;
        return (keyConverter ??= new KeysConverter()).ConvertToString(key) ?? "";
    }
    public static string Label(Settings settings, string id) => string.Join(" / ", KeysFor(settings, ById[id]).Select(Label));
    public static Dictionary<string, List<int>> Copy(Dictionary<string, List<int>> bindings) =>
        bindings.ToDictionary(x => x.Key, x => new List<int>(x.Value));

    public static int MenuZoomDirection(Keys key) => key switch
    {
        (Keys.Control | Keys.Oemplus) or (Keys.Control | Keys.Shift | Keys.Oemplus) or (Keys.Control | Keys.Add) => 1,
        (Keys.Control | Keys.OemMinus) or (Keys.Control | Keys.Subtract) => -1,
        _ => 0,
    };

    public static bool IsAllowed(Keys key)
    {
        if (key == Keys.None) return true;
        if (MenuZoomDirection(key) != 0) return false;
        var code = key & Keys.KeyCode;
        var modifiers = key & Keys.Modifiers;
        if (code is WheelUp or WheelDown) return modifiers != Keys.None && (modifiers & ~(Keys.Control | Keys.Alt | Keys.Shift)) == 0;
        if ((key & ~(Keys.KeyCode | Keys.Control | Keys.Shift | Keys.Alt)) != 0 ||
            code is Keys.None or Keys.ControlKey or Keys.ShiftKey or Keys.Menu or Keys.LWin or Keys.RWin ||
            code is < Keys.Back or > Keys.OemClear ||
            key == (Keys.Alt | Keys.F4) || key == (Keys.Alt | Keys.Tab) ||
            key == (Keys.Control | Keys.Alt | Keys.Delete)) return false;
        return (modifiers & (Keys.Control | Keys.Alt)) != 0 ||
            code is >= Keys.F1 and <= Keys.F24 || code is Keys.Tab or Keys.Back or Keys.Delete;
    }

    public static string? Validate(Settings settings)
    {
        var assigned = new Dictionary<Keys, string>();
        foreach (var item in All)
        {
            foreach (var key in KeysFor(settings, item))
            {
            if (!IsAllowed(key)) return $"「{item.Name}」のキーは使用できません。Ctrl・Altとの組み合わせ、またはファンクションキーを指定してください。";
            if (key == Keys.None) continue;
            if (assigned.TryGetValue(key, out var name)) return $"{Label(key)} が「{name}」と「{item.Name}」で重複しています。";
            assigned[key] = item.Name;
            }
        }
        return null;
    }
}
