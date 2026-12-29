//! The plaintext copy of a sealed tree that real tools need.
//!
//! Compilers, language servers, git and the agent itself work on files, so
//! while a project is unlocked its tree is written out under the project's
//! `run/` folder. [`sync_back`] seals what changed there back into the
//! [`Efs`]; [`wipe`] removes the plaintext when the project is locked.
//! Between those two, plaintext exists on disk, inside the AnonCode folder
//! and nowhere else.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use crate::efs::{sha256_hex, Efs, Entry};
use crate::fsx::{create_private_dir, join_within};
use crate::Result;

/// Folders that are rebuilt rather than kept: they are never sealed.
pub const SKIP_DIRS: &[&str] = &["node_modules", "target", ".next", "__pycache__", ".venv", ".anoncode"];
/// Files larger than this are left out of the vault (and reported).
pub const MAX_FILE: u64 = 256 * 1024 * 1024;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Synced {
    pub changed: Vec<String>,
    pub deleted: Vec<String>,
    /// Too large, unreadable, or not a regular file or symlink.
    pub skipped: Vec<String>,
}

/// Threads that unpack a project. A few are enough to keep a disk busy, and
/// the rest of the machine stays free.
const UNPACKERS: usize = 4;

/// Writes every file in `efs` under `dir`. Returns how many were written.
pub fn materialize(efs: &Efs, dir: &Path) -> Result<usize> {
    materialize_skipping(efs, dir, &[])
}

/// [`materialize`], leaving out what is under the `skip` paths.
pub fn materialize_skipping(efs: &Efs, dir: &Path, skip: &[&str]) -> Result<usize> {
    create_private_dir(dir)?;
    let mut files = Vec::new();
    let mut links = Vec::new();
    let mut parents = BTreeSet::new();
    for (path, entry) in efs.manifest() {
        if under(path, skip) {
            continue;
        }
        let abs = join_within(dir, path)?;
        if let Some(parent) = abs.parent() {
            if !parents.contains(parent) {
                fs::create_dir_all(parent)?;
                parents.insert(parent.to_path_buf());
            }
        }
        if let Some(target) = &entry.link {
            links.push((target, abs));
        } else {
            files.push((path, entry, abs));
        }
    }
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(UNPACKERS);
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let work = || -> Result<usize> {
        let mut n = 0;
        while !failed.load(Ordering::Relaxed) {
            let Some((path, entry, abs)) = files.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
            match write_out(efs, path, entry, abs) {
                Ok(true) => n += 1,
                Ok(false) => {}
                Err(e) => {
                    failed.store(true, Ordering::Relaxed);
                    return Err(e);
                }
            }
        }
        Ok(n)
    };
    let mut n = std::thread::scope(|scope| {
        let running: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
        running.into_iter().map(|t| t.join().expect("unpacking a file panicked")).sum::<Result<usize>>()
    })?;
    // Links last, so no file is ever written through one.
    for (target, abs) in links {
        #[cfg(unix)]
        {
            let _ = fs::remove_file(&abs);
            std::os::unix::fs::symlink(target, &abs)?;
        }
        #[cfg(not(unix))]
        let _ = (target, abs);
        n += 1;
    }
    Ok(n)
}

/// Writes one file with its mode and recorded time. False if its record is gone.
fn write_out(efs: &Efs, path: &str, entry: &Entry, abs: &Path) -> Result<bool> {
    let Some(data) = efs.read(path)? else { return Ok(false) };
    let mut opts = fs::File::options();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut file = opts.open(abs)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(if entry.exec { 0o700 } else { 0o600 }))?;
    }
    file.write_all(&data)?;
    // Keep the recorded time, so the next sync sees the file as unchanged
    // and build tools don't see everything as new.
    let _ = file.set_modified(UNIX_EPOCH + Duration::from_millis(entry.mtime));
    Ok(true)
}

