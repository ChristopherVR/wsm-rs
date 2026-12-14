//! Async W3C WebDriver client for driving real Apple Safari (`Safari.app`) via `safaridriver`
//! inside the Orchard macOS guest, plus embedded JS instrumentation for Playwright-MCP parity
//! (accessibility snapshots with `ref=eN` handles, console capture, network tracking, storage,
//! and visual highlight/media emulation).

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use reqwest::Client;
use serde_json::{Value, json};

use crate::agent_client::AgentClient;

/// Embedded JS shim injected into Safari pages for Playwright-MCP-compatible snapshots,
/// console capture, network tracking, storage helpers, and element resolution.
pub const ORCHARD_MCP_SHIM_JS: &str = r#"
(function() {
  if (window.__orchardMcp) return true;
  const state = {
    refs: new Map(),
    nextRef: 1,
    console: [],
    network: [],
    highlightEl: null,
    mediaStyleEl: null,
  };

  const MAX_LOG = 500;
  function pushConsole(level, args) {
    try {
      const text = Array.from(args).map(a => {
        if (typeof a === 'string') return a;
        try { return JSON.stringify(a); } catch (_) { return String(a); }
      }).join(' ');
      state.console.push({ level, text, ts: Date.now() });
      if (state.console.length > MAX_LOG) state.console.shift();
    } catch (_) {}
  }

  for (const [fn, lvl] of [['log','info'], ['info','info'], ['debug','debug'], ['warn','warning'], ['error','error']]) {
    const orig = console[fn];
    if (typeof orig === 'function') {
      console[fn] = function(...args) {
        pushConsole(lvl, args);
        return orig.apply(this, args);
      };
    }
  }
  window.addEventListener('error', (e) => {
    pushConsole('error', [e.message || 'Uncaught error', e.filename ? `${e.filename}:${e.lineno}` : '']);
  });
  window.addEventListener('unhandledrejection', (e) => {
    pushConsole('error', ['Unhandled rejection:', e.reason]);
  });

  // Wrap fetch
  if (typeof window.fetch === 'function') {
    const origFetch = window.fetch.bind(window);
    window.fetch = async function(input, init) {
      const url = typeof input === 'string' ? input : (input && input.url) || String(input);
      const method = (init && init.method) || (input && input.method) || 'GET';
      const entry = { method: method.toUpperCase(), url, type: 'fetch', status: 0, ok: false, ts: Date.now() };
      state.network.push(entry);
      if (state.network.length > MAX_LOG) state.network.shift();
      try {
        const res = await origFetch(input, init);
        entry.status = res.status;
        entry.ok = res.ok;
        return res;
      } catch (err) {
        entry.error = String(err);
        throw err;
      }
    };
  }

  // Wrap XMLHttpRequest
  if (typeof window.XMLHttpRequest === 'function') {
    const origOpen = XMLHttpRequest.prototype.open;
    const origSend = XMLHttpRequest.prototype.send;
    XMLHttpRequest.prototype.open = function(method, url) {
      this.__omcp = { method: String(method || 'GET').toUpperCase(), url: String(url || ''), type: 'xhr', status: 0, ok: false, ts: Date.now() };
      return origOpen.apply(this, arguments);
    };
    XMLHttpRequest.prototype.send = function() {
      if (this.__omcp) {
        const entry = this.__omcp;
        state.network.push(entry);
        if (state.network.length > MAX_LOG) state.network.shift();
        this.addEventListener('loadend', () => {
          entry.status = this.status;
          entry.ok = this.status >= 200 && this.status < 400;
        });
      }
      return origSend.apply(this, arguments);
    };
  }

  function implicitRole(el) {
    const explicit = el.getAttribute('role');
    if (explicit) return explicit;
    const tag = el.tagName.toLowerCase();
    if (tag === 'a' && el.hasAttribute('href')) return 'link';
    if (tag === 'button') return 'button';
    if (tag === 'input') {
      const t = (el.getAttribute('type') || 'text').toLowerCase();
      if (t === 'checkbox') return 'checkbox';
      if (t === 'radio') return 'radio';
      if (t === 'submit' || t === 'button' || t === 'reset') return 'button';
      if (t === 'search') return 'searchbox';
      if (t === 'range') return 'slider';
      return 'textbox';
    }
    if (tag === 'textarea') return 'textbox';
    if (tag === 'select') return 'combobox';
    if (tag === 'option') return 'option';
    if (tag === 'img') return 'img';
    if (/^h[1-6]$/.test(tag)) return 'heading';
    if (tag === 'nav') return 'navigation';
    if (tag === 'main') return 'main';
    if (tag === 'header') return 'banner';
    if (tag === 'footer') return 'contentinfo';
    if (tag === 'form') return 'form';
    if (tag === 'ul' || tag === 'ol') return 'list';
    if (tag === 'li') return 'listitem';
    if (tag === 'table') return 'table';
    if (tag === 'tr') return 'row';
    if (tag === 'th') return 'columnheader';
    if (tag === 'td') return 'cell';
    if (tag === 'dialog') return 'dialog';
    if (tag === 'article') return 'article';
    if (tag === 'section') return 'region';
    return 'generic';
  }

  function accessibleName(el) {
    const aria = el.getAttribute('aria-label');
    if (aria) return aria.trim();
    const labelledBy = el.getAttribute('aria-labelledby');
    if (labelledBy) {
      const t = labelledBy.split(/\s+/).map(id => {
        const n = document.getElementById(id);
        return n ? (n.innerText || n.textContent || '').trim() : '';
      }).filter(Boolean).join(' ');
      if (t) return t;
    }
    if (el.tagName === 'IMG') return (el.getAttribute('alt') || '').trim();
    if (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT') {
      if (el.id) {
        const lbl = document.querySelector(`label[for="${CSS.escape(el.id)}"]`);
        if (lbl) return (lbl.innerText || lbl.textContent || '').trim();
      }
      return (el.getAttribute('placeholder') || el.getAttribute('name') || el.getAttribute('title') || '').trim();
    }
    const text = (el.innerText || el.textContent || '').replace(/\s+/g, ' ').trim();
    return text.slice(0, 140);
  }

  function isVisible(el) {
    if (!el || el.nodeType !== 1) return false;
    if (el.hidden || el.getAttribute('aria-hidden') === 'true') return false;
    const style = window.getComputedStyle(el);
    if (!style || style.display === 'none' || style.visibility === 'hidden' || style.opacity === '0') return false;
    const rect = el.getBoundingClientRect();
    return rect.width > 0 || rect.height > 0;
  }

  function isInteractive(el, role) {
    if (['button','link','textbox','searchbox','checkbox','radio','combobox','option','slider','tab','menuitem','switch'].includes(role)) return true;
    if (el.hasAttribute('onclick') || el.getAttribute('tabindex') === '0' || el.isContentEditable) return true;
    return false;
  }

  function resolveTarget(target) {
    if (!target) return null;
    const clean = String(target).trim().replace(/^\[?ref=/, '').replace(/\]$/, '');
    if (state.refs.has(clean)) {
      const el = state.refs.get(clean);
      if (el && el.isConnected) return el;
    }
    const byAttr = document.querySelector(`[data-orchard-ref="${CSS.escape(clean)}"]`);
    if (byAttr) return byAttr;
    try {
      return document.querySelector(target);
    } catch (_) {
      return null;
    }
  }

  function snapshot(opts) {
    opts = opts || {};
    state.refs.clear();
    state.nextRef = 1;
    const maxDepth = typeof opts.depth === 'number' ? opts.depth : 14;
    const includeBoxes = !!opts.boxes;
    const root = opts.target ? resolveTarget(opts.target) : document.body;
    if (!root) return '- document (empty)';
    const lines = [];
    const MAX_LINES = 600;

    function walk(el, depth) {
      if (lines.length >= MAX_LINES || depth > maxDepth) return;
      if (!isVisible(el)) return;
      const role = implicitRole(el);
      const interactive = isInteractive(el, role);
      const semantic = role !== 'generic' || interactive;
      let nextDepth = depth;

      if (semantic) {
        const ref = 'e' + (state.nextRef++);
        state.refs.set(ref, el);
        el.setAttribute('data-orchard-ref', ref);
        const name = accessibleName(el);
        // Same layout as @playwright/mcp ARIA snapshots: one [attr] per bracket, the ref last,
        // a textbox value after a colon, and a link's URL as a `/url:` child line.
        const attrs = [];
        if (el.tagName === 'H1' || el.tagName === 'H2' || el.tagName === 'H3' || el.tagName === 'H4' || el.tagName === 'H5' || el.tagName === 'H6') {
          attrs.push(`level=${el.tagName.slice(1)}`);
        }
        if (el.disabled || el.getAttribute('aria-disabled') === 'true') attrs.push('disabled');
        if (el.checked) attrs.push('checked');
        if (el.selected) attrs.push('selected');
        if (el.getAttribute('aria-expanded') === 'true') attrs.push('expanded');
        if (document.activeElement === el) attrs.push('active');
        if (includeBoxes) {
          const r = el.getBoundingClientRect();
          attrs.push(`box=${Math.round(r.x)},${Math.round(r.y)},${Math.round(r.width)},${Math.round(r.height)}`);
        }
        attrs.push(`ref=${ref}`);
        const indent = '  '.repeat(depth);
        const label = name ? ` ${JSON.stringify(name)}` : '';
        let value = '';
        if ((el.tagName === 'INPUT' || el.tagName === 'TEXTAREA') && el.type !== 'password' && el.value) {
          value = `: ${JSON.stringify(String(el.value).slice(0, 80))}`;
        }
        const href = el.tagName === 'A' ? el.getAttribute('href') : null;
        const brackets = attrs.map(a => `[${a}]`).join(' ');
        lines.push(`${indent}- ${role}${label} ${brackets}${href ? ':' : value}`);
        if (href) {
          let url = href;
          try { url = new URL(href, document.baseURI).href; } catch (_) {}
          lines.push(`${indent}  - /url: ${url.slice(0, 200)}`);
        }
        nextDepth = depth + 1;
      }

      for (const child of el.children) {
        walk(child, nextDepth);
        if (lines.length >= MAX_LINES) break;
      }
    }

    walk(root, 0);
    if (lines.length === 0) {
      const txt = (document.body && document.body.innerText || '').trim().slice(0, 800);
      return txt ? `- document: ${JSON.stringify(txt)}` : '- document (empty)';
    }
    return lines.join('\n');
  }

  function getNetwork(includeStatic) {
    const out = state.network.slice();
    try {
      const perf = performance.getEntriesByType('resource') || [];
      const seen = new Set(out.map(e => e.url));
      for (const p of perf) {
        if (!includeStatic && ['img','css','font'].includes(p.initiatorType)) continue;
        if (!seen.has(p.name)) {
          out.push({
            method: 'GET',
            url: p.name,
            type: p.initiatorType || 'resource',
            status: p.responseStatus || 200,
            durationMs: Math.round(p.duration || 0),
          });
        }
      }
    } catch (_) {}
    return out;
  }

  window.__orchardMcp = {
    state,
    resolveTarget,
    snapshot,
    getNetwork,
    highlight(target) {
      this.hideHighlight();
      const el = resolveTarget(target);
      if (!el) return false;
      const r = el.getBoundingClientRect();
      const box = document.createElement('div');
      box.style.cssText = `position:fixed;left:${r.left}px;top:${r.top}px;width:${r.width}px;height:${r.height}px;border:2px solid #007aff;background:rgba(0,122,255,0.16);pointer-events:none;z-index:2147483647;border-radius:4px;`;
      document.documentElement.appendChild(box);
      state.highlightEl = box;
      return true;
    },
    hideHighlight() {
      if (state.highlightEl) {
        state.highlightEl.remove();
        state.highlightEl = null;
      }
    },
    generateLocator(target) {
      const el = resolveTarget(target);
      if (!el) return null;
      if (el.id) return `#${CSS.escape(el.id)}`;
      const testId = el.getAttribute('data-testid');
      if (testId) return `[data-testid="${testId}"]`;
      const role = implicitRole(el);
      const name = accessibleName(el);
      if (role !== 'generic' && name) return `role=${role}[name=${JSON.stringify(name)}]`;
      return el.tagName.toLowerCase();
    }
  };
  return true;
})();
"#;

