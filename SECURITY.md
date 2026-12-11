# Security policy

cinder sits between Discord Phoenix and Discord's servers, with a local certificate authority. Security issues are taken seriously.

## Reporting a vulnerability

**Do not open a public issue.** Report it privately through [GitHub's private vulnerability reporting](https://github.com/serdeza01/cinder/security/advisories/new). You will get an answer within a few days, and you will be credited in the advisory once the fix is released (unless you prefer not to be).

Please include the cinder version, your operating system, and how to reproduce the issue.

## Supported versions

Only the latest release gets security fixes.

## What cinder promises

These are the properties that a vulnerability would break. If you find a way around one of them, please report it.

- **The local certificate authority only works for Discord domains.** It carries name constraints (RFC 5280) limiting it to `discord.com`, `discord.gg`, `discordapp.com` and `discordapp.net`. Its private key is generated on your computer, at install, and never leaves it.
- **Only Discord Phoenix goes through cinder.** cinder listens on `127.0.0.1` only, and Phoenix is started with `--proxy-server`. Nothing else on the system uses the proxy.
- **Nothing is sent anywhere except to Discord, to GitHub for updates, and to the service of a mod you use that says so.** Your token stays in memory and is only sent to Discord (`discord.com`, `ptb.discord.com` or `canary.discord.com`), like Phoenix does; some mods use it to call Discord's API for you (a friend invite, marking channels as read, loading a linked message). cinder has no telemetry. Mods that use another service say it in the settings: Translate (Google, only the message you translate), Music presence (Last.fm or ListenBrainz), DeArrow, USRBG and ReviewDB; all but Translate are off by default. Writing a ReviewDB review is only done when you ask for it: the first time, Discord authorizes ReviewDB's app on your account (scope `identify`), and the key ReviewDB gives back is kept in `reviewdb-token.txt` and only sent to ReviewDB. The update check asks `api.github.com` for the latest release of this repository (with **Get beta versions**, its recent releases). It sends nothing about you beyond what any web request carries: your IP address, and cinder's version in the `User-Agent`. It can be turned off in the settings.
- **Updates only come from this repository's releases.** cinder downloads `cinder.exe` over HTTPS from the latest release of `serdeza01/cinder`. It installs it only if it matches the `SHA256SUMS.txt` of that release and starts and reports the expected version. This protects against broken or tampered downloads. Publishing a release is restricted to maintainers, and releases will be code-signed (see [docs/CODE_SIGNING.md](docs/CODE_SIGNING.md)).
- **Nothing sensitive is logged.** Logs never contain message contents, tokens or request headers. What cinder keeps stays in its data folder: deleted and edited messages (`messages.sqlite`), images of deleted messages, your reminders with the start of the message (`reminders.json`), and how often each mod acted (`health.json`, mod names and counts only).
- **The settings page and the local control commands require a token.** cinder generates it at each start, writes it to `control.token` in its data folder and puts it in the address it opens in your browser. Websites cannot read it, and the page refuses requests whose `Host` is not `127.0.0.1` or `localhost` (DNS rebinding).
