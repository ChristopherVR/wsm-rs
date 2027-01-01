#!/usr/bin/env python3
"""Check the installed CLI and native viewers against a simulated guest."""

from collections import Counter
import json
import os
from pathlib import Path
import re
import socket
import socketserver
import struct
import subprocess
import sys
import tempfile
import threading
import time


LOCALES = Path(__file__).resolve().parents[1] / "crates/wsm-cli/locales"
WINDOW = dict(id=42, owner="OrchardTest", title="Fixture", x=80, y=110, w=600, h=390, layer=0)
MENU = dict(id=43, owner=WINDOW["owner"], title="Menu", x=35, y=23, w=180, h=143, layer=101)


class Guest:
    state = "Running"
    mode = "normal"
    menu = False
    frontmost = True
    helper = None
    behind = False

    def __init__(self):
        self.after_start = None
        self.calls = []
        self.sessions = []

    def control(self, request):
        if b"SignInBrowser" in request:
            self.calls.append("browser_ready")
            return {"SignInBrowser": {"ready": self.mode != "old-daemon"}}
        if b"ResumeVm" in request:
            self.calls.append("resume")
            self.state = "Running"
            return {"Ok": {"message": "ok"}}
        if b"StartVm" in request:
            self.calls.append("start")
            if self.after_start:
                self.state = self.after_start
                return {"Ok": {"message": "accepted"}}
        if b"Status" in request:
            self.calls.append("status")
            return {"Status": dict(vm_name="Fixture", state=self.state, backend="QemuKvm",
                                   vcpus=4, memory_mb=8192, uptime_secs=10, pid=None,
                                   last_exit="fixture boot ended" if self.state in ("Stopped", "Error") else None)}
        return {"Ok": {"message": "ok"}}  # Heartbeat

    def agent(self, request):
        message = json.loads(request)
        cmd = message["cmd"]
        self.calls.append("window_ping" if cmd == "ping" and message.get("check_display") else cmd)
        if cmd == "probe_video_encoder":
            assert message["verify_frame"] is True
            if self.mode == "frame":
                return dict(ok=True, stage="frame", status=0, bytes=128)
            if self.mode == "frame-empty":
                return dict(ok=True, stage="frame", status=0, bytes=0)
            if self.mode == "frame-invalid":
                return dict(ok=True, stage="invalid_frame")
            if self.mode == "frame-callback":
                return dict(ok=True, stage="callback", status=-12903)
            if self.mode == "frame-timeout":
                return dict(ok=True, stage="timeout")
            if self.mode == "encoder-ready":
                return dict(ok=True, stage="prepare", status=0)
            if self.mode == "encoder-missing":
                return dict(ok=True, stage="create", status=-12908)
            if self.mode == "encoder-failed":
                return dict(ok=True, stage="prepare", status=-12903)
            return dict(ok=False, error="unknown cmd: probe_video_encoder")
        if cmd == "ping":
            if self.after_start and self.state == self.after_start:
                return dict(ok=False)
            if self.mode == "legacy":
                return dict(ok=True)
            version = "26.3" if self.mode == "old" else "27.2"
            return dict(ok=True, macos=f"Version {version} (Build 26C123)", display_awake=True,
                        sign_in_browser=self.mode != "old-agent")
        if cmd == "exec":
            if message["command"] == "/bin/sh" and message["args"][2:3] == ["orchard-browser"]:
                args = message["args"]
                assert not message["shell"] and args[0] == "-c" and len(args) == 5
                assert "setDefaultApplication" in args[1] and "on open location" in args[4]
                self.calls.append("configure-" + args[3])
                return dict(ok=True, exit_code=int(self.mode == "decline"))
            if message["command"] == "/usr/bin/osascript" and self.sessions:
                assert not message["shell"] and message["args"][:3] == ["-l", "JavaScript", "-e"]
                session = self.sessions.pop(0) if len(self.sessions) > 1 else self.sessions[0]
                if session is None:  # agent not running at the first login screen
                    return None
                return dict(ok=True, exit_code=0, stdout=json.dumps(session))
            if message["command"] == "sw_vers -productVersion":
                self.calls.append("version")
                return dict(ok=True, exit_code=0, stdout="27.2\n")
            args = message["args"]
            if message["command"] == "/bin/bash" and args[-2:-1] == ["orchard27-session"]:
                self.calls.append(args[-1])
                if self.mode == "error":
                    return dict(ok=True, exit_code=2, stderr="fixture preference error")
                return dict(ok=True, exit_code=0, stdout="fixture " + args[-1])
            return dict(ok=True, exit_code=1, stderr="unexpected command")
        if cmd == "launch" and message["app"] == WINDOW["owner"]:
            return dict(ok=True, window=WINDOW)
        if cmd == "get_window_by_id" and message["id"] == WINDOW["id"]:
            return dict(ok=True, window=WINDOW)
        if cmd == "get_window_by_id" and self.helper and not self.helper["layer"]:
            if message["id"] == self.helper["id"]:
                self.calls.append("attached-helper")
                return dict(ok=True, window=self.helper)
        if cmd == "list_all_windows":
            if self.mode == "dismissed":
                return dict(ok=True, windows=[], frontmost_windows=[])
            if self.helper:
                if self.behind:
                    return dict(ok=True, windows=[WINDOW, self.helper], frontmost_windows=[self.helper["id"]])
                return dict(ok=True, windows=[self.helper, WINDOW], frontmost_windows=[self.helper["id"]])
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
                reply = respond(request)
                if reply is not None:
                    self.wfile.write(json.dumps(reply).encode() + b"\n")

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
        try:
            while self.rfile.read(1024):
                pass
        except ConnectionResetError:
            pass  # Windows closes outstanding display reads when the viewer exits.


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
    windows = f", windows {visible()}" if sys.platform == "linux" else ""
    raise AssertionError(f"{description} failed. Exit {process.poll()}{windows}")


