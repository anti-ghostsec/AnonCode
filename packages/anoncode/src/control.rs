//! A window another program controls: `anoncode --controlled-by NAME`.
//!
//! The controlling program (Sprig, the desktop companion) starts its own
//! AnonCode window with its own profile (`ANONCODE_HOME`), encrypted the same
//! way as anyone's. It holds the profile's passphrase itself and gives it on
//! stdin with a token for this launch:
//!
//! ```text
//! line 1: the profile's passphrase (set on first run)
//! line 2: the control token
//! ```
//!
//! Neither goes in the environment or the command line, where other
//! programs could read it. The token is the basic-auth password (user
//! `opencode`) of every agent server the window starts, and the bearer token
//! of its control endpoint: HTTP on a unix socket beside the discovery file,
//! so the folder's permissions guard it as well as the token. Nothing of the
//! control traffic is logged. When the controller exits, its end of stdin
//! closes: the window says so, stops answering control requests and takes
//! its discovery file away; the window itself stays open for the user.
//!
//! Discovery: `$XDG_RUNTIME_DIR/app-control/anoncode-<pid>.json` (folder
//! 0700, file 0600, written whole by rename), with no secret in it. It is
//! written once the window is unlocked, even with no project open, and again
//! whenever projects open or close.

use std::io::{BufRead, Read};
#[cfg(unix)]
use std::io::{BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
#[cfg(unix)]
use std::time::Duration;

use serde_json::{json, Value};
use zeroize::Zeroizing;

/// Who controls the window, and the secrets it gave on stdin.
pub struct Control {
    pub by: String,
    pub token: Zeroizing<String>,
    pub passphrase: Zeroizing<String>,
}

impl Control {
    /// Reads the passphrase and the token from the first two lines of stdin.
    pub fn from_stdin(by: &str) -> Result<Control, String> {
        let stdin = std::io::stdin();
        let mut lines = stdin.lock();
        let mut read = || -> Result<Zeroizing<String>, String> {
            let mut line = Zeroizing::new(String::new());
            lines.read_line(&mut line).map_err(|e| format!("could not read stdin: {e}"))?;
            let trimmed = Zeroizing::new(line.trim_end_matches(['\n', '\r']).to_string());
            if trimmed.is_empty() {
                return Err("--controlled-by needs the passphrase on line 1 of stdin and the control token on line 2".into());
            }
            Ok(trimmed)
        };
        let passphrase = read()?;
        let token = read()?;
        if token.len() < 16 {
            return Err("the control token must be at least 16 characters".into());
        }
        let by = by.trim();
        if by.is_empty() || by.len() > 40 || by.chars().any(char::is_control) {
            return Err("--controlled-by needs a short name".into());
        }
        Ok(Control { by: by.to_string(), token, passphrase })
    }

    pub fn title(&self) -> String {
        format!("AnonCode — controlled by {}", self.by)
    }

    /// The window's app id, its WM_CLASS class on X11: "anoncode-" and the
    /// controller's name, so the desktop (and the controller) can tell the
    /// window apart without reading its title.
    pub fn app_id(&self) -> String {
        let name: String = self.by.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        format!("anoncode-{name}")
    }
}

/// Waits until the controller's end of stdin closes, then calls `gone`.
pub fn watch_stdin(gone: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        let mut sink = [0u8; 256];
        let mut stdin = std::io::stdin();
        while matches!(stdin.read(&mut sink), Ok(n) if n > 0) {}
        gone();
    });
}

/// Where the discovery file goes; None without `$XDG_RUNTIME_DIR`.
pub fn discovery_path() -> Option<PathBuf> {
    let run = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|p| p.is_dir())?;
    Some(run.join("app-control").join(format!("anoncode-{}.json", std::process::id())))
}

/// Takes away the files of AnonCode windows that were killed before they
/// could clean up: `anoncode-<pid>.json` and `.sock` whose process is gone.
#[cfg(unix)]
pub fn sweep_stale(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix("anoncode-") else { continue };
        let pid = rest.split('.').next().unwrap_or("");
        let Ok(pid) = pid.parse::<i32>() else { continue };
        // kill(pid, 0) fails with ESRCH only when no such process exists.
        let gone = unsafe { libc::kill(pid, 0) } == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        if gone && (name.ends_with(".json") || name.ends_with(".sock") || name.ends_with(".json.tmp")) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The control socket, beside the discovery file.
pub fn socket_path(discovery: &std::path::Path) -> PathBuf {
    discovery.with_extension("sock")
}

/// The app-control folder, made private.
#[cfg(unix)]
fn private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// One open project, as the controller sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: String,
    pub name: String,
    pub url: String,
    pub directory: String,
}

impl Entry {
    pub fn json(&self) -> Value {
        json!({ "id": self.id, "name": self.name, "url": self.url, "directory": self.directory })
    }
}

/// The discovery file's contents.
pub fn discovery(by: &str, title: &str, control: Option<&std::path::Path>, projects: &[Entry]) -> Value {
    json!({
        "app": "anoncode",
        "pid": std::process::id(),
        "controlledBy": by,
        "window": title,
        "control": control.map(|path| format!("unix:{}", path.display())),
        "projects": projects.iter().map(Entry::json).collect::<Vec<_>>(),
    })
}

