<img src="assets/logo.svg" width="88" alt="cinder logo" align="right">

# cinder

[![CI](https://github.com/serdeza01/cinder/actions/workflows/ci.yml/badge.svg)](https://github.com/serdeza01/cinder/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/serdeza01/cinder)](https://github.com/serdeza01/cinder/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/serdeza01/cinder/total)](https://github.com/serdeza01/cinder/releases)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)

Mods for **Discord Phoenix**, Discord's new native client written in Rust. Think Vencord, but for Phoenix, and without injecting anything: Phoenix's binary is never touched.

> ⚠️ Client mods are against Discord's Terms of Service. Use cinder at your own risk, on your own account.

## Features

51 mods, in six groups. Turn each one on or off with the buttons in Discord (`/cinder menu`), the cinder menu near the clock, or the settings page.

**💬 Messages**
- **Message logger**: deleted messages stay visible in red, edited ones show their previous versions in grey; ghost pings are flagged 👻.
- **Deleted attachments**: images and files of deleted messages stay visible, tinted red.
- **Hide blocked people**: their messages disappear completely.
- **Show likely spam** and **Reveal spoilers**.
- **Message filters**: your own rules, one per line (`text => action`): hide a message, show it as a spoiler, get a notification, mark it, or replace words.
- **Message link previews**: a link to a Discord message shows a preview of it.
- **Fix missing replies**: replies and @mentions Phoenix could not load are loaded from Discord.

**✏️ Sending messages**
- **Clean links**: trackers (`utm_*`, `fbclid`, YouTube and Spotify `si`…) are removed from the links you send.
- **Send timestamps**: `[18:30]`, `[24/12 18:30]` or `[in 2h]` become timestamps everyone sees in their own time zone.
- **Tags**: `;;name` inserts a text you saved.
- **Text replace**: your own `find => replace` rules (or `/regex/`).
- **No reply ping**, **Unindent code**, **Anonymous file names**.
- **Fake Nitro**: emojis and stickers you cannot use are sent as images. Its “pretend to have Nitro” option may also unlock higher stream qualities (not tested).

**👤 People & profiles**
- **DM groups** (prototype, Windows): your private chats in your own groups, named, coloured, folded and sorted by dragging, right in Discord's DM list.
- **Typing indicator** in your DM list, **Device icons** (💻 📱 🌐 🎮) after names, **Mutual groups** in profiles.
- **Local nicknames**: your own nickname for someone, only you see it (right-click them → Apps → cinder).
- **Show usernames** ("Nick (username)"), **Owner crown** 👑, **Timeout duration** ⏳.
- Profiles show the **voice channel** someone is in and the **names they used before**.
- **No profile themes**, or the colors Vencord users hide in their bio (**Fake profile themes**), **USRBG banners**, **ReviewDB** reviews (read them in profiles, write one from the right-click menu).

**🎮 Status & activity**
- **Hide my activity** (games, music, streams), **Custom activity** (`/cinder activity`), **Do not disturb in game**, **Never idle**, **Music presence** (Last.fm, ListenBrainz).

**🛡️ Privacy & alerts**
- **Silent typing**: nobody sees "… is typing" when you type.
- **NoTrack**: Discord's analytics and crash reports are blocked. **No promotions**: no Nitro offers or Quests.
- Notifications when **a friend removes you** or you are removed from a group or a server, on **a new login** to your account, for your **keywords**, and for **ghost pings**.
- **Online alerts**: a notification when people you chose come online (right-click them → Apps → cinder → **About them** → **Online alerts**).

**🧪 Extras**
- **Translate** (right-click a message), **Original images**, **Always animate**, **New server settings** (mute the servers you join), **Voice narrator**, **DeArrow** for YouTube previews.
- **Show hidden channels** and **Experiments** (off by default: they go further against Discord's rules).

### Over Discord (prototype, Windows)

cinder can also draw its own windows over Discord's, placed with what Phoenix tells Windows' accessibility about its interface (the way a screen reader reads it): Phoenix itself is not touched. A **cinder button** in Discord's top bar opens a panel with every mod; a small **tag** on the messages cinder kept an earlier version of (✎) or kept after their deletion (✕) shows every version when clicked. Both can be turned off on the settings page.

### Buttons in Discord

Phoenix's menus cannot be changed, but Phoenix shows the apps you added. cinder adds its own app, answered by cinder itself on your computer (nothing goes to Discord):

- **`/cinder menu`** opens a panel: open a category, turn each mod on or off with the button beside it, plus quick actions (Read all, Forget this chat's history, All options). The panels use Discord's newer message layout (boxes, sections, buttons beside the text); **Rich panels** on the settings page switches back to plain text and rows of buttons. In a category, **⚙️ Options of a mod…** shows the mod's options and changes them right there.
- **`/cinder …`** has the rest: `clear`, `readall`, `snipe` (last deleted message here), `server`, `top` (first message), `tags`, `invite` (friend invite), `spotify` (share your track), `activity`, `reminders`, `settings`, `help`.
- **Right-click a message → Apps → cinder**: Forget its history, Translate, View raw, Show link previews, **Remind me** (in 1 hour, this evening, tomorrow or when you type: `45m`, `18:30`, `tomorrow 9:00`; at that time a notification and a message only you see bring it back, with a link to it).
- **Right-click a user → Apps → cinder → About them**: one panel with what cinder knows about them (status and devices, what they are doing, their voice channel, friend or blocked, since when they are on Discord and in the server, group DMs in common, previous names, ReviewDB reviews) and buttons for your own nickname for them, online alerts, a ReviewDB review and their permissions in the server.

The old `!cinder …` text commands still work.

### Turning mods on or off

- **In Discord**: `/cinder menu`.
- **Settings page**: click **Settings…** in the cinder menu (or `/cinder settings`). Every mod and option, grouped by category, with a search box, and a search over the deleted and edited messages cinder kept. That history can be filtered and exported (HTML, CSV or JSON). Changes apply right away.
- **Cinder menu**: near the clock on Windows, in the menu bar on macOS, one submenu per category.
- **Only in some servers or chats**: `/cinder menu` → **Turn mods off here only** turns a mod off in the server you are in (or in one channel or DM), and leaves it on everywhere else. It works for the mods that act on chats: the message logger, alerts, spoilers, message previews, DeArrow, silent typing and the mods that change what you send. The settings page lists these exceptions too.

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

cinder works with every Discord that runs Phoenix: **Discord**, **Discord PTB** and **Discord Canary**. Each one gets its own cinder (its own tray icon, settings and history). The installer asks for each one it finds, and you can add or remove one later on the settings page (**Discord** → **Discord versions**).

A Discord set to the old app (not Phoenix) is not offered: cinder cannot change it. If one of yours switches back to the old app after the install, cinder opens it normally, without mods. To use cinder with it, switch it to Phoenix in that Discord's settings, then run `cinder.exe` again or use the settings page.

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

`!cinder version` shows your version. Both the check and the automatic install can be turned off on the settings page. **Get beta versions** (settings page) also brings pre-releases, to try new versions before everyone. On macOS, cinder tells you about new versions and opens the release page.

Versions before 0.4.0 do not update themselves: download the new `cinder.exe` once and run it.

If a new version causes problems, the **Updates** section of the settings page can go back to the version you had before (on Windows, from 0.6.0 on). Automatic updates are then turned off, so that the earlier version stays.

## When something goes wrong

- **Safe mode.** If mods crash several times, or if Discord fails to load several times in a row, cinder pauses every mod and relays Discord's traffic unchanged, so that Discord keeps working. A notification says so. Turn the mods back on from the cinder icon or the settings page. Safe mode ends by itself when cinder is updated.
- **Pause all mods** (cinder icon or settings page) does the same by hand: handy to check whether a problem comes from cinder.
- **Health** on the settings page shows when each mod last did something. Discord updates Phoenix often: a mod that acts almost every day you use Discord and did nothing on the last two days is flagged, and if Discord was updated in between, a notification says so. cinder keeps this in `health.json` (mod names and counts per day, nothing about your messages or contacts).
- **Problems** on the settings page shows the recent log and copies a report for a GitHub issue: cinder's and Phoenix's versions, which mods are on and the recent log. The log never holds your messages, your token or request headers.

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
log_own = true              # your own edited and deleted messages are kept too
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
