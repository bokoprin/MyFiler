/// 画面に出す数値・日時の書式（ステータス欄・空き容量・サイズ列で共通）。

pub fn with_commas(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// "1.23 GB" のような読みやすいサイズ。1KB 未満は "123 バイト"。
pub fn format_size(size: u64) -> String {
    const UNITS: [&str; 5] = ["バイト", "KB", "MB", "GB", "TB"];
    let mut v = size as f64;
    let mut u = 0usize;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{} バイト", with_commas(size))
    } else {
        // 小数点以下最大2桁・末尾の0は削る（C# の "0.##" と同じ）
        let rounded = (v * 100.0).round() / 100.0;
        let s = format!("{:.2}", rounded);
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        format!("{} {}", trimmed, UNITS[u])
    }
}

/// 一覧の「サイズ」列の書式（エクスプローラーと同じ KB 単位・切り上げ）。
pub fn format_column_size(size: u64) -> String {
    format!("{} KB", with_commas(size.saturating_add(1023) / 1024))
}

/// 100ns 単位のローカル日時（または 0 = 表示なし）を "YYYY/MM/DD HH:MM" に整形する。
pub fn format_datetime(year: u16, month: u16, day: u16, hour: u16, minute: u16) -> String {
    if year == 0 {
        return String::new();
    }
    format!("{:04}/{:02}/{:02} {:02}:{:02}", year, month, day, hour, minute)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_formatting() {
        assert_eq!(format_size(0), "0 バイト");
        assert_eq!(format_size(1023), "1,023 バイト");
        assert_eq!(format_size(1024), "1 KB");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_column_size(0), "0 KB");
        assert_eq!(format_column_size(1), "1 KB");
        assert_eq!(format_column_size(1025), "2 KB");
    }
}
