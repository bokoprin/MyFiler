use std::cmp::Ordering;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Profile, FOLDERID_RoamingAppData,
    KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};

pub fn to_wide(s: &str) -> Vec<u16> {
    let mut buf = Vec::with_capacity(s.len() + 1);
    buf.extend(s.encode_utf16());
    buf.push(0);
    buf
}

/// 既存バッファを再利用して NUL 終端 UTF-16 に変換する（ホットパスでのヒープ確保回避用）。
#[inline]
pub fn to_wide_into(s: &str, buf: &mut Vec<u16>) {
    buf.clear();
    buf.extend(s.encode_utf16());
    buf.push(0);
}

pub fn from_wide_slice(w: &[u16]) -> String {
    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end])
}

pub unsafe fn from_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    unsafe {
        while *p.0.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p.0, len))
    }
}

/// UTF-8 文字境界を保ったまま、末尾が ASCII 大文字小文字無視で suffix と一致するか判定する。
#[inline]
pub fn ends_with_ignore_ascii_case(s: &str, suffix: &str) -> bool {
    let sl = s.len();
    let xl = suffix.len();
    sl >= xl && s.is_char_boundary(sl - xl) && s[sl - xl..].eq_ignore_ascii_case(suffix)
}

/// バイト列の部分一致検索（大文字小文字区別あり）。
#[inline]
pub fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    memchr::memmem::find(haystack, needle).is_some()
}

/// ゼロアロケーションの ASCII 大文字小文字無視部分一致検索（needle_lower は小文字済み）。
/// 文章に出にくい文字を目印にして、SIMD の memchr で候補まで飛ばす。
#[inline]
pub fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let nlen = needle_lower.len();
    if nlen == 0 {
        return true;
    }
    if haystack.len() < nlen {
        return false;
    }
    let common = |b: u8| b" etaoinsrlcdupm".iter().position(|&c| c == b).map_or(0, |i| 16 - i);
    let at = (0..nlen).min_by_key(|&i| common(needle_lower[i])).unwrap_or(0);
    let key = needle_lower[at];
    let region = &haystack[at..=haystack.len() - nlen + at];
    memchr::memchr2_iter(key, key.to_ascii_uppercase(), region)
        .any(|i| haystack[i..i + nlen].eq_ignore_ascii_case(needle_lower))
}

pub fn trim_end_sep(s: &str) -> &str {
    let t = s.trim_end_matches(['\\', '/']);
    if t.len() == 2 && t.as_bytes()[1] == b':' {
        if s.len() >= 3 && s.is_char_boundary(3) { &s[..3] } else { s }
    } else if t.is_empty() && !s.is_empty() {
        s
    } else {
        t
    }
}

#[inline]
pub fn path_equals(a: &str, b: &str) -> bool {
    if crate::remote::is_remote(a) {
        // Linux のファイル名は大文字と小文字を区別する
        return a.trim_end_matches('/') == b.trim_end_matches('/');
    }
    let a = trim_end_sep(a);
    let b = trim_end_sep(b);
    a.eq_ignore_ascii_case(b) || (!(a.is_ascii() && b.is_ascii()) && a.to_lowercase() == b.to_lowercase())
}

pub fn path_root(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Some(format!("{}:\\", (bytes[0] as char).to_ascii_uppercase()));
    }
    if path.starts_with(r"\\") {
        let rest = &path[2..];
        let mut parts = rest.split('\\').filter(|p| !p.is_empty());
        let server = parts.next()?;
        let share = parts.next()?;
        return Some(format!(r"\\{}\{}\", server, share));
    }
    None
}

pub fn parent_dir(path: &str) -> Option<String> {
    if crate::remote::is_remote(path) {
        return crate::remote::parent(path);
    }
    let trimmed = path.trim_end_matches(['\\', '/']);
    if trimmed.len() <= 2 {
        return None;
    }
    if let Some(idx) = trimmed.rfind(['\\', '/']) {
        if idx == 0 {
            return None;
        }
        let parent = &trimmed[..idx];
        if parent == r"\" || parent == r"\\" {
            return None;
        }
        if parent.len() == 2 && parent.as_bytes()[1] == b':' {
            return Some(format!("{}\\", parent));
        }
        if path.starts_with(r"\\") && !parent[2..].contains('\\') {
            return None;
        }
        return Some(parent.to_string());
    }
    None
}