/// Whether `path` is one of `folders` or inside one.
fn under(path: &str, folders: &[&str]) -> bool {
    folders.iter().any(|f| path.strip_prefix(f).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
}

/// Seals files that were created or changed under `dir` into `efs`, and
/// drops the ones that were deleted there. `dir` is the truth: after this,
/// `efs` holds what `dir` holds (less the skipped folders and files).
pub fn sync_back(efs: &mut Efs, dir: &Path) -> Result<Synced> {
    sync_back_skipping(efs, dir, SKIP_DIRS)
}

/// [`sync_back`] with its own list to leave out: folder names, and paths from
/// the root (those with a `/`).
pub fn sync_back_skipping(efs: &mut Efs, dir: &Path, skip: &[&str]) -> Result<Synced> {
    let mut out = Synced::default();
    let mut seen = BTreeSet::new();
    if dir.is_dir() {
        walk(efs, dir, dir, skip, &mut seen, &mut out)?;
        for path in efs.paths() {
            if !seen.contains(&path) {
                efs.remove(&path)?;
                out.deleted.push(path);
            }
        }
    }
    efs.flush()?;
    Ok(out)
}

fn walk(efs: &mut Efs, root: &Path, dir: &Path, skip: &[&str], seen: &mut BTreeSet<String>, out: &mut Synced) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let full = entry.path();
        let Some(rel) = full.strip_prefix(root).ok().and_then(|p| p.to_str()).map(|s| s.replace('\\', "/")) else {
            out.skipped.push(full.to_string_lossy().into_owned());
            continue;
        };
        let meta = match fs::symlink_metadata(&full) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64).unwrap_or(0);
        if meta.is_dir() {
            if name.to_str().is_some_and(|n| skip.contains(&n)) || skip.contains(&rel.as_str()) {
                continue;
            }
            walk(efs, root, &full, skip, seen, out)?;
        } else if meta.file_type().is_symlink() {
            let target = fs::read_link(&full)?.to_string_lossy().into_owned();
            if efs.entry(&rel).and_then(|e| e.link.as_deref()) != Some(target.as_str()) {
                efs.write_link(&rel, &target, mtime)?;
                out.changed.push(rel.clone());
            }
            seen.insert(rel);
        } else if meta.is_file() {
            if meta.len() > MAX_FILE {
                out.skipped.push(rel);
                continue;
            }
            let exec = is_exec(&meta);
            let same_stat = efs.entry(&rel).is_some_and(|e| e.link.is_none() && e.size == meta.len() && e.mtime == mtime && e.hash.is_some());
            if same_stat {
                efs.touch(&rel, mtime, exec);
                seen.insert(rel);
                continue;
            }
            let data = match fs::read(&full) {
                Ok(d) => d,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => {
                    out.skipped.push(rel);
                    continue;
                }
            };
            let same = efs.entry(&rel).is_some_and(|e| e.link.is_none() && e.size == data.len() as u64 && e.hash.as_deref() == Some(sha256_hex(&data).as_str()));
            if same {
                efs.touch(&rel, mtime, exec);
            } else {
                efs.write(&rel, &data, mtime, exec)?;
                out.changed.push(rel.clone());
            }
            seen.insert(rel);
        } else {
            // Sockets, pipes and devices have no place in a vault.
            out.skipped.push(rel);
        }
    }
    Ok(())
}

#[cfg(unix)]
fn is_exec(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o100 != 0
}

#[cfg(not(unix))]
fn is_exec(_meta: &fs::Metadata) -> bool {
    false
}

/// Removes the plaintext tree.
pub fn wipe(dir: &Path) -> Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Encrypts a folder's files into `efs` (an import). Unlike [`sync_back`]
/// nothing already in `efs` is removed. Returns the number of files added
/// or changed.
pub fn import(efs: &mut Efs, source: &Path) -> Result<Synced> {
    let mut out = Synced::default();
    let mut seen = BTreeSet::new();
    walk(efs, source, source, SKIP_DIRS, &mut seen, &mut out)?;
    efs.flush()?;
    Ok(out)
}
