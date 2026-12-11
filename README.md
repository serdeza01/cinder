# cinder

[![CI](https://github.com/serdeza01/cinder/actions/workflows/ci.yml/badge.svg)](https://github.com/serdeza01/cinder/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/serdeza01/cinder)](https://github.com/serdeza01/cinder/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/serdeza01/cinder/total)](https://github.com/serdeza01/cinder/releases)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)

Mods for **Discord Phoenix**, Discord's new native client written in Rust. Think Vencord, but for Phoenix, and without injecting anything: Phoenix's binary is never touched.

> ⚠️ Client mods are against Discord's Terms of Service. Use cinder at your own risk, on your own account.

## Features

| Mod | What it does |
| --- | --- |
| **Message logger** | Deleted messages stay visible, in red. Edited messages show their previous versions in small grey text above them. Deleted messages that mentioned you are flagged *👻 ghost ping*. |
| **Deleted attachments** | Images and files of deleted messages stay visible (kept in a local cache), and deleted images are tinted red. |
| **Silent typing** | Nobody sees "… is typing" when you type, in servers or DMs. |
| **Typing indicator** | "✍️ typing…" appears in your DM list when someone is typing to you, and ✍️ before the name of a group DM where someone is typing. |
| **Device indicators** | 💻 desktop, 📱 mobile, 🌐 web, 🎮 console right after people's names (messages, DM list, member list). |
| **Mutual groups** | Profiles list the group DMs you share with that person, as clickable links, at the end of their bio: the first 10, the others behind a spoiler you click to show. `!cinder groups` in a DM (or `!cinder groups @someone`) lists them all in the chat. |
| **Clean links** | Tracking parameters (`utm_*`, `fbclid`, YouTube and Spotify `si`, X `s`/`t`…) are removed from the links you send or edit, like Vencord's ClearURLs. Only the link changes. |

### Turning mods on or off

- **Settings page**: click **Settings…** in the cinder menu (or type `!cinder settings` in Discord). It opens in your browser, served by cinder on your own computer, with every mod and every option. Changes apply right away.
- **In Discord**: `!cinder mods` lists the mods, `!cinder off typing` or `!cinder on typing` switches one (`logger`, `attachments`, `silent-typing`, `typing`, `devices`, `groups`, `links`).
- **Cinder menu**: near the clock on Windows, in the menu bar on macOS.

### Forgetting the history

- **Reply 🗑️** to a deleted or edited message (hover it, click *Reply*, send 🗑️): cinder forgets it at once. The reply is never sent to Discord. `!cinder forget` as a reply does the same.
- Or **react 🗑️** to it: the reaction is never sent either. After the first time, 🗑️ is in Discord's quick reactions, one click away.
- Type `!cinder clear` in a chat to forget its history, or `!cinder clear all` for every chat. `!cinder` alone shows a short help. These commands are never sent to Discord.
- Or use **Forget all deleted & edited messages** in the tray menu.

## Install

> 🔒 **Official downloads are only on this repository's [Releases](../../releases) page** (and the [cinder website](https://serdeza01.github.io/cinder/), which links to it). Fake Discord mods are a common way to steal accounts: never run a "cinder" downloaded from anywhere else, and compare its SHA-256 with the one listed in the release.

1. Download `cinder.exe` from the [Releases](../../releases) page.
2. Run it and click **Yes**.
3. Windows asks you to confirm a certificate named *Cinder Local CA (Discord domains only)*: click **Yes**.

That's it. Discord now opens through cinder, from any shortcut, and cinder starts with Windows (in the tray, near the clock).

cinder works with every Discord that runs Phoenix: **Discord**, **Discord PTB** and **Discord Canary**. Each one gets its own cinder (its own tray icon, settings and history), and the installer sets them all up at once. If you switch another Discord to Phoenix later, run `cinder.exe` again to add it.

> **Windows SmartScreen** may warn you because cinder is not signed yet: click *More info* → *Run anyway*.
> **Smart App Control** blocks unsigned apps entirely: until releases are code-signed, it has to be off to use cinder. Signing is on its way through the free [SignPath Foundation](https://signpath.org) program for open-source projects: see [docs/CODE_SIGNING.md](docs/CODE_SIGNING.md).

### macOS (experimental)

Discord opened Phoenix to Nitro subscribers on macOS too. cinder builds and passes its tests on macOS, but it has **not been tried with Phoenix on a Mac yet**: feedback is very welcome.

1. Download `cinder-macos.tar.gz` from the [Releases](../../releases) page and extract it.
2. The binary is not notarized: run `xattr -d com.apple.quarantine cinder` in Terminal, then `./cinder`.
3. Click **Yes**; macOS asks for your password to trust the *Cinder Local CA (Discord domains only)* certificate.

cinder looks for Phoenix in `~/Library/Application Support/discord/phoenix-<version>/`, then in `/Applications`. If it does not find it, set `discord_dir` to the Phoenix `.app` in `~/Library/Application Support/cinder/config.toml`. The Dock icon of Discord cannot be redirected: when Discord is opened without cinder, cinder restarts it through itself. cinder starts at login with a LaunchAgent and lives in the menu bar.

## Updates

cinder looks for a new version on GitHub a few seconds after it starts, then every 6 hours, and tells you with a notification when one is out.

On Windows it also installs it by itself:

1. the new `cinder.exe` is downloaded in the background from this repository's latest release;
2. cinder keeps it only if it matches the SHA-256 published with the release, and if it starts and reports the right version;
3. it is installed when Discord is closed, or when your computer starts. Discord stays open and reconnects by itself in a second.

To install right away, use any of these:

- the cinder icon → **Update now**;
- the **Updates** section of the settings page;
- `!cinder update` in Discord.

`!cinder version` shows your version. Both the check and the automatic install can be turned off on the settings page. On macOS, cinder tells you about new versions and opens the release page.

Versions before 0.4.0 do not update themselves: download the new `cinder.exe` once and run it.

## Uninstall

Right-click the cinder icon → **Uninstall cinder…**. Your Discord shortcuts and startup settings are restored, the certificate is removed and Discord restarts without cinder. You can also choose to delete the messages and images cinder kept.

## How it works

Phoenix is compiled native code: unlike the Electron client, there is no JavaScript to patch at runtime. cinder works on the network instead:

```
Discord Phoenix ──--proxy-server──▶ cinder (127.0.0.1:47815) ──▶ discord.com / gateway / CDN
                                        │
                                        ├─ gateway: decompress (zstd/zlib), run the mods, compress again
                                        ├─ API: typing blocked, message history and profiles changed
                                        └─ CDN: local copy of attachments, red tint for deleted images
```

- cinder starts Phoenix with `--proxy-server`: **only Phoenix** goes through cinder. Windows' proxy settings are not changed and no other app is affected. If Phoenix is started without cinder (a `discord://` link, an update…), cinder restarts it through itself.
- To read Phoenix's traffic, cinder creates a local certificate authority on your PC and installs it for your Windows user. This CA carries a **name constraint**: it can only sign for `discord.com`, `discord.gg`, `discordapp.com` and `discordapp.net`. Even if its key leaked, it could not be used to intercept any other website. Every install generates its own CA.
- Every other domain (voice servers, QR code login…) goes through cinder without being decrypted.
- Your token and request headers are never written to the logs. Logged messages stay on your PC (`%APPDATA%\cinder`).
- Phoenix draws its UI natively, so there is no CSS to inject: cinder relies on what Discord already knows how to display (embeds, small text, custom status, display names, group names).

## Configuration

Every option is on the settings page. They are saved in `%APPDATA%\cinder\config.toml` (`~/Library/Application Support/cinder/config.toml` on macOS); changes made to the file by hand apply on the next start:

```toml
[message_logger]
ignore_self = true          # your own messages are not kept
ignore_bots = false
log_guilds = true           # false = DMs and group DMs only
deleted_style = "ansi"      # "ansi" (red text), "embed" (card with a red bar), "subtext", "diff"
tint_deleted_attachments = true
max_history = 5
retention_days = 14         # messages never edited or deleted
log_retention_days = 180    # edited or deleted messages
ignored_channels = []
ignored_guilds = []

[attachments]
prefetch_dms = true         # keep DM attachments as soon as they arrive
prefetch_guilds = false
max_file_mb = 25
max_cache_mb = 2048

[platform_indicators]
style = "name"              # "name", "status" (custom status) or "both"

[mutual_groups]
format = "mentions"         # "mentions", "links" or "text"
max_listed = 10

[launcher]
restart_discord_on_quit = true

[updates]
check = true                # look for new versions on GitHub
auto_install = true         # Windows: download and install them by themselves
```

## Limitations

- A deleted message can only be shown if cinder saw it (received live, or loaded in the history).
- A deleted attachment is only kept if it was displayed, or prefetched (DMs), before being deleted.
- Device icons are part of the display name: if you start Phoenix without cinder, some names may keep their icon until that person's status changes.

## Build from source

Requires Windows, [Rust](https://rustup.rs) and the Visual Studio C++ Build Tools.

```powershell
cargo build --release
.\target\release\cinder.exe
```

`cinder.exe run -v` starts cinder with detailed logs in `%APPDATA%\cinder\cinder.log`.

## Contributing

Contributions are welcome! See [CONTRIBUTING.md](CONTRIBUTING.md) for the rules (short and strict: every change goes through a reviewed pull request with green CI) and the [CHANGELOG](CHANGELOG.md) for what changed. Found a security issue? See [SECURITY.md](SECURITY.md).

## Credits

- **[Vencord](https://github.com/Vendicated/Vencord)**: a huge thank you to the Vencord team and to the authors of its plugins. cinder's mods are modeled on Vencord's plugins (MessageLogger, SilentTyping, TypingIndicator, PlatformIndicators, MutualGroupDMs) and try to reproduce their behavior as closely as Phoenix allows. cinder does not contain Vencord code: Vencord patches the JavaScript of Discord's Electron client, while cinder is written from scratch in Rust and works on Phoenix's network traffic.
- **Built 100% with [Claude Code](https://claude.com/claude-code)**: cinder was designed, written, tested and documented with Claude Code, Anthropic's AI coding agent, together with its maintainer.

cinder is not affiliated with Discord Inc. or with Vencord.

## License

cinder is free software under the [Apache License 2.0](LICENSE): you can use, study, modify and share it, including in your own projects, as long as you keep the copyright and the [NOTICE](NOTICE) crediting its creator, [serdeza](https://github.com/serdeza01), and say what you changed.
