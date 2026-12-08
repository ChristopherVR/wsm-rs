#!/usr/bin/env python3
"""Orchard (wsm-rs) Host Bridge for WSL2/Linux:
- Port 47905: Two-way Drag & Drop staging (Windows <-> macOS)
- Port 47906: High-speed macOS Finder-compatible RFC 4918 WebDAV server exposing all Windows drives
              (/mnt/c, /mnt/d, ...) so macOS mounts them natively via `/sbin/mount_webdav`.
"""
import datetime
import email.utils
import http.server
import json
import mimetypes
import os
import shutil
import socketserver
import threading
import urllib.parse
import xml.sax.saxutils as xmlutils

WIN_USER = os.environ.get("ORCHARD_WIN_USER", "Christopher")
DROP_ROOT = f"/mnt/c/Users/{WIN_USER}/AppData/Local/wsm-rs/wsm/data/drops"
WIN_DROP_FROM_MAC = f"C:\\Users\\{WIN_USER}\\AppData\\Local\\wsm-rs\\wsm\\data\\drops\\from-macos"
os.makedirs(os.path.join(DROP_ROOT, "to-macos"), exist_ok=True)
os.makedirs(os.path.join(DROP_ROOT, "from-macos"), exist_ok=True)

DRIVES_ROOT = "/mnt"

# macOS Finder writes AppleDouble (._*) and metadata sidecars before opening/saving files on
# network volumes and immediately reads them back. Following mxhm11cr/WSM's proven pattern,
# we keep these in memory (never polluting Windows NTFS drives) so read-back succeeds cleanly.
MACOS_LITTER_NAMES = {
    ".DS_Store",
    ".localized",
    ".metadata_never_index",
    ".Spotlight-V100",
    ".Trashes",
    ".fseventsd",
    ".TemporaryItems",
    ".VolumeIcon.icns",
    ".ql_disablethumbnails",
    ".ql_disablecache",
    ".hidden",
    "Backups.backupdb",
    "mach_kernel",
}

LITTER_STORE = {}
LITTER_LOCK = threading.Lock()
LITTER_MAX_ENTRIES = 20000
LITTER_MAX_BYTES = 1024 * 1024

WIN_SKIP_ROOT_ENTRIES = {
    "$recycle.bin",
    "$winreagent",
    "$windows.~ws",
    "$windows.~bt",
    "$sysreset",
    "system volume information",
    "pagefile.sys",
    "hiberfil.sys",
    "swapfile.sys",
    "dumpstack.log",
    "dumpstack.log.tmp",
    "config.msi",
    "recovery",
    "perflogs",
}


INTERNAL_EXCLUDED_PORTS = {
    22,
    53,
    135,
    139,
    445,
    4444,
    5900,
    47900,
    47901,
    47902,
    47903,
    47904,
    47905,
    47906,
    47907,
    47908,
    47909,
    47910,
}


def discover_listening_host_ports():
    """Read /proc/net/tcp{,6} directly (zero subprocesses) to list active host TCP dev ports."""
    ports = set()
    for proc_path in ("/proc/net/tcp", "/proc/net/tcp6"):
        try:
            with open(proc_path, "r", encoding="utf-8") as f:
                next(f, None)
                for line in f:
                    parts = line.split()
                    if len(parts) < 4 or parts[3] != "0A":
                        continue
                    local_addr = parts[1]
                    if ":" not in local_addr:
                        continue
                    port = int(local_addr.rsplit(":", 1)[1], 16)
                    if 1024 <= port < 49152 and port not in INTERNAL_EXCLUDED_PORTS:
                        ports.add(port)
        except OSError:
            pass
    return sorted(ports)


class DropHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        pass

    def do_HEAD(self):
        path = urllib.parse.unquote(self.path)
        if path.startswith("/to-macos/"):
            name = os.path.basename(path[len("/to-macos/"):])
            full = os.path.join(DROP_ROOT, "to-macos", name)
            if os.path.isfile(full):
                self.send_response(200)
                self.send_header("Content-Length", str(os.path.getsize(full)))
                self.end_headers()
                return
        self.send_response(404)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def do_GET(self):
        path = urllib.parse.unquote(self.path).split("?", 1)[0]
        if path == "/host-ports":
            body = json.dumps({"ports": discover_listening_host_ports()}).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(body)
            return
        if path.startswith("/to-macos/"):
            name = os.path.basename(path[len("/to-macos/"):])
            full = os.path.join(DROP_ROOT, "to-macos", name)
            if os.path.isfile(full):
                size = os.path.getsize(full)
                self.send_response(200)
                self.send_header("Content-Length", str(size))
                self.end_headers()
                with open(full, "rb") as f:
                    shutil.copyfileobj(f, self.wfile)
                return
        self.send_response(404)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def do_PUT(self):
        path = urllib.parse.unquote(self.path)
        if path.startswith("/from-macos/"):
            name = os.path.basename(path[len("/from-macos/"):])
            length = int(self.headers.get("Content-Length", "0"))
            data = self.rfile.read(length) if length > 0 else b""
            full = os.path.join(DROP_ROOT, "from-macos", name)
            with open(full, "wb") as f:
                f.write(data)
            win_path = f"{WIN_DROP_FROM_MAC}\\{name}\n".encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Length", str(len(win_path)))
            self.end_headers()
            self.wfile.write(win_path)
            return
        self.send_response(400)
        self.send_header("Content-Length", "0")
        self.end_headers()


class WebDavHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        pass

    def _is_macos_litter(self, raw_path=None):
        clean = urllib.parse.unquote((raw_path if raw_path is not None else self.path).split("?", 1)[0]).rstrip("/")
        if not clean:
            return False
        base = os.path.basename(clean)
        return base.startswith("._") or base in MACOS_LITTER_NAMES

    def _litter_key(self, raw_path=None):
        return self._fs_path(raw_path).lower()

    def _read_request_body(self, max_bytes=None):
        te = self.headers.get("Transfer-Encoding", "").lower()
        if "chunked" in te:
            chunks = []
            total = 0
            while True:
                line = self.rfile.readline().strip()
                if not line:
                    break
                size = int(line.split(b";", 1)[0], 16)
                if size == 0:
                    # Consume trailing CRLF / trailers
                    while True:
                        tr = self.rfile.readline()
                        if not tr or tr in (b"\r\n", b"\n"):
                            break
                    break
                data = self.rfile.read(size)
                self.rfile.read(2)  # CRLF
                if max_bytes is None or total < max_bytes:
                    take = data if max_bytes is None else data[: max(0, max_bytes - total)]
                    chunks.append(take)
                    total += len(take)
            return b"".join(chunks)
        length = int(self.headers.get("Content-Length", "0"))
        if length <= 0:
            return b""
        if max_bytes is not None and length > max_bytes:
            kept = self.rfile.read(max_bytes)
            rem = length - max_bytes
            while rem > 0:
                chunk = self.rfile.read(min(65536, rem))
                if not chunk:
                    break
                rem -= len(chunk)
            return kept
        return self.rfile.read(length)

    def _litter_prop_entry(self, href, name, size):
        now = datetime.datetime.now(tz=datetime.timezone.utc)
        mtime = email.utils.format_datetime(now, usegmt=True)
        ctime = now.strftime("%Y-%m-%dT%H:%M:%SZ")
        display = xmlutils.escape(name)
        href_escaped = xmlutils.escape(urllib.parse.quote(href, safe="/"))
        return (
            f"<D:response><D:href>{href_escaped}</D:href><D:propstat><D:prop>"
            f"<D:displayname>{display}</D:displayname>"
            f"<D:resourcetype/>"
            f"<D:getcontentlength>{size}</D:getcontentlength>"
            f"<D:getcontenttype>application/octet-stream</D:getcontenttype>"
            f"<D:getlastmodified>{mtime}</D:getlastmodified>"
            f"<D:creationdate>{ctime}</D:creationdate>"
            f"</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
        )

    def _fs_path(self, req_path=None):
        raw = urllib.parse.unquote(req_path if req_path is not None else self.path)
        # Strip query string if any
        if "?" in raw:
            raw = raw.split("?", 1)[0]
        parts = [p for p in raw.split("/") if p and p != "." and p != ".."]
        return os.path.join(DRIVES_ROOT, *parts) if parts else DRIVES_ROOT

    def _send_empty(self, code, reason=None, extra_headers=None):
        self.send_response(code, reason)
        if extra_headers:
            for k, v in extra_headers.items():
                self.send_header(k, v)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def do_OPTIONS(self):
        self._send_empty(
            200,
            extra_headers={
                "DAV": "1, 2",
                "MS-Author-Via": "DAV",
                "Allow": "OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, PROPFIND, PROPPATCH, MOVE, COPY, LOCK, UNLOCK",
            },
        )

    def do_LOCK(self):
        length = int(self.headers.get("Content-Length", "0"))
        if length > 0:
            self.rfile.read(length)
        token = "opaquelocktoken:orchard-host-lock-1"
        body = (
            '<?xml version="1.0" encoding="utf-8"?>'
            '<D:prop xmlns:D="DAV:"><D:lockdiscovery><D:activelock>'
            "<D:locktype><D:write/></D:locktype>"
            "<D:lockscope><D:exclusive/></D:lockscope>"
            "<D:depth>0</D:depth>"
            "<D:timeout>Second-600</D:timeout>"
            f"<D:locktoken><D:href>{token}</D:href></D:locktoken>"
            "</D:activelock></D:lockdiscovery></D:prop>"
        ).encode("utf-8")
        self.send_response(200)
        self.send_header("Lock-Token", f"<{token}>")
        self.send_header("Content-Type", "application/xml; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_UNLOCK(self):
        self._send_empty(204)

    def do_PROPPATCH(self):
        length = int(self.headers.get("Content-Length", "0"))
        if length > 0:
            self.rfile.read(length)
        href = xmlutils.escape(urllib.parse.quote(urllib.parse.unquote(self.path), safe="/"))
        body = (
            '<?xml version="1.0" encoding="utf-8"?>'
            '<D:multistatus xmlns:D="DAV:"><D:response>'
            f"<D:href>{href}</D:href>"
            "<D:propstat><D:prop/><D:status>HTTP/1.1 200 OK</D:status></D:propstat>"
            "</D:response></D:multistatus>"
        ).encode("utf-8")
        self.send_response(207, "Multi-Status")
        self.send_header("Content-Type", "application/xml; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _prop_entry(self, href, name, st, is_dir):
        mtime = email.utils.formatdate(st.st_mtime, usegmt=True)
        ctime = datetime.datetime.fromtimestamp(st.st_ctime, tz=datetime.timezone.utc).strftime(
            "%Y-%m-%dT%H:%M:%SZ"
        )
        etag = f'"{st.st_ino}-{int(st.st_mtime)}-{st.st_size}"'
        display = xmlutils.escape(name or "HostDrives")
        href_escaped = xmlutils.escape(urllib.parse.quote(href, safe="/"))
        if is_dir:
            extra = "<D:resourcetype><D:collection/></D:resourcetype>"
        else:
            ctype = mimetypes.guess_type(name)[0] or "application/octet-stream"
            extra = (
                "<D:resourcetype/>"
                f"<D:getcontentlength>{st.st_size}</D:getcontentlength>"
                f"<D:getcontenttype>{xmlutils.escape(ctype)}</D:getcontenttype>"
            )
        return (
            f"<D:response>"
            f"<D:href>{href_escaped}</D:href>"
            f"<D:propstat><D:prop>"
            f"<D:displayname>{display}</D:displayname>"
            f"{extra}"
            f"<D:getetag>{etag}</D:getetag>"
            f"<D:getlastmodified>{mtime}</D:getlastmodified>"
            f"<D:creationdate>{ctime}</D:creationdate>"
            f"</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>"
            f"</D:response>"
        )

    def do_PROPFIND(self):
        self._read_request_body(max_bytes=65536)
        if self._is_macos_litter():
            key = self._litter_key()
            with LITTER_LOCK:
                val = LITTER_STORE.get(key)
            if val is None:
                self._send_empty(404)
                return
            req_href = urllib.parse.unquote(self.path.split("?", 1)[0])
            if not req_href.startswith("/"):
                req_href = "/" + req_href
            name = os.path.basename(req_href.rstrip("/"))
            body = (
                '<?xml version="1.0" encoding="utf-8"?>'
                '<D:multistatus xmlns:D="DAV:">'
                + self._litter_prop_entry(req_href, name, len(val))
                + "</D:multistatus>"
            ).encode("utf-8")
            self.send_response(207, "Multi-Status")
            self.send_header("Content-Type", "application/xml; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return

        fs = self._fs_path()
        try:
            st = os.stat(fs)
        except OSError:
            self._send_empty(404)
            return

        is_dir = os.path.isdir(fs)
        depth = self.headers.get("Depth", "1")
        req_href = urllib.parse.unquote(self.path.split("?", 1)[0])
        if not req_href.startswith("/"):
            req_href = "/" + req_href
        if is_dir and not req_href.endswith("/"):
            req_href += "/"

        root_name = os.path.basename(req_href.rstrip("/")) or "HostDrives"
        entries = [self._prop_entry(req_href, root_name, st, is_dir)]

        if depth != "0" and is_dir:
            is_drive_root = os.path.dirname(fs) == DRIVES_ROOT
            try:
                with os.scandir(fs) as it:
                    items = []
                    for entry in it:
                        name = entry.name
                        # At /mnt root, expose only single-letter Windows drive mounts (c, d, e, ...)
                        if fs == DRIVES_ROOT and (len(name) != 1 or not name.isalpha()):
                            continue
                        if is_drive_root and name.lower() in WIN_SKIP_ROOT_ENTRIES:
                            continue
                        if name.startswith("._") or name in MACOS_LITTER_NAMES:
                            continue
                        items.append(entry)
                    items.sort(key=lambda e: e.name.lower())
                    for entry in items:
                        try:
                            est = entry.stat(follow_symlinks=False)
                            edir = entry.is_dir(follow_symlinks=False)
                            child_href = req_href + entry.name + ("/" if edir else "")
                            entries.append(self._prop_entry(child_href, entry.name, est, edir))
                        except OSError:
                            pass
            except OSError:
                pass

        body = (
            '<?xml version="1.0" encoding="utf-8"?>'
            '<D:multistatus xmlns:D="DAV:">'
            + "".join(entries)
            + "</D:multistatus>"
        ).encode("utf-8")
        self.send_response(207, "Multi-Status")
        self.send_header("Content-Type", "application/xml; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_HEAD(self):
        if self._is_macos_litter():
            with LITTER_LOCK:
                val = LITTER_STORE.get(self._litter_key())
            if val is None:
                self._send_empty(404)
            else:
                self._send_empty(200, extra_headers={"Content-Length": str(len(val))})
            return
        fs = self._fs_path()
        try:
            st = os.stat(fs)
            if os.path.isdir(fs):
                self._send_empty(200)
            else:
                self._send_empty(200, extra_headers={"Content-Length": str(st.st_size)})
        except OSError:
            self._send_empty(404)

    def do_GET(self):
        if self._is_macos_litter():
            with LITTER_LOCK:
                val = LITTER_STORE.get(self._litter_key())
            if val is None:
                self._send_empty(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Length", str(len(val)))
            self.end_headers()
            self.wfile.write(val)
            return
        fs = self._fs_path()
        if not os.path.isfile(fs):
            self._send_empty(404)
            return
        try:
            st = os.stat(fs)
            size = st.st_size
            rng = self.headers.get("Range")
            if rng and rng.startswith("bytes="):
                spec = rng[6:].split(",")[0].strip()
                s_str, e_str = spec.split("-", 1)
                start = int(s_str) if s_str else 0
                end = int(e_str) if e_str else size - 1
                end = min(end, size - 1)
                length = max(0, end - start + 1)
                self.send_response(206, "Partial Content")
                self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
                self.send_header("Content-Length", str(length))
                self.send_header("Accept-Ranges", "bytes")
                self.end_headers()
                with open(fs, "rb") as f:
                    f.seek(start)
                    rem = length
                    while rem > 0:
                        chunk = f.read(min(65536, rem))
                        if not chunk:
                            break
                        self.wfile.write(chunk)
                        rem -= len(chunk)
            else:
                self.send_response(200)
                self.send_header("Content-Length", str(size))
                self.send_header("Accept-Ranges", "bytes")
                self.end_headers()
                with open(fs, "rb") as f:
                    shutil.copyfileobj(f, self.wfile)
        except OSError:
            self._send_empty(403)

    def do_PUT(self):
        if self._is_macos_litter():
            data = self._read_request_body(max_bytes=LITTER_MAX_BYTES)
            key = self._litter_key()
            with LITTER_LOCK:
                existed = key in LITTER_STORE
                if len(LITTER_STORE) < LITTER_MAX_ENTRIES or existed:
                    LITTER_STORE[key] = data
            self._send_empty(204 if existed else 201)
            return
        fs = self._fs_path()
        te = self.headers.get("Transfer-Encoding", "").lower()
        try:
            os.makedirs(os.path.dirname(fs), exist_ok=True)
            if "chunked" in te:
                data = self._read_request_body()
                with open(fs, "wb") as f:
                    f.write(data)
            else:
                length = int(self.headers.get("Content-Length", "0"))
                with open(fs, "wb") as f:
                    rem = length
                    while rem > 0:
                        chunk = self.rfile.read(min(65536, rem))
                        if not chunk:
                            break
                        f.write(chunk)
                        rem -= len(chunk)
            self._send_empty(201)
        except OSError:
            self._send_empty(403)

    def do_MKCOL(self):
        fs = self._fs_path()
        try:
            os.makedirs(fs, exist_ok=True)
            self._send_empty(201)
        except OSError:
            self._send_empty(403)

    def do_MOVE(self):
        dst_hdr = self.headers.get("Destination", "")
        dst_path = urllib.parse.urlparse(dst_hdr).path
        if self._is_macos_litter():
            src_key = self._litter_key()
            dst_key = self._litter_key(dst_path)
            with LITTER_LOCK:
                val = LITTER_STORE.pop(src_key, None)
                if val is not None and self._is_macos_litter(dst_path):
                    LITTER_STORE[dst_key] = val
            self._send_empty(201)
            return
        src_fs = self._fs_path()
        dst_fs = self._fs_path(dst_path)
        try:
            shutil.move(src_fs, dst_fs)
            self._send_empty(201)
        except OSError:
            self._send_empty(403)

    def do_COPY(self):
        dst_hdr = self.headers.get("Destination", "")
        dst_path = urllib.parse.urlparse(dst_hdr).path
        if self._is_macos_litter():
            src_key = self._litter_key()
            dst_key = self._litter_key(dst_path)
            with LITTER_LOCK:
                val = LITTER_STORE.get(src_key)
                if val is not None and self._is_macos_litter(dst_path):
                    LITTER_STORE[dst_key] = val
            self._send_empty(201)
            return
        src_fs = self._fs_path()
        dst_fs = self._fs_path(dst_path)
        try:
            if os.path.isdir(src_fs):
                shutil.copytree(src_fs, dst_fs, dirs_exist_ok=True)
            else:
                shutil.copy2(src_fs, dst_fs)
            self._send_empty(201)
        except OSError:
            self._send_empty(403)

    def do_DELETE(self):
        if self._is_macos_litter():
            with LITTER_LOCK:
                LITTER_STORE.pop(self._litter_key(), None)
            self._send_empty(204)
            return
        fs = self._fs_path()
        try:
            if os.path.isdir(fs):
                shutil.rmtree(fs, ignore_errors=True)
            elif os.path.isfile(fs):
                os.remove(fs)
            self._send_empty(204)
        except OSError:
            self._send_empty(403)


class ThreadedTCPServer(socketserver.ThreadingMixIn, socketserver.TCPServer):
    allow_reuse_address = True
    daemon_threads = True


if __name__ == "__main__":
    s1 = ThreadedTCPServer(("0.0.0.0", 47905), DropHandler)
    s2 = ThreadedTCPServer(("0.0.0.0", 47906), WebDavHandler)
    t1 = threading.Thread(target=s1.serve_forever, daemon=True)
    t2 = threading.Thread(target=s2.serve_forever, daemon=True)
    t1.start()
    t2.start()
    print("orchard-host-bridge v3 ready: drops=:47905, fast-webdav-litter=:47906", flush=True)
    t1.join()
