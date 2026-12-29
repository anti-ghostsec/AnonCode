//! The window: one tab per project across the top, and under it the
//! selected project's chats with the agent.
//!
//! A locked project shows a passphrase box. Unlocking starts that
//! project's agent server; the chat view talks to it over the loopback
//! interface. Nothing here is a web page.
//!
//! The interface thread never waits: unlocking, sealing and every request
//! to an agent server run on other threads and report back in a [`Msg`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui::{self, Align, Color32, Key, Layout, RichText, ScrollArea, TextEdit, Ui};
use serde_json::{json, Value};
use zeroize::Zeroize;

use crate::api::Client;
use crate::credits::Credits;
use crate::store::Store;
use crate::supervisor::{DRAFTS, Access, AgentPart, Approvals, Config, ContextMode, FocusDraft, LessonMode, Manager, ProjectView, Provider, Settings};
use crate::Result;

/// Set by Ctrl+C and friends: close the window, which locks everything.
pub static QUIT: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    QUIT.store(true, Ordering::SeqCst);
}

enum Msg {
    Projects(Vec<ProjectView>),
    /// A project operation finished: what to say, or what went wrong.
    Done { id: String, result: std::result::Result<String, String> },
    Created(std::result::Result<String, String>),
    /// The login finished: the shared settings, or what went wrong.
    LoggedIn(std::result::Result<(Settings, Store), String>),
    LoggedOut,
    /// What is left at a provider (`None`: it doesn't say).
    Credits { provider: String, credits: Option<Credits> },
    /// The shared provider keys were applied to a project's agent.
    Applied { id: String, applied: BTreeMap<String, String> },
    Unlocked { id: String, error: Option<String> },
    Sessions { id: String, list: Vec<Value> },
    Messages { id: String, session: String, list: Vec<Value> },
    /// Messages sent to the chat that the agent hasn't taken in yet.
    Waiting { id: String, session: String, list: Vec<String> },
    /// Streamed text of a reply still being written.
    Delta { id: String, session: String, message: String, ordinal: u64, reasoning: bool, delta: String },
    Permissions { id: String, list: Vec<Value> },
    Forms { id: String, list: Vec<Value> },
    /// Commands running now, with the end of what each has printed.
    /// And the ones that ended, newest first.
    Shells { id: String, list: Vec<RunningShell>, ended: Vec<RunningShell> },
    Models { id: String, list: Vec<Value> },
    Integrations { id: String, list: Vec<Value> },
    Commands { id: String, list: Vec<(String, String)> },
    /// A suggested next message, for the reply `key` names.
    Suggestion { id: String, key: String, text: String },
    /// A chat was started for a first message.
    Started { id: String, session: String },
    Notice { id: String, text: String },
    /// A message could not be sent: it goes back in the message box.
    Unsent { id: String, draft: Draft, error: String },
    /// Stop was clicked again while the agent kept working: restart the
    /// project's agent and close this chat's turn.
    ForceStop { id: String, session: String },
    /// The desktop's file chooser was closed. `None`: there is none.
    Picked { id: String, folder: bool, paths: Option<Vec<PathBuf>> },
    /// The controlling program asked for this project's tab.
    Select(String),
    /// The controlling program's end of stdin closed: it has quit.
    ControlLost,
}

/// A window another program controls (see `control`).
struct Controlled {
    by: String,
    title: String,
    /// The control socket, while it is there.
    socket: Option<PathBuf>,
    /// The discovery file; None without `$XDG_RUNTIME_DIR`.
    path: Option<PathBuf>,
    /// The controller has quit: no more control, no discovery file.
    lost: Arc<AtomicBool>,
}

impl Controlled {
    fn publish(&self, projects: &[ProjectView]) {
        let Some(path) = &self.path else { return };
        if self.lost.load(Ordering::SeqCst) {
            return;
        }
        let list: Vec<crate::control::Entry> = projects.iter().filter_map(entry).collect();
        if let Err(e) = crate::control::publish(path, &crate::control::discovery(&self.by, &self.title, self.socket.as_deref(), &list)) {
            eprintln!("anoncode: could not write {}: {e}", path.display());
        }
    }
}

/// An open project as the controlling program sees it.
fn entry(p: &ProjectView) -> Option<crate::control::Entry> {
    let server = p.server.as_ref()?;
    Some(crate::control::Entry { id: p.id.clone(), name: p.name.clone(), url: format!("http://127.0.0.1:{}", server.port), directory: server.agent_work.clone() })
}

/// The control endpoint: `POST /open {"project": NAME, "create": bool}`
/// opens a project (making it only when `create` is true) and answers with
/// where its agent server is; `GET /projects` lists the open ones.
fn control_request(manager: &Arc<Mutex<Manager>>, tx: &Sender<Msg>, ctx: &egui::Context, lost: &AtomicBool, r: crate::control::Request) -> crate::control::Answer {
    use serde_json::json;
    if lost.load(Ordering::SeqCst) {
        return (410, json!({ "error": "the controlling program has disconnected" }));
    }
    let mut m = manager.lock().unwrap();
    if !m.logged_in() {
        return (503, json!({ "error": "the window is not unlocked yet" }));
    }
    let report = |m: &Manager| {
        let list = m.list().unwrap_or_default();
        let _ = tx.send(Msg::Projects(list.clone()));
        ctx.request_repaint();
        list
    };
    match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/projects") => {
            let list = m.list().unwrap_or_default();
            (200, json!({ "projects": list.iter().filter_map(entry).map(|e| e.json()).collect::<Vec<_>>() }))
        }
        ("POST", "/open") => {
            let name = r.body["project"].as_str().unwrap_or("").trim().to_string();
            if name.is_empty() {
                return (400, json!({ "error": "give {\"project\": NAME}" }));
            }
            let found = m.list().unwrap_or_default().into_iter().find(|p| p.name.eq_ignore_ascii_case(&name));
            let id = match found {
                Some(p) if p.open => p.id,
                Some(p) if !p.known => return (409, json!({ "error": "this project has its own passphrase: open it in the window" })),
                Some(p) => match m.open(&p.id) {
                    Ok(()) => p.id,
                    Err(e) => return (500, json!({ "error": e.to_string() })),
                },
                None if r.body["create"] == true => match m.create(&name) {
                    Ok(id) => id,
                    Err(e) => return (500, json!({ "error": e.to_string() })),
                },
                None => return (404, json!({ "error": format!("no project called {name:?}; send \"create\": true to make it") })),
            };
            let list = report(&m);
            let _ = tx.send(Msg::Select(id.clone()));
            match list.iter().find(|p| p.id == id).and_then(entry) {
                Some(e) => (200, e.json()),
                None => (500, json!({ "error": "the project opened but its agent server is not listed" })),
            }
        }
        ("POST", "/force-stop") => {
            // For a chat that the agent API's interrupt did not stop: the
            // project's agent is restarted and the chat's turn closed.
            let (name, session) = (r.body["project"].as_str().unwrap_or("").trim(), r.body["session"].as_str().unwrap_or("").trim());
            if name.is_empty() || session.is_empty() {
                return (400, json!({ "error": "give {\"project\": NAME or ID, \"session\": CHAT_ID}" }));
            }
            let list = m.list().unwrap_or_default();
            drop(m);
            let Some(p) = list.iter().find(|p| p.open && (p.id == name || p.name.eq_ignore_ascii_case(name))) else {
                return (404, json!({ "error": format!("no open project called {name:?}") }));
            };
            // A chat the project's server says it doesn't have is refused, so a
            // controller trying each project restarts only the right one. A
            // server that doesn't answer is stuck: it is restarted all the same.
            if let Some(server) = &p.server {
                if Client::new(server).has_session(session) == Some(false) {
                    return (404, json!({ "error": format!("project {:?} has no chat {session:?}", p.name) }));
                }
            }
            let _ = tx.send(Msg::ForceStop { id: p.id.clone(), session: session.to_string() });
            ctx.request_repaint();
            (202, json!({ "id": p.id, "forceStopping": session }))
        }
        _ => (404, json!({ "error": "unknown request: POST /open, POST /force-stop or GET /projects" })),
    }
}

/// What the poller thread shares with the interface.
struct Shared {
    stop: AtomicBool,
    /// Fetch models, providers and chats again on the next round.
    refresh: AtomicBool,
    /// Something changed on the server: fetch now instead of waiting.
    wake: AtomicBool,
    /// The chat list changed.
    sessions_changed: AtomicBool,
    /// The model list changed, as when a provider's own list arrives.
    models_changed: AtomicBool,
    /// The event stream is connected, so the poller can wait longer.
    streaming: AtomicBool,
    session: Mutex<String>,
    /// The task list is open, so more of each command's output is fetched.
    tasks_open: AtomicBool,
}

/// An unlocked project's chat view.
/// A message being written: its text and the files to go with it.
#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Draft {
    text: String,
    files: Vec<PathBuf>,
}

impl Draft {
    fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.files.is_empty()
    }

    /// Puts `self`, written earlier, in front of what is in the box now.
    fn before(mut self, now: Draft) -> Draft {
        if !now.text.trim().is_empty() && now.text != self.text {
            let gap = if self.text.trim().is_empty() { "" } else { "\n\n" };
            self.text = format!("{}{gap}{}", self.text, now.text);
        }
        for file in now.files {
            if !self.files.contains(&file) {
                self.files.push(file);
            }
        }
        self
    }

    fn load(store: &Store, id: &str) -> Draft {
        store.get_json(DRAFTS, id).ok().flatten().unwrap_or_default()
    }

    fn keep(&self, store: &Store, id: &str) -> Result<()> {
        if self.is_empty() {
            return store.remove(DRAFTS, id);
        }
        // Not flushed to the disk each time: this runs while the person types.
        store.put(DRAFTS, id, &zeroize::Zeroizing::new(serde_json::to_vec(self)?))
    }
}

struct Tab {
    client: Client,
    shared: Arc<Shared>,
    sessions: Vec<Value>,
    messages: Vec<Value>,
    heights: Heights,
    /// Text streamed for reply parts not stored yet: `(message, ordinal)`
    /// to whether it is thinking, and the text so far.
    live: BTreeMap<(String, u64), (bool, String)>,
    /// Sent, but the agent takes them in only at its next step.
    waiting: Vec<String>,
    permissions: Vec<Value>,
    /// Questions waiting for an answer, and what has been picked or typed
    /// in each so far: form id, then field key, to the options picked and
    /// the text typed.
    forms: Vec<Value>,
    /// Commands running now.
    shells: Vec<RunningShell>,
    /// Commands that ended since the project was opened, newest first.
    ended: Vec<RunningShell>,
    /// The command whose output the task list shows.
    task: String,
    /// The suggested next message (empty: none), and the reply it was asked for.
    suggestion: String,
    suggested_for: String,
    form_drafts: BTreeMap<String, BTreeMap<String, (Vec<String>, String)>>,
    models: Vec<Value>,
    integrations: Vec<Value>,
    /// `(name, description)`, sorted by name.
    commands: Vec<(String, String)>,
    /// The highlighted line of the command menu.
    command_pick: usize,
    /// The message box text the command menu was closed for (Escape), so it
    /// stays closed until the text changes.
    command_closed: Option<String>,
    /// `(provider, model)` for new chats and the next message.
    model: Option<(String, String)>,
    composer: String,
    /// The unsent message as last kept in the app's vault. `None`: what was
    /// kept has not been put back in the message box yet.
    kept: Option<Draft>,
    /// Files to send with the next message.
    attachments: Vec<PathBuf>,
    notice: String,
    /// How tall everything under the chat (questions, notice, message box)
    /// was last frame, so the chat leaves room for all of it.
    below: f32,
    to_bottom: bool,
    /// Pressed by the self-test script, as if Send had been clicked.
    press_send: bool,
    /// Stop was clicked for this turn: clicking it again force-stops.
    stop_asked: bool,
    /// Provider -> fingerprint of the key this project's agent was given.
    applied: BTreeMap<String, String>,
    /// The shared keys have been compared with this project's agent.
    reconciled: bool,
    /// Remembered between unlocks, inside the project's sealed data.
    prefs: PathBuf,
}

enum Dialog {
    Rename { id: String, name: String },
    Delete { id: String, name: String, typed: String },
    Export { id: String, dir: String },
    Import { id: String, dir: String },
    /// `time`: how long the loop may run ("2h", "30m"); empty for no limit.
    Loop { id: String, review: String, time: String },
    /// Choosing files to attach: the folder shown and what is in it.
    Attach { id: String, dir: PathBuf, typed: String, entries: Vec<(String, bool)> },
}

/// A folder's entries, folders first, each with whether it is a folder.
fn entries(dir: &std::path::Path) -> Vec<(String, bool)> {
    let mut list: Vec<(String, bool)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path().is_dir()))
        .collect();
    list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
    list
}

/// Opens the desktop's own file chooser (zenity, or kdialog on KDE) off the
/// interface thread, and reports what was chosen in [`Msg::Picked`].
fn pick(tx: &Sender<Msg>, ctx: &egui::Context, id: &str, title: &str, folder: bool) {
    let (tx, ctx, id, title) = (tx.clone(), ctx.clone(), id.to_string(), title.to_string());
    std::thread::spawn(move || {
        let start = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
        let start = format!("{}/", start.display());
        let zenity: Vec<String> = if folder {
            vec!["--file-selection".into(), "--directory".into(), format!("--title={title}"), format!("--filename={start}")]
        } else {
            vec!["--file-selection".into(), "--multiple".into(), "--separator=\n".into(), format!("--title={title}"), format!("--filename={start}")]
        };
        let kdialog: Vec<String> = if folder {
            vec!["--title".into(), title.clone(), "--getexistingdirectory".into(), start.clone()]
        } else {
            vec!["--title".into(), title.clone(), "--getopenfilename".into(), start.clone(), "--multiple".into(), "--separate-output".into()]
        };
        let kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.to_uppercase().contains("KDE"));
        let order = if kde { [("kdialog", kdialog.clone()), ("zenity", zenity.clone())] } else { [("zenity", zenity), ("kdialog", kdialog)] };
        // The first chooser that exists; it exits non-zero when closed without a choice.
        let paths = order.into_iter().find_map(|(program, args)| {
            let out = std::process::Command::new(program).args(&args).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
            Some(if out.status.success() { String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.trim().is_empty()).map(PathBuf::from).collect() } else { Vec::new() })
        });
        let _ = tx.send(Msg::Picked { id, folder, paths });
        ctx.request_repaint();
    });
}

fn attach_dialog(id: &str, dir: PathBuf) -> Dialog {
    Dialog::Attach { id: id.to_string(), typed: dir.to_string_lossy().into_owned(), entries: entries(&dir), dir }
}

struct App {
    controlled: Option<Controlled>,
    manager: Arc<Mutex<Manager>>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    ctx: egui::Context,
    projects: Vec<ProjectView>,
    selected: String,
    tabs: BTreeMap<String, Tab>,
    /// The app's vault while logged in, for messages not sent yet, and when they were last kept.
    vault: Option<Store>,
    kept_at: std::time::Instant,
    busy: BTreeSet<String>,
    creating: bool,
    new_name: String,
    /// A passphrase has been set for the app; and it has been given.
    has_login: bool,
    logged_in: bool,
    login_pass: String,
    login_pass2: String,
    login_error: String,
    login_busy: bool,
    press_login: bool,
    /// Shared by every project; sealed in the app's vault.
    settings: Settings,
    show_settings: bool,
    /// The Plugins window: open, what it lists, the path typed or dropped to import, a new plugin's name, its last
    /// message, the plugin waiting for "remove" to be confirmed, and whether a change needs projects reopened.
    show_plugins: bool,
    plugin_list: Vec<crate::plugins::PluginInfo>,
    plugin_path: String,
    plugin_new: String,
    plugin_note: String,
    plugin_remove: Option<String>,
    plugins_changed: bool,
    /// What was last known to be left at each provider, and when it was asked.
    credits: BTreeMap<String, (std::time::Instant, Option<Credits>)>,
    /// A turn just ended, so what is left has changed.
    credits_due: bool,
    /// The AnonCode folder and its `.anoncode` folder.
    folders: (PathBuf, PathBuf),
    /// The agent settings the open projects were started with.
    started_with: Option<AgentPart>,
    /// When the user last did anything, for the auto-lock.
    last_input: std::time::Instant,
    set_filter: String,
    set_chosen: String,
    set_key: String,
    new_error: String,
    new_busy: bool,
    pass: String,
    pass_error: String,
    status: String,
    dialog: Option<Dialog>,
    /// Pressed by the self-test script, as if the button had been clicked.
    press_create: bool,
    press_unlock: bool,
    #[cfg(feature = "selftest")]
    script: selftest::Script,
}

fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

/// The commands to offer while a command name is being typed: `/` and the
/// start of a name, with nothing after it yet. Names that start with what
/// was typed come first, then names that only contain it.
/// The reply a suggestion is asked for: the chat's latest reply, once the
/// turn has ended normally. None while the agent works or after a stop.
/// How the harness begins a refused look at work still running (guards.ts).
const WAITING: &str = "Refused: it is still running.";

/// Whether the harness paused the chat because it only has to wait: the
/// last thing before the stop was a refused look at running work.
fn paused(messages: &[Value]) -> bool {
    let mut back = messages.iter().rev().skip_while(|m| m["type"] == "synthetic");
    let stopped = back.next().is_some_and(|m| m["type"] == "idle" && m["outcome"] == "interrupted");
    let refused = back.find(|m| m["type"] == "assistant").and_then(|m| m["content"].as_array()?.last()).is_some_and(|p| p["state"]["error"]["message"].as_str().is_some_and(|e| e.contains("Paused: this chat")));
    stopped && refused
}

/// Whether the window is the one in front. Unknown counts as yes, so it never flashes while in use.
fn ctx_focused(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.viewport().focused).unwrap_or(true)
}

/// The text of the agent's last reply.
fn last_reply(messages: &[Value]) -> String {
    let Some(reply) = messages.iter().rev().find(|m| m["type"] == "assistant") else { return String::new() };
    reply["content"].as_array().into_iter().flatten().filter(|p| p["type"] == "text").filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n")
}

/// Whether a reply ends the turn to wait for something: "I'll push once it
/// finishes". The same idea as the harness's wake-up watch, kept simple.
fn promises_later(reply: &str) -> bool {
    let reply = reply.to_lowercase().replace('’', "'");
    let after = ["once ", "when ", "after ", "as soon as "];
    let done = [" finishes", " is done", " is finished", " completes", " passes", " ends", " comes back", " is ready"];
    let soon = reply.split(['.', '!', '?', '\n']).any(|sentence| after.iter().any(|a| sentence.contains(a)) && done.iter().any(|d| sentence.contains(d)));
    soon || ["i'll wait", "i'll be notified", "i'll check back", "i'll get notified", "when i'm notified", "once i'm notified"].iter().any(|p| reply.contains(p))
}

fn suggestion_key(messages: &[Value]) -> Option<String> {
    let last = messages.last()?;
    if last["type"] != "idle" || matches!(last["outcome"].as_str(), Some("failed" | "interrupted")) {
        return None;
    }
    messages.iter().rev().find(|m| m["type"] == "assistant").map(|m| text(m, "id")).filter(|k| !k.is_empty())
}

/// What the model is asked: the last few messages of the chat, the person's
/// and the agent's own words only, and how to answer.
fn suggestion_prompt(messages: &[Value]) -> Option<String> {
    let mut turns: Vec<String> = Vec::new();
    for m in messages.iter().rev() {
        let (who, words) = match m["type"].as_str() {
            Some("user") if m["metadata"]["source"] != "loop" => ("Person", m["text"].as_str().unwrap_or("").to_string()),
            Some("assistant") => ("Agent", m["content"].as_array().into_iter().flatten().filter(|p| p["type"] == "text").filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n")),
            _ => continue,
        };
        if words.trim().is_empty() {
            continue;
        }
        let words: String = if words.chars().count() > 2000 { format!("...{}", words.chars().rev().take(2000).collect::<Vec<_>>().into_iter().rev().collect::<String>()) } else { words };
        turns.push(format!("{who}: {}", words.trim()));
        if turns.len() == 6 {
            break;
        }
    }
    if !turns.iter().any(|t| t.starts_with("Agent:")) {
        return None;
    }
    turns.reverse();
    Some(format!(
        "Below is the end of a chat between a person and their coding agent. Guess the next message the person will send.\n\n\
Write it as they would type it, in their words and language: short, usually under 12 words, no quotes, no label. Good guesses answer a question the agent just asked, approve what it offered (\"yes, release it\"), or ask for the obvious next step. Don't invent new tasks, and don't write as the agent.\n\n\
If there is no clear next message, reply with NONE.\n\n<chat>\n{}\n</chat>",
        turns.join("\n\n")
    ))
}

/// The model's guess as one short line, or None when it had none.
fn clean_suggestion(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line.trim_start_matches(|c| c == '>' || c == '-').trim();
    let line = line.strip_prefix("Person:").unwrap_or(line).trim();
    let line = line.trim_matches(|c| c == '"' || c == '\'' || c == '`' || c == '\u{201c}' || c == '\u{201d}').trim();
    let none = line.trim_end_matches('.').eq_ignore_ascii_case("none");
    (!line.is_empty() && !none && line.chars().count() <= 200).then(|| line.to_string())
}

/// What was done with a question.
enum FormAction {
    Answer(Value),
    Dismiss,
}

/// Whether a field is asked: not hidden, and every `when` condition holds
/// against what has been answered so far.
fn field_active(field: &Value, draft: &BTreeMap<String, (Vec<String>, String)>) -> bool {
    if field["hidden"] == true {
        return false;
    }
    field["when"].as_array().into_iter().flatten().all(|cond| {
        let Some((picked, typed)) = draft.get(&text(cond, "key")) else { return false };
        let wanted = match &cond["value"] {
            Value::String(v) => v.clone(),
            other => other.to_string(),
        };
        let has = picked.contains(&wanted) || (!typed.trim().is_empty() && typed.trim() == wanted);
        let answered = !picked.is_empty() || !typed.trim().is_empty();
        answered && if cond["op"] == "neq" { !has } else { has }
    })
}

/// The answer to send, from what was picked and typed: a field's own text
/// wins over a picked option for a one-answer field, and joins the picked
/// ones for a many-answer field. Fails when a required field is empty or
/// nothing at all was answered.
fn form_answer(form: &Value, draft: &BTreeMap<String, (Vec<String>, String)>) -> std::result::Result<Value, String> {
    let mut answer = serde_json::Map::new();
    for field in form["fields"].as_array().into_iter().flatten() {
        if !field_active(field, draft) {
            continue;
        }
        let key = text(field, "key");
        let (picked, typed) = draft.get(&key).cloned().unwrap_or_default();
        let typed = typed.trim().to_string();
        let name = field["title"].as_str().or(field["description"].as_str()).unwrap_or(&key).to_string();
        let value = match field["type"].as_str().unwrap_or("string") {
            "multiselect" => {
                let mut all = picked.clone();
                if !typed.is_empty() {
                    all.push(typed.clone());
                }
                (!all.is_empty()).then(|| json!(all))
            }
            "boolean" => picked.first().map(|v| json!(v == "Yes")),
            "number" => match typed.parse::<f64>() {
                Ok(n) => Some(json!(n)),
                Err(_) if typed.is_empty() => None,
                Err(_) => return Err(format!("{name}: type a number")),
            },
            "integer" => match typed.parse::<i64>() {
                Ok(n) => Some(json!(n)),
                Err(_) if typed.is_empty() => None,
                Err(_) => return Err(format!("{name}: type a whole number")),
            },
            "external" => None,
            _ => {
                if typed.is_empty() {
                    picked.first().map(|v| json!(v))
                } else {
                    Some(json!(typed))
                }
            }
        };
        match value {
            Some(v) => {
                answer.insert(key, v);
            }
            None if field["required"] == true => return Err(format!("{name}: needs an answer")),
            None => {}
        }
    }
    if answer.is_empty() {
        return Err("Pick or type an answer first".into());
    }
    Ok(Value::Object(answer))
}

/// Draws a question: each field's options as boxes to click (a circle when
/// one answer is wanted, a square when several can be picked), a box for
/// an answer of one's own, and Answer and Dismiss.
fn form_ui(ui: &mut egui::Ui, form: &Value, draft: &mut BTreeMap<String, (Vec<String>, String)>, helper: bool) -> Option<FormAction> {
    let mut action = None;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let who = if form["metadata"]["kind"] == "spending" { "AnonCode asks" } else if helper { "A helper agent asks" } else { "The agent asks" };
        ui.label(RichText::new(who).weak());
        for field in form["fields"].as_array().into_iter().flatten() {
            if !field_active(field, draft) {
                continue;
            }
            let key = text(field, "key");
            let kind = field["type"].as_str().unwrap_or("string").to_string();
            let many = kind == "multiselect";
            let entry = draft.entry(key.clone()).or_default();
            ui.add_space(4.0);
            if let Some(title) = field["title"].as_str().filter(|t| !t.is_empty()) {
                ui.label(RichText::new(title).strong());
            }
            if let Some(question) = field["description"].as_str().filter(|t| !t.is_empty()) {
                ui.label(question);
            }
            let mut options: Vec<(String, String)> = field["options"].as_array().into_iter().flatten().map(|o| (text(o, "label"), text(o, "description"))).collect();
            if kind == "boolean" {
                options = vec![("Yes".into(), String::new()), ("No".into(), String::new())];
            }
            for (label, about) in &options {
                let on = entry.0.contains(label);
                let visuals = ui.visuals().clone();
                let clicked = ui
                    .scope_builder(egui::UiBuilder::new().sense(egui::Sense::click()), |ui| {
                        egui::Frame::new()
                            .fill(if on { visuals.selection.bg_fill.gamma_multiply(0.35) } else { visuals.faint_bg_color })
                            .stroke(if on { visuals.selection.stroke } else { visuals.widgets.inactive.bg_stroke })
                            .corner_radius(6.0)
                            .inner_margin(egui::Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let (rect, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                                    let line = egui::Stroke::new(1.5, if on { visuals.selection.stroke.color } else { visuals.weak_text_color() });
                                    if many {
                                        ui.painter().rect_stroke(rect.shrink(1.0), 3.0, line, egui::StrokeKind::Inside);
                                        if on {
                                            ui.painter().rect_filled(rect.shrink(4.0), 1.5, line.color);
                                        }
                                    } else {
                                        ui.painter().circle_stroke(rect.center(), 6.0, line);
                                        if on {
                                            ui.painter().circle_filled(rect.center(), 3.5, line.color);
                                        }
                                    }
                                    ui.vertical(|ui| {
                                        ui.add(egui::Label::new(RichText::new(label).strong()).wrap().selectable(false));
                                        if !about.is_empty() {
                                            ui.add(egui::Label::new(RichText::new(about).weak()).wrap().selectable(false));
                                        }
                                    });
                                });
                            })
                    })
                    .response
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked();
                if clicked {
                    if many {
                        if on {
                            entry.0.retain(|l| l != label);
                        } else {
                            entry.0.push(label.clone());
                        }
                    } else {
                        entry.0 = if on { Vec::new() } else { vec![label.clone()] };
                        entry.1.clear();
                    }
                }
            }
            if field["custom"] == true || (options.is_empty() && kind != "external") {
                let hint = if options.is_empty() { "Type your answer" } else { "Or type your own answer" };
                let edit = ui.add(TextEdit::singleline(&mut entry.1).hint_text(hint).desired_width(f32::INFINITY));
                if edit.changed() && !entry.1.trim().is_empty() && !many {
                    entry.0.clear();
                }
            }
        }
        ui.add_space(4.0);
        let ready = form_answer(form, draft);
        ui.horizontal(|ui| {
            let send = ui.add_enabled(ready.is_ok(), egui::Button::new("Answer"));
            if let Err(why) = &ready {
                send.clone().on_disabled_hover_text(why);
            }
            if send.clicked() {
                if let Ok(answer) = &ready {
                    action = Some(FormAction::Answer(answer.clone()));
                }
            }
            if ui.button("Dismiss").on_hover_text("Close the question without answering; the agent is told").clicked() {
                action = Some(FormAction::Dismiss);
            }
        });
    });
    action
}

