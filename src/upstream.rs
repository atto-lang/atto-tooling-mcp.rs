//! Tools answered by another MCP server that runs beside this one.
//!
//! The operator names each server's command and the tools to offer. A client
//! sends arguments only: never a command, an option or a tool that is not on
//! the list. A server that stops or hangs fails that call and is started again
//! for the next one.
use serde_json::{json, Map, Value};
use std::{
    cell::RefCell,
    collections::BTreeSet,
    ffi::OsString,
    io::{BufReader, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_REPLY: usize = 8 * 1024 * 1024;
/// atto-index ends a session on a record over 64 KiB, so stay below it.
const MAX_REQUEST: usize = 60 * 1024;
const MAX_SERVERS: usize = 16;

/// The atto-index tools offered unless a server file says otherwise. Names
/// that an atto-index build does not have are left out.
const INDEX_TOOLS: &[&str] = &[
    "atto_index_about",
    "atto_index_map",
    "atto_index_search",
    "atto_index_outline",
    "atto_index_brief",
    "atto_index_locate",
    "atto_index_resolve",
    "atto_index_callers",
    "atto_index_callees",
    "atto_index_paths",
    "atto_index_effects",
    "atto_index_impact",
    "atto_index_what_if",
    "atto_index_races",
    "atto_index_questions",
    "atto_index_answer",
    "atto_index_match_log",
    "atto_index_runs",
    "atto_index_run_diff",
    "atto_index_run_function",
    "atto_index_status",
    "atto_index_diagnostics",
];

pub struct Upstream {
    name: String,
    command: Vec<OsString>,
    timeout: Duration,
    tools: Vec<Value>,
    live: RefCell<Option<Live>>,
}

struct Live {
    child: Child,
    requests: mpsc::Sender<Vec<u8>>,
    replies: mpsc::Receiver<Result<Vec<u8>, String>>,
    next: u64,
}

impl Upstream {
    /// `atto-index serve --mcp` over one workspace, read-only.
    pub fn index(program: OsString, root: Option<OsString>) -> Result<Self, String> {
        let mut command = vec![program, "serve".into(), "--mcp".into()];
        if let Some(root) = root {
            let db = PathBuf::from(&root).join(".atto/index/static.sqlite");
            command.extend(["--root".into(), root, "--db".into(), db.into()]);
        }
        Self::connect("index".into(), command, None, TIMEOUT)
    }

    /// Start the server and check that it has the wanted tools. Without a
    /// list, take the known index tools that it has.
    fn connect(
        name: String,
        command: Vec<OsString>,
        wanted: Option<Vec<String>>,
        timeout: Duration,
    ) -> Result<Self, String> {
        let fail = |e: String| format!("server {name}: {e}");
        let mut live = Live::start(&command, timeout).map_err(fail)?;
        let tools = Self::discover(&mut live, wanted.as_deref(), timeout).map_err(fail)?;
        Ok(Self { name, command, timeout, tools, live: RefCell::new(Some(live)) })
    }

    fn discover(live: &mut Live, wanted: Option<&[String]>, timeout: Duration) -> Result<Vec<Value>, String> {
        let deadline = Instant::now() + timeout;
        let mut bytes = 0usize;
        let mut cursors = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut offered = Vec::new();
        let mut cursor: Option<Value> = None;
        for _ in 0..100 {
            let params = cursor.take().map_or(json!({}), |c| json!({"cursor":c}));
            let left = deadline.checked_duration_since(Instant::now()).ok_or("catalog timeout")?;
            let page = live.ask("tools/list", params, left)?.map_err(|e| e.1)?;
            bytes += page.to_string().len();
            if bytes > MAX_REPLY {
                return Err("catalog byte limit exceeded".into());
            }
            let Some(tools) = page["tools"].as_array() else {
                return Err("no tool list".into());
            };
            if offered.len() + tools.len() > 1024 {
                return Err("catalog tool limit exceeded".into());
            }
            for tool in tools {
                let name = tool["name"].as_str().ok_or("missing tool name")?;
                if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control)
                    || !seen.insert(name.to_owned())
                {
                    return Err("invalid or duplicate tool name".into());
                }
                offered.push(tool.clone());
            }
            match &page["nextCursor"] {
                Value::Null => break,
                Value::String(next) if !next.is_empty() && next.len() <= 4096 && cursors.insert(next.clone()) => cursor = Some(json!(next)),
                _ => return Err("invalid or repeated catalog cursor".into()),
            }
        }
        if cursor.is_some() {
            return Err("incomplete tool catalog".into());
        }
        let find = |tool: &str| offered.iter().find(|t| t["name"] == tool);
        let mut tools = Vec::new();
        let names: Vec<&str> = match &wanted {
            Some(list) => list.iter().map(String::as_str).collect(),
            None => INDEX_TOOLS.iter().copied().filter(|t| find(t).is_some()).collect(),
        };
        for tool in names {
            let found = find(tool).ok_or_else(|| format!("has no tool {tool}"))?;
            let hints = &found["annotations"];
            if (found.get("annotations").is_some() && !hints.is_object())
                || hints.get("readOnlyHint").is_some_and(|v| v.as_bool() != Some(true))
                || hints.get("destructiveHint").is_some_and(|v| v.as_bool() != Some(false))
            {
                return Err(format!("tool {tool} is not read-only"));
            }
            if !found["inputSchema"].is_object() {
                return Err(format!("tool {tool} has no input schema"));
            }
            tools.push(found.clone());
        }
        if tools.is_empty() {
            return Err("has none of the expected tools".into());
        }
        Ok(tools)
    }

    pub fn tools(&self) -> &[Value] {
        &self.tools
    }

    /// `None`: not one of these tools. `Err`: invalid arguments.
    pub fn call(&self, tool: &str, arguments: &Value) -> Option<Result<Value, String>> {
        if !self.tools.iter().any(|t| t["name"] == tool) {
            return None;
        }
        let arguments = match arguments {
            Value::Null => json!({}),
            Value::Object(_) => arguments.clone(),
            _ => return Some(Err("arguments must be an object".into())),
        };
        let params = json!({"name":tool,"arguments":arguments});
        if params.to_string().len() > MAX_REQUEST {
            return Some(Err(format!("arguments exceed {MAX_REQUEST} bytes")));
        }
        let mut slot = self.live.borrow_mut();
        // A server that ended between calls has not seen this one.
        if slot.as_mut().is_some_and(Live::ended) {
            *slot = None;
        }
        let mut live = match slot.take() {
            Some(live) => live,
            None => match Live::start(&self.command, self.timeout) {
                Ok(mut live) => {
                    // Reconnect only after rechecking the operator-selected surface.
                    let names: Vec<_> = self.tools.iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect();
                    match Self::discover(&mut live, Some(&names), self.timeout) {
                        Ok(tools) if tools == self.tools => live,
                        _ => return Some(Ok(failure("upstream tool catalog changed or unavailable"))),
                    }
                }
                Err(e) => return Some(Ok(failure(&format!("server {}: {e}", self.name)))),
            },
        };
        match live.ask("tools/call", params, self.timeout) {
            Ok(answer) => {
                *slot = Some(live);
                Some(match answer {
                    Ok(result) if result["content"].is_array() => Ok(result),
                    Ok(_) => Ok(failure(&format!("server {}: unreadable answer", self.name))),
                    Err((-32602, message)) => Err(message),
                    Err((_, message)) => Ok(failure(&format!("server {}: {message}", self.name))),
                })
            }
            // The session is out of step now, so it is dropped.
            Err(e) => Some(Ok(failure(&format!("server {}: {e}", self.name)))),
        }
    }
}

fn failure(message: &str) -> Value {
    json!({"content":[{"type":"text","text":message}],"isError":true})
}

impl Live {
    fn start(command: &[OsString], timeout: Duration) -> Result<Self, String> {
        let mut child = Command::new(&command[0])
            .args(&command[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("{}: {e}", command[0].to_string_lossy()))?;
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let (requests, outgoing) = mpsc::channel::<Vec<u8>>();
        // Writing on a thread keeps the deadline when a server stops reading.
        thread::spawn(move || {
            let Some(mut stdin) = stdin else { return };
            for request in outgoing {
                if stdin.write_all(&request).and_then(|_| stdin.flush()).is_err() {
                    return;
                }
            }
        });
        let (incoming, replies) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let Some(stdout) = stdout else { return };
            let mut stdout = BufReader::new(stdout);
            loop {
                let mut line = Vec::new();
                let message = match crate::read_record(&mut stdout, &mut line, MAX_REPLY) {
                    Ok(false) => return,
                    Ok(true) => Ok(line),
                    Err(e) => Err(e.to_string()),
                };
                let last = message.is_err();
                if incoming.send(message).is_err() || last {
                    return;
                }
            }
        });
        let mut live = Self {
            child,
            requests,
            replies,
            next: 0,
        };
        let hello = json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"atto-tooling-mcp","version":env!("CARGO_PKG_VERSION")}});
        let reply = live
            .ask("initialize", hello, timeout)?
            .map_err(|(_, message)| message)?;
        if !reply["protocolVersion"].is_string() || !reply["capabilities"]["tools"].is_object() {
            return Err("is not an MCP server".into());
        }
        live.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
        Ok(live)
    }

    fn ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    fn send(&self, message: &Value) -> Result<(), String> {
        self.requests
            .send(format!("{message}\n").into_bytes())
            .map_err(|_| "stopped".into())
    }

    /// The outer error means the session can no longer be used; the inner one
    /// is the server's own answer.
    #[allow(clippy::type_complexity)]
    fn ask(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Result<Value, (i64, String)>, String> {
        let id = self.next;
        self.next += 1;
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            // A continuously readable notification stream must not extend a call.
            if left.is_zero() {
                return Err(format!("no answer within {} s", timeout.as_secs_f32()));
            }
            let line = self.replies.recv_timeout(left).map_err(|e| match e {
                mpsc::RecvTimeoutError::Timeout => {
                    format!("no answer within {} s", timeout.as_secs_f32())
                }
                mpsc::RecvTimeoutError::Disconnected => "stopped without an answer".into(),
            })??;
            let mut reply: Value =
                crate::strict_json::parse(std::str::from_utf8(&line).map_err(|_| "invalid UTF-8")?)
                    .map_err(|_| "sent something other than JSON or ambiguous JSON")?;
            // Notifications and requests from the server need no answer here.
            if reply["id"] != id || reply.get("method").is_some() {
                continue;
            }
            if reply["jsonrpc"] != "2.0"
                || reply.get("result").is_some() == reply.get("error").is_some()
                || reply.get("error").is_some_and(|e| {
                    !e["code"].is_i64() || !e["message"].is_string()
                })
            {
                return Err("invalid upstream response envelope".into());
            }
            return Ok(match reply.get("error") {
                Some(error) => Err((
                    error["code"].as_i64().unwrap_or(0),
                    error["message"].as_str().unwrap_or("error").into(),
                )),
                None => Ok(reply["result"].take()),
            });
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `{"servers":[{"name":"debugger","command":["atto-debugger","mcp"],"tools":["list_runs"]}]}`
pub fn from_file(path: OsString) -> Result<Vec<Upstream>, String> {
    let file = crate::input::open_file(path).map_err(|e| e.to_string())?;
    let bytes = crate::input::bytes(file, 1024 * 1024).map_err(|e| e.to_string())?;
    let file: Value = crate::strict_json::parse(std::str::from_utf8(&bytes).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let entries = only(&file, &["servers"])?["servers"]
        .as_array()
        .filter(|list| !list.is_empty() && list.len() <= MAX_SERVERS)
        .ok_or(format!("servers must list 1 to {MAX_SERVERS} servers"))?;
    let mut servers = Vec::new();
    let mut names = BTreeSet::new();
    for entry in entries {
        let entry = only(entry, &["name", "command", "tools", "timeout_seconds"])?;
        let name = entry.get("name").and_then(Value::as_str).unwrap_or("");
        if name.is_empty() || !names.insert(name) {
            return Err("each server needs a name of its own".into());
        }
        let list = |key: &str| -> Result<Vec<String>, String> {
            let list = entry.get(key).and_then(Value::as_array);
            let list: Option<Vec<String>> = list.and_then(|l| {
                l.iter().map(|v| v.as_str().map(str::to_string)).collect()
            });
            list.filter(|l| !l.is_empty())
                .ok_or(format!("server {name}: {key} must be a list of strings"))
        };
        let timeout = match entry.get("timeout_seconds") {
            None => TIMEOUT,
            Some(n) => n
                .as_u64()
                .filter(|n| (1..=600).contains(n))
                .map(Duration::from_secs)
                .ok_or(format!("server {name}: timeout_seconds must be 1 to 600"))?,
        };
        let command = list("command")?.into_iter().map(OsString::from).collect();
        servers.push(Upstream::connect(name.into(), command, Some(list("tools")?), timeout)?);
    }
    Ok(servers)
}

fn only<'a>(value: &'a Value, keys: &[&str]) -> Result<&'a Map<String, Value>, String> {
    let map = value.as_object().ok_or("server file: expected an object")?;
    match map.keys().find(|k| !keys.contains(&k.as_str())) {
        Some(key) => Err(format!("server file: unknown key {key}")),
        None => Ok(map),
    }
}
