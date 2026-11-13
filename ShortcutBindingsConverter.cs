using System.Text.Json;
using System.Text.Json.Serialization;

namespace MyFiler;

/// <summary>以前の単一数値と、新しい複数キー配列の両方を読み込む。</summary>
internal sealed class ShortcutBindingsConverter : JsonConverter<Dictionary<string, List<int>>>
{
    public override Dictionary<string, List<int>> Read(ref Utf8JsonReader reader, Type type, JsonSerializerOptions options)
    {
        using var document = JsonDocument.ParseValue(ref reader);
        var result = new Dictionary<string, List<int>>();
        foreach (var property in document.RootElement.EnumerateObject())
        {
            var value = property.Value;
            var keys = value.ValueKind switch
            {
                JsonValueKind.Number => new List<int> { value.GetInt32() },
                JsonValueKind.Array => value.EnumerateArray().Select(x => x.GetInt32()).ToList(),
                JsonValueKind.Null => new List<int>(),
                _ => throw new JsonException("ショートカットの形式が不正です。"),
            };
            result[property.Name] = keys.Where(k => k != 0).Distinct().ToList();
        }
        return result;
    }
    public override void Write(Utf8JsonWriter writer, Dictionary<string, List<int>> value, JsonSerializerOptions options)
    {
        writer.WriteStartObject();
        foreach (var (id, keys) in value)
        {
            writer.WritePropertyName(id); writer.WriteStartArray();
            foreach (int key in keys.Where(k => k != 0).Distinct()) writer.WriteNumberValue(key);
            writer.WriteEndArray();
        }
        writer.WriteEndObject();
    }
}