/// Map Playwright / DOM key names to W3C WebDriver Unicode key codes.
pub fn key_to_webdriver_code(key: &str) -> String {
    match key {
        "Enter" | "Return" => "\u{E007}".to_string(),
        "Tab" => "\u{E004}".to_string(),
        "Escape" | "Esc" => "\u{E00C}".to_string(),
        "Backspace" => "\u{E003}".to_string(),
        "Delete" => "\u{E017}".to_string(),
        "ArrowLeft" => "\u{E012}".to_string(),
        "ArrowUp" => "\u{E013}".to_string(),
        "ArrowRight" => "\u{E014}".to_string(),
        "ArrowDown" => "\u{E015}".to_string(),
        "Home" => "\u{E011}".to_string(),
        "End" => "\u{E010}".to_string(),
        "PageUp" => "\u{E00E}".to_string(),
        "PageDown" => "\u{E00F}".to_string(),
        "Space" | " " => "\u{E00D}".to_string(),
        "Shift" => "\u{E008}".to_string(),
        "Control" => "\u{E009}".to_string(),
        "Alt" => "\u{E00A}".to_string(),
        "Meta" | "Command" | "Super" => "\u{E03D}".to_string(),
        "F1" => "\u{E031}".to_string(),
        "F2" => "\u{E032}".to_string(),
        "F3" => "\u{E033}".to_string(),
        "F4" => "\u{E034}".to_string(),
        "F5" => "\u{E035}".to_string(),
        "F6" => "\u{E036}".to_string(),
        "F7" => "\u{E037}".to_string(),
        "F8" => "\u{E038}".to_string(),
        "F9" => "\u{E039}".to_string(),
        "F10" => "\u{E03A}".to_string(),
        "F11" => "\u{E03B}".to_string(),
        "F12" => "\u{E03C}".to_string(),
        other => other.to_string(),
    }
}

