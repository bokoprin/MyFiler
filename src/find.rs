//! FindFirstFileExW / FindNextFileW の共通ラッパー（フォルダー列挙と並列走査で使う）。
use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_NO_MORE_FILES, HANDLE};
use windows::Win32::Storage::FileSystem::{
    FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
    FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
};

/// 検索ハンドル。破棄時に閉じる。
pub struct Find(HANDLE);

impl Find {
    /// NUL 終端の検索パターンで列挙を始め、最初の項目を data に入れる。
    pub fn open(pattern: &[u16], data: &mut WIN32_FIND_DATAW) -> windows::core::Result<Find> {
        debug_assert_eq!(pattern.last(), Some(&0));
        unsafe {
            FindFirstFileExW(
                PCWSTR(pattern.as_ptr()),
                FindExInfoBasic,
                data as *mut _ as *mut _,
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        }
        .map(Find)
    }

    /// 次の項目を data に入れる。もう無ければ Ok(false)。
    #[inline]
    pub fn next(&self, data: &mut WIN32_FIND_DATAW) -> windows::core::Result<bool> {
        match unsafe { FindNextFileW(self.0, data) } {
            Ok(()) => Ok(true),
            Err(e) if e.code() == ERROR_NO_MORE_FILES.to_hresult() => Ok(false),
            Err(e) => Err(e),
        }
    }
}

impl Drop for Find {
    fn drop(&mut self) {
        unsafe { let _ = FindClose(self.0); }
    }
}

/// 「.」と「..」か。
#[inline]
pub fn is_dot_entry(data: &WIN32_FIND_DATAW) -> bool {
    let c = &data.cFileName;
    c[0] == b'.' as u16 && (c[1] == 0 || (c[1] == b'.' as u16 && c[2] == 0))
}
