# Serve read-only source facts over MCP stdio

Serve a single lookup_fact tool over MCP stdio. The server loads a fixed JSON fact index at startup and answers exact ID queries with source evidence.

## Input

Pass a JSON object mapping fact IDs to evidence strings. The server speaks newline-delimited JSON-RPC on stdin and stdout and supports MCP 2025-11-25 initialization, ping, tools/list and tools/call.

## Run

```sh
cargo run --locked -- examples/facts.json < examples/input.txt
```

Expected stdout:

```text
{"id":1,"jsonrpc":"2.0","result":{"capabilities":{"tools":{}},"protocolVersion":"2025-11-25","serverInfo":{"name":"atto-tooling-mcp","version":"0.1.0"}}}
{"id":2,"jsonrpc":"2.0","result":{"content":[{"text":"src/main.atto:4 public function","type":"text"}],"isError":false}}
```

Run the tests with `cargo test --locked`.

## Current scope

Indexes are local, fixed at startup and read-only. Index generation, coverage adapters and HTTP transport are future work. See the [MCP stdio specification](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports).

## Input limits

File inputs must be regular files and are limited to 1 MiB per file. Each JSON-RPC input record is limited to 64 KiB.

Fact IDs must be unique after JSON string decoding. Duplicate IDs (including escaped aliases) reject the entire input before a session is served. Tool access requires successful initialization followed by a valid initialized notification; malformed or early notifications cannot authorize tool access. The optional notification metadata must be an object. The bounded lifecycle reference is runnable with `python3 formal/session_model.py`; it is not a proof of Rust execution or transport authentication.
