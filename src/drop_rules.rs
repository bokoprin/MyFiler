use crate::remote::is_remote;
use crate::winutil::{parent_dir, path_equals, path_root};

pub const DROPEFFECT_NONE: u32 = 0;
pub const DROPEFFECT_COPY: u32 = 1;
pub const DROPEFFECT_MOVE: u32 = 2;

pub const MK_SHIFT_KEY: u32 = 0x0004;
pub const MK_CONTROL_KEY: u32 = 0x0008;

/// ファイルのドラッグ＆ドロップ規則（一覧・フォルダーツリー・タブ見出しで共通）。
pub fn decide(key_state: u32, allowed: u32, sources: &[String], target: &str) -> u32 {
    if sources.is_empty() || target.is_empty() {
        return DROPEFFECT_NONE;
    }
    let target_lower = target.to_lowercase();
    // SSH 接続先は接続先ごとに 1 つのドライブのように扱う
    let root_of = |p: &str| match crate::remote::split(p) {
        Some((host, _)) => Some(host.to_string()),
        None => path_root(p),
    };
    for s in sources {
        if path_equals(s, target) {
            return DROPEFFECT_NONE;
        }
        if is_remote(s) {
            if target.starts_with(&format!("{}/", s.trim_end_matches('/'))) {
                return DROPEFFECT_NONE;
            }
            continue;
        }
        let prefix = format!("{}\\", s.trim_end_matches('\\').to_lowercase());
        if target_lower.starts_with(&prefix) {
            return DROPEFFECT_NONE;
        }
    }

    let mut effect = if (key_state & MK_CONTROL_KEY) != 0 {
        DROPEFFECT_COPY
    } else if (key_state & MK_SHIFT_KEY) != 0 {
        DROPEFFECT_MOVE
    } else {
        let target_root = root_of(target);
        let same_root = target_root.is_some()
            && sources.iter().all(|s| {
                match (root_of(s), &target_root) {
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    _ => false,
                }
            });
        if same_root { DROPEFFECT_MOVE } else { DROPEFFECT_COPY }
    };

    if (allowed & effect) == 0 {
        effect = if (allowed & DROPEFFECT_COPY) != 0 { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
    }
    if effect == DROPEFFECT_MOVE
        && sources.iter().all(|s| parent_dir(s).map(|p| path_equals(&p, target)).unwrap_or(false))
    {
        return DROPEFFECT_NONE;
    }
    effect
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_rule_decisions() {
        let srcs = vec![r"C:\work\a.txt".to_string()];
        assert_eq!(decide(0, DROPEFFECT_COPY | DROPEFFECT_MOVE, &srcs, r"C:\dest"), DROPEFFECT_MOVE);
        assert_eq!(decide(MK_CONTROL_KEY, DROPEFFECT_COPY | DROPEFFECT_MOVE, &srcs, r"C:\dest"), DROPEFFECT_COPY);
        assert_eq!(decide(0, DROPEFFECT_COPY | DROPEFFECT_MOVE, &srcs, r"D:\dest"), DROPEFFECT_COPY);
        assert_eq!(decide(MK_SHIFT_KEY, DROPEFFECT_COPY | DROPEFFECT_MOVE, &srcs, r"D:\dest"), DROPEFFECT_MOVE);
        assert_eq!(decide(0, DROPEFFECT_COPY | DROPEFFECT_MOVE, &srcs, r"C:\work"), DROPEFFECT_NONE);
        let dir_srcs = vec![r"C:\work\sub".to_string()];
        assert_eq!(decide(0, DROPEFFECT_COPY | DROPEFFECT_MOVE, &dir_srcs, r"C:\work\sub\inner"), DROPEFFECT_NONE);
        let both = DROPEFFECT_COPY | DROPEFFECT_MOVE;
        let remote = vec!["ssh://dev/home/a".to_string()];
        assert_eq!(decide(0, both, &remote, "ssh://dev/srv"), DROPEFFECT_MOVE);
        assert_eq!(decide(MK_CONTROL_KEY, both, &remote, "ssh://dev/home"), DROPEFFECT_COPY);
        assert_eq!(decide(0, both, &remote, "ssh://dev/home"), DROPEFFECT_NONE);
        assert_eq!(decide(0, both, &remote, "ssh://dev/home/a/b"), DROPEFFECT_NONE);
        assert_eq!(decide(0, both, &remote, "ssh://dev/home/A"), DROPEFFECT_MOVE);
        assert_eq!(decide(0, both, &remote, "ssh://other/home"), DROPEFFECT_COPY);
        assert_eq!(decide(0, both, &remote, r"C:\dest"), DROPEFFECT_COPY);
        assert_eq!(decide(0, both, &srcs, "ssh://dev/home"), DROPEFFECT_COPY);
    }
}