def check_windows_viewer(cli, guest):
    # Like a shortcut, this viewer releases its private console before it
    # has to start a second viewer. The latter must attach without relaunching.
    guest.calls.clear()
    guest.mode, guest.helper = "normal", None
    viewer = subprocess.Popen([*cli, "run", "--gui", WINDOW["owner"]],
                              creationflags=subprocess.CREATE_NO_WINDOW)
    try:
        wait_for(viewer, lambda: guest.calls.count("list_all_windows") >= 2, "Windows primary viewer")
        guest.helper = dict(WINDOW, id=57, title="Web Inspector", x=610, w=240)
        wait_for(viewer, lambda: "attached-helper" in guest.calls, "Windows child viewer attachment")
    finally:
        guest.mode = "dismissed"
        try:
            viewer.wait(timeout=5)
        except subprocess.TimeoutExpired:
            viewer.kill()
            viewer.wait()
            raise
    assert viewer.returncode == 0, viewer.returncode
    assert guest.calls.count("launch") == guest.calls.count("attached-helper") == 1, guest.calls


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
        guest.menu, guest.frontmost = False, True
        # A separate app appeared after a click. Attach by ID, including a
        # floating helper an older agent omits from get_window_by_id.
        for wid, layer, behind in ((57, 0, False), (58, 3, False), (59, 0, True)):
            xdotool("windowfocus", window)
            xdotool("mousemove", "--window", window, "230", "175")
            xdotool("click", "1")
            guest.behind = behind
            guest.helper = dict(WINDOW, id=wid, owner="OrchardTestHelper", layer=layer, h=115)
            wait_for(viewer, lambda: len(visible()) == 2, "cross-app window")
            guest.helper = None
            wait_for(viewer, lambda: visible() == {window}, "cross-app window dismissed")
        assert guest.calls.count("get_window_by_id") == 4 and "launch" not in guest.calls, guest.calls
    finally:
        if viewer.poll() is None:
            viewer.terminate()
        try:
            viewer.wait(timeout=5)
        except subprocess.TimeoutExpired:
            viewer.kill()
            viewer.wait()
            raise