fn command_matches(commands: &[(String, String)], typed: &str) -> Vec<usize> {
    let Some(word) = typed.strip_prefix('/') else { return Vec::new() };
    if word.contains(char::is_whitespace) {
        return Vec::new();
    }
    let word = word.to_lowercase();
    let mut first = Vec::new();
    let mut rest = Vec::new();
    for (i, (name, _)) in commands.iter().enumerate() {
        let name = name.to_lowercase();
        if name.starts_with(&word) {
            first.push(i);
        } else if name.contains(&word) {
            rest.push(i);
        }
    }
    // A name typed in full leaves nothing to pick.
    if first.len() == 1 && commands[first[0]].0.eq_ignore_ascii_case(&word) && rest.is_empty() {
        return Vec::new();
    }
    first.extend(rest);
    first
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

/// Watches one unlocked project's agent server and reports what changed.
fn poll(id: String, client: Client, shared: Arc<Shared>, tx: Sender<Msg>, ctx: egui::Context) {
    let mut last = BTreeMap::<&str, String>::new();
    // The chat whose messages were last sent to the window.
    let mut shown = String::new();
    let mut round = 0u32;
    let mut providers_known = false;
    let mut commands_known = false;
    // The chat on screen: its id and its messages by id (ids sort by time).
    let mut loaded: (String, BTreeMap<String, Value>) = Default::default();
    let mut last_shells: Vec<RunningShell> = Vec::new();
    let mut ended: Vec<RunningShell> = Vec::new();
    let send = |msg: Msg| {
        let _ = tx.send(msg);
        ctx.request_repaint();
    };
    // Sent only when it differs from what was sent last, so an idle
    // project costs no redraws.
    let mut changed = |key: &'static str, list: &[Value]| {
        let now = serde_json::to_string(list).unwrap_or_default();
        if last.get(key) == Some(&now) {
            return false;
        }
        last.insert(key, now);
        true
    };
    while !shared.stop.load(Ordering::SeqCst) {
        let refresh = shared.refresh.swap(false, Ordering::SeqCst);
        // The server fills in its provider list a moment after it starts,
        // so ask again until there is one.
        // A provider's own model list arrives later still: the server tells
        // when, and models are also asked for now and then.
        let asked = round == 0 || refresh || (!providers_known && round % 3 == 0);
        if shared.models_changed.swap(false, Ordering::SeqCst) || asked || round % 30 == 0 {
            if let Ok(list) = client.models() {
                if changed("models", &list) || asked {
                    send(Msg::Models { id: id.clone(), list });
                }
            }
        }
        if asked {
            if let Ok(list) = client.integrations() {
                providers_known = !list.is_empty();
                send(Msg::Integrations { id: id.clone(), list });
            }
        }
        // Plugins add their commands as they start, after the first ask, so
        // ask until there are some, and now and then after that.
        if round == 0 || refresh || (!commands_known && round % 3 == 0) || round % 60 == 0 {
            if let Ok(list) = client.commands() {
                commands_known = !list.is_empty();
                send(Msg::Commands { id: id.clone(), list: list.iter().map(|c| (text(c, "name"), text(c, "description"))).collect() });
            }
        }
        if round % 6 == 0 || refresh || shared.sessions_changed.swap(false, Ordering::SeqCst) {
            if let Ok(list) = client.sessions() {
                if changed("sessions", &list) {
                    send(Msg::Sessions { id: id.clone(), list });
                }
            }
        }
        let session = shared.session.lock().unwrap().clone();
        if session != loaded.0 {
            loaded = (session.clone(), BTreeMap::new());
        }
        if !session.is_empty() {
            // The whole chat once, then only its newest page, merged in.
            match client.messages(&session, loaded.1.is_empty()) {
                Ok(page) => {
                    // Only the messages just fetched are compared with what is held: comparing a whole long chat
                    // every few seconds made the window too slow to show it.
                    let mut dirty = shown != session;
                    for mut m in page {
                        slim(&mut m);
                        let key = text(&m, "id");
                        if loaded.1.get(&key) != Some(&m) {
                            dirty = true;
                            loaded.1.insert(key, m);
                        }
                    }
                    if dirty {
                        shown = session.clone();
                        let list: Vec<Value> = loaded.1.values().cloned().collect();
                        send(Msg::Messages { id: id.clone(), session: session.clone(), list });
                    }
                }
                Err(e) if round % 20 == 0 => send(Msg::Notice { id: id.clone(), text: format!("Could not read the chat: {e}") }),
                Err(_) => {}
            }
            if let Ok(items) = client.inbox(&session) {
                let list: Vec<String> = items.iter().filter(|i| i["type"] == "user").map(|i| text(&i["payload"], "text")).collect();
                let keyed: Vec<Value> = std::iter::once(Value::String(session.clone())).chain(list.iter().cloned().map(Value::String)).collect();
                if changed("waiting", &keyed) {
                    send(Msg::Waiting { id: id.clone(), session: session.clone(), list });
                }
            }
        }
        if let Ok(list) = client.permissions() {
            if changed("permissions", &list) {
                send(Msg::Permissions { id: id.clone(), list });
            }
        }
        if let Ok(list) = client.forms() {
            if changed("forms", &list) {
                send(Msg::Forms { id: id.clone(), list });
            }
        }
        // Running commands, and the end of what each has printed, while there are any.
        let mut running = false;
        if let Ok(list) = client.shells() {
            let list: Vec<RunningShell> = list
                .iter()
                .filter(|s| s["status"] == "running")
                .map(|s| RunningShell {
                    id: text(s, "id"),
                    command: text(s, "command"),
                    started: s["time"]["started"].as_f64().unwrap_or(0.0),
                    tail: client.shell_tail(&text(s, "id"), if shared.tasks_open.load(Ordering::SeqCst) { TASK_OUTPUT } else { 1500 }).unwrap_or_default(),
                    ..Default::default()
                })
                .collect();
            running = !list.is_empty();
            for mut gone in std::mem::replace(&mut last_shells, list.clone()) {
                if !gone.lasting() || list.iter().any(|s| s.id == gone.id) {
                    continue;
                }
                // Kept here: the server drops the output of old commands.
                let info = client.shell(&gone.id);
                gone.tail = client.shell_tail(&gone.id, TASK_OUTPUT).unwrap_or(gone.tail);
                gone.ended = info.as_ref().and_then(|i| i["time"]["completed"].as_f64()).unwrap_or_else(now_ms);
                gone.outcome = outcome(info.as_ref());
                ended.insert(0, gone);
                ended.truncate(25);
            }
            let keyed: Vec<Value> = list.iter().map(|s| json!([s.id, s.tail])).chain(ended.iter().map(|s| json!([s.id, s.outcome]))).collect();
            if changed("shells", &keyed) {
                send(Msg::Shells { id: id.clone(), list, ended: ended.clone() });
            }
        }
        round += 1;
        // With the event stream connected, changes wake this at once, so the
        // regular check can be slow; without it, check often.
        let wait = if running { 1000 } else if shared.streaming.load(Ordering::SeqCst) { 3000 } else { 450 };
        let mut slept = 0;
        while slept < wait && !shared.wake.swap(false, Ordering::SeqCst) && !shared.stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(30));
            slept += 30;
        }
    }
}

/// The most of one text kept from a message: far more than is drawn (6000), and enough to copy.
const KEEP_CHARS: usize = 20_000;

/// What the window keeps of a message: an attachment's name and kind but not its bytes, and long tool output and
/// arguments cut down (pictures a tool returned are kept whole), so a long chat stays light to hold and to draw.
fn slim(m: &mut Value) {
    for file in m["files"].as_array_mut().into_iter().flatten() {
        if let Some(o) = file.as_object_mut() {
            o.remove("data");
        }
    }
    fn cut(value: &mut Value) {
        match value {
            Value::String(text) if text.len() > KEEP_CHARS => {
                let mut end = KEEP_CHARS;
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                let rest = text.len() - end;
                text.truncate(end);
                text.push_str(&format!("\n… ({rest} more bytes not kept by the window)"));
            }
            Value::Array(items) => items.iter_mut().for_each(cut),
            // A picture is drawn, and half of one can't be.
            Value::Object(map) if map.get("type").is_some_and(|t| t == "file") && map.get("mime").and_then(Value::as_str).is_some_and(|m| m.starts_with("image/")) => {}
            Value::Object(map) => map.values_mut().for_each(cut),
            _ => {}
        }
    }
    for part in m["content"].as_array_mut().into_iter().flatten() {
        if part["type"] == "tool" {
            cut(&mut part["state"]);
        }
    }
    cut(&mut m["output"]);
}

/// Follows one project's server events: streams the text of replies as it
/// is written, and wakes the poller when anything else changes.
fn stream(id: String, client: Client, shared: Arc<Shared>, tx: Sender<Msg>, ctx: egui::Context) {
    while !shared.stop.load(Ordering::SeqCst) {
        let result = client.events(|event| {
            shared.streaming.store(true, Ordering::SeqCst);
            let kind = event["type"].as_str().unwrap_or("");
            let data = &event["data"];
            let session = text(data, "sessionID");
            let current = *shared.session.lock().unwrap() == session;
            match kind {
                "session.text.delta" | "session.reasoning.delta" if current => {
                    let _ = tx.send(Msg::Delta {
                        id: id.clone(),
                        session,
                        message: text(data, "assistantMessageID"),
                        ordinal: data["ordinal"].as_u64().unwrap_or(0),
                        reasoning: kind == "session.reasoning.delta",
                        delta: text(data, "delta"),
                    });
                    // Words can come faster than they are worth drawing.
                    ctx.request_repaint_after(Duration::from_millis(33));
                }
                "session.text.delta" | "session.reasoning.delta" | "session.tool.input.delta" | "server.connected" => {}
                "session.usage.updated" | "session.created" | "session.deleted" | "session.renamed" | "session.updated" | "session.archived" => {
                    shared.sessions_changed.store(true, Ordering::SeqCst);
                    shared.wake.store(true, Ordering::SeqCst);
                }
                "model.updated" | "provider.updated" => {
                    shared.models_changed.store(true, Ordering::SeqCst);
                    shared.wake.store(true, Ordering::SeqCst);
                }
                k if k.starts_with("permission.") || current => shared.wake.store(true, Ordering::SeqCst),
                _ => {}
            }
        });
        shared.streaming.store(false, Ordering::SeqCst);
        if result.is_err() {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

impl Tab {
    fn new(id: &str, view: &ProjectView, tx: &Sender<Msg>, ctx: &egui::Context) -> Option<Tab> {
        let server = view.server.as_ref()?;
        let client = Client::new(server);
        let prefs = server.home.join("anoncode-gui.json");
        let saved: Value = std::fs::read(&prefs).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
        let model = match (saved["provider"].as_str(), saved["model"].as_str()) {
            (Some(p), Some(m)) => Some((p.to_string(), m.to_string())),
            _ => None,
        };
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            refresh: AtomicBool::new(false),
            wake: AtomicBool::new(false),
            sessions_changed: AtomicBool::new(false),
            models_changed: AtomicBool::new(false),
            streaming: AtomicBool::new(false),
            session: Mutex::new(text(&saved, "session")),
            tasks_open: AtomicBool::new(false),
        });
        let (id2, c, s, tx2, ctx2) = (id.to_string(), client.clone(), shared.clone(), tx.clone(), ctx.clone());
        std::thread::spawn(move || poll(id2, c, s, tx2, ctx2));
        let (id, c, s, tx, ctx) = (id.to_string(), client.clone(), shared.clone(), tx.clone(), ctx.clone());
        std::thread::spawn(move || stream(id, c, s, tx, ctx));
        Some(Tab {
            client,
            shared,
            sessions: Vec::new(),
            messages: Vec::new(),
            heights: Heights::default(),
            live: BTreeMap::new(),
            waiting: Vec::new(),
            permissions: Vec::new(),
            forms: Vec::new(),
            shells: Vec::new(),
            ended: Vec::new(),
            task: String::new(),
            suggestion: String::new(),
            suggested_for: String::new(),
            form_drafts: BTreeMap::new(),
            models: Vec::new(),
            integrations: Vec::new(),
            commands: Vec::new(),
            command_pick: 0,
            command_closed: None,
            model,
            composer: String::new(),
            kept: None,
            attachments: Vec::new(),
            notice: String::new(),
            below: 108.0,
            to_bottom: true,
            press_send: false,
            stop_asked: false,
            applied: saved["applied"].as_object().map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect()).unwrap_or_default(),
            reconciled: false,
            prefs,
        })
    }

    fn session(&self) -> String {
        self.shared.session.lock().unwrap().clone()
    }

    fn draft(&self) -> Draft {
        Draft { text: self.composer.clone(), files: self.attachments.clone() }
    }

    fn set_draft(&mut self, draft: Draft) {
        self.composer = draft.text;
        self.attachments = draft.files;
    }

    /// Puts back the message kept from before, once, then keeps the one in
    /// the box if it changed. An emptied box is always kept at once, so a
    /// sent message doesn't come back.
    fn keep_draft(&mut self, store: &Store, id: &str, due: bool) {
        let kept = match self.kept.take() {
            Some(kept) => kept,
            None => {
                let kept = Draft::load(store, id);
                self.set_draft(kept.clone().before(self.draft()));
                kept
            }
        };
        let same = kept.text == self.composer && kept.files == self.attachments;
        if same || !(due || (self.composer.is_empty() && self.attachments.is_empty())) {
            self.kept = Some(kept);
            return;
        }
        let draft = self.draft();
        if let Err(e) = draft.keep(store, id) {
            self.notice = format!("Your unsent message could not be saved, so keep a copy of it: {e}");
        }
        self.kept = Some(draft);
    }

    fn save_prefs(&self) {
        let (provider, model) = self.model.clone().unwrap_or_default();
        let _ = std::fs::write(&self.prefs, json!({ "provider": provider, "model": model, "session": self.session(), "applied": self.applied }).to_string());
    }

    fn select(&mut self, session: &str) {
        *self.shared.session.lock().unwrap() = session.to_string();
        self.shared.wake.store(true, Ordering::SeqCst);
        self.messages.clear();
        self.live.clear();
        self.waiting.clear();
        self.to_bottom = true;
        self.save_prefs();
    }

    /// The agent is in the middle of a turn in the chat on screen.
    fn working(&self) -> bool {
        self.messages.last().is_some_and(|m| m["type"] != "idle")
    }
}

/// Runs `work` against a project's agent server off the interface thread;
/// a failure shows as that project's notice.
fn request(tx: &Sender<Msg>, ctx: &egui::Context, id: &str, work: impl FnOnce() -> std::result::Result<(), String> + Send + 'static) {
    let (tx, ctx, id) = (tx.clone(), ctx.clone(), id.to_string());
    std::thread::spawn(move || {
        if let Err(text) = work() {
            let _ = tx.send(Msg::Notice { id, text });
            ctx.request_repaint();
        }
    });
}

