# Contributing to cinder

Thanks for your interest! This document explains how the repository works, so that every change is easy to follow.

## Workflow

Every change, however small, goes through a pull request:

1. Create a branch from `main`, named after the kind of change:
   - `feat/<short-name>` for a new feature
   - `fix/<short-name>` for a bug fix
   - `docs/<short-name>`, `ci/<short-name>`, `chore/<short-name>`, `refactor/<short-name>`
2. Commit with [Conventional Commits](https://www.conventionalcommits.org/) messages: `feat: …`, `fix: …`, `docs: …`, `ci: …`, `chore: …`, `refactor: …`, `test: …`.
3. Open a pull request against `main`, filling in the template.
4. CI must pass (format, clippy with warnings as errors, tests, release build).
5. The pull request is merged with a merge commit, and its branch is deleted.

The history of `main` is therefore a list of merged pull requests, one per change.

## Releases

Versions follow [Semantic Versioning](https://semver.org/).

1. A `chore/release-x.y.z` pull request bumps the version in `Cargo.toml` and moves the `Unreleased` entries of [CHANGELOG.md](CHANGELOG.md) under the new version.
2. Once merged, the merge commit is tagged `vx.y.z` and the tag is pushed.
3. The `Release` workflow builds the binaries and publishes them on the [Releases](../../releases) page, with notes generated from the merged pull requests.

## Development

Requirements: Windows, [Rust](https://rustup.rs) (stable) and the Visual Studio C++ Build Tools.

```powershell
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

Run a development build with detailed logs (written to `%APPDATA%\cinder\cinder.log`):

```powershell
.\target\release\cinder.exe run -v
```

`run -v` logs the routes and gateway events cinder sees, and the shape of some events (field names and types, never their values). Never add logs that print message contents, tokens or request headers.

## Code layout

| Path | Role |
| --- | --- |
| `src/proxy.rs` | Local CONNECT proxy: intercepts Discord domains, tunnels everything else |
| `src/ca.rs` | Local certificate authority, name-constrained to Discord domains |
| `src/gateway.rs`, `src/codec.rs` | Gateway WebSocket relay, zstd/zlib stream compression |
| `src/http_hooks.rs` | API and CDN requests: routes changed by the mods |
| `src/plugins/` | The mods (message logger, typing, device indicators, mutual groups, commands) |
| `src/store.rs`, `src/cdn_cache.rs` | Local storage: message history and attachment cache |
| `src/launcher.rs` | Starts Discord Phoenix through cinder, watchdog |
| `src/install.rs`, `src/tray.rs`, `src/ui.rs` | Install/uninstall, tray menu, dialogs |
