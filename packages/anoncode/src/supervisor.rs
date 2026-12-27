//! The project manager: owns the unlocked vaults and runs one agent
//! server per unlocked project.
//!
//! Unlocking a project derives its key, writes its files out under its
//! `run/` folder, and starts the agent server with every folder it uses
//! (data, config, state, cache, temp) pointed inside `run/`. Locking stops
//! the server, seals what changed and wipes `run/`. The key lives only in
//! this process.
//!
//! There is one login. The app's own vault (`.anoncode/vault.json`,
//! `.anoncode/app/`) is opened with the user's passphrase and holds, sealed,
//! the settings shared by every project (provider keys, the default model)
//! and each project's own secret. A project's vault is locked to a random
//! secret made when the project is created, so opening a project asks for
//! nothing. A project made before there was a login still has its own
//! passphrase: it is asked for once and then kept in the app's vault.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;

use crate::efs::Efs;
use crate::fsx::create_private_dir;
use crate::http;
use crate::projects::{ProjectPaths, Projects};
use crate::runspace::{self, SKIP_DIRS};
use crate::store::Store;
use crate::vault::{random_hex, Vault};
use crate::{Error, Result};

/// Folders in the agent's own data that are not kept: logs, locks, and
/// caches (compiled code, downloaded tools), which are made again.
const HOME_SKIP: &[&str] = &["log", "locks", "pty", "cache", ".cargo", "tmp", "node_modules", "target", ".next", "__pycache__", ".venv"];

pub struct Config {
    /// The AnonCode folder (the one holding `packages/`).
    pub root: PathBuf,
    /// Its `.anoncode` folder.
    pub base: PathBuf,
    /// The command that starts the agent server, for tests. Empty: bun.
    pub server_command: Vec<String>,
    /// In a window another program controls: its token, the password of
    /// every agent server instead of a random one (see `control`).
    pub control_token: Option<zeroize::Zeroizing<String>>,
}

struct Open {
    vault: Arc<Vault>,
    port: u16,
    password: String,
    child: Child,
    sandboxed: bool,
}

/// Where the agent finds the project, its own data and its code, inside
/// the sandbox.
const SANDBOX_WORK: &str = "/work";
const SANDBOX_HOME: &str = "/home/agent";
const SANDBOX_CODE: &str = "/opt/anoncode";
const SANDBOX_BIN: &str = "/opt/anoncode-bin";
const SANDBOX_TOOLS: &str = "/opt/tools";
/// Toolchains in the user's home the agent may run, read-only. Only these:
/// not `~/.cargo` as a whole, which holds registry credentials.
const TOOLCHAINS: &[&str] = &[".local/bin", ".local/lib", ".cargo/bin", ".rustup", ".bun/bin"];
/// System folders the sandbox sees, read-only.
const SYSTEM: &[&str] = &["/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/etc"];
/// Sealed records saying a project's plaintext copies were written out.
/// Only someone holding the key can make one, so a copy left behind by a
/// crash is sealed back in only if it was AnonCode's own.
const MARK_WORK: &str = "work-out";
const MARK_HOME: &str = "home-out";
/// The name the agent gives its folders under each XDG base directory.
const AGENT_FOLDER: &str = "anoncode";

/// Agents AnonCode adds to opencode's, for the harness (see packages/anoncode-plugins/HARNESS.md).
///
/// - `inspect`: a subagent that can only read (from ArtexV2's inspect subagent). It digests big files, logs or many
///   files and reports what matters, so the main chat does not fill up with them.
/// - `loop-verifier`: the reviewer loop's verifier. It re-runs each goal's check before "done" is accepted, so it may
///   run commands, but it has no file-editing tools.
pub fn agents() -> serde_json::Value {
    let rule = |action: &str, effect: &str| serde_json::json!({ "action": action, "resource": "*", "effect": effect });
    serde_json::json!({
        "inspect": {
            "mode": "subagent",
            "description": "Read-only. Give it big files, logs or a part of the codebase to go through and a question; it reports back what matters, so your own context stays small. It cannot change files or run commands.",
            "system": "You are a read-only inspector. Read what you are asked to and answer the question with what matters: names, paths, line numbers, the few lines that decide it. Quote exactly; don't guess. You cannot change anything or run commands. Keep the answer short.",
            "permissions": [rule("*", "deny"), rule("read", "allow"), rule("grep", "allow"), rule("glob", "allow"), rule("task_record", "allow")],
        },
        "loop-verifier": {
            "mode": "subagent",
            "hidden": true,
            "description": "Checks that a reviewer loop's goals are really met before the loop finishes.",
            "permissions": [rule("edit", "deny"), rule("write", "deny"), rule("patch", "deny"), rule("subagent", "deny"), rule("todowrite", "deny")],
        },
    })
}

/// Projects made before the agent's folders were named "anoncode" have them as
/// "opencode": move each to its new name once, so chats and settings carry over.
/// A folder that already has the new name is left as it is.
pub fn rename_agent_folders(home: &Path, cache: &Path) -> std::io::Result<()> {
    let pairs = [
        (home.join("data/opencode"), home.join("data").join(AGENT_FOLDER)),
        (home.join("config/opencode"), home.join("config").join(AGENT_FOLDER)),
        (home.join("state/opencode"), home.join("state").join(AGENT_FOLDER)),
        (home.join("cache/opencode"), home.join("cache").join(AGENT_FOLDER)),
        (home.join(".opencode"), home.join(format!(".{AGENT_FOLDER}"))),
        (cache.join("xdg/opencode"), cache.join("xdg").join(AGENT_FOLDER)),
    ];
    for (old, new) in pairs {
        if old.is_dir() && !new.exists() {
            fs::rename(&old, &new)?;
        }
    }
    Ok(())
}
const MARK_CACHE: &str = "cache-out";
/// Where the build caches are, inside the sandbox.
const SANDBOX_CACHE: &str = "/cache";
/// The user's own plugins (`.anoncode/plugins`), read-only.
const SANDBOX_PLUGINS: &str = "/opt/anoncode-plugins";

const BUN: &str = if cfg!(windows) { "bun.exe" } else { "bun" };