/// A notch of the wheel moves the page 100 points, about as far as in a
/// browser. egui's own 40 is two lines, which makes a long chat sluggish.
/// Zooming goes by the same distance, so its speed is lowered to match.
fn wheel_speed(options: &mut egui::InputOptions) {
    options.scroll_zoom_speed *= options.line_scroll_speed / 100.0;
    options.line_scroll_speed = 100.0;
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, manager: Manager, control: Option<crate::control::Control>) -> App {
        cc.egui_ctx.add_plugin(Selected::default());
        // egui's small text (9) is hard to read, and much of a chat is in it.
        cc.egui_ctx.all_styles_mut(|style| {
            style.text_styles.insert(egui::TextStyle::Small, egui::FontId::proportional(11.5));
        });
        cc.egui_ctx.options_mut(|o| wheel_speed(&mut o.input_options));
        crate::spell::start(Vec::new());
        // A signal only sets QUIT, and an idle window draws no frame to see
        // it: wake the window so it closes (and locks everything).
        let waker = cc.egui_ctx.clone();
        std::thread::spawn(move || {
            while !QUIT.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(200));
            }
            waker.request_repaint();
        });
        let (tx, rx) = channel();
        let has_login = manager.has_login();
        let folders = manager.folders();
        let manager = Arc::new(Mutex::new(manager));
        // A controlled window unlocks with the passphrase it was given, and
        // answers its controller on a unix socket.
        let mut login_pass = String::new();
        let controlled = control.map(|c| {
            login_pass = c.passphrase.to_string();
            let lost = Arc::new(AtomicBool::new(false));
            let (m, t, x, l) = (manager.clone(), tx.clone(), cc.egui_ctx.clone(), lost.clone());
            let path = crate::control::discovery_path();
            if let Some(dir) = path.as_deref().and_then(std::path::Path::parent) {
                crate::control::sweep_stale(dir);
            }
            // No $XDG_RUNTIME_DIR: no private folder for the socket, so no control.
            let socket = path.as_deref().map(crate::control::socket_path).filter(|socket| match crate::control::serve(socket, c.token.clone(), move |r| control_request(&m, &t, &x, &l, r)) {
                Ok(()) => true,
                Err(e) => {
                    eprintln!("anoncode: no control socket: {e}");
                    false
                }
            });
            let (t, x) = (tx.clone(), cc.egui_ctx.clone());
            crate::control::watch_stdin(move || {
                let _ = t.send(Msg::ControlLost);
                x.request_repaint();
            });
            Controlled { title: c.title(), by: c.by.clone(), socket, path, lost }
        });
        let press_login = controlled.is_some();
        App {
            controlled,
            show_plugins: false,
            plugin_list: Vec::new(),
            plugin_path: String::new(),
            plugin_new: String::new(),
            plugin_note: String::new(),
            plugin_remove: None,
            plugins_changed: false,
            credits: BTreeMap::new(),
            credits_due: false,
            folders,
            manager,
            tx,
            rx,
            ctx: cc.egui_ctx.clone(),
            creating: false,
            projects: Vec::new(),
            selected: String::new(),
            has_login,
            logged_in: false,
            login_pass2: login_pass.clone(),
            login_pass,
            login_error: String::new(),
            login_busy: false,
            press_login,
            settings: Settings::default(),
            show_settings: false,
            started_with: None,
            last_input: std::time::Instant::now(),
            set_filter: String::new(),
            set_chosen: String::new(),
            set_key: String::new(),
            tabs: BTreeMap::new(),
            vault: None,
            kept_at: std::time::Instant::now(),
            busy: BTreeSet::new(),
            new_name: String::new(),
            new_error: String::new(),
            new_busy: false,
            pass: String::new(),
            pass_error: String::new(),
            status: String::new(),
            dialog: None,
            press_create: false,
            press_unlock: false,
            #[cfg(feature = "selftest")]
            script: selftest::Script::from_env(),
        }
    }

    /// Runs a project operation off the interface thread, then reports the
    /// new project list and the outcome.
    fn run(&mut self, id: &str, work: impl FnOnce(&mut Manager) -> Result<String> + Send + 'static) {
        self.busy.insert(id.to_string());
        let (manager, tx, ctx, id) = (self.manager.clone(), self.tx.clone(), self.ctx.clone(), id.to_string());
        std::thread::spawn(move || {
            let mut m = manager.lock().unwrap();
            let result = work(&mut m).map_err(|e| e.to_string());
            let _ = tx.send(Msg::Projects(m.list().unwrap_or_default()));
            let _ = tx.send(Msg::Done { id, result });
            ctx.request_repaint();
        });
    }

    /// Seals the shared settings, off the interface thread.
    fn save_settings(&self) {
        let (manager, settings) = (self.manager.clone(), self.settings.clone());
        std::thread::spawn(move || {
            let _ = manager.lock().unwrap().save_settings(&settings);
        });
    }

    /// Keeps the agent's list of providers, so Settings can show it before
    /// any project is open.
    fn remember_providers(&mut self, id: &str) {
        let Some(tab) = self.tabs.get(id) else { return };
        let known: Vec<(String, String)> = tab
            .integrations
            .iter()
            .filter(|i| i["methods"].as_array().is_some_and(|m| m.iter().any(|x| x["type"] == "key")))
            .map(|i| (text(i, "id"), text(i, "name")))
            .collect();
        if !known.is_empty() && known != self.settings.known {
            self.settings.known = known;
            self.save_settings();
        }
    }

    /// Makes a project's agent hold exactly the provider keys in Settings:
    /// gives it the ones it lacks or that changed, takes back the rest.
    fn reconcile(&mut self, id: &str) {
        let Some(tab) = self.tabs.get_mut(id) else { return };
        tab.reconciled = true;
        let wanted: Vec<(String, String, String)> = self.settings.providers.iter().map(|p| (p.id.clone(), p.key.clone(), crate::efs::sha256_hex(p.key.as_bytes())[..16].to_string())).collect();
        let connected: Vec<(String, Vec<String>)> = tab
            .integrations
            .iter()
            .map(|i| (text(i, "id"), i["connections"].as_array().into_iter().flatten().filter(|c| c["type"] == "credential").map(|c| text(c, "id")).collect::<Vec<_>>()))
            .filter(|(_, credentials)| !credentials.is_empty())
            .collect();
        let (client, shared, mut applied, tx, project) = (tab.client.clone(), tab.shared.clone(), tab.applied.clone(), self.tx.clone(), id.to_string());
        request(&self.tx, &self.ctx, id, move || {
            let mut problems = Vec::new();
            for (provider, credentials) in &connected {
                if !wanted.iter().any(|w| &w.0 == provider) {
                    for c in credentials {
                        let _ = client.disconnect(c);
                    }
                }
            }
            applied.retain(|provider, _| wanted.iter().any(|w| &w.0 == provider));
            for (provider, key, fingerprint) in &wanted {
                let held = connected.iter().find(|c| &c.0 == provider);
                if held.is_some() && applied.get(provider) == Some(fingerprint) {
                    continue;
                }
                for c in held.map(|h| h.1.as_slice()).unwrap_or_default() {
                    let _ = client.disconnect(c);
                }
                match client.connect_key(provider, key) {
                    Ok(()) => {
                        applied.insert(provider.clone(), fingerprint.clone());
                    }
                    Err(e) => problems.push(format!("Could not connect {provider}: {e}")),
                }
            }
            let _ = tx.send(Msg::Applied { id: project, applied });
            shared.refresh.store(true, Ordering::SeqCst);
            if problems.is_empty() {
                Ok(())
            } else {
                Err(problems.join("\n"))
            }
        });
    }

    /// After Settings changed: bring every open project's agent in line.
    fn settings_changed(&mut self) {
        self.save_settings();
        // The keys may have changed.
        self.credits.clear();
        for id in self.tabs.keys().cloned().collect::<Vec<_>>() {
            if self.tabs[&id].integrations.is_empty() {
                self.tabs.get_mut(&id).unwrap().reconciled = false;
            } else {
                self.reconcile(&id);
            }
        }
    }

    /// Keeps every project's unsent message in the app's vault, so closing,
    /// locking or a crash doesn't lose it: at most once a second while the
    /// person types, or right away with `now`.
    fn keep_drafts(&mut self, now: bool) {
        let Some(store) = &self.vault else { return };
        let due = now || self.kept_at.elapsed() >= Duration::from_secs(1);
        if due {
            self.kept_at = std::time::Instant::now();
        }
        for (id, tab) in &mut self.tabs {
            tab.keep_draft(store, id, due);
        }
    }

    /// Restarts every open project's agent with the current settings.
    fn reopen_all(&mut self) {
        self.keep_drafts(true);
        let ids: Vec<String> = self.tabs.keys().cloned().collect();
        for id in &ids {
            if let Some(tab) = self.tabs.remove(id) {
                tab.shared.stop.store(true, Ordering::SeqCst);
            }
            self.busy.insert(id.clone());
        }
        let wanted = self.settings.agent_part();
        self.started_with = Some(wanted);
        let (manager, tx, ctx) = (self.manager.clone(), self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let mut m = manager.lock().unwrap();
            let mut problems = Vec::new();
            for id in &ids {
                if let Err(e) = m.reopen(id) {
                    problems.push(format!("{id}: {e}"));
                }
            }
            let _ = tx.send(Msg::Projects(m.list().unwrap_or_default()));
            for id in ids {
                let _ = tx.send(Msg::Done { id, result: if problems.is_empty() { Ok("Reopened with the new settings.".into()) } else { Err(problems.join("\n")) } });
            }
            ctx.request_repaint();
        });
    }

    /// Kills and restarts one project's agent; its new server closes the
    /// stuck chat's turn as stopped instead of resuming it.
    fn force_stop(&mut self, id: &str, session: &str) {
        self.keep_drafts(true);
        if let Some(tab) = self.tabs.remove(id) {
            tab.shared.stop.store(true, Ordering::SeqCst);
        }
        self.busy.insert(id.to_string());
        let (manager, tx, ctx, id, session) = (self.manager.clone(), self.tx.clone(), self.ctx.clone(), id.to_string(), session.to_string());
        std::thread::spawn(move || {
            let mut m = manager.lock().unwrap();
            let result = m.force_stop(&id, &session).map(|()| "Force-stopped: the agent was restarted, and that turn won't start again by itself. Send a message to carry on.".to_string()).map_err(|e| format!("Could not force-stop: {e}"));
            let _ = tx.send(Msg::Projects(m.list().unwrap_or_default()));
            let _ = tx.send(Msg::Done { id, result });
            ctx.request_repaint();
        });
    }

    /// Locks everything and asks for the passphrase again.
    fn lock_app(&mut self) {
        let (manager, tx, ctx) = (self.manager.clone(), self.tx.clone(), self.ctx.clone());
        for tab in self.tabs.values() {
            tab.shared.stop.store(true, Ordering::SeqCst);
        }
        std::thread::spawn(move || {
            manager.lock().unwrap().logout();
            let _ = tx.send(Msg::LoggedOut);
            ctx.request_repaint();
        });
    }

    /// Opens a project whose secret the app's vault holds.
    fn open_project(&mut self, id: &str) {
        let target = id.to_string();
        self.run(id, move |m| m.open(&target).map(|()| String::new()));
    }

    /// Takes in what the background threads sent. Whether a chat now needs the person.
    fn take_messages(&mut self) -> bool {
        let mut call = false;
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Projects(list) => {
                    self.keep_drafts(true);
                    self.projects = list;
                    if !self.projects.iter().any(|p| p.open) {
                        self.started_with = None;
                    } else if self.started_with.is_none() {
                        self.started_with = Some(self.settings.agent_part());
                    }
                    for p in &self.projects {
                        if p.open && !self.tabs.contains_key(&p.id) {
                            if let Some(mut tab) = Tab::new(&p.id, p, &self.tx, &self.ctx) {
                                if tab.model.is_none() {
                                    tab.model = self.settings.model.clone();
                                }
                                self.tabs.insert(p.id.clone(), tab);
                            }
                        }
                    }
                    let open: BTreeSet<&str> = self.projects.iter().filter(|p| p.open).map(|p| p.id.as_str()).collect();
                    self.tabs.retain(|id, tab| {
                        let keep = open.contains(id.as_str());
                        if !keep {
                            tab.shared.stop.store(true, Ordering::SeqCst);
                        }
                        keep
                    });
                    if !self.projects.iter().any(|p| p.id == self.selected) {
                        self.selected = self.projects.first().map(|p| p.id.clone()).unwrap_or_default();
                    }
                    if self.projects.is_empty() && self.logged_in {
                        self.creating = true;
                    }
                    if let Some(c) = self.controlled.as_ref().filter(|_| self.logged_in) {
                        c.publish(&self.projects);
                    }
                }
                Msg::Select(id) => {
                    self.selected = id;
                    self.creating = false;
                }
                Msg::ControlLost => {
                    if let Some(c) = &self.controlled {
                        c.lost.store(true, Ordering::SeqCst);
                        for path in c.path.iter().chain(c.socket.iter()) {
                            crate::control::unpublish(path);
                        }
                    }
                }
                Msg::Done { id, result } => {
                    self.busy.remove(&id);
                    self.status = result.unwrap_or_else(|e| e);
                }
                Msg::Created(result) => {
                    self.new_busy = false;
                    match result {
                        Ok(id) => {
                            self.selected = id;
                            self.creating = false;
                            self.new_name.clear();
                            self.new_error.clear();
                        }
                        Err(e) => self.new_error = e,
                    }
                }
                Msg::LoggedIn(result) => {
                    self.login_busy = false;
                    match result {
                        Ok((settings, vault)) => {
                            self.vault = Some(vault);
                            self.settings = settings;
                            crate::spell::set_own(&self.settings.own_words);
                            self.logged_in = true;
                            self.has_login = true;
                            self.login_error.clear();
                            self.creating = self.projects.is_empty();
                            // The ready signal: written even with no project open.
                            if let Some(c) = &self.controlled {
                                c.publish(&self.projects);
                            }
                        }
                        Err(e) => self.login_error = e,
                    }
                }
                Msg::LoggedOut => {
                    self.keep_drafts(true);
                    self.vault = None;
                    for tab in self.tabs.values() {
                        tab.shared.stop.store(true, Ordering::SeqCst);
                    }
                    self.tabs.clear();
                    self.projects.clear();
                    self.settings = Settings::default();
                    self.logged_in = false;
                    self.show_settings = false;
                    self.dialog = None;
                    self.busy.clear();
                }
                Msg::Applied { id, applied } => {
                    if let Some(tab) = self.tabs.get_mut(&id) {
                        tab.applied = applied;
                        tab.save_prefs();
                    }
                }
                Msg::Unlocked { id, error } => {
                    self.busy.remove(&id);
                    if id == self.selected {
                        self.pass_error = error.unwrap_or_default();
                    }
                }
                Msg::Sessions { id, list } => {
                    if let Some(tab) = self.tabs.get_mut(&id) {
                        let current = tab.session();
                        // A remembered chat that no longer exists gives way to the newest one.
                        if !list.iter().any(|s| s["id"] == current.as_str()) {
                            let newest = list.first().map(|s| text(s, "id")).unwrap_or_default();
                            if newest != current {
                                tab.select(&newest);
                            }
                        }
                        tab.sessions = list;
                    }
                }
                Msg::Messages { id, session, list } => {
                    if let Some(tab) = self.tabs.get_mut(&id) {
                        if tab.session() == session {
                            let was_working = tab.working();
                            tab.heights.keep_same(&tab.messages, &list);
                            tab.messages = list;
                            // It finished: not a chat just opened, nor one that only waits for something.
                            self.credits_due |= was_working && !tab.working();
                            let waits = paused(&tab.messages) || promises_later(&last_reply(&tab.messages));
                            if was_working && !tab.working() && !waits {
                                call = true;
                            }
                            // Streamed text gives way to the stored text once there is some.
                            let stored = |message: &str, ordinal: u64| {
                                tab.messages.iter().find(|m| m["id"] == message).and_then(|m| m["content"].get(ordinal as usize)).and_then(|p| p["text"].as_str()).is_some_and(|t| !t.is_empty())
                            };
                            let working = tab.working();
                            tab.live.retain(|(message, ordinal), _| working && !stored(message, *ordinal));
                        }
                    }
                }
                Msg::Waiting { id, session, list } => {
                    if let Some(tab) = self.tabs.get_mut(&id) {
                        if tab.session() == session {
                            tab.waiting = list;
                        }
                    }
                }
                Msg::Delta { id, session, message, ordinal, reasoning, delta } => {
                    if let Some(tab) = self.tabs.get_mut(&id) {
                        if tab.session() == session {
                            #[cfg(feature = "selftest")]
                            if !tab.live.contains_key(&(message.clone(), ordinal)) {
                                eprintln!("selftest: streaming {} part {ordinal} of {message}", if reasoning { "thinking" } else { "text" });
                            }
                            tab.live.entry((message, ordinal)).or_insert_with(|| (reasoning, String::new())).1.push_str(&delta);
                        }
                    }
                }
                Msg::Credits { provider, credits } => {
                    // Kept when one ask fails: the last known amount is close.
                    let known = self.credits.entry(provider).or_insert((std::time::Instant::now(), None));
                    known.1 = credits.or(known.1.take());
                }
                Msg::Permissions { id, list } => {
                    if let Some(tab) = self.tabs.get_mut(&id) {
                        call |= list.len() > tab.permissions.len();
                        tab.permissions = list;
                    }
                }
                Msg::Shells { id, list, ended } => {
                    if let Some(tab) = self.tabs.get_mut(&id) {
                        tab.ended = ended;
                        tab.shells = list;
                    }
                }
                Msg::Forms { id, list } => {
                    if let Some(tab) = self.tabs.get_mut(&id) {
                        let open: BTreeSet<String> = list.iter().map(|f| text(f, "id")).collect();
                        tab.form_drafts.retain(|form, _| open.contains(form));
                        call |= list.len() > tab.forms.len();
                        tab.forms = list;
                    }
                }
                Msg::Models { id, list } => {
                    let default = self.settings.model.clone();
                    if let Some(tab) = self.tabs.get_mut(&id) {
                        tab.models = list.into_iter().filter(|m| m["type"].as_str().unwrap_or("chat") == "chat").collect();
                        let known = |m: &(String, String)| tab.models.iter().any(|x| x["providerID"] == m.0.as_str() && x["id"] == m.1.as_str());
                        // An empty list only means the agent has no provider key yet: keep the choice.
                        if !tab.models.is_empty() && tab.model.as_ref().is_some_and(|m| !known(m)) {
                            tab.model = None;
                        }
                        if tab.model.is_none() && default.as_ref().is_some_and(known) {
                            tab.model = default;
                            tab.save_prefs();
                        }
                    }
                }
                Msg::Integrations { id, list } => {
                    let mut ready = false;
                    if let Some(tab) = self.tabs.get_mut(&id) {
                        ready = !list.is_empty() && !tab.reconciled;
                        tab.integrations = list;
                    }
                    if ready {
                        self.remember_providers(&id);
                        self.reconcile(&id);
                    }
                }
                Msg::Suggestion { id, key, text } => {
                    if let Some(tab) = self.tabs.get_mut(&id) {
                        if tab.suggested_for == key {
                            tab.suggestion = text;
                        }
                    }
                }
                Msg::Commands { id, mut list } => {
                    if let Some(tab) = self.tabs.get_mut(&id) {
                        list.sort();
                        tab.commands = list;
                    }
                }
                Msg::Started { id, session } => {
                    if let Some(tab) = self.tabs.get_mut(&id) {
                        tab.select(&session);
                        tab.shared.refresh.store(true, Ordering::SeqCst);
                    }
                }
                Msg::Picked { id, folder, paths } => match (folder, paths) {
                    (false, Some(paths)) => {
                        if let Some(tab) = self.tabs.get_mut(&id) {
                            for p in paths {
                                if !tab.attachments.contains(&p) {
                                    tab.attachments.push(p);
                                }
                            }
                        }
                    }
                    // No file chooser on this system: the one built in.
                    (false, None) => {
                        if let Some(tab) = self.tabs.get(&id) {
                            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| tab.client.host_dir().to_path_buf());
                            self.dialog = Some(attach_dialog(&id, home));
                        }
                    }
                    (true, Some(paths)) => {
                        if let (Some(chosen), Some(Dialog::Export { dir, .. } | Dialog::Import { dir, .. })) = (paths.into_iter().next(), self.dialog.as_mut()) {
                            *dir = chosen.to_string_lossy().into_owned();
                        }
                    }
                    (true, None) => {
                        if let Some(tab) = self.tabs.get_mut(&id) {
                            tab.notice = "No file chooser was found (zenity or kdialog). Type the folder's path instead.".into();
                        }
                    }
                },
                Msg::Unsent { id, draft, error } => {
                    let Some(tab) = self.tabs.get_mut(&id) else {
                        // Its project was closed meanwhile: kept for when it is opened again.
                        if let Some(store) = &self.vault {
                            let _ = draft.before(Draft::load(store, &id)).keep(store, &id);
                        }
                        continue;
                    };
                    tab.set_draft(draft.before(tab.draft()));
                    tab.notice = format!("Not sent, so your message is back in the box: {error}");
                }
                Msg::Notice { id, text } => {
                    #[cfg(feature = "selftest")]
                    eprintln!("selftest: notice: {text}");
                    if let Some(tab) = self.tabs.get_mut(&id) {
                        tab.notice = text;
                    }
                }
                Msg::ForceStop { id, session } => self.force_stop(&id, &session),
            }
        }
        call
    }

    fn tab_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("AnonCode").strong().weak());
            ui.separator();
            let mut select = None;
            for p in &self.projects {
                // A closed project's name is dimmed (the default font has no
                // lock symbol); one being opened or closed gets an ellipsis.
                let name = clip(&p.name, 28);
                let label = if self.busy.contains(&p.id) {
                    RichText::new(format!("{name} …"))
                } else if p.open {
                    RichText::new(name)
                } else {
                    RichText::new(name).weak().italics()
                };
                let r = ui
                    .selectable_label(!self.creating && p.id == self.selected, label)
                    .on_hover_text(format!("{} ({}). Double-click to rename, right-click for more.", p.name, if p.open { "unlocked" } else { "locked" }));
                if r.clicked() {
                    select = Some(p.id.clone());
                }
                if r.double_clicked() {
                    self.dialog = Some(Dialog::Rename { id: p.id.clone(), name: p.name.clone() });
                }
                r.context_menu(|ui| {
                    if ui.button("Rename…").clicked() {
                        self.dialog = Some(Dialog::Rename { id: p.id.clone(), name: p.name.clone() });
                        ui.close();
                    }
                    if ui.button("Delete…").clicked() {
                        self.dialog = Some(Dialog::Delete { id: p.id.clone(), name: p.name.clone(), typed: String::new() });
                        ui.close();
                    }
                });
            }
            if let Some(id) = select {
                let closed = self.projects.iter().any(|p| p.id == id && p.known && !p.open) && !self.busy.contains(&id);
                self.selected = id.clone();
                self.creating = false;
                self.pass.zeroize();
                self.pass_error.clear();
                if closed {
                    self.open_project(&id);
                }
            }
            if ui.selectable_label(self.creating, " + ").on_hover_text("New project").clicked() {
                self.creating = true;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.settings_button(ui);
                if ui.selectable_label(self.show_plugins, "Plugins").on_hover_text("See, turn off, import, export and make plugins").clicked() {
                    self.show_plugins = !self.show_plugins;
                    self.plugin_list = crate::plugins::list(&self.folders.0, &self.folders.1);
                }
                ui.separator();
                let id = self.selected.clone();
                if !self.creating && self.tabs.contains_key(&id) {
                    let idle = !self.busy.contains(&id);
                    if ui.add_enabled(idle, egui::Button::new("Lock")).on_hover_text("Seal everything, stop the agent and wipe the plaintext copy").clicked() {
                        let target = id.clone();
                        self.run(&id, move |m| m.lock(&target).map(|()| "Locked.".to_string()));
                    }
                    if ui.add_enabled(idle, egui::Button::new("Export")).on_hover_text("Decrypt this project's files to a folder").clicked() {
                        self.dialog = Some(Dialog::Export { id: id.clone(), dir: "~/".into() });
                    }
                    if ui.add_enabled(idle, egui::Button::new("Import")).on_hover_text("Copy a folder into this project").clicked() {
                        self.dialog = Some(Dialog::Import { id: id.clone(), dir: "~/".into() });
                    }
                    if ui.add_enabled(idle, egui::Button::new("Save to vault")).on_hover_text("Seal the project's current files and chats now").clicked() {
                        let target = id.clone();
                        self.run(&id, move |m| {
                            let s = m.seal(&target)?;
                            let left = if s.skipped.is_empty() { String::new() } else { format!(", {} left out (too large or unreadable)", s.skipped.len()) };
                            Ok(format!("Saved to vault: {} files changed, {} removed{left}.", s.changed, s.deleted))
                        });
                    }
                }
                ui.label(RichText::new(clip(&self.status, 90)).weak());
            });
        });
        ui.separator();
    }

    /// The far end of the tab bar: Settings, for the whole app.
    fn settings_button(&mut self, ui: &mut Ui) {
        if ui.selectable_label(self.show_settings, "Settings").on_hover_text("Provider keys and the lock, for every project").clicked() {
            self.show_settings = !self.show_settings;
        }
    }

    fn create_form(&mut self, ui: &mut Ui) {
        ui.vertical_centered(|ui| {
            ui.set_max_width(380.0);
            ui.add_space(60.0);
            ui.heading("New project");
            ui.label(RichText::new("A project is its own encrypted vault. It opens with your AnonCode passphrase; there is nothing else to remember.").weak());
            ui.add_space(8.0);
            let field = ui.add(TextEdit::singleline(&mut self.new_name).hint_text("Name (shown on the tab, not encrypted)").desired_width(f32::INFINITY));
            edit_menu(&field, &mut self.new_name, false);
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if !self.new_busy && self.new_name.is_empty() {
                focus_once(&field);
            }
            if !self.new_error.is_empty() {
                ui.colored_label(ui.visuals().error_fg_color, &self.new_error);
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let go = ui.add_enabled(!self.new_busy, egui::Button::new(if self.new_busy { "Creating…" } else { "Create" })).clicked();
                if !self.projects.is_empty() && ui.button("Cancel").clicked() {
                    self.creating = false;
                }
                if (go || enter || std::mem::take(&mut self.press_create)) && !self.new_busy {
                    self.new_busy = true;
                    self.new_error.clear();
                    let (manager, tx, ctx, name) = (self.manager.clone(), self.tx.clone(), self.ctx.clone(), self.new_name.clone());
                    std::thread::spawn(move || {
                        let mut m = manager.lock().unwrap();
                        let result = m.create(&name).map_err(|e| e.to_string());
                        let _ = tx.send(Msg::Projects(m.list().unwrap_or_default()));
                        let _ = tx.send(Msg::Created(result));
                        ctx.request_repaint();
                    });
                }
            });
        });
    }

    /// The first screen: set the app's passphrase, or give it.
    fn login_form(&mut self, ui: &mut Ui) {
        ui.vertical_centered(|ui| {
            ui.set_max_width(380.0);
            ui.add_space(110.0);
            ui.heading("AnonCode");
            ui.label(RichText::new(if self.has_login {
                "Everything is encrypted. Enter your passphrase to open it."
            } else {
                "Choose a passphrase. It unlocks every project, your provider keys and your settings. There is no recovery: if it is lost, everything is."
            }).weak());
            ui.add_space(8.0);
            let first = ui.add_enabled(!self.login_busy, TextEdit::singleline(&mut self.login_pass).password(true).hint_text("Passphrase").desired_width(f32::INFINITY));
            edit_menu(&first, &mut self.login_pass, true);
            let mut enter = first.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && self.has_login;
            if !self.has_login {
                let again = ui.add_enabled(!self.login_busy, TextEdit::singleline(&mut self.login_pass2).password(true).hint_text("Passphrase again").desired_width(f32::INFINITY));
                edit_menu(&again, &mut self.login_pass2, true);
                enter = again.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            } else if !self.login_busy && self.login_pass.is_empty() {
                focus_once(&first);
            }
            if !self.login_error.is_empty() {
                ui.colored_label(ui.visuals().error_fg_color, &self.login_error);
            }
            ui.add_space(6.0);
            let label = match (self.login_busy, self.has_login) {
                (true, _) => "Opening…",
                (false, true) => "Unlock",
                (false, false) => "Set passphrase",
            };
            let go = ui.add_enabled(!self.login_busy, egui::Button::new(label)).clicked();
            if (go || enter || std::mem::take(&mut self.press_login)) && !self.login_busy && !self.login_pass.is_empty() {
                if !self.has_login && self.login_pass.chars().count() < 8 {
                    self.login_error = "Use a passphrase of at least 8 characters.".into();
                } else if !self.has_login && self.login_pass != self.login_pass2 {
                    self.login_error = "The two passphrases don't match.".into();
                } else {
                    self.login_busy = true;
                    self.login_error.clear();
                    let (manager, tx, ctx, setup) = (self.manager.clone(), self.tx.clone(), self.ctx.clone(), !self.has_login);
                    let mut pass = std::mem::take(&mut self.login_pass);
                    self.login_pass2.zeroize();
                    std::thread::spawn(move || {
                        let mut m = manager.lock().unwrap();
                        let result = if setup { m.setup(&pass) } else { m.login(&pass) };
                        pass.zeroize();
                        let result = result.and_then(|()| Ok((m.settings()?, m.vault()?))).map_err(|e| match e {
                            crate::Error::WrongPassphrase => "Wrong passphrase.".to_string(),
                            other => other.to_string(),
                        });
                        if result.is_ok() {
                            let _ = tx.send(Msg::Projects(m.list().unwrap_or_default()));
                        }
                        let _ = tx.send(Msg::LoggedIn(result));
                        ctx.request_repaint();
                    });
                }
            }
        });
    }

    /// Settings for the whole app, apart from any project.
    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let mut open = true;
        let mut changed = false;
        let mut logout = false;
        let mut reopen = false;
        // On a small screen the settings are taller than the window: they scroll inside it, so every part can be reached.
        let room = (ctx.content_rect().height() - 120.0).max(160.0);
        egui::Window::new("Settings").open(&mut open).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, -20.0]).show(ctx, |ui| {
          ScrollArea::vertical().id_salt("settings_scroll").max_height(room).auto_shrink([false, true]).show(ui, |ui| {
            ui.set_width(460.0);
            ui.strong("Model providers");
            ui.label(RichText::new("Add a provider's API key once. It is sealed in AnonCode's vault and used by every project.").weak());
            ui.add_space(4.0);
            let mut remove = None;
            for (i, p) in self.settings.providers.iter().enumerate() {
                ui.horizontal(|ui| {
                    let name = self.settings.known.iter().find(|k| k.0 == p.id).map(|k| k.1.clone()).unwrap_or_else(|| p.id.clone());
                    let tail: String = p.key.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
                    ui.label(format!("{name}   key ending {tail}"));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("Remove").clicked() {
                            remove = Some(i);
                        }
                    });
                });
            }
            if self.settings.providers.is_empty() {
                ui.label(RichText::new("None yet. Without one there are no models to choose.").weak());
            }
            if let Some(i) = remove {
                self.settings.providers.remove(i).key.zeroize();
                changed = true;
            }
            ui.separator();
            ui.label("Add a provider");
            let field = ui.add(TextEdit::singleline(&mut self.set_filter).hint_text("Search, or type a provider id (venice, openrouter, ollama…)").desired_width(f32::INFINITY));
            edit_menu(&field, &mut self.set_filter, false);
            let needle = self.set_filter.trim().to_lowercase();
            // Until an agent has run once, only a short list is known.
            let builtin = [("venice", "Venice AI"), ("arliai", "Arli AI"), ("openrouter", "OpenRouter"), ("openai", "OpenAI"), ("groq", "Groq"), ("deepseek", "DeepSeek"), ("mistral", "Mistral"), ("xai", "xAI")];
            let mut known: Vec<(String, String)> = if self.settings.known.is_empty() { builtin.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect() } else { self.settings.known.clone() };
            // The common ones first, then the rest by name.
            let first = ["venice", "arliai", "openrouter", "anthropic", "openai", "google", "deepseek", "groq", "mistral", "xai", "ollama", "lmstudio"];
            known.sort_by_key(|(id, name)| (first.iter().position(|f| f == id).unwrap_or(first.len()), name.to_lowercase()));
            ScrollArea::vertical().max_height(170.0).auto_shrink([false, true]).show(ui, |ui| {
                for (id, name) in known.iter().filter(|(id, name)| needle.is_empty() || id.contains(&needle) || name.to_lowercase().contains(&needle)) {
                    if ui.selectable_label(self.set_chosen == *id, name).clicked() {
                        self.set_chosen = id.clone();
                    }
                }
                if !needle.is_empty() && !known.iter().any(|(id, _)| *id == needle) && ui.selectable_label(self.set_chosen == needle, format!("Use the id \"{needle}\"")).clicked() {
                    self.set_chosen = needle.clone();
                }
            });
            if !self.set_chosen.is_empty() {
                ui.add_space(4.0);
                ui.label(format!("API key for {}:", self.set_chosen));
                let field = ui.add(TextEdit::singleline(&mut self.set_key).password(true).hint_text("Paste the key (Ctrl+V)").desired_width(f32::INFINITY));
                edit_menu(&field, &mut self.set_key, true);
                if ui.add_enabled(!self.set_key.trim().is_empty(), egui::Button::new("Save key")).clicked() {
                    let key = std::mem::take(&mut self.set_key).trim().to_string();
                    let id = std::mem::take(&mut self.set_chosen);
                    self.settings.providers.retain(|p| p.id != id);
                    self.settings.providers.push(Provider { id, key });
                    self.set_filter.clear();
                    changed = true;
                }
            }
            ui.separator();
            ui.strong("The agent");
            let before = self.settings.agent_part();
            ui.checkbox(&mut self.settings.sandbox, "Run the agent in a sandbox (bubblewrap)")
                .on_hover_text("It sees only the project and its own data, never your home folder, and starts with none of your environment. Turn off only if a tool you need can't work inside it.");
            if !self.settings.sandbox {
                ui.colored_label(ui.visuals().warn_fg_color, "Without the sandbox the agent can read and change everything your account can.");
            }
            ui.horizontal(|ui| {
                ui.label("Fetching web pages:");
                for (label, value) in [("Off", Access::Off), ("Ask each time", Access::Ask), ("Allowed", Access::Allow)] {
                    ui.radio_value(&mut self.settings.web_fetch, value, label);
                }
            });
            ui.horizontal(|ui| {
                ui.label("Searching the web:");
                for (label, value) in [("Off", Access::Off), ("Ask each time", Access::Ask), ("Allowed", Access::Allow)] {
                    ui.radio_value(&mut self.settings.web_search, value, label);
                }
            })
            .response
            .on_hover_text("Uses Exa's free web search: no key needed, but each search query is sent to Exa.");
            ui.horizontal(|ui| {
                ui.label("Commands and file changes:");
                ui.radio_value(&mut self.settings.approvals, Approvals::Auto, "Just do them");
                ui.radio_value(&mut self.settings.approvals, Approvals::Ask, "Ask me first");
            });
            ui.checkbox(&mut self.settings.focus, "FOCUS: leave out old, low-value parts of long chats")
                .on_hover_text("Nothing is summarised or changed in the chat; old tool output is simply not sent again. Your messages, errors and recent work always stay.");
            ui.add_enabled_ui(self.settings.focus, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Start when a chat fills");
                    ui.add(egui::Slider::new(&mut self.settings.focus_share, 30..=90).suffix("%"));
                    ui.label("of the model's context");
                });
                ui.horizontal(|ui| {
                    ui.label("Decides with:");
                    ui.radio_value(&mut self.settings.focus_draft, FocusDraft::Model, "the chat's model")
                        .on_hover_text("The FOCUS paper's method: the model drafts plans of the next steps, each citing the parts of the chat it needs, then reviews what would be left out. A few extra model calls each time a chat is compressed.");
                    ui.radio_value(&mut self.settings.focus_draft, FocusDraft::Quick, "a quick offline guess")
                        .on_hover_text("Word overlap with your request, recency and errors. No extra calls, less precise.");
                });
                ui.add_enabled_ui(self.settings.focus_draft == FocusDraft::Model, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Plans drafted each time");
                        ui.add(egui::Slider::new(&mut self.settings.focus_rollouts, 1..=5));
                    });
                });
            });
            ui.horizontal(|ui| {
                ui.label("Context:");
                ui.radio_value(&mut self.settings.context_mode, ContextMode::Auto, "auto")
                    .on_hover_text("Local for providers on this machine (Ollama, LM Studio, llama.cpp, vLLM) or a context under 64k tokens, cloud otherwise.");
                ui.radio_value(&mut self.settings.context_mode, ContextMode::Local, "local")
                    .on_hover_text("Keeps the last 4 outputs of tools that can simply be run again (read, grep, glob, web fetch) and clips long ones. For small local models.");
                ui.radio_value(&mut self.settings.context_mode, ContextMode::Cloud, "cloud")
                    .on_hover_text("Keeps the last 12 such outputs whole.");
            });
            ui.horizontal(|ui| {
                ui.label("Lessons:");
                ui.radio_value(&mut self.settings.lessons, LessonMode::Off, "off").on_hover_text("No lessons are kept.");
                ui.radio_value(&mut self.settings.lessons, LessonMode::Shadow, "keep, don't send")
                    .on_hover_text("When a loop finishes, lessons backed by a tool result are kept. /lessons shows them; the model never sees them.");
                ui.radio_value(&mut self.settings.lessons, LessonMode::Use, "keep and send")
                    .on_hover_text("Lessons that match the task are sent with each request as reference notes, and the agent can search them.");
            });
            egui::CollapsingHeader::new("Instructions for every chat").id_salt("instructions").show(ui, |ui| {
                ui.label(RichText::new("Sent with every request, in every project. /prompt <text> adds instructions for one chat.").weak());
                let mut text = self.settings.instructions_text().to_string();
                if ui.add(TextEdit::multiline(&mut text).desired_rows(8).desired_width(f32::INFINITY).code_editor()).changed() {
                    self.settings.instructions = if text == crate::plugins::DEFAULT_INSTRUCTIONS { None } else { Some(text) };
                }
                if self.settings.instructions.is_some() && ui.small_button("Back to AnonCode's default").clicked() {
                    self.settings.instructions = None;
                }
            });
            ui.checkbox(&mut self.settings.share_downloads, "Let the agent use my Downloads folder")
                .on_hover_text("Your own Downloads folder is the agent's ~/Downloads, so what it downloads lands there. Off: the agent only sees its own folders, and downloads stay inside the project.");
            ui.checkbox(&mut self.settings.spellcheck, "Check spelling in the message box")
                .on_hover_text("Misspelled words are underlined in red. Right-click one to pick the spelling you meant, or add the word to the dictionary. Code in backticks, paths, links and names like HashMap are skipped.");
            ui.checkbox(&mut self.settings.call_me, "Flag the window in the taskbar when a chat needs me")
                .on_hover_text("When a chat finishes its turn, or asks you something, while you are in another window. Not when it has only paused to wait for something.");
            ui.checkbox(&mut self.settings.show_credits, "Show credits left and what the chat has cost")
                .on_hover_text("Above the chat. Venice, DeepSeek and OpenRouter say what is left; AnonCode asks the one the chat uses, with your key, when you open a chat, about once a minute while the agent works, and every ten minutes while you use the window. It costs nothing.");
            ui.horizontal(|ui| {
                let mut dollars = self.settings.spend_limit_cents as f64 / 100.0;
                ui.label("Ask before a chat costs more than");
                if ui.add(egui::DragValue::new(&mut dollars).range(0.0..=1000.0).speed(0.05).prefix("$").fixed_decimals(2)).changed() {
                    self.settings.spend_limit_cents = (dollars * 100.0).round() as u32;
                }
                ui.label(RichText::new(if self.settings.spend_limit_cents == 0 { "(no limit)" } else { "(0: no limit)" }).weak());
            })
            .response
            .on_hover_text("The chat stops spending there and asks whether to go on. Helper agents and reviewers count. It goes by the model's listed prices, so a model without any is not limited.");
            ui.checkbox(&mut self.settings.suggest_next, "Suggest what to say next")
                .on_hover_text("After each turn the chat's model guesses your next message. It shows grey in the empty message box; press Tab to use it. Each guess is one short extra request to the model.");
            ui.checkbox(&mut self.settings.tool_cache, "Keep build caches between sessions (sealed)")
                .on_hover_text("cargo's registry, npm, bun, pip and Go caches and downloaded tools are kept on disk with each project and sealed when it locks, so big builds don't start from nothing each time. Off: they live in memory and are gone when the project locks.");
            if self.settings.agent_part() != before {
                changed = true;
            }
            if self.started_with.is_some_and(|s| s != self.settings.agent_part()) {
                ui.horizontal(|ui| {
                    ui.colored_label(ui.visuals().warn_fg_color, "Open projects still use the old settings.");
                    if ui.button("Reopen them now").on_hover_text("Each open project is saved to its vault and its agent restarted").clicked() {
                        reopen = true;
                    }
                });
            }
            ui.separator();
            ui.strong("Lock");
            ui.horizontal(|ui| {
                ui.label("Lock AnonCode after");
                let mut minutes = self.settings.auto_lock_minutes;
                egui::ComboBox::from_id_salt("autolock").selected_text(if minutes == 0 { "never".to_string() } else { format!("{minutes} minutes idle") }).show_ui(ui, |ui| {
                    for m in [0u32, 5, 15, 30, 60] {
                        ui.selectable_value(&mut minutes, m, if m == 0 { "never".to_string() } else { format!("{m} minutes idle") });
                    }
                });
                if minutes != self.settings.auto_lock_minutes {
                    self.settings.auto_lock_minutes = minutes;
                    changed = true;
                }
            });
            ui.horizontal(|ui| {
                if ui.button("Lock AnonCode").on_hover_text("Seal and close every project and ask for the passphrase again").clicked() {
                    logout = true;
                }
                ui.label(RichText::new("Closing the window does the same.").weak());
            });
          });
        });
        if changed {
            self.settings_changed();
        }
        if reopen {
            self.reopen_all();
        }
        if logout {
            self.lock_app();
        }
        if !open || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.show_settings = false;
        }
    }

    fn plugins_window(&mut self, ctx: &egui::Context) {
        if !self.show_plugins {
            return;
        }
        let (root, base) = self.folders.clone();
        let mut open = true;
        let mut changed = false;
        let mut reopen = false;
        let mut refresh = false;
        let room = (ctx.content_rect().height() - 120.0).max(160.0);
        egui::Window::new("Plugins").open(&mut open).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, -20.0]).show(ctx, |ui| {
          ScrollArea::vertical().id_salt("plugins_scroll").max_height(room).auto_shrink([false, true]).show(ui, |ui| {
            ui.set_width(520.0);
            ui.label(RichText::new("Plugins run inside the agent, with the agent's access. Turning one off or adding one takes effect when projects are reopened.").weak());
            ui.add_space(4.0);
            for plugin in self.plugin_list.clone() {
                ui.horizontal(|ui| {
                    let mut on = !self.settings.disabled_plugins.contains(&plugin.name);
                    if ui.checkbox(&mut on, RichText::new(&plugin.name).strong()).changed() {
                        self.settings.disabled_plugins.retain(|n| n != &plugin.name);
                        if !on {
                            self.settings.disabled_plugins.push(plugin.name.clone());
                        }
                        changed = true;
                    }
                    ui.label(RichText::new(if plugin.builtin { "AnonCode" } else { "yours" }).small().weak());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if !plugin.builtin {
                            if self.plugin_remove.as_deref() == Some(plugin.name.as_str()) {
                                if ui.small_button("Really remove").clicked() {
                                    self.plugin_note = match crate::plugins::remove(&base, &plugin.name) {
                                        Ok(()) => format!("Removed {}.", plugin.name),
                                        Err(e) => format!("Could not remove it: {e}"),
                                    };
                                    self.plugin_remove = None;
                                    self.plugins_changed = true;
                                    refresh = true;
                                }
                            } else if ui.small_button("Remove").clicked() {
                                self.plugin_remove = Some(plugin.name.clone());
                            }
                        }
                        if ui.small_button("Export").on_hover_text("Pack it into one file in Downloads, to share").clicked() {
                            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
                            let dest = if home.join("Downloads").is_dir() { home.join("Downloads") } else { home };
                            self.plugin_note = match crate::plugins::export(&plugin, &dest) {
                                Ok(file) => format!("Exported to {}", file.display()),
                                Err(e) => format!("Could not export it: {e}"),
                            };
                        }
                        if ui.small_button("Folder").on_hover_text("Open its folder to read or edit it").clicked() {
                            let _ = std::process::Command::new("xdg-open").arg(&plugin.dir).spawn();
                        }
                    });
                });
                if !plugin.description.is_empty() {
                    ui.label(RichText::new(&plugin.description).weak().small());
                }
            }
            ui.separator();
            ui.label("Import a plugin: a folder, or a file someone exported. You can also drop it on this window.");
            ui.horizontal(|ui| {
                let field = ui.add(TextEdit::singleline(&mut self.plugin_path).hint_text("Path to the folder or .anoncode-plugin.tar.gz file").desired_width(380.0));
                edit_menu(&field, &mut self.plugin_path, false);
                if ui.add_enabled(!self.plugin_path.trim().is_empty(), egui::Button::new("Import")).clicked() {
                    let path = PathBuf::from(self.plugin_path.trim());
                    self.plugin_note = match crate::plugins::import(&root, &base, &path) {
                        Ok(name) => {
                            self.plugin_path.clear();
                            self.plugins_changed = true;
                            refresh = true;
                            format!("Imported {name}. It runs the next time projects open.")
                        }
                        Err(e) => format!("Could not import it: {e}"),
                    };
                }
            });
            ui.label(RichText::new("Only import plugins from people you trust: a plugin can do anything the agent can.").small().color(ui.visuals().warn_fg_color));
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label("Make your own:");
                ui.add(TextEdit::singleline(&mut self.plugin_new).hint_text("name").desired_width(160.0));
                if ui.add_enabled(!self.plugin_new.trim().is_empty(), egui::Button::new("Create")).on_hover_text("A working example plugin to edit: one instruction and one /command").clicked() {
                    self.plugin_note = match crate::plugins::create(&root, &base, &self.plugin_new) {
                        Ok(dir) => {
                            self.plugin_new.clear();
                            self.plugins_changed = true;
                            refresh = true;
                            let _ = std::process::Command::new("xdg-open").arg(&dir).spawn();
                            format!("Made {}. Edit server.ts there, then reopen projects.", dir.display())
                        }
                        Err(e) => format!("Could not make it: {e}"),
                    };
                }
                if ui.button("Your plugins folder").clicked() {
                    let dir = crate::plugins::user_dir(&base);
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
                }
            });
            if !self.plugin_note.is_empty() {
                ui.label(RichText::new(&self.plugin_note).weak());
            }
            if self.plugins_changed || self.started_with.is_some_and(|s| s != self.settings.agent_part()) {
                ui.horizontal(|ui| {
                    ui.colored_label(ui.visuals().warn_fg_color, "Open projects still use the old plugins.");
                    if ui.button("Reopen them now").clicked() {
                        reopen = true;
                    }
                });
            }
          });
        });
        if refresh {
            self.plugin_list = crate::plugins::list(&root, &base);
        }
        if changed {
            self.settings_changed();
        }
        if reopen {
            self.plugins_changed = false;
            self.reopen_all();
        }
        if !open || (!self.show_settings && ctx.input(|i| i.key_pressed(Key::Escape))) {
            self.show_plugins = false;
        }
    }

    fn locked_form(&mut self, ui: &mut Ui) {
        let Some(project) = self.projects.iter().find(|p| p.id == self.selected).cloned() else { return };
        let busy = self.busy.contains(&project.id);
        ui.vertical_centered(|ui| {
            ui.set_max_width(380.0);
            ui.add_space(80.0);
            ui.heading(&project.name);
            if project.known {
                ui.label(RichText::new("Closed. Everything in it is encrypted on disk.").weak());
                ui.add_space(8.0);
                let go = ui.add_enabled(!busy, egui::Button::new(if busy { "Opening…" } else { "Open" })).clicked();
                if busy {
                    ui.spinner();
                }
                if (go || ui.input(|i| i.key_pressed(Key::Enter))) && !busy {
                    self.open_project(&project.id);
                }
                return;
            }
            ui.label(RichText::new("This project was made before AnonCode had a single login and still has its own passphrase. Enter it once; after that it opens with the others.").weak());
            ui.add_space(8.0);
            let field = ui.add_enabled(!busy, TextEdit::singleline(&mut self.pass).password(true).hint_text("Passphrase").desired_width(f32::INFINITY));
            edit_menu(&field, &mut self.pass, true);
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if !self.pass_error.is_empty() {
                ui.colored_label(ui.visuals().error_fg_color, &self.pass_error);
            }
            ui.add_space(6.0);
            let go = ui.add_enabled(!busy, egui::Button::new(if busy { "Unlocking…" } else { "Unlock" })).clicked();
            if busy {
                ui.spinner();
            } else if self.pass.is_empty() {
                focus_once(&field);
            }
            if (go || enter || std::mem::take(&mut self.press_unlock)) && !busy && !self.pass.is_empty() {
                self.busy.insert(project.id.clone());
                self.pass_error.clear();
                let (manager, tx, ctx, id) = (self.manager.clone(), self.tx.clone(), self.ctx.clone(), project.id.clone());
                let mut pass = std::mem::take(&mut self.pass);
                std::thread::spawn(move || {
                    let mut m = manager.lock().unwrap();
                    let error = m.unlock(&id, &pass).err().map(|e| match e {
                        crate::Error::WrongPassphrase => "Wrong passphrase.".to_string(),
                        other => other.to_string(),
                    });
                    pass.zeroize();
                    let _ = tx.send(Msg::Projects(m.list().unwrap_or_default()));
                    let _ = tx.send(Msg::Unlocked { id, error });
                    ctx.request_repaint();
                });
            }
        });
    }

    /// What is left at the provider the chat on screen uses, asking again when what is known is old.
    fn credits_left(&mut self, id: &str) -> Option<Credits> {
        let tab = self.tabs.get(id)?;
        let provider = tab.model.as_ref()?.0.clone();
        if !self.settings.show_credits || !crate::credits::known(&provider) {
            return None;
        }
        let mut key = self.settings.providers.iter().find(|p| p.id == provider).map(|p| p.key.clone()).filter(|k| !k.is_empty())?;
        // While the agent works it is being spent; else only if the person is here to see it.
        let after = if self.credits_due { 5 } else if tab.working() { 60 } else if ctx_focused(&self.ctx) { 600 } else { u64::MAX };
        if self.credits.get(&provider).is_none_or(|(asked, _)| asked.elapsed().as_secs() >= after) {
            self.credits_due = false;
            let last = self.credits.remove(&provider).and_then(|c| c.1);
            self.credits.insert(provider.clone(), (std::time::Instant::now(), last));
            let (tx, ctx, provider) = (self.tx.clone(), self.ctx.clone(), provider.clone());
            std::thread::spawn(move || {
                let credits = crate::credits::fetch(&provider, &key);
                key.zeroize();
                let _ = tx.send(Msg::Credits { provider, credits });
                ctx.request_repaint();
            });
        }
        self.credits.get(&provider)?.1.clone()
    }

    fn chat(&mut self, ui: &mut Ui) {
        let id = self.selected.clone();
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        let mut open_dialog = None;
        let mut picked: Option<(String, String)> = None;
        let suggest_on = self.settings.suggest_next;
        let spell_on = self.settings.spellcheck;
        let credits = self.credits_left(&id);
        let costs_on = self.settings.show_credits;
        let Some(tab) = self.tabs.get_mut(&id) else { return };
        let height = ui.available_height();
        ui.horizontal_top(|ui| {
            // The project's chats.
            ui.allocate_ui_with_layout(egui::vec2(200.0, height), Layout::top_down(Align::Min), |ui| {
                if ui.add_sized([200.0, 24.0], egui::Button::new("+ New chat")).clicked() {
                    tab.select("");
                }
                ui.add_space(4.0);
                ScrollArea::vertical().id_salt("chats").auto_shrink(false).show(ui, |ui| {
                    let current = tab.session();
                    let mut pick = None;
                    let mut remove = None;
                    for s in &tab.sessions {
                        let sid = text(s, "id");
                        let title = s["title"].as_str().filter(|t| !t.is_empty()).unwrap_or("New chat");
                        let r = ui.add_sized([192.0, 22.0], egui::Button::selectable(sid == current, clip(title, 30)).truncate());
                        if r.clicked() {
                            pick = Some(sid.clone());
                        }
                        r.context_menu(|ui| {
                            if ui.button("Delete chat").clicked() {
                                remove = Some(sid.clone());
                                ui.close();
                            }
                        });
                    }
                    if let Some(sid) = pick {
                        tab.select(&sid);
                    }
                    if let Some(sid) = remove {
                        let (client, shared) = (tab.client.clone(), tab.shared.clone());
                        request(&tx, &ctx, &id, move || {
                            client.delete_session(&sid)?;
                            shared.refresh.store(true, Ordering::SeqCst);
                            Ok(())
                        });
                    }
                });
            });
            ui.separator();
            ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), height), Layout::top_down(Align::Min), |ui| {
                // Model, providers, loop.
                ui.horizontal(|ui| {
                    let before = tab.model.clone();
                    if let Some(pair) = model_picker(ui, &tab.models, tab.model.as_ref()) {
                        tab.model = Some(pair);
                    }
                    if tab.model != before {
                        picked = tab.model.clone();
                        tab.save_prefs();
                        let session = tab.session();
                        if let (false, Some((p, m))) = (session.is_empty(), tab.model.clone()) {
                            let client = tab.client.clone();
                            request(&tx, &ctx, &id, move || client.set_model(&session, &p, &m));
                        }
                    }
                    if ui.button("Loop…").on_hover_text("A reviewer that checks each turn and tells the agent what to do next").clicked() {
                        open_dialog = Some(Dialog::Loop { id: id.clone(), review: String::new(), time: String::new() });
                    }
                    let running = tab.shells.iter().filter(|s| s.lasting()).count();
                    if running + tab.ended.len() > 0 {
                        let open = tab.shared.tasks_open.load(Ordering::SeqCst);
                        let label = if running > 0 { format!("Tasks ({running} running)") } else { "Tasks".to_string() };
                        if ui.add(egui::Button::selectable(open, label)).on_hover_text("Commands running now and the ones that ended, with their output").clicked() {
                            tab.shared.tasks_open.store(!open, Ordering::SeqCst);
                            tab.shared.wake.store(true, Ordering::SeqCst);
                        }
                    }
                    if tab.working() {
                        ui.spinner();
                        ui.label(RichText::new("working").weak());
                    }
                    if costs_on {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let cost = crate::credits::spent(&tab.sessions, &tab.session());
                            if cost > 0.0 {
                                ui.label(RichText::new(format!("this chat {}", crate::credits::dollars(cost))).small().weak()).on_hover_text("What this chat has cost so far, with its helper agents and reviewers, worked out from the model's listed prices.");
                            }
                            if let Some(c) = &credits {
                                if cost > 0.0 {
                                    ui.label(RichText::new("·").small().weak());
                                }
                                let color = if c.low { ui.visuals().warn_fg_color } else { ui.visuals().weak_text_color() };
                                ui.label(RichText::new(format!("{} left", c.left)).small().color(color)).on_hover_text("Credits left at the provider this chat uses. Settings can hide this.");
                            }
                        });
                    }
                });
                ui.separator();

                // Commands the chat shows running are killed from there; the
                // ones it doesn't (moved to the background, or another chat's)
                // are listed here, above the chat.
                let mut kill = ui.data_mut(|d| d.remove_temp::<String>(kill_id()));
                if tab.shared.tasks_open.load(Ordering::SeqCst) {
                    let mut open = true;
                    let running: Vec<RunningShell> = tab.shells.iter().filter(|s| s.lasting()).cloned().collect();
                    egui::Window::new("Tasks").id(egui::Id::unique(("tasks", &id))).open(&mut open).collapsible(false).default_size([560.0, 420.0]).pivot(egui::Align2::RIGHT_TOP).default_pos(ctx.content_rect().right_top() + egui::vec2(-16.0, 170.0)).show(&ctx, |ui| {
                        kill = tasks(ui, &running, &tab.ended, &mut tab.task).or(kill.take());
                    });
                    if !open {
                        tab.shared.tasks_open.store(false, Ordering::SeqCst);
                    }
                }
                let shown_in_chat: Vec<String> = tab
                    .messages
                    .iter()
                    .flat_map(|m| m["content"].as_array().into_iter().flatten())
                    .filter(|p| p["type"] == "tool" && matches!(p["state"]["status"].as_str(), Some("running" | "pending")))
                    .map(|p| p["state"]["input"]["command"].as_str().unwrap_or("").to_string())
                    .collect();
                let others: Vec<RunningShell> = tab.shells.iter().filter(|s| s.lasting() && !shown_in_chat.contains(&s.command)).cloned().collect();
                if tab.shells.iter().any(|s| !s.lasting()) {
                    ctx.request_repaint_after(Duration::from_millis(500));
                }
                // Idle and waiting: say what for, and offer to wake it by hand.
                let idle = !tab.working() && !tab.messages.is_empty();
                let promised = idle && others.is_empty() && (paused(&tab.messages) || suggestion_key(&tab.messages).is_some() && promises_later(&last_reply(&tab.messages)));
                let mut wake_now = false;
                if promised {
                    ui.group(|ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("The agent is waiting for something to finish. If AnonCode can see it end (a process or a GitHub run), it wakes the agent then; otherwise the agent checks in every 30 minutes. Only those check-ins use the model.").small());
                            wake_now = ui.small_button("Wake it now").clicked();
                        });
                    });
                }
                if !others.is_empty() {
                    ui.group(|ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Running in the background").small().strong());
                            if idle {
                                ui.label(RichText::new("· the agent carries on when it ends").small().color(ui.visuals().weak_text_color()));
                                wake_now |= ui.small_button("Wake it now").on_hover_text("Have the agent look at this now instead of waiting").clicked();
                            }
                        });
                        ScrollArea::vertical().id_salt("running").max_height(96.0).show(ui, |ui| {
                            for shell in &others {
                                ui.push_id(&shell.id, |ui| {
                                    if running_row(ui, shell, true) {
                                        kill = Some(shell.id.clone());
                                    }
                                });
                            }
                        });
                    });
                    ctx.request_repaint_after(Duration::from_secs(1));
                }
                if wake_now && tab.composer.is_empty() {
                    tab.composer = "Check on what you're waiting for (its output so far, or whether it has finished) and carry on. If it's stuck, stop it and tell me.".to_string();
                    tab.press_send = true;
                }
                if let Some(shell) = kill {
                    tab.shells.retain(|s| s.id != shell);
                    let client = tab.client.clone();
                    request(&tx, &ctx, &id, move || client.kill_shell(&shell));
                    tab.shared.wake.store(true, Ordering::SeqCst);
                }
                // Room for what goes under the chat, as tall as it was last
                // frame: the message box grows with its text (up to a limit).
                let window_height = ui.available_height();
                let scroll = ScrollArea::vertical().id_salt("timeline").auto_shrink(false).max_height((window_height - tab.below).max(80.0)).stick_to_bottom(true);
                let to_bottom = std::mem::take(&mut tab.to_bottom);
                let mut now_waiting = false;
                ui.data_mut(|d| d.insert_temp(running_id(), tab.shells.clone()));
                scroll.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if tab.messages.is_empty() {
                        ui.add_space(40.0);
                        ui.vertical_centered(|ui| ui.label(RichText::new(if tab.session().is_empty() { "A new chat. Type below to start." } else { "…" }).weak()));
                    }
                    timeline(ui, &tab.messages, &tab.live, &mut tab.heights);
                    // A reply streaming before its message is stored.
                    for ((mid, ordinal), (reasoning, body)) in &tab.live {
                        if !tab.messages.iter().any(|m| m["id"] == mid.as_str()) {
                            live_part(ui, *ordinal, *reasoning, body);
                        }
                    }
                    for (n, text) in tab.waiting.iter().enumerate() {
                        let weak = ui.visuals().weak_text_color();
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("You · waiting: the agent reads it in a moment").small().strong().color(weak));
                                // One button for all of them: stopping takes in every waiting message.
                                if n + 1 == tab.waiting.len() && ui.small_button("Send now").on_hover_text("Stop what the agent is doing and have it read this now").clicked() {
                                    now_waiting = true;
                                }
                            });
                            prose(ui, text);
                        });
                    }
                    if to_bottom {
                        ui.scroll_to_cursor(Some(Align::BOTTOM));
                    }
                });

                if now_waiting {
                    let (client, session) = (tab.client.clone(), tab.session());
                    request(&tx, &ctx, &id, move || client.interrupt_and_read(&session));
                }
                let below_top = ui.cursor().top();
                // Waiting for a yes or no. This chat's question first, then
                // any other: a helper agent the chat started asks from a
                // chat of its own, and this one waits until it is answered.
                let session = tab.session();
                let asking = tab.permissions.iter().find(|p| p["sessionID"] == session.as_str()).or(tab.permissions.first());
                if let Some(p) = asking {
                    ui.group(|ui| {
                        let what = p["resources"].as_array().map(|r| r.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default();
                        let who = if p["sessionID"] == session.as_str() { "The agent" } else { "A helper agent" };
                        ui.label(format!("{who} asks to: {} {}", text(p, "action"), clip(&what, 200)));
                        ui.horizontal(|ui| {
                            for (label, decision) in [("Allow once", "once"), ("Always allow", "always"), ("Deny", "reject")] {
                                if ui.button(label).clicked() {
                                    let (client, session, request_id) = (tab.client.clone(), text(p, "sessionID"), text(p, "id"));
                                    request(&tx, &ctx, &id, move || client.reply_permission(&session, &request_id, decision));
                                }
                            }
                        });
                    });
                }
                // A question from the agent: its options to click, a box for
                // an answer of one's own, then Answer or Dismiss.
                let asked = tab.forms.iter().find(|f| f["sessionID"] == session.as_str()).or(tab.forms.first()).cloned();
                if let Some(form) = asked {
                    let form_id = text(&form, "id");
                    let draft = tab.form_drafts.entry(form_id.clone()).or_default();
                    let helper = form["sessionID"] != session.as_str();
                    let mut action = None;
                    ScrollArea::vertical().id_salt(("form", &form_id)).max_height((window_height / 2.0).max(160.0)).show(ui, |ui| {
                        action = form_ui(ui, &form, draft, helper);
                    });
                    if let Some(action) = action {
                        let (client, form_session) = (tab.client.clone(), text(&form, "sessionID"));
                        match action {
                            FormAction::Answer(answer) => request(&tx, &ctx, &id, move || client.reply_form(&form_session, &form_id, answer)),
                            FormAction::Dismiss => request(&tx, &ctx, &id, move || client.cancel_form(&form_session, &form_id, "The person dismissed the question without answering. Ask in a message instead, or go on without it.")),
                        }
                        tab.forms.retain(|f| f["id"] != form["id"]);
                    }
                }
                if !tab.notice.is_empty() {
                    ui.horizontal(|ui| {
                        if ui.small_button("x").clicked() {
                            tab.notice.clear();
                        }
                        ScrollArea::vertical().id_salt("notice").max_height(120.0).show(ui, |ui| ui.label(&tab.notice));
                    });
                }

                // The composer: one rounded box holding the files waiting to
                // go, the text, and a row with + (attach) on the left and a
                // single round button on the right that sends, or stops the
                // agent while it is working. Enter sends, Shift+Enter is a new line.
                let working = tab.working();
                if !working {
                    tab.stop_asked = false;
                }
                // When a turn has ended, the model is asked once for the
                // message the person is likely to send next. It shows grey in
                // the empty box, and Tab, Down or Right puts it in.
                match suggestion_key(&tab.messages).filter(|_| suggest_on && tab.forms.is_empty() && tab.permissions.is_empty()) {
                    Some(key) if tab.suggested_for != key => {
                        tab.suggested_for = key.clone();
                        tab.suggestion.clear();
                        if let Some(prompt) = suggestion_prompt(&tab.messages) {
                            let (client, model, tx, ctx, id) = (tab.client.clone(), tab.model.clone(), tx.clone(), ctx.clone(), id.clone());
                            std::thread::spawn(move || {
                                let raw = client.generate_text(&prompt, model.as_ref().map(|(p, m)| (p.as_str(), m.as_str())));
                                if let Some(text) = raw.ok().and_then(|r| clean_suggestion(&r)) {
                                    let _ = tx.send(Msg::Suggestion { id, key, text });
                                    ctx.request_repaint();
                                }
                            });
                        }
                    }
                    Some(_) => {}
                    None => {
                        // The self-test's own suggestion stays until it is used.
                        let pinned = cfg!(feature = "selftest") && tab.suggested_for == "selftest";
                        if !pinned {
                            tab.suggestion.clear();
                        }
                    }
                }
                let ready = !tab.composer.trim().is_empty() || !tab.attachments.is_empty();
                let sent = egui::Frame::new()
                    .fill(ui.visuals().extreme_bg_color)
                    .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
                    .corner_radius(12.0)
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if !tab.attachments.is_empty() {
                            ui.horizontal_wrapped(|ui| {
                                let mut drop = None;
                                for (i, path) in tab.attachments.iter().enumerate() {
                                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                                    if ui.add(egui::Button::new(RichText::new(format!("{}   x", clip(&name, 40))).small()).corner_radius(10.0)).on_hover_text(format!("{}\nClick to remove.", path.display())).clicked() {
                                        drop = Some(i);
                                    }
                                }
                                if let Some(i) = drop {
                                    tab.attachments.remove(i);
                                }
                            });
                        }
                        // Long text scrolls inside the box, which grows to at
                        // most a third of the window, so the buttons and what
                        // is being typed stay in view.
                        let max_text = (window_height / 3.0).clamp(60.0, 320.0);
                        // While a command name is being typed, a menu of the
                        // matching commands opens above the box: Up and Down
                        // move, Tab or Enter fill it in, Escape closes it.
                        let matches = command_matches(&tab.commands, &tab.composer);
                        if tab.command_closed.as_ref().is_some_and(|t| *t != tab.composer) {
                            tab.command_closed = None;
                        }
                        // Its own name, not its place in the window: that changes when something above it comes or
                        // goes (a background command ending), and the box would lose the cursor.
                        let box_id = egui::Id::unique(("composer-box", &id));
                        if stray_typing(ui.ctx()) {
                            ui.memory_mut(|m| m.request_focus(box_id));
                        }
                        let focused = ui.memory(|m| m.has_focus(box_id));
                        let menu = focused && !matches.is_empty() && tab.command_closed.is_none();
                        let mut fill = None;
                        let mut moved = false;
                        if menu {
                            tab.command_pick = tab.command_pick.min(matches.len() - 1);
                            let (up, down, tab_key, enter, escape) = ui.input_mut(|i| {
                                let none = egui::Modifiers::NONE;
                                (
                                    i.consume_key(none, Key::ArrowUp),
                                    i.consume_key(none, Key::ArrowDown),
                                    i.consume_key(none, Key::Tab),
                                    i.consume_key(none, Key::Enter),
                                    i.consume_key(none, Key::Escape),
                                )
                            });
                            if up {
                                tab.command_pick = tab.command_pick.checked_sub(1).unwrap_or(matches.len() - 1);
                            }
                            if down {
                                tab.command_pick = (tab.command_pick + 1) % matches.len();
                            }
                            moved = up || down;
                            if tab_key || enter {
                                fill = Some(matches[tab.command_pick]);
                            }
                            if escape {
                                tab.command_closed = Some(tab.composer.clone());
                            }
                        } else {
                            tab.command_pick = 0;
                        }
                        let take_suggestion = focused && !menu && tab.composer.is_empty() && !tab.suggestion.is_empty()
                            // It looks like text to move in, so the arrows that would do that take it as well.
                            && ui.input_mut(|i| [Key::Tab, Key::ArrowDown, Key::ArrowRight].into_iter().any(|k| i.consume_key(egui::Modifiers::NONE, k)));
                        let follow = egui::Id::unique(("composer-follow", &id));
                        // Spellcheck: the word the cursor ends is being typed, so it isn't marked yet.
                        let cursor_byte = egui::text_edit::TextEditState::load(ui.ctx(), box_id)
                            .and_then(|state| state.cursor.char_range())
                            .map(|r| tab.composer.char_indices().nth(r.primary.index.0).map_or(tab.composer.len(), |(i, _)| i));
                        let mut spell_layouter = move |ui: &Ui, buf: &dyn egui::TextBuffer, wrap_width: f32| spell_layout(ui, buf.as_str(), wrap_width, cursor_byte);
                        let mut laid_out: Option<(std::sync::Arc<egui::Galley>, egui::Pos2)> = None;
                        let edit = ScrollArea::vertical()
                            .id_salt("composer")
                            .max_height(max_text)
                            .auto_shrink([false, true])
                            // Typing at the end keeps the end in view.
                            .stick_to_bottom(true)
                            .show(ui, |ui| {
                                let hint = if tab.composer.is_empty() && !tab.suggestion.is_empty() { tab.suggestion.clone() } else { "Ask anything. Type / for commands.".to_string() };
                                let mut builder = TextEdit::multiline(&mut tab.composer)
                                    .id(box_id)
                                    .hint_text(hint)
                                    .desired_rows(2)
                                    .desired_width(f32::INFINITY)
                                    .frame(egui::Frame::NONE)
                                    .return_key(egui::KeyboardShortcut::new(egui::Modifiers::SHIFT, Key::Enter));
                                if spell_on {
                                    builder = builder.layouter(&mut spell_layouter);
                                }
                                let out = builder.show(ui);
                                laid_out = Some((out.galley.clone(), out.galley_pos));
                                // After a change (a paste above all) the cursor is
                                // scrolled to for a few frames: in the first the box
                                // doesn't know yet how tall the new text is.
                                let mut left = ui.data(|d| d.get_temp::<u8>(follow)).unwrap_or(0);
                                if out.response.changed() {
                                    left = 3;
                                }
                                if left > 0 {
                                    if let Some(range) = out.cursor_range {
                                        let at = out.galley.pos_from_cursor(range.primary).translate(out.galley_pos.to_vec2());
                                        ui.scroll_to_rect(at.expand(4.0), None);
                                    }
                                    ui.data_mut(|d| d.insert_temp(follow, left - 1));
                                    ui.ctx().request_repaint();
                                }
                                drag_scroll(ui, out.response.dragged());
                                out.response
                            })
                            .inner;
                        if let Some(word) = edit_menu_spell(&edit, &mut tab.composer, false, laid_out.as_ref().filter(|_| spell_on).map(|(g, p)| (g, *p))) {
                            // Saved with the settings once the chat is drawn.
                            ui.data_mut(|d| d.insert_temp(egui::Id::unique("anoncode-added-word"), word));
                        }
                        // While the menu is open (judged on the text as it is now,
                        // for the next key), Tab and Escape are its keys instead of
                        // moving focus or leaving the box.
                        let open_next = !command_matches(&tab.commands, &tab.composer).is_empty() && tab.command_closed.as_ref().is_none_or(|t| *t != tab.composer);
                        // Tab also takes the suggestion while the box is empty.
                        let suggesting = tab.composer.is_empty() && !tab.suggestion.is_empty();
                        ui.memory_mut(|m| m.set_focus_lock_filter(edit.id, egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, tab: open_next || suggesting, escape: open_next }));
                        if take_suggestion && tab.composer.is_empty() {
                            tab.composer = std::mem::take(&mut tab.suggestion);
                            if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), edit.id) {
                                let end = egui::text::CCursor::new(tab.composer.chars().count());
                                state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
                                state.store(ui.ctx(), edit.id);
                            }
                            ui.memory_mut(|m| m.request_focus(edit.id));
                        }
                        if menu && fill.is_none() && tab.command_closed.is_none() {
                            let pick = tab.command_pick;
                            let width = edit.rect.width().min(560.0);
                            egui::Area::new(egui::Id::unique(("command-menu", &id)))
                                .order(egui::Order::Foreground)
                                .fade_in(false)
                                .fixed_pos(edit.rect.left_top() - egui::vec2(0.0, 6.0))
                                .pivot(egui::Align2::LEFT_BOTTOM)
                                .show(ui.ctx(), |ui| {
                                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                                        ui.set_width(width);
                                        ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                                            for (i, &n) in matches.iter().enumerate() {
                                                let (name, about) = &tab.commands[n];
                                                let line = ui.add(egui::Button::selectable(
                                                    i == pick,
                                                    RichText::new(format!("/{name}")).strong(),
                                                ).right_text(RichText::new(clip(about, 70)).weak()));
                                                if i == pick && moved {
                                                    line.scroll_to_me(None);
                                                }
                                                if line.clicked() {
                                                    fill = Some(n);
                                                }
                                            }
                                        });
                                    });
                                });
                        }
                        if let Some(n) = fill {
                            tab.composer = format!("/{} ", tab.commands[n].0);
                            tab.command_pick = 0;
                            // The cursor goes to the end, after the space.
                            if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), edit.id) {
                                let end = egui::text::CCursor::new(tab.composer.chars().count());
                                state.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
                                state.store(ui.ctx(), edit.id);
                            }
                            ui.memory_mut(|m| m.request_focus(edit.id));
                        }
                        let enter = ui.memory(|m| m.has_focus(edit.id)) && ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift);
                        let mut send = enter;
                        let mut now = enter && working && ui.input(|i| i.modifiers.command);
                        ui.horizontal(|ui| {
                            if round_button(ui, Icon::Plus, true).on_hover_text("Attach files. You can also drop files on the window.").clicked() {
                                pick(&tx, &ctx, &id, "Attach files", false);
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if working && !ready {
                                    let hint = if tab.stop_asked { "Force stop: restart the agent and end this turn" } else { "Stop the agent (click again to force it)" };
                                    if round_button(ui, Icon::Stop, true).on_hover_text(hint).clicked() {
                                        let session = tab.session();
                                        if tab.stop_asked {
                                            let _ = tx.send(Msg::ForceStop { id: id.clone(), session });
                                        } else {
                                            tab.stop_asked = true;
                                            let client = tab.client.clone();
                                            request(&tx, &ctx, &id, move || client.interrupt(&session));
                                        }
                                    }
                                    if tab.stop_asked {
                                        ui.label(RichText::new("Stopping… click Stop again to force it").small().color(ui.visuals().weak_text_color()));
                                    }
                                } else {
                                    send |= round_button(ui, Icon::Send, ready).on_hover_text(if working { "Send (Enter): the agent reads it after its current step" } else { "Send (Enter)" }).clicked();
                                    if working && ui.button("Send now").on_hover_text("Ctrl+Enter: stop what the agent is doing and have it read this at once").clicked() {
                                        now = true;
                                    }
                                }
                            });
                        });
                        (send || now, now)
                    })
                    .inner;
                let (sent, now) = sent;
                let below = ui.cursor().top() - below_top;
                if (below - tab.below).abs() > 0.5 {
                    tab.below = below;
                    ui.ctx().request_repaint();
                }
                if (sent || std::mem::take(&mut tab.press_send)) && (!tab.composer.trim().is_empty() || !tab.attachments.is_empty()) {
                    let message = std::mem::take(&mut tab.composer).trim().to_string();
                    let command = message.strip_prefix('/').and_then(|rest| {
                        let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                        tab.commands.iter().any(|(c, _)| c == name).then(|| (name.to_string(), args.trim().to_string()))
                    });
                    if tab.model.is_none() {
                        tab.notice = "Choose a model first. If the list is empty, add a provider's API key in Settings (top right).".into();
                        tab.composer = message;
                    } else {
                        tab.notice.clear();
                        tab.to_bottom = true;
                        let (client, session, model, tx2, id2) = (tab.client.clone(), tab.session(), tab.model.clone(), tx.clone(), id.clone());
                        // Files go with a message; a command keeps them for the next one.
                        let files = if command.is_none() { std::mem::take(&mut tab.attachments) } else { Vec::new() };
                        let (unsent, tx3, id3) = (Draft { text: message.clone(), files: files.clone() }, tx.clone(), id.clone());
                        request(&tx, &ctx, &id, move || {
                            let send = || {
                            let session = if session.is_empty() {
                                let created = client.create_session(model.as_ref().map(|(p, m)| (p.as_str(), m.as_str())))?;
                                let sid = text(&created, "id");
                                let _ = tx2.send(Msg::Started { id: id2, session: sid.clone() });
                                sid
                            } else {
                                session
                            };
                            match command {
                                Some((name, args)) => client.command(&session, &name, &args)?,
                                None => client.prompt(&session, &message, &files)?,
                            }
                            Ok(session)
                            };
                            let session = match send() {
                                Ok(session) => session,
                                Err(error) => {
                                    let error: String = error;
                                    let _ = tx3.send(Msg::Unsent { id: id3, draft: unsent, error });
                                    return Ok(());
                                }
                            };
                            // Sent first, so the agent finds it waiting when it is stopped.
                            if now {
                                client.interrupt_and_read(&session)?;
                            }
                            Ok(())
                        });
                    }
                }
            });
        });
        if open_dialog.is_some() {
            self.dialog = open_dialog;
        }
        if picked.is_some() && picked != self.settings.model {
            self.settings.model = picked;
            self.save_settings();
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else { return };
        let mut keep = true;
        let mut open = true;
        let window = |title: &str| egui::Window::new(title.to_string()).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, -40.0]);
        match &mut dialog {
            Dialog::Rename { id, name } => {
                window("Rename project").open(&mut open).show(ctx, |ui| {
                    let r = ui.add(TextEdit::singleline(name).desired_width(280.0));
                    edit_menu(&r, name, false);
                    focus_once(&r);
                    let enter = ui.input(|i| i.key_pressed(Key::Enter));
                    if (ui.button("Rename").clicked() || enter) && !name.trim().is_empty() {
                        let (target, new_name) = (id.clone(), name.clone());
                        self.run(id, move |m| m.rename(&target, &new_name).map(|()| String::new()));
                        keep = false;
                    }
                });
            }
            Dialog::Delete { id, name, typed } => {
                window("Delete project").open(&mut open).show(ctx, |ui| {
                    ui.set_max_width(360.0);
                    ui.label(format!("This permanently deletes \"{name}\": its encrypted files, chats and settings. It cannot be undone."));
                    ui.label("Type the project's name to confirm:");
                    let field = ui.add(TextEdit::singleline(typed).desired_width(280.0));
                    edit_menu(&field, typed, false);
                    if ui.add_enabled(typed == name, egui::Button::new(RichText::new("Delete forever").color(ui.visuals().error_fg_color))).clicked() {
                        let target = id.clone();
                        self.run(id, move |m| m.delete(&target).map(|()| "Project deleted.".to_string()));
                        keep = false;
                    }
                });
            }
            Dialog::Export { id, dir } => {
                window("Export decrypted files").open(&mut open).show(ctx, |ui| {
                    ui.set_max_width(420.0);
                    ui.label("Writes this project's files, unencrypted, to a folder outside AnonCode. Use an absolute path or ~/…");
                    ui.horizontal(|ui| {
                        let field = ui.add(TextEdit::singleline(dir).desired_width(320.0));
                        edit_menu(&field, dir, false);
                        if ui.button("Choose…").clicked() {
                            pick(&self.tx, &self.ctx, id, "Export to this folder", true);
                        }
                    });
                    if ui.button("Export").clicked() {
                        let (target, to) = (id.clone(), dir.clone());
                        self.run(id, move |m| m.export(&target, &to).map(|n| format!("Exported {n} files to {to}.")));
                        keep = false;
                    }
                });
            }
            Dialog::Import { id, dir } => {
                window("Import a folder").open(&mut open).show(ctx, |ui| {
                    ui.set_max_width(420.0);
                    ui.label("Copies a folder's files into this project. Files with the same path are replaced. Use an absolute path or ~/…");
                    ui.horizontal(|ui| {
                        let field = ui.add(TextEdit::singleline(dir).desired_width(320.0));
                        edit_menu(&field, dir, false);
                        if ui.button("Choose…").clicked() {
                            pick(&self.tx, &self.ctx, id, "Import this folder", true);
                        }
                    });
                    if ui.button("Import").clicked() {
                        let (target, from) = (id.clone(), dir.clone());
                        self.run(id, move |m| m.import(&target, &from).map(|n| format!("Imported {n} files.")));
                        keep = false;
                    }
                });
            }
            Dialog::Attach { id, dir, typed, entries: list } => {
                let Some(tab) = self.tabs.get_mut(id) else { return };
                window("Attach files").open(&mut open).show(ctx, |ui| {
                    ui.set_width(480.0);
                    let mut go: Option<PathBuf> = None;
                    ui.horizontal(|ui| {
                        if ui.button("Up").clicked() {
                            go = dir.parent().map(PathBuf::from);
                        }
                        if ui.button("Project").on_hover_text("This project's files").clicked() {
                            go = Some(tab.client.host_dir().to_path_buf());
                        }
                        if ui.button("Home").clicked() {
                            go = std::env::var_os("HOME").map(PathBuf::from);
                        }
                        let field = ui.add(TextEdit::singleline(typed).hint_text("Folder or file path").desired_width(f32::INFINITY));
                        edit_menu(&field, typed, false);
                        if field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            let home = std::env::var("HOME").unwrap_or_default();
                            go = Some(PathBuf::from(typed.trim().replacen('~', &home, usize::from(typed.trim().starts_with('~')))));
                        }
                    });
                    ScrollArea::vertical().max_height(320.0).auto_shrink([false, false]).show(ui, |ui| {
                        if list.is_empty() {
                            ui.label(RichText::new("Nothing here (or the folder can't be read).").weak());
                        }
                        for (name, is_dir) in list.iter() {
                            let path = dir.join(name);
                            let chosen = tab.attachments.contains(&path);
                            let label = if *is_dir { format!("{name}/") } else { name.clone() };
                            if ui.selectable_label(chosen, label).clicked() {
                                go = Some(path);
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("{} attached. Click a file to add or remove it.", tab.attachments.len())).weak());
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Done").clicked() {
                                keep = false;
                            }
                        });
                    });
                    match go {
                        Some(path) if path.is_dir() => {
                            *typed = path.to_string_lossy().into_owned();
                            *list = entries(&path);
                            *dir = path;
                        }
                        Some(path) if path.is_file() => match tab.attachments.iter().position(|p| *p == path) {
                            Some(i) => {
                                tab.attachments.remove(i);
                            }
                            None => tab.attachments.push(path),
                        },
                        _ => {}
                    }
                });
            }
            Dialog::Loop { id, review, time } => {
                let Some(tab) = self.tabs.get(id) else { return };
                let session = tab.session();
                window("Reviewer loop").open(&mut open).show(ctx, |ui| {
                    ui.set_width(440.0);
                    ui.label(RichText::new("After every turn a reviewer checks the work against your request and tells the agent the next step, until it is done or needs you. Everything it says appears in the chat as an ordinary message.").weak());
                    let field = ui.add(TextEdit::multiline(review).hint_text("What should the reviewer check? Leave empty for the default rules.").desired_rows(4).desired_width(f32::INFINITY));
                    edit_menu(&field, review, false);
                    ui.horizontal(|ui| {
                        ui.label("Stop after");
                        let field = ui.add(TextEdit::singleline(time).hint_text("no limit").desired_width(110.0));
                        edit_menu(&field, time, false);
                        ui.label(RichText::new("e.g. 30m, 2h, 1h30m, 5 hours").weak());
                    });
                    let limit = time.trim().to_string();
                    let send = |args: Vec<String>| {
                        let (client, session) = (tab.client.clone(), session.clone());
                        // In order: the time limit is set on the loop the first command started.
                        request(&self.tx, &self.ctx, id, move || args.iter().try_for_each(|a| client.command(&session, "loop", a)));
                    };
                    ui.add_enabled_ui(!session.is_empty(), |ui| {
                        ui.horizontal(|ui| {
                            if ui.button("Start").clicked() {
                                let mut args = vec![format!("start {}", review.trim())];
                                if !limit.is_empty() {
                                    args.push(format!("time {limit}"));
                                }
                                send(args);
                                keep = false;
                            }
                            if ui.add_enabled(!limit.is_empty(), egui::Button::new("Set time")).on_hover_text("Change the running loop's time limit, counted from now").clicked() {
                                send(vec![format!("time {limit}")]);
                                keep = false;
                            }
                            for (label, word) in [("Pause", "pause"), ("Resume", "resume"), ("Clear", "clear"), ("Status", "")] {
                                if ui.button(label).clicked() {
                                    send(vec![word.to_string()]);
                                    keep = false;
                                }
                            }
                        });
                    });
                    if session.is_empty() {
                        ui.label(RichText::new("Send a first message to start the chat, then start the loop.").weak());
                    }
                });
            }
        }
        if keep && open && !ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.dialog = Some(dialog);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Icon {
    Plus,
    Send,
    Stop,
}

