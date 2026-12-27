//! What the app needs from Windows where Linux has process groups, parent-death signals and file modes.

use std::collections::BTreeMap;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

/// No console window flashes up for a program that has none of its own.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The job each agent server runs in, by its process id. A job holds the server and everything it starts. Windows ends
/// what is in a job when its last handle closes, so a killed or crashed app takes its agents with it.
static JOBS: Mutex<BTreeMap<u32, usize>> = Mutex::new(BTreeMap::new());

pub fn hide_console(cmd: &mut Command) {
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// Puts a server just started in a job of its own. An error means it could outlive the app, so the caller stops it.
pub fn tie_to_app(child: &Child) -> io::Result<()> {
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let size = std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
        let set = SetInformationJobObject(job, JobObjectExtendedLimitInformation, &limits as *const _ as *const _, size);
        if set == 0 || AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE) == 0 {
            let error = io::Error::last_os_error();
            CloseHandle(job);
            return Err(error);
        }
        JOBS.lock().unwrap_or_else(|e| e.into_inner()).insert(child.id(), job as usize);
    }
    Ok(())
}

/// Ends a server and everything it started.
pub fn end_tree(child: &Child) {
    if let Some(job) = JOBS.lock().unwrap_or_else(|e| e.into_inner()).remove(&child.id()) {
        unsafe {
            TerminateJobObject(job as HANDLE, 1);
            CloseHandle(job as HANDLE);
        }
    }
}

/// Lets only the current user (and the system) into a folder and what is made in it later.
pub fn make_private(dir: &Path) -> io::Result<()> {
    let name = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let user = name("USERNAME").ok_or_else(|| io::Error::other("no USERNAME to give the folder to"))?;
    let user = name("USERDOMAIN").map_or(user.clone(), |d| format!("{d}\\{user}"));
    let mut cmd = Command::new("icacls");
    // *S-1-5-18 is the system account, whatever it is called in the user's language.
    cmd.arg(dir).args(["/inheritance:r", "/grant:r", &format!("{user}:(OI)(CI)F"), "/grant:r", "*S-1-5-18:(OI)(CI)F", "/q"]);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    hide_console(&mut cmd);
    if cmd.status()?.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("could not make {} private", dir.display())))
    }
}

/// Git for Windows' Bash. The agent's prompts and guards are written for Bash, so it is used when it is there;
/// otherwise the agent gets PowerShell.
pub fn git_bash() -> Option<PathBuf> {
    let folder = |k: &str, rest: &str| std::env::var_os(k).map(|d| PathBuf::from(d).join(rest));
    let on_path = std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).find(|d| d.join("git.exe").is_file()));
    [on_path.and_then(|d| d.parent().map(PathBuf::from)), folder("ProgramFiles", "Git"), folder("LOCALAPPDATA", "Programs/Git")]
        .into_iter()
        .flatten()
        .map(|git| git.join("bin").join("bash.exe"))
        .find(|b| b.is_file())
}

/// Installs the agent's dependencies when they aren't there: they hold links between folders, which a zip can't.
pub fn install_dependencies(root: &Path) -> io::Result<()> {
    let installed = std::fs::read_dir(root.join("node_modules").join(".bun")).is_ok_and(|mut d| d.next().is_some());
    let bun = root.join("bin").join("bun.exe");
    if installed || !bun.is_file() {
        return Ok(());
    }
    let mut cmd = Command::new(bun);
    cmd.args(["install", "--frozen-lockfile", "--ignore-scripts", "--production"]).current_dir(root).stdin(Stdio::null());
    hide_console(&mut cmd);
    let out = cmd.output()?;
    if out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    let end: Vec<&str> = text.lines().rev().take(8).collect();
    Err(io::Error::other(format!("the agent's dependencies couldn't be installed (this needs the internet once):\n{}", end.into_iter().rev().collect::<Vec<_>>().join("\n"))))
}

/// Windows' own file or folder chooser. None when it couldn't be shown; empty when it was closed without a choice.
pub fn choose(title: &str, folder: bool) -> Option<Vec<PathBuf>> {
    let script = if folder {
        "$d = New-Object System.Windows.Forms.FolderBrowserDialog; $d.Description = $env:ANONCODE_TITLE; if ($d.ShowDialog() -eq 'OK') { $d.SelectedPath }"
    } else {
        "$d = New-Object System.Windows.Forms.OpenFileDialog; $d.Title = $env:ANONCODE_TITLE; $d.Multiselect = $true; if ($d.ShowDialog() -eq 'OK') { $d.FileNames }"
    };
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-STA", "-Command"]).arg(format!("[Console]::OutputEncoding = [Text.Encoding]::UTF8; Add-Type -AssemblyName System.Windows.Forms; {script}"));
    cmd.env("ANONCODE_TITLE", title).stdin(Stdio::null()).stderr(Stdio::null());
    hide_console(&mut cmd);
    let out = cmd.output().ok().filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim_start_matches('\u{feff}').trim()).filter(|l| !l.is_empty()).map(PathBuf::from).collect())
}

/// What Windows programs need to start at all: an agent starts with an empty environment otherwise.
pub fn system_environment() -> Vec<(String, String)> {
    [
        "SystemRoot", "SystemDrive", "windir", "ComSpec", "PATHEXT", "OS", "PROCESSOR_ARCHITECTURE", "NUMBER_OF_PROCESSORS", "USERPROFILE", "USERNAME", "USERDOMAIN", "HOMEDRIVE", "HOMEPATH", "APPDATA",
        "LOCALAPPDATA", "ProgramData", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "CommonProgramFiles",
    ]
    .into_iter()
    .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn ending_a_server_ends_what_it_started() {
        let mark = std::env::temp_dir().join(format!("anoncode-job-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&mark);
        // cmd starts a second program, which would write the file after a few seconds.
        let mut cmd = Command::new("cmd");
        cmd.args(["/c", &format!("ping -n 5 127.0.0.1 >nul & echo late> {}", mark.display())]);
        hide_console(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        tie_to_app(&child).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        end_tree(&child);
        let started = Instant::now();
        child.wait().unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
        std::thread::sleep(Duration::from_secs(6));
        assert!(!mark.exists());
    }

    #[test]
    fn a_private_folder_can_still_be_used() {
        let dir = std::env::temp_dir().join(format!("anoncode-private-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        make_private(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "hello").unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "hello");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
