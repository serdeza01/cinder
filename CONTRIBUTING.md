# Contributing to cinder

Thanks for your interest! cinder is open source under the [Apache License 2.0](LICENSE). This document explains how the repository works. The rules are few, but they apply to everyone, maintainers included.

## The rules

1. **Nothing is pushed to `main` directly.** Every change, however small, goes through a pull request.
2. **One pull request = one change.** A fix, a feature or a refactor, not all three. Small pull requests get reviewed faster.
3. **CI must be green**: format, clippy with warnings as errors, tests, and the Windows and macOS builds.
4. **A maintainer must approve** the pull request (see [CODEOWNERS](.github/CODEOWNERS)). A new push dismisses earlier approvals, and every review conversation must be resolved before merging.
5. **The branch must be up to date with `main`** before it is merged.
6. **The title follows [Conventional Commits](https://www.conventionalcommits.org/)**, because it becomes the title of the merge commit: `feat: …`, `fix: …`, `perf: …`, `refactor: …`, `docs: …`, `test: …`, `ci: …`, `chore: …`. A check enforces it.
7. **Privacy first.** cinder never sends anything anywhere except to Discord, and never logs message contents, tokens or request headers. A pull request that breaks this is not merged.
8. **Only your own client.** Mods change what *you* see and what *your* client sends. Automating actions on Discord's servers (self-bots, mass actions, spam) is out of scope.

These rules are enforced by GitHub: `main` can only change through a pull request that meets them, it cannot be force-pushed or deleted, and release tags can only be created by maintainers.

## Workflow

1. **Discuss first** for anything bigger than a small fix: open an [issue](../../issues/new/choose) or a [discussion](../../discussions), so that nobody spends time on a change that will not be accepted.
2. **Fork** the repository (maintainers can push branches to it directly), then create a branch from `main`, named after the kind of change:
   - `feat/<short-name>` for a new feature
   - `fix/<short-name>` for a bug fix
   - `perf/`, `refactor/`, `docs/`, `test/`, `ci/` or `chore/<short-name>` for the rest
3. **Commit** with Conventional Commits messages. Several small commits are welcome: they are kept in the history.
4. **Open a pull request** against `main` and fill in the template. Mark it as a draft while it is not ready.
5. **Review**: a maintainer reviews the code. Answer the comments with new commits rather than force-pushes, so that the review stays readable.
6. **Merge**: once approved and green, a maintainer merges it with a merge commit. The branch is then deleted automatically.

The history of `main` is a list of merged pull requests, one per change, and each one keeps its own commits.

## What reviewers check

- The change does what the pull request says, and nothing else.
- It is tested: unit tests for the logic, and a manual test with Discord Phoenix for anything visible (say which version and channel in the pull request).
- It does not slow Discord down: gateway events are on Discord's hot path, so avoid parsing, copying or locking more than needed.
- It handles Discord changing its API: unknown fields and shapes must be ignored, never crash cinder or break Discord.
- New options have a sensible default, a line in the tray menu or the settings page when users need them, and an entry in the README.
- `CHANGELOG.md` has an entry under `Unreleased`.

## Releases

Versions follow [Semantic Versioning](https://semver.org/).

1. A `chore/release-x.y.z` pull request bumps the version in `Cargo.toml` and moves the `Unreleased` entries of [CHANGELOG.md](CHANGELOG.md) under the new version.
2. Once merged, a maintainer tags the merge commit `vx.y.z` and pushes the tag.
3. The `Release` workflow builds the Windows and macOS binaries and publishes them on the [Releases](../../releases) page, with notes generated from the merged pull requests.

Installed copies update themselves from the latest release (`src/update.rs`), so:

- keep the asset names `cinder.exe` and `SHA256SUMS.txt`;
- publish a build you are not sure of as a *beta*: bump `Cargo.toml` to `x.y.z-beta.n` (or `-alpha.n`, `-rc.n`) and tag `vx.y.z-beta.n`, exactly the same version. The `Release` workflow marks tags with a `-` as pre-releases, which only reach people who turned on **Get beta versions**;
- keep the hidden `resume` command and `--wait-port` flag working: an older cinder starts the new one with them.

## Development

Requirements: [Rust](https://rustup.rs) (stable). On Windows, also the Visual Studio C++ Build Tools. On macOS, the Xcode command line tools.

```sh
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

Run a development build with detailed logs (written to `%APPDATA%\cinder\cinder.log` on Windows, `~/Library/Application Support/cinder/cinder.log` on macOS):

```sh
./target/release/cinder run -v
```

`run -v` logs the routes and gateway events cinder sees, and the shape of some events (field names and types, never their values). Never add logs that print message contents, tokens or request headers.

> **Windows and Smart App Control.** Smart App Control blocks unsigned programs, including the ones Cargo builds (build scripts, tests): it must be off to build cinder on Windows.

## Code layout

| Path | Role |
| --- | --- |
| `src/proxy.rs` | Local CONNECT proxy: intercepts Discord domains, tunnels everything else |
| `src/ca.rs` | Local certificate authority, name-constrained to Discord domains |
| `src/gateway.rs`, `src/codec.rs` | Gateway WebSocket relay, zstd/zlib stream compression |
| `src/http_hooks.rs` | API and CDN requests: routes changed by the mods |
| `src/plugins/` | The mods (message logger, typing, device indicators, mutual groups, commands) |
| `src/store.rs`, `src/cdn_cache.rs` | Local storage: message history and attachment cache |
| `src/launcher.rs` | Finds and starts Discord Phoenix through cinder, watchdog |
| `src/install/` | Install and uninstall, per platform (`windows.rs`, `macos.rs`) |
| `src/tray.rs`, `src/ui.rs` | Tray / menu bar icon, dialogs, notifications |
| `src/settings/` | Settings page (served on the proxy port) and the commands other cinder processes send |
| `src/update.rs` | Update check, verified download and self-install |

## License of contributions

By opening a pull request, you agree that your contribution is licensed under the [Apache License 2.0](LICENSE), like the rest of cinder (section 5 of the license). Keep the [NOTICE](NOTICE) file as it is; you are credited in the history and in the release notes.