/// A round button with a drawn icon: + is quiet, send and stop are solid.
fn round_button(ui: &mut Ui, icon: Icon, enabled: bool) -> egui::Response {
    let size = 28.0;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), if enabled { egui::Sense::click() } else { egui::Sense::hover() });
    let visuals = ui.visuals();
    let hovered = enabled && response.hovered();
    let (fill, ink) = match icon {
        Icon::Plus => (if hovered { visuals.widgets.hovered.bg_fill } else { visuals.widgets.inactive.bg_fill }, visuals.text_color()),
        _ if !enabled => (visuals.widgets.inactive.bg_fill, visuals.weak_text_color()),
        _ => (if hovered { visuals.strong_text_color() } else { visuals.text_color() }, visuals.extreme_bg_color),
    };
    let painter = ui.painter();
    let c = rect.center();
    painter.circle_filled(c, size / 2.0, fill);
    let stroke = egui::Stroke::new(1.8, ink);
    match icon {
        Icon::Plus => {
            painter.line_segment([c - egui::vec2(5.5, 0.0), c + egui::vec2(5.5, 0.0)], stroke);
            painter.line_segment([c - egui::vec2(0.0, 5.5), c + egui::vec2(0.0, 5.5)], stroke);
        }
        Icon::Send => {
            // An arrow pointing up.
            painter.line_segment([c + egui::vec2(0.0, 6.0), c - egui::vec2(0.0, 6.0)], stroke);
            painter.line_segment([c - egui::vec2(0.0, 6.0), c + egui::vec2(-5.0, -1.0)], stroke);
            painter.line_segment([c - egui::vec2(0.0, 6.0), c + egui::vec2(5.0, -1.0)], stroke);
        }
        Icon::Stop => {
            painter.rect_filled(egui::Rect::from_center_size(c, egui::vec2(9.0, 9.0)), 2.0, ink);
        }
    }
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

