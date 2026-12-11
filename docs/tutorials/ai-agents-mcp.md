---
title: Let AI agents drive Safari (MCP)
parent: Tutorials
nav_order: 4
---

# Let AI agents drive Safari (MCP)

`wsm mcp` is a [Model Context Protocol](https://modelcontextprotocol.io) server that gives an AI agent a browser to work with, and that browser is real Apple Safari running in Orchard's macOS. It offers the same tool names and arguments as `@playwright/mcp`, so agents and prompts written for Playwright MCP carry over. It is built into `wsm`: no Node.js, Python or extra package is needed.

[![An MCP client driving Safari](../media/mcp-safari.gif)](../media/mcp-safari.mp4)

## How it works

- Your MCP client starts `wsm mcp` as a child process and talks JSON-RPC 2.0 over its stdin and stdout.
- Each tool call is translated into W3C WebDriver requests to Apple's `safaridriver` in macOS, reached at `http://127.0.0.1:4444` (see [Safari and WebDriver testing](safari-webdriver.md)).
- The first tool call boots or resumes macOS if needed, starts `safaridriver`, and sets up the port forwarding. From a cold start that can take a few minutes. If your client has a short tool timeout, run `wsm start` beforehand.
- `localhost` URLs work: dev servers on the host are forwarded into macOS.

## One-time setup in Safari

Safari only accepts automation after you allow it. In macOS, open Safari (`wsm safari`), enable the developer features in **Settings > Advanced**, then turn on **Settings > Developer > Allow remote automation**.

## Register the server with your client

### Claude Code

```bash
claude mcp add orchard-safari -- wsm mcp
```

### Other clients (JSON configuration)

Most MCP clients (Cursor, VS Code, and others) accept a server entry of this shape; put it wherever your client keeps its MCP configuration:

```json
{
  "mcpServers": {
    "orchard-safari": {
      "command": "wsm",
      "args": ["mcp"]
    }
  }
}
```

`wsm` must be on the `PATH` the client sees. If it is not, use the full path to `wsm.exe` (Windows) or `wsm` (Linux) as `command`.

### Options

| Option | Default | Purpose |
|---|---|---|
| `--webdriver-url <URL>` | `http://127.0.0.1:<daemon.webdriver_port>` (4444 for the default instance) | WebDriver endpoint to use |
| `--output-dir <DIR>` | `<temp>/wsm-mcp-output` | Where screenshots, PDFs and saved snapshots go. File names requested by the client are confined to this folder, so a page under test cannot make the agent write elsewhere on the host |
| `--instance <NAME>` | the default instance | Which macOS instance to use (see [instances](../instances.md)) |

Pass options after `mcp`, for example `claude mcp add orchard-safari -- wsm mcp --output-dir C:\temp\shots`.

## Tools

`wsm mcp` provides 50 tools:

| Group | Tools |
|---|---|
| Navigation and tabs | `browser_navigate`, `browser_navigate_back`, `browser_tabs`, `browser_resize`, `browser_wait_for`, `browser_close` |
| Page state and output | `browser_snapshot`, `browser_take_screenshot`, `browser_pdf_save`, `browser_console_messages`, `browser_network_requests`, `browser_evaluate` |
| Interaction | `browser_click`, `browser_type`, `browser_fill_form`, `browser_select_option`, `browser_hover`, `browser_drag`, `browser_press_key`, `browser_handle_dialog`, `browser_file_upload` |
| Coordinate mouse | `browser_mouse_move_xy`, `browser_mouse_click_xy`, `browser_mouse_down`, `browser_mouse_up`, `browser_mouse_drag_xy`, `browser_mouse_wheel` |
| Cookies | `browser_cookie_list`, `browser_cookie_get`, `browser_cookie_set`, `browser_cookie_delete`, `browser_cookie_clear` |
| Local storage | `browser_localstorage_list`, `browser_localstorage_get`, `browser_localstorage_set`, `browser_localstorage_delete`, `browser_localstorage_clear` |
| Session storage | `browser_sessionstorage_list`, `browser_sessionstorage_get`, `browser_sessionstorage_set`, `browser_sessionstorage_delete`, `browser_sessionstorage_clear` |
| Verification and helpers | `browser_verify_element_visible`, `browser_verify_text_visible`, `browser_verify_value`, `browser_verify_list_visible`, `browser_highlight`, `browser_hide_highlight`, `browser_generate_locator`, `browser_emulate_media` |

Notes on a few of them:

- `browser_snapshot` returns the page's accessibility tree as YAML, with a `[ref=eN]` handle on each element (and optionally its box as `[box=x,y,w,h]`). Interaction tools take those refs.
- `browser_take_screenshot` returns a PNG inline to the client.
- `browser_file_upload` accepts host file paths. Each file is copied into macOS through the host bridge before it is handed to Safari.

## Try it without an AI client

The repository includes [`examples/mcp-safari/drive_safari.py`](https://github.com/ChristopherVR/wsm-rs/blob/main/examples/mcp-safari/drive_safari.py), a minimal MCP client in plain Python (standard library only). With the VM running:

```bash
wsm start
python examples/mcp-safari/drive_safari.py
```

It starts `wsm mcp`, performs the MCP `initialize` handshake, lists the tools, and then:

1. navigates to `https://example.com` with `browser_navigate`;
2. takes a `browser_snapshot` and picks the first link's `ref`;
3. clicks it with `browser_click`;
4. reads `document.title` and the host with `browser_evaluate`;
5. closes the browser with `browser_close`.

Each tool call is a JSON-RPC `tools/call` request written as one line to the server's stdin, and each response is one line on its stdout. That is all a client needs, so the script is a good starting point for your own automation.

## Good to know

- Safari allows only one WebDriver session at a time, so one `wsm mcp` server drives one Safari session. Do not point two clients at the same instance at once, and do not run WebDriver tests against it at the same time.
- Safari runs as a visible window in macOS. You can watch the agent work with `wsm view`.
- macOS stays awake while the WebDriver session is open; idle auto-pause waits until it ends.

## Troubleshooting

- **The first call times out**: macOS was still booting. Run `wsm start`, wait for `wsm status` to show the agent, and retry.
- **`safaridriver did not become ready`**: turn on **Allow remote automation** (above).
- **The client cannot start the server**: run `wsm mcp` in a terminal. It should wait silently for input; press Ctrl+C to stop it. If the command is not found, use the full path in the client configuration.

More in [Troubleshooting](../troubleshooting.md).
