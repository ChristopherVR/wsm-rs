#!/usr/bin/python3
"""wsmhost: run a program on the Windows/Linux host from inside macOS (like WSL interop).

usage: wsmhost <program> [args...]

    wsmhost notepad.exe notes.txt
    echo hi | wsmhost clip.exe
    notepad.exe notes.txt          (zsh runs *.exe through wsmhost automatically)

When the current folder is under /Volumes/Host, the program starts in the matching host
folder. Interop is on by default; the host can turn it off in wsm.toml:  [interop]  enabled = false
"""
import base64
import json
import os
import sys
import urllib.error
import urllib.request

SUPPORT = os.path.expanduser("~/Library/Application Support/Orchard")


def read(name, default=None):
    try:
        with open(os.path.join(SUPPORT, name), encoding="utf-8") as f:
            return f.read().strip()
    except OSError:
        return default


def main():
    if len(sys.argv) < 2 or sys.argv[1] in ("-h", "--help"):
        print(__doc__.strip())
        return 0 if len(sys.argv) >= 2 else 2
    token = read("agent-token")
    if not token:
        print("wsmhost: no agent token; run `wsm agent install` on the host", file=sys.stderr)
        return 1
    port = read("bridge-port", "47905")
    req = {"program": sys.argv[1], "args": sys.argv[2:], "cwd": os.getcwd()}
    if not sys.stdin.isatty():
        data = sys.stdin.buffer.read()
        if data:
            req["stdin_b64"] = base64.b64encode(data).decode()
    http = urllib.request.Request(
        f"http://10.0.2.2:{port}/{token}/interop/exec",
        data=json.dumps(req).encode(),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    try:
        with urllib.request.urlopen(http) as resp:
            out = json.load(resp)
    except urllib.error.HTTPError as e:
        if e.code == 403:
            print(
                "wsmhost: interop is disabled on the host. Enable it in wsm.toml:\n"
                "  [interop]\n  enabled = true\nthen restart wsmd (`wsm stop && wsm start`).",
                file=sys.stderr,
            )
        else:
            print(f"wsmhost: host bridge error {e.code}", file=sys.stderr)
        return 1
    except OSError as e:
        print(f"wsmhost: cannot reach the host bridge ({e}); is wsmd running?", file=sys.stderr)
        return 1
    sys.stdout.buffer.write(base64.b64decode(out.get("stdout_b64", "")))
    sys.stderr.buffer.write(base64.b64decode(out.get("stderr_b64", "")))
    return int(out.get("exit_code", 1))


if __name__ == "__main__":
    sys.exit(main())
