---
title: ChatGPT Skydive on Windows
parent: Tutorials
nav_order: 6
description: Run ChatGPT for Mac and Skydive on a Windows PC, and let Skydive and other Mac apps work in your Windows apps.
---

# ChatGPT Skydive and other Mac apps that use your PC

Some Mac apps see the screen and use the mouse and keyboard for you. ChatGPT with Skydive is one. In Orchard they run on a Windows PC, and they can work in your **Windows** apps as well as in Mac ones.

You double-click ChatGPT and start Skydive. There is no Mac desktop to look at and no command to run:

1. Orchard starts macOS in the background if it is off, signs in and opens ChatGPT in its own Windows window.
2. When you start Skydive, Orchard shows it your main Windows display. An icon near the clock says that sharing is on.
3. Skydive's control bar floats on your Windows desktop. Its clicks and typing go to your real Windows apps.
4. When you close Skydive or ChatGPT, sharing stops.

> **Important:** while it runs, Skydive has the same control of Windows as you, including your open apps and files, and what it sees goes to OpenAI under your ChatGPT account. Close anything private on your main display first.

## What you need

| Needed | Details |
|---|---|
| Windows host | Linux hosts run ChatGPT in its own window, but cannot share their desktop with it yet. |
| NVIDIA GPU (tested) | Skydive needs a low-latency H.264 encoder, which macOS gets from `reims-vgpu` through NVENC. AMD and Intel GPUs may work with reims-vgpu of 2026-12-28 or later, depending on their driver, but Skydive is untested on them. See [Low-latency video encoding](../gpu.md#low-latency-video-encoding). |
| macOS 26 Tahoe in Orchard | Skydive is tested only on this version. |
| A ChatGPT account with Skydive | You sign in yourself. OpenAI [ends support for ChatGPT on Intel Macs](https://help.openai.com/en/articles/9275200-chatgpt-desktop-app), the version Orchard runs, on January 15, 2027. |

## Set it up once

1. Install the GPU runtime, then the microphone and speakers:

   ```powershell
   wsm shutdown
   wsm gpu install --download
   wsm start
   wsm agent install
   ```

2. Run `wsm gpu encoder`. Continue when it reports an encoded frame.
3. Install ChatGPT for Mac, for example with `wsm install ChatGPT.dmg`, and add its shortcut with `wsm apps --sync-shortcuts`.
4. To skip the macOS sign-in screen, run `wsm autologin`. Anyone who can use your Windows account can then open that Mac without its password.
5. Open ChatGPT, sign in and start Skydive. Allow **Screen Recording**, **Accessibility** and **Microphone** when macOS asks. `wsm view` shows those prompts if they are out of sight. Reopen ChatGPT afterwards.

## Work with it

- **Control bar.** Click and drag it like any other window. Typing goes to the Windows app in front, not to the bar.
- **One pointer.** You and Skydive share the mouse. Let go of it while Skydive works.
- **Mac apps.** Click a Mac app's window to use it. Skydive sees the Mac again until you click a Windows window.
- **Keys.** Command acts as the Windows key and Option as Alt, so ask for Ctrl+C and Ctrl+V in Windows apps.
- **Limits.** Skydive cannot use programs that run as administrator, or Windows' own permission prompts.

## Share your desktop yourself: `wsm host-desktop`

Skydive does not need this. It is for a Mac app that is not in the list below. Run `wsm host-desktop`. Your main Windows display fills the hidden macOS screen, where Mac apps, including ChatGPT Skydive, can see it and use the mouse and keyboard. You keep working on your normal desktop, with no window showing macOS. Add `--all-displays` to share every display; the picture is then smaller and harder for an app to read. The app gets the same control of Windows as you, so share only while you need it. Orchard's own windows are left out of the shared picture. Mac Command becomes the Windows key and Option becomes Alt. `wsm host-desktop --stop` ends the session. It needs interop on (`[interop] enabled = true`), listens only on loopback through Orchard's relay, and uses a new random password each time. Windows hosts only for now.

## Other Mac apps

Nothing here is specific to ChatGPT. Name an app and the process that operates the screen in [`wsm.toml`](../config.md#interop), and Orchard does the same for it:

```toml
[interop]
share_desktop_with = { ChatGPT = "Skydive", Codex = "Skydive", "My App" = "My App Helper" }
```

`share_desktop_with = {}` turns automatic sharing off. To share by hand with whatever runs in macOS, use `wsm host-desktop`, and `wsm host-desktop --stop` to end it.

## If Skydive does not work

| What you see | What to do |
|---|---|
| **Connection lost**, or it keeps retrying | macOS has no low-latency encoder. Run `wsm gpu encoder`, which says what is missing. |
| A timeout the first time you start it | Update Orchard. Versions up to 0.1.23 hid Skydive for a few seconds while it started. |
| It does not hear you | Run `wsm agent install`, then allow the microphone in System Settings > Privacy & Security. |
| It sees the Mac, not Windows | Click any Windows window. Check that `[interop] enabled = true`. |

[GPU acceleration](../gpu.md#if-it-still-fails) covers encoder errors in detail.