def check_video_encoder(cli, guest, config):
    def probe():
        guest.calls.clear()
        return subprocess.run([*cli, "gpu", "encoder"], capture_output=True,
                              encoding="utf-8", timeout=12)

    try:
        for mode, expected, message in (
            ("frame", 0, "encoded one synthetic frame"),
            ("frame-empty", 1, "Invalid video encoder probe reply"),
            ("frame-invalid", 1, "did not return a valid nonempty H.264 sample"),
            ("frame-callback", 1, "callback: OSStatus -12903"),
            ("frame-timeout", 1, "Timed out"),
            ("encoder-ready", 0, "session prepared; frames not verified"),
            ("encoder-missing", 1, "create: OSStatus -12908"),
            ("encoder-failed", 1, "prepare: OSStatus -12903"),
            ("legacy", 1, "too old"),
        ):
            guest.mode = mode
            result = probe()
            assert guest.calls == ["probe_video_encoder"], guest.calls
            assert result.returncode == expected and message in result.stdout + result.stderr, result

        previous = config.read_text(encoding="utf-8")
        # Bind without listening, so the target is deterministically unreachable.
        with socket.socket() as offline:
            offline.bind(("127.0.0.1", 0))
            address = f"127.0.0.1:{offline.getsockname()[1]}"
            config.write_text(re.sub(r'^guest_agent_addr = .*', f'guest_agent_addr = "{address}"',
                                     previous, flags=re.M), encoding="utf-8")
            try:
                result = probe()
                assert not guest.calls, guest.calls
                assert result.returncode != 0 and "Could not query" in result.stderr, result
            finally:
                config.write_text(previous, encoding="utf-8")
    finally:
        guest.mode = "normal"


def check_acknowledged_start_failure(cli, guest, config):
    previous = config.read_text(encoding="utf-8")
    # Even the regressed binary must not open a real display or connect to a live port.
    config.write_text(re.sub(r'^vnc_addr = .*', 'vnc_addr = "invalid-address"',
                             previous, flags=re.M), encoding="utf-8")
    try:
        for end_state in ("Stopped", "Error"):
            guest.state, guest.after_start = "Running", end_state
            guest.calls.clear()
            result = subprocess.run([*cli, "start", "--gui"], capture_output=True,
                                    encoding="utf-8", timeout=25)
            assert guest.calls.count("start") == 1, guest.calls
            assert result.returncode != 0 and "fixture boot ended" in result.stderr, result
            assert "exec" not in guest.calls and "Opening borderless" not in result.stdout, result
    finally:
        guest.state, guest.after_start = "Running", None
        config.write_text(previous, encoding="utf-8")


