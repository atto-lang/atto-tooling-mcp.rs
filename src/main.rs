mod strict_json;
mod checker;
mod input;
mod facts;
mod upstream;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io::{self, BufRead, Read, Write},
    process::ExitCode,
};

/// What the operator chose to serve; each part brings its own tools.
#[derive(Default)]
struct Sources {
    facts: Option<BTreeMap<String, String>>,
    checker: Option<checker::Checker>,
    upstreams: Vec<upstream::Upstream>,
}

impl Sources {
    fn tools(&self) -> Vec<Value> {
        let mut tools = Vec::new();
        if self.facts.is_some() {
            tools.push(json!({"name":"lookup_fact","description":"Read an exact evidence ID from the local index","inputSchema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"annotations":{"readOnlyHint":true}}));
        }
        if let Some(checker) = &self.checker {
            tools.extend(checker.tools());
        }
        for server in &self.upstreams {
            tools.extend_from_slice(server.tools());
        }
        tools
    }

    /// How the offered tools work together, for the client's model.
    fn instructions(&self) -> Option<String> {
        let locate = self
            .upstreams
            .iter()
            .any(|s| s.tools().iter().any(|t| t["name"] == "atto_index_locate"));
        let mut text = Vec::new();
        if self.checker.is_some() {
            text.push("check_borrow_source applies the reference borrow rules to one file; give the workspace path as `path`. No findings does not prove a program safe: the Atto compiler decides.");
        }
        if self.upstreams.iter().any(|s| s.tools().iter().any(|t| t["name"] == "atto_index_diagnostics")) {
            text.push("Use atto_index_diagnostics with code or unit and line. Pin generation on later pages. Compiler sites, candidate callers and observed rejections have different evidence. Empty results do not establish absence.");
        }
        if self.checker.is_some() && locate {
            text.push("Pass its findings unchanged to atto_index_locate to get the function each one is in and the tests to run.");
        }
        if locate {
            text.push("Files the compiler rejects have no compiler facts: for those use atto_index_about, atto_index_search and atto_index_locate. The index is not updated by these tools; atto_index_status says what it covers.");
        }
        (!text.is_empty()).then(|| text.join(" "))
    }
}

#[derive(Default)]
struct Session {
    initialized: bool,
    ready: bool,
}
impl Session {
    fn handle(&mut self, text: &str, sources: &Sources) -> Option<Value> {
        let error = |id: Value, code: i64, message: &str| json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}});
        let request = match strict_json::parse(text) {
            Ok(v) => v,
            Err(_) => return Some(error(Value::Null, -32700, "parse error")),
        };
        let id = request.get("id");
        let method = request.get("method").and_then(Value::as_str);
        if request["jsonrpc"] != "2.0"
            || method.is_none_or(str::is_empty)
            || request.get("result").is_some()
            || request.get("error").is_some()
            || id.is_some_and(|v| !(v.is_i64() || v.is_u64() || v.is_string()))
        {
            return Some(error(Value::Null, -32600, "invalid request"));
        }
        let method = method?;
        if method == "notifications/initialized" && id.is_none() {
            // The notification has no method-specific parameters. Permit only
            // an optional MCP metadata object; malformed input cannot arm tools.
            let valid = match request.get("params") {
                None => true,
                Some(Value::Object(p)) => p.iter().all(|(k, v)| k == "_meta" && v.is_object()),
                _ => false,
            };
            if valid && self.initialized {
                self.ready = true;
            }
            return None;
        }
        let id = id?.clone();
        if request.get("params").is_some_and(|v| !v.is_object()) {
            return Some(error(id, -32602, "invalid parameters"));
        }
        // The proxy historically treats null arguments as omitted.
        if method == "tools/call"
            && request["params"]
                .get("arguments")
                .is_some_and(|v| !v.is_null() && !v.is_object())
        {
            return Some(error(id, -32602, "arguments must be an object"));
        }
        let result = match method {
            "initialize" if !self.initialized => {
                let params = &request["params"];
                if !params["protocolVersion"].is_string()
                    || !params["capabilities"].is_object()
                    || !params["clientInfo"]["name"].is_string()
                    || !params["clientInfo"]["version"].is_string()
                {
                    return Some(error(id, -32602, "invalid initialize parameters"));
                }
                self.initialized = true;
                let mut hello = json!({"protocolVersion":"2025-11-25","serverInfo":{"name":"atto-tooling-mcp","version":"0.1.0"},"capabilities":{"tools":{}}});
                if let Some(text) = sources.instructions() {
                    hello["instructions"] = json!(text);
                }
                hello
            }
            "ping" => json!({}),
            _ if !self.ready => return Some(error(id, -32002, "session not initialized")),
            "tools/list" => json!({"tools":sources.tools()}),
            "tools/call" if sources.facts.is_some() && request["params"]["name"] == "lookup_fact" => {
                let Some(arguments) = request["params"]["arguments"]
                    .as_object()
                    .filter(|a| a.len() == 1)
                else {
                    return Some(error(id, -32602, "expected one argument"));
                };
                let Some(key) = arguments.get("id").and_then(Value::as_str) else {
                    return Some(error(id, -32602, "expected string id"));
                };
                match sources.facts.as_ref().and_then(|facts| facts.get(key)) {
                    Some(value) => {
                        json!({"content":[{"type":"text","text":value}],"isError":false})
                    }
                    None => {
                        json!({"content":[{"type":"text","text":"unknown fact ID"}],"isError":true})
                    }
                }
            }
            "tools/call" => {
                let params = &request["params"];
                let (name, arguments) = (params["name"].as_str().unwrap_or(""), &params["arguments"]);
                let outcome = sources
                    .checker
                    .as_ref()
                    .and_then(|checker| checker.call(name, arguments))
                    .or_else(|| {
                        let mut servers = sources.upstreams.iter();
                        servers.find_map(|server| server.call(name, arguments))
                    });
                match outcome {
                    Some(Ok(result)) => result,
                    Some(Err(message)) => return Some(error(id, -32602, &message)),
                    None => return Some(error(id, -32602, "unknown tool")),
                }
            }
            _ => return Some(error(id, -32601, "method not found")),
        };
        Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }
}
const USAGE: &str =
    "usage: atto-tooling-mcp [FACTS.json] [--borrow-checker PATH [--borrow-db FILE]] [--index PATH [--index-root DIR]] [--servers FILE]";