pub fn file_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['\\', '/']);
    match trimmed.rfind(['\\', '/']) {
        Some(idx) => &trimmed[idx + 1..],
        None => trimmed,
    }
}

#[inline]
pub fn extension(name: &str) -> &str {
    if let Some(dot) = name.rfind('.') {
        if dot > 0 && dot < name.len() - 1 {
            return &name[dot..];
        }
    }
    ""
}

pub fn combine_path(base: &str, name: &str) -> String {
    if base.is_empty() {
        return name.to_string();
    }
    let mut out = String::with_capacity(base.len() + 1 + name.len());
    out.push_str(base);
    if crate::remote::is_remote(base) {
        if !base.ends_with('/') {
            out.push('/');
        }
    } else if !base.ends_with('\\') && !base.ends_with('/') {
        out.push('\\');
    }
    out.push_str(name);
    out
}

/// 既存バッファへパス結合を書き込む（ループ内でのヒープ確保回避用）。
#[inline]
pub fn combine_path_into(out: &mut String, base: &str, name: &str) {
    out.clear();
    if base.is_empty() {
        out.push_str(name);
        return;
    }
    out.push_str(base);
    if !base.ends_with('\\') && !base.ends_with('/') {
        out.push('\\');
    }
    out.push_str(name);
}

/// 純 Rust・ゼロアロケーション・FFI ゼロの自然順比較（エクスプローラーの StrCmpLogicalW 相当）。
#[inline]
pub fn cmp_logical(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut ia = 0usize;
    let mut ib = 0usize;
    let mut tie_break = Ordering::Equal;

    while ia < ab.len() && ib < bb.len() {
        let ca = ab[ia];
        let cb = bb[ib];
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let sa = ia;
            while ia < ab.len() && ab[ia].is_ascii_digit() {
                ia += 1;
            }
            let sb = ib;
            while ib < bb.len() && bb[ib].is_ascii_digit() {
                ib += 1;
            }
            let na = trim_leading_zeros(&ab[sa..ia]);
            let nb = trim_leading_zeros(&bb[sb..ib]);
            match na.len().cmp(&nb.len()).then_with(|| na.cmp(nb)) {
                Ordering::Equal => {
                    if tie_break == Ordering::Equal {
                        tie_break = (ia - sa).cmp(&(ib - sb));
                    }
                }
                ord => return ord,
            }
            continue;
        }
        if ca < 0x80 && cb < 0x80 {
            let la = ca.to_ascii_lowercase();
            let lb = cb.to_ascii_lowercase();
            if la != lb {
                return la.cmp(&lb);
            }
            ia += 1;
            ib += 1;
        } else {
            let cha = a[ia..].chars().next().unwrap();
            let chb = b[ib..].chars().next().unwrap();
            ia += cha.len_utf8();
            ib += chb.len_utf8();
            if cha != chb {
                let ord = cha.to_lowercase().cmp(chb.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
    // 全体の長さではなく、比べ終わっていない残りの長さで決める（0 の個数が違うと全体の長さでは順序が循環する）
    (ab.len() - ia).cmp(&(bb.len() - ib)).then(tie_break)
}

#[inline]
fn trim_leading_zeros(s: &[u8]) -> &[u8] {
    let mut i = 0;
    while i < s.len() && s[i] == b'0' {
        i += 1;
    }
    &s[i..]
}

#[inline]
pub fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

/// ローカルタイムゾーンオフセット（100ns FILETIME 単位）を起動時に 1 回だけ取得してキャッシュする。
fn local_tz_offset_100ns() -> i64 {
    static OFFSET: OnceLock<i64> = OnceLock::new();
    *OFFSET.get_or_init(|| {
        // 基準 UTC (2000-01-01 00:00:00 UTC) をローカルに変換して差分を得る
        const REF_UTC: u64 = 125_911_584_000_000_000;
        let utc = FILETIME {
            dwLowDateTime: REF_UTC as u32,
            dwHighDateTime: (REF_UTC >> 32) as u32,
        };
        let mut local = FILETIME::default();
        if unsafe { FileTimeToLocalFileTime(&utc, &mut local) }.is_ok() {
            filetime_to_u64(local) as i64 - REF_UTC as i64
        } else {
            0
        }
    })
}

/// FILETIME (UTC, 100ns) を FFI ゼロの純 Rust 整数演算（Howard Hinnant アルゴリズム）で
/// ローカル日時文字列 "YYYY/MM/DD HH:MM" として既存バッファへ直接書き込む。
#[inline]
pub fn write_filetime_local(out: &mut String, ft_u64: u64) {
    if ft_u64 == 0 {
        return;
    }
    let local_100ns = (ft_u64 as i64).saturating_add(local_tz_offset_100ns());
    if local_100ns <= 0 {
        return;
    }
    let total_secs = (local_100ns as u64) / 10_000_000;
    // 1601-01-01 から 1970-01-01 までの秒数 = 11_644_473_600
    let days_since_1601 = (total_secs / 86_400) as i64;
    let rem_secs = (total_secs % 86_400) as u32;
    let hour = (rem_secs / 3600) as u16;
    let minute = ((rem_secs % 3600) / 60) as u16;

    // 1601-01-01 は 1970-01-01 の 134_774 日前。0000-03-01 起点へシフト (+719_468 - 134_774 = +584_694)
    let z = days_since_1601 + 584_694;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u16;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u16;
    let year = (if month <= 2 { y + 1 } else { y }) as u16;

    crate::format::write_datetime(out, year, month, day, hour, minute);
}

fn known_folder(id: &windows::core::GUID) -> String {
    unsafe {
        if let Ok(pw) = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) {
            let s = from_pwstr(pw);
            CoTaskMemFree(Some(pw.0 as *const _));
            return s;
        }
    }
    String::new()
}

pub fn user_profile_dir() -> &'static str {
    static DIR: OnceLock<String> = OnceLock::new();
    DIR.get_or_init(|| {
        let s = known_folder(&FOLDERID_Profile);
        if !s.is_empty() { s } else { std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\".to_string()) }
    })
}

pub fn desktop_dir() -> &'static str {
    static DIR: OnceLock<String> = OnceLock::new();
    DIR.get_or_init(|| known_folder(&FOLDERID_Desktop))
}

pub fn documents_dir() -> &'static str {
    static DIR: OnceLock<String> = OnceLock::new();
    DIR.get_or_init(|| known_folder(&FOLDERID_Documents))
}

