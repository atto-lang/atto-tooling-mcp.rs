//! Tools forwarded to other MCP servers over the real stdio transport.
#![cfg(unix)]
use serde_json::{json, Value};
use std::io::Write;
use std::process::{Command, Output, Stdio};

const SELF: &str = env!("CARGO_BIN_EXE_atto-tooling-mcp");

fn serve(args: &[&str], calls: &[(&str, Value)]) -> Output {
    let mut text = concat!(
        r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        "\n"
    )
    .to_string();
    for (at, (name, arguments)) in calls.iter().enumerate() {
        let call = json!({"jsonrpc":"2.0","id":at + 2,"method":"tools/call","params":{"name":name,"arguments":arguments}});
        text += &format!("{call}\n");
    }
    let mut child = Command::new(SELF)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("launch server");
    // A server that refuses to start closes its input.
    let _ = child.stdin.take().unwrap().write_all(text.as_bytes());
    child.wait_with_output().unwrap()
}

/// The tool list, then one reply per call.
fn replies(args: &[&str], calls: &[(&str, Value)]) -> Vec<Value> {
    session(args, calls)[1..].to_vec()
}

/// The answer to `initialize`, the tool list, then one reply per call.
fn session(args: &[&str], calls: &[(&str, Value)]) -> Vec<Value> {
    let output = serve(args, calls);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let text = String::from_utf8(output.stdout).unwrap();
    let all: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(all.len(), calls.len() + 2, "{text}");
    all
}

fn refusal(args: &[&str]) -> String {
    let output = serve(args, &[]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    String::from_utf8(output.stderr).unwrap()
}

fn text(reply: &Value) -> &str {
    reply["result"]["content"][0]["text"].as_str().unwrap()
}

/// A server file that lives as long as the value.
struct File(std::path::PathBuf);
impl File {
    fn new(name: &str, servers: Value) -> File {
        let path = std::env::temp_dir().join(format!("atto-tooling-{}-{name}.json", std::process::id()));
        std::fs::write(&path, json!({"servers":servers}).to_string()).unwrap();
        File(path)
    }
    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}
impl Drop for File {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn fixture(tools: &[&str]) -> Value {
    json!([{"name":"fake","command":["tests/fixtures/mcp.sh"],"tools":tools,"timeout_seconds":10}])
}

#[test]
fn a_real_server_answers_through_this_one() {
    let file = File::new("self", json!([{"name":"facts","command":[SELF, "examples/facts.json"],"tools":["lookup_fact"]}]));
    let all = replies(
        &["--servers", file.path()],
        &[("lookup_fact", json!({"id":"missing"})), ("lookup_fact", json!({})), ("other", json!({}))],
    );
    let direct = replies(&["examples/facts.json"], &[("lookup_fact", json!({"id":"missing"})), ("lookup_fact", json!({}))]);
    assert_eq!(all[..3], direct[..]);
    assert_eq!(all[3]["error"]["message"], "unknown tool");
}

#[test]
fn a_broken_server_costs_one_call_and_comes_back() {
    let file = File::new("broken", fixture(&["pid", "crash", "hang", "refuse", "noisy", "junk"]));
    let all = replies(
        &["--servers", file.path()],
        &[
            ("pid", json!({})), ("pid", Value::Null), ("crash", json!({})), ("pid", json!({})),
            ("hang", json!({})), ("pid", json!({})), ("refuse", json!({})), ("noisy", json!({})),
            ("junk", json!({})), ("pid", json!([])), ("pid", json!({"x":"y".repeat(62_000)})), ("noisy", json!({})),
        ],
    );
    let all = &all[1..];
    assert_eq!(text(&all[0]), text(&all[1]), "one server serves every call");
    assert_eq!(all[2]["result"]["isError"], true);
    assert_eq!(text(&all[2]), "server fake: stopped without an answer");
    assert_ne!(text(&all[3]), text(&all[0]));
    assert_eq!(text(&all[4]), "server fake: no answer within 10 s");
    assert_ne!(text(&all[5]), text(&all[3]));
    assert_eq!(all[6]["error"], json!({"code":-32602,"message":"bad colour"}));
    assert_eq!(text(&all[7]), "heard");
    assert_eq!(text(&all[8]), "server fake: unreadable answer");
    assert_eq!(all[9]["error"]["message"], "arguments must be an object");
    assert_eq!(all[10]["error"]["message"], "arguments exceed 61440 bytes");
    assert_eq!(text(&all[11]), "heard");
}

#[test]
fn only_listed_read_only_tools_are_offered() {
    let file = File::new("listed", fixture(&["pid"]));
    let all = replies(&["--servers", file.path()], &[("crash", json!({}))]);
    let tools = all[0]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.iter().map(|t| &t["name"]).collect::<Vec<_>>(), ["pid"]);
    assert_eq!(all[1]["error"]["message"], "unknown tool");

    let writes = File::new("writes", fixture(&["writes"]));
    assert!(refusal(&["--servers", writes.path()]).contains("tool writes is not read-only"));
    let absent = File::new("absent", fixture(&["nothing"]));
    assert!(refusal(&["--servers", absent.path()]).contains("has no tool nothing"));
}

#[test]
fn the_index_brings_the_default_tools_it_has() {
    let all = replies(&["--index", "tests/fixtures/mcp.sh"], &[("atto_index_status", json!({})), ("pid", json!({}))]);
    let tools = all[0]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "atto_index_status");
    assert_eq!(all[1]["result"]["isError"], false);
    assert_eq!(all[2]["error"]["message"], "unknown tool");
}

