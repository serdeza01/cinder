# Changelog

All notable changes to cinder are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- **A layer over Discord** (prototype, Windows): cinder draws its own windows over Phoenix's, placed with what Phoenix tells Windows' accessibility about its interface (as a screen reader reads it; Phoenix itself is not touched).
  - A **cinder button** in Discord's top bar, left of the inbox, opens a cinder panel over Discord: every mod by category, switched right there, pause all mods, all settings.
  - A **tag on the messages cinder kept** an earlier version of (✎ and how many) or kept after their deletion (✕), after the time of the message or in the avatar column: click it for every version, newest first, with when each was replaced.
  - Both can be turned off on the settings page (**Discord**).
- **DM groups** (prototype, Windows): your private chats in your own groups, right in Discord's DM list, like PinDMs in Vencord. cinder draws its own list over Discord's, in the colours of your theme.
  - Make groups (**+**), name and colour them, fold them: a folded group still shows its unread chats. Drag chats into a group, inside it to sort them, or back out; drag a group to move it.
  - Statuses, what people are doing, who is typing, unread counts and device icons follow live. Right-click a chat for **Mark as read**, **Profile**, **Move to**, **Close DM**; find one by name with the magnifying glass.
  - Groups stay on this computer (`dm-groups.json`). **⋯** → **Show Discord's own list** gives the original back until you leave your DMs; the mod **DM groups** turns it off.
- The layer's windows move with Discord's window at once, and follow a click in Discord faster.
- **Rich panels**: cinder's messages in Discord use Discord's newer message layout, drawn by Discord itself. `/cinder menu` is a box with the ember, a section for each category with its **Open** button, then the quick actions; a category shows each mod with its description and an **On**/**Off** button beside it (with pages when there are many); reminders and **Turn mods off here only** work the same way, and the welcome message, server facts and every other answer come in the same box. Turn off **Rich panels** on the settings page (**Discord**) to go back to plain text and rows of buttons; a panel too large for Discord falls back to them too.
- **Mod options in Discord**: in a category of `/cinder menu`, **⚙️ Options of a mod…** opens the mod's panel: what it does, its **On**/**Off** button and each of its options, changed right there (switches, menus, and a window for texts, numbers and lists). API keys are never shown.
- **Someone's panel**: right-click someone → Apps → cinder → **About them** shows everything cinder knows about them and what you can do, on one page. Their picture, status and devices, what they are doing, their voice channel, whether they are your friend, since when they are on Discord and in the server, the group DMs you share, their previous names and their ReviewDB reviews; buttons for your own nickname for them, online alerts, writing a review and their permissions in the server. It replaces the four separate entries of that menu.
- **A real logo**: a flame on an ember disc, for cinder's app in Discord, the icon near the clock, the settings page and, on Windows, `cinder.exe` itself (Start menu, taskbar).

### Fixed
- **Online alerts** stayed silent in several cases. Someone who came online while you were in Do not disturb was dropped: cinder now tells you who came online when you leave it. Someone back within 5 minutes was taken for a reconnection: it is now 90 seconds. People who are not your friends are also followed through the member lists of the servers Phoenix shows, and are only announced once cinder has seen them offline (instead of being announced, or missed, at random). When nothing is shown, the log says why, and someone's panel says when Discord sends no status for them.
- What's new, in the message after an update, showed each change cut after 110 characters, sometimes in the middle of a word or of a command: it now shows the whole first sentence of each change.

## [0.7.0] - 2026-12-12

Online alerts, reminders, mod health, your own messages in the logger, and choosing your Discord versions.

