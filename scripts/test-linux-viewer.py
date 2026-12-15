#!/usr/bin/env python3
"""Exercise the installed Linux CLI on Xvfb with a one-frame guest fixture."""

from collections import Counter
import json
import os
from pathlib import Path
import re
import socketserver
import struct
import subprocess
import sys
import tempfile
import threading
import time


WINDOW = dict(id=42, owner="OrchardTest", title="Fixture", x=80, y=110, w=600, h=390, layer=0)
MENU = dict(id=43, owner=WINDOW["owner"], title="Menu", x=35, y=23, w=180, h=143, layer=101)


class Guest:
    state = "Running"
    menu = False
    frontmost = True

    def __init__(self):
        self.calls = []

    def control(self, request):
        if b"ResumeVm" in request:
            self.calls.append("resume")
            self.state = "Running"
            return {"Ok": {"message": "ok"}}
        if b"Status" in request:
            self.calls.append("status")
            return {"Status": dict(vm_name="Fixture", state=self.state, backend="QemuKvm",
                                   vcpus=4, memory_mb=8192, uptime_secs=10, pid=None)}
        return {"Ok": {"message": "ok"}}  # Heartbeat

    def agent(self, request):
        message = json.loads(request)
        cmd = message["cmd"]
        self.calls.append("window_ping" if cmd == "ping" and message.get("check_display") else cmd)
        if cmd == "ping":
            return dict(ok=True, macos="Version 27.2 (Build 26C123)", display_awake=True)
        if cmd == "get_window_by_id" and message["id"] == WINDOW["id"]:
            return dict(ok=True, window=WINDOW)
        if cmd == "list_all_windows":
            return dict(ok=True, windows=[MENU, WINDOW] if self.menu else [WINDOW],
                        frontmost_windows=[WINDOW["id"]] if self.frontmost else [])
        return dict(ok=True)


def listen(handler):
    server = socketserver.ThreadingTCPServer(("127.0.0.1", 0), handler)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return f"127.0.0.1:{server.server_address[1]}"


def endpoint(respond):
    class Handler(socketserver.StreamRequestHandler):
        def handle(self):
            request = self.rfile.readline()
            if request:
                self.wfile.write(json.dumps(respond(request)).encode() + b"\n")

    return listen(Handler)


class Display(socketserver.StreamRequestHandler):
    """A raw, shared RFB display that sends exactly one frame. The guest never redraws."""

    def handle(self):
        width, height = 900, 620
        send, read = self.wfile.write, self.rfile.read
        send(b"RFB 003.008\n")
        assert read(12) == b"RFB 003.008\n"
        send(b"\x01\x01")
        assert read(1) == b"\x01"
        send(bytes(4))
        read(1)
        pixel_format = struct.pack(">BBBBHHHBBBxxx", 32, 24, 0, 1, 255, 255, 255, 16, 8, 0)
        send(struct.pack(">HH", width, height) + pixel_format + struct.pack(">I", 7) + b"fixture")
        assert read(20)[0] == 0  # SetPixelFormat
        kind, _, count = struct.unpack(">BBH", read(4))
        assert kind == 2  # SetEncodings
        read(4 * count)
        assert read(10)[0] == 3  # FramebufferUpdateRequest
        send(struct.pack(">BBHHHHHi", 0, 0, 1, 0, 0, width, height, 0))
        send(b"\x40\xa0\x20\x00" * width * 24 + b"\x80\x40\xbe\x00" * width * (height - 24))
        while self.rfile.read(1024):
            pass


def xdotool(*args):
    result = subprocess.run(["xdotool", *args], capture_output=True, text=True, timeout=3)
    # A search can find nothing before the application maps the first window.
    if args[0] != "search" or result.returncode != 1:
        result.check_returncode()
    return result.stdout.strip()


def visible():
    return set(xdotool("search", "--onlyvisible", "--name", "^OrchardTest").splitlines())


def position(window):
    result = xdotool("getwindowgeometry", "--shell", window)
    fields = dict(re.findall(r"^([XY])=(-?\d+)$", result, re.M))
    return int(fields["X"]), int(fields["Y"])


