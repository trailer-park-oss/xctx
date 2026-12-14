# Releasing xctx as a signed, notarized DMG

`mise run dmg` builds `xctx.app`, packs it into `xctx.dmg`, and signs and notarizes it when told how.

## One-time setup

1. **Certificate.** An Apple Developer Program membership is needed. In the developer portal
   (Certificates, Identifiers & Profiles) create a **Developer ID Application** certificate from a certificate signing
   request, download the `.cer`, and double-click it so it lands in the login keychain next to its private key.
   `security find-identity -v -p codesigning` must then list a `Developer ID Application: <name> (<team id>)` identity.
   An `Apple Development` identity cannot sign for distribution outside the Mac App Store.
2. **Notary credentials.** Store them once in the keychain under a profile name:

   ```sh
   xcrun notarytool store-credentials xctx-notary \
     --apple-id <apple id> --team-id <team id> --password <app-specific password>
   ```

   The app-specific password is made at appleid.apple.com under Sign-In and Security.

## Releases from GitHub Actions

`.github/workflows/release.yml` builds the same signed, notarized dmg on a `macos-15` runner when a `v*` tag is
pushed (`git tag v0.1.0 && git push origin v0.1.0`) and attaches it to a GitHub release. A manual run
(`gh workflow run release.yml`) with no `tag` input builds the dmg and keeps it as a workflow artifact only.

It reads five repository secrets:

| Secret | Contents |
|---|---|
| `DEVELOPER_ID_P12_BASE64` | the Developer ID Application certificate and its private key, as a base64-encoded `.p12` |
| `P12_PASSWORD` | the `.p12` export password |
| `NOTARY_APPLE_ID` | the Apple ID that owns the app-specific password |
| `NOTARY_TEAM_ID` | the Developer team id |
| `NOTARY_PASSWORD` | an app-specific password for that Apple ID |

The job imports the certificate into a temporary keychain, stores the notary profile there, runs `mise run dmg`, and
deletes the keychain afterwards. Secrets never reach pull requests, because the workflow does not run on them.

To rotate the notary password, see [below](#rotating-the-notary-password).

## Each release

```sh
XCTX_SIGN_IDENTITY="Developer ID Application: <name> (<team id>)" \
XCTX_NOTARY_PROFILE=xctx-notary \
mise run dmg
```

- Without `XCTX_SIGN_IDENTITY`, the app is signed ad hoc and the dmg is unsigned (local use only).
- Without `XCTX_NOTARY_PROFILE`, the dmg is signed but not notarized, so Gatekeeper still warns on other Macs.
- `mise run bundle` takes the same `XCTX_SIGN_IDENTITY` and signs the app with the hardened runtime and a secure
  timestamp, as notarization requires.

## Rotating the notary password

The app-specific password lives in two places: your keychain (the `xctx-notary` profile, used by `mise run dmg`) and
the `NOTARY_PASSWORD` GitHub secret (used by the workflow). To replace it, for example after it leaked:

1. At account.apple.com, under Sign-In and Security, open App-Specific Passwords, revoke the old one, and generate a
   new one.
2. Update the local profile:

   ```sh
   xcrun notarytool store-credentials xctx-notary \
     --apple-id <apple id> --team-id Y84ZTKZF4B --password <new app-specific password>
   ```

3. Update the GitHub secret (the command prompts for the value, so it stays out of your shell history):

   ```sh
   gh secret set NOTARY_PASSWORD -R trailer-park-oss/xctx
   ```

4. Check that both work:

   ```sh
   xcrun notarytool history --keychain-profile xctx-notary
   gh workflow run release.yml -R trailer-park-oss/xctx
   ```

## Bundled command-line tools

`xctx.app` carries fzf, starship, zoxide, lsd, bat, delta and lazygit (Apple silicon builds), so the terminal setup
works on a Mac with no Homebrew. They are listed with pinned URLs and SHA-256 hashes in `shell/tools.txt`;
`mise run tools` downloads them into `shell/bin` (git ignores them), with their licences in `shell/licenses`, and
`mise run bundle` runs it first. The bundle step signs each program with the same identity and hardened runtime as
the app, which notarization requires.

To update a tool, change its URL and hash in `shell/tools.txt`; GitHub shows each release asset's SHA-256. Only
permissively licensed tools belong there (no GPL).

The coding agent, [xctx-harness](https://github.com/trailer-park-oss/xctx-harness), ships the same way but is
built from source, always from the newest commit on its `main`: `mise run harness` checks it out into
`target/xctx-harness`, builds it, and installs `shell/bin/harness` (skipped when that build is already from the
newest commit; offline, the last build is kept). `mise run bundle` runs it first. Every xctx terminal then has
`harness` on its PATH, with Tab completion for its commands and options (`xctx-tools`). It starts without
credentials; `/login` or `/key` in the chat signs in. `crates/xctx-term/tests/harness.rs` runs the built harness
in xctx's terminal emulator.

## App icon

The icon is drawn in `macos/xctx.svg`, the x of xctx made of two crossing leaves on a sunrise tile. `mise run icon`
renders it into `macos/xctx.icns`; commit both. `mise run bundle` copies the `.icns` into the app, `mise run dmg` makes it the
mounted volume's icon, and the app draws the SVG itself on its empty window (`crates/xctx/src/logo.rs`).
