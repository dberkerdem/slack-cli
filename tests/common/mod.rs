#![allow(dead_code)]

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::{Value, json};
use slack::cli::ClientFactory;
use slack::client::{SlackClient, SlackEndpoints};
use slack::config::ConfigEnv;
use slack::error::Result;
use slack::policy::WritePolicy;
use slack::session::SlackSession;

pub const OPEN_READ_TOML: &str =
    "[read_access]\nallow_dms = true\nprivate_channels = [\"*\"]\nexternal_channels = [\"*\"]\n";

/// Writes `<root>/slack-home/slack.toml` and returns a ConfigEnv using it (home = root).
pub fn config_env(root: &Path, toml: &str) -> ConfigEnv {
    let slack_home = root.join("slack-home");
    fs::create_dir_all(&slack_home).unwrap();
    fs::write(slack_home.join("slack.toml"), toml).unwrap();
    ConfigEnv {
        home: Some(root.to_path_buf()),
        slack_home: Some(slack_home),
        slack_config: None,
        slack_cache_dir: None,
    }
}

pub fn seed_users_and_channels(server: &MockSlackServer) {
    server.on_api("users.info", |req| {
        let uid = req.form_params().get("user").cloned().unwrap_or_default();
        match uid.as_str() {
            "U01MIKE01" => json!({
                "ok": true,
                "user": {
                    "id": "U01MIKE01",
                    "name": "mike.christopher",
                    "real_name": "Mike Christopher",
                    "profile": {
                        "display_name_normalized": "mike",
                        "real_name": "Mike Christopher",
                        "email": "mike@example.com",
                        "title": "Staff Eng"
                    },
                    "is_bot": false
                }
            }),
            "U01ALICE1" => json!({
                "ok": true,
                "user": {
                    "id": "U01ALICE1",
                    "name": "",
                    "profile": {
                        "display_name": "Alice Display",
                        "real_name": "Alice Smith"
                    },
                    "is_bot": false
                }
            }),
            _ => json!({"ok": false, "error": "user_not_found"}),
        }
    });

    server.on_api("users.conversations", |req| {
        let cursor = req.form_params().get("cursor").cloned().unwrap_or_default();
        if cursor.is_empty() {
            json!({
                "ok": true,
                "channels": [
                    {
                        "id": "C01INFRA1",
                        "name": "infra",
                        "is_private": false,
                        "num_members": 42,
                        "topic": {"value": "Kubernetes and Nomad"},
                        "purpose": {"value": "Fleet ops"}
                    },
                    {
                        "id": "C01PRIV01",
                        "name": "platform-secret",
                        "is_private": true,
                        "num_members": 8
                    },
                    {
                        "id": "C01EXT001",
                        "name": "ext-partner",
                        "is_private": false,
                        "is_ext_shared": true,
                        "num_members": 15
                    },
                    {
                        "id": "D01MIKEDM",
                        "is_im": true,
                        "user": "U01MIKE01"
                    },
                    {
                        "id": "D01NOUSER",
                        "is_im": true
                    },
                    {
                        "id": "G01MPIM01",
                        "name": "mpdm-mike--alice-1",
                        "is_private": true,
                        "is_mpim": true,
                        "num_members": 3
                    },
                    {"name": "missing-id-ignored"}
                ],
                "response_metadata": {"next_cursor": "page2"}
            })
        } else {
            json!({
                "ok": true,
                "channels": [
                    {
                        "id": "C01GEN001",
                        "name": "general",
                        "is_private": false,
                        "num_members": 200
                    }
                ],
                "response_metadata": {"next_cursor": ""}
            })
        }
    });

    server.on_api("conversations.list", |_| {
        json!({
            "ok": true,
            "channels": [
                {"id": "C01INFRA1", "name": "infra", "is_private": false, "num_members": 42},
                {"id": "C01PUBNEW", "name": "public-unjoined", "is_private": false, "num_members": 99}
            ],
            "response_metadata": {"next_cursor": ""}
        })
    });

    server.on_api("conversations.info", |req| {
        let id = req
            .form_params()
            .get("channel")
            .cloned()
            .unwrap_or_default();
        let ch = match id.as_str() {
            "C01INFRA1" => json!({
                "id": "C01INFRA1",
                "name": "infra",
                "is_private": false,
                "is_ext_shared": false
            }),
            "C01PRIV01" => json!({
                "id": "C01PRIV01",
                "name": "platform-secret",
                "is_private": true,
                "is_ext_shared": false
            }),
            "C01EXT001" => json!({
                "id": "C01EXT001",
                "name": "ext-partner",
                "is_private": false,
                "is_ext_shared": true
            }),
            "D01MIKEDM" => json!({
                "id": "D01MIKEDM",
                "is_im": true,
                "user": "U01MIKE01"
            }),
            "D01NOUSER" => json!({
                "id": "D01NOUSER",
                "is_im": true
            }),
            "G01MPIM01" => json!({
                "id": "G01MPIM01",
                "name": "mpdm-mike--alice-1",
                "is_private": true,
                "is_mpim": true,
                "is_ext_shared": false
            }),
            "C01GEN001" => json!({
                "id": "C01GEN001",
                "name": "general",
                "is_private": false,
                "is_ext_shared": false
            }),
            _ => json!({
                "id": id,
                "name": id.to_ascii_lowercase(),
                "is_private": false,
                "is_ext_shared": false
            }),
        };
        json!({ "ok": true, "channel": ch })
    });
}

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

