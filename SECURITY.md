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
- **Nothing is sent anywhere except to Discord.** Your token stays in memory and is only sent to `discord.com`, like Phoenix does. cinder has no telemetry and no update check.
- **Nothing sensitive is logged.** Logs never contain message contents, tokens or request headers.
- **The settings page and the local control commands require a token.** cinder generates it at each start, writes it to `control.token` in its data folder and puts it in the address it opens in your browser. Websites cannot read it, and the page refuses requests whose `Host` is not `127.0.0.1` or `localhost` (DNS rebinding).
