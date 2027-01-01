//! Deterministic protocol mutation tests against both binaries.
//! Run with ATTO_INDEX pointing at a built atto-index.
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

#[test]
#[ignore = "requires a built atto-index"]
fn seeded_frame_mutations_never_arm_a_session() {
    let index = std::env::var("ATTO_INDEX").unwrap();
    let mut direct = Command::new(index);
    direct.args(["serve", "--mcp"]);
    let mut proxy = Command::new(env!("CARGO_BIN_EXE_atto-tooling-mcp"));
    proxy.arg("examples/facts.json");
    for mut command in [direct, proxy] {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut request = |raw: &str| -> Value {
            writeln!(input,"{raw}").unwrap();
            input.flush().unwrap();
            serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap()
        };
        let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","clientInfo":{"name":"corpus","version":"1"},"capabilities":{}}}"#;
        assert!(request(init)["result"].is_object());
        let mut seed = 0x41c6_4e6du32;
        for round in 0..256 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let word = format!("key{seed}");
            let mut value = format!(r#"{{"{word}":0,"\u006bey{seed}":1}}"#);
            for bit in 0..(round % 24) {
                value = if (seed >> bit) & 1 == 0 {
                    format!("[{value}]")
                } else {
                    format!(r#"{{"child":{value}}}"#)
                };
            }
            let frame = format!(r#"{{"jsonrpc":"2.0","method":"notifications/initialized","params":{{"_meta":{value}}}}}"#);
            let error = request(&frame);
            assert_eq!(error["error"]["code"],-32700,"round {round}");
            assert!(error["id"].is_null());
            let list = request(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
            assert_eq!(list["error"]["code"],-32002,"round {round}");
        }
        let ok = request("{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/list\"}");
        assert!(ok["result"]["tools"].is_array());
        drop(input);
        assert!(child.wait().unwrap().success());
    }
}
