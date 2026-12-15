---
title: Interoperability
nav_order: 8
---

# Interoperability

Orchard lets the host and macOS call each other's programs. From Windows or Linux you run macOS commands with `wsm`, and from inside macOS you run host programs with `wsmhost` (or just `notepad.exe` in zsh). This page explains both directions, how working folders and paths are translated, and what does not carry over.

## Run macOS commands from the host

Every form below runs a program inside macOS through `orchard-agent`, prints its output on the host, and returns its exit code.

| Form | Notes |
|---|---|
| `wsm <program> [args...]` | Like `wsl <program>`. Any first word that is not a `wsm` subcommand is a macOS program. |
| `wsm -- <program> [args...]` | Use this when the program name collides with a `wsm` subcommand (for example `wsm -- install`, `wsm -- start`). |
| `wsm -e <program> [args...]` | Same as `--`, like `wsl -e`. |
| `wsm exec [OPTIONS] <command> [args...]` | The explicit subcommand, with `--user`, `--cwd` and `--timeout`. |

```powershell
PS> wsm sw_vers
PS> wsm uname -m
x86_64
PS> wsm -- ls -la /Applications
```

Options that work in the WSL-style forms (they go before the program):

| Option | Meaning |
|---|---|
| `-d <instance>` / `--instance <instance>` | Run in another macOS instance. See [Manage instances](instances.md). |
| `-u <user>` / `--user <user>` | Run as another macOS user, through `sudo -n -H -u <user>`. The macOS account you are signed in with must be allowed to run `sudo` without a password. |
| `--cd <dir>` | Start in this folder. Host paths are translated (`--cd C:\src` starts in `/Volumes/Host/C/src`); relative paths are resolved against your current host folder. |

```powershell
PS> wsm -u root whoami
root
PS> wsm --cd D:\src\app swift build
```

### Working folder

- `wsm <program>` (the WSL-style form) starts in the macOS path of your **current host folder**, as WSL does. If that folder is not reachable from macOS right now (for example the host share is not mounted), the command still runs, just without that working folder.
- `wsm exec <command>` without `--cwd` does not use your host folder; pass `--cwd` to choose one.
- A `--cd` / `--cwd` folder that does not exist in macOS is an error.

