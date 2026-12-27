//! A client for an unlocked project's agent server (opencode's HTTP API),
//! on the loopback interface. Blocking: call it off the interface thread.

use std::time::Duration;

use serde_json::{json, Value};

use crate::supervisor::Server;

#[derive(Clone)]
pub struct Client {
    base: String,
    auth: String,
    /// The project's folder as the agent sees it.
    directory: String,
    /// The same folder on this machine.
    host_dir: std::path::PathBuf,
    agent: ureq::Agent,
}

pub type ApiResult<T> = std::result::Result<T, String>;

/// The most read from one response.
const MAX_RESPONSE: u64 = 512 * 1024 * 1024;

fn percent(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

impl Client {
    pub fn new(server: &Server) -> Client {
        Client {
            base: format!("http://127.0.0.1:{}", server.port),
            auth: server.auth.clone(),
            directory: server.agent_work.clone(),
            host_dir: server.work.clone(),
            agent: ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(3)).timeout(Duration::from_secs(120)).build(),
        }
    }

    /// Whether this project has the chat: Some(true) or Some(false) when the
    /// server says so within a few seconds, None when it doesn't answer
    /// (a stuck server, the case force-stop is for).
    pub fn has_session(&self, id: &str) -> Option<bool> {
        let quick = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(2)).timeout(Duration::from_secs(5)).build();
        let answer = quick
            .get(&format!("{}/api/session/{}", self.base, percent(id)))
            .set("authorization", &self.auth)
            .set("x-opencode-directory", &percent(&self.directory))
            .call();
        match answer {
            Ok(_) => Some(true),
            Err(ureq::Error::Status(404, _)) => Some(false),
            Err(_) => None,
        }
    }

    pub fn directory(&self) -> &str {
        &self.directory
    }

    /// The project's folder on this machine.
    pub fn host_dir(&self) -> &std::path::Path {
        &self.host_dir
    }

    fn call(&self, method: &str, path: &str, body: Option<Value>) -> ApiResult<Value> {
        let request = self
            .agent
            .request(method, &format!("{}{path}", self.base))
            .set("authorization", &self.auth)
            .set("x-opencode-directory", &percent(&self.directory));
        let response = match body {
            Some(b) => request.set("content-type", "application/json").send_string(&b.to_string()),
            None => request.call(),
        };
        match response {
            Ok(r) => {
                // Not into_string: it refuses anything over 10 MB, and a long chat's page of messages can be bigger.
                let mut bytes = Vec::new();
                std::io::Read::read_to_end(&mut std::io::Read::take(r.into_reader(), MAX_RESPONSE), &mut bytes).map_err(|e| e.to_string())?;
                if bytes.is_empty() {
                    return Ok(Value::Null);
                }
                Ok(serde_json::from_slice(&bytes).unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned())))
            }
            Err(ureq::Error::Status(_, r)) => {
                let text = r.into_string().unwrap_or_default();
                // The server's errors are JSON with a message; show the message.
                let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                let message = ["message", "error"].iter().find_map(|k| parsed.get(k).and_then(|v| v.as_str().map(String::from).or_else(|| v.get("message").and_then(Value::as_str).map(String::from))));
                Err(message.unwrap_or(text))
            }
            Err(e) => Err(e.to_string()),
        }
    }

    fn data(&self, method: &str, path: &str, body: Option<Value>) -> ApiResult<Value> {
        self.call(method, path, body).map(|mut v| v.get_mut("data").map(Value::take).unwrap_or(v))
    }

    fn list(&self, path: &str) -> ApiResult<Vec<Value>> {
        Ok(self.data("GET", path, None)?.as_array().cloned().unwrap_or_default())
    }

    /// This project's chats, most recently used first.
    pub fn sessions(&self) -> ApiResult<Vec<Value>> {
        self.list(&format!("/api/session?limit=200&directory={}", percent(&self.directory)))
    }

    pub fn create_session(&self, model: Option<(&str, &str)>) -> ApiResult<Value> {
        let mut body = json!({ "location": { "directory": self.directory } });
        if let Some((provider, id)) = model {
            body["model"] = json!({ "providerID": provider, "id": id });
        }
        self.data("POST", "/api/session", Some(body))
    }

    pub fn delete_session(&self, id: &str) -> ApiResult<()> {
        self.call("DELETE", &format!("/api/session/{id}"), None).map(|_| ())
    }

    /// A chat's messages, oldest first. The server hands them out newest
    /// first, 200 at a time: `all` follows the pages back to the start,
    /// otherwise only the newest 30 are fetched.
    pub fn messages(&self, id: &str, all: bool) -> ApiResult<Vec<Value>> {
        let mut list = Vec::new();
        let mut cursor = String::new();
        for _ in 0..50 {
            // After the first load only the newest messages are needed, so the regular check stays small.
            let limit = if all { 200 } else { 30 };
            let page = self.call("GET", &format!("/api/session/{id}/message?limit={limit}{cursor}"), None)?;
            list.extend(page["data"].as_array().cloned().unwrap_or_default());
            match page["cursor"]["next"].as_str() {
                Some(next) if all && !next.is_empty() => cursor = format!("&cursor={}", percent(next)),
                _ => break,
            }
        }
        list.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        Ok(list)
    }

    /// Sends a message, with any files to attach. Each file is read here
    /// and sent with the message: the agent (in its sandbox) can't read
    /// your folders, and never learns where a file came from.
    pub fn prompt(&self, id: &str, text: &str, files: &[std::path::PathBuf]) -> ApiResult<()> {
        use base64::Engine;
        let mut list = Vec::new();
        for path in files {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let bytes = std::fs::read(path).map_err(|e| format!("Could not read {name}: {e}"))?;
            if bytes.len() > 20 * 1024 * 1024 {
                return Err(format!("{name} is over the 20 MB limit for an attachment."));
            }
            let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
            list.push(json!({ "uri": format!("data:application/octet-stream;base64,{data}"), "name": name }));
        }
        let mut body = json!({ "text": text });
        if !list.is_empty() {
            body["files"] = Value::Array(list);
        }
        self.call("POST", &format!("/api/session/{id}/prompt"), Some(body)).map(|_| ())
    }

    /// Runs a slash command (`/loop ...`).
    pub fn command(&self, id: &str, name: &str, text: &str) -> ApiResult<()> {
        self.call("POST", &format!("/api/session/{id}/command"), Some(json!({ "name": name, "text": text }))).map(|_| ())
    }

    /// One answer from a model, outside any chat: nothing is stored.
    pub fn generate_text(&self, prompt: &str, model: Option<(&str, &str)>) -> ApiResult<String> {
        let mut body = json!({ "prompt": prompt });
        if let Some((provider, id)) = model {
            body["model"] = json!({ "providerID": provider, "id": id });
        }
        Ok(self.data("POST", "/api/experimental/generate/text", Some(body))?["text"].as_str().unwrap_or("").to_string())
    }

    pub fn commands(&self) -> ApiResult<Vec<Value>> {
        self.list("/api/command")
    }

    /// Messages sent to a chat that the agent hasn't taken in yet.
    pub fn inbox(&self, id: &str) -> ApiResult<Vec<Value>> {
        self.list(&format!("/api/session/{id}/inbox"))
    }

    pub fn interrupt(&self, id: &str) -> ApiResult<()> {
        self.call("POST", &format!("/api/session/{id}/interrupt"), None).map(|_| ())
    }

    /// Stops what the agent is doing and has it take in the messages
    /// waiting for it at once, instead of after its current step.
    pub fn interrupt_and_read(&self, id: &str) -> ApiResult<()> {
        self.call("POST", &format!("/api/session/{id}/interrupt?resume=true"), None).map(|_| ())
    }

    pub fn set_model(&self, id: &str, provider: &str, model: &str) -> ApiResult<()> {
        self.call("POST", &format!("/api/session/{id}/model"), Some(json!({ "model": { "providerID": provider, "id": model } }))).map(|_| ())
    }

    pub fn models(&self) -> ApiResult<Vec<Value>> {
        self.list("/api/model")
    }

    /// Providers that can be connected, with the ways each can be.
    pub fn integrations(&self) -> ApiResult<Vec<Value>> {
        self.list("/api/integration")
    }

    /// Stores a provider's API key. It goes into the project's sealed data.
    pub fn connect_key(&self, integration: &str, key: &str) -> ApiResult<()> {
        self.call("POST", &format!("/api/integration/{}/connect/key", percent(integration)), Some(json!({ "key": key }))).map(|_| ())
    }

    pub fn disconnect(&self, credential: &str) -> ApiResult<()> {
        self.call("DELETE", &format!("/api/credential/{}", percent(credential)), None).map(|_| ())
    }

    /// The server's live event stream (server-sent events), one JSON event
    /// per `data:` line. Blocks until the server closes it.
    pub fn events(&self, mut each: impl FnMut(Value)) -> ApiResult<()> {
        use std::io::BufRead;
        // No read timeout: the stream is quiet while nothing happens.
        let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(3)).build();
        let response = agent
            .get(&format!("{}/api/event", self.base))
            .set("authorization", &self.auth)
            .set("x-opencode-directory", &percent(&self.directory))
            .set("accept", "text/event-stream")
            .call()
            .map_err(|e| e.to_string())?;
        for line in std::io::BufReader::new(response.into_reader()).lines() {
            let line = line.map_err(|e| e.to_string())?;
            if let Some(data) = line.strip_prefix("data:") {
                if let Ok(event) = serde_json::from_str(data.trim_start()) {
                    each(event);
                }
            }
        }
        Ok(())
    }

    /// Requests waiting for the user's yes or no.
    pub fn permissions(&self) -> ApiResult<Vec<Value>> {
        self.list("/api/permission/request")
    }

    /// Commands running now, the agent's and any others, oldest first.
    pub fn shells(&self) -> ApiResult<Vec<Value>> {
        self.list("/api/shell")
    }

    /// A command, running or ended. `None`: it was stopped and removed, or ended long ago.
    pub fn shell(&self, id: &str) -> Option<Value> {
        self.data("GET", &format!("/api/shell/{id}"), None).ok()
    }

    /// The last `bytes` of what a command has printed so far.
    pub fn shell_tail(&self, id: &str, bytes: u64) -> ApiResult<String> {
        let size = self.data("GET", &format!("/api/shell/{id}/output?cursor=0&limit=1"), None)?["size"].as_u64().unwrap_or(0);
        let page = self.data("GET", &format!("/api/shell/{id}/output?cursor={}", size.saturating_sub(bytes)), None)?;
        Ok(page["output"].as_str().unwrap_or("").to_string())
    }

    /// Kills a running command (and what it started).
    pub fn kill_shell(&self, id: &str) -> ApiResult<()> {
        self.call("DELETE", &format!("/api/shell/{id}"), None).map(|_| ())
    }

    /// Questions waiting for the user's answer (the agent's question tool
    /// and other forms), every chat's.
    pub fn forms(&self) -> ApiResult<Vec<Value>> {
        self.list("/api/form")
    }

    /// `answer` maps each field's key to its value.
    pub fn reply_form(&self, session: &str, form: &str, answer: Value) -> ApiResult<()> {
        self.call("POST", &format!("/api/session/{session}/form/{form}/reply"), Some(json!({ "answer": answer }))).map(|_| ())
    }

    /// For the self-test: asks a question the way the agent's question tool does.
    #[cfg(feature = "selftest")]
    pub fn create_form(&self, session: &str, form: Value) -> ApiResult<Value> {
        self.data("POST", &format!("/api/session/{session}/form"), Some(form))
    }

    /// Closes a question unanswered; `message` tells the agent why.
    pub fn cancel_form(&self, session: &str, form: &str, message: &str) -> ApiResult<()> {
        self.call("DELETE", &format!("/api/session/{session}/form/{form}?message={}", percent(message)), None).map(|_| ())
    }

    /// `decision` is `once`, `always` or `reject`.
    pub fn reply_permission(&self, session: &str, request: &str, decision: &str) -> ApiResult<()> {
        self.call("POST", &format!("/api/session/{session}/permission/{request}/reply"), Some(json!({ "decision": decision }))).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    /// A long chat's page of messages can be over 10 MB, which `into_string` refused: the chat then never updated.
    #[test]
    fn reads_a_page_over_ten_megabytes() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let big = "x".repeat(12 * 1024 * 1024);
        let body = json!({ "data": [{ "id": "msg_1", "type": "assistant", "text": big }], "cursor": {} }).to_string();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                line.clear();
            }
            let mut stream = stream;
            write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        let client = Client {
            base: format!("http://127.0.0.1:{port}"),
            auth: String::new(),
            directory: "/work".into(),
            host_dir: "/work".into(),
            agent: ureq::AgentBuilder::new().timeout(Duration::from_secs(30)).build(),
        };
        let list = client.messages("ses_1", false).expect("a page over 10 MB is read");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["text"].as_str().map(str::len), Some(12 * 1024 * 1024));
        server.join().unwrap();
    }
}