def wait_for(process, condition, description):
    deadline = time.monotonic() + 8
    while process.poll() is None and time.monotonic() < deadline:
        if condition():
            return
        time.sleep(0.05)
    raise AssertionError(f"{description} failed. Exit {process.poll()}, windows {visible()}")


def check_viewer(cli, guest):
    guest.calls.clear()
    viewer = subprocess.Popen([*cli, "run", "--gui", "--window-id", "42", WINDOW["owner"]])
    try:
        wait_for(viewer, lambda: len(visible()) == 1, "detached window")
        window, = visible()
        xdotool("windowmove", window, "140", "120")
        xdotool("windowfocus", window)
        wait_for(viewer, lambda: position(window) == (140, 120), "initial position")
        wait_for(viewer, lambda: guest.calls.count("list_all_windows") >= 2, "menu owner")
        # The menu strip only opens after the pointer dwells at the top edge.
        xdotool("mousemove", "--window", window, "50", "1")
        guest.menu = True
        wait_for(viewer, lambda: len(visible()) == 2, "menu open")
        popup, = visible() - {window}
        x, y = position(popup)
        xdotool("windowmove", window, "350", "219")
        wait_for(viewer, lambda: position(popup) == (x + 210, y + 99), "menu movement without damage")
        # Keep both guest windows visible, but switch menu ownership to a windowless app.
        guest.frontmost = False
        wait_for(viewer, lambda: visible() == {window}, "menu ownership change")
        counts = Counter(guest.calls)
        assert counts["window_ping"] == counts["get_window_by_id"] == 1, counts
        assert not counts["launch"] and not counts["exec"], counts
    finally:
        if viewer.poll() is None:
            viewer.terminate()
        try:
            viewer.wait(timeout=5)
        except subprocess.TimeoutExpired:
            viewer.kill()
            viewer.wait()
            raise


def check_startup(cli, guest):
    for state in ("Running", "Paused"):
        guest.state = state
        guest.calls.clear()
        result = subprocess.run([*cli, "macos27", "startup"], capture_output=True, text=True, timeout=10)
        assert result.returncode == 0 and "27.2" in result.stdout, result
        expected = ["status", "resume", "ping"] if state == "Paused" else ["status", "ping"]
        assert guest.calls == expected, guest.calls


def run(binary, root):
    os.chdir(root)
    guest = Guest()
    config = root / "fixture.toml"
    cli = [binary, "--config", config]
    subprocess.run([*cli, "init"], stdout=subprocess.DEVNULL, check=True, timeout=10)
    text = config.read_text()
    for key, value in {
        "control_addr": endpoint(guest.control),
        "guest_agent_addr": endpoint(guest.agent),
        "vnc_addr": listen(Display),
        "opencore_image": str(root / "OpenCore-macos27.qcow2"),
    }.items():
        text, n = re.subn(f"^{key} = .*", f"{key} = {json.dumps(value)}", text, flags=re.M)
        assert n == 1, key
    config.write_text(text.replace("clipboard_sync = true", "clipboard_sync = false"))
    check_startup(cli, guest)
    check_viewer(cli, guest)
    print("Startup, detached window, menu movement and focus checks passed")


if __name__ == "__main__":
    # Keep the desktop, files and instance selection private to this run.
    binary = Path(sys.argv[1]).resolve()
    if len(sys.argv) == 2:
        with tempfile.TemporaryDirectory(prefix="orchard-display-") as home:
            env = {k: os.environ[k] for k in ("PATH", "LD_LIBRARY_PATH") if k in os.environ}
            env.update(HOME=home, XDG_RUNTIME_DIR=home, WSM_LANG="en")
            subprocess.run(["xvfb-run", "-a", "-s", "-screen 0 1440x900x24 -nolisten tcp",
                            sys.executable, str(Path(__file__).resolve()), binary, "--worker"],
                           env=env, check=True, timeout=90)
    elif sys.argv[2:] == ["--worker"] and Path.home().name.startswith("orchard-display-"):
        run(binary, Path.home())
    else:
        raise SystemExit("usage: python3 scripts/test-linux-viewer.py target/release/wsm")
