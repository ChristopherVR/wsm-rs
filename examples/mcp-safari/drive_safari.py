"""Drive real Safari inside macOS through `wsm mcp`, the playwright-mcp compatible MCP server.

A minimal MCP client over stdio: no SDK needed. Run it with `python examples/mcp-safari/drive_safari.py`
while the Orchard VM is running (`wsm start`). Any MCP client (Claude Code, Cursor, VS Code)
can call the same tools.
"""
import json, subprocess, sys, time
p = subprocess.Popen(["wsm", "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, encoding="utf-8")
n = 0
def call(method, params=None):
    global n; n += 1
    msg = {"jsonrpc": "2.0", "id": n, "method": method}
    if params is not None: msg["params"] = params
    p.stdin.write(json.dumps(msg) + "\n"); p.stdin.flush()
    return json.loads(p.stdout.readline())
def tool(name, **args):
    print(f"\x1b[36m-> {name} {json.dumps(args) if args else ''}\x1b[0m", flush=True)
    r = call("tools/call", {"name": name, "arguments": args})
    text = "".join(c.get("text", "") for c in r.get("result", {}).get("content", []))
    for line in text.strip().splitlines()[:9]:
        print("   " + line[:100], flush=True)
    time.sleep(1.5)
    return text
init = call("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "demo", "version": "1"}})
tools = call("tools/list")["result"]["tools"]
print(f"connected: {init['result']['serverInfo']['name']}, {len(tools)} browser tools", flush=True)
time.sleep(1)
tool("browser_navigate", url="https://example.com")
snap = tool("browser_snapshot")
ref = next((l.split("[ref=")[1].split("]")[0] for l in snap.splitlines() if "link" in l and "[ref=" in l), None)
if ref:
    tool("browser_click", element="Learn more link", ref=ref)
tool("browser_evaluate", function="() => document.title + ' @ ' + location.host")
tool("browser_close")
p.stdin.close(); p.wait(timeout=30)
