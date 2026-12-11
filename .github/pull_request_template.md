<!--
Thanks for contributing! The title must follow Conventional Commits (feat: …, fix: …):
it becomes the title of the merge commit. One pull request = one change.
-->

## What

<!-- What does this pull request change? Link the issue: "Closes #123". -->

## Why

<!-- The problem it solves, or the feature it adds. -->

## How it was tested

<!-- Unit tests, and for anything visible a manual test with Discord Phoenix: which version, which channel (Stable, PTB, Canary), which OS. Screenshots welcome (blur other people's messages). -->

## Checklist

- [ ] `cargo fmt --all`, `cargo clippy --all-targets -- -D warnings` and `cargo test` pass
- [ ] `CHANGELOG.md` updated under `Unreleased`
- [ ] README updated if users see the change (new mod, new option, new command)
- [ ] No log prints message contents, tokens or request headers
- [ ] Nothing is sent anywhere except to Discord
- [ ] Gateway hot path stays cheap (no extra JSON parsing, copies or locks for events the change does not touch)