/// How tall each message of a chat was when last drawn, by its place in the
/// chat, for one width and zoom.
#[derive(Default)]
struct Heights {
    drawn_for: (f32, f32),
    of: Vec<Option<f32>>,
}

impl Heights {
    /// Forgets the messages that differ between two versions of a chat.
    fn keep_same(&mut self, old: &[Value], new: &[Value]) {
        self.of.resize(new.len(), None);
        for (i, height) in self.of.iter_mut().enumerate() {
            if old.get(i) != Some(&new[i]) {
                *height = None;
            }
        }
    }
}

/// The chat's messages. Those out of view only take up their room: laying
/// out all of a long chat for every frame made the window lag.
fn timeline(ui: &mut Ui, messages: &[Value], live: &BTreeMap<(String, u64), (bool, String)>, heights: &mut Heights) {
    let drawn_for = (ui.available_width(), ui.ctx().pixels_per_point());
    if heights.drawn_for != drawn_for {
        *heights = Heights { drawn_for, of: Vec::new() };
    }
    heights.of.resize(messages.len(), None);
    // A selection can reach past what is in view, and is copied from what is drawn.
    let selecting = ui.ctx().with_plugin(|s: &mut Selected| s.needs_all()).unwrap_or(false);
    let view = ui.clip_rect().expand(200.0);
    for (i, m) in messages.iter().enumerate() {
        let top = ui.cursor().top();
        let unseen = heights.of[i].filter(|h| !selecting && (top > view.bottom() || top + h < view.top()));
        if let Some(height) = unseen {
            ui.push_id(i, |ui| ui.allocate_space(egui::vec2(ui.available_width(), height)));
            continue;
        }
        let drawn = ui.push_id(i, |ui| {
            // Stopped by the harness only until what it waits for ends.
            if m["type"] == "idle" && paused(&messages[..=i]) {
                ui.label(RichText::new("Paused until what it's waiting for ends.").weak().small());
                ui.add_space(6.0);
                return;
            }
            message(ui, m, live);
        });
        heights.of[i] = Some(drawn.response.rect.height());
    }
}

/// One entry of a chat. Every kind of entry is drawn: nothing the model
/// was sent is hidden.
fn message(ui: &mut Ui, m: &Value, live: &BTreeMap<(String, u64), (bool, String)>) {
    let weak = ui.visuals().weak_text_color();
    match m["type"].as_str().unwrap_or("") {
        "user" => {
            let from_loop = m["metadata"]["source"] == "loop";
            egui::Frame::group(ui.style()).fill(ui.visuals().faint_bg_color).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(if from_loop { "Reviewer loop" } else { "You" }).small().strong().color(if from_loop { Color32::from_rgb(214, 158, 46) } else { weak }));
                prose(ui, m["text"].as_str().unwrap_or(""));
                for file in m["files"].as_array().into_iter().flatten() {
                    let name = file["name"].as_str().filter(|n| !n.is_empty()).unwrap_or("attachment");
                    ui.label(RichText::new(format!("Attached: {name}  ({})", file["mime"].as_str().unwrap_or("file"))).small().color(weak));
                }
            });
        }
        "assistant" => {
            let mid = text(m, "id");
            let content = m["content"].as_array().map(Vec::as_slice).unwrap_or_default();
            for (i, part) in content.iter().enumerate() {
                let streamed = live.get(&(mid.clone(), i as u64)).filter(|_| part["text"].as_str().is_none_or(str::is_empty));
                if let Some((reasoning, body)) = streamed {
                    live_part(ui, i as u64, *reasoning, body);
                    continue;
                }
                match part["type"].as_str().unwrap_or("") {
                    "text" => {
                        let raw = part["text"].as_str().unwrap_or("");
                        let shown = crate::tidy::tidy(raw);
                        prose(ui, &shown);
                        if shown.trim().is_empty() && !raw.trim().is_empty() {
                            ui.label(RichText::new("(The model wrote a tool call as text instead of making it. It did not run.)").weak().small());
                        }
                    }
                    "reasoning" => {
                        let cleaned = crate::tidy::thinking(part["text"].as_str().unwrap_or(""));
                        let body = cleaned.as_str();
                        if !body.trim().is_empty() {
                            egui::CollapsingHeader::new(RichText::new("Thinking").weak().small()).id_salt(("think", i)).show(ui, |ui| {
                                chat_label(ui, egui::Label::new(RichText::new(body).weak()), body);
                            });
                        }
                    }
                    "tool" => tool(ui, i, part),
                    _ => {}
                }
            }
            for ((_, ordinal), (reasoning, body)) in live.range((mid.clone(), content.len() as u64)..).take_while(|((id, _), _)| *id == mid) {
                live_part(ui, *ordinal, *reasoning, body);
            }
            if let Some(error) = m["error"]["message"].as_str().or(m["error"]["name"].as_str()) {
                ui.colored_label(ui.visuals().error_fg_color, format!("The model request failed: {error}"));
            }
        }
        "synthetic" | "system" | "skill" => {
            let label = m["description"].as_str().filter(|d| !d.is_empty()).unwrap_or(if m["type"] == "system" { "System note" } else { "Automatic message" });
            // A background command's notice says what happened, not only which command.
            let happened = match (m["metadata"]["source"].as_str(), m["metadata"]["state"].as_str()) {
                (Some("shell"), Some("matched")) => "Printed what it waits for: ",
                (Some("shell"), Some("completed")) => "Ended: ",
                (Some("shell"), Some("error")) => "Failed: ",
                (Some("shell"), Some("cancelled")) => "Stopped: ",
                _ => "",
            };
            egui::CollapsingHeader::new(fit(ui, RichText::new(format!("{happened}{label}")).weak().small())).id_salt("note").show(ui, |ui| {
                let body = m["text"].as_str().unwrap_or("");
                chat_label(ui, egui::Label::new(RichText::new(body).weak()), body);
            });
        }
        "shell" => {
            let command = m["command"].as_str().unwrap_or("");
            egui::CollapsingHeader::new(fit(ui, RichText::new(format!("$ {}", clip(command, 90))).monospace().small())).id_salt("shell").show(ui, |ui| {
                code_box(ui, command, command, true);
                let output = m["output"]["output"].as_str().unwrap_or("");
                if !output.is_empty() {
                    code_box(ui, &clip(output, 6000), output, true);
                }
            });
        }
        "model-switched" => {
            ui.label(RichText::new(format!("Model: {} / {}", text(&m["model"], "providerID"), text(&m["model"], "id"))).weak().small());
        }
        "agent-switched" => {
            ui.label(RichText::new(format!("Agent: {}", text(m, "agent"))).weak().small());
        }
        "compaction" => {
            ui.label(RichText::new("The conversation was compacted here.").weak().small());
        }
        "idle" => {
            match m["outcome"].as_str() {
                Some("failed") => {
                    ui.colored_label(ui.visuals().error_fg_color, format!("Stopped with an error: {}", m["error"]["message"].as_str().unwrap_or("unknown")));
                }
                Some("interrupted") => {
                    ui.label(RichText::new("Stopped.").weak().small());
                }
                _ => {}
            }
            ui.add_space(6.0);
        }
        _ => {}
    }
    ui.add_space(4.0);
}

/// The size of a model whose name leaves it out, to show after the name.
fn model_size(provider: &str, model: &str) -> &'static str {
    match (provider, model) {
        ("venice", "gemma-4-uncensored") => " (26B MoE)",
        _ => "",
    }
}

/// How a model is listed: its provider, its name, and its size if known.
fn model_label(model: &Value) -> String {
    let (provider, id) = (text(model, "providerID"), text(model, "id"));
    format!("{provider} / {}{}", model["name"].as_str().unwrap_or(&id), model_size(&provider, &id))
}

/// Whether a model has every word of a search in its label or id.
fn model_matches(model: &Value, search: &str) -> bool {
    let all = format!("{} {}", model_label(model), text(model, "id")).to_lowercase();
    search.to_lowercase().split_whitespace().all(|word| all.contains(word))
}

/// What to know before choosing a model: its price in dollars per million
/// tokens, and whether it can't use tools (so can't edit files or run
/// commands). A price that is unknown or zero is left out.
fn model_note(model: &Value) -> String {
    let dollars = |v: f64| {
        let short = format!("{v:.3}");
        format!("${}", short.strip_suffix('0').unwrap_or(&short))
    };
    let price = &model["cost"][0];
    let (input, output) = (price["input"].as_f64().unwrap_or(0.0), price["output"].as_f64().unwrap_or(0.0));
    let mut notes = Vec::new();
    if model["capabilities"]["tools"] == false {
        notes.push("no tools".to_string());
    }
    if input + output > 0.0 {
        notes.push(format!("{} in, {} out", dollars(input), dollars(output)));
    }
    notes.join("  ")
}

/// The model dropdown, with a search box. Returns the model picked now.
fn model_picker(ui: &mut egui::Ui, models: &[Value], chosen: Option<&(String, String)>) -> Option<(String, String)> {
    let pair = |m: &Value| (text(m, "providerID"), text(m, "id"));
    let shown = match chosen {
        Some(c) => models.iter().find(|m| pair(m) == *c).map(model_label).unwrap_or_else(|| format!("{} / {}{}", c.0, c.1, model_size(&c.0, &c.1))),
        None if models.is_empty() => "No model: add a provider key in Settings".into(),
        None => "Choose a model".into(),
    };
    // The search lasts as long as the list is open.
    let key = egui::Id::unique("model search");
    let saved = ui.data(|d| d.get_temp::<String>(key));
    let combo = egui::ComboBox::from_id_salt("model").selected_text(clip(&shown, 46)).width(300.0).height(460.0).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    let open = combo.show_ui(ui, |ui| {
        ui.set_min_width(520.0);
        let opened = saved.is_none();
        let mut search = saved.unwrap_or_default();
        let field = ui.add(TextEdit::singleline(&mut search).hint_text("Search models").desired_width(f32::INFINITY));
        if opened {
            field.request_focus();
        }
        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let found: Vec<&Value> = models.iter().filter(|m| model_matches(m, &search)).collect();
        let mut picked = None;
        if enter && !search.trim().is_empty() {
            picked = found.first().map(|m| pair(m));
        }
        if found.is_empty() {
            ui.label(RichText::new(if models.is_empty() { "No models yet." } else { "No model matches." }).weak());
        }
        ScrollArea::vertical().max_height(400.0).auto_shrink([false, true]).show(ui, |ui| {
            for m in found {
                let this = pair(m);
                let current = chosen == Some(&this);
                let note = RichText::new(model_note(m));
                let row = egui::Button::selectable(current, model_label(m)).right_text(if current { note } else { note.weak() });
                if ui.add(row).on_hover_text("Prices are per million tokens").clicked() {
                    picked = Some(this);
                }
            }
        });
        ui.data_mut(|d| d.insert_temp(key, search));
        if picked.is_some() {
            ui.close();
        }
        picked
    });
    if open.inner.is_none() {
        ui.data_mut(|d| d.remove::<String>(key));
    }
    open.inner.flatten()
}

/// Selecting and copying chat text.
///
/// egui can select text in labels by itself, but it loses the selection
/// once either end is scrolled out of view, copies the whole text when
/// nothing was dragged over, and keeps the selection of a chat that is no
/// longer on screen. So the chat keeps its own: what [`chat_label`] draws
/// is selected here, and only what is highlighted is ever copied.
///
/// It also shows the right-click menu on selected text, as a press would
/// otherwise start a new selection.
#[derive(Default)]
struct Selected {
    /// Chat text laid out last frame, top to bottom.
    labels: Vec<Drawn>,
    /// Where the selection was started, and where it was dragged to.
    held: Option<(End, End)>,
    /// The primary button is still down after starting a selection.
    dragging: bool,
    /// The selected text as last read, for when an end of it is folded away.
    last: String,
    /// The project and chat on screen: another one starts with nothing selected.
    page: (String, String),
    menu: Option<CopyMenu>,
    /// Text to put on the clipboard this frame.
    copy: Option<String>,
    /// The release of a press this took.
    swallow: Option<egui::PointerButton>,
    /// Ctrl+A outside a text box: the whole chat is selected.
    all: bool,
}

/// One piece of chat text as drawn.
struct Drawn {
    id: egui::Id,
    /// The visible part only: what scrolled out of view is clipped away.
    rect: egui::Rect,
    /// All of the message or code it belongs to.
    whole: String,
    pos: egui::Pos2,
    galley: Arc<egui::Galley>,
    painter: egui::Painter,
    /// Kept free under the text, for the highlight.
    under: egui::layers::ShapeIdx,
}

/// One end of a selection: a place in one piece of chat text.
#[derive(Clone)]
struct End {
    id: egui::Id,
    galley: Arc<egui::Galley>,
    /// In characters.
    at: usize,
}

impl End {
    fn new(label: &Drawn, at: usize) -> End {
        End { id: label.id, galley: label.galley.clone(), at }
    }
}

impl Selected {
    /// Whether text out of view has to be drawn too, to be selected or copied.
    fn needs_all(&self) -> bool {
        self.all || self.dragging || self.held.as_ref().is_some_and(|(a, b)| a.id != b.id || a.at != b.at)
    }

    fn all_text(&self) -> String {
        self.labels.iter().map(|l| l.whole.trim()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n")
    }

    fn clear(&mut self) {
        self.held = None;
        self.dragging = false;
        self.last.clear();
        self.all = false;
    }

    /// Which label an end is in now. A reply still coming in grows, and is
    /// drawn anew once it is stored, so the text decides where the id can't.
    fn find(&self, end: &End) -> Option<usize> {
        let text = end.galley.text();
        let same = |l: &Drawn| Arc::ptr_eq(&l.galley, &end.galley) || l.galley.text() == text;
        let grown = |l: &Drawn| l.galley.text().starts_with(chars(text, 0, end.at));
        self.labels
            .iter()
            .position(|l| l.id == end.id && same(l))
            .or_else(|| self.labels.iter().position(|l| l.id == end.id && end.at > 0 && grown(l)))
            .or_else(|| self.labels.iter().position(same))
    }

    /// The selected part of each label, first to last: label, from, to.
    fn parts(&self) -> Option<Vec<(usize, usize, usize)>> {
        let (a, b) = self.held.as_ref()?;
        let (a, b) = ((self.find(a)?, a.at), (self.find(b)?, b.at));
        let (from, to) = (a.min(b), a.max(b));
        Some(
            (from.0..=to.0)
                .map(|i| {
                    let start = if i == from.0 { from.1 } else { 0 };
                    let end = if i == to.0 { to.1 } else { self.labels[i].galley.text().chars().count() };
                    (i, start, end)
                })
                .filter(|(_, start, end)| start < end)
                .collect(),
        )
    }

    /// The text to copy: exactly what is highlighted, or nothing.
    fn text(&self) -> String {
        if self.all {
            return self.all_text();
        }
        if self.held.is_none() {
            return String::new();
        }
        let Some(parts) = self.parts() else { return self.last.clone() };
        parts.iter().map(|&(i, start, end)| chars(self.labels[i].galley.text(), start, end)).collect::<Vec<_>>().join("\n\n")
    }

    /// The place in the chat text nearest to a point.
    fn nearest(&self, at: egui::Pos2) -> Option<End> {
        let seen = || self.labels.iter().filter(|l| l.rect.is_positive());
        let label = seen().filter(|l| l.rect.top() <= at.y).last().or_else(|| seen().next())?;
        Some(End::new(label, label.galley.cursor_from_pos(at - label.pos).index.0))
    }

    /// A press on a label: a new selection, or with Shift the end of the
    /// one there is. Two clicks take the word, three the line.
    fn press(&mut self, id: egui::Id, at: egui::Pos2, clicks: u8, shift: bool) {
        let Some(label) = self.labels.iter().find(|l| l.id == id) else { return };
        let spot = label.galley.cursor_from_pos(at - label.pos).index.0;
        let end = End::new(label, spot);
        self.dragging = clicks == 1;
        let kept = self.held.take().filter(|_| shift);
        self.held = Some(match kept {
            Some((start, _)) => (start, end),
            None => {
                let (from, to) = match clicks {
                    1 => (spot, spot),
                    2 => word_at(label.galley.text(), spot),
                    _ => line_at(label.galley.text(), spot),
                };
                (End::new(label, from), End::new(label, to))
            }
        });
    }
}

/// The characters of `text` from one place to another.
fn chars(text: &str, from: usize, to: usize) -> &str {
    let byte = |n: usize| text.char_indices().nth(n).map(|(i, _)| i).unwrap_or(text.len());
    &text[byte(from)..byte(to.max(from))]
}

fn word_at(text: &str, at: usize) -> (usize, usize) {
    let all: Vec<char> = text.chars().collect();
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '\'';
    let at = at.min(all.len());
    let from = at - all[..at].iter().rev().take_while(|c| word(**c)).count();
    let to = at + all[at..].iter().take_while(|c| word(**c)).count();
    if from == to {
        return (at, (at + 1).min(all.len()));
    }
    (from, to)
}

fn line_at(text: &str, at: usize) -> (usize, usize) {
    let all: Vec<char> = text.chars().collect();
    let at = at.min(all.len());
    let from = at - all[..at].iter().rev().take_while(|c| **c != '\n').count();
    (from, at + all[at..].iter().take_while(|c| **c != '\n').count())
}

#[derive(Clone)]
struct CopyMenu {
    at: egui::Pos2,
    selected: String,
    whole: String,
    /// Where its two items were drawn: copy the selection, copy all.
    items: [egui::Rect; 2],
}

impl egui::plugin::Plugin for Selected {
    fn debug_name(&self) -> &'static str {
        "anoncode copy menu"
    }