def check_startup(cli, guest):
    for lang in ("en", "de", "fr", "hr", "pl", "es", "pt-BR", "it", "zh-CN", "ja", "ko", "ru"):
        catalog = LOCALES / (lang.split("-")[0] + ".json")
        words = {} if lang == "en" else json.loads(catalog.read_text(encoding="utf-8"))

        def translated(text):
            return text if lang == "en" else words[text]

        def invoke(*args):
            guest.calls.clear()
            return subprocess.run([*cli, *args], capture_output=True, encoding="utf-8",
                                  env=dict(os.environ, WSM_LANG=lang), timeout=15)

        # Help must work locally. Its translated text must preserve the actual option.
        result = invoke("help", "macos27", "startup")
        about = translated("Time startup to orchard-agent readiness and optionally configure app restoration")
        assert result.returncode == 0 and "--reopen-apps" in result.stdout, result
        assert " ".join(about.split()) in " ".join(result.stdout.split()), result
        assert not guest.calls, (lang, guest.calls)

        guest.state = "Paused"
        result = invoke("browser", "--help")
        about = translated("Show or change the browser for ChatGPT and Codex sign-in")
        assert result.returncode == 0 and " ".join(about.split()) in " ".join(result.stdout.split()), result
        assert all(word in result.stdout for word in ("macos", "copy", "windows")), result
        assert not guest.calls, (lang, guest.calls)
        result = invoke("browser")
        assert result.returncode == 0 and translated("Sign-in browser is set to {}.").format("macos") in result.stdout, result
        assert not guest.calls, (lang, guest.calls)

        # Both status commands must leave a paused guest alone, even if TCP is reachable.
        guest.state = "Paused"
        for args in (("status",), ("macos27", "status")):
            result = invoke(*args)
            assert result.returncode == 0 and translated("Paused") in result.stdout, result
            assert guest.calls == ["status"], (lang, args, guest.calls)

        for state, mode, setting in (
            ("Running", "normal", None), ("Paused", "normal", None), ("Running", "legacy", None),
            ("Running", "normal", "on"), ("Paused", "normal", "off"),
            ("Running", "old", "on"), ("Running", "error", "off"),
        ):
            guest.state, guest.mode = state, mode
            extra = ["--reopen-apps", setting] if setting else []
            result = invoke("macos27", "startup", *extra)
            expected = ["status", "resume", "ping"] if state == "Paused" else ["status", "ping"]
            if mode == "legacy":
                expected += ["exec", "version"]
            if setting and mode != "old":
                expected += ["exec", setting]
            assert guest.calls == expected, (lang, state, mode, guest.calls, result)
            assert (result.returncode == 0) == (mode not in ("old", "error")), result
            if mode == "old":
                error = "Could not confirm a running macOS 27 guest."
                assert translated(error) in result.stderr, result
                continue
            label = "resume" if state == "Paused" else "already running"
            assert "27.2" in result.stdout and translated(label) in result.stdout, result
            if mode == "error":
                error = "could not update session preferences: {}"
                assert translated(error).format("fixture preference error") in result.stderr, result
    guest.mode = "normal"
    print("Help, browser selection, status, startup and app restoration checks passed in 12 languages")


def check_login(cli, guest):
    """A responding agent can be locked before, during and after sign-in."""
    keys = []

    class Keyboard(socketserver.StreamRequestHandler):
        def handle(self):
            self.wfile.write(b'{"QMP":{}}\n')
            for line in self.rfile:
                message = json.loads(line)
                if message["execute"] == "input-send-event":
                    for event in message["arguments"]["events"]:
                        if event["data"]["down"]:
                            keys.append(event["data"]["key"]["data"])
                self.wfile.write(b'{"return":{}}\n')

    endpoint = "tcp:" + listen(Keyboard)
    locked = dict(active=True, user="orchard", audit=1, locked=True, login_window=True, secure=True)
    desktop = dict(locked, locked=False, login_window=False, secure=False)

    def login(*sessions, password="x6q", wait=3):
        guest.sessions = list(sessions)
        guest.calls.clear()
        keys.clear()
        result = subprocess.run([*cli, "login", "--password-stdin", "--qmp-addr", endpoint,
                                 "--wait-secs", str(wait)], input=password + "\n",
                                capture_output=True, encoding="utf-8", timeout=12)
        assert password not in result.stdout + result.stderr
        return result

    guest.state = "Paused"
    result = login(desktop)
    assert result.returncode == 0 and "already unlocked" in result.stdout and not keys, result
    assert guest.calls == ["status", "resume", "exec"], guest.calls
    for session in ({}, dict(locked, active=False), dict(desktop, login_window=True)):
        assert login(session).returncode != 0 and not keys
    assert login(locked, password="x\tq").returncode != 0 and not keys
    assert login(locked, dict(locked, audit=2)).returncode != 0 and keys == ["shift"]
    assert login(locked, desktop).returncode == 0 and keys == ["shift"]
    for initial in (locked, None):
        result = login(initial, initial, locked, desktop)
        assert result.returncode == 0 and "desktop unlocked" in result.stdout, result
        assert keys == ["shift", "meta_l", "a", "backspace", "x", "6", "q", "ret"], keys
        assert guest.calls[-1] == "setup_host", guest.calls
    for final in (locked, dict(desktop, user="other")):
        result = login(locked, locked, final, wait=1)
        assert result.returncode != 0 and "Timed out" in result.stderr, result
        assert keys.count("ret") == 1 and "setup_host" not in guest.calls
    guest.sessions.clear()
    print("Login, resume, session change and unlock verification checks passed")


