use std::path::Path;
use std::process::Command;
use windows::core::PCWSTR;
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
    KEY_READ, REG_SZ,
};
use crate::winutil::{combine_path, from_wide_slice, to_wide};

/// destroy-unattached: ウィンドウを閉じたら tmux のセッションと nvim も終了させる。
/// 付けないと閉じた後も nvim が裏に残り、次に同じファイルを開くと swap の警告が出る。
pub const NEOVIM_IN_TMUX: &str = "exec tmux new-session nvim . ';' set-option destroy-unattached on";

pub fn find_in_path(file_name: &str) -> Option<String> {
    let path_var = std::env::var("PATH").ok()?;
    for dir in path_var.split(';') {
        let dir = dir.trim().trim_matches('"');
        if dir.is_empty() { continue; }
        let cand = combine_path(dir, file_name);
        if Path::new(&cand).is_file() {
            return Some(cand);
        }
    }
    None
}

fn reg_default_string(root: HKEY, subkey: &str) -> Option<String> {
    let wsub = to_wide(subkey);
    let mut hkey = HKEY::default();
    unsafe {
        if RegOpenKeyExW(root, PCWSTR(wsub.as_ptr()), 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut typ = 0u32;
        let mut size = 0u32;
        let r = RegQueryValueExW(hkey, PCWSTR::null(), None, Some(&mut typ as *mut u32 as *mut _), None, Some(&mut size));
        let mut out = None;
        if r.is_ok() && typ == REG_SZ.0 && size >= 2 {
            let mut buf = vec![0u16; (size as usize + 1) / 2];
            if RegQueryValueExW(hkey, PCWSTR::null(), None, None, Some(buf.as_mut_ptr() as *mut u8), Some(&mut size)).is_ok() {
                out = Some(from_wide_slice(&buf));
            }
        }
        let _ = RegCloseKey(hkey);
        out
    }
}

pub fn find_everything(configured: &str) -> Option<String> {
    if !configured.trim().is_empty() {
        return Path::new(configured).is_file().then(|| configured.to_string());
    }
    let mut roots = Vec::new();
    if let Ok(v) = std::env::var("ProgramFiles") { roots.push(v); }
    if let Ok(v) = std::env::var("ProgramFiles(x86)") { roots.push(v); }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.to_string_lossy().into_owned());
        }
    }
    for root in roots {
        for rel in [r"Everything\Everything.exe", r"Everything 1.5a\Everything64.exe", "Everything.exe"] {
            let cand = combine_path(&root, rel);
            if Path::new(&cand).is_file() {
                return Some(cand);
            }
        }
    }
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        if let Some(cand) = reg_default_string(hive, r"Software\Microsoft\Windows\CurrentVersion\App Paths\Everything.exe") {
            if Path::new(&cand).is_file() {
                return Some(cand);
            }
        }
    }
    find_in_path("Everything.exe")
}

pub fn open_everything(configured: &str, folder: &str) -> Result<(), String> {
    let exe = find_everything(configured)
        .ok_or_else(|| "Everything.exeが見つかりません。オプション → ショートカットキーの設定 で場所を指定してください。".to_string())?;
    Command::new(&exe)
        .args(["-newwindow", "-path", folder])
        .spawn()
        .map_err(|e| format!("Everythingを起動できませんでした。\n{}", e))?;
    Ok(())
}