pub fn roaming_appdata_dir() -> &'static str {
    static DIR: OnceLock<String> = OnceLock::new();
    DIR.get_or_init(|| {
        let s = known_folder(&FOLDERID_RoamingAppData);
        if !s.is_empty() { s } else { std::env::var("APPDATA").unwrap_or_default() }
    })
}

pub fn settings_dir() -> String {
    combine_path(roaming_appdata_dir(), "MyFiler")
}

pub fn error_log_path() -> String {
    combine_path(&settings_dir(), "error.log")
}

pub fn log_error(msg: &str) {
    let dir = settings_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = error_log_path();
    let st = unsafe { GetLocalTime() };
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(Path::new(&path)) {
        let _ = writeln!(
            f,
            "[{:04}-{:02}-{:02} {:02}:{:02}:{:02}] {}\r",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, msg
        );
    }
}

pub fn tick_ms() -> u64 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}

pub fn expand_env_vars(input: &str) -> String {
    use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
    if !input.contains('%') {
        return input.to_string();
    }
    let w = to_wide(input);
    unsafe {
        let needed = ExpandEnvironmentStringsW(PCWSTR(w.as_ptr()), None);
        if needed == 0 {
            return input.to_string();
        }
        let mut buf = vec![0u16; needed as usize];
        let written = ExpandEnvironmentStringsW(PCWSTR(w.as_ptr()), Some(&mut buf));
        if written == 0 {
            return input.to_string();
        }
        from_wide_slice(&buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_paths() {
        assert_eq!(combine_path("ssh://dev/", "home"), "ssh://dev/home");
        assert_eq!(combine_path("ssh://dev/home", "a"), "ssh://dev/home/a");
        assert_eq!(parent_dir("ssh://dev/home").as_deref(), Some("ssh://dev/"));
        assert_eq!(file_name("ssh://dev/home/a.txt"), "a.txt");
        assert!(path_equals("ssh://dev/a/", "ssh://dev/a"));
        assert!(!path_equals("ssh://dev/App", "ssh://dev/app"));
    }

    #[test]
    fn natural_ordering() {
        assert_eq!(cmp_logical("file2.txt", "file10.txt"), Ordering::Less);
        assert_eq!(cmp_logical("File2.txt", "file2.txt"), Ordering::Equal);
        assert_eq!(cmp_logical("a01", "a1"), Ordering::Greater);
        assert_eq!(cmp_logical("資料2", "資料10"), Ordering::Less);
        assert_eq!(cmp_logical("999999999999999999999", "1000000000000000000000"), Ordering::Less);
    }

    #[test]
    fn natural_ordering_is_total() {
        let names: Vec<String> = ["1", "01", "001", "10"]
            .iter()
            .flat_map(|n| ["", "a", "B", ".txt", "あ", "-2", "-02"].iter().map(move |s| format!("a{n}{s}")))
            .collect();
        for a in &names {
            for b in &names {
                assert_eq!(cmp_logical(a, b), cmp_logical(b, a).reverse(), "{a} {b}");
                for c in &names {
                    if cmp_logical(a, b).is_le() && cmp_logical(b, c).is_le() {
                        assert!(cmp_logical(a, c).is_le(), "{a} <= {b} <= {c}");
                    }
                }
            }
        }
    }

    #[test]
    fn fast_byte_search() {
        assert!(contains_bytes(b"hello world", b"world"));
        assert!(!contains_bytes(b"hello world", b"World"));
        assert!(contains_ascii_ci(b"Hello World", b"world"));
        assert!(!contains_ascii_ci(b"Hello", b"worlds"));
    }

    #[test]
    fn filetime_hinnant_dates() {
        // 1970-01-01 00:00 UTC = 11644473600 * 10_000_000
        // 2000-02-29 12:34 UTC (閏年)
        let days_1601_to_2000_02_29: i64 = 134_774 + 10_957 + 31 + 28;
        let z = days_1601_to_2000_02_29 + 584_694;
        let era = z / 146_097;
        let doe = (z - era * 146_097) as u64;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe as i64 + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u16;
        let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u16;
        let year = (if month <= 2 { y + 1 } else { y }) as u16;
        assert_eq!((year, month, day), (2000, 2, 29));
    }

    #[test]
    fn utf8_safe_suffix() {
        assert!(ends_with_ignore_ascii_case(r"C:\test.LNK", ".lnk"));
        assert!(!ends_with_ignore_ascii_case(r"C:\ああ", ".lnk"));
        assert!(!ends_with_ignore_ascii_case("あ", ".lnk"));
    }

    #[test]
    fn path_helpers() {
        assert_eq!(trim_end_sep(r"C:\"), r"C:\");
        assert_eq!(trim_end_sep(r"C:\foo\"), r"C:\foo");
        assert!(path_equals(r"C:\Foo\", r"c:\foo"));
        assert!(path_equals(r"C:\K", r"C:\K"));
        assert_eq!(parent_dir(r"C:\foo\bar"), Some(r"C:\foo".to_string()));
        assert_eq!(parent_dir(r"C:\foo"), Some(r"C:\".to_string()));
        assert_eq!(parent_dir(r"C:\"), None);
        assert_eq!(parent_dir(r"\\server\share"), None);
        assert_eq!(parent_dir(r"\\server\share\dir"), Some(r"\\server\share".to_string()));
    }
}