def check_browser(cli, guest, root, config, text):
    def select(mode):
        guest.calls.clear()
        return subprocess.run([*cli, "browser", mode], capture_output=True, encoding="utf-8", timeout=15)

    pref = root / "data" / "runtime" / "sign-in-browser"
    result = select("copy")
    assert result.returncode != 0 and not pref.exists() and not guest.calls, result
    if sys.platform != "win32":
        assert select("windows").returncode != 0 and not pref.exists() and not guest.calls
        return

    # All paths belong to this test's private home. No live Mac or system browser is used.
    for data in (root / ".wsm-data", root / "wsm-rs" / "wsm" / "data"):
        data.mkdir(exist_ok=True, parents=True)
        (data / "agent-token").write_text("fixture", encoding="utf-8")
    config.write_text(text, encoding="utf-8")
    for mode in ("old-agent", "old-daemon"):
        guest.mode = mode
        result = select("windows")
        assert result.returncode != 0 and "exec" not in guest.calls and not pref.exists(), result
    guest.mode = "decline"
    result = select("windows")
    assert result.returncode != 0 and "configure-windows" in guest.calls and not pref.exists(), (result, guest.calls)
    guest.mode = "normal"
    for mode in ("copy", "windows", "copy", "windows", "macos"):
        result = select(mode)
        assert result.returncode == 0 and pref.read_text() == mode and "configure-" + mode in guest.calls, result
    print("Windows sign-in mode, compatibility and cancelled approval checks passed")