/// File name of the guest relay script (versioned so an updated relay replaces a running one).
const WD_RELAY_NAME: &str = "orchard-wd-relay-2.py";

/// Relay from the guest's port 4444 to `safaridriver` on macOS loopback port 4445.
///
/// WebDriver is plain HTTP, so without checks any web page open on the host could drive
/// Safari through `http://127.0.0.1:4444` (`fetch` sends simple cross-origin POSTs without a
/// preflight), and DNS rebinding could make it look same-origin. The relay therefore inspects
/// every request on a connection and refuses:
///
/// - requests with an `Origin` header (browsers send one on every cross-origin and every POST
///   request; Selenium, WebdriverIO and other WebDriver clients send none),
/// - requests whose `Sec-Fetch-Site` says a page started them cross-site,
/// - requests whose `Host` is not a loopback name (DNS rebinding),
/// - connections from anything but QEMU's user-mode gateway `10.0.2.2` (the host, through the
///   `127.0.0.1` port forward) or macOS loopback. It cannot bind loopback only: forwarded
///   connections arrive on the guest address `10.0.2.15`. In bridged networking this keeps
///   other machines on the LAN out.
///
/// A request body with `Transfer-Encoding: chunked` is relayed as is and ends inspection for
/// that connection; browsers cannot send chunked HTTP/1.1 bodies, so only non-browser clients
/// (which can reach `safaridriver` anyway) take that path.
pub const WD_RELAY_PY: &str = r#"import socket, threading