/// Settings shared by every project, sealed in the app's vault.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Model providers and their API keys.
    pub providers: Vec<Provider>,
    /// `(provider, model)` used where a project has not chosen one.
    pub model: Option<(String, String)>,
    /// Providers the agent knows, `(id, name)`, remembered from the last
    /// time an agent was running so they can be listed before one is.
    pub known: Vec<(String, String)>,
    /// Run the agent in the bubblewrap sandbox.
    pub sandbox: bool,
    /// The agent's web-page tool.
    pub web_fetch: Access,
    /// The agent's web search, through Exa's free search (no key needed; the query goes to Exa).
    pub web_search: Access,
    /// Shell commands and file changes: done at once, or asked first.
    pub approvals: Approvals,
    /// FOCUS context compression.
    pub focus: bool,
    /// When FOCUS starts, as a percentage of the model's context window.
    pub focus_share: u8,
    /// How FOCUS decides what to leave out.
    pub focus_draft: FocusDraft,
    /// How many plans the model drafts when FOCUS asks it (1 to 5).
    pub focus_rollouts: u8,
    /// Keep each project's build caches (cargo registry, npm, bun, pip,
    /// downloaded tools) on disk and sealed, instead of starting empty in RAM.
    pub tool_cache: bool,
    /// Lock AnonCode after this many minutes with no input (0: never).
    pub auto_lock_minutes: u32,
    /// The person's own Downloads folder is the agent's ~/Downloads, so
    /// what it downloads lands where the person looks for it.
    pub share_downloads: bool,
    /// After each turn, suggest the next message (grey in the message box; Tab uses it).
    pub suggest_next: bool,
    /// Underline misspelled words in the message box; right-click one for fixes.
    pub spellcheck: bool,
    /// Ask for attention (the taskbar) when a chat ends or asks something while another window is in front.
    pub call_me: bool,
    /// Show what is left at the provider and what the chat has cost, above the chat.
    pub show_credits: bool,
    /// Dollars (in cents) a chat may cost before it waits and asks to go on. 0: no limit.
    pub spend_limit_cents: u32,
    /// Words added to the spellcheck dictionary.
    pub own_words: Vec<String>,
    /// How much old tool output a chat keeps in what the model is sent.
    pub context_mode: ContextMode,
    /// Lessons kept from finished loops: not kept, kept but not sent, or sent.
    pub lessons: LessonMode,
    /// Plugins turned off in the Plugins window (AnonCode's own and the user's, by name).
    pub disabled_plugins: Vec<String>,
    /// The user's instructions for every chat. None: AnonCode's default ones.
    pub instructions: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            providers: Vec::new(),
            model: None,
            known: Vec::new(),
            sandbox: true,
            web_fetch: Access::Off,
            web_search: Access::Off,
            // The sandbox is a Linux one, whatever the setting says. Without it the agent asks first.
            approvals: if cfg!(unix) { Approvals::Auto } else { Approvals::Ask },
            focus: true,
            focus_share: 60,
            focus_draft: FocusDraft::Model,
            focus_rollouts: 3,
            tool_cache: true,
            auto_lock_minutes: 0,
            share_downloads: true,
            suggest_next: true,
            spellcheck: true,
            call_me: true,
            show_credits: true,
            spend_limit_cents: 100,
            own_words: Vec::new(),
            context_mode: ContextMode::Auto,
            lessons: LessonMode::Shadow,
            disabled_plugins: Vec::new(),
            instructions: None,
        }
    }
}

impl Settings {
    /// What an agent is started with: changing these takes effect when a
    /// project is opened (or reopened).
    pub fn agent_part(&self) -> AgentPart {
        (self.sandbox, self.web_fetch, self.web_search, self.approvals, self.focus, self.focus_share, self.focus_draft, self.focus_rollouts, self.tool_cache, self.context_mode, self.lessons, self.extras())
    }

    /// The instructions every chat gets.
    pub fn instructions_text(&self) -> &str {
        self.instructions.as_deref().unwrap_or(crate::plugins::DEFAULT_INSTRUCTIONS)
    }

    /// The plugins turned off and the instructions, as one number, so a change shows that projects need reopening.
    fn extras(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.disabled_plugins.hash(&mut hasher);
        self.instructions.hash(&mut hasher);
        self.share_downloads.hash(&mut hasher);
        self.spend_limit_cents.hash(&mut hasher);
        hasher.finish()
    }
}

pub type AgentPart = (bool, Access, Access, Approvals, bool, u8, FocusDraft, u8, bool, ContextMode, LessonMode, u64);

/// How much old tool output a chat keeps (the harness plugin's micro-compaction).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContextMode {
    /// Local for providers on this machine or a small context window, cloud otherwise.
    Auto,
    /// Fewer old outputs, long ones clipped: for small local models.
    Local,
    /// More old outputs kept whole.
    Cloud,
}

/// Lessons kept from finished loops (the harness plugin).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LessonMode {
    Off,
    /// Kept and shown by /lessons, never sent to the model.
    Shadow,
    /// Matching lessons are sent with each request, as reference.
    Use,
}

