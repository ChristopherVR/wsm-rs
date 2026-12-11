---
title: Safari and WebDriver testing
parent: Tutorials
nav_order: 1
---

# Safari and WebDriver testing

Safari only runs on macOS, which makes it the browser Windows and Linux web developers find hardest to test. With Orchard you open your local site in real Safari (not a WebKit build for another OS) as a window on your desktop, and run automated tests against it from the host over WebDriver.

## Open a site in Safari

```bash
wsm safari                          # opens https://webkit.org
wsm safari http://localhost:3000    # your dev server on the host
```

`wsm safari [url]` starts or resumes macOS if needed and opens Safari as a seamless window (see [Run macOS GUI apps](../gui-apps.md)). If the URL points at `localhost`, Orchard first forwards that port from macOS to the host, so `http://localhost:3000` inside Safari reaches the server running on your Windows or Linux machine. `wsm run Safari <url>` does the same thing.

On Windows, a few keys help in the Safari window:

| Key | Sent to macOS as | Effect in Safari |
|---|---|---|
| F5 | Cmd+R | Reload |
| F12 or Ctrl+Shift+I | Cmd+Option+I | Web Inspector (opens in its own window) |
| Ctrl + letter | Cmd + letter | Usual shortcuts: Ctrl+L, Ctrl+T, Ctrl+W, ... |

The Web Inspector needs the Develop menu: in Safari open **Settings > Advanced** and turn on the developer features option (its wording changes between Safari versions).

Add `--win-frame` to give the Safari window a standard Windows 11 title bar.

## One-time setup for automation

Safari refuses WebDriver sessions until remote automation is allowed. Do this once in macOS:

1. Open Safari (`wsm safari`), then **Safari > Settings > Advanced** and enable the developer features so the **Develop** menu or the **Developer** settings tab appears.
2. Open **Safari > Settings > Developer** and turn on **Allow remote automation**.

If this is off, `wsm safari --webdriver` stops with:

```text
safaridriver did not become ready. In macOS enable Safari > Settings > Developer > Allow remote automation.
```

## Start WebDriver

[![Open a Windows dev server in Safari and run a Selenium test against it](../media/safari-webdriver.gif)](../media/safari-webdriver.mp4)

```bash
wsm safari http://localhost:3000 --webdriver
```

`--webdriver` starts Apple's `safaridriver` inside macOS and makes it reachable from the host at **`http://127.0.0.1:4444`**, then opens Safari as usual. It prints:

```text
Safari WebDriver ready at http://127.0.0.1:4444
```

How it is wired: `safaridriver` listens on port 4445 on the macOS loopback interface, a small relay in macOS exposes it on port 4444, and QEMU forwards host `127.0.0.1:4444` to it. The endpoint is bound to host loopback only. The relay refuses requests that carry an `Origin` header or a non-loopback `Host`, so web pages open on the host cannot drive Safari; WebDriver client libraries send neither and are not affected. Additional macOS instances use a different host port (`44440 + n`); the port for any instance is `[daemon] webdriver_port` in its `wsm.toml`, and `wsm status` prints the WebDriver URL.

Things to know:

- `safaridriver` allows **one session at a time**. Run Safari tests serially, not in parallel workers.
- Safari opens a separate automation window for each session; it does not reuse your normal browsing window.
- While a WebDriver session is open, Orchard's idle auto-pause leaves macOS running.

## Selenium (Python)

```bash
pip install selenium
```

```python
from selenium import webdriver
from selenium.webdriver.common.by import By

options = webdriver.SafariOptions()
driver = webdriver.Remote(command_executor="http://127.0.0.1:4444", options=options)
try:
    driver.get("http://localhost:3000")
    print(driver.title)
    heading = driver.find_element(By.CSS_SELECTOR, "h1")
    print(heading.text)
finally:
    driver.quit()
```

Use `webdriver.Remote` pointed at Orchard's endpoint, not `webdriver.Safari()`: the latter tries to launch `safaridriver` on the local machine, which only works on a Mac.

## Selenium (JavaScript)

```bash
npm install selenium-webdriver
```

```js
const { Builder, By } = require("selenium-webdriver");

(async () => {
  const driver = await new Builder()
    .forBrowser("safari")
    .usingServer("http://127.0.0.1:4444")
    .build();
  try {
    await driver.get("http://localhost:3000");
    console.log(await driver.getTitle());
  } finally {
    await driver.quit();
  }
})();
```

## WebdriverIO

```bash
npm install webdriverio
```

```js
import { remote } from "webdriverio";

const browser = await remote({
  hostname: "127.0.0.1",
  port: 4444,
  path: "/",
  capabilities: { browserName: "safari" },
});

await browser.url("http://localhost:3000");
console.log(await browser.getTitle());
await browser.deleteSession();
```

## Plain HTTP

Any W3C WebDriver client works, because the endpoint is plain HTTP:

```bash
curl -s -X POST http://127.0.0.1:4444/session \
  -H "Content-Type: application/json" \
  -d '{"capabilities":{"alwaysMatch":{"browserName":"safari"}}}'
```

## Playwright

Playwright does not use WebDriver. Its WebKit browser is Playwright's own WebKit build, not Apple's Safari, and it cannot attach to `safaridriver`. If you want a Playwright-style tool set against real Safari, use `wsm mcp`, which offers the `@playwright/mcp` tools backed by Safari (see [Let AI agents drive Safari](ai-agents-mcp.md)).

## Running tests in CI

The same endpoint works in automation, as long as the machine can run the macOS VM:

1. Use a runner with hardware virtualization: a Windows machine with KVM in WSL 2 (or `reims-vgpu`), or a Linux machine with `/dev/kvm`. Hosted runners without nested virtualization cannot boot macOS at a usable speed.
2. Install macOS once (`wsm install-os`), install the agent, enable **Allow remote automation**, and keep the disk image on the runner. Setting up automatic login (`wsm autologin`) lets macOS reach the desktop without a sign-in step.
3. In the job, start macOS ahead of time so test timeouts do not include the boot, then start WebDriver. `wsm safari --webdriver` also opens a Safari window and keeps running until that window closes, so start it in the background and wait for the endpoint:

   ```bash
   wsm start
   wsm safari about:blank --webdriver &
   until curl -sf http://127.0.0.1:4444/status >/dev/null; do sleep 2; done
   ```

4. Point your tests at `http://127.0.0.1:4444` and run them serially.

Orchard has no separate command that only starts `safaridriver` without a window, and this flow has not been verified on a runner without a desktop session.

For containers and Linux CI hosts, see [Docker and CI](docker-ci.md).

## Troubleshooting

- **`macOS is not ready, so safaridriver cannot start`**: the agent did not answer within the wait time. Check `wsm status`, and sign in with `wsm login` if macOS is at the login screen.
- **Port 4444 is in use on the host** (for example by a local Selenium Grid): QEMU cannot forward the port. Change `[daemon] webdriver_port` in `wsm.toml`, run `wsm --shutdown` so the next command starts with the new port, and use the new port.
- **`safaridriver` log**: inside macOS at `/tmp/safaridriver.log` (`wsm cat /tmp/safaridriver.log`).

More in [Troubleshooting](../troubleshooting.md).