UPSTREAM = ('127.0.0.1', 4445)
ALLOWED_PEERS = {'10.0.2.2', '127.0.0.1', '::1', '::ffff:10.0.2.2', '::ffff:127.0.0.1'}
LOOPBACK_HOSTS = {'127.0.0.1', 'localhost', '::1'}
MAX_HEAD = 65536


def check_head(head):
    """Return (error, content_length, chunked) for a request head (bytes, no final CRLFCRLF)."""
    lines = head.split(b'\r\n')
    parts = lines[0].split(b' ')
    if len(parts) != 3 or not parts[2].startswith(b'HTTP/1.'):
        return ('malformed request line', 0, False)
    length = 0
    chunked = False
    seen_length = False
    for raw in lines[1:]:
        name, sep, value = raw.partition(b':')
        if not sep:
            return ('malformed header', 0, False)
        name = name.strip().lower()
        value = value.strip()
        if name == b'origin':
            return ('requests from web pages are not allowed (Origin header present)', 0, False)
        if name == b'sec-fetch-site' and value.lower() in (b'cross-site', b'same-site'):
            return ('requests from web pages are not allowed (Sec-Fetch-Site)', 0, False)
        if name == b'host':
            host = value.decode('latin-1').lower()
            if host.startswith('['):
                host = host[1:].split(']', 1)[0]
            elif host.count(':') == 1:
                host = host.split(':', 1)[0]
            if host not in LOOPBACK_HOSTS:
                return ('Host must be a loopback address', 0, False)
        if name == b'content-length':
            if seen_length or not value.isdigit():
                return ('bad Content-Length', 0, False)
            seen_length = True
            length = int(value)
        if name == b'transfer-encoding':
            if value.lower() != b'chunked':
                return ('unsupported Transfer-Encoding', 0, False)
            chunked = True
    if chunked and seen_length:
        return ('both Content-Length and Transfer-Encoding', 0, False)
    return (None, length, chunked)


def refuse(c, msg):
    body = ('{"value":{"error":"unknown error","message":"orchard: %s","stacktrace":""}}' % msg).encode()
    try:
        c.sendall(b'HTTP/1.1 403 Forbidden\r\nContent-Type: application/json; charset=utf-8\r\n'
                  b'Connection: close\r\nContent-Length: ' + str(len(body)).encode() + b'\r\n\r\n' + body)
    except Exception:
        pass


def pipe(a, b):
    try:
        while True:
            d = a.recv(65536)
            if not d:
                break
            b.sendall(d)
    except Exception:
        pass
    finally:
        for s in (a, b):
            try:
                s.close()
            except Exception:
                pass


def requests(c, u):
    buf = b''
    while True:
        while b'\r\n\r\n' not in buf:
            if len(buf) > MAX_HEAD:
                refuse(c, 'request head too large')
                return
            d = c.recv(65536)
            if not d:
                return
            buf += d
        head, _, buf = buf.partition(b'\r\n\r\n')
        err, length, chunked = check_head(head)
        if err:
            refuse(c, err)
            return
        u.sendall(head + b'\r\n\r\n')
        if chunked:
            if buf:
                u.sendall(buf)
            pipe(c, u)
            return
        while length > 0:
            if not buf:
                buf = c.recv(min(65536, length))
                if not buf:
                    return
            n = min(len(buf), length)
            u.sendall(buf[:n])
            buf = buf[n:]
            length -= n