/// FOCUS's draft model, as in the first AnonCode's `focusDraft` option.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FocusDraft {
    /// The paper's method: the chat's model drafts plans that cite the
    /// parts they need, then reviews what would be left out. Costs a few
    /// extra model calls each time FOCUS compresses.
    Model,
    /// An offline guess from word overlap, recency and errors. No calls.
    Quick,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Off,
    Ask,
    Allow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Approvals {
    /// The agent runs commands and changes files without asking.
    Auto,
    /// Each command and file change waits for a yes.
    Ask,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Provider {
    pub id: String,
    pub key: String,
}

/// What the interface shows for one project.
#[derive(Clone, Debug)]
pub struct ProjectView {
    pub id: String,
    pub name: String,
    pub open: bool,
    /// Its secret is in the app's vault, so it opens without asking.
    pub known: bool,
    /// How to reach this project's agent server, while it is unlocked.
    pub server: Option<Server>,
}

/// An unlocked project's agent server, on the loopback interface.
#[derive(Clone, Debug)]
pub struct Server {
    pub port: u16,
    /// `Basic ...` for the `Authorization` header.
    pub auth: String,
    /// The project's plaintext folder, which the agent works in.
    pub work: PathBuf,
    /// The same folder as the agent sees it (`/work` in the sandbox).
    pub agent_work: String,
    /// The agent's unsealed data, sealed with the project on lock.
    pub home: PathBuf,
}

/// What a save to the vault did.
#[derive(Clone, Debug, Default)]
pub struct Sealed {
    pub changed: usize,
    pub deleted: usize,
    pub skipped: Vec<String>,
}

pub struct Manager {
    cfg: Config,
    projects: Projects,
    open: BTreeMap<String, Open>,
    /// The app's vault, while logged in.
    app: Option<Store>,
    /// Chats force-stopped in each project, closed by its next server at boot.
    force_stopped: BTreeMap<String, Vec<String>>,
}

fn other(msg: impl Into<String>) -> Error {
    Error::Other(msg.into())
}

impl Manager {
    /// The AnonCode folder and its `.anoncode` folder.
    pub fn folders(&self) -> (PathBuf, PathBuf) {
        (self.cfg.root.clone(), self.cfg.base.clone())
    }

    pub fn new(cfg: Config) -> Result<Manager> {
        create_private_dir(&cfg.base)?;
        Ok(Manager { projects: Projects::new(&cfg.base), cfg, open: BTreeMap::new(), app: None, force_stopped: BTreeMap::new() })
    }

    fn logged_in_with(&mut self, vault: Vault) -> Result<()> {
        let app = Store::new(Arc::new(vault), self.cfg.base.join("app"))?;
        self.projects.seal_index(app.clone())?;
        self.app = Some(app);
        Ok(())
    }

    fn app_header(&self) -> PathBuf {
        self.cfg.base.join("vault.json")
    }

    /// A passphrase has been set for the app.
    pub fn has_login(&self) -> bool {
        self.app_header().is_file()
    }

    pub fn logged_in(&self) -> bool {
        self.app.is_some()
    }

    /// Sets the app's passphrase, the first time.
    pub fn setup(&mut self, passphrase: &str) -> Result<()> {
        if self.has_login() {
            return Err(other("a passphrase is already set"));
        }
        let vault = Vault::create(passphrase)?;
        crate::fsx::write_private_atomic(&self.app_header(), &serde_json::to_vec(&vault.header)?, true)?;
        self.logged_in_with(vault)
    }

    pub fn login(&mut self, passphrase: &str) -> Result<()> {
        let header = serde_json::from_slice(&fs::read(self.app_header())?)?;
        let vault = Vault::unlock(passphrase, &header)?;
        self.logged_in_with(vault)
    }

    /// Locks every project and forgets the app's key.
    pub fn logout(&mut self) {
        self.lock_all();
        self.projects.forget_index();
        self.app = None;
    }

    fn app(&self) -> Result<&Store> {
        self.app.as_ref().ok_or_else(|| other("not logged in"))
    }

    pub fn settings(&self) -> Result<Settings> {
        Ok(self.app()?.get_json("settings", "settings")?.unwrap_or_default())
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<()> {
        self.app()?.put_json("settings", "settings", settings)
    }

    pub fn is_open(&self, id: &str) -> bool {
        self.open.contains_key(id)
    }

    pub fn any_open(&self) -> bool {
        !self.open.is_empty()
    }

    /// Creates a project, locked to a random secret kept in the app's
    /// vault, and opens it.
    pub fn create(&mut self, name: &str) -> Result<String> {
        let secret = random_hex(32)?;
        let (meta, vault) = self.projects.create_with_secret(name, &secret)?;
        self.app()?.put_with("keys", &meta.id, secret.as_bytes(), true)?;
        self.start(&meta.id, Arc::new(vault))?;
        Ok(meta.id)
    }

    /// Opens a project whose secret is in the app's vault.
    pub fn open(&mut self, id: &str) -> Result<()> {
        if self.open.contains_key(id) {
            return Ok(());
        }
        let secret = self.app()?.get("keys", id)?.ok_or_else(|| other("this project needs its own passphrase once"))?;
        let secret = std::str::from_utf8(&secret).map_err(|_| Error::Damaged)?.to_string();
        let vault = Arc::new(self.projects.unlock(id, &secret)?);
        self.start(id, vault)
    }

    /// Stops a project's agent and starts it again, so new settings apply.
    /// Its files and chats are sealed in between, as on a lock.
    pub fn reopen(&mut self, id: &str) -> Result<()> {
        if !self.open.contains_key(id) {
            return Ok(());
        }
        self.lock(id)?;
        self.open(id)
    }

    /// Stops a chat that Stop could not: the project's agent server is
    /// killed and started again, and the new one closes that chat's turn as
    /// stopped instead of resuming it. Files and chats are sealed in between,
    /// as on a lock.
    pub fn force_stop(&mut self, id: &str, session: &str) -> Result<()> {
        if !self.open.contains_key(id) {
            return Ok(());
        }
        if session.is_empty() || !session.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return Err(other("not a chat id"));
        }
        self.force_stopped.entry(id.to_string()).or_default().push(session.to_string());
        self.reopen(id)
    }

    /// The projects open now.
    pub fn open_ids(&self) -> Vec<String> {
        self.open.keys().cloned().collect()
    }

    pub fn rename(&mut self, id: &str, name: &str) -> Result<()> {
        self.projects.rename(id, name).map(|_| ())
    }

    fn store(&self, vault: &Arc<Vault>, paths: &ProjectPaths) -> Result<Store> {
        Store::new(vault.clone(), &paths.dir)
    }

    /// Opens a project made before there was a login, with its own
    /// passphrase, and keeps that passphrase in the app's vault.
    pub fn unlock(&mut self, id: &str, passphrase: &str) -> Result<()> {
        if self.open.contains_key(id) {
            return Ok(());
        }
        let vault = Arc::new(self.projects.unlock(id, passphrase)?);
        // Kept, sealed, so it is not asked for again.
        self.app()?.put_with("keys", id, passphrase.as_bytes(), true)?;
        self.start(id, vault)
    }

    fn start(&mut self, id: &str, vault: Arc<Vault>) -> Result<()> {
        let paths = self.projects.paths(id)?;
        let store = self.store(&vault, &paths)?;
        kill_stale(&paths.run);
        let mut project = Efs::open(store.clone(), "project")?;
        let mut state = Efs::open(store.clone(), "state")?;
        // A plaintext copy left by a crash or a kill is newer than what is
        // sealed, so it is sealed before anything else, but only if it is
        // AnonCode's own: a sealed marker says it was written out, and the
        // folder must still be closed to everyone else. Otherwise it is
        // thrown away and written out afresh.
        if store.has("meta", MARK_WORK) && crate::fsx::is_private_dir(&paths.run) && paths.work.is_dir() {
            runspace::sync_back(&mut project, &paths.work)?;
        } else {
            runspace::wipe(&paths.run)?;
            create_private_dir(&paths.run)?;
            runspace::materialize(&project, &paths.work)?;
            store.put_with("meta", MARK_WORK, b"1", true)?;
        }
        if store.has("meta", MARK_HOME) && crate::fsx::is_private_dir(&paths.scratch) && paths.home.is_dir() {
            runspace::sync_back_skipping(&mut state, &paths.home, HOME_SKIP)?;
        } else {
            if paths.scratch != paths.run {
                runspace::wipe(&paths.scratch)?;
            }
            create_private_dir(&paths.scratch)?;
            runspace::materialize(&state, &paths.home)?;
            store.put_with("meta", MARK_HOME, b"1", true)?;
        }
        if self.settings().unwrap_or_default().tool_cache {
            let mut cache = Efs::open(store.clone(), "cache")?;
            if store.has("meta", MARK_CACHE) && paths.cache.is_dir() {
                runspace::sync_back_skipping(&mut cache, &paths.cache, &[])?;
            } else {
                runspace::wipe(&paths.cache)?;
                runspace::materialize(&cache, &paths.cache)?;
                store.put_with("meta", MARK_CACHE, b"1", true)?;
            }
            create_private_dir(&paths.cache)?;
        }
        create_private_dir(&paths.work)?;
        create_private_dir(&paths.home)?;
        rename_agent_folders(&paths.home, &paths.cache)?;
        let stopped = self.force_stopped.remove(id).unwrap_or_default();
        let (child, port, password, sandboxed) = self.spawn_server(&paths, &stopped)?;
        self.open.insert(id.to_string(), Open { vault, port, password, child, sandboxed });
        Ok(())
    }

    /// Starts the agent server for an unlocked project, in a sandbox.
    ///
    /// The sandbox (bubblewrap) sees the system folders and a few
    /// toolchains read-only, AnonCode's code read-only, the project at
    /// `/work` and the agent's own data at `/home/agent`, and nothing else
    /// of the disk: not the user's home, not the AnonCode folder's own
    /// instruction files above the project, not other projects. /tmp and
    /// /run are private. It starts with an empty environment, so no API
    /// key or setting from the user's shell reaches the agent. It keeps the
    /// network, which the model provider needs; so do the agent's tools.
    ///
    /// Without bubblewrap it refuses to start, unless `ANONCODE_NO_SANDBOX`
    /// is set: then the agent runs as the user, still with an empty
    /// environment.
    fn spawn_server(&self, paths: &ProjectPaths, force_stopped: &[String]) -> Result<(Child, u16, String, bool)> {
        let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
        let password = match &self.cfg.control_token {
            Some(token) => token.to_string(),
            None => random_hex(24)?,
        };
        let log = fs::File::options().create(true).append(true).open(paths.scratch.join("server.log"))?;
        let home_dir = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        let exe = std::env::current_exe().unwrap_or_default();
        let bwrap = ["/usr/bin/bwrap", "/bin/bwrap", "/usr/local/bin/bwrap"].into_iter().map(PathBuf::from).find(|p| p.is_file());
        let settings = self.settings().unwrap_or_default();
        let sandboxed = cfg!(unix) && self.cfg.server_command.is_empty() && settings.sandbox && std::env::var_os("ANONCODE_NO_SANDBOX").is_none();
        if sandboxed && bwrap.is_none() {
            return Err(other("the agent runs in a sandbox, and bubblewrap (bwrap) isn't installed. Install it (Debian: apt install bubblewrap), or turn the sandbox off in Settings."));
        }

        // The paths the agent is given, inside the sandbox or not.
        let (code, work, home, bin) = if sandboxed {
            (PathBuf::from(SANDBOX_CODE), PathBuf::from(SANDBOX_WORK), PathBuf::from(SANDBOX_HOME), PathBuf::from(SANDBOX_BIN))
        } else {
            (self.cfg.root.clone(), paths.work.clone(), paths.home.clone(), exe.clone())
        };
        // The person's Downloads folder, and where the agent finds it.
        let downloads = if settings.share_downloads { user_downloads(&home_dir) } else { None };
        let agent_downloads = downloads.as_ref().map(|d| if sandboxed { home.join("Downloads") } else { d.clone() });
        let tools: Vec<&str> = TOOLCHAINS.iter().copied().filter(|t| home_dir.join(t).exists()).collect();
        let mut path: Vec<String> = Vec::new();
        // A release has its own Bun in bin/, first so it's the one used.
        if self.cfg.root.join("bin").join(BUN).is_file() {
            path.push(code.join("bin").to_string_lossy().into_owned());
        }
        for t in [".local/bin", ".cargo/bin", ".bun/bin"] {
            if tools.contains(&t) {
                path.push(if sandboxed { format!("{SANDBOX_TOOLS}/{t}") } else { home_dir.join(t).to_string_lossy().into_owned() });
            }
        }
        if cfg!(unix) {
            path.extend(["/usr/local/bin", "/usr/bin", "/bin"].map(String::from));
        }
        // Without the sandbox, every other folder on the person's own PATH too, after these.
        if !sandboxed {
            for dir in std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default() {
                let dir = dir.to_string_lossy().into_owned();
                if !dir.is_empty() && !path.contains(&dir) {
                    path.push(dir);
                }
            }
        }
        // AnonCode's own plugins, then the user's, less the ones turned off in the Plugins window.
        let plugins: Vec<String> = crate::plugins::list(&self.cfg.root, &self.cfg.base)
            .into_iter()
            .filter(|p| !settings.disabled_plugins.contains(&p.name))
            .map(|p| {
                if p.builtin {
                    code.join("packages/anoncode-plugins").join(&p.name)
                } else if sandboxed {
                    PathBuf::from(SANDBOX_PLUGINS).join(&p.name)
                } else {
                    p.dir
                }
                .to_string_lossy()
                .into_owned()
            })
            .collect();
        // The instructions for every chat, read by the prompts plugin.
        // With the web tools off, the agent is told so: otherwise it can't
        // tell a tool that is turned off from one it forgot to use.
        let mut instructions = settings.instructions_text().to_string();
        let off: Vec<&str> = [(settings.web_search, "web search"), (settings.web_fetch, "fetching web pages")].into_iter().filter(|(a, _)| *a == Access::Off).map(|(_, n)| n).collect();
        if !off.is_empty() {
            instructions.push_str(&format!("\n\nTurned off in AnonCode's Settings: {}. When a task needs one of these, say it is off and that the person can turn it on under Settings; don't count it as something you forgot.\n", off.join(" and ")));
        }
        fs::write(paths.home.join("instructions.md"), instructions)?;
        // Nothing goes to opencode's servers: its hosted models, web search
        // and sharing are off, and models come only from providers the user
        // gives a key. The agent may not fetch web pages either.
        let deny = |action: &str, resource: &str| serde_json::json!({ "action": action, "resource": resource, "effect": "deny" });
        let mut policies = vec![deny("provider.use", "opencode"), deny("integration.use", "opencode"), deny("integration.connect", "opencode")];
        // Web search, when allowed, goes only to Exa's free search, which needs no key; every other provider stays off.
        // Off removes the search tool entirely.
        for provider in ["parallel", "tinyfish", "tavily", "firecrawl", "opencode"] {
            policies.push(deny("websearch.use", provider));
        }
        if settings.web_search == Access::Off {
            policies.push(deny("websearch.use", "exa"));
            policies.push(deny("tool.use", "websearch:*"));
        }
        // Rules for the agent's tools, the last match winning. Off is a
        // policy, which nothing can override; ask and allow are rules.
        let rule = |action: &str, effect: &str| serde_json::json!({ "action": action, "resource": "*", "effect": effect });
        let mut permissions = Vec::new();
        match settings.web_fetch {
            Access::Off => policies.push(deny("tool.use", "webfetch:*")),
            Access::Ask => permissions.push(rule("webfetch", "ask")),
            Access::Allow => permissions.push(rule("webfetch", "allow")),
        }
        match settings.web_search {
            Access::Off => {}
            Access::Ask => permissions.push(rule("websearch", "ask")),
            Access::Allow => permissions.push(rule("websearch", "allow")),
        }
        if settings.approvals == Approvals::Ask {
            for tool in ["shell", "edit", "write", "patch"] {
                permissions.push(rule(tool, "ask"));
            }
        }
        let mut config = serde_json::json!({
            "plugins": plugins,
            "share": "disabled",
            "policies": policies,
            "permissions": permissions,
            // Exa is chosen up front, so the agent never stops to ask which search provider to use.
            "websearch": if settings.web_search == Access::Off { serde_json::json!(false) } else { serde_json::json!({ "provider": "exa" }) },
            "agents": agents(),
        });
        // For testing the reviewer loop: caps the agent's steps per turn, so
        // a bigger task can't be finished in one.
        if let Some(steps) = std::env::var("ANONCODE_AGENT_STEPS").ok().and_then(|v| v.parse::<u32>().ok()) {
            config["agents"]["build"] = serde_json::json!({ "steps": steps });
        }
        #[cfg(windows)]
        if let Some(bash) = crate::windows::git_bash() {
            config["shell"] = serde_json::json!(bash);
        }
        let mut env: Vec<(String, String)> = vec![
            ("PATH".into(), path.join(if cfg!(windows) { ";" } else { ":" })),
            // Without the sandbox the agent works as the person, in their own home:
            // their git settings, GitHub login and SSH keys are where git, gh and
            // ssh look. Its own data stays in the project (the XDG folders below).
            ("HOME".into(), if sandboxed { home.to_string_lossy().into_owned() } else { home_dir.to_string_lossy().into_owned() }),
            ("ANONCODE_INSTRUCTIONS".into(), home.join("instructions.md").to_string_lossy().into_owned()),
            ("LANG".into(), std::env::var("LANG").unwrap_or_else(|_| "C.UTF-8".into())),
            ("TERM".into(), "xterm-256color".into()),
            // The agent's own folders (data, config, state, cache, tmp, plans) are named
            // "anoncode", not "opencode".
            ("OPENCODE_APP_NAME".into(), AGENT_FOLDER.into()),
            ("XDG_DATA_HOME".into(), home.join("data").to_string_lossy().into_owned()),
            ("XDG_CONFIG_HOME".into(), home.join("config").to_string_lossy().into_owned()),
            ("XDG_STATE_HOME".into(), home.join("state").to_string_lossy().into_owned()),
            ("TMPDIR".into(), if sandboxed { "/tmp".into() } else { paths.scratch.join("tmp").to_string_lossy().into_owned() }),
            ("OPENCODE_PASSWORD".into(), password.clone()),
            ("OPENCODE_DISABLE_CHANNEL_DB".into(), "1".into()),
            // The model list comes from the copy shipped with the agent.
            ("OPENCODE_DISABLE_MODELS_FETCH".into(), "1".into()),
            ("OPENCODE_DISABLE_AUTOUPDATE".into(), "1".into()),
            ("OPENCODE_CONFIG_CONTENT".into(), config.to_string()),
            ("ANONCODE_WORK".into(), work.to_string_lossy().into_owned()),
            ("ANONCODE_BIN".into(), bin.to_string_lossy().into_owned()),
        ];
        if !sandboxed {
            env.extend(own_environment(&home_dir));
            #[cfg(windows)]
            {
                env.extend(crate::windows::system_environment());
                let tmp = paths.scratch.join("tmp").to_string_lossy().into_owned();
                env.extend([("TEMP".to_string(), tmp.clone()), ("TMP".to_string(), tmp)]);
            }
        }
        env.extend(git_never_waits());
        // For testing how stuck commands are handled: shorter limits.
        for name in ["ANONCODE_SHELL_MOVE_MS", "ANONCODE_SHELL_SILENT_MS", "ANONCODE_SHELL_QUIET_MS"] {
            if let Ok(value) = std::env::var(name) {
                env.push((name.into(), value));
            }
        }
        if let Some(d) = &agent_downloads {
            env.push(("XDG_DOWNLOAD_DIR".into(), d.to_string_lossy().into_owned()));
            env.push(("ANONCODE_DOWNLOADS".into(), d.to_string_lossy().into_owned()));
        }
        // Build caches: on disk and sealed with the project when kept,
        // otherwise in RAM with the agent's data and gone when it locks.
        let cache_dir = match (settings.tool_cache, sandboxed) {
            (true, true) => PathBuf::from(SANDBOX_CACHE),
            (true, false) => paths.cache.clone(),
            (false, _) => home.clone(),
        };
        let sub = |name: &str| cache_dir.join(name).to_string_lossy().into_owned();
        let (xdg, cargo) = if settings.tool_cache { ("xdg", "cargo") } else { ("cache", ".cargo") };
        env.push(("XDG_CACHE_HOME".into(), sub(xdg)));
        env.push(("CARGO_HOME".into(), sub(cargo)));
        if settings.tool_cache {
            env.push(("npm_config_cache".into(), sub("npm")));
            env.push(("BUN_INSTALL_CACHE_DIR".into(), sub("bun")));
            env.push(("GOMODCACHE".into(), sub("go/mod")));
            env.push(("GOCACHE".into(), sub("go/build")));
            env.push(("PIP_CACHE_DIR".into(), sub("pip")));
        }
        if tools.contains(&".rustup") {
            env.push(("RUSTUP_HOME".into(), if sandboxed { format!("{SANDBOX_TOOLS}/.rustup") } else { home_dir.join(".rustup").to_string_lossy().into_owned() }));
        }
        env.push(("ANONCODE_FOCUS".into(), if settings.focus { "on".into() } else { "off".into() }));
        env.push(("ANONCODE_SPEND_LIMIT".into(), format!("{:.2}", settings.spend_limit_cents as f64 / 100.0)));
        env.push(("ANONCODE_CONTEXT_MODE".into(), match settings.context_mode { ContextMode::Auto => "auto", ContextMode::Local => "local", ContextMode::Cloud => "cloud" }.into()));
        env.push(("ANONCODE_LESSONS".into(), match settings.lessons { LessonMode::Off => "off", LessonMode::Shadow => "shadow", LessonMode::Use => "use" }.into()));
        env.push(("ANONCODE_FOCUS_SHARE".into(), settings.focus_share.clamp(20, 95).to_string()));
        env.push(("ANONCODE_FOCUS_DRAFT".into(), if settings.focus_draft == FocusDraft::Model { "model".into() } else { "quick".into() }));
        env.push(("ANONCODE_FOCUS_ROLLOUTS".into(), settings.focus_rollouts.clamp(1, 5).to_string()));
        // A turn cut off by a restart is resumed once at most: one that
        // hangs again is closed instead of coming back on every reopen.
        env.push(("ANONCODE_MAX_RESUMES".into(), "1".into()));
        // This server is the only one on the project's database (any earlier
        // one is stopped first), so it may sweep turns a restart cut off.
        env.push(("ANONCODE_SOLE_SERVER".into(), "1".into()));
        if !force_stopped.is_empty() {
            env.push(("ANONCODE_FORCE_STOPPED".into(), force_stopped.join(",")));
        }
        if let Ok(budget) = std::env::var("ANONCODE_FOCUS_BUDGET") {
            env.push(("ANONCODE_FOCUS_BUDGET".into(), budget));
        }
        if !sandboxed {
            create_private_dir(&paths.scratch.join("tmp"))?;
        }

        let mut argv = self.cfg.server_command.clone();
        #[cfg(windows)]
        if argv.is_empty() {
            crate::windows::install_dependencies(&self.cfg.root)?;
        }
        if argv.is_empty() {
            argv = ["bun", "run", "--cwd"].map(String::from).to_vec();
            argv.push(code.join("packages/cli").to_string_lossy().into_owned());
            argv.extend(["src/index.ts", "serve"].map(String::from));
        }
        argv.extend(["--port".to_string(), port.to_string(), "--hostname".into(), "127.0.0.1".into()]);

        #[cfg_attr(not(unix), allow(unused))]
        let mut args_fd: Option<i32> = None;
        let mut cmd = if sandboxed {
            let mut c = Command::new(bwrap.unwrap());
            let mut a: Vec<String> = Vec::new();
            let mut add = |items: &[&str]| a.extend(items.iter().map(|s| s.to_string()));
            for d in SYSTEM {
                if Path::new(d).exists() {
                    add(&["--ro-bind", d, d]);
                }
            }
            add(&["--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--tmpfs", "/run"]);
            // DNS settings that point into /run (systemd-resolved).
            if let Ok(real) = fs::canonicalize("/etc/resolv.conf") {
                if real.starts_with("/run") {
                    let r = real.to_string_lossy().into_owned();
                    add(&["--ro-bind", &r, &r]);
                }
            }
            // A neutral user and machine name: the real ones are not the
            // agent's business, and it would pass them on to the model.
            #[cfg(unix)]
            let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
            #[cfg(not(unix))]
            let (uid, gid) = (0, 0);
            let ids = paths.scratch.join("ids");
            create_private_dir(&ids)?;
            fs::write(ids.join("passwd"), format!("root:x:0:0:root:/root:/bin/sh\nagent:x:{uid}:{gid}:agent:{SANDBOX_HOME}:/bin/sh\nnobody:x:65534:65534:nobody:/:/usr/sbin/nologin\n"))?;
            fs::write(ids.join("group"), format!("root:x:0:\nagent:x:{gid}:\nnogroup:x:65534:\n"))?;
            fs::write(ids.join("hostname"), "anoncode\n")?;
            fs::write(ids.join("hosts"), "127.0.0.1 localhost anoncode\n::1 localhost\n")?;
            for f in ["passwd", "group", "hostname", "hosts"] {
                let src = ids.join(f).to_string_lossy().into_owned();
                add(&["--ro-bind", &src, &format!("/etc/{f}")]);
            }
            add(&["--hostname", "anoncode"]);
            let root = self.cfg.root.to_string_lossy().into_owned();
            add(&["--ro-bind", &root, SANDBOX_CODE]);
            // A project's own .anoncode can't be inside the code it reads.
            let base_in_code = self.cfg.base.strip_prefix(&self.cfg.root).ok().map(|rel| format!("{SANDBOX_CODE}/{}", rel.display()));
            if let Some(hidden) = &base_in_code {
                add(&["--tmpfs", hidden]);
            }
            let exe_s = exe.to_string_lossy().into_owned();
            add(&["--ro-bind", &exe_s, SANDBOX_BIN]);
            let user_plugins = crate::plugins::user_dir(&self.cfg.base);
            if user_plugins.is_dir() {
                let up = user_plugins.to_string_lossy().into_owned();
                add(&["--ro-bind", &up, SANDBOX_PLUGINS]);
            }
            for t in &tools {
                let host = home_dir.join(t).to_string_lossy().into_owned();
                add(&["--ro-bind", &host, &format!("{SANDBOX_TOOLS}/{t}")]);
            }
            let (h, w) = (paths.home.to_string_lossy().into_owned(), paths.work.to_string_lossy().into_owned());
            // bun finds its preload modules from the folder it starts in, so
            // the server starts in its own package; the agent works in /work.
            if settings.tool_cache {
                let c = paths.cache.to_string_lossy().into_owned();
                add(&["--bind", &c, SANDBOX_CACHE]);
            }
            add(&["--bind", &h, SANDBOX_HOME, "--bind", &w, SANDBOX_WORK, "--chdir", &format!("{SANDBOX_CODE}/packages/cli")]);
            if let Some(d) = &downloads {
                // Files saved to the sandbox's own Downloads before it was
                // shared would be hidden under the mount: they move aside.
                set_aside_downloads(&paths.home)?;
                let d = d.to_string_lossy().into_owned();
                add(&["--bind", &d, &format!("{SANDBOX_HOME}/Downloads")]);
            }
            // --die-with-parent fires when the thread that started bwrap ends,
            // so servers are started from one thread that lives as long as the
            // app (see `spawn_lasting`): a killed or crashed app takes its
            // sandboxes with it.
            add(&["--unshare-all", "--share-net", "--clearenv", "--die-with-parent"]);
            // The environment (the server's password among it) goes through a
            // pipe, never on bwrap's command line, which any process can read
            // in /proc/<pid>/cmdline.
            let mut setenv: Vec<u8> = Vec::new();
            for (k, v) in &env {
                for item in ["--setenv", k.as_str(), v.as_str()] {
                    setenv.extend_from_slice(item.as_bytes());
                    setenv.push(0);
                }
            }
            let fd = args_pipe(zeroize::Zeroizing::new(setenv))?;
            add(&["--args", &fd.to_string()]);
            #[cfg_attr(not(unix), allow(unused))]
            {
                args_fd = Some(fd);
            }
            a.push("--".into());
            c.args(&a).args(&argv);
            c.env_clear();
            c
        } else {
            let mut c = Command::new(&argv[0]);
            c.args(&argv[1..]).env_clear().envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
            if self.cfg.server_command.is_empty() {
                // bun is looked up on the agent's PATH.
                if let Some(bun) = path.iter().map(|d| Path::new(d).join(BUN)).find(|p| p.is_file()) {
                    c = Command::new(bun);
                    c.args(&argv[1..]).env_clear().envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
                }
            }
            c
        };
        if !sandboxed {
            cmd.current_dir(self.cfg.root.join("packages/cli"));
        }
        cmd.stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // Its own process group, so the whole tree can be stopped.
            cmd.process_group(0);
            let keep = args_fd;
            // SAFETY: only async-signal-safe calls between fork and exec.
            unsafe {
                cmd.pre_exec(move || {
                    // bwrap reads its --args from this end of the pipe.
                    if let Some(fd) = keep {
                        if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                            return Err(std::io::Error::last_os_error());
                        }
                    }
                    // Unsandboxed, the server is told to stop when the app
                    // dies (bwrap does the same with --die-with-parent).
                    if keep.is_none() && libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        #[cfg(windows)]
        crate::windows::hide_console(&mut cmd);
        let spawned = spawn_lasting(cmd);
        #[cfg(unix)]
        if let Some(fd) = args_fd {
            unsafe { libc::close(fd) };
        }
        let mut child = spawned.map_err(|e| other(format!("could not start the agent server: {e}")))?;
        #[cfg(windows)]
        if let Err(e) = crate::windows::tie_to_app(&child) {
            let _ = child.kill();
            return Err(other(format!("could not start the agent server safely: {e}")));
        }
        fs::write(paths.run.join("server.pid"), child.id().to_string())?;

        let basic = B64.encode(format!("opencode:{password}"));
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            if matches!(http::get_status(port, "/api/info", &basic), Ok(200)) {
                return Ok((child, port, password, sandboxed));
            }
            if let Ok(Some(status)) = child.try_wait() {
                return Err(other(format!("the agent server stopped ({status}):\n{}", tail(&paths.scratch.join("server.log")))));
            }
            if Instant::now() > deadline {
                stop(&mut child);
                return Err(other(format!("the agent server did not start in time:\n{}", tail(&paths.scratch.join("server.log")))));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Seals what changed in the plaintext copy. The project stays open.
    pub fn seal(&self, id: &str) -> Result<Sealed> {
        let open = self.open.get(id).ok_or_else(|| other("the project is locked"))?;
        let paths = self.projects.paths(id)?;
        let store = self.store(&open.vault, &paths)?;
        let mut project = Efs::open(store.clone(), "project")?;
        let mut state = Efs::open(store.clone(), "state")?;
        let p = runspace::sync_back(&mut project, &paths.work)?;
        let s = runspace::sync_back_skipping(&mut state, &paths.home, HOME_SKIP)?;
        if store.has("meta", MARK_CACHE) && paths.cache.is_dir() {
            let mut cache = Efs::open(store, "cache")?;
            runspace::sync_back_skipping(&mut cache, &paths.cache, &[])?;
        }
        let mut skipped = p.skipped;
        skipped.extend(s.skipped.into_iter().map(|x| format!("(agent data) {x}")));
        Ok(Sealed { changed: p.changed.len(), deleted: p.deleted.len(), skipped })
    }

    pub fn lock(&mut self, id: &str) -> Result<()> {
        let Some(open) = self.open.get_mut(id) else { return Ok(()) };
        // Stopped first, so the database on disk is whole when it is sealed.
        stop(&mut open.child);
        self.seal(id)?;
        let paths = self.projects.paths(id)?;
        runspace::wipe(&paths.scratch)?;
        runspace::wipe(&paths.run)?;
        if let Some(open) = self.open.remove(id) {
            let store = self.store(&open.vault, &paths)?;
            store.remove("meta", MARK_WORK)?;
            store.remove("meta", MARK_HOME)?;
            store.remove("meta", MARK_CACHE)?;
        }
        Ok(())
    }

    pub fn lock_all(&mut self) {
        for id in self.open.keys().cloned().collect::<Vec<_>>() {
            if let Err(e) = self.lock(&id) {
                eprintln!("anoncode: could not lock {id}: {e}. Its plaintext is still in its run/ folder and will be sealed at the next unlock.");
            }
        }
    }

    pub fn delete(&mut self, id: &str) -> Result<()> {
        if let Some(mut open) = self.open.remove(id) {
            stop(&mut open.child);
        }
        runspace::wipe(&self.projects.paths(id)?.scratch)?;
        if let Some(app) = &self.app {
            app.remove("keys", id)?;
        }
        self.projects.delete(id)
    }

    /// Decrypts the project's files to `dir`. Returns how many were written.
    pub fn export(&self, id: &str, dir: &str) -> Result<usize> {
        self.seal(id)?;
        let open = self.open.get(id).ok_or_else(|| other("the project is locked"))?;
        let paths = self.projects.paths(id)?;
        let target = export_dir(dir, &self.cfg.root)?;
        let project = Efs::open(self.store(&open.vault, &paths)?, "project")?;
        runspace::materialize(&project, &target)
    }

    /// Copies a folder's files into the project. Returns how many.
    pub fn import(&self, id: &str, dir: &str) -> Result<usize> {
        if !self.open.contains_key(id) {
            return Err(other("the project is locked"));
        }
        let source = expand(dir)?;
        if !source.is_dir() {
            return Err(other("that folder does not exist"));
        }
        let paths = self.projects.paths(id)?;
        let n = copy_tree(&source, &paths.work)?;
        self.seal(id)?;
        Ok(n)
    }

    pub fn list(&self) -> Result<Vec<ProjectView>> {
        let mut out = Vec::new();
        for p in self.projects.list()? {
            let open = self.open.get(&p.id);
            let paths = self.projects.paths(&p.id)?;
            out.push(ProjectView {
                open: open.is_some(),
                known: self.app.as_ref().is_some_and(|a| a.has("keys", &p.id)),
                server: open.map(|o| Server { port: o.port, auth: format!("Basic {}", B64.encode(format!("opencode:{}", o.password))), work: paths.work.clone(), agent_work: if o.sandboxed { SANDBOX_WORK.to_string() } else { paths.work.to_string_lossy().into_owned() }, home: paths.home.clone() }),
                id: p.id,
                name: p.name,
            });
        }
        Ok(out)
    }
}

/// A pipe holding `data`, written by a short-lived thread so a large
/// environment can't fill the pipe and block. Returns the read end
/// (close-on-exec; the child clears that flag for itself).
#[cfg(unix)]
fn args_pipe(data: zeroize::Zeroizing<Vec<u8>>) -> std::io::Result<i32> {
    use std::os::fd::FromRawFd;
    let mut fds = [0i32; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    let mut write = unsafe { fs::File::from_raw_fd(fds[1]) };
    std::thread::spawn(move || {
        use std::io::Write;
        let _ = write.write_all(&data);
    });
    Ok(fds[0])
}

#[cfg(not(unix))]
fn args_pipe(_data: zeroize::Zeroizing<Vec<u8>>) -> std::io::Result<i32> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Starts `cmd` from a thread that runs for the app's whole life. Linux ties
/// a child's parent-death signal (bwrap's --die-with-parent, PR_SET_PDEATHSIG)
/// to the thread that forked it, so a server started from a worker thread
/// would be killed when that worker finished.
fn spawn_lasting(cmd: Command) -> std::io::Result<Child> {
    use std::sync::mpsc::{channel, Sender};
    use std::sync::{Mutex, OnceLock};
    type Job = (Command, Sender<std::io::Result<Child>>);
    static SPAWNER: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
    let spawner = SPAWNER.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        std::thread::Builder::new()
            .name("anoncode-spawner".into())
            .spawn(move || {
                for (mut cmd, reply) in rx {
                    let _ = reply.send(cmd.spawn());
                }
            })
            .expect("spawner thread");
        Mutex::new(tx)
    });
    let (reply, answer) = channel();
    spawner.lock().unwrap_or_else(|e| e.into_inner()).send((cmd, reply)).map_err(|_| std::io::Error::other("the spawner thread is gone"))?;
    answer.recv().map_err(|_| std::io::Error::other("the spawner thread is gone"))?
}

fn stop(child: &mut Child) {
    // Windows has no polite signal for a program without a window. The agent's database is made to survive this.
    #[cfg(windows)]
    crate::windows::end_tree(child);
    #[cfg(unix)]
    unsafe {
        libc::killpg(child.id() as i32, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    #[cfg(unix)]
    unsafe {
        libc::killpg(child.id() as i32, libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Stops a server left running by a launcher that was killed.
fn kill_stale(run: &Path) {
    let Ok(pid) = fs::read_to_string(run.join("server.pid")) else { return };
    let _ = fs::remove_file(run.join("server.pid"));
    #[cfg(unix)]
    if let Ok(pid) = pid.trim().parse::<i32>() {
        // Only if that process still runs for this project: its command
        // line names the project's folder.
        let ours = fs::read(format!("/proc/{pid}/cmdline")).map(|e| String::from_utf8_lossy(&e).contains(&*run.to_string_lossy())).unwrap_or(false);
        if pid > 1 && ours {
            unsafe {
                libc::killpg(pid, libc::SIGTERM);
            }
            std::thread::sleep(Duration::from_millis(1500));
            unsafe {
                libc::killpg(pid, libc::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// What an agent run without the sandbox takes from the person's own
/// session so their tools work as in their terminal: the SSH agent, the
/// desktop's message bus (keyrings), the display, and, since the agent's
/// own `XDG_CONFIG_HOME` points into the project, where gh and git keep
/// the person's settings and GitHub login.
fn own_environment(home: &Path) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = ["SSH_AUTH_SOCK", "DBUS_SESSION_BUS_ADDRESS", "XDG_RUNTIME_DIR", "DISPLAY", "WAYLAND_DISPLAY", "GPG_AGENT_INFO", "GH_TOKEN", "GITHUB_TOKEN", "GH_HOST"]
        .into_iter()
        .filter_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()).map(|v| (k.to_string(), v)))
        .collect();
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(".config"));
    let gh = std::env::var_os("GH_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|| config.join("gh"));
    if gh.is_dir() {
        env.push(("GH_CONFIG_DIR".into(), gh.to_string_lossy().into_owned()));
    }
    if let Some(global) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        env.push(("GIT_CONFIG_GLOBAL".into(), global.to_string_lossy().into_owned()));
    } else if !home.join(".gitconfig").exists() && config.join("git/config").is_file() {
        env.push(("GIT_CONFIG_GLOBAL".into(), config.join("git/config").to_string_lossy().into_owned()));
    }
    env
}

/// Settings that keep git from hanging where no one can answer it: the
/// agent's commands have no terminal. It never asks for a username or
/// password (it fails at once instead), a transfer that has slowed to
/// almost nothing for a minute gives up.
fn git_never_waits() -> Vec<(String, String)> {
    [
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GCM_INTERACTIVE", "never"),
        ("GIT_HTTP_LOW_SPEED_LIMIT", "1000"),
        ("GIT_HTTP_LOW_SPEED_TIME", "60"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

/// The person's Downloads folder: `XDG_DOWNLOAD_DIR` from
/// `~/.config/user-dirs.dirs`, else `~/Downloads`, when it is a folder
/// and not the home folder itself.
fn user_downloads(home: &Path) -> Option<PathBuf> {
    if home.as_os_str().is_empty() {
        return None;
    }
    let named = fs::read_to_string(home.join(".config/user-dirs.dirs")).ok().and_then(|text| {
        text.lines().find_map(|line| {
            let value = line.trim().strip_prefix("XDG_DOWNLOAD_DIR=")?.trim().trim_matches('"');
            if let Some(rest) = value.strip_prefix("$HOME") {
                Some(home.join(rest.trim_start_matches('/')))
            } else if value.starts_with('/') {
                Some(PathBuf::from(value))
            } else {
                None
            }
        })
    });
    let dir = named.unwrap_or_else(|| home.join("Downloads"));
    (dir.is_dir() && dir != home).then_some(dir)
}

/// Renames the agent home's own `Downloads` to `Downloads-earlier` (or
/// `Downloads-earlier-2`, ...) when it holds anything, before the person's
/// folder is mounted over it.
fn set_aside_downloads(agent_home: &Path) -> std::io::Result<()> {
    let own = agent_home.join("Downloads");
    let meta = match fs::symlink_metadata(&own) {
        Ok(m) => m,
        Err(_) => return Ok(()),
    };
    if meta.is_dir() && fs::read_dir(&own)?.next().is_none() {
        return Ok(());
    }
    let mut n = 1;
    loop {
        let name = if n == 1 { "Downloads-earlier".to_string() } else { format!("Downloads-earlier-{n}") };
        let to = agent_home.join(name);
        if fs::symlink_metadata(&to).is_err() {
            return fs::rename(&own, &to);
        }
        n += 1;
    }
}

fn tail(path: &Path) -> String {
    let Ok(mut f) = fs::File::open(path) else { return String::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(2000)));
    let mut s = String::new();
    let _ = f.read_to_string(&mut s);
    s
}

fn expand(dir: &str) -> Result<PathBuf> {
    let d = dir.trim();
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    if d == "~" {
        Ok(home)
    } else if let Some(rest) = d.strip_prefix("~/") {
        Ok(home.join(rest))
    } else if Path::new(d).is_absolute() {
        Ok(PathBuf::from(d))
    } else {
        Err(other("use an absolute path or ~/... for the folder"))
    }
}

/// Where an export may go: never inside the AnonCode folder, which is a
/// git repository, so decrypted files there are one `git add` from being
/// published.
pub fn export_dir(dir: &str, root: &Path) -> Result<PathBuf> {
    let abs = expand(dir)?;
    if abs.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err(other("the export folder must not contain .."));
    }
    let mut existing = abs.as_path();
    while !existing.exists() {
        existing = existing.parent().ok_or_else(|| other("bad export folder"))?;
    }
    let real = existing.canonicalize()?.join(abs.strip_prefix(existing).unwrap_or(Path::new("")));
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    if real.starts_with(&root) {
        return Err(other("can't export inside the AnonCode folder: pick a folder outside it"));
    }
    Ok(abs)
}

fn copy_tree(from: &Path, to: &Path) -> Result<usize> {
    let mut n = 0;
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path())?;
        let target = to.join(entry.file_name());
        if meta.is_dir() {
            if entry.file_name().to_str().is_some_and(|x| SKIP_DIRS.contains(&x)) {
                continue;
            }
            n += copy_tree(&entry.path(), &target)?;
        } else if meta.is_file() {
            fs::copy(entry.path(), &target)?;
            n += 1;
        } else if meta.file_type().is_symlink() {
            #[cfg(unix)]
            {
                let _ = fs::remove_file(&target);
                std::os::unix::fs::symlink(fs::read_link(entry.path())?, &target)?;
                n += 1;
            }
        }
    }
    Ok(n)
}

#[cfg(test)]
mod downloads_tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("anoncode-dl-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn finds_the_downloads_folder_from_user_dirs_or_the_default() {
        let home = tmp("find");
        assert_eq!(user_downloads(&home), None, "no folder, nothing shared");
        fs::create_dir_all(home.join("Downloads")).unwrap();
        assert_eq!(user_downloads(&home), Some(home.join("Downloads")));
        fs::create_dir_all(home.join(".config")).unwrap();
        fs::create_dir_all(home.join("Téléchargements")).unwrap();
        fs::write(home.join(".config/user-dirs.dirs"), "# set by xdg-user-dirs\nXDG_DOWNLOAD_DIR=\"$HOME/Téléchargements\"\n").unwrap();
        assert_eq!(user_downloads(&home), Some(home.join("Téléchargements")));
        fs::write(home.join(".config/user-dirs.dirs"), "XDG_DOWNLOAD_DIR=\"$HOME/\"\n").unwrap();
        assert_eq!(user_downloads(&home), None, "the home folder itself is never shared");
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn earlier_downloads_are_moved_aside_not_hidden() {
        let home = tmp("aside");
        fs::create_dir_all(home.join("Downloads")).unwrap();
        set_aside_downloads(&home).unwrap();
        assert!(home.join("Downloads").is_dir(), "an empty folder stays");
        fs::write(home.join("Downloads/cartoon.mp4"), "x").unwrap();
        set_aside_downloads(&home).unwrap();
        assert!(home.join("Downloads-earlier/cartoon.mp4").is_file());
        assert!(!home.join("Downloads").exists());
        fs::create_dir_all(home.join("Downloads")).unwrap();
        fs::write(home.join("Downloads/second"), "x").unwrap();
        set_aside_downloads(&home).unwrap();
        assert!(home.join("Downloads-earlier-2/second").is_file());
        let _ = fs::remove_dir_all(&home);
    }
}
