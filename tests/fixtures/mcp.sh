#!/bin/sh
# A small MCP server whose tools misbehave on purpose. Requests are numbered
# from 0 in the order they arrive, as this repository's client sends them.
id=0
say() { printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$id" "$1"; }
text() { say "\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"$1\"}],\"isError\":false}"; }
tool() { printf '{"name":"%s","description":"d","inputSchema":{"type":"object"}%s}' "$1" "$2"; }
while IFS= read -r line; do
  case "$line" in
    *'"notifications/'*) continue ;;
    *'"initialize"'*) say '"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"f","version":"1"}}' ;;
    *'"cursor":"two"'*) say "\"result\":{\"tools\":[$(tool pid),$(tool writes ',"annotations":{"readOnlyHint":false}')]}" ;;
    *'"tools/list"'*) say "\"result\":{\"tools\":[$(tool crash),$(tool hang),$(tool refuse),$(tool noisy),$(tool junk),$(tool atto_index_status)],\"nextCursor\":\"two\"}" ;;
    *'"crash"'*) exit 3 ;;
    *'"hang"'*) exec sleep 60 ;;
    *'"refuse"'*) say '"error":{"code":-32602,"message":"bad colour"}' ;;
    *'"noisy"'*)
      echo '{"jsonrpc":"2.0","method":"notifications/message","params":{}}'
      echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"method\":\"ping\"}"
      text heard ;;
    *'"junk"'*) say '"result":7' ;;
    *) text "$$" ;;
  esac
  id=$((id + 1))
done