def handle(c, peer):
    try:
        if peer not in ALLOWED_PEERS:
            return
        u = socket.create_connection(UPSTREAM, timeout=10)
        u.settimeout(None)
        threading.Thread(target=pipe, args=(u, c), daemon=True).start()
        try:
            requests(c, u)
        finally:
            try:
                u.close()
            except Exception:
                pass
    except Exception:
        pass
    finally:
        try:
            c.close()
        except Exception:
            pass


def main():
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(('0.0.0.0', 4444))
    s.listen(64)
    while True:
        c, addr = s.accept()
        threading.Thread(target=handle, args=(c, addr[0]), daemon=True).start()


if __name__ == '__main__':
    main()"#;

pub struct SafariWebDriverClient {
    http: Client,
    base_url: String,
    session_id: Option<String>,
}

impl SafariWebDriverClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("reqwest client");
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            session_id: None,
        }
    }

    pub async fn status_ready(&self) -> bool {
        let url = format!("{}/status", self.base_url);
        let Ok(resp) = self.http.get(&url).timeout(Duration::from_secs(2)).send().await else {
            return false;
        };
        if !resp.status().is_success() {
            return false;
        }
        let Ok(v) = resp.json::<Value>().await else {
            return false;
        };
        v.pointer("/value/ready").and_then(Value::as_bool).unwrap_or(false)
    }

    /// Whether the guest relay in front of `safaridriver` is the guarded one: it refuses a
    /// request carrying a web page's `Origin`, where the old plain TCP relay let it through.
    async fn relay_is_guarded(&self) -> bool {
        let url = format!("{}/status", self.base_url);
        matches!(
            self.http
                .get(&url)
                .header("Origin", "http://orchard-origin-probe.invalid")
                .timeout(Duration::from_secs(2))
                .send()
                .await,
            Ok(r) if r.status() == reqwest::StatusCode::FORBIDDEN
        )
    }

    /// Ensure `safaridriver` (port 4445) and the guarded relay on port 4444 (see
    /// [`WD_RELAY_PY`]) run inside the macOS guest so QEMU `hostfwd=tcp:127.0.0.1:4444-:4444`
    /// reaches `safaridriver`.
    pub async fn ensure_guest_safaridriver(&self, agent: &AgentClient) -> Result<()> {
        if self.status_ready().await && self.relay_is_guarded().await {
            return Ok(());
        }

        // safaridriver binds macOS loopback only, while QEMU user-mode hostfwd connects to
        // 10.0.2.15, so a relay listens on port 4444. The relay replaces the unguarded
        // `/tmp/orchard_wd_relay.py` of older versions, and lives in a folder only this macOS
        // user can write (a file in /tmp could be planted by another account).
        let bootstrap_script = format!(
            r#"
if ! pgrep -f 'safaridriver -p 4445' >/dev/null 2>&1; then
  nohup /System/Cryptexes/App/usr/bin/safaridriver -p 4445 >/tmp/safaridriver.log 2>&1 </dev/null &
fi
pkill -f 'orchard_wd_relay.py' >/dev/null 2>&1
d="$HOME/Library/Application Support/Orchard"
mkdir -p "$d" && chmod 700 "$d"
if ! pgrep -f '{WD_RELAY_NAME}' >/dev/null 2>&1; then
  umask 077
  cat <<'PYEOF' > "$d/{WD_RELAY_NAME}"
{WD_RELAY_PY}
PYEOF
  sleep 0.3
  nohup /usr/bin/python3 "$d/{WD_RELAY_NAME}" >"$d/wd-relay.log" 2>&1 </dev/null &
fi
"#
        );
        let _ = agent.exec_command("sh", &["-c".into(), bootstrap_script]);

        for _ in 0..25 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            if self.status_ready().await {
                return Ok(());
            }
        }
        bail!(
            "safaridriver did not become ready at {}. Verify Remote Automation is enabled (`sudo safaridriver --enable`) inside macOS.",
            self.base_url
        )
    }

    pub async fn ensure_session(&mut self) -> Result<String> {
        if let Some(ref sid) = self.session_id {
            // Quick liveness check via current URL
            let url = format!("{}/session/{sid}/url", self.base_url);
            if let Ok(r) = self.http.get(&url).timeout(Duration::from_secs(3)).send().await
                && r.status().is_success()
            {
                return Ok(sid.clone());
            }
            self.session_id = None;
        }

        let url = format!("{}/session", self.base_url);
        let body = json!({
            "capabilities": {
                "alwaysMatch": {
                    "browserName": "safari"
                }
            }
        });
        let resp = self
            .http
            .post(&url)
            .json(&body)
            .send()
            .await
            .context(tr!("failed to create Safari WebDriver session"))?;
        let status = resp.status();
        let val: Value = resp.json().await.context(tr!("invalid JSON from safaridriver"))?;
        if !status.is_success() {
            let msg = val
                .pointer("/value/message")
                .and_then(Value::as_str)
                .unwrap_or(tr!("failed to create Safari WebDriver session"));
            bail!("{}", tr!("safaridriver session error ({}): {}", status, msg));
        }
        let sid = val
            .pointer("/value/sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("{}", tr!("safaridriver response missing sessionId")))?
            .to_string();
        self.session_id = Some(sid.clone());
        Ok(sid)
    }

    async fn wd_get(&mut self, path: &str) -> Result<Value> {
        let sid = self.ensure_session().await?;
        let url = format!("{}/session/{sid}{path}", self.base_url);
        let resp = self.http.get(&url).send().await?;
        self.unwrap_wd(resp).await
    }

    async fn wd_post(&mut self, path: &str, body: Value) -> Result<Value> {
        let sid = self.ensure_session().await?;
        let url = format!("{}/session/{sid}{path}", self.base_url);
        let resp = self.http.post(&url).json(&body).send().await?;
        self.unwrap_wd(resp).await
    }

    async fn wd_delete(&mut self, path: &str) -> Result<Value> {
        let sid = self.ensure_session().await?;
        let url = format!("{}/session/{sid}{path}", self.base_url);
        let resp = self.http.delete(&url).send().await?;
        self.unwrap_wd(resp).await
    }

    async fn unwrap_wd(&mut self, resp: reqwest::Response) -> Result<Value> {
        let status = resp.status();
        let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
        if !status.is_success() {
            let err_code = val
                .pointer("/value/error")
                .and_then(Value::as_str)
                .unwrap_or("webdriver_error");
            let msg = val
                .pointer("/value/message")
                .and_then(Value::as_str)
                .unwrap_or("WebDriver request failed");
            if err_code == "invalid session id" {
                self.session_id = None;
            }
            bail!("{err_code}: {msg}");
        }
        Ok(val.get("value").cloned().unwrap_or(Value::Null))
    }

    pub async fn close_session(&mut self) -> Result<()> {
        if let Some(sid) = self.session_id.take() {
            let url = format!("{}/session/{sid}", self.base_url);
            let _ = self.http.delete(&url).send().await;
        }
        Ok(())
    }

    pub async fn ensure_shim(&mut self) -> Result<()> {
        let _ = self.execute_script(ORCHARD_MCP_SHIM_JS, vec![]).await;
        Ok(())
    }

    pub async fn navigate(&mut self, url: &str) -> Result<()> {
        self.wd_post("/url", json!({ "url": url })).await?;
        let _ = self.ensure_shim().await;
        Ok(())
    }

    pub async fn back(&mut self) -> Result<()> {
        self.wd_post("/back", json!({})).await?;
        let _ = self.ensure_shim().await;
        Ok(())
    }

    pub async fn current_url(&mut self) -> Result<String> {
        Ok(self.wd_get("/url").await?.as_str().unwrap_or("").to_string())
    }

    pub async fn title(&mut self) -> Result<String> {
        Ok(self.wd_get("/title").await?.as_str().unwrap_or("").to_string())
    }

    pub async fn execute_script(&mut self, script: &str, args: Vec<Value>) -> Result<Value> {
        self.wd_post("/execute/sync", json!({ "script": script, "args": args }))
            .await
    }

    pub async fn snapshot(&mut self, target: Option<&str>, depth: Option<u64>, boxes: bool) -> Result<String> {
        self.ensure_shim().await?;
        let opts = json!({
            "target": target,
            "depth": depth,
            "boxes": boxes,
        });
        let val = self
            .execute_script("return window.__orchardMcp.snapshot(arguments[0]);", vec![opts])
            .await?;
        Ok(val.as_str().unwrap_or("- document (empty)").to_string())
    }

    pub async fn screenshot_base64(&mut self) -> Result<String> {
        let v = self.wd_get("/screenshot").await?;
        v.as_str()
            .map(ToString::to_string)
            .ok_or_else(|| anyhow!("{}", tr!("screenshot response missing base64 data")))
    }

    pub async fn element_screenshot_base64(&mut self, target: &str) -> Result<String> {
        self.ensure_shim().await?;
        let elem = self.find_element_by_target(target).await?;
        let v = self.wd_get(&format!("/element/{elem}/screenshot")).await?;
        v.as_str()
            .map(ToString::to_string)
            .ok_or_else(|| anyhow!("{}", tr!("element screenshot response missing base64 data")))
    }

    pub async fn print_pdf_base64(&mut self) -> Result<String> {
        let v = self.wd_post("/print", json!({})).await?;
        v.as_str()
            .map(ToString::to_string)
            .ok_or_else(|| anyhow!("{}", tr!("print PDF response missing base64 data")))
    }

    pub async fn find_element_by_target(&mut self, target: &str) -> Result<String> {
        self.ensure_shim().await?;
        let val = self
            .execute_script(
                "return window.__orchardMcp.resolveTarget(arguments[0]);",
                vec![json!(target)],
            )
            .await?;
        if let Some(obj) = val.as_object()
            && let Some(id) = obj
                .get("element-6066-11e4-a52e-4f735466cecf")
                .or_else(|| obj.get("ELEMENT"))
                .and_then(Value::as_str)
            {
                return Ok(id.to_string());
            }
        bail!("{}", tr!("Element not found for target '{}'", target))
    }

    pub async fn element_send_keys(&mut self, elem_id: &str, text: &str) -> Result<()> {
        self.wd_post(&format!("/element/{elem_id}/value"), json!({ "text": text }))
            .await?;
        Ok(())
    }

    pub async fn set_window_rect(&mut self, width: i64, height: i64) -> Result<()> {
        self.wd_post("/window/rect", json!({ "width": width, "height": height }))
            .await?;
        Ok(())
    }

    pub async fn window_handles(&mut self) -> Result<Vec<String>> {
        let v = self.wd_get("/window/handles").await?;
        Ok(v.as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str().map(ToString::to_string)).collect())
            .unwrap_or_default())
    }

    pub async fn current_window_handle(&mut self) -> Result<String> {
        Ok(self.wd_get("/window").await?.as_str().unwrap_or("").to_string())
    }

    pub async fn new_tab(&mut self) -> Result<String> {
        let v = self.wd_post("/window/new", json!({ "type": "tab" })).await?;
        Ok(v.get("handle").and_then(Value::as_str).unwrap_or("").to_string())
    }

    pub async fn switch_to_window(&mut self, handle: &str) -> Result<()> {
        self.wd_post("/window", json!({ "handle": handle })).await?;
        let _ = self.ensure_shim().await;
        Ok(())
    }

    pub async fn close_window(&mut self) -> Result<()> {
        self.wd_delete("/window").await?;
        Ok(())
    }

    pub async fn perform_actions(&mut self, actions: Value) -> Result<()> {
        self.wd_post("/actions", json!({ "actions": actions })).await?;
        let _ = self.wd_delete("/actions").await;
        Ok(())
    }

    pub async fn press_key(&mut self, key: &str) -> Result<()> {
        let parts: Vec<&str> = key.split('+').collect();
        let mut seq = Vec::new();
        for p in &parts {
            let code = key_to_webdriver_code(p.trim());
            seq.push(json!({ "type": "keyDown", "value": code }));
        }
        for p in parts.iter().rev() {
            let code = key_to_webdriver_code(p.trim());
            seq.push(json!({ "type": "keyUp", "value": code }));
        }
        self.perform_actions(json!([{
            "type": "key",
            "id": "keyboard",
            "actions": seq
        }]))
        .await
    }

    pub async fn mouse_click_xy(&mut self, x: i64, y: i64, button: u64, clicks: u32) -> Result<()> {
        let mut acts = vec![json!({
            "type": "pointerMove",
            "duration": 0,
            "x": x,
            "y": y,
            "origin": "viewport"
        })];
        for _ in 0..clicks.max(1) {
            acts.push(json!({ "type": "pointerDown", "button": button }));
            acts.push(json!({ "type": "pointerUp", "button": button }));
        }
        self.perform_actions(json!([{
            "type": "pointer",
            "id": "mouse",
            "parameters": { "pointerType": "mouse" },
            "actions": acts
        }]))
        .await
    }

    pub async fn mouse_move_xy(&mut self, x: i64, y: i64) -> Result<()> {
        self.perform_actions(json!([{
            "type": "pointer",
            "id": "mouse",
            "parameters": { "pointerType": "mouse" },
            "actions": [{ "type": "pointerMove", "duration": 0, "x": x, "y": y, "origin": "viewport" }]
        }]))
        .await
    }

    pub async fn mouse_down(&mut self, button: u64) -> Result<()> {
        self.perform_actions(json!([{
            "type": "pointer",
            "id": "mouse",
            "parameters": { "pointerType": "mouse" },
            "actions": [{ "type": "pointerDown", "button": button }]
        }]))
        .await
    }

    pub async fn mouse_up(&mut self, button: u64) -> Result<()> {
        self.perform_actions(json!([{
            "type": "pointer",
            "id": "mouse",
            "parameters": { "pointerType": "mouse" },
            "actions": [{ "type": "pointerUp", "button": button }]
        }]))
        .await
    }

    pub async fn mouse_drag_xy(&mut self, sx: i64, sy: i64, ex: i64, ey: i64) -> Result<()> {
        self.perform_actions(json!([{
            "type": "pointer",
            "id": "mouse",
            "parameters": { "pointerType": "mouse" },
            "actions": [
                { "type": "pointerMove", "duration": 0, "x": sx, "y": sy, "origin": "viewport" },
                { "type": "pointerDown", "button": 0 },
                { "type": "pointerMove", "duration": 120, "x": ex, "y": ey, "origin": "viewport" },
                { "type": "pointerUp", "button": 0 }
            ]
        }]))
        .await
    }

    pub async fn mouse_wheel(&mut self, dx: i64, dy: i64) -> Result<()> {
        self.perform_actions(json!([{
            "type": "wheel",
            "id": "wheel",
            "actions": [{ "type": "scroll", "x": 0, "y": 0, "deltaX": dx, "deltaY": dy, "duration": 0 }]
        }]))
        .await
    }

    pub async fn get_cookies(&mut self) -> Result<Value> {
        self.wd_get("/cookie").await
    }

    pub async fn get_cookie(&mut self, name: &str) -> Result<Value> {
        self.wd_get(&format!("/cookie/{name}")).await
    }

    pub async fn add_cookie(&mut self, cookie: Value) -> Result<()> {
        self.wd_post("/cookie", json!({ "cookie": cookie })).await?;
        Ok(())
    }

    pub async fn delete_cookie(&mut self, name: &str) -> Result<()> {
        self.wd_delete(&format!("/cookie/{name}")).await?;
        Ok(())
    }

    pub async fn delete_all_cookies(&mut self) -> Result<()> {
        self.wd_delete("/cookie").await?;
        Ok(())
    }

    pub async fn handle_dialog(&mut self, accept: bool, prompt_text: Option<&str>) -> Result<()> {
        if let Some(txt) = prompt_text {
            let _ = self.wd_post("/alert/text", json!({ "text": txt })).await;
        }
        if accept {
            self.wd_post("/alert/accept", json!({})).await?;
        } else {
            self.wd_post("/alert/dismiss", json!({})).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod relay_tests {
    use super::WD_RELAY_PY;

    /// A Python 3 interpreter, if this machine has one (the relay runs on macOS's).
    fn python() -> Option<&'static str> {
        ["python3", "python"].into_iter().find(|c| {
            std::process::Command::new(c)
                .args(["-c", "import sys; sys.exit(0 if sys.version_info[0] == 3 else 1)"])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        })
    }

    #[test]
    fn relay_refuses_requests_from_web_pages() {
        let Some(py) = python() else {
            eprintln!("skipped: no Python 3 to run the WebDriver relay checks");
            return;
        };
        let dir = std::env::temp_dir().join(format!("wsm-wd-relay-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("orchard_relay.py"), WD_RELAY_PY).unwrap();
        let harness = r#"
import sys
sys.path.insert(0, sys.argv[1])
from orchard_relay import check_head
base = b'POST /session HTTP/1.1\r\nContent-Type: application/json\r\n'
cases = [
    (base + b'Host: 127.0.0.1:4444\r\nContent-Length: 10', (None, 10, False)),
    (base + b'Host: localhost:44441\r\nContent-Length: 0', (None, 0, False)),
    (base + b'Host: [::1]:4444', (None, 0, False)),
    (b'GET /status HTTP/1.1\r\nHost: 127.0.0.1', (None, 0, False)),
    (b'GET /status HTTP/1.0', (None, 0, False)),
    (base + b'Host: 127.0.0.1:4444\r\nTransfer-Encoding: chunked', (None, 0, True)),
    (base + b'Host: 127.0.0.1:4444\r\nSec-Fetch-Site: none', (None, 0, False)),
]
bad = [
    base + b'Host: 127.0.0.1:4444\r\nOrigin: https://evil.example\r\nContent-Length: 2',
    base + b'Host: 127.0.0.1:4444\r\norigin: null',
    base + b'Host: evil.example:4444',
    base + b'Host: 127.0.0.1.evil.example',
    base + b'Host: 127.0.0.1:4444\r\nSec-Fetch-Site: cross-site',
    base + b'Host: 127.0.0.1:4444\r\nContent-Length: 1, 2',
    base + b'Host: 127.0.0.1:4444\r\nContent-Length: 1\r\nContent-Length: 1',
    base + b'Host: 127.0.0.1:4444\r\nContent-Length: 1\r\nTransfer-Encoding: chunked',
    b'garbage',
]
for head, want in cases:
    got = check_head(head)
    assert got == want, (head, got)
for head in bad:
    assert check_head(head)[0] is not None, head
print('ok')
"#;
        std::fs::write(dir.join("harness.py"), harness).unwrap();
        let out = std::process::Command::new(py)
            .arg("-I")
            .arg(dir.join("harness.py"))
            .arg(&dir)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "ok",
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