    fn input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        use egui::{Event, PointerButton};
        let in_text_box = ctx.text_edit_focused();
        let mut keep = Vec::with_capacity(input.events.len());
        for event in std::mem::take(&mut input.events) {
            match &event {
                Event::PointerButton { button, pressed: false, .. } if self.swallow == Some(*button) => {
                    self.swallow = None;
                    continue;
                }
                Event::Key { key: egui::Key::A, pressed: true, modifiers, .. } if (modifiers.ctrl || modifiers.command) && !in_text_box && !self.labels.is_empty() => {
                    self.clear();
                    self.all = true;
                    ctx.with_plugin(|l: &mut egui::text_selection::LabelSelectionState| l.clear_selection());
                    ctx.request_repaint();
                    continue;
                }
                Event::Copy | Event::Cut if !in_text_box && (self.all || self.held.is_some()) => {
                    self.copy = Some(self.text()).filter(|t| !t.is_empty());
                    continue;
                }
                Event::PointerButton { pos, button: PointerButton::Secondary, pressed: true, .. } => {
                    let selected = self.text();
                    if let Some(label) = self.labels.iter().find(|l| !selected.is_empty() && l.rect.contains(*pos) && ctx.layer_id_at(*pos) == Some(l.painter.layer_id())) {
                        self.menu = Some(CopyMenu { at: *pos, selected, whole: label.whole.clone(), items: [egui::Rect::NOTHING; 2] });
                        self.swallow = Some(PointerButton::Secondary);
                        continue;
                    }
                }
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers } => {
                    if let Some(menu) = self.menu.take() {
                        if let Some(i) = menu.items.iter().position(|r| r.contains(*pos)) {
                            self.copy = Some(if i == 0 { menu.selected } else { menu.whole });
                            self.swallow = Some(PointerButton::Primary);
                            continue;
                        }
                    }
                    // A press on chat text starts the next one, in `chat_label`.
                    if modifiers.shift {
                        self.all = false;
                        // Beside a line, its end counts, as in any editor.
                        let beside = self.labels.iter().any(|l| l.rect.y_range().contains(pos.y) && l.painter.clip_rect().contains(*pos) && ctx.layer_id_at(*pos) == Some(l.painter.layer_id()));
                        if let Some((end, (start, _))) = self.nearest(*pos).filter(|_| beside).zip(self.held.take_if(|_| beside)) {
                            self.held = Some((start, end));
                        }
                    } else {
                        self.clear();
                    }
                }
                Event::Text(_) => self.clear(),
                Event::Key { key: egui::Key::Escape, pressed: true, .. } => {
                    self.menu = None;
                    self.clear();
                }
                Event::MouseWheel { .. } => self.menu = None,
                _ => {}
            }
            keep.push(event);
        }
        input.events = keep;
    }

    fn on_begin_pass(&mut self, _ui: &mut Ui) {
        self.labels.clear();
    }

    /// Follows the drag and shows what is selected.
    fn on_end_pass(&mut self, ui: &mut Ui) {
        let (down, released, at, clicked, shift) = ui.input(|i| {
            let p = &i.pointer;
            (p.primary_down(), p.primary_released(), p.interact_pos(), p.primary_clicked() && !p.button_double_clicked(egui::PointerButton::Primary) && !p.button_triple_clicked(egui::PointerButton::Primary), i.modifiers.shift)
        });
        // Other text in the window is egui's to select. A plain click there
        // selects nothing, but egui would copy all of it.
        if clicked && !shift {
            ui.ctx().with_plugin(|l: &mut egui::text_selection::LabelSelectionState| l.clear_selection());
        }
        if self.dragging && (down || released) {
            if let Some((end, (start, _))) = at.and_then(|at| self.nearest(at)).zip(self.held.take()) {
                self.held = Some((start, end));
            }
        }
        self.dragging &= down;
        let color = ui.visuals().selection.bg_fill;
        if self.all {
            for label in self.labels.iter().filter(|l| l.rect.is_positive()) {
                label.painter.set(label.under, egui::Shape::rect_filled(label.rect, 2.0, color));
            }
            return;
        }
        let Some(parts) = self.parts() else { return };
        self.last = self.text();
        for (i, start, end) in parts {
            let label = &self.labels[i];
            if !label.rect.is_positive() {
                continue;
            }
            let mut first = 0;
            let mut shapes = Vec::new();
            for row in &label.galley.rows {
                let (seen, all) = (row.char_count_excluding_newline().0, row.char_count_including_newline().0);
                let (from, to) = (start.max(first), end.min(first + all));
                if from < to {
                    let x = |n: usize| row.pos.x + row.x_offset(egui::text::CharIndex((n - first).min(seen)));
                    // A selected line end shows as a little more than the text.
                    let more = if to > first + seen { row.height() / 3.0 } else { 0.0 };
                    let rect = egui::Rect::from_min_max(egui::pos2(x(from), row.min_y()), egui::pos2(x(to) + more, row.max_y()));
                    shapes.push(egui::Shape::rect_filled(rect.translate(label.pos.to_vec2()), 0.0, color));
                }
                first += all;
            }
            label.painter.set(label.under, egui::Shape::Vec(shapes));
        }
    }
}

/// Draws the copy menu, if open, and copies what it was asked to.
fn selected_menu(ctx: &egui::Context) {
    let (menu, copy) = ctx.with_plugin(|s: &mut Selected| (s.menu.clone(), s.copy.take())).unwrap_or_default();
    if let Some(text) = copy {
        ctx.copy_text(text);
    }
    let Some(menu) = menu else { return };
    let items = egui::Area::new(egui::Id::unique("anoncode-copy-menu"))
        .order(egui::Order::Foreground)
        .fixed_pos(menu.at)
        .show(ctx, |ui| {
            egui::Frame::menu(ui.style())
                .show(ui, |ui| {
                    ui.set_min_width(150.0);
                    let copy = ui.add(egui::Button::new("Copy").shortcut_text("Ctrl+C").frame(false)).rect;
                    let all = ui.add(egui::Button::new("Copy all of this").frame(false)).rect;
                    [copy, all]
                })
                .inner
        })
        .inner;
    ctx.with_plugin(|s: &mut Selected| {
        if let Some(m) = &mut s.menu {
            m.items = items;
        }
    });
}

/// Chat text: drag to select, then Ctrl+C or right-click to copy. Without
/// a selection the right-click menu copies all of it.
fn chat_label(ui: &mut Ui, label: egui::Label, whole: &str) {
    let (pos, galley, response) = label.selectable(true).layout_in_ui(ui);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Label, ui.is_enabled(), galley.text()));
    let under = ui.painter().add(egui::Shape::Noop);
    if ui.is_rect_visible(response.rect) {
        ui.painter().galley(pos, galley.clone(), ui.visuals().text_color());
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
    }
    let drawn = Drawn { id: response.id, rect: response.interact_rect, whole: whole.to_string(), pos, galley, painter: ui.painter().clone(), under };
    let press = ui.input(|i| i.pointer.primary_pressed().then(|| (i.pointer.interact_pos(), i.modifiers.shift)));
    let pressed = press.filter(|_| response.is_pointer_button_down_on()).and_then(|(at, shift)| Some((at?, shift)));
    let clicks = if response.triple_clicked() { 3 } else if response.double_clicked() { 2 } else { 1 };
    let released = response.interact_pointer_pos().filter(|_| clicks > 1);
    let from_here = ui.ctx().with_plugin(|s: &mut Selected| {
        s.labels.push(drawn);
        if let Some((at, shift)) = pressed {
            s.press(response.id, at, 1, shift);
        }
        // egui counts clicks as the button comes up.
        if let Some(at) = released {
            s.press(response.id, at, clicks, false);
        }
        s.dragging && s.held.as_ref().is_some_and(|(start, _)| start.id == response.id)
    });
    // Dragged past the edge of the chat: scroll on.
    if let (Some(true), Some(at)) = (from_here, ui.input(|i| i.pointer.interact_pos())) {
        let view = ui.clip_rect();
        let past = (at.y - view.bottom()).max(0.0) + (at.y - view.top()).min(0.0);
        if past != 0.0 {
            ui.scroll_with_delta(egui::vec2(0.0, -past.clamp(-40.0, 40.0)));
            ui.ctx().request_repaint();
        }
    }
    response.context_menu(|ui| {
        if ui.button("Copy all of this").clicked() {
            ui.ctx().copy_text(whole.to_string());
            ui.close();
        }
    });
}

/// The right-click menu on a text box: cut, copy, paste and select all,
/// as Ctrl+X, Ctrl+C, Ctrl+V and Ctrl+A do. A password can only be pasted
/// and selected.
fn edit_menu(response: &egui::Response, text: &mut String, password: bool) {
    edit_menu_spell(response, text, password, None);
}

/// The message box laid out with misspelled words underlined in red.
fn spell_layout(ui: &Ui, text: &str, wrap_width: f32, cursor: Option<usize>) -> std::sync::Arc<egui::Galley> {
    use egui::text::{LayoutJob, TextFormat};
    let font = egui::TextStyle::Body.resolve(ui.style());
    let color = ui.visuals().override_text_color.unwrap_or_else(|| ui.visuals().widgets.inactive.text_color());
    let line_height = ui.fonts_mut(|f| f.row_height(&font)) + ui.spacing().extra_text_line_spacing;
    let plain = TextFormat { font_id: font.clone(), color, line_height: Some(line_height), ..Default::default() };
    let marked = TextFormat { underline: egui::Stroke::new(1.5, Color32::from_rgb(230, 70, 70)), ..plain.clone() };
    let mut job = LayoutJob::default();
    let mut at = 0;
    for range in crate::spell::misspelled(text, cursor) {
        job.append(&text[at..range.start], 0.0, plain.clone());
        job.append(&text[range.clone()], 0.0, marked.clone());
        at = range.end;
    }
    job.append(&text[at..], 0.0, plain);
    job.wrap.max_width = wrap_width;
    job.keep_trailing_whitespace = true;
    ui.fonts_mut(|f| f.layout_job(job))
}

/// The right-click menu on a text box, with spelling fixes at the top when
/// it was opened on a misspelled word (`spell`: the box's text as laid out,
/// and where). Returns a word the person added to the dictionary.
fn edit_menu_spell(response: &egui::Response, text: &mut String, password: bool, spell: Option<(&std::sync::Arc<egui::Galley>, egui::Pos2)>) -> Option<String> {
    use egui::text::{CCursor, CCursorRange};
    let spell_key = response.id.with("misspelled word");
    if let (true, Some((galley, at))) = (response.secondary_clicked(), spell) {
        let found = response.ctx.input(|i| i.pointer.interact_pos()).and_then(|pos| {
            let char_at = galley.cursor_from_pos(pos - at).index.0;
            let byte = text.char_indices().nth(char_at).map_or(text.len(), |(i, _)| i);
            crate::spell::misspelled(text, None).into_iter().find(|r| r.start <= byte && byte <= r.end)
        });
        response.ctx.data_mut(|d| match &found {
            Some(range) => {
                d.insert_temp(spell_key, (range.clone(), text[range.clone()].to_string()));
            }
            None => d.remove::<(std::ops::Range<usize>, String)>(spell_key),
        });
    }
    let word = response.ctx.data(|d| d.get_temp::<(std::ops::Range<usize>, String)>(spell_key)).filter(|(r, w)| text.get(r.clone()) == Some(w.as_str()));
    let mut added = None;
    let ctx = response.ctx.clone();
    let id = response.id;
    // The right button's press moves the cursor and drops the selection,
    // as any press does; the selection from before it is put back.
    let before = id.with("before right-click");
    let right = ctx.input(|i| i.pointer.button_down(egui::PointerButton::Secondary) || i.pointer.button_released(egui::PointerButton::Secondary));
    if ctx.memory(|m| m.has_focus(id)) && ctrl_a(&ctx) {
        select_all(&ctx, id, text);
    }
    if let Some(mut state) = egui::text_edit::TextEditState::load(&ctx, id) {
        if response.secondary_clicked() {
            if let Some(range) = ctx.data(|d| d.get_temp::<CCursorRange>(before)) {
                state.cursor.set_char_range(Some(range));
                state.store(&ctx, id);
                ctx.memory_mut(|m| m.request_focus(id));
            }
        } else if !right && ctx.memory(|m| m.has_focus(id)) {
            // Only while focused: pressing a menu item takes the focus, and
            // with it the selection, before the item acts.
            if let Some(range) = state.cursor.char_range() {
                ctx.data_mut(|d| d.insert_temp(before, range));
            }
        }
    }
    response.context_menu(|ui| {
        let mut state = egui::text_edit::TextEditState::load(&ctx, id).unwrap_or_default();
        // Opened on a misspelled word: what it might have been, to click.
        if let Some((range, word)) = &word {
            let fixes = crate::spell::suggest(word);
            if fixes.is_empty() {
                ui.add_enabled(false, egui::Button::new(RichText::new("No suggestions").italics()));
            }
            for fix in fixes {
                if ui.button(RichText::new(&fix).strong()).clicked() {
                    text.replace_range(range.clone(), &fix);
                    let end = text[..range.start].chars().count() + fix.chars().count();
                    state.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(end))));
                    state.store(&ctx, id);
                    ctx.memory_mut(|m| m.request_focus(id));
                    ctx.data_mut(|d| d.remove::<CCursorRange>(before));
                    ui.close();
                    return;
                }
            }
            if ui.button(format!("Add \"{word}\" to dictionary")).clicked() {
                crate::spell::add(word);
                added = Some(word.clone());
                ui.close();
                return;
            }
            ui.separator();
        }
        let range = ctx.data(|d| d.get_temp::<CCursorRange>(before)).or(state.cursor.char_range());
        let [a, b] = range.map_or([CCursor::new(0); 2], |r| r.sorted_cursors()).map(|c| c.index.0.min(text.chars().count()));
        let byte = |c: usize| text.char_indices().nth(c).map_or(text.len(), |(i, _)| i);
        let (start, end) = (byte(a), byte(b));
        let has = start < end && !password;
        let place = |state: &mut egui::text_edit::TextEditState, from: usize, to: usize| {
            state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(from), CCursor::new(to))));
            ctx.memory_mut(|m| m.request_focus(id));
        };
        if ui.add_enabled(has, egui::Button::new("Cut").shortcut_text("Ctrl+X")).clicked() {
            ctx.copy_text(text[start..end].to_string());
            text.replace_range(start..end, "");
            place(&mut state, a, a);
            ui.close();
        }
        if ui.add_enabled(has, egui::Button::new("Copy").shortcut_text("Ctrl+C")).clicked() {
            ctx.copy_text(text[start..end].to_string());
            place(&mut state, a, b);
            ui.close();
        }
        if ui.add(egui::Button::new("Paste").shortcut_text("Ctrl+V")).clicked() {
            if let Some(pasted) = arboard::Clipboard::new().and_then(|mut c| c.get_text()).ok().filter(|t| !t.is_empty()) {
                text.replace_range(start..end, &pasted);
                let at = a + pasted.chars().count();
                place(&mut state, at, at);
            }
            ui.close();
        }
        if ui.add_enabled(!text.is_empty(), egui::Button::new("Select all").shortcut_text("Ctrl+A")).clicked() {
            place(&mut state, 0, text.chars().count());
            ui.close();
        }
        state.store(&ctx, id);
    });
    added
}

/// While text is being selected by dragging past the top or bottom of the
/// scroll area `ui` is in, scrolls that way, faster the further out the
/// pointer is, so text out of view can be selected too.
fn drag_scroll(ui: &Ui, dragging: bool) {
    let Some(pointer) = ui.ctx().pointer_interact_pos().filter(|_| dragging) else { return };
    let view = ui.clip_rect();
    let past = if pointer.y < view.top() {
        view.top() - pointer.y
    } else if pointer.y > view.bottom() {
        view.bottom() - pointer.y
    } else {
        return;
    };
    // Points a second: a slow start near the edge, quick further out.
    let speed = (past.abs() * 12.0 + 80.0).min(2400.0) * past.signum();
    let dt = ui.input(|i| i.stable_dt).min(0.1);
    ui.scroll_with_delta(egui::vec2(0.0, speed * dt));
    ui.ctx().request_repaint();
}

/// Puts the cursor in a field when nothing else has it.
///
/// Not `!response.has_focus()`: that is also false while the window itself
/// is not focused, and some window managers never say it is. Asking for
/// focus every frame resets the input method each time (egui interrupts
/// it on every request), which loses key presses and keeps the window
/// too busy to close.
fn focus_once(response: &egui::Response) {
    if response.ctx.memory(|m| m.focused().is_none()) {
        response.request_focus();
    }
}

/// Something was typed or pasted while no text field had the cursor: after a click on the chat, say. It belongs in the
/// message box rather than nowhere.
fn stray_typing(ctx: &egui::Context) -> bool {
    let holder = ctx.memory(|m| m.focused());
    if holder.is_some_and(|id| egui::text_edit::TextEditState::load(ctx, id).is_some()) {
        return false;
    }
    // Something shown over the chat has the keys.
    let covered = ctx.memory(|m| m.top_modal_layer().is_some()) || egui::Popup::is_any_open(ctx) || ctx.data(|d| d.get_temp::<egui::TextureHandle>(viewer_id())).is_some();
    // Space presses a button that has the focus.
    let typed = |t: &str| !t.is_empty() && (holder.is_none() || t != " ");
    !covered && ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Text(t) | egui::Event::Paste(t) if typed(t))))
}

/// Ctrl+A was pressed this frame.
fn ctrl_a(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Key { key: Key::A, pressed: true, modifiers, .. } if modifiers.ctrl || modifiers.command)))
}

/// Focuses a text box with all of its text selected.
fn select_all(ctx: &egui::Context, id: egui::Id, text: &str) {
    use egui::text::{CCursor, CCursorRange};
    let mut state = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
    state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(text.chars().count()))));
    state.store(ctx, id);
    ctx.data_mut(|d| d.insert_temp(id.with("before right-click"), CCursorRange::two(CCursor::new(0), CCursor::new(text.chars().count()))));
    ctx.memory_mut(|m| m.request_focus(id));
}

/// Part of a reply as it is being written. Thinking goes straight into the same collapsed
/// "Thinking" header the stored reply uses (same id, so opening it while it streams keeps it
/// open), never shown expanded first.
fn live_part(ui: &mut Ui, ordinal: u64, reasoning: bool, body: &str) {
    if reasoning {
        let cleaned = crate::tidy::thinking(body);
        let body = cleaned.as_str();
        if !body.trim().is_empty() {
            let words = body.split_whitespace().count();
            egui::CollapsingHeader::new(RichText::new(format!("Thinking…  ({words} words)")).weak().small())
                .id_salt(("think", ordinal as usize))
                .show(ui, |ui| {
                    chat_label(ui, egui::Label::new(RichText::new(body).weak()), body);
                });
        }
        return;
    }
    prose(ui, &crate::tidy::tidy(body));
}

/// A command running now.
#[derive(Clone, Debug, Default)]
pub struct RunningShell {
    id: String,
    command: String,
    /// When it started, in milliseconds since 1970.
    started: f64,
    /// The end of what it has printed.
    tail: String,
    /// When it ended (0: still running), and how.
    ended: f64,
    outcome: String,
}

/// How much of a command's output the task list shows.
const TASK_OUTPUT: u64 = 60_000;

fn now_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as f64).unwrap_or(0.0)
}

/// How a command ended, in a word or two. One the server no longer has was stopped by hand.
fn outcome(info: Option<&Value>) -> String {
    let Some(info) = info else { return "stopped".to_string() };
    match (info["status"].as_str().unwrap_or(""), info["exit"].as_i64()) {
        ("exited", Some(0)) => "finished".to_string(),
        ("exited", Some(code)) if info["signal"].is_null() => format!("failed (exit {code})"),
        ("timeout", _) => "stopped at its time limit".to_string(),
        _ => "stopped".to_string(),
    }
}

/// Output as a terminal would leave it: a progress line rewritten in place shows its last state only.
fn settled(output: &str) -> String {
    output.lines().map(|line| line.trim_end_matches('\r').rsplit('\r').next().unwrap_or("")).collect::<Vec<_>>().join("\n")
}

/// The task list: commands running now, then ended ones, and the output of the one picked. Returns one to stop.
fn tasks(ui: &mut Ui, running: &[RunningShell], ended: &[RunningShell], picked: &mut String) -> Option<String> {
    let mut kill = None;
    if running.is_empty() && ended.is_empty() {
        ui.label(RichText::new("Nothing is running.").weak());
        return None;
    }
    if !running.iter().chain(ended).any(|s| s.id == *picked) {
        *picked = running.first().or(ended.first()).map(|s| s.id.clone()).unwrap_or_default();
    }
    ScrollArea::vertical().id_salt("task-list").max_height(150.0).show(ui, |ui| {
        for shell in running.iter().chain(ended) {
            ui.push_id(&shell.id, |ui| {
                ui.horizontal(|ui| {
                    if shell.ended == 0.0 && round_button(ui, Icon::Stop, true).on_hover_text("Kill this command (and what it started)").clicked() {
                        kill = Some(shell.id.clone());
                    }
                    let state = if shell.ended == 0.0 { format!("running {}", shell.elapsed()) } else { format!("{} · {}", shell.outcome, shell.elapsed()) };
                    let color = if shell.outcome.starts_with("failed") { ui.visuals().error_fg_color } else { ui.visuals().weak_text_color() };
                    ui.label(RichText::new(state).small().color(color));
                    let name = RichText::new(shell.command.lines().next().unwrap_or("")).monospace().small();
                    if ui.add(egui::Button::selectable(shell.id == *picked, name).truncate()).clicked() {
                        *picked = shell.id.clone();
                    }
                });
            });
        }
    });
    ui.separator();
    if let Some(shell) = running.iter().chain(ended).find(|s| s.id == *picked) {
        let output = settled(&shell.tail);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Output").small().strong());
            if ui.small_button("Copy").clicked() {
                ui.ctx().copy_text(output.clone());
            }
        });
        ScrollArea::both().id_salt(("task-output", &shell.id)).auto_shrink(false).max_height(240.0).stick_to_bottom(true).show(ui, |ui| {
            let shown = if output.trim().is_empty() { "(nothing printed yet)" } else { output.as_str() };
            ui.add(egui::Label::new(RichText::new(shown).monospace().small()).extend());
        });
    }
    kill
}

impl RunningShell {
    fn seconds(&self) -> u64 {
        let until = if self.ended > 0.0 { self.ended } else { now_ms() };
        ((until - self.started) / 1000.0).max(0.0) as u64
    }

    /// Whether it has run long enough to be worth a box and a stop button: for a command that ends at once they would
    /// only flash past.
    fn lasting(&self) -> bool {
        self.seconds() >= 3
    }

    fn elapsed(&self) -> String {
        let secs = self.seconds();
        if secs < 60 { format!("{secs}s") } else if secs < 3600 { format!("{}m {:02}s", secs / 60, secs % 60) } else { format!("{}h {:02}m", secs / 3600, secs / 60 % 60) }
    }

    /// Its last few lines, for under its name.
    fn last_lines(&self, n: usize) -> String {
        let lines: Vec<&str> = self.tail.trim_end().lines().collect();
        lines[lines.len().saturating_sub(n)..].join("\n")
    }
}

/// Where the timeline finds the running commands, and leaves a kill asked for there.
fn running_id() -> egui::Id {
    egui::Id::unique("anoncode-running-shells")
}
fn kill_id() -> egui::Id {
    egui::Id::unique("anoncode-kill-shell")
}

/// One running command: a stop button, the time it has run, and the end
/// of its output. Returns true when the stop button was clicked.
fn running_row(ui: &mut Ui, shell: &RunningShell, name: bool) -> bool {
    let mut kill = false;
    ui.horizontal(|ui| {
        kill = round_button(ui, Icon::Stop, true).on_hover_text("Kill this command (and what it started)").clicked();
        ui.label(RichText::new(format!("running {}", shell.elapsed())).small().color(ui.visuals().weak_text_color()));
        if name {
            ui.add(egui::Label::new(RichText::new(shell.command.lines().next().unwrap_or("")).monospace().small()).truncate());
        }
    });
    let tail = shell.last_lines(if name { 1 } else { 4 });
    let shown = if tail.is_empty() { "(nothing printed yet)".to_string() } else { tail };
    ui.add(egui::Label::new(RichText::new(shown).monospace().small().color(ui.visuals().weak_text_color())).wrap());
    kill
}

/// What a tool call did, in plain words: "Ran cargo test", "Read gui.rs".
fn tool_title(name: &str, input: &Value, running: bool) -> String {
    let hint = ["path", "command", "pattern", "query", "url", "description"].iter().find_map(|k| input[*k].as_str()).unwrap_or("");
    // A path's last two parts say which file; the whole of it is under the fold.
    let file = || {
        let parts: Vec<&str> = hint.split('/').filter(|p| !p.is_empty()).collect();
        if parts.len() > 2 { format!("…/{}", parts[parts.len() - 2..].join("/")) } else { hint.to_string() }
    };
    let (now, then, what) = match name {
        "shell" | "bash" => ("Running", "Ran", hint.lines().next().unwrap_or("").to_string()),
        "read" => ("Reading", "Read", file()),
        "edit" | "patch" => ("Editing", "Edited", file()),
        "write" => ("Writing", "Wrote", file()),
        "grep" => ("Searching for", "Searched for", input["pattern"].as_str().unwrap_or(hint).to_string()),
        "glob" => ("Finding files", "Found files", input["pattern"].as_str().unwrap_or(hint).to_string()),
        "webfetch" => ("Opening", "Opened", hint.to_string()),
        "websearch" => ("Searching the web for", "Searched the web for", hint.to_string()),
        "subagent" => ("Helper agent working:", "Helper agent:", input["description"].as_str().unwrap_or(hint).to_string()),
        "todowrite" => ("Updating the to-do list", "Updated the to-do list", String::new()),
        "repo_map" => ("Mapping the project", "Mapped the project", hint.to_string()),
        _ => (name, name, hint.to_string()),
    };
    format!("{} {}", if running { now } else { then }, clip(&what, 80)).trim_end().to_string()
}

