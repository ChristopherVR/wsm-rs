---
title: "The Apple SMC key"
parent: Install
nav_order: 5
---

# The Apple SMC Key

macOS checks, while it boots, that the computer's System Management Controller (SMC) returns a 64-character key. Real Macs store it in two SMC keys, `OSK0` and `OSK1` (32 characters each). QEMU's virtual SMC (`isa-applesmc`) has to return the same text, or macOS stops early in boot.

The key is Apple's text, so **Orchard does not include it**. You supply it once: read it from an Intel Mac, or, if you have no Mac, from the public sources under [No Mac?](#no-mac). `wsm` keeps it on your machine only: it is never committed, uploaded, or printed (`wsm vm-cmd` shows `osk=<apple-smc-key>`).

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

## No Mac?

The key is not unique to your computer: every Intel Mac returns the same 64 characters. So it does not have to come from a Mac you own, and you have a few options:

- **Borrow an Intel Mac for five minutes.** A friend's, a colleague's, or a work machine. Run the steps above on it and copy `apple-smc-key.txt` to your host. The key reveals nothing about that Mac or its owner.
- **Read it from public write-ups.** The key has been public since 2006. Amit Singh, author of *Mac OS X Internals*, explained how macOS checks it and published a small program that reads it, in his article "TPM DRM In Mac OS X: A Myth" on osxbook.com. The text is the English sentence those write-ups describe.
- **Take it from an open-source macOS VM project you already use.** Projects that boot macOS in QEMU, such as [OSX-KVM](https://github.com/kholia/OSX-KVM), [Docker-OSX](https://github.com/sickcodes/Docker-OSX) and [quickemu](https://github.com/quickemu-project/quickemu), pass it to QEMU as `-device isa-applesmc,osk="..."`. Look for `osk=` in their boot scripts and copy only the text between the quotes.

Whichever way you get it, paste it into `apple-smc-key.txt` and run `wsm doctor`. It must say `READY`; `INVALID` means the text is not the real key (a missing character, an extra quote or a line break are the usual causes). Because `wsm` compares a checksum, you cannot boot with a wrong or modified key by mistake.

Orchard does not ship or link to a copy of the key itself, so that the project does not redistribute Apple's text. Getting it from any of the sources above is your decision; see [Licensing](#licensing).

## Licensing

Apple's macOS license agreement only permits running macOS on Apple-branded hardware. Supplying the key from your own Mac does not change that; you are responsible for complying with the license terms that apply to you.
