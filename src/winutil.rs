use std::cmp::Ordering;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Time::FileTimeToSystemTime;
use windows::Win32::UI::Shell::{SHGetKnownFolderPath, StrCmpLogicalW, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Profile, FOLDERID_RoamingAppData, KF_FLAG_DEFAULT};
use windows::Win32::System::Com::CoTaskMemFree;

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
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

pub fn trim_end_sep(s: &str) -> &str {
    let t = s.trim_end_matches(['\\', '/']);
    if t.len() == 2 && t.as_bytes()[1] == b':' {
        // ドライブルート "C:\" は残す
        if s.len() >= 3 { &s[..3] } else { s }
    } else if t.is_empty() && !s.is_empty() {
        s
    } else {
        t
    }
}

pub fn path_equals(a: &str, b: &str) -> bool {
    let a = trim_end_sep(a);
    let b = trim_end_sep(b);
    a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase()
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
        // UNC \\server\share の親は無し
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
    if base.ends_with('\\') || base.ends_with('/') {
        format!("{}{}", base, name)
    } else {
        format!("{}\\{}", base, name)
    }
}

/// Windows 自然順比較（エクスプローラーと同じ StrCmpLogicalW）。
pub fn cmp_logical(a: &str, b: &str) -> Ordering {
    let wa = to_wide(a);
    let wb = to_wide(b);
    let r = unsafe { StrCmpLogicalW(PCWSTR(wa.as_ptr()), PCWSTR(wb.as_ptr())) };
    r.cmp(&0)
}

/// 比較用の 64bit FILETIME + 表示用 SYSTEMTIME の変換。
pub fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

pub fn filetime_to_local_str(ft_u64: u64) -> String {
    if ft_u64 == 0 {
        return String::new();
    }
    let ft = FILETIME {
        dwLowDateTime: ft_u64 as u32,
        dwHighDateTime: (ft_u64 >> 32) as u32,
    };
    let mut local_ft = FILETIME::default();
    let mut st = SYSTEMTIME::default();
    unsafe {
        if FileTimeToLocalFileTime(&ft, &mut local_ft).is_ok()
            && FileTimeToSystemTime(&local_ft, &mut st).is_ok()
        {
            return crate::format::format_datetime(st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute);
        }
    }
    String::new()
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
            "[{:04}-{:02}-{:02} {:02}:{:02}:{:02}] {}\r\n",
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
