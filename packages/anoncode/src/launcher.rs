//! An `anoncode` command and a menu entry in the user's own folders, so
//! other programs (and a terminal) can start the AnonCode that last ran.
//!
//! A release runs from wherever it was unpacked, with nothing on PATH. On
//! start the app writes `~/.local/bin/anoncode`, a two-line script that
//! runs this folder's `anoncode`, and `~/.local/share/applications/anoncode.desktop`.
//! Both carry a marker line, and only files with that marker are ever
//! rewritten: anything else already there is left alone. Nothing is
//! written outside the home folder.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const MARK: &str = "Written by AnonCode";

/// Writes or updates the launcher and the menu entry for `root` under
/// `home`. Each is skipped when something that isn't AnonCode's is in the
/// way: a file of the same name, or (for the command) another `anoncode`
/// earlier on `path`, or (for the menu) another AnonCode menu entry.
pub fn install(home: &Path, root: &Path, path: Option<&std::ffi::OsStr>, data_dirs: &[PathBuf]) -> io::Result<()> {
    let start = root.join("anoncode");
    if !start.is_file() {
        return Ok(());
    }
    let bin = home.join(".local/bin");
    let command = bin.join("anoncode");
    let other_on_path = path.is_some_and(|p| std::env::split_paths(p).map(|d| d.join("anoncode")).any(|c| c != command && c.is_file() && !ours(&c)));
    if !other_on_path {
        let script = format!("#!/bin/sh\n# {MARK}: starts the AnonCode that last ran. Rewritten when that folder moves.\nexec {} \"$@\"\n", sh_quote(&start));
        write_if_ours(&command, &script, 0o755)?;
    }

    let apps = home.join(".local/share/applications");
    let entry = apps.join("anoncode.desktop");
    let other_entry = std::iter::once(apps.clone()).chain(data_dirs.iter().map(|d| d.join("applications"))).any(|dir| {
        fs::read_dir(&dir).into_iter().flatten().flatten().any(|e| {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_lowercase();
            name.contains("anoncode") && name.ends_with(".desktop") && p != entry && !ours(&p)
        })
    });
    if !other_entry {
        let desktop = format!(
            "[Desktop Entry]\n# {MARK}: rewritten when the AnonCode folder moves.\nType=Application\nName=AnonCode\nComment=Encrypted projects for a coding agent\nExec={}\nTerminal=false\nCategories=Development;\n",
            desktop_quote(&start)
        );
        write_if_ours(&entry, &desktop, 0o644)?;
    }
    Ok(())
}

/// Whether AnonCode wrote this file (a symlink never counts).
fn ours(path: &Path) -> bool {
    let plain = fs::symlink_metadata(path).is_ok_and(|m| m.is_file());
    plain && fs::read(path).is_ok_and(|b| b.len() < 4096 && String::from_utf8_lossy(&b).contains(MARK))
}

/// Writes `text` to `path` when nothing is there or AnonCode's own file
/// is, and it differs. Written beside it and renamed, so it is never half there.
fn write_if_ours(path: &Path, text: &str, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if fs::symlink_metadata(path).is_ok() {
        if !ours(path) || fs::read_to_string(path).is_ok_and(|t| t == text) {
            return Ok(());
        }
    }
    let dir = path.parent().ok_or_else(|| io::Error::other("no folder"))?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".anoncode-{}.tmp", std::process::id()));
    fs::write(&tmp, text)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

fn sh_quote(p: &Path) -> String {
    format!("'{}'", p.to_string_lossy().replace('\'', "'\\''"))
}

/// A path as one argument of a desktop entry's Exec line.
fn desktop_quote(p: &Path) -> String {
    let mut out = String::from("\"");
    for c in p.to_string_lossy().chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '%' => out.push_str("%%"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("anoncode-launcher-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn release(base: &Path, name: &str) -> PathBuf {
        let root = base.join(name);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("anoncode"), "#!/bin/sh\n").unwrap();
        root
    }

    #[test]
    fn writes_both_and_follows_the_folder_when_it_moves() {
        let base = tmp("move");
        let home = base.join("home");
        let first = release(&base, "Any Code's $folder");
        install(&home, &first, None, &[]).unwrap();
        let script = fs::read_to_string(home.join(".local/bin/anoncode")).unwrap();
        assert!(script.contains("exec '") && script.contains("Any Code'\\''s $folder/anoncode'"), "{script}");
        let desktop = fs::read_to_string(home.join(".local/share/applications/anoncode.desktop")).unwrap();
        assert!(desktop.contains("Exec=\"") && desktop.contains("\\$folder/anoncode\""), "{desktop}");

        let second = release(&base, "AnonCode-v2");
        install(&home, &second, None, &[]).unwrap();
        assert!(fs::read_to_string(home.join(".local/bin/anoncode")).unwrap().contains("AnonCode-v2/anoncode"));
        assert!(fs::read_to_string(home.join(".local/share/applications/anoncode.desktop")).unwrap().contains("AnonCode-v2/anoncode"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn leaves_files_that_are_not_its_own() {
        let base = tmp("other");
        let home = base.join("home");
        let root = release(&base, "rel");
        fs::create_dir_all(home.join(".local/bin")).unwrap();
        fs::write(home.join(".local/bin/anoncode"), "#!/bin/sh\necho mine\n").unwrap();
        let apps = home.join(".local/share/applications");
        fs::create_dir_all(&apps).unwrap();
        fs::write(apps.join("ferro-prog-anoncode.desktop"), "[Desktop Entry]\nExec=/opt/anoncode\n").unwrap();
        install(&home, &root, None, &[]).unwrap();
        assert_eq!(fs::read_to_string(home.join(".local/bin/anoncode")).unwrap(), "#!/bin/sh\necho mine\n");
        assert!(!apps.join("anoncode.desktop").exists(), "another menu entry for AnonCode is there already");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn no_command_when_another_anoncode_is_on_path() {
        let base = tmp("path");
        let home = base.join("home");
        let root = release(&base, "rel");
        let sys = base.join("usr-bin");
        fs::create_dir_all(&sys).unwrap();
        fs::write(sys.join("anoncode"), "#!/bin/sh\n").unwrap();
        let path = std::env::join_paths([sys.clone(), home.join(".local/bin")]).unwrap();
        install(&home, &root, Some(&path), &[]).unwrap();
        assert!(!home.join(".local/bin/anoncode").exists());
        let _ = fs::remove_dir_all(&base);
    }
}