The translation is the same one `wsm path` uses; see [Working across file systems](filesystems.md#translate-paths-with-wsm-path).

### Shell syntax, pipes and exit codes

- **Arguments are passed as-is, not through a shell.** `wsm ls -la /tmp` runs `ls` with two arguments. Shell syntax such as `|`, `&&`, `*` or `$VAR` is expanded by *your host shell* first, if at all.
- **To run a macOS shell pipeline**, give `wsm exec` a single quoted argument. One argument with no others is run by `zsh -lc`:

  ```powershell
  PS> wsm exec "ls /Applications | wc -l"
  ```

- **Piping output into host tools works**, because the macOS output is written to the host's stdout and stderr:

  ```powershell
  PS> wsm ls /Applications | Select-String Safari
  ```

  ```bash
  $ wsm ls /Applications | grep -i safari
  ```

- **Piping host input into a macOS command does not.** `wsm exec` does not forward stdin. Pass data as a file on a host drive instead (for example `wsm --cd . sort input.txt`).
- **Output is delivered when the command finishes**, not streamed. For long-running or interactive work, use `wsm shell` (below).
- **Exit codes pass through.** `wsm` exits with the macOS command's exit code. A program that is not found returns `127`, a command killed by a signal returns `128 + signal`, and a command that exceeds the timeout is killed and returns `124`.
- **Timeout.** `wsm exec --timeout <seconds>` sets the limit (default `7200`, which is also the maximum).
- **Output size.** Each of stdout and stderr is captured up to 32 MiB.

### Interactive shell

[![An interactive macOS shell in a Windows terminal](media/macos-shell.gif)](media/macos-shell.mp4)

Plain `wsm` (or `wsm shell`) opens an interactive zsh inside macOS in your current terminal, with a real PTY: full-screen tools work, Ctrl+C interrupts the running command, and the terminal size follows the window. Press Ctrl+C twice quickly to leave the shell.

```bash
wsm                       # same as: wsm shell
wsm --cd D:\src\app       # start in a host folder
wsm -d dev                # shell in another instance
wsm shell --gui           # open Terminal.app as a seamless window instead
```

### Waking macOS

Every command above starts or resumes the VM if needed and waits for `orchard-agent` to answer. While a command or shell is running, `wsm` sends a heartbeat to `wsmd` every 15 seconds so idle auto-pause never freezes it. If macOS is waiting at the login screen, sign in with `wsm login`.

## ChatGPT and Codex sign-in

Open ChatGPT with `wsm run ChatGPT --gui`. By default, choosing **Continue** opens the Mac browser in a separate host window. To see the current preference without waking the Mac, run `wsm browser`. Use `wsm --instance <name> browser` to select a particular Mac.

| Command | What happens |
| --- | --- |
| `wsm browser macos` | Uses the Mac browser. Restores the previous browser if Orchard is still the default. |
| `wsm browser copy` | Click **Copy sign-in link** in the active ChatGPT or Codex window to open a supported link in your Windows browser. **Continue** still uses the Mac browser. Requires clipboard sync. |
| `wsm browser windows` | Installs **Orchard Sign-In** in the Mac user's Applications folder. Approve the default browser change in macOS. **Continue** can then open a supported sign-in in your Windows browser. Copied links also work with clipboard sync. |

Both Windows options require a current `wsm` and `wsmd`, orchard-agent 2.1.5 or later, host interop and localhost forwarding. Update an existing Mac using `wsm agent install`. Reopen the app with the updated viewer. If macOS asks you to confirm a default browser change, use `wsm view` to reach the prompt. Choosing `copy` after `windows` restores the previous browser.

The helper handles the initial OpenAI authorization request with a local return address. Orchard checks that the guest app owns the Mac listener and that this instance forwarded its port before opening the Windows browser. Finish sign-in in that browser and leave the Mac app open. The helper sends ordinary links and failed handoffs to the previous Mac browser, or Safari if that browser is unavailable. In copy mode, an unsupported link stays on the clipboard.

## Run host programs from macOS

[![Run macOS commands from Windows and Windows programs from macOS](media/interop.gif)](media/interop.mp4)

Inside macOS, `wsmhost` runs a program on the Windows or Linux host and relays its output and exit code. It is installed with `orchard-agent` into `~/.orchard/bin`, which is added to `PATH` in `~/.zshenv`.

```bash
# In a macOS shell (plain `wsm`, Terminal.app, or `wsm exec`):
wsmhost notepad.exe notes.txt
echo "copied from macOS" | wsmhost clip.exe
wsmhost cmd.exe /c ver

# On Windows hosts zsh runs *.exe names through wsmhost automatically:
notepad.exe notes.txt
explorer.exe .
```

The automatic `*.exe` handling is a zsh `command_not_found_handler` that the agent installer adds to `~/.zshenv`, so it works in interactive shells and in `wsm exec`. On a Linux host there is no `.exe` suffix to recognize, so call host programs explicitly with `wsmhost <program>`:

```bash
wsmhost xdg-open .
wsmhost uname -a
```

How it behaves:

| Aspect | Behavior |
|---|---|
| Program lookup | The program name is resolved on the host, using the `PATH` of the `wsmd` process. |
| Working folder | If your macOS folder is under `/Volumes/Host/<root>/...`, the program starts in the matching host folder (`/Volumes/Host/C/src` runs in `C:\src`, `/Volumes/Host/Home/x` in your host home folder's `x`). Anywhere else, it starts in your host home folder. |
| Arguments | Passed to the host program unchanged. macOS paths in arguments are **not** translated, so use relative paths from a `/Volumes/Host` folder (as in `notepad.exe notes.txt`) or type the host path yourself. |
| stdin | When stdin is not a terminal, it is read completely and sent to the host program (up to 16 MiB together with the arguments). |
| stdout / stderr | Returned after the host program exits, not streamed. A GUI program such as `notepad.exe` keeps `wsmhost` waiting until you close it. |
| Exit code | The host program's exit code. `127` if the program was not found, `126` if it could not be started. |
| User | The program runs as the host user who runs `wsmd`. |

Under the hood, `wsmhost` posts the request to `wsmd`'s host bridge at `10.0.2.2:47905` (the drops port for the default instance), authenticated with the agent token stored in `~/Library/Application Support/Orchard/agent-token`. It needs `/usr/bin/python3`, which the Xcode Command Line Tools provide (they are required for `orchard-agent` anyway).

### Turn host interop off

Interop is on by default, as in WSL. That means any software running inside macOS can run programs on the host as you. To turn it off, set this in `wsm.toml`:

```toml
[interop]
enabled = false
```

The setting takes effect when `wsmd` starts (see [Applying changes](config.md#applying-changes)). With interop off, `wsmhost` (and `*.exe` in zsh) fails with:

```text
wsmhost: interop is disabled on the host. Enable it in wsm.toml:
  [interop]
  enabled = true
```

Turning interop off does not affect `wsm exec` from the host into macOS, or the host drives at `/Volumes/Host`. To stop macOS from reaching host files, see `[automount]` and `[[shared_folders]]` in [Advanced settings configuration](config.md).

## Environment variables and paths

Orchard has no equivalent of WSL's `WSLENV`:

- `wsm exec` does not pass host environment variables to macOS. The command gets the environment of `orchard-agent` inside macOS. For a login-shell environment (your `~/.zprofile`, Homebrew `PATH`), use the single-argument form, which runs through `zsh -lc`:

  ```powershell
  PS> wsm exec "brew --version"
  ```

  For the argument form, the agent also looks for programs in `/opt/homebrew/bin`, `/opt/homebrew/sbin` and `/usr/local/bin`.
- `wsmhost` does not pass macOS environment variables to the host program.
- Path translation happens in two places only: the working folder (`--cd`, `--cwd`, the implicit current folder, and `wsmhost`'s folder mapping) and the `wsm path` command. Paths inside arguments are never rewritten in either direction. Translate them with `wsm path` on the host:

  ```powershell
  PS> wsm open -a TextEdit "$(wsm path C:\Users\me\notes.txt)"
  ```

## Related pages

- [Basic commands](basic-commands.md)
- [Working across file systems](filesystems.md)
- [Networking](networking.md)
- [Run macOS GUI apps](gui-apps.md)