/// Writes the file whole: to a temporary name, then renamed over it.
#[cfg(unix)]
pub fn publish(path: &std::path::Path, value: &Value) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    private_dir(path.parent().unwrap_or(std::path::Path::new(".")))?;
    let tmp = path.with_extension("json.tmp");
    let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    file.write_all(serde_json::to_string_pretty(value).unwrap_or_default().as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// Another program can control a window on Linux only, so far.
#[cfg(not(unix))]
mod elsewhere {
    use super::*;

    pub fn sweep_stale(_dir: &std::path::Path) {}
    pub fn publish(_path: &std::path::Path, _value: &Value) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    pub fn serve(_path: &std::path::Path, _token: Zeroizing<String>, _handle: impl Fn(Request) -> Answer + Send + 'static) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}
#[cfg(not(unix))]
pub use elsewhere::*;

pub fn unpublish(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
}

/// A request to the control endpoint, answered by the window.
pub struct Request {
    pub method: String,
    pub path: String,
    pub body: Value,
}

/// An answer: HTTP status and JSON body.
pub type Answer = (u16, Value);

/// Listens on a unix socket (0600, in the private app-control folder) for
/// the controller's requests. Each request with the right bearer token is
/// passed to `handle`; the rest get 401. `handle` runs on the listener's
/// thread, one request at a time.
#[cfg(unix)]
pub fn serve(path: &std::path::Path, token: Zeroizing<String>, handle: impl Fn(Request) -> Answer + Send + 'static) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    private_dir(path.parent().unwrap_or(std::path::Path::new(".")))?;
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = answer(stream, &token, &handle);
        }
    });
    Ok(())
}

#[cfg(unix)]
fn answer(mut stream: UnixStream, token: &str, handle: &impl Fn(Request) -> Answer) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
    let (mut length, mut auth) = (0usize, String::new());
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            match name.trim().to_ascii_lowercase().as_str() {
                "content-length" => length = value.trim().parse().unwrap_or(0),
                "authorization" => auth = value.trim().to_string(),
                _ => {}
            }
        }
    }
    let (status, body) = if length > 64 * 1024 {
        (413, json!({ "error": "request too large" }))
    } else if !bearer_matches(&auth, token) {
        (401, json!({ "error": "wrong or missing bearer token" }))
    } else {
        let mut raw = vec![0u8; length];
        reader.read_exact(&mut raw)?;
        let body = if raw.is_empty() { Value::Null } else { serde_json::from_slice(&raw).unwrap_or(Value::Null) };
        handle(Request { method, path, body })
    };
    let text = body.to_string();
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        409 => "Conflict",
        410 => "Gone",
        413 => "Payload Too Large",
        503 => "Service Unavailable",
        _ => "Error",
    };
    write!(stream, "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}", text.len())?;
    stream.flush()
}

#[cfg(unix)]
fn bearer_matches(header: &str, token: &str) -> bool {
    use subtle::ConstantTimeEq;
    let Some(given) = header.strip_prefix("Bearer ") else { return false };
    given.len() == token.len() && bool::from(given.as_bytes().ct_eq(token.as_bytes()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn call(path: &std::path::Path, auth: &str, body: &str) -> (u16, Value) {
        let mut s = UnixStream::connect(path).unwrap();
        // In one write: a wrong token is answered, and the socket closed, without waiting for the body.
        let request = format!("POST /open HTTP/1.1\r\nhost: x\r\nauthorization: {auth}\r\ncontent-length: {}\r\n\r\n{body}", body.len());
        s.write_all(request.as_bytes()).unwrap();
        let mut text = String::new();
        s.read_to_string(&mut text).unwrap();
        let status = text.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(text.split("\r\n\r\n").nth(1).unwrap()).unwrap())
    }

    #[test]
    fn only_the_token_gets_in_and_the_request_reaches_the_handler() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("anoncode-socket-{}", std::process::id()));
        let path = dir.join("app-control").join("anoncode-1.sock");
        serve(&path, Zeroizing::new("t".repeat(32)), |r| (200, json!({ "path": r.path, "project": r.body["project"] }))).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(call(&path, "Bearer wrong", "{}").0, 401);
        assert_eq!(call(&path, "", "{}").0, 401);
        let (status, body) = call(&path, &format!("Bearer {}", "t".repeat(32)), r#"{"project":"notes"}"#);
        assert_eq!((status, body), (200, json!({ "path": "/open", "project": "notes" })));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_discovery_file_is_private_and_whole() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("anoncode-control-{}", std::process::id()));
        let path = dir.join("app-control").join("anoncode-1.json");
        let entry = Entry { id: "p1".into(), name: "notes".into(), url: "http://127.0.0.1:5".into(), directory: "/work".into() };
        publish(&path, &discovery("Sprig", "AnonCode — controlled by Sprig", Some(std::path::Path::new("/run/x.sock")), &[entry])).unwrap();
        let read: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(read["control"], "unix:/run/x.sock");
        assert_eq!(read["projects"][0]["directory"], "/work");
        assert!(!read.to_string().contains("password"));
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(!path.with_extension("json.tmp").exists());
        unpublish(&path);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn files_of_killed_windows_are_swept_and_live_ones_kept() {
        let dir = std::env::temp_dir().join(format!("anoncode-sweep-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let live = format!("anoncode-{}.json", std::process::id());
        // Pid 2^22+1 is above Linux's pid_max ceiling, so no process has it.
        for name in [live.as_str(), "anoncode-4194305.json", "anoncode-4194305.sock", "other-4194305.json"] {
            std::fs::write(dir.join(name), "{}").unwrap();
        }
        sweep_stale(&dir);
        assert!(dir.join(&live).exists());
        assert!(!dir.join("anoncode-4194305.json").exists());
        assert!(!dir.join("anoncode-4194305.sock").exists());
        assert!(dir.join("other-4194305.json").exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
