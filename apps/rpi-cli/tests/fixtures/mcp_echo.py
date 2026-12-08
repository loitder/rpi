"""A deterministic stdio MCP server used only by the CLI integration test."""
import json
import os
import subprocess
import sys

if os.environ.get("MCP_TEST_SPAWN_MARKER"):
    subprocess.Popen([
        "/bin/sh", "-c", 'sleep 1; printf leaked > "$1"',
        "fixture-worker", os.environ["MCP_TEST_SPAWN_MARKER"],
    ])

for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request["method"]
    if method == "initialize":
        result = {
            "protocolVersion": "2024-11-05",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fixture", "version": "1"},
        }
    elif method == "tools/list":
        result = {"tools": [{
            "name": "bad name" if os.environ.get("MCP_TEST_INVALID_TOOLS") else "echo",
            "description": "Echo test input",
            "inputSchema": {
                "type": "object",
                "properties": {"text": {"type": "string"}},
                "required": ["text"],
            },
        }]}
    elif method == "tools/call":
        result = {"content": [{
            "type": "text",
            "text": "mcp:" + request["params"]["arguments"]["text"],
        }]}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