#[test]
fn a_bad_setup_stops_at_start() {
    assert!(refusal(&["--index-root", "."]).starts_with("usage:"));
    assert!(refusal(&["--index", "/no/such/program"]).contains("server index:"));
    assert!(refusal(&["--index", "/usr/bin/true"]).contains("stopped without an answer"));
    assert!(refusal(&["--index", "/bin/echo"]).contains("something other than JSON"));
    let twice = json!([{"name":"a","command":[SELF, "examples/facts.json"],"tools":["lookup_fact"]}]);
    let file = File::new("twice", twice);
    assert!(refusal(&["examples/facts.json", "--servers", file.path()]).contains("two sources offer the tool"));
    for (name, servers, expected) in [
        ("empty", json!([]), "servers must list"),
        ("key", json!([{"name":"a","comand":[]}]), "unknown key comand"),
        ("tools", json!([{"name":"a","command":["x"]}]), "tools must be a list"),
        ("wait", json!([{"name":"a","command":["x"],"tools":["y"],"timeout_seconds":0}]), "1 to 600"),
    ] {
        let file = File::new(name, servers);
        let error = refusal(&["--servers", file.path()]);
        assert!(error.contains(expected), "{error}");
    }
}

/// Run with `ATTO_INDEX=/path/to/atto-index cargo test --test upstream -- --ignored`.
#[test]
#[ignore = "needs a built atto-index"]
fn the_real_index_answers() {
    let program = std::env::var("ATTO_INDEX").expect("ATTO_INDEX");
    let root = std::env::temp_dir().join(format!("atto-tooling-index-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let facts = root.join("facts.jsonl");
    let unit = json!({"kind":"unit","schema":"atto-index-facts-v1","unit":"a.atto","source_sha256":"0".repeat(64),"compiler":"t","compiler_version":"1","compiler_git_sha":null,"outcome":"rejected","diagnostic":{"code":"E_SYNTAX","message":"x","line":1,"col":1},"precision":"start-pos","lines":1});
    std::fs::write(&facts, format!("{unit}\n")).unwrap();
    let db = root.join(".atto/index/static.sqlite");
    let made = Command::new(&program).arg("ingest").arg(&facts).arg("--db").arg(&db).output().unwrap();
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    let all = session(
        &["--index", &program, "--index-root", root.to_str().unwrap()],
        &[
            ("atto_index_status", json!({})),
            ("atto_index_callers", json!({"target":"nothing"})),
            ("atto_index_locate", json!({"text":"a.atto:1:1: E_SYNTAX x"})),
            ("atto_index_races", json!({})),
            ("atto_index_diagnostics", json!({"code":"E_SYNTAX"})),
            ("atto_index_diagnostics", json!({"unit":"a.atto","line":1})),
        ],
    );
    std::fs::remove_dir_all(&root).unwrap();
    assert!(all[0]["result"]["instructions"].as_str().unwrap().contains("atto_index_locate"));
    let all = &all[1..];
    let tools = all[0]["result"]["tools"].as_array().unwrap();
    for name in ["about", "search", "outline", "locate", "callers", "what_if", "races", "status"] {
        let name = format!("atto_index_{name}");
        assert!(tools.iter().any(|t| t["name"] == name.as_str()), "{name} is not offered: {tools:?}");
    }
    assert_eq!(all[1]["result"]["isError"], false, "{}", all[1]);
    assert_eq!(all[2]["result"]["isError"], true, "{}", all[2]);
    assert_eq!(all[3]["result"]["isError"], false, "{}", all[3]);
    assert!(text(&all[3]).contains("E_SYNTAX"), "{}", all[3]);
    let reverse = &all[5]["result"]["structuredContent"];
    let forward = &all[6]["result"]["structuredContent"];
    assert_eq!(reverse["items"][0]["basis"], "compiler_rejection", "{}", all[5]);
    assert_eq!(reverse["items"], forward["items"]);
    assert_eq!(reverse["generation"], forward["generation"]);
    // Nothing is stored yet; the answer says how to get it.
    assert!(text(&all[4]).contains("atto test --race"), "{}", all[4]);
}

#[test]
fn restart_cannot_change_the_approved_schema() {
    let marker = File::new("restart-marker", json!([]));
    let script = r#"
        read -r init
        echo '{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}}'
        read -r ready
        read -r list
        if grep -q servers "$1"; then
            echo changed > "$1"
            echo '{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"probe","inputSchema":{"type":"object"}}]}}'
            read -r call
            exit 1
        fi
        echo '{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"probe","inputSchema":{"type":"object","required":["new"]}}]}}'
        if read -r call; then echo dispatched > "$1"; fi
    "#;
    let cfg = File::new("changed", json!([{"name":"fixture","command":["sh","-c",script,"fixture",marker.path()],"tools":["probe"],"timeout_seconds":3}]));
    let all = replies(&["--servers",cfg.path()], &[("probe",json!({})),("probe",json!({}))]);
    assert!(text(&all[2]).contains("catalog changed"));
    assert_eq!(std::fs::read_to_string(marker.path()).unwrap().trim(),"changed");
}

#[test]
fn ambiguous_catalogs_fail_before_dispatch() {
    for (i,page) in [
        r#"{"tools":[{"name":"p","inputSchema":{}},{"name":"p","inputSchema":{}}]}"#,
        r#"{"tools":[{"name":"p","inputSchema":{},"annotations":{"readOnlyHint":"true"}}]}"#,
        r#"{"tools":[{"name":"p","inputSchema":{}}],"nextCursor":42}"#,
    ].iter().enumerate() {
        let script = r#"
            read -r init
            echo '{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}}'
            read -r ready
            read -r list
            printf '{"jsonrpc":"2.0","id":1,"result":%s}\n' "$1"
        "#;
        let cfg = File::new(&format!("bad-{i}"),json!([{"name":"fixture","command":["sh","-c",script,"fixture",page],"tools":["p"]}]));
        assert!(refusal(&["--servers",cfg.path()]).contains("server fixture:"));
    }
}