pub fn find_neovim(configured: &str) -> Option<String> {
    if !configured.trim().is_empty() {
        return Path::new(configured).is_file().then(|| configured.to_string());
    }
    if let Some(p) = find_in_path("nvim.exe") {
        return Some(p);
    }
    for env_key in ["ProgramFiles", "LOCALAPPDATA"] {
        if let Ok(root) = std::env::var(env_key) {
            let cand = combine_path(&root, r"Neovim\bin\nvim.exe");
            if Path::new(&cand).is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// \\wsl.localhost\Ubuntu\home\me（\\wsl$\... も可）を ("Ubuntu", "/home/me") に分ける。
pub fn try_parse_wsl_path(folder: &str) -> Option<(String, String)> {
    if !folder.starts_with(r"\\") {
        return None;
    }
    let parts: Vec<&str> = folder.trim_start_matches('\\').split('\\').filter(|s| !s.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    if !parts[0].eq_ignore_ascii_case("wsl$") && !parts[0].eq_ignore_ascii_case("wsl.localhost") {
        return None;
    }
    let distro = parts[1].to_string();
    let linux = format!("/{}", parts[2..].join("/"));
    Some((distro, linux))
}

/// Windows 形式のパスを WSL 内のパスに直す。
/// \\wsl.localhost\Ubuntu\home\me → /home/me、C:\work\a → /mnt/c/work/a。
/// それ以外（WSL 以外のネットワーク上のパスなど）は WSL から指せないので None。
pub fn to_wsl_path(path: &str) -> Option<String> {
    if let Some((_, linux)) = try_parse_wsl_path(path) {
        return Some(linux);
    }
    let b = path.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let drive = (b[0] as char).to_ascii_lowercase();
        let rest: Vec<&str> = path[2..].split(['\\', '/']).filter(|s| !s.is_empty()).collect();
        let mut out = format!("/mnt/{}", drive);
        for part in rest {
            out.push('/');
            out.push_str(part);
        }
        return Some(out);
    }
    None
}

pub fn can_open_in_wsl(folder: &str) -> bool {
    try_parse_wsl_path(folder).is_some()
        || (folder.len() >= 2 && folder.as_bytes()[0].is_ascii_alphabetic() && folder.as_bytes()[1] == b':')
}

pub fn wsl_exe_path() -> String {
    let sys = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    combine_path(&sys, r"System32\wsl.exe")
}

/// Windows Terminal で開くときのプロファイル名とタイトル。
/// AutoHotkey はこのタイトルのときだけ Esc で IME をオフにするため、タイトルを固定する。
pub const NEOVIM_TITLE: &str = "Neovim";

pub fn wsl_neovim_command(wsl: &str, folder: &str, windows_terminal: Option<&str>) -> (String, Vec<String>) {
    let mut args: Vec<String> = Vec::new();
    let folder = match try_parse_wsl_path(folder) {
        Some((distro, linux)) => {
            args.push("-d".to_string());
            args.push(distro);
            linux
        }
        None => folder.to_string(),
    };
    for a in ["--cd", folder.as_str(), "--exec", "bash", "-lic", NEOVIM_IN_TMUX] {
        args.push(a.to_string());
    }
    match windows_terminal {
        None => (wsl.to_string(), args),
        Some(wt) => {
            let mut wt_args: Vec<String> = ["-w", "-1", "new-tab", "-p", NEOVIM_TITLE, "--title", NEOVIM_TITLE, "--suppressApplicationTitle", wsl]
                .iter()
                .map(|s| s.to_string())
                .collect();
            wt_args.extend(args.iter().map(|a| a.replace(';', r"\;")));
            (wt.to_string(), wt_args)
        }
    }
}

/// Windows Terminal（wt.exe）。無ければ None。
pub fn find_windows_terminal() -> Option<String> {
    std::env::var("LOCALAPPDATA")
        .ok()
        .map(|d| combine_path(&d, r"Microsoft\WindowsApps\wt.exe"))
        .filter(|p| Path::new(p).is_file())
        .or_else(|| find_in_path("wt.exe"))
}

pub fn open_neovim(configured: &str, folder: &str) -> Result<(), String> {
    // ユーザーが nvim.exe のパスを明示設定している場合は（WSL UNC パスでない限り）それを優先
    if !configured.trim().is_empty() && try_parse_wsl_path(folder).is_none() {
        let exe = find_neovim(configured)
            .ok_or_else(|| "指定された nvim.exe が見つかりません。オプション → ショートカットキーの設定 を確認してください。".to_string())?;
        Command::new(&exe)
            .arg(".")
            .current_dir(folder)
            .spawn()
            .map_err(|e| format!("Neovimを起動できませんでした。\n{}", e))?;
        return Ok(());
    }
    let wsl = wsl_exe_path();
    if can_open_in_wsl(folder) {
        if Path::new(&wsl).is_file() {
            let wt = find_windows_terminal();
            let (exe, args) = wsl_neovim_command(&wsl, folder, wt.as_deref());
            Command::new(&exe)
                .args(&args)
                .spawn()
                .map_err(|e| format!("Neovimを起動できませんでした。\n{}", e))?;
            return Ok(());
        }
        if try_parse_wsl_path(folder).is_some() {
            return Err("wsl.exeが見つかりません。WSLがインストールされているか確認してください。".to_string());
        }
    }
    let exe = find_neovim(configured)
        .ok_or_else(|| "nvim.exeが見つかりません。オプション → ショートカットキーの設定 で場所を指定してください。".to_string())?;
    Command::new(&exe)
        .arg(".")
        .current_dir(folder)
        .spawn()
        .map_err(|e| format!("Neovimを起動できませんでした。\n{}", e))?;
    Ok(())
}

pub fn open_terminal(folder: &str) -> Result<(), String> {
    if let Some(wt_exe) = find_windows_terminal() {
        Command::new(&wt_exe)
            .args(["-d", &folder.replace(';', r"\;")])
            .spawn()
            .map_err(|e| format!("ターミナルを起動できませんでした。\n{}", e))?;
        return Ok(());
    }
    let shell = find_in_path("pwsh.exe").unwrap_or_else(|| {
        let sys = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        combine_path(&sys, r"System32\WindowsPowerShell\v1.0\powershell.exe")
    });
    Command::new(&shell)
        .current_dir(folder)
        .spawn()
        .map_err(|e| format!("ターミナルを起動できませんでした。\n{}", e))?;
    Ok(())
}

pub fn open_wsl(folder: &str) -> Result<(), String> {
    let wsl = wsl_exe_path();
    if !Path::new(&wsl).is_file() {
        return Err("wsl.exeが見つかりません。WSLがインストールされているか確認してください。".to_string());
    }
    let mut cmd = Command::new(&wsl);
    if let Some((distro, linux)) = try_parse_wsl_path(folder) {
        cmd.args(["-d", &distro, "--cd", &linux]);
    } else {
        cmd.args(["--cd", folder]);
    }
    cmd.spawn().map_err(|e| format!("WSLを起動できませんでした。\n{}", e))?;
    Ok(())
}

/// サーバーで cmd を実行する ssh の画面を開く。
fn open_ssh(host: &str, cmd: &str, title: Option<&str>) -> Result<(), String> {
    let wt = find_windows_terminal();
    let (exe, args) = ssh_terminal_command(host, cmd, title, wt.as_deref())?;
    Command::new(&exe).args(&args).spawn().map_err(|e| format!("ターミナルを起動できませんでした。\n{}", e))?;
    Ok(())
}

fn ssh_terminal_command(host: &str, cmd: &str, title: Option<&str>, windows_terminal: Option<&str>) -> Result<(String, Vec<String>), String> {
    let (ssh, args) = crate::remote::terminal_command(host, cmd)?;
    let Some(wt) = windows_terminal else { return Ok((ssh, args)) };
    let mut out: Vec<String> = ["-w", "-1", "new-tab"].iter().map(|s| s.to_string()).collect();
    if let Some(t) = title {
        out.extend(["-p", t, "--title", t, "--suppressApplicationTitle"].iter().map(|s| s.to_string()));
    }
    out.push(ssh);
    out.extend(args.iter().map(|a| a.replace(';', r"\;")));
    Ok((wt.to_string(), out))
}

/// SSH 接続先のフォルダーをサーバー上の Neovim（なければ Vim）で開く。
pub fn open_remote_neovim(host: &str, folder: &str) -> Result<(), String> {
    open_ssh(host, &remote_neovim(folder), Some(NEOVIM_TITLE))
}

fn remote_neovim(folder: &str) -> String {
    // nvim をホームに入れている場合もあるので、ログインシェルとして PATH を読み込んでから探す
    let script = "command -v nvim >/dev/null && exec nvim .; command -v vim >/dev/null && exec vim .; echo nvim: not found; exec bash";
    format!("cd {} && exec bash -lic '{}'", quote_sh(folder), script)
}

pub fn open_remote_terminal(host: &str, folder: &str) -> Result<(), String> {
    open_ssh(host, &format!("cd {} && exec bash -l", quote_sh(folder)), None)
}

fn quote_sh(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn find_vscode() -> Option<String> {
    for (key, rel) in [("LOCALAPPDATA", r"Programs\Microsoft VS Code\Code.exe"), ("ProgramFiles", r"Microsoft VS Code\Code.exe")] {
        if let Ok(root) = std::env::var(key) {
            let cand = combine_path(&root, rel);
            if Path::new(&cand).is_file() {
                return Some(cand);
            }
        }
    }
    // PATH にあるのは …\bin\code.cmd で、その 1 つ上に Code.exe がある
    let cmd = find_in_path("code.cmd")?;
    let exe = Path::new(&cmd).parent()?.parent()?.join("Code.exe");
    exe.is_file().then(|| exe.to_string_lossy().into_owned())
}

/// SSH 接続先の項目（パス、フォルダーか）を、VS Code の Remote-SSH 拡張機能で開く。
pub fn open_remote_vscode(host: &str, items: &[(String, bool)]) -> Result<(), String> {
    let exe = find_vscode().ok_or("VS Code が見つかりません。")?;
    Command::new(&exe).args(vscode_args(host, items)).spawn().map_err(|e| format!("VS Codeを起動できませんでした。\n{}", e))?;
    Ok(())
}

fn vscode_args(host: &str, items: &[(String, bool)]) -> Vec<String> {
    let dest = host.strip_prefix(crate::remote::SCHEME).unwrap_or(host);
    items
        .iter()
        .flat_map(|(path, dir)| {
            let kind = if *dir { "--folder-uri" } else { "--file-uri" };
            [kind.to_string(), format!("vscode-remote://ssh-remote+{}{}", dest, crate::remote::ops::percent_encode(path))]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_wsl_paths() {
        assert_eq!(
            try_parse_wsl_path(r"\\wsl.localhost\Ubuntu\home\me\src"),
            Some(("Ubuntu".into(), "/home/me/src".into()))
        );
        assert_eq!(
            try_parse_wsl_path(r"\\wsl$\Ubuntu"),
            Some(("Ubuntu".into(), "/".into()))
        );
        assert_eq!(
            try_parse_wsl_path(r"\\WSL.localhost\Ubuntu\mnt\c\a b"),
            Some(("Ubuntu".into(), "/mnt/c/a b".into()))
        );
        assert_eq!(try_parse_wsl_path(r"\\server\share\dir"), None);
        assert!(can_open_in_wsl(r"C:\work"));
        assert!(!can_open_in_wsl(r"\\server\share"));
    }

    #[test]
    fn wsl_neovim_commands() {
        let (exe, args) = wsl_neovim_command("wsl.exe", r"\\wsl.localhost\Ubuntu\home\me\src", None);
        assert_eq!(exe, "wsl.exe");
        assert_eq!(args, ["-d", "Ubuntu", "--cd", "/home/me/src", "--exec", "bash", "-lic", NEOVIM_IN_TMUX]);
        let (exe, args) = wsl_neovim_command(r"C:\Windows\System32\wsl.exe", r"C:\work\a;b", Some("wt.exe"));
        assert_eq!(exe, "wt.exe");
        assert_eq!(
            args,
            [
                "-w", "-1", "new-tab", "-p", "Neovim", "--title", "Neovim", "--suppressApplicationTitle",
                r"C:\Windows\System32\wsl.exe", "--cd", r"C:\work\a\;b", "--exec", "bash", "-lic",
                r"exec tmux new-session nvim . '\;' set-option destroy-unattached on",
            ]
        );
    }

    #[test]
    fn ssh_commands() {
        let (exe, args) = ssh_terminal_command("ssh://me@dev:2222", &remote_neovim("/srv/it's a;b"), Some("Neovim"), Some("wt.exe")).unwrap();
        assert_eq!(exe, "wt.exe");
        assert_eq!(args[..8], ["-w", "-1", "new-tab", "-p", "Neovim", "--title", "Neovim", "--suppressApplicationTitle"]);
        assert!(args[8].ends_with("ssh.exe"));
        assert_eq!(args[9..14], ["-t", "-p", "2222", "--", "me@dev"]);
        assert!(args[14].starts_with(r"cd '/srv/it'\''s a\;b' && exec bash -lic '"), "{}", args[14]);
        assert!(!args[14].replace(r"\;", "").contains(';'));
        assert!(ssh_terminal_command("ssh://-oProxyCommand=calc", "x", None, None).is_err());
        assert_eq!(
            vscode_args("ssh://dev", &[("/srv/a b".into(), true), ("/srv/日.txt".into(), false)]),
            ["--folder-uri", "vscode-remote://ssh-remote+dev/srv/a%20b", "--file-uri", "vscode-remote://ssh-remote+dev/srv/%E6%97%A5.txt"]
        );
    }

    #[test]
    fn wsl_path_conversion() {
        assert_eq!(to_wsl_path(r"\\wsl.localhost\Ubuntu\home\me\work\tools").as_deref(), Some("/home/me/work/tools"));
        assert_eq!(to_wsl_path(r"\\wsl$\Ubuntu\home\me\").as_deref(), Some("/home/me"));
        assert_eq!(to_wsl_path(r"\\wsl.localhost\Ubuntu").as_deref(), Some("/"));
        assert_eq!(to_wsl_path(r"C:\Users\me\a b.txt").as_deref(), Some("/mnt/c/Users/me/a b.txt"));
        assert_eq!(to_wsl_path(r"D:\").as_deref(), Some("/mnt/d"));
        assert_eq!(to_wsl_path(r"\\server\share\x"), None);
    }
}