### Added
- **Online alerts** (new mod, Privacy & alerts): a notification when someone you chose comes online, with the device (desktop, mobile, web). Choose people with right-click → Apps → cinder → **Online alerts**, or on the settings page. Someone back within 5 minutes is not announced again, nobody more than once every 10 minutes, and nothing while you are in Do not disturb (can be changed).
- **Reminders**: right-click a message → Apps → cinder → **Remind me**: in 1 hour, 3 hours, this evening, tomorrow morning, or when you type (`45m`, `1h30m`, `18:30`, `tomorrow 9:00`, `2026-12-24 10:00`). At that time a notification and a message only you see, in the chat you are in, bring the message back with a link to it. `/cinder reminders`, the panel and the settings page list them; they survive a restart.
- **Health** on the settings page: when each mod last did something, how often, and the errors caught. A mod that acts almost every day and stops is flagged ⚠️ (also in `/cinder menu`); when it stopped after an update of Discord, a notification says so. Bug reports include it.
- **Choose your Discord versions**: the installer asks for each Discord that uses Phoenix (Discord, PTB, Canary) instead of installing for all of them, and the settings page (**Discord** → **Discord versions**) adds or removes cinder for one of them later. A Discord found after the install is offered once.

### Changed
- The message logger now keeps **your own messages** too: the ones you delete stay in red, the ones you edit show their previous versions. Turn off **Keep my own messages too** in its options to go back (this option replaces `ignore_self`, which is no longer read).
- Editing a message that shows previous versions sends only your text: the grey lines are taken out before the edit leaves.
- Deleting again a message kept after its deletion forgets it (instead of Discord's “Unknown Message” error).

### Fixed
- A Discord set to the old app (not Phoenix) but with a Phoenix folder left from before was taken for Phoenix: cinder installed itself for it and opened that old Phoenix copy instead, so Discord PTB could stop working until cinder was uninstalled. cinder now reads which app Discord's launcher starts; such a Discord is not offered, and if one switches back to the old app after the install, cinder opens it normally (without mods) and says why.
- Right-click someone → Apps → cinder → **Write a ReviewDB review** answered “Unknown action” instead of opening the review window.
- The **owner crown** 👑 (and the timeout ⏳) followed the server owner into your DMs and other servers: they now go on the name shown in that server only.
- **Show hidden channels** showed nothing: Discord now sends most hidden channels with their name and permissions replaced (“obfuscated”), flagged so that Discord's apps leave them out. They are listed again, as “🔒 hidden”, in their category and place, also when they are created or changed later. Turning the mod off now removes them on the next connection, and channels are no longer locked by mistake when your roles in a server are not known yet.

## [0.6.0] - 2026-12-11

Safe mode, per-server settings, message filters, and the history on the settings page.

### Added
- **Safe mode**: when mods crash several times, or when Discord fails to load several times in a row, cinder pauses every mod and relays Discord's traffic unchanged. It can also be turned on by hand (**Pause all mods**, in the tray menu and on the settings page), and ends when the mods are turned back on or when cinder is updated.
- A crashing mod no longer breaks the event or request it was working on: the original is used instead.
- **Problems** section on the settings page: the recent log, and a report to copy into a GitHub issue (versions, mods on, recent log; never messages or tokens).
- **Go back to the previous version** from the settings page, after an update (Windows). Automatic updates are then turned off.
- Robustness tests: Discord events and API answers, with fields missing or of another type, go through every mod at once.
- **What's new in Discord**: after installing or updating cinder, the first chat you open gets a short message from cinder's app (only you see it), with what's new and a button to open the panel. It can be turned off.
- **Backup**: export every setting to a file, and import it back (settings page).
- **Beta versions**: turn on **Get beta versions** to also get pre-releases (`x.y.z-beta.n`).
- **Per-server settings**: turn a mod off in one server, channel or DM only, from `/cinder menu` → **Turn mods off here only**, or on the settings page. Works for the 18 mods that act on chats (message logger, alerts, spoilers, previews, DeArrow, silent typing, sending mods).
- **History on the settings page**: filter deleted or edited messages, load more than the first page, and export them as a readable page (HTML), a spreadsheet (CSV) or data (JSON).
- **Message filters**: your own rules for the messages you receive, `text => action` or `/regex/ => action`: hide, spoiler, notify, mark, or a text that replaces the match. Never applied to your own messages; the message logger keeps the original. Can be turned off per server.
- **Write ReviewDB reviews**: right-click someone → Apps → cinder → Write a ReviewDB review. The first time, cinder connects to ReviewDB with your Discord account (Discord authorizes ReviewDB's app, scope `identify`, like Vencord does); ReviewDB's key stays in `reviewdb-token.txt`, never in the settings or exports.
- Fake Nitro's “pretend to have Nitro” option now says it may unlock higher stream qualities (not tested).

### Fixed
- Mods could crash on unexpected data from Discord (a field of another type than usual), found by the new tests: Fake Nitro's picker, Experiments, Show hidden channels, the status mods, Reveal spoilers and the mods that change sent messages.
- With Anonymous file names on, a sent message without files could get an empty `attachments` field.

## [0.5.0] - 2026-12-11

41 new mods (48 in all), and buttons in Discord.

### Added
- **Buttons in Discord**: cinder adds its own app to Phoenix and answers it itself (nothing goes to Discord).
  - `/cinder menu` opens a panel to turn mods on or off by category, with quick actions.
  - `/cinder clear`, `readall`, `snipe`, `server`, `top`, `tags`, `invite`, `spotify`, `activity`, `settings` and `help` do the rest.
  - Right-click a message → Apps → cinder: Forget its history, Translate, View raw, Show link previews.
  - Right-click a user → Apps → cinder: Set my nickname for them (in a small window), Server permissions.
- **Sending messages**: Send timestamps (`[18:30]`), Tags (`;;name`), Text replace, No reply ping, Unindent code, Anonymous file names, Fake Nitro (emojis and stickers as images). Messages with files now go through these mods and Clean links too.
- **Messages**: Hide blocked people, Show likely spam, Reveal spoilers, Message link previews, Fix missing replies and mentions.
- **People & profiles**:
  - names: Local nicknames, Show usernames, Owner crown, Timeout duration;
  - profiles show the voice channel and previous names;
  - themes and add-ons: No profile themes, Fake profile themes, USRBG banners, ReviewDB.
- **Status & activity**: Hide my activity, Custom activity, Do not disturb in game, Never idle, Music presence (Last.fm, ListenBrainz).
- **Privacy & alerts**: NoTrack (analytics and Sentry blocked), No promotions, and notifications for removals, new logins, keywords and ghost pings.
- **Extras**:
  - Translate, Original images, Always animate, New server settings, Voice narrator, DeArrow;
  - Show hidden channels and Experiments, off by default and warned about.
- **Settings page**:
  - mods grouped by category, with a search box;
  - a search over the deleted and edited messages cinder kept.
- **Tray menu**: one submenu per category.

### Fixed
- Answers of the cinder app no longer show twice (Phoenix's "is thinking…" message is replaced).
- Server details (name, owner, roles, emojis) are known even though Phoenix only gets the changes of its cached servers at login: cinder keeps its own cache and completes it from Discord's API in the background. The owner crown, permissions, Fake Nitro and `/cinder server` (now a card with members, boosts and more) rely on it.
- Show hidden channels asks Discord for full servers at login, otherwise there was nothing to reveal.

### Changed
- Every mod comes from one catalog: the settings page, the tray menu, the panel in Discord and `!cinder on|off` show the same list.
- Mods that use an outside service (Music presence, Translate, DeArrow, USRBG, ReviewDB) say so in the settings and, except Translate, are off by default.

## [0.4.0] - 2026-12-11

cinder now tells you about new versions and, on Windows, installs them by itself.

### Added
- **Updates**: cinder checks GitHub for a new version a few seconds after it starts, then every 6 hours, and tells you with a notification.
  - On Windows it downloads the new version in the background and keeps it only if it matches the release's SHA-256 and starts correctly.
  - It installs it when Discord is closed or when cinder starts (usually at login). Discord stays open and reconnects by itself.
  - To install right away: **Update now** in the cinder menu, the **Updates** section of the settings page, or `!cinder update`. `!cinder version` shows the version.
  - The check and the automatic install can be turned off in the settings. On macOS cinder only tells you about new versions.

### Changed
- When it is asked to exit (update), cinder now removes its tray icon first instead of leaving a ghost icon.
- Running a newer `cinder.exe` by hand records the new version in the install state.

## [0.3.0] - 2026-12-11

cinder is now open source, with a settings page, three new mods and Discord PTB, Canary and macOS (experimental) support.

### Added
- **Settings page**: **Settings…** in the cinder menu, or `!cinder settings`, opens every mod and every option in your browser (served by cinder on 127.0.0.1, protected by a token). Changes apply right away, and the menu follows.
- `!cinder mods`, `!cinder on <mod>` and `!cinder off <mod>` turn mods on or off from Discord.
- **Quick forget**: reply 🗑️ (or `!cinder forget`) to a deleted or edited message to forget it at once. The reply is never sent to Discord; a 🗑️ reply to a normal message is sent as usual.
- **Clean links**: tracking parameters (`utm_*`, `fbclid`, YouTube and Spotify `si`…) are removed from the links you send or edit (`!cinder off links` to turn it off).
- **Ghost pings**: a deleted message that mentioned you (or `@everyone`) is flagged *👻 ghost ping: you were mentioned*.
- **Mutual groups**: groups beyond the first 10 are listed in a spoiler you click to show. `!cinder groups` (in a DM) or `!cinder groups @someone` lists every group DM you share with that person.
- **Discord PTB and Canary**: each Discord running Phoenix gets its own cinder (port, settings, history, tray icon, shortcuts and startup entry). The certificate and the attachment cache are shared. The installer sets up every Discord it finds; `--channel ptb` selects one from the command line.
- **macOS (experimental)**: universal binary with a menu bar icon, login keychain certificate and LaunchAgent at login. Not tried with Phoenix on a Mac yet.
- Releases list the SHA-256 of their files (`SHA256SUMS.txt`), and the release workflow can sign `cinder.exe` through SignPath Foundation once it is set up (see `docs/CODE_SIGNING.md`), so that SmartScreen and Smart App Control trust it.
- Website for GitHub Pages (`docs/index.html`), and an *official downloads* notice in the README against fake builds.

### Changed
- Deleted messages are shown in red text again by default (`deleted_style = "ansi"`). The card with a red bar is still available with `deleted_style = "embed"`.
- The watchdog that restarts Discord through cinder costs about 11 times less CPU: every second it only looks at the owners of windows (0.09 ms instead of 7 ms on a busy computer), and lists every process every 10 seconds.
- Gateway events are recompressed with faster settings (Phoenix is on the same computer) and no longer copied before being decompressed.
- Dependencies updated: tray-icon 0.26, zstd 0.14, webpki-roots 1.0, sysinfo 0.40, rcgen 0.14.

### Project
- cinder is open source under the Apache License 2.0, with a NOTICE file crediting its creator.
- Contribution rules: protected `main`, required review and CI on Windows and macOS, Conventional Commits PR titles (checked), issue templates, security policy, code of conduct, Dependabot. `CONTRIBUTING.md` explains them.
- Credits to Vencord, and how cinder was built (with Claude Code), in the README.

## [0.2.0] - 2026-12-11

### Added
- Tray icon with a menu to turn each mod on or off, forget the history, restart Discord, uninstall and quit.
- One-click install: copies cinder, installs the local certificate, starts with Windows and makes the Discord shortcuts open Discord through cinder. Uninstall restores everything.
- Watchdog: Discord Phoenix started without cinder is restarted through it.
- Deleted images are tinted red.
- `Release` workflow publishing `cinder.exe` on GitHub Releases.

### Changed
- Deleted messages are shown in a card with a red bar.
- The mutual groups list is capped at 10 groups.
- Everything (code, logs, menu, README) is in English.

## [0.1.0] - 2026-12-11

### Added
- Local proxy for Discord Phoenix, with a certificate authority limited to Discord domains.
- Message logger: previous versions of edited messages, deleted messages kept and inserted back in the history.
- Attachment cache so deleted attachments stay visible.
- Silent typing.
- Typing indicator in the DM list.
- Device indicators after names.
- Mutual group DMs in profiles.
- Forgetting the history with a 🗑️ reaction or `!cinder clear`.

[Unreleased]: https://github.com/serdeza01/cinder/compare/v0.7.0...HEAD
[0.7.0]: https://github.com/serdeza01/cinder/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/serdeza01/cinder/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/serdeza01/cinder/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/serdeza01/cinder/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/serdeza01/cinder/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/serdeza01/cinder/releases/tag/v0.2.0
[0.1.0]: https://github.com/serdeza01/cinder/commit/e8f8de5