def check_window_places(cli, guest, root, config, text):
    """`[compositor] open_on`, on every monitor of this PC."""
    import ctypes
    from ctypes import wintypes

    user32 = ctypes.windll.user32
    user32.SetThreadDpiAwarenessContext.argtypes = [ctypes.c_void_p]
    user32.SetThreadDpiAwarenessContext(ctypes.c_void_p(-1))  # As app windows: not DPI aware.
    monitors = []
    each_monitor = ctypes.WINFUNCTYPE(wintypes.BOOL, ctypes.c_void_p, ctypes.c_void_p,
                                      ctypes.POINTER(wintypes.RECT), wintypes.LPARAM)

    def add(_monitor, _dc, r, _data):
        monitors.append((r[0].left, r[0].top, r[0].right, r[0].bottom))
        return True

    user32.EnumDisplayMonitors(None, None, each_monitor(add), 0)
    each_window = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)

    def middle_of_window(pid):
        found = []

        def look(hwnd, _data):
            owner, rect, name = wintypes.DWORD(), wintypes.RECT(), ctypes.create_unicode_buffer(64)
            user32.GetWindowThreadProcessId(wintypes.HWND(hwnd), ctypes.byref(owner))
            user32.GetWindowTextW(wintypes.HWND(hwnd), name, 64)
            if owner.value == pid and WINDOW["owner"] in name.value and user32.IsWindowVisible(wintypes.HWND(hwnd)):
                user32.GetWindowRect(wintypes.HWND(hwnd), ctypes.byref(rect))
                found.append(((rect.left + rect.right) // 2, (rect.top + rect.bottom) // 2))
            return True

        user32.EnumWindows(each_window(look), 0)
        return found[0] if found else None

    def opens_on(mode, expected):
        config.write_text(text.replace('open_on = "pointer"', f'open_on = "{mode}"'), encoding="utf-8")
        guest.calls.clear()
        guest.mode, guest.helper = "normal", None
        viewer = subprocess.Popen([*cli, "run", "--gui", WINDOW["owner"]], creationflags=subprocess.CREATE_NO_WINDOW)
        try:
            wait_for(viewer, lambda: middle_of_window(viewer.pid), f"window with open_on {mode}")
            x, y = middle_of_window(viewer.pid)
            areas = [expected] if expected else monitors
            assert any(a[0] <= x < a[2] and a[1] <= y < a[3] for a in areas), (mode, (x, y), areas)
        finally:
            guest.mode = "dismissed"
            try:
                viewer.wait(timeout=5)
            except subprocess.TimeoutExpired:
                viewer.kill()
                viewer.wait()
                raise
        return x, y

    assert 'open_on = "pointer"' in text
    opens_on("pointer", None)  # The pointer is the user's: it can move meanwhile.
    opens_on("main", next(m for m in monitors if m[:2] == (0, 0)))
    for m in monitors + monitors[:1]:  # The first time there is nothing to remember.
        for old in root.rglob("window-places/*.txt"):
            old.write_text(f"{(m[0] + m[2]) // 2},{(m[1] + m[3]) // 2}")
        place = opens_on("last", m if list(root.rglob("window-places/*.txt")) else None)
        memory = list(root.rglob("window-places/*.txt"))
        assert [f.read_text() for f in memory] == [f"{place[0]},{place[1]}"], (memory, place)
    print(f"Window places on {len(monitors)} monitor(s) passed")


def run(binary, root):
    os.chdir(root)
    guest = Guest()
    config = root / "fixture.toml"
    cli = [binary, "--config", config]
    subprocess.run([*cli, "init"], stdout=subprocess.DEVNULL, check=True, timeout=10)
    text = config.read_text(encoding="utf-8")
    for key, value in {
        "name": "Fixture",
        "control_addr": endpoint(guest.control),
        "guest_agent_addr": endpoint(guest.agent),
        "vnc_addr": listen(Display),
        "opencore_image": str(root / "OpenCore-macos27.qcow2"),
    }.items():
        text, n = re.subn(f"^{key} = .*", lambda _: f"{key} = {json.dumps(value)}", text, flags=re.M)
        assert n == 1, key
    text = text.replace("[vm]\n", f"[vm]\ndata_dir = {json.dumps(str(root / 'data'))}\n", 1)
    isolated = text.replace("clipboard_sync = true", "clipboard_sync = false")
    config.write_text(isolated, encoding="utf-8")
    check_video_encoder(cli, guest, config)
    check_acknowledged_start_failure(cli, guest, config)
    check_startup(cli, guest)
    check_login(cli, guest)
    check_browser(cli, guest, root, config, text)
    config.write_text(isolated, encoding="utf-8")
    if sys.platform == "linux":
        check_viewer(cli, guest)
        print("Detached window, menu movement, focus and cross-app handoff checks passed")
    elif sys.platform == "win32":
        # A released console handle can be reused. Exercise fresh viewers.
        for _ in range(3):
            check_windows_viewer(cli, guest)
        print("Windows child viewer attachment after console release passed")
        check_window_places(cli, guest, root, config, isolated)


if __name__ == "__main__":
    # Keep the desktop, files and instance selection private to this run.
    if len(sys.argv) == 2:
        binary = Path(sys.argv[1]).resolve()
        # Windows can hold files of a viewer that was just closed for a few seconds.
        with tempfile.TemporaryDirectory(prefix="orchard-display-", ignore_cleanup_errors=True) as home:
            env = {k: os.environ[k] for k in ("PATH", "LD_LIBRARY_PATH", "SystemRoot", "WINDIR") if k in os.environ}
            env.update(HOME=home, USERPROFILE=home, APPDATA=home, LOCALAPPDATA=home, TMP=home, TEMP=home,
                       XDG_RUNTIME_DIR=home, WSM_LANG="en")
            command = [sys.executable, str(Path(__file__).resolve()), binary, "--worker"]
            if sys.platform == "linux":
                # Without -noreset, Xvfb starts over whenever its last client leaves, as each xdotool
                # does before the viewer's window is there, and refuses connections meanwhile.
                command = ["xvfb-run", "-a", "-s", "-screen 0 1440x900x24 -nolisten tcp -noreset", *command]
            subprocess.run(command, env=env, check=True, timeout=180)
    elif sys.argv[2:] == ["--worker"] and Path.home().name.startswith("orchard-display-"):
        run(Path(sys.argv[1]).resolve(), Path.home())
    else:
        raise SystemExit("usage: python scripts/test-cli.py <path to wsm or wsm.exe>")
