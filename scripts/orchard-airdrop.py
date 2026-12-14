#!/usr/bin/python3
"""orchard-airdrop: send files with AirDrop through the host's Wi-Fi radio.

usage: orchard-airdrop [--to NAME] FILE...
       orchard-airdrop --list

macOS in Orchard has no Wi-Fi radio of its own, so the host (Windows or Linux) does the
AirDrop part. Without --to, the first device found gets the files; --list shows the devices
in range. Set the iPhone or iPad to receive from "Everyone for 10 minutes".
The Finder Quick Action "Send with AirDrop (via PC)" runs this with --notify.
"""
import json
import os
import re
import secrets
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request

SUPPORT = os.path.expanduser("~/Library/Application Support/Orchard")


def read(name, default=None):
    try:
        with open(os.path.join(SUPPORT, name), encoding="utf-8") as f:
            return f.read().strip()
    except OSError:
        return default


def notify(text):
    script = 'display notification "%s" with title "AirDrop"' % text.replace("\\", "\\\\").replace('"', '\\"')
    subprocess.run(["/usr/bin/osascript", "-e", script], capture_output=True)


def main(argv):
    to, files, listing, use_notify = None, [], False, False
    it = iter(argv)
    for a in it:
        if a in ("-h", "--help"):
            print(__doc__.strip())
            return 0
        if a == "--to":
            to = next(it, None)
        elif a.startswith("--to="):
            to = a[5:]
        elif a == "--list":
            listing = True
        elif a == "--notify":
            use_notify = True
        else:
            files.append(a)

    def fail(msg):
        print("orchard-airdrop: " + msg, file=sys.stderr)
        if use_notify:
            notify(msg)
        return 1

    token = read("agent-token")
    if not token:
        return fail("no agent token; run `wsm agent install` on the host")
    base = "http://10.0.2.2:%s/%s" % (read("bridge-port", "47905"), token)

    def call(method, path, data=None, ctype=None, timeout=900):
        req = urllib.request.Request(base + path, data=data, method=method)
        if ctype:
            req.add_header("Content-Type", ctype)
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.read()

    try:
        if listing:
            devices = json.loads(call("GET", "/airdrop/devices", timeout=60))
            if not devices:
                print("No AirDrop devices in range. Set the iPhone to receive from Everyone.")
            for d in devices:
                print(d.get("name", "?"))
            return 0
        if not files:
            print(__doc__.strip(), file=sys.stderr)
            return 2
        staged = []
        for f in files:
            if not os.path.isfile(f):
                return fail("not a file: " + f)
            # The host may be Windows: no : < > " | ? * backslash or control characters, no trailing dot.
            base = re.sub(r'[:<>"|?*\\\x00-\x1f]', "_", os.path.basename(f)).rstrip(". ") or "file"
            name = "%s-%s" % (secrets.token_hex(8), base)
            with open(f, "rb") as fh:
                call("PUT", "/from-macos/" + urllib.parse.quote(name, safe=""), data=fh.read(),
                     ctype="application/octet-stream")
            staged.append(name)
        if use_notify:
            notify("Sending %s..." % (os.path.basename(files[0]) if len(files) == 1 else "%d files" % len(files)))
        body = json.dumps({"files": staged, "to": to}).encode()
        out = json.loads(call("POST", "/airdrop/send", data=body, ctype="application/json"))
    except urllib.error.HTTPError as e:
        detail = e.read().decode("utf-8", "replace").strip()
        if e.code == 403:
            return fail("AirDrop is off on the host. Turn it on in wsm.toml ([airdrop] enabled = true).")
        return fail(detail or "host bridge error %d" % e.code)
    except OSError as e:
        return fail("cannot reach the host (%s); is wsmd running?" % e)
    msg = out.get("message", "")
    if not out.get("ok"):
        return fail(msg or "AirDrop failed")
    print(msg)
    if use_notify:
        notify(msg)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