fn tool(ui: &mut Ui, index: usize, part: &Value) {
    let state = &part["state"];
    let status = state["status"].as_str().unwrap_or("");
    let input = &state["input"];
    // A look at running work that was turned down: the agent has to wait, nothing went wrong.
    let waits = status == "error" && state["error"]["message"].as_str().is_some_and(|e| e.contains(WAITING));
    let mark = match status {
        "completed" => "",
        "error" => "  · failed",
        _ => " …",
    };
    // A command that failed did run; an edit that failed changed nothing.
    let name = text(part, "name");
    let ran = status == "completed" || (status == "error" && matches!(name.as_str(), "shell" | "bash"));
    let title = if waits { format!("Skipped a check, still running: {}", clip(input["command"].as_str().or(input["path"].as_str()).unwrap_or(""), 80)) } else { format!("{}{mark}", tool_title(&name, input, !ran)) };
    let color = if status == "error" && !waits { ui.visuals().error_fg_color } else { ui.visuals().weak_text_color() };
    // A command still running: how long it has run, what it has printed so
    // far and a stop button, under its name and outside the fold.
    let shell_id = state["metadata"]["shellID"].as_str().or(part["metadata"]["shellID"].as_str()).unwrap_or("");
    let command = input["command"].as_str().unwrap_or("");
    let running = if status == "running" || status == "pending" {
        ui.data(|d| d.get_temp::<Vec<RunningShell>>(running_id())).unwrap_or_default().into_iter().filter(RunningShell::lasting).find(|s| (!shell_id.is_empty() && s.id == shell_id) || (!command.is_empty() && s.command == command))
    } else {
        None
    };
    egui::CollapsingHeader::new(fit(ui, RichText::new(title).small().color(color))).id_salt(("tool", index)).show(ui, |ui| {
        // A command is shown (and copied) as itself, not as JSON with its
        // quotes and line breaks escaped; the other arguments under it.
        let mut rest = input.clone();
        if let Some(command) = input["command"].as_str() {
            code_box(ui, command, command, true);
            if let Some(map) = rest.as_object_mut() {
                map.remove("command");
            }
        }
        if rest.as_object().is_none_or(|m| !m.is_empty()) {
            let pretty = serde_json::to_string_pretty(&rest).unwrap_or_default();
            code_box(ui, &clip(&pretty, 4000), &pretty, true);
        }
        let output: String = state["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n");
        if !output.is_empty() {
            code_box(ui, &clip(&output, 6000), &output, true);
        }
        if let Some(error) = state["error"]["message"].as_str() {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    });
    // Pictures it returned (a screenshot or render the agent read) show
    // under its name, outside the fold; a click shows one full size.
    let pictures: Vec<&str> = state["content"].as_array().into_iter().flatten().filter(|c| c["type"] == "file" && c["mime"].as_str().is_some_and(|m| m.starts_with("image/"))).filter_map(|c| c["uri"].as_str()).collect();
    if !pictures.is_empty() {
        egui::Frame::NONE.inner_margin(egui::Margin { left: 18, top: 2, bottom: 4, ..Default::default() }).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                for uri in pictures {
                    let Some(texture) = picture(ui.ctx(), uri) else {
                        ui.weak("(a picture that couldn't be shown)");
                        continue;
                    };
                    let shown = ui.add(egui::Image::new(&texture).max_size(egui::vec2(360.0, 220.0)).corner_radius(4.0).sense(egui::Sense::click()));
                    if shown.on_hover_cursor(egui::CursorIcon::ZoomIn).on_hover_text("Click to expand it: zoom with the wheel, drag to move").clicked() {
                        ui.data_mut(|d| d.insert_temp(viewer_id(), texture.clone()));
                    }
                }
            });
        });
    }
    if let Some(shell) = running {
        egui::Frame::NONE.inner_margin(egui::Margin { left: 18, ..Default::default() }).show(ui, |ui| {
            if running_row(ui, &shell, false) {
                ui.data_mut(|d| d.insert_temp(kill_id(), shell.id.clone()));
            }
        });
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }
}

/// Where a picture clicked in the chat waits to be shown full size.
fn viewer_id() -> egui::Id {
    egui::Id::unique("anoncode-picture-viewer")
}

/// A picture from a `data:` URI, decoded once and kept as a texture. None if
/// it can't be decoded (that is remembered too, so it isn't tried each frame).
fn picture(ctx: &egui::Context, uri: &str) -> Option<egui::TextureHandle> {
    let tail = &uri.as_bytes()[uri.len().saturating_sub(96)..];
    let key = egui::Id::unique("anoncode-picture").with((uri.len(), tail));
    if let Some(known) = ctx.data(|d| d.get_temp::<Option<egui::TextureHandle>>(key)) {
        return known;
    }
    let decoded = (|| {
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD.decode(uri.split_once(";base64,")?.1.trim()).ok()?;
        let image = image::load_from_memory(&bytes).ok()?;
        // Bigger than a texture may be: shrunk, which a screen can't show anyway.
        let image = if image.width() > 4096 || image.height() > 4096 { image.thumbnail(4096, 4096) } else { image };
        let rgba = image.to_rgba8();
        let size = [rgba.width() as usize, rgba.height() as usize];
        Some(ctx.load_texture("picture", egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()), egui::TextureOptions::LINEAR))
    })();
    ctx.data_mut(|d| d.insert_temp(key, decoded.clone()));
    decoded
}

/// How an expanded picture is looked at: its size on the screen against its own, and how far its middle is from the
/// middle of the view.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    scale: f32,
    offset: egui::Vec2,
}

impl Look {
    /// All of it in view, and never bigger than it is.
    fn fit(picture: egui::Vec2, view: egui::Vec2) -> Look {
        Look { scale: (view / picture).min_elem().min(1.0), offset: egui::Vec2::ZERO }
    }

    /// Zoomed by `factor`, keeping what is under `at` (from the middle of the view) where it is.
    fn zoom(self, factor: f32, at: egui::Vec2, picture: egui::Vec2, view: egui::Vec2) -> Look {
        let least = Look::fit(picture, view).scale;
        let scale = (self.scale * factor).clamp(least, 16.0);
        Look { scale, offset: at - (at - self.offset) * (scale / self.scale) }.held(picture, view)
    }

    fn drag(self, by: egui::Vec2, picture: egui::Vec2, view: egui::Vec2) -> Look {
        Look { offset: self.offset + by, ..self }.held(picture, view)
    }

    /// A side that fits stays in the middle; a longer one can't be dragged past its edges.
    fn held(self, picture: egui::Vec2, view: egui::Vec2) -> Look {
        let spare = ((picture * self.scale - view) / 2.0).max(egui::Vec2::ZERO);
        Look { offset: self.offset.clamp(-spare, spare), ..self }
    }
}

/// The picture clicked in the chat, over the window. The wheel or a pinch zooms where the pointer is, dragging moves
/// it, a double click goes between all of it and close up. A click beside it, Close or Escape closes it.
fn picture_viewer(ctx: &egui::Context) {
    let look_id = viewer_id().with("look");
    let Some(texture) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(viewer_id())) else { return };
    let view = (ctx.content_rect().size() * 0.94 - egui::vec2(24.0, 56.0)).max(egui::vec2(64.0, 64.0));
    let picture = texture.size_vec2();
    let whole = Look::fit(picture, view);
    // None: all of it, also when the window changes size.
    let mut look = ctx.data(|d| d.get_temp::<Look>(look_id)).map(|l| l.zoom(1.0, egui::Vec2::ZERO, picture, view));
    let shown = egui::Modal::new(egui::Id::unique("anoncode-picture-modal")).show(ctx, |ui| {
        let (rect, canvas) = ui.allocate_exact_size(view, egui::Sense::click_and_drag());
        let now = look.unwrap_or(whole);
        let place = |l: Look| egui::Rect::from_center_size(rect.center() + l.offset, picture * l.scale);
        let on_picture = canvas.interact_pointer_pos().is_some_and(|p| place(now).contains(p));
        if let Some(pointer) = canvas.hover_pos() {
            let factor = ui.input(|i| i.zoom_delta() * (i.smooth_scroll_delta().y * 0.0016).exp());
            if factor != 1.0 {
                look = Some(now.zoom(factor, pointer - rect.center(), picture, view));
            }
        }
        if canvas.dragged() {
            look = Some(look.unwrap_or(now).drag(canvas.drag_delta(), picture, view));
        }
        if canvas.double_clicked() && on_picture {
            let at = canvas.interact_pointer_pos().unwrap_or(rect.center()) - rect.center();
            let closer = (1.0 / now.scale).max(2.5);
            look = if now.scale > whole.scale * 1.01 { None } else { Some(now.zoom(closer, at, picture, view)) };
        }
        let beside = canvas.clicked() && !on_picture;
        let step = |look: Option<Look>, factor: f32| Some(look.unwrap_or(now).zoom(factor, egui::Vec2::ZERO, picture, view));
        let (closer, further, reset) = ui.input(|i| (i.key_pressed(egui::Key::Plus) || i.key_pressed(egui::Key::Equals), i.key_pressed(egui::Key::Minus), i.key_pressed(egui::Key::Num0)));
        if closer {
            look = step(look, 1.25);
        }
        if further {
            look = step(look, 0.8);
        }
        let closed = ui
            .horizontal(|ui| {
                ui.weak(format!("{} × {}", picture.x, picture.y));
                if ui.small_button("−").on_hover_text("Zoom out").clicked() {
                    look = step(look, 0.8);
                }
                ui.weak(format!("{:.0}%", now.scale * 100.0));
                if ui.small_button("+").on_hover_text("Zoom in").clicked() {
                    look = step(look, 1.25);
                }
                if ui.small_button("Fit").on_hover_text("Show all of it").clicked() || reset {
                    look = None;
                }
                ui.weak("Wheel to zoom, drag to move");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.button("Close").clicked()).inner
            })
            .inner;
        let now = look.unwrap_or(whole);
        let canvas = canvas.on_hover_cursor(match (canvas_held(ui), now.scale > whole.scale) {
            (true, true) => egui::CursorIcon::Grabbing,
            (false, true) => egui::CursorIcon::Grab,
            _ => egui::CursorIcon::Default,
        });
        let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
        ui.painter_at(canvas.rect).image(texture.id(), place(now), uv, Color32::WHITE);
        closed || beside
    });
    let close = shown.inner || shown.should_close();
    ctx.data_mut(|d| {
        if close {
            d.remove::<egui::TextureHandle>(viewer_id());
        }
        match look.filter(|_| !close) {
            Some(look) => {
                d.insert_temp(look_id, look);
            }
            None => d.remove::<Look>(look_id),
        }
    });
}

fn canvas_held(ui: &Ui) -> bool {
    ui.input(|i| i.pointer.primary_down())
}

/// A collapsing header's title cut to one line of the room there is, with
/// "…" at the end. egui never wraps a header, so a long one (a tool's
/// query, say) widened the whole chat and the text under it ran off the
/// window's edge.
fn fit(ui: &Ui, text: RichText) -> egui::WidgetText {
    let room = ui.available_width() - ui.spacing().indent - 2.0 * ui.spacing().button_padding.x;
    let galley = egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Truncate), room.max(40.0), egui::TextStyle::Button);
    egui::WidgetText::Galley(galley)
}

/// A Copy button for `text`; it says "Copied" for a moment after a click.
fn copy_button(ui: &mut Ui, text: &str) {
    let id = ui.next_auto_id().with("copied");
    let now = ui.input(|i| i.time);
    let copied = ui.data(|d| d.get_temp::<f64>(id)).is_some_and(|at| now - at < 1.5);
    if ui.small_button(if copied { "Copied" } else { "Copy" }).on_hover_text("Copy to the clipboard").clicked() {
        ui.ctx().copy_text(text.to_string());
        ui.data_mut(|d| d.insert_temp(id, now));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(1600));
    }
}

/// Code, a command or a tool's output in a monospace box with a Copy
/// button at its top right. `shown` is what is drawn (it may be clipped),
/// `whole` what is copied.
fn code_box(ui: &mut Ui, shown: &str, whole: &str, small: bool) {
    egui::Frame::group(ui.style()).fill(ui.visuals().extreme_bg_color).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            copy_button(ui, whole);
            ui.with_layout(Layout::left_to_right(Align::Min), |ui| {
                let mut text = RichText::new(shown).monospace();
                if small {
                    text = text.small();
                }
                chat_label(ui, egui::Label::new(text).wrap(), whole);
            });
        });
    });
}

/// Text with the common markdown the models write: fenced code in a
/// monospace box, `**bold**`, `` `code` ``, headings, lists and `>` quotes.
fn prose(ui: &mut Ui, body: &str) {
    for (i, chunk) in body.split("```").enumerate() {
        if i % 2 == 1 {
            // The first line of a fence is its language.
            let code = chunk.split_once('\n').map(|(_, rest)| rest).unwrap_or(chunk).trim_end();
            code_box(ui, code, code, false);
        } else if !chunk.trim().is_empty() {
            let text = inline(ui, chunk.trim_matches('\n'));
            chat_label(ui, egui::Label::new(text).wrap(), body);
        }
    }
}

fn inline(ui: &Ui, body: &str) -> egui::text::LayoutJob {
    use egui::text::{LayoutJob, TextFormat};
    let font = egui::TextStyle::Body.resolve(ui.style());
    let mono = egui::TextStyle::Monospace.resolve(ui.style());
    let (normal, strong, weak) = (ui.visuals().text_color(), ui.visuals().strong_text_color(), ui.visuals().weak_text_color());
    let mut job = LayoutJob::default();
    for (n, raw) in body.lines().enumerate() {
        if n > 0 {
            job.append("\n", 0.0, TextFormat { font_id: font.clone(), color: normal, ..Default::default() });
        }
        let trimmed = raw.trim_start();
        // A quoted line is dimmed; a heading is strong; a list item gets a bullet.
        let (line, base, heading) = if let Some(rest) = trimmed.strip_prefix('>') {
            (rest.trim_start().to_string(), weak, false)
        } else if trimmed.starts_with('#') {
            (trimmed.trim_start_matches('#').trim_start().to_string(), strong, true)
        } else if let Some(rest) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
            (format!("{}• {rest}", " ".repeat(raw.len() - trimmed.len())), normal, false)
        } else {
            (raw.to_string(), normal, false)
        };
        let (mut bold, mut code) = (heading, false);
        let mut rest = line.as_str();
        while !rest.is_empty() {
            let next = [rest.find("**").filter(|_| !code).map(|i| (i, 2)), rest.find('`').map(|i| (i, 1))].into_iter().flatten().min();
            let (text, skip) = match next {
                Some((at, len)) => (&rest[..at], at + len),
                None => (rest, rest.len()),
            };
            if !text.is_empty() {
                let format = if code {
                    TextFormat { font_id: mono.clone(), color: strong, background: ui.visuals().extreme_bg_color, ..Default::default() }
                } else {
                    TextFormat { font_id: font.clone(), color: if bold { strong } else { base }, ..Default::default() }
                };
                job.append(text, 0.0, format);
            }
            match next {
                Some((_, 2)) => bold = !bold,
                Some(_) => code = !code,
                None => {}
            }
            rest = &rest[skip..];
        }
    }
    job
}

impl eframe::App for App {
    /// The self-test script's mouse and keyboard, fed in as if real.
    #[cfg(feature = "selftest")]
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        raw_input.events.append(&mut self.script.events);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let chat = self.tabs.get(&self.selected).map(|t| t.shared.session.lock().unwrap().clone()).unwrap_or_default();
        let page = (self.selected.clone(), chat);
        ui.ctx().with_plugin(|s: &mut Selected| {
            if s.page != page {
                s.page = page;
                s.menu = None;
                s.clear();
            }
        });
        selected_menu(ui.ctx());
        picture_viewer(ui.ctx());
        // A word added to the spellcheck dictionary last frame: kept with the settings.
        if let Some(word) = ui.data_mut(|d| d.remove_temp::<String>(egui::Id::unique("anoncode-added-word"))) {
            if !self.settings.own_words.iter().any(|w| w.eq_ignore_ascii_case(&word)) {
                self.settings.own_words.push(word);
                self.save_settings();
            }
        }
        if let Some(c) = &self.controlled {
            let lost = c.lost.load(Ordering::SeqCst);
            let (fill, text) = if lost {
                (Color32::from_rgb(110, 110, 110), format!("{} disconnected. This window is yours now; it locks and closes like any other.", c.by))
            } else {
                (Color32::from_rgb(176, 112, 24), format!("Controlled by {}. You can watch, type, Stop or Send now here too.", c.by))
            };
            egui::Frame::new().fill(fill).inner_margin(egui::Margin::symmetric(10, 4)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(text).strong().color(Color32::WHITE));
            });
        }
        if QUIT.load(Ordering::SeqCst) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // Wake up now and then even with no input, to notice a signal.
        ui.ctx().request_repaint_after(Duration::from_millis(500));
        if self.take_messages() && self.settings.call_me && !ctx_focused(ui.ctx()) {
            #[cfg(feature = "selftest")]
            eprintln!("selftest: asked for attention");
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
        }
        // Auto-lock: any input counts as use; a working agent keeps it open.
        if ui.ctx().input(|i| !i.events.is_empty() || i.pointer.is_moving()) {
            self.last_input = std::time::Instant::now();
        }
        // A window its controller still drives doesn't lock itself: the controller couldn't unlock it again.
        let minutes = if self.controlled.as_ref().is_some_and(|c| !c.lost.load(Ordering::SeqCst)) { 0 } else { self.settings.auto_lock_minutes };
        if self.logged_in && minutes > 0 && !self.tabs.values().any(|t| t.working()) && self.last_input.elapsed() > Duration::from_secs(60 * minutes as u64) {
            self.last_input = std::time::Instant::now();
            self.lock_app();
        }
        // Files dropped on the window are attached to the chat on screen; with the Plugins window open, one is imported.
        let mut dropped: Vec<PathBuf> = ui.ctx().input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if self.show_plugins {
            if let Some(path) = dropped.pop() {
                self.plugin_path = path.to_string_lossy().into_owned();
            }
            dropped.clear();
        }
        if let (false, Some(tab)) = (dropped.is_empty(), self.tabs.get_mut(&self.selected)) {
            for path in dropped {
                if path.is_file() && !tab.attachments.contains(&path) {
                    tab.attachments.push(path);
                }
            }
        }
        #[cfg(feature = "selftest")]
        selftest::step(self, ui.ctx());
        self.keep_drafts(false);
        egui::CentralPanel::default().show(ui, |ui| {
            if !self.logged_in {
                self.login_form(ui);
                return;
            }
            self.tab_bar(ui);
            let selected_open = self.tabs.contains_key(&self.selected);
            if self.creating {
                self.create_form(ui);
            } else if selected_open {
                self.chat(ui);
            } else {
                self.locked_form(ui);
            }
        });
        let ctx = ui.ctx().clone();
        self.dialogs(&ctx);
        self.settings_window(&ctx);
        self.plugins_window(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(c) = &self.controlled {
            for path in c.path.iter().chain(c.socket.iter()) {
                crate::control::unpublish(path);
            }
        }
        for tab in self.tabs.values() {
            tab.shared.stop.store(true, Ordering::SeqCst);
        }
        self.keep_drafts(true);
        self.vault = None;
        self.manager.lock().unwrap().logout();
    }
}

/// Opens the window and runs until it is closed; every open project is
/// then sealed and locked.
pub fn run(cfg: Config, control: Option<crate::control::Control>) -> Result<()> {
    let title = control.as_ref().map(|c| c.title()).unwrap_or_else(|| "AnonCode".into());
    // A controlled window is told apart by its WM_CLASS ("anoncode-sprig"),
    // which other programs can read where they can't read titles. egui puts
    // the app id in the class and leaves the instance empty.
    let app_id = control.as_ref().map(|c| c.app_id()).unwrap_or_else(|| "anoncode".into());
    let manager = Manager::new(cfg)?;
    unsafe {
        libc::signal(libc::SIGINT, on_signal as *const () as usize);
        libc::signal(libc::SIGTERM, on_signal as *const () as usize);
        libc::signal(libc::SIGHUP, on_signal as *const () as usize);
    }
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default().with_inner_size([1180.0, 800.0]).with_min_inner_size([640.0, 420.0]).with_title(title).with_app_id(app_id),
        ..Default::default()
    };
    eframe::run_native("AnonCode", options, Box::new(move |cc| Ok(Box::new(App::new(cc, manager, control))))).map_err(|e| crate::Error::Other(format!("could not open the window: {e}")))
}

/// A script that presses the buttons, for checking the window without a
/// person at it. Only in builds made with the `selftest` feature.
///
/// `ANONCODE_SELFTEST` holds one step per line:
///
/// ```text
/// login PASSPHRASE           set (first run) or give the app's passphrase
/// create NAME                fill in and press Create
/// select NAME                click the tab with this name
/// unlock PASSPHRASE          an old project's own passphrase: fill in and press Unlock
/// open                       wait until the selected project is open
/// provider PROVIDER ENVVAR   in Settings, save the API key held in $ENVVAR
/// noprovider PROVIDER        in Settings, remove that provider's key
/// model PROVIDER MODEL       wait for the model to be listed, then choose it
/// listed PROVIDER MODEL      wait for the model to be listed, without asking for the list again
/// attach PATH                attach a file to the next message
/// fill TEXT                  put TEXT in the message box, not sent (\n: new line)
/// say TEXT                   type TEXT and press Send
/// reply TEXT                 show TEXT as a reply from the agent (\n: new line)
/// mouse ACTION X Y           move|down|up|rdown|rup the pointer at (X, Y)
/// wheel X Y DY               turn the mouse wheel there; DY < 0 scrolls down
/// picture PATH               expand a picture file, as a click on one in the chat does
/// key KEYS                   ctrl+c, ctrl+v, enter... as the window gets them
/// show                       print the clipboard, message box and more
/// snap PATH                  save the window as a PPM picture
/// stop                       press Stop (a second stop forces it)
/// idle                       wait until the agent's turn has ended
/// sleep SECONDS
/// lock                       press Lock and wait until it is locked
/// quit                       close the window
/// ```
#[cfg(feature = "selftest")]
mod selftest {
    use super::*;
    use std::time::Instant;

    pub struct Script {
        /// Input events for the next frame.
        pub events: Vec<egui::Event>,
        steps: Vec<String>,
        at: usize,
        started: bool,
        since: Instant,
    }

    impl Script {
        pub fn from_env() -> Script {
            let steps = std::env::var("ANONCODE_SELFTEST").unwrap_or_default().lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
            Script { events: Vec::new(), steps, at: 0, started: false, since: Instant::now() }
        }
    }

