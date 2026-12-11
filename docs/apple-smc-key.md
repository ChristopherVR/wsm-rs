---
title: "The Apple SMC key"
parent: Install
nav_order: 5
---

# The Apple SMC Key

macOS checks, while it boots, that the computer's System Management Controller (SMC) returns a 64-character key. Real Macs store it in two SMC keys, `OSK0` and `OSK1` (32 characters each). QEMU's virtual SMC (`isa-applesmc`) has to return the same text, or macOS stops early in boot.

The key is Apple's text, so **Orchard does not include it**. You supply it once, read from a Mac you own. `wsm` keeps it on your machine only: it is never committed, uploaded, or printed (`wsm vm-cmd` shows `osk=<apple-smc-key>`).

## Where to put it

Put the key on a single line in `apple-smc-key.txt` next to your `wsm.toml`:

| Host | File |
|---|---|
| Windows | `%APPDATA%\wsm-rs\wsm\config\apple-smc-key.txt` |
| Linux | `~/.config/wsm/apple-smc-key.txt` (or `$XDG_CONFIG_HOME/wsm/`) |

Or set the `WSM_APPLE_SMC_KEY` environment variable (useful for CI and Docker; `docker-compose.yml` passes it through).

You can paste either form:

- the 64 characters as text, or
- the 128 hex digits that SMC tools print (spaces are fine).

Then run `wsm doctor`. The `Apple SMC key` line says `READY`, `MISSING` (with the exact path it looked for), or `INVALID`. `wsm` checks the key against a SHA-256 checksum, so a typo is caught before you boot; the checksum does not reveal the key.

## Reading the key from your Mac

The steps below are for Intel-based Macs, whose SMC exposes `OSK0` and `OSK1`.

1. Get a command-line SMC reader. The open-source `smc` tool that ships with [smcFanControl](https://github.com/hholtmann/smcFanControl) works: build it from the `smc-command` folder with `make`, or take the `smc` binary from inside the smcFanControl app bundle (`smcFanControl.app/Contents/Resources/smc`).
2. In Terminal on the Mac, read both keys:

   ```bash
   ./smc -k OSK0 -r
   ./smc -k OSK1 -r
   ```

   Each prints the value as 32 bytes in hex, for example `OSK0  [ch8*]  (bytes 6f 75 ...)`.
3. Copy the 64 hex bytes from both lines, `OSK0` first, into `apple-smc-key.txt`. This one-liner does it:

   ```bash
   { ./smc -k OSK0 -r; ./smc -k OSK1 -r; } | sed -n 's/.*(bytes \(.*\))/\1/p' | tr -d ' \n' > apple-smc-key.txt
   ```

   Copy that file to the path in the table above on your Windows or Linux host, then run `wsm doctor`.

If your SMC tool prints the value differently, paste whatever form it gives as long as it is the 64 characters or their 128 hex digits.

## Licensing

Apple's macOS license agreement only permits running macOS on Apple-branded hardware. Supplying the key from your own Mac does not change that; you are responsible for complying with the license terms that apply to you.
