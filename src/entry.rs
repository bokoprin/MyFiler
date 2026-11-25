use std::cmp::Ordering;
use std::sync::Arc;
use crate::computer::is_computer_path;
use crate::winutil::{cmp_logical, combine_path, extension};

pub const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// 一覧に表示する 1 項目。
#[derive(Clone, Debug)]
pub struct FileEntry {
    pub name: String,
    /// 同じ一覧の親パスを共有し、操作時だけフルパスを組み立てる。
    pub parent_path: Arc<str>,
    /// PC やドライブは表示名から場所を組み立てられないため直接持つ。
    pub location_path: Option<String>,
    pub is_dir: bool,
    pub size: u64,
    /// フォルダーのサイズ計算で求めた値（None = 未計算）。
    pub computed_folder_size: Option<u64>,
    /// UTC FILETIME (100ns 単位、0 = 日時なし)
    pub modified_ft: u64,
    pub attributes: u32,
    /// ZIP 内の項目なら ZIP 内パス（"dir/file.txt"）。通常は None。
    pub zip_inner: Option<String>,
}

impl FileEntry {
    pub fn full_path(&self) -> String {
        if let Some(loc) = &self.location_path {
            loc.clone()
        } else {
            combine_path(&self.parent_path, &self.name)
        }
    }

    pub fn selection_key(&self) -> &str {
        self.location_path.as_deref().unwrap_or(&self.name)
    }

    pub fn is_computer(&self) -> bool {
        is_computer_path(self.location_path.as_deref())
    }

    pub fn can_navigate(&self) -> bool {
        self.is_dir || self.is_computer()
    }

    pub fn ext(&self) -> &str {
        if self.can_navigate() {
            ""
        } else {
            extension(&self.name)
        }
    }

    pub fn is_hidden(&self) -> bool {
        (self.attributes & FILE_ATTRIBUTE_HIDDEN) != 0
    }
}

pub const COL_NAME: usize = 0;
pub const COL_MODIFIED: usize = 1;
pub const COL_TYPE: usize = 2;
pub const COL_SIZE: usize = 3;

pub fn compare_entries(
    a: &FileEntry,
    b: &FileEntry,
    col: usize,
    ascending: bool,
    type_resolver: Option<&dyn Fn(&FileEntry) -> String>,
) -> Ordering {
    // フォルダーを常に先頭に並べる（エクスプローラー準拠）
    if a.can_navigate() != b.can_navigate() {
        return if a.can_navigate() { Ordering::Less } else { Ordering::Greater };
    }
    let ord = match col {
        COL_MODIFIED => a.modified_ft.cmp(&b.modified_ft),
        COL_TYPE => {
            if let Some(f) = type_resolver {
                cmp_logical(&f(a), &f(b))
            } else {
                cmp_logical(a.ext(), b.ext())
            }
        }
        COL_SIZE => {
            let sa = if a.is_dir { a.computed_folder_size.unwrap_or(0) } else { a.size };
            let sb = if b.is_dir { b.computed_folder_size.unwrap_or(0) } else { b.size };
            sa.cmp(&sb)
        }
        _ => cmp_logical(&a.name, &b.name),
    };
    let ord = if ord == Ordering::Equal {
        cmp_logical(&a.name, &b.name)
    } else {
        ord
    };
    if ascending { ord } else { ord.reverse() }
}
