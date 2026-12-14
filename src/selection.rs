use crate::file_pane::FilePane;
use std::collections::HashSet;
use windows::Win32::UI::Controls::{LVIS_FOCUSED, LVIS_SELECTED};

impl FilePane {
    // フォーカスは選択とは独立している。複数選択時も最後に操作した行へ戻す。
    pub fn restore_selection(
        &self,
        keys: &[String],
        focus: Option<&str>,
    ) -> (Option<usize>, Option<usize>) {
        if keys.is_empty() && focus.is_none() {
            return (None, None);
        }
        let mut first = None;
        let mut focused = None;
        let set: HashSet<&str> = keys.iter().map(String::as_str).collect();
        let mut fallback = None;
        for (vi, &ei) in self.view.iter().enumerate() {
            let entry = &self.all_entries[ei];
            let path;
            let key = if self.search.is_some() {
                path = entry.full_path();
                &path
            } else {
                entry.selection_key()
            };
            if set.contains(key) {
                self.set_item_state(vi as i32, LVIS_SELECTED.0, LVIS_SELECTED.0);
                first.get_or_insert(vi);
            } else if keys.len() == 1 && crate::winutil::path_equals(key, &keys[0]) {
                fallback = Some(vi);
            }
            if focus == Some(key) {
                focused = Some(vi);
            }
            if keys.len() == 1 && first.is_some() && (focus.is_none() || focused.is_some()) {
                break;
            }
        }
        if first.is_none()
            && let Some(vi) = fallback
        {
            self.set_item_state(vi as i32, LVIS_SELECTED.0, LVIS_SELECTED.0);
            first = Some(vi);
        }
        if let Some(vi) = focused.or(first) {
            self.set_item_state(vi as i32, LVIS_FOCUSED.0, LVIS_FOCUSED.0);
        }
        (first, focused)
    }
}

pub fn total_bytes(entries: &[&crate::entry::FileEntry]) -> Option<u64> {
    entries
        .iter()
        .filter(|e| !e.can_navigate())
        .map(|e| e.size)
        .reduce(u64::saturating_add)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::{FileEntry, NO_FOLDER_SIZE};

    #[test]
    fn virtual_computer_is_excluded_from_selection_size() {
        let pc = FileEntry {
            name: "PC".into(),
            parent_path: "".into(),
            location_path: Some(crate::computer::COMPUTER_PATH.into()),
            zip_inner: None,
            size: NO_FOLDER_SIZE,
            modified_ft: 0,
            is_dir: false,
        };
        let file = FileEntry {
            location_path: None,
            size: 42,
            ..pc.clone()
        };
        assert_eq!(total_bytes(&[&pc]), None);
        assert_eq!(total_bytes(&[&pc, &file]), Some(42));
    }
}