    pub fn step(app: &mut App, ctx: &egui::Context) {
        let Some(line) = app.script.steps.get(app.script.at).cloned() else { return };
        let (word, rest) = line.split_once(' ').unwrap_or((&line, ""));
        // Two clicks have to come close together to count as a double-click.
        ctx.request_repaint_after(Duration::from_millis(if word == "mouse" { 0 } else { 150 }));
        let first = !std::mem::replace(&mut app.script.started, true);
        if first {
            app.script.since = Instant::now();
            eprintln!("selftest: {}", if word == "create" || word == "unlock" { word } else { &line });
        }
        let id = app.selected.clone();
        let done = match word {
            "login" => {
                if first {
                    app.login_pass = rest.to_string();
                    app.login_pass2 = rest.to_string();
                    app.press_login = true;
                }
                !first && app.logged_in
            }
            "create" => {
                if first {
                    app.creating = true;
                    app.new_name = rest.to_string();
                    app.press_create = true;
                }
                !first && !app.new_busy
            }
            "provider" => {
                let (provider, var) = rest.split_once(' ').unwrap_or((rest, ""));
                app.settings.providers.retain(|p| p.id != provider);
                app.settings.providers.push(Provider { id: provider.to_string(), key: std::env::var(var).unwrap_or_default() });
                app.settings_changed();
                true
            }
            "set" => {
                // set webfetch off|ask|allow, set sandbox on|off, set approvals auto|ask, set focus on|off,
                // set draft model|quick, set rollouts N, set cache on|off, set reopen
                let (what, value) = rest.split_once(' ').unwrap_or((rest, ""));
                match (what, value) {
                    ("webfetch", v) => app.settings.web_fetch = match v { "ask" => Access::Ask, "allow" => Access::Allow, _ => Access::Off },
                    ("websearch", v) => app.settings.web_search = match v { "ask" => Access::Ask, "allow" => Access::Allow, _ => Access::Off },
                    ("sandbox", v) => app.settings.sandbox = v == "on",
                    ("approvals", v) => app.settings.approvals = if v == "ask" { Approvals::Ask } else { Approvals::Auto },
                    ("focus", v) => app.settings.focus = v == "on",
                    ("draft", v) => app.settings.focus_draft = if v == "quick" { FocusDraft::Quick } else { FocusDraft::Model },
                    ("rollouts", v) => app.settings.focus_rollouts = v.parse().unwrap_or(3),
                    ("cache", v) => app.settings.tool_cache = v == "on",
                    ("downloads", v) => app.settings.share_downloads = v == "on",
                    ("reopen", _) => app.reopen_all(),
                    _ => {}
                }
                if what != "reopen" {
                    app.settings_changed();
                }
                true
            }
            "allow" => {
                // Answer the waiting permission request the window shows: once or reject.
                let session = app.tabs.get(&id).map(|t| t.session()).unwrap_or_default();
                let Some(tab) = app.tabs.get(&id) else { return };
                let Some(p) = tab.permissions.iter().find(|p| p["sessionID"] == session.as_str()).or(tab.permissions.first()).cloned() else {
                    app.script.started = false;
                    return;
                };
                let (client, session, request_id, decision) = (tab.client.clone(), text(&p, "sessionID"), text(&p, "id"), if rest == "no" { "reject" } else { "once" });
                eprintln!("selftest: answering {} {}", text(&p, "action"), decision);
                request(&app.tx, &app.ctx, &id, move || client.reply_permission(&session, &request_id, decision));
                true
            }
            // suggest TEXT: show TEXT as the suggested next message.
            "suggest" => {
                if let Some(tab) = app.tabs.get_mut(&id) {
                    tab.suggested_for = "selftest".into();
                    tab.suggestion = rest.to_string();
                }
                true
            }
            // ask: a question with three options, as the agent's question tool asks it.
            "ask" => {
                let session = app.tabs.get(&id).map(|t| t.session()).unwrap_or_default();
                let Some(tab) = app.tabs.get(&id) else { return };
                let client = tab.client.clone();
                let form = json!({
                    "title": "Questions",
                    "metadata": { "kind": "question" },
                    "fields": [{
                        "key": "q0", "type": "string", "title": "Download folder", "custom": true,
                        "description": "Where should the cartoon go?",
                        "options": [
                            { "value": "Downloads (Recommended)", "label": "Downloads (Recommended)", "description": "Your own Downloads folder" },
                            { "value": "Project", "label": "Project", "description": "The project folder" },
                            { "value": "Desktop", "label": "Desktop" }
                        ]
                    }]
                });
                eprintln!("selftest: asking a question");
                request(&app.tx, &app.ctx, &id, move || {
                    // A new project has no chat yet: the question needs one to belong to.
                    let session = if session.is_empty() { client.create_session(None).map(|s| text(&s, "id")).unwrap_or_default() } else { session };
                    client.create_form(&session, form).map(|_| ())
                });
                true
            }
            // answer OPTION: pick OPTION (or type it, when no option has that
            // label) in the first field of the question the window shows, and send it.
            "answer" => {
                let session = app.tabs.get(&id).map(|t| t.session()).unwrap_or_default();
                let Some(tab) = app.tabs.get_mut(&id) else { return };
                let Some(form) = tab.forms.iter().find(|f| f["sessionID"] == session.as_str()).or(tab.forms.first()).cloned() else {
                    app.script.started = false;
                    return;
                };
                let fields = form["fields"].as_array().cloned().unwrap_or_default();
                let Some(first) = fields.first() else { return };
                let mut draft = BTreeMap::new();
                let picked = first["options"].as_array().into_iter().flatten().any(|o| text(o, "label") == rest);
                draft.insert(text(first, "key"), if picked { (vec![rest.to_string()], String::new()) } else { (Vec::new(), rest.to_string()) });
                match form_answer(&form, &draft) {
                    Ok(answer) => {
                        eprintln!("selftest: answering question {} with {answer}", text(&form, "title"));
                        let (client, form_session, form_id) = (tab.client.clone(), text(&form, "sessionID"), text(&form, "id"));
                        request(&app.tx, &app.ctx, &id, move || client.reply_form(&form_session, &form_id, answer));
                    }
                    Err(e) => eprintln!("selftest: could not answer: {e}"),
                }
                true
            }
            "settings" => {
                app.show_settings = true;
                true
            }
            // stop: press Stop, as the window's button does (a second stop forces it).
            "stop" => {
                if let Some(tab) = app.tabs.get_mut(&id) {
                    let session = tab.session();
                    if tab.stop_asked {
                        let _ = app.tx.send(Msg::ForceStop { id: id.clone(), session });
                    } else {
                        tab.stop_asked = true;
                        let client = tab.client.clone();
                        request(&app.tx, &app.ctx, &id, move || client.interrupt(&session));
                    }
                }
                true
            }
            // reply TEXT: show TEXT as a reply from the agent, to check selecting and copying.
            "reply" => {
                if let Some(tab) = app.tabs.get_mut(&id) {
                    let n = tab.messages.len();
                    tab.messages.push(json!({"id": format!("selftest-{n}"), "type": "assistant", "content": [{"type": "text", "text": rest.replace("\\n", "\n")}]}));
                }
                true
            }
            // fill TEXT: put TEXT in the message box without sending it; \n is a new line.
            "fill" => {
                if let Some(tab) = app.tabs.get_mut(&id) {
                    tab.composer = rest.replace("\\n", "\n");
                }
                true
            }
            // mouse move|down|up|rdown|rup|click|rclick X Y, in points.
            "mouse" => {
                let mut it = rest.split_whitespace();
                let (what, x, y) = (it.next().unwrap_or(""), it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0), it.next().and_then(|v| v.parse().ok()).unwrap_or(0.0));
                let pos = egui::pos2(x, y);
                let button = |pressed, button| egui::Event::PointerButton { pos, button, pressed, modifiers: egui::Modifiers::NONE };
                app.script.events.push(egui::Event::PointerMoved(pos));
                match what {
                    "down" => app.script.events.push(button(true, egui::PointerButton::Primary)),
                    "up" => app.script.events.push(button(false, egui::PointerButton::Primary)),
                    "rdown" => app.script.events.push(button(true, egui::PointerButton::Secondary)),
                    "rup" => app.script.events.push(button(false, egui::PointerButton::Secondary)),
                    _ => {}
                }
                true
            }
            // wheel X Y DY: turn the mouse wheel over (X, Y); a negative DY scrolls down.
            "picture" => {
                use base64::Engine as _;
                let bytes = std::fs::read(rest).unwrap_or_default();
                let uri = format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes));
                if let Some(texture) = picture(ctx, &uri) {
                    ctx.data_mut(|d| d.insert_temp(viewer_id(), texture));
                }
                true
            }
            "wheel" => {
                let mut it = rest.split_whitespace().filter_map(|v| v.parse::<f32>().ok());
                let (x, y, dy) = (it.next().unwrap_or(0.0), it.next().unwrap_or(0.0), it.next().unwrap_or(0.0));
                app.script.events.push(egui::Event::PointerMoved(egui::pos2(x, y)));
                app.script.events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, dy),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: egui::Modifiers::NONE,
                });
                true
            }
            // key ctrl+a | ctrl+c | ctrl+v | ctrl+x | enter ...: as the window would get it.
            "key" => {
                let (ctrl, name) = rest.strip_prefix("ctrl+").map_or((false, rest), |k| (true, k));
                let modifiers = if ctrl { egui::Modifiers::COMMAND } else { egui::Modifiers::NONE };
                match (ctrl, name) {
                    (true, "c") => app.script.events.push(egui::Event::Copy),
                    (true, "x") => app.script.events.push(egui::Event::Cut),
                    // The window reads the clipboard itself on Ctrl+V.
                    (true, "v") => app.script.events.push(egui::Event::Paste(arboard::Clipboard::new().and_then(|mut c| c.get_text()).unwrap_or_default())),
                    _ => {
                        if let Some(key) = egui::Key::from_name(&name.to_uppercase()).or_else(|| egui::Key::from_name(name)) {
                            for pressed in [true, false] {
                                app.script.events.push(egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers });
                            }
                        }
                    }
                }
                true
            }
            // Prints the clipboard and the message box, to check copying and pasting.
            "show" => {
                let clip = arboard::Clipboard::new().and_then(|mut c| c.get_text()).unwrap_or_default();
                eprintln!("selftest: clipboard: {clip:?}");
                eprintln!("selftest: message box: {:?}", app.tabs.get(&id).map(|t| t.composer.clone()).unwrap_or_default());
                eprintln!("selftest: passphrase box holds {} characters", app.login_pass.chars().count());
                eprintln!("selftest: attachments: {:?}", app.tabs.get(&id).map(|t| t.attachments.clone()).unwrap_or_default());
                eprintln!("selftest: questions: {:?}", app.tabs.get(&id).map(|t| t.forms.iter().map(|f| text(f, "title")).collect::<Vec<_>>()).unwrap_or_default());
                eprintln!("selftest: working: {:?} waiting: {:?}", app.tabs.get(&id).map(|t| t.working()), app.tabs.get(&id).map(|t| t.waiting.clone()));
                eprintln!("selftest: commands: {:?}", app.tabs.get(&id).map(|t| t.commands.iter().map(|c| c.0.clone()).collect::<Vec<_>>()).unwrap_or_default());
                eprintln!("selftest: scale {} pointer {:?} screen {:?}", ctx.pixels_per_point(), ctx.input(|i| i.pointer.latest_pos()), ctx.content_rect());
                true
            }
            // Saves the window's own frame as a PPM picture: nothing else on the screen is in it.
            "snap" => {
                let path = PathBuf::from(rest);
                ctx.request_screenshot(move |image| {
                    let mut out = format!("P6\n{} {}\n255\n", image.size[0], image.size[1]).into_bytes();
                    out.extend(image.pixels.iter().flat_map(|p| [p.r(), p.g(), p.b()]));
                    let _ = std::fs::write(&path, out);
                });
                ctx.request_repaint();
                true
            }
            // Waits for this file, then runs its lines next (it is removed).
            "more" => match std::fs::read_to_string(rest) {
                Ok(more) => {
                    let _ = std::fs::remove_file(rest);
                    let at = app.script.at + 1;
                    let lines: Vec<String> = more.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
                    app.script.steps.splice(at..at, lines);
                    true
                }
                Err(_) => false,
            },
            "clipboard" => {
                let _ = arboard::Clipboard::new().and_then(|mut c| c.set_text(rest.to_string()));
                true
            }
            // type TEXT: as if typed into the box with the focus; \n is Enter's new line.
            "type" => {
                app.script.events.push(egui::Event::Text(rest.replace("\\n", "\n")));
                true
            }
            "noprovider" => {
                app.settings.providers.retain(|p| p.id != rest);
                app.settings_changed();
                true
            }
            "select" => {
                // Click the tab with this name.
                if let Some(p) = app.projects.iter().find(|p| p.name == rest).cloned() {
                    app.selected = p.id.clone();
                    app.creating = false;
                    if p.known && !p.open {
                        app.open_project(&p.id);
                    }
                }
                true
            }
            "unlock" => {
                if first {
                    app.pass = rest.to_string();
                    app.press_unlock = true;
                }
                !first
            }
            "open" => app.tabs.contains_key(&id) && !app.busy.contains(&id),
            "model" => {
                let (provider, model) = rest.split_once(' ').unwrap_or((rest, ""));
                match app.tabs.get_mut(&id) {
                    Some(tab) if tab.models.iter().any(|m| m["providerID"] == provider && m["id"] == model) => {
                        tab.model = Some((provider.to_string(), model.to_string()));
                        tab.save_prefs();
                        // As the dropdown does: the choice becomes the default for other projects.
                        app.settings.model = Some((provider.to_string(), model.to_string()));
                        app.save_settings();
                        true
                    }
                    Some(tab) => {
                        if app.script.since.elapsed() > Duration::from_secs(2) {
                            eprintln!("selftest: {} models ({}), {} integrations, notice: {}", tab.models.len(), tab.models.iter().take(3).map(|m| format!("{}/{}", text(m, "providerID"), text(m, "id"))).collect::<Vec<_>>().join(" "), tab.integrations.len(), tab.notice);
                            tab.shared.refresh.store(true, Ordering::SeqCst);
                            app.script.since = Instant::now();
                        }
                        false
                    }
                    None => false,
                }
            }
            "listed" => {
                let (provider, model) = rest.split_once(' ').unwrap_or((rest, ""));
                app.tabs.get(&id).is_some_and(|t| t.models.iter().any(|m| m["providerID"] == provider && m["id"] == model))
            }
            "attach" => {
                if let Some(tab) = app.tabs.get_mut(&id) {
                    tab.attachments.push(PathBuf::from(rest));
                }
                true
            }
            "say" => {
                if let (true, Some(tab)) = (first, app.tabs.get_mut(&id)) {
                    tab.composer = rest.to_string();
                    tab.press_send = true;
                }
                // Sent once the agent has started on it.
                !first && app.tabs.get(&id).is_some_and(|t| t.working() || app.script.since.elapsed() > Duration::from_secs(8))
            }
            "idle" => app.tabs.get(&id).is_some_and(|t| !t.working() && !t.messages.is_empty()) && app.script.since.elapsed() > Duration::from_secs(2),
            "sleep" => app.script.since.elapsed() >= Duration::from_secs(rest.parse().unwrap_or(1)),
            "lock" => {
                if first {
                    let target = id.clone();
                    app.run(&id, move |m| m.lock(&target).map(|()| "Locked.".to_string()));
                }
                !first && !app.tabs.contains_key(&id) && !app.busy.contains(&id)
            }
            "cost" => {
                let tab = app.tabs.get_mut(&id);
                if let Some(s) = tab.and_then(|t| t.sessions.first_mut()) {
                    s["cost"] = json!(rest.parse::<f64>().unwrap_or(0.0));
                }
                true
            }
            "tasks" => {
                if let Some(tab) = app.tabs.get(&id) {
                    tab.shared.tasks_open.store(true, Ordering::SeqCst);
                }
                true
            }
            "quit" => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                true
            }
            _ => true,
        };
        if done {
            app.script.at += 1;
            app.script.started = false;
        }
    }
}

#[cfg(test)]
mod slim_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn models_are_found_by_any_words_of_their_name_or_id() {
        let model = json!({"providerID": "venice", "id": "deepseek-v4-1-flash-1214-unrestricted", "name": "DeepSeek V4.1 Flash"});
        for search in ["", "  ", "deepseek", "FLASH deep", "venice 1214", "4.1 unrestricted"] {
            assert!(model_matches(&model, search), "{search}");
        }
        assert!(!model_matches(&model, "deepseek gemma"));
        assert!(model_matches(&json!({"providerID": "venice", "id": "gemma-4-uncensored", "name": "Gemma 4 Uncensored"}), "26b"));
    }

    #[test]
    fn a_model_shows_its_price_and_whether_it_lacks_tools() {
        let priced = |input: f64, output: f64, tools: bool| model_note(&json!({"cost": [{"input": input, "output": output}], "capabilities": {"tools": tools}}));
        assert_eq!(priced(0.075, 0.3, true), "$0.075 in, $0.30 out");
        assert_eq!(priced(5.0, 25.0, false), "no tools  $5.00 in, $25.00 out");
        assert_eq!(priced(0.0, 0.0, true), "");
        assert_eq!(model_note(&json!({})), "");
    }

    /// Presses, moves and copies over two pieces of chat text, 200 points
    /// apart, and returns what each copy put on the clipboard.
    fn copied(frames: Vec<Vec<egui::Event>>) -> Vec<String> {
        let ctx = egui::Context::default();
        ctx.add_plugin(Selected::default());
        let mut got = Vec::new();
        for (n, events) in std::iter::once(Vec::new()).chain(frames).enumerate() {
            let input = egui::RawInput { events, time: Some(n as f64 * 0.05), screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 400.0))), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                selected_menu(ui.ctx());
                chat_label(ui, egui::Label::new("first piece"), "all of the first");
                ui.add_space(200.0);
                chat_label(ui, egui::Label::new("second piece"), "all of the second");
            });
            out.textures_delta.clear();
            got.extend(out.platform_output.commands.into_iter().filter_map(|c| match c {
                egui::OutputCommand::CopyText(text) => Some(text),
                _ => None,
            }));
        }
        got
    }

    #[test]
    fn only_highlighted_chat_text_is_copied() {
        let at = |x: f32, y: f32| egui::pos2(x, y);
        let go = |p| vec![egui::Event::PointerMoved(p)];
        let button = |pos, pressed| vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }];
        let copy = || vec![egui::Event::Copy];
        let (left, right) = (at(1.0, 8.0), at(500.0, 8.0));

        let dragged = vec![go(left), button(left, true), go(right), button(right, false), copy()];
        assert_eq!(copied(dragged), ["first piece"]);

        let low = at(500.0, 230.0);
        let both = vec![go(left), button(left, true), go(low), button(low, false), copy()];
        assert_eq!(copied(both), ["first piece\n\nsecond piece"]);

        let click = |p| vec![go(p), button(p, true), button(p, false)];
        let mut clicked = click(at(20.0, 8.0));
        clicked.push(copy());
        assert!(copied(clicked).is_empty(), "a click selects nothing");

        let mut twice = click(at(12.0, 8.0));
        twice.extend(click(at(12.0, 8.0)));
        twice.push(copy());
        assert_eq!(copied(twice), ["first"]);

        let mut let_go = vec![go(left), button(left, true), go(right), button(right, false)];
        let_go.extend(click(at(20.0, 8.0)));
        let_go.push(copy());
        assert!(copied(let_go).is_empty(), "the next click lets go of it");

        let shift = |p, pressed| vec![egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::SHIFT }];
        let mut longer = click(left);
        longer.extend([go(right), shift(right, true), shift(right, false), copy()]);
        assert_eq!(copied(longer), ["first piece"], "shift-click selects up to there");
    }

    #[test]
    fn typing_with_no_field_chosen_is_caught() {
        let ctx = egui::Context::default();
        let field = egui::Id::unique("field");
        let mut words = String::new();
        let mut frame = |typed: &str, focus: Option<egui::Id>| {
            let events = if typed.is_empty() { Vec::new() } else { vec![egui::Event::Text(typed.into())] };
            let mut caught = false;
            let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                caught = stray_typing(ui.ctx());
                ui.add(TextEdit::singleline(&mut words).id(field));
                if let Some(id) = focus {
                    ui.memory_mut(|m| m.request_focus(id));
                }
            });
            out.textures_delta.clear();
            caught
        };
        assert!(!frame("", None));
        assert!(frame("a", None), "nothing has the cursor");
        frame("", Some(field));
        frame("", None);
        assert!(!frame("b", None), "a field has it already");
        assert_eq!(words, "b");
    }

    #[test]
    fn an_expanded_picture_zooms_at_the_pointer_and_stays_in_view() {
        let (picture, view) = (egui::vec2(2000.0, 1000.0), egui::vec2(1000.0, 800.0));
        let whole = Look::fit(picture, view);
        assert_eq!(whole.scale, 0.5);
        assert_eq!(Look::fit(egui::vec2(20.0, 20.0), view).scale, 1.0, "a small one isn't blown up");
        // What is under the pointer stays there.
        let at = egui::vec2(300.0, 100.0);
        let close = whole.zoom(4.0, at, picture, view);
        let under = |l: Look| (at - l.offset) / l.scale;
        assert!((under(whole) - under(close)).length() < 0.01);
        // Dragging stops at the edge, and zooming out ends with all of it in the middle.
        assert_eq!(close.drag(egui::vec2(9000.0, 0.0), picture, view).offset.x, 1500.0);
        assert_eq!(close.zoom(0.01, at, picture, view), whole);
        assert_eq!(whole.drag(egui::vec2(50.0, 50.0), picture, view), whole);
    }

    #[test]
    fn long_tool_output_is_cut_and_short_text_kept() {
        let big = "é".repeat(30_000);
        let mut m = json!({ "id": "m1", "type": "assistant", "content": [
            { "type": "text", "text": big.clone() },
            { "type": "tool", "name": "read", "state": { "status": "completed", "input": { "path": "a" }, "content": [{ "type": "text", "text": big.clone() }] } },
        ], "files": [{ "name": "x.png", "data": "AAAA" }] });
        slim(&mut m);
        let out = m["content"][1]["state"]["content"][0]["text"].as_str().unwrap();
        assert!(out.len() < KEEP_CHARS + 100 && out.contains("more bytes not kept"));
        assert_eq!(m["content"][0]["text"].as_str().unwrap().len(), big.len(), "the reply's own text is kept whole");
        assert_eq!(m["content"][1]["state"]["input"]["path"], "a");
        assert!(m["files"][0].get("data").is_none());
        let uri = format!("data:image/png;base64,{}", "A".repeat(3 * KEEP_CHARS));
        let mut m = json!({ "content": [{ "type": "tool", "state": { "content": [{ "type": "file", "mime": "image/png", "uri": uri.clone() }] } }] });
        slim(&mut m);
        assert_eq!(m["content"][0]["state"]["content"][0]["uri"], uri, "a picture is kept whole");
    }
}

#[cfg(test)]
mod wrap_tests {
    use super::*;

    /// Draws a chat entry in a 320-wide window and gives the right edge of
    /// a line of text drawn under it.
    fn text_edge_after(draw: impl Fn(&mut Ui)) -> f32 {
        let ctx = egui::Context::default();
        let mut edge = 0.0;
        for _ in 0..3 {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320.0, 400.0))), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    draw(ui);
                    let body = "- **A plain web search.** I searched the platforms (Archive, YouTube, Dailymotion) but never ran `Bass X Machina` as a web search";
                    edge = ui.add(egui::Label::new(inline(ui, body)).wrap()).rect.right();
                });
            });
            out.textures_delta.clear();
        }
        edge
    }

    #[test]
    fn a_wheel_notch_moves_the_page_as_far_as_in_a_browser() {
        let ctx = egui::Context::default();
        ctx.options_mut(|o| wheel_speed(&mut o.input_options));
        let mut offset = 0.0f32;
        for n in 0..60 {
            let notch = egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: egui::vec2(0.0, -1.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: egui::Modifiers::NONE };
            let events = if n == 2 { vec![egui::Event::PointerMoved(egui::pos2(100.0, 100.0)), notch] } else { Vec::new() };
            let input = egui::RawInput { events, time: Some(n as f64 / 60.0), screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 300.0))), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                offset = ScrollArea::vertical().show(ui, |ui| {
                    let gone = ui.clip_rect().top() - ui.cursor().top();
                    ui.allocate_space(egui::vec2(200.0, 5000.0));
                    gone
                }).inner;
            });
            out.textures_delta.clear();
        }
        assert!((offset - 100.0).abs() < 2.0, "{offset}");
    }

    #[test]
    fn messages_out_of_view_keep_their_room_but_are_not_drawn() {
        let mut chat = Vec::new();
        for i in 0..300 {
            chat.push(json!({"id": format!("u{i}"), "type": "user", "text": format!("Question {i}? ").repeat(1 + i % 9)}));
            let body = format!("Some **bold** text and `code` for {i}.\n\n- one\n- two\n\n```rust\nfn main() {{ println!(\"{i}\"); }}\n```\n").repeat(1 + i % 4);
            chat.push(json!({"id": format!("a{i}"), "type": "assistant", "content": [{"type": "text", "text": body}, {"type": "tool", "name": "read", "state": {"status": "completed", "input": {"path": "a.rs"}}}]}));
        }
        let ctx = egui::Context::default();
        let mut heights = Heights::default();
        let mut frame = |offset: f32, fresh: bool| {
            if fresh {
                heights = Heights::default();
            }
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 700.0))), ..Default::default() };
            let (mut size, began) = (0.0, std::time::Instant::now());
            let mut out = ctx.run_ui(input, |ui| {
                size = ScrollArea::vertical().auto_shrink(false).vertical_scroll_offset(offset).show(ui, |ui| timeline(ui, &chat, &BTreeMap::new(), &mut heights)).content_size.y;
            });
            out.textures_delta.clear();
            // What is painted in view, to compare the two ways of drawing it.
            let seen: Vec<String> = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) if s.clip_rect.intersects(t.visual_bounding_rect()) => Some(format!("{:.0} {}", t.pos.y, t.galley.text())),
                _ => None,
            }).collect();
            (size, seen, began.elapsed())
        };
        for _ in 0..3 {
            frame(0.0, true);
        }
        let (mut all, mut some) = (Duration::ZERO, Duration::ZERO);
        for offset in [0.0, 5000.0, 20_000.0, 1e6] {
            let offset = f32::min(offset, frame(0.0, true).0 - 700.0);
            let full = frame(offset, true);
            let quick = frame(offset, false);
            assert!((full.0 - quick.0).abs() < 1.0, "{} {}", full.0, quick.0);
            assert!(!full.1.is_empty());
            assert_eq!(full.1, quick.1);
            all += full.2;
            some += quick.2;
        }
        eprintln!("a frame of a long chat: {:?} all of it, {:?} only what is in view", all / 4, some / 4);
        assert!(some < all);
    }

    #[test]
    fn a_long_tool_title_does_not_push_text_off_the_window() {
        let part = serde_json::json!({"name": "websearch", "state": {"status": "completed", "input": {"query": "Bass X Machina anime OVA 1990s full episode archive dailymotion youtube fan subtitles download"}}});
        let shell = serde_json::json!({"type": "shell", "command": "find / -name '*.mkv' -newer /tmp/stamp -size +100M -print 2>/dev/null | sort | head -n 50"});
        assert!(text_edge_after(|ui| tool(ui, 0, &part)) <= 320.0);
        assert!(text_edge_after(|ui| message(ui, &shell, &BTreeMap::new())) <= 320.0);
    }
}

#[cfg(test)]
mod command_menu_tests {
    use super::*;

    fn list() -> Vec<(String, String)> {
        ["focus", "lessons", "loop", "prompt", "review"].iter().map(|n| (n.to_string(), String::new())).collect()
    }

    fn names(typed: &str) -> Vec<String> {
        let l = list();
        command_matches(&l, typed).into_iter().map(|i| l[i].0.clone()).collect()
    }

    #[test]
    fn slash_alone_offers_every_command() {
        assert_eq!(names("/"), ["focus", "lessons", "loop", "prompt", "review"]);
    }

    #[test]
    fn names_that_start_with_the_text_come_first() {
        assert_eq!(names("/lo"), ["loop"]);
        assert_eq!(names("/o"), ["focus", "lessons", "loop", "prompt"]);
        assert_eq!(names("/re"), ["review"]);
        assert_eq!(names("/L"), ["lessons", "loop"]);
        assert_eq!(names("/e")[0], "lessons", "no name starts with e, so those containing it follow in order");
    }

    #[test]
    fn closed_for_plain_text_arguments_and_full_names() {
        assert!(names("hello").is_empty());
        assert!(names("/loop start").is_empty());
        assert!(names("/loop").is_empty());
        assert!(names("/zzz").is_empty());
    }
}

#[cfg(test)]
mod question_tests {
    use super::*;

    fn question(kind: &str) -> Value {
        json!({ "id": "f1", "sessionID": "s", "title": "Questions", "fields": [{
            "key": "q0", "type": kind, "title": "Folder", "custom": true,
            "options": [{ "value": "Downloads", "label": "Downloads" }, { "value": "Desktop", "label": "Desktop" }]
        }]})
    }

    fn draft(picked: &[&str], typed: &str) -> BTreeMap<String, (Vec<String>, String)> {
        BTreeMap::from([("q0".to_string(), (picked.iter().map(|s| s.to_string()).collect(), typed.to_string()))])
    }

    #[test]
    fn one_answer_takes_the_pick_or_the_typed_text() {
        let form = question("string");
        assert!(form_answer(&form, &draft(&[], "")).is_err(), "nothing picked yet");
        assert_eq!(form_answer(&form, &draft(&["Desktop"], "")).unwrap(), json!({ "q0": "Desktop" }));
        assert_eq!(form_answer(&form, &draft(&["Desktop"], "  ~/Videos ")).unwrap(), json!({ "q0": "~/Videos" }));
    }

    #[test]
    fn many_answers_join_the_picks_and_the_typed_text() {
        let form = question("multiselect");
        assert_eq!(form_answer(&form, &draft(&["Downloads", "Desktop"], "")).unwrap(), json!({ "q0": ["Downloads", "Desktop"] }));
        assert_eq!(form_answer(&form, &draft(&["Desktop"], "USB stick")).unwrap(), json!({ "q0": ["Desktop", "USB stick"] }));
    }

    #[test]
    fn required_fields_and_conditions_are_respected() {
        let form = json!({ "fields": [
            { "key": "go", "type": "boolean", "required": true },
            { "key": "why", "type": "string", "required": true, "when": [{ "key": "go", "op": "eq", "value": "No" }] },
            { "key": "n", "type": "integer" }
        ]});
        let mut d = BTreeMap::new();
        assert!(form_answer(&form, &d).is_err());
        d.insert("go".to_string(), (vec!["Yes".to_string()], String::new()));
        assert_eq!(form_answer(&form, &d).unwrap(), json!({ "go": true }), "why is only asked after No");
        d.insert("go".to_string(), (vec!["No".to_string()], String::new()));
        assert!(form_answer(&form, &d).unwrap_err().contains("needs an answer"));
        d.insert("why".to_string(), (Vec::new(), "later".to_string()));
        d.insert("n".to_string(), (Vec::new(), "three".to_string()));
        assert!(form_answer(&form, &d).unwrap_err().contains("whole number"));
        d.insert("n".to_string(), (Vec::new(), "3".to_string()));
        assert_eq!(form_answer(&form, &d).unwrap(), json!({ "go": false, "why": "later", "n": 3 }));
    }
}

#[cfg(test)]
mod suggestion_tests {
    use super::*;

    #[test]
    fn an_ended_command_says_how_it_ended() {
        assert_eq!(outcome(Some(&json!({ "status": "exited", "exit": 0 }))), "finished");
        assert_eq!(outcome(Some(&json!({ "status": "exited", "exit": 2 }))), "failed (exit 2)");
        assert_eq!(outcome(Some(&json!({ "status": "exited", "exit": 143, "signal": "SIGTERM" }))), "stopped");
        assert_eq!(outcome(Some(&json!({ "status": "timeout", "exit": 143 }))), "stopped at its time limit");
        assert_eq!(outcome(None), "stopped");
        assert_eq!(settled("10%\r50%\r100%\r\ndone\r\n"), "100%\ndone");
    }

    #[test]
    fn a_tool_call_is_told_in_plain_words() {
        assert_eq!(tool_title("read", &json!({ "path": "/home/a/project/src/gui.rs" }), false), "Read …/src/gui.rs");
        assert_eq!(tool_title("shell", &json!({ "command": "cargo test\necho hi", "description": "Test" }), true), "Running cargo test");
        assert_eq!(tool_title("todowrite", &json!({ "todos": [] }), false), "Updated the to-do list");
        assert_eq!(tool_title("my_tool", &json!({ "query": "x" }), false), "my_tool x");
    }

    #[test]
    fn a_chat_paused_to_wait_is_told_from_one_the_person_stopped() {
        let refused = json!({ "type": "assistant", "content": [{ "type": "tool", "state": { "status": "error", "error": { "message": format!("{WAITING} … Paused: this chat kept checking") } } }] });
        let stopped = json!({ "type": "idle", "outcome": "interrupted" });
        assert!(paused(&[refused.clone(), stopped.clone()]));
        assert!(!paused(&[json!({ "type": "assistant", "content": [{ "type": "text", "text": "Working" }] }), stopped]));
        assert!(!paused(&[refused]));
    }

    #[test]
    fn a_reply_that_waits_for_something_is_recognised() {
        assert!(promises_later("I'll commit the pin and push once it finishes, so a red test can't slip through."));
        assert!(promises_later("When the build is done I'll push it."));
        assert!(promises_later("I’ll wait for the download."));
        assert!(!promises_later("Done: pushed, and the tests pass."));
        assert!(!promises_later("When you have time, could you look? It finishes the setup."));
    }

    fn chat(last: Value) -> Vec<Value> {
        vec![
            json!({ "type": "user", "id": "u1", "text": "fix the download bug" }),
            json!({ "type": "assistant", "id": "a1", "content": [{ "type": "reasoning", "text": "thinking" }, { "type": "text", "text": "Fixed and committed. Want me to push and release v0.1.15?" }] }),
            last,
        ]
    }

    #[test]
    fn asked_once_a_turn_has_ended_normally() {
        assert_eq!(suggestion_key(&chat(json!({ "type": "idle" }))).as_deref(), Some("a1"));
        assert_eq!(suggestion_key(&chat(json!({ "type": "idle", "outcome": "interrupted" }))), None);
        assert_eq!(suggestion_key(&chat(json!({ "type": "shell", "command": "ls" }))), None, "still working");
    }

    #[test]
    fn the_prompt_has_both_sides_but_not_the_thinking() {
        let prompt = suggestion_prompt(&chat(json!({ "type": "idle" }))).unwrap();
        assert!(prompt.contains("Person: fix the download bug"));
        assert!(prompt.contains("Agent: Fixed and committed. Want me to push and release v0.1.15?"));
        assert!(!prompt.contains("thinking"));
        assert!(suggestion_prompt(&[json!({ "type": "user", "text": "hi" })]).is_none(), "nothing from the agent yet");
    }

    #[test]
    fn the_guess_is_one_clean_line() {
        assert_eq!(clean_suggestion("\"yes, release it\"\n").as_deref(), Some("yes, release it"));
        assert_eq!(clean_suggestion("Person: push it").as_deref(), Some("push it"));
        assert_eq!(clean_suggestion("NONE"), None);
        assert_eq!(clean_suggestion("None."), None);
        assert_eq!(clean_suggestion("   "), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(text: &str, files: &[&str]) -> Draft {
        Draft { text: text.into(), files: files.iter().map(PathBuf::from).collect() }
    }

    #[test]
    fn an_unsent_message_is_kept_sealed_and_removed_when_sent() {
        let base = std::env::temp_dir().join(format!("anoncode-drafts-{}", std::process::id()));
        let store = Store::new(Arc::new(crate::vault::Vault::create("a long enough passphrase").unwrap()), &base).unwrap();
        let long = "a very long message\n".repeat(5000);
        let kept = draft(&long, &["/work/a.png"]);
        kept.keep(&store, "p1").unwrap();
        assert!(Draft::load(&store, "p1") == kept);
        assert!(Draft::load(&store, "p2").is_empty());
        let sealed = std::fs::read(base.join("drafts/p1.enc")).unwrap();
        assert!(!String::from_utf8_lossy(&sealed).contains("very long"));
        draft("", &[]).keep(&store, "p1").unwrap();
        assert!(!store.has(DRAFTS, "p1"));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_message_put_back_does_not_replace_what_was_typed_since() {
        assert!(draft("first", &["/a"]).before(draft("second", &["/a", "/b"])) == draft("first\n\nsecond", &["/a", "/b"]));
        assert!(draft("first", &[]).before(draft("", &[])) == draft("first", &[]));
        assert!(draft("same", &[]).before(draft("same", &[])) == draft("same", &[]));
        assert!(draft("", &[]).before(draft("typed", &[])) == draft("typed", &[]));
    }
}
