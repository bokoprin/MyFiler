/// 画面に出す数値・日時の書式（ステータス欄・空き容量・サイズ列で共通）。

#[inline]
pub fn write_with_commas(out: &mut String, n: u64) {
    let mut tmp = [0u8; 20];
    let mut pos = tmp.len();
    let mut v = n;
    if v == 0 {
        out.push('0');
        return;
    }
    while v > 0 {
        pos -= 1;
        tmp[pos] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    let digits = &tmp[pos..];
    let len = digits.len();
    for (i, &b) in digits.iter().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(b as char);
    }
}

pub fn with_commas(n: u64) -> String {
    let mut out = String::with_capacity(26);
    write_with_commas(&mut out, n);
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
        let rounded = (v * 100.0).round() / 100.0;
        let s = format!("{:.2}", rounded);
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        format!("{} {}", trimmed, UNITS[u])
    }
}

/// 一覧の「サイズ」列の書式を既存バッファへ直接書く（ヒープ確保ゼロ）。
#[inline]
pub fn write_column_size(out: &mut String, size: u64) {
    write_with_commas(out, size.saturating_add(1023) / 1024);
    out.push_str(" KB");
}

/// 日時を既存バッファへ直接書く（core::fmt 不使用・完全ゼロオーバーヘッド）。
#[inline]
pub fn write_datetime(out: &mut String, year: u16, month: u16, day: u16, hour: u16, minute: u16) {
    if year == 0 {
        return;
    }
    let buf = [
        b'0' + ((year / 1000) % 10) as u8,
        b'0' + ((year / 100) % 10) as u8,
        b'0' + ((year / 10) % 10) as u8,
        b'0' + (year % 10) as u8,
        b'/',
        b'0' + ((month / 10) % 10) as u8,
        b'0' + (month % 10) as u8,
        b'/',
        b'0' + ((day / 10) % 10) as u8,
        b'0' + (day % 10) as u8,
        b' ',
        b'0' + ((hour / 10) % 10) as u8,
        b'0' + (hour % 10) as u8,
        b':',
        b'0' + ((minute / 10) % 10) as u8,
        b'0' + (minute % 10) as u8,
    ];
    // 全バイト ASCII なので UTF-8 として常に有効
    out.push_str(unsafe { std::str::from_utf8_unchecked(&buf) });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_and_datetime_formatting() {
        assert_eq!(format_size(0), "0 バイト");
        assert_eq!(format_size(1023), "1,023 バイト");
        assert_eq!(format_size(1024), "1 KB");
        assert_eq!(format_size(1536), "1.5 KB");
        let mut buf = String::new();
        write_column_size(&mut buf, 0);
        assert_eq!(buf, "0 KB");
        buf.clear();
        write_column_size(&mut buf, 1025);
        assert_eq!(buf, "2 KB");
        buf.clear();
        write_datetime(&mut buf, 2026, 12, 8, 9, 5);
        assert_eq!(buf, "2026/12/08 09:05");
    }
}