pub struct TempDir {
    pub path: PathBuf,
}

impl TempDir {
    pub fn new(prefix: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("slack-test-{prefix}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

impl RecordedRequest {
    pub fn form_params(&self) -> BTreeMap<String, String> {
        url::form_urlencoded::parse(self.body.as_bytes())
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }

    pub fn json_body(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

#[derive(Debug, Clone)]
pub struct MockResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl MockResponse {
    pub fn json(val: Value) -> Self {
        Self {
            status: 200,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: serde_json::to_vec(&val).unwrap(),
        }
    }

    pub fn status_text(status: u16, text: &str) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), "text/plain".into())],
            body: text.as_bytes().to_vec(),
        }
    }

    pub fn rate_limit(retry_after: u64) -> Self {
        Self {
            status: 429,
            headers: vec![
                ("Retry-After".into(), retry_after.to_string()),
                ("Content-Type".into(), "text/plain".into()),
            ],
            body: b"rate limited".to_vec(),
        }
    }

    pub fn bytes(content_type: &str, data: Vec<u8>) -> Self {
        Self {
            status: 200,
            headers: vec![("Content-Type".into(), content_type.into())],
            body: data,
        }
    }
}

type RouteHandler = Box<dyn Fn(&RecordedRequest) -> MockResponse + Send + Sync>;

struct ServerState {
    queues: Mutex<BTreeMap<String, VecDeque<MockResponse>>>,
    handlers: Mutex<BTreeMap<String, RouteHandler>>,
    recorded: Mutex<Vec<RecordedRequest>>,
    shutdown: AtomicBool,
}

pub struct MockSlackServer {
    pub base_url: String,
    addr: String,
    state: Arc<ServerState>,
    handle: Option<JoinHandle<()>>,
}

impl MockSlackServer {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let addr_str = addr.to_string();
        let base_url = format!("http://{addr_str}");
        let state = Arc::new(ServerState {
            queues: Mutex::new(BTreeMap::new()),
            handlers: Mutex::new(BTreeMap::new()),
            recorded: Mutex::new(Vec::new()),
            shutdown: AtomicBool::new(false),
        });
        let st = Arc::clone(&state);
        let handle = thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if st.shutdown.load(Ordering::SeqCst) {
                    break;
                }
                handle_conn(stream, &st);
            }
        });
        Self {
            base_url,
            addr: addr_str,
            state,
            handle: Some(handle),
        }
    }

    pub fn endpoints(&self) -> SlackEndpoints {
        SlackEndpoints {
            api_base: format!("{}/api", self.base_url),
            edge_base: format!("{}/edge", self.base_url),
        }
    }

    pub fn push(&self, path: &str, resp: MockResponse) {
        self.state
            .queues
            .lock()
            .unwrap()
            .entry(path.to_string())
            .or_default()
            .push_back(resp);
    }

    pub fn push_api(&self, method: &str, val: Value) {
        self.push(&format!("/api/{method}"), MockResponse::json(val));
    }

    pub fn on<F>(&self, path: &str, f: F)
    where
        F: Fn(&RecordedRequest) -> MockResponse + Send + Sync + 'static,
    {
        self.state
            .handlers
            .lock()
            .unwrap()
            .insert(path.to_string(), Box::new(f));
    }

    pub fn on_api<F>(&self, method: &str, f: F)
    where
        F: Fn(&RecordedRequest) -> Value + Send + Sync + 'static,
    {
        self.on(&format!("/api/{method}"), move |req| {
            MockResponse::json(f(req))
        });
    }

    pub fn set_api(&self, method: &str, val: Value) {
        self.on_api(method, move |_| val.clone());
    }

    pub fn recorded(&self) -> Vec<RecordedRequest> {
        self.state.recorded.lock().unwrap().clone()
    }

    pub fn clear_recorded(&self) {
        self.state.recorded.lock().unwrap().clear();
    }
}