fn sources(mut args: impl Iterator<Item = OsString>) -> Result<Sources, String> {
    let (mut facts, mut program, mut database) = (None, None, None);
    let (mut index, mut index_root, mut servers) = (None, None, None);
    while let Some(arg) = args.next() {
        let slot = match arg.to_str() {
            Some("--borrow-checker") => &mut program,
            Some("--borrow-db") => &mut database,
            Some("--index") => &mut index,
            Some("--index-root") => &mut index_root,
            Some("--servers") => &mut servers,
            Some(option) if option.starts_with("--") => return Err(USAGE.into()),
            _ => {
                if facts.replace(arg).is_some() {
                    return Err(USAGE.into());
                }
                continue;
            }
        };
        let value = args.next().filter(|value| !value.is_empty());
        if slot.is_some() || value.is_none() {
            return Err(USAGE.into());
        }
        *slot = value;
    }
    let none = facts.is_none() && program.is_none() && index.is_none() && servers.is_none();
    if none || (program.is_none() && database.is_some()) || (index.is_none() && index_root.is_some())
    {
        return Err(USAGE.into());
    }
    let facts = facts.map(|path| {
        let file = input::open_file(path).map_err(|e| e.to_string())?;
        let bytes = input::bytes(file, 1024 * 1024).map_err(|e| e.to_string())?;
        facts::parse(&bytes).map_err(|e| e.to_string())
    });
    let checker = program.map(|program| checker::Checker::connect(program, database));
    let index = index.map(|program| upstream::Upstream::index(program, index_root));
    let mut upstreams: Vec<_> = index.transpose()?.into_iter().collect();
    if let Some(file) = servers {
        upstreams.extend(upstream::from_file(file)?);
    }
    let sources = Sources {
        facts: facts.transpose()?,
        checker: checker.transpose()?,
        upstreams,
    };
    let mut names = BTreeSet::new();
    for tool in sources.tools() {
        if !names.insert(tool["name"].to_string()) {
            return Err(format!("two sources offer the tool {}", tool["name"]));
        }
    }
    Ok(sources)
}
fn run() -> Result<(), String> {
    let sources = sources(std::env::args_os().skip(1))?;
    // Source files and MIR need more room than a fact lookup.
    let limit = match sources.checker {
        Some(_) => 4 * 1024 * 1024,
        None => 64 * 1024,
    };
    let mut session = Session::default();
    let mut out = io::stdout().lock();
    let mut stdin = io::stdin().lock();
    let mut buffer = Vec::new();
    while read_record(&mut stdin, &mut buffer, limit).map_err(|e| e.to_string())? {
        let line = std::str::from_utf8(&buffer).map_err(|e| e.to_string())?;
        if let Some(response) = session.handle(line, &sources) {
            writeln!(out, "{response}")
                .and_then(|_| out.flush())
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(2)
        }
    }
}
/// Read one LF-delimited record without buffering an unbounded line.
fn read_record(input: &mut impl BufRead, buffer: &mut Vec<u8>, limit: usize) -> io::Result<bool> {
    buffer.clear();
    let read = (&mut *input)
        .take(limit as u64 + 1)
        .read_until(b'\n', buffer)?;
    if read > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("record exceeds {limit} bytes"),
        ));
    }
    Ok(read != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn returns_evidence_after_initialization() {
        let facts = Sources {
            facts: Some(BTreeMap::from([("demo".into(), "src/main.atto:7".into())])),
            checker: None,
            upstreams: Vec::new(),
        };
        let mut session = Session::default();
        let call = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"lookup_fact","arguments":{"id":"demo"}}}"#;
        assert_eq!(
            session.handle(call, &facts).unwrap()["error"]["code"],
            -32002
        );
        session
            .handle(
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"fixture","version":"0.1.0"}}}"#,
                &facts,
            )
            .unwrap();
        assert!(session
            .handle(
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                &facts
            )
            .is_none());
        assert_eq!(
            session.handle(call, &facts).unwrap()["result"]["content"][0]["text"],
            "src/main.atto:7"
        );
    }

    #[test]
    fn ambiguous_frames_do_not_activate_tools() {
        let sources = Sources { facts: None, checker: None, upstreams: Vec::new() };
        let mut session = Session { initialized: true, ready: false };
        for line in [
            r#"{"jsonrpc":"2.0","method":"ping","\u006dethod":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized","result":{}}"#,
        ] {
            assert!(session.handle(line, &sources).unwrap().get("error").is_some());
            assert!(!session.ready);
        }
    }

    #[test]
    fn malformed_or_early_notification_does_not_arm_lookup() {
        let facts = Sources {
            facts: Some(BTreeMap::from([("demo".into(), "source evidence".into())])),
            checker: None,
            upstreams: Vec::new(),
        };
        let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}}"#;
        let ready = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        let call = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"lookup_fact","arguments":{"id":"demo"}}}"#;
        let mut session = Session::default();
        assert!(session.handle(ready, &facts).is_none());
        assert!(session.handle(init, &facts).unwrap().get("result").is_some());
        for invalid in [
            r#"{"jsonrpc":"2.0","method":"notifications/initialized","params":null}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized","params":[]}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{"unexpected":true}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{"_meta":false}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"notifications/initialized"}"#,
        ] {
            session.handle(invalid, &facts);
            assert_eq!(session.handle(call, &facts).unwrap()["error"]["code"], -32002);
        }
        assert!(session.handle(ready, &facts).is_none());
        assert_eq!(session.handle(call, &facts).unwrap()["result"]["content"][0]["text"], "source evidence");
    }
}
