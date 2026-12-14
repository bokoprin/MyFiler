use crate::entry::FileEntry;
use std::collections::HashMap;

use crate::entry::{
    COL_MODIFIED, COL_SIZE, COL_TYPE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
    NO_FOLDER_SIZE, compare_entries,
};
use crate::file_pane::{COL_LOCATION, FilePane};
use crate::winutil::{combine_path, filetime_to_u64, from_wide_slice, to_wide, trim_end_sep};
use std::collections::HashSet;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{FindClose, FindFirstFileW, WIN32_FIND_DATAW};
use windows::Win32::UI::Controls::LVM_REDRAWITEMS;
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
use windows::core::PCWSTR;

pub fn preserve_sizes(old: &[FileEntry], new: &mut [FileEntry]) {
    let sizes: HashMap<_, _> = old
        .iter()
        .filter_map(|e| Some((e.name.as_str(), (e.modified_ft, e.computed_folder_size()?))))
        .collect();
    for e in new {
        if e.is_dir
            && let Some(&(stamp, size)) = sizes.get(e.name.as_str())
            && stamp == e.modified_ft
        {
            e.set_computed_folder_size(size);
        }
    }
}

pub struct Delta {
    names: HashSet<String>,
    entries: Vec<FileEntry>,
}

// イベントの順序には依存せず、同名の連続保存や一時ファイルからの置換も最終状態を読む。
pub fn read(
    path: &str,
    names: HashSet<String>,
    hidden: bool,
    cancel: &AtomicBool,
) -> Option<Delta> {
    let parent: Arc<str> = Arc::from(trim_end_sep(path));
    let mut entries = Vec::with_capacity(names.len());
    for name in &names {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let mut data = WIN32_FIND_DATAW::default();
        let full = to_wide(&combine_path(path, name));
        match unsafe { FindFirstFileW(PCWSTR(full.as_ptr()), &mut data) } {
            Ok(h) => unsafe {
                let _ = FindClose(h);
            },
            Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => continue,
            Err(_) => return None,
        }
        // 短いファイル名や大文字小文字だけの変更は全件列挙で確定する。
        if from_wide_slice(&data.cFileName) != *name {
            return None;
        }
        if !hidden && data.dwFileAttributes & FILE_ATTRIBUTE_HIDDEN != 0 {
            continue;
        }
        let is_dir = data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        entries.push(FileEntry {
            name: name.clone(),
            parent_path: parent.clone(),
            location_path: None,
            zip_inner: None,
            is_dir,
            size: if is_dir {
                NO_FOLDER_SIZE
            } else {
                (data.nFileSizeHigh as u64) << 32 | data.nFileSizeLow as u64
            },
            modified_ft: filetime_to_u64(data.ftLastWriteTime),
        });
    }
    Some(Delta { names, entries })
}

impl FilePane {
    pub fn apply_delta(&mut self, mut delta: Delta) {
        if self.folder_size_cancel.is_none() {
            self.folder_size_status = None;
        }
        for name in &delta.names {
            self.overlays.remove(&name.to_lowercase());
        }
        let col = self.sort_col;
        let asc = self.sort_asc;
        let sorted = self.sorted_state == Some((col, asc));
        let mut redraw = Vec::new();
        let mut structural = false;
        // 並び順の変わらない更新なら選択・スクロール・絞り込みに触れない。
        for (i, old) in self.all_entries.iter_mut().enumerate() {
            if old.location_path.is_some() || !delta.names.contains(&old.name) {
                continue;
            }
            let Some(j) = delta.entries.iter().position(|e| e.name == old.name) else {
                structural = true;
                continue;
            };
            let new = &mut delta.entries[j];
            if old.is_dir && new.is_dir && old.modified_ft == new.modified_ft {
                new.size = old.size;
            }
            if old.is_dir != new.is_dir
                || (col == COL_SIZE && old.size != new.size)
                || (col == COL_MODIFIED && old.modified_ft != new.modified_ft)
            {
                structural = true;
                continue;
            }
            delta.names.remove(&old.name);
            *old = delta.entries.swap_remove(j);
            redraw.push(i);
            if delta.names.is_empty() {
                break;
            }
        }
        if structural || !delta.entries.is_empty() {
            let keys = self.selected_keys();
            let focus = self.focus_key();
            self.all_entries
                .retain(|e| e.location_path.is_some() || !delta.names.contains(&e.name));
            if sorted && col != COL_TYPE && col != COL_LOCATION {
                for entry in delta.entries {
                    let i = self
                        .all_entries
                        .partition_point(|e| compare_entries(e, &entry, col, asc).is_lt());
                    self.all_entries.insert(i, entry);
                }
            } else {
                self.all_entries.extend(delta.entries);
                self.sorted_state = None;
            }
            self.refresh_view(&keys, focus.as_deref());
        } else {
            for i in redraw {
                if let Ok(row) = self.view.binary_search(&i) {
                    unsafe {
                        SendMessageW(
                            self.list,
                            LVM_REDRAWITEMS,
                            WPARAM(row),
                            LPARAM(row as isize),
                        );
                    }
                }
            }
            self.update_status();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keeps_only_unchanged_folder_sizes() {
        let folder = FileEntry {
            name: "folder".into(),
            parent_path: "".into(),
            location_path: None,
            zip_inner: None,
            size: 42,
            modified_ft: 100,
            is_dir: true,
        };
        let mut current = FileEntry {
            size: NO_FOLDER_SIZE,
            ..folder.clone()
        };
        preserve_sizes(
            std::slice::from_ref(&folder),
            std::slice::from_mut(&mut current),
        );
        assert_eq!(current.computed_folder_size(), Some(42));
        current.modified_ft += 1;
        current.size = NO_FOLDER_SIZE;
        preserve_sizes(&[folder], std::slice::from_mut(&mut current));
        assert_eq!(current.computed_folder_size(), None);
    }

    #[test]
    fn replacement_and_deletion_use_final_state() {
        let dir = std::env::temp_dir().join(format!("myfiler-delta-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let f = dir.join("更新.txt");
        std::fs::write(&f, b"1").unwrap();
        std::fs::write(&f, b"new").unwrap();
        let names = HashSet::from(["更新.txt".into(), "deleted.txt".into()]);
        let cancel = AtomicBool::new(false);
        let d = read(dir.to_str().unwrap(), names, true, &cancel).unwrap();
        assert_eq!(d.entries.len(), 1);
        assert_eq!(d.entries[0].size, 3);
        std::fs::remove_file(f).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