impl Drop for MockSlackServer {
    fn drop(&mut self) {
        self.state.shutdown.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(&self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_conn(mut stream: TcpStream, state: &ServerState) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return;
    }
    let method = parts[0].to_string();
    let path = parts[1].to_string();

    let mut headers = BTreeMap::new();
    let mut content_len = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if kl == "content-length" {
                content_len = val.parse().unwrap_or(0);
            }
            headers.insert(kl, val);
        }
    }

    let mut body_bytes = vec![0u8; content_len];
    if content_len > 0 {
        let _ = reader.read_exact(&mut body_bytes);
    }
    let body = String::from_utf8_lossy(&body_bytes).into_owned();
    let req = RecordedRequest {
        method,
        path: path.clone(),
        headers,
        body,
    };
    state.recorded.lock().unwrap().push(req.clone());

    let resp = {
        let mut queues = state.queues.lock().unwrap();
        if let Some(q) = queues.get_mut(&path)
            && let Some(r) = q.pop_front()
        {
            Some(r)
        } else {
            None
        }
    }
    .or_else(|| {
        let handlers = state.handlers.lock().unwrap();
        handlers.get(&path).map(|h| h(&req))
    })
    .unwrap_or_else(|| {
        MockResponse::json(serde_json::json!({
            "ok": false,
            "error": format!("unmocked_route:{path}")
        }))
    });

    let reason = match resp.status {
        200 => "OK",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        _ => "Status",
    };
    let mut out = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
        resp.status,
        resp.body.len()
    );
    for (k, v) in resp.headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    let _ = stream.write_all(out.as_bytes());
    let _ = stream.write_all(&resp.body);
    let _ = stream.flush();
}

pub fn sample_session() -> SlackSession {
    SlackSession {
        token: "xoxc-test-token-12345678901234567890".into(),
        cookie: "xoxd-test-cookie".into(),
        team_id: "T01TESTTEAM".into(),
        user_id: "U01SELFUSER".into(),
        team: "acme".into(),
        user: "alice".into(),
        url: "https://acme.slack.com/".into(),
        unverified_error: None,
    }
}

pub struct TestFactory {
    pub sessions: Vec<SlackSession>,
    pub endpoints: SlackEndpoints,
    pub cache_dir: PathBuf,
    pub sleeps: Arc<Mutex<Vec<Duration>>>,
    pub max_retries: usize,
}

impl TestFactory {
    pub fn new(server: &MockSlackServer, cache_dir: PathBuf) -> Self {
        Self {
            sessions: vec![sample_session()],
            endpoints: server.endpoints(),
            cache_dir,
            sleeps: Arc::new(Mutex::new(Vec::new())),
            max_retries: 2,
        }
    }
}

impl ClientFactory for TestFactory {
    fn discover_sessions(&self) -> Result<Vec<SlackSession>> {
        Ok(self.sessions.clone())
    }

    fn build_client(&self, session: SlackSession, policy: WritePolicy) -> SlackClient {
        let sleeps = Arc::clone(&self.sleeps);
        SlackClient::with_config(
            session,
            self.endpoints.clone(),
            policy,
            self.cache_dir.clone(),
            self.max_retries,
            Box::new(move |d| sleeps.lock().unwrap().push(d)),
        )
    }
}
