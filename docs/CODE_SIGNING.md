# Code signing policy

Windows checks who published a program before running it. **SmartScreen** warns about unsigned programs, and **Smart App Control** blocks them entirely. Signing `cinder.exe` lets people install cinder without turning these protections off.

## How cinder is signed

cinder applies to the [SignPath Foundation](https://signpath.org) program, which signs open-source projects for free. Once accepted, Windows releases carry:

> Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org).

- **What is signed:** only `cinder.exe` from the [Releases](../../../releases) page, built by the `Release` GitHub Actions workflow from a `v*` tag of this repository. Nothing built on someone's computer is ever signed.
- **How:** the workflow sends the build to SignPath, a maintainer approves the signing request, and the signed file is published with the release. The source of every signed release is the tagged commit, which went through a reviewed pull request with green CI (see [CONTRIBUTING.md](../CONTRIBUTING.md)).
- **Checksums:** every release lists the SHA-256 of its files in `SHA256SUMS.txt`.

## Team and roles

| Role | Who |
| --- | --- |
| Author, reviewer and approver of signing requests | [serdeza](https://github.com/serdeza01) |

Every member uses multi-factor authentication on GitHub and SignPath.

## Privacy

cinder proxies Discord Phoenix's own traffic and talks to Discord's servers on its behalf, as Phoenix itself does. Some mods call Discord's API for you: a friend invite, marking channels as read, loading a linked message or a server's details.

Other connections:
- **Updates:** cinder checks this repository's releases on GitHub. It can be turned off in the settings.
- **Optional mods:** a few use an outside service and say so in the settings: Translate (Google Translate, only the message you translate), Music presence (Last.fm or ListenBrainz), DeArrow, USRBG and ReviewDB. All but Translate are off by default.

cinder has no telemetry and sends nothing to its authors. Its local data (message history, attachment cache, settings) stays on your computer. See [SECURITY.md](../SECURITY.md).

## Setting it up (maintainers)

1. Apply at [signpath.org/apply](https://signpath.org/apply.html) with this repository.
2. Once accepted, in SignPath: create the project `cinder` with a signing policy `release-signing`, linked to this GitHub repository, and an artifact configuration that signs `cinder.exe` inside the uploaded ZIP.
3. In GitHub, *Settings → Secrets and variables → Actions*: add the variable `SIGNPATH_ORGANIZATION_ID` and the secret `SIGNPATH_API_TOKEN`.

The `Release` workflow then signs every new release. Until then, it publishes unsigned builds.
