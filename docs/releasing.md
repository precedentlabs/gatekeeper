# Releasing

Pushing a tag `vX.Y.Z` triggers the release (`.github/workflows/release.yml`). The version is written
once, in `[workspace.package]` of the root `Cargo.toml`; `scripts/release.sh` changes it.

## Release steps

You need push access. `CHANGELOG.md` follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/);
the changes since the last release stand under `[Unreleased]` (rules in `AGENTS.md`).

1. Check out `main`, clean and equal to `origin/main`, with CI green on GitHub. If dependencies
   changed since the last release, first regenerate `THIRD-PARTY-LICENSES.md` (its command is in
   `AGENTS.md`) and merge it: the release only checks that the file exists.
2. Choose the version: fixes only make a patch version, anything new a minor one, a breaking change a
   minor one before 1.0 and a major one after. Run `scripts/release.sh X.Y.Z` (on Windows in Git
   Bash). It turns `[Unreleased]` into the section of this version and opens a new, empty one. A
   version with a suffix such as `0.2.0-rc.1` becomes a pre-release: `[Unreleased]` stays as it is and
   serves as its notes.
3. Read the section once more. To change its wording, edit it, then
   `git commit --amend --no-edit CHANGELOG.md` and `git tag -fa vX.Y.Z -m "GateKeeper X.Y.Z"`.
   To drop the release, `git tag -d vX.Y.Z && git reset --keep HEAD~1`.
4. Push branch and tag together, with the command the script printed. If the push is refused because
   `main` moved, drop the release as in step 3, update `main` and run the script again; never rebase
   or merge the release commit, its tag would stay behind.
5. Watch the `Release` run. The release appears on GitHub once every job passed.

If a job fails for a reason that passes (a download, a runner, Apple's notary service), choose
"Re-run failed jobs". If the tagged commit itself is wrong, fix it on `main` and release the next
version: tags `v*` cannot be moved or deleted. Before that, move the entries of the
version that was not published back under `[Unreleased]`, remove its heading and add what the new
version corrects. After a failed pre-release the entries are still there.

**Trial run:** `gh workflow run release.yml` (or "Run workflow" on the Actions page) builds every
file and publishes nothing. The files are artifacts of the run. A release, unlike a trial run, needs
`THIRD-PARTY-LICENSES.md` on `main`: the script and the workflow refuse without it.

## Signing the desktop app

Without the code-signing values below the build succeeds, the files are unsigned and the release notes say so. In-app updater signing (`TAURI_SIGNING_PRIVATE_KEY`) is required on tag pushes as described below.
They belong to the environment `release` (Settings, Environments), which only the job that builds the
installers and the one that publishes use: `gh secret set NAME --env release`,
`gh variable set NAME --env release`. A required reviewer on the environment holds a release back
until it is approved. If the environment is limited to some branches and tags, allow `v*` and, for
trial runs, `main`. A trial run never gets the secrets, so signing is first used by a tag: try new
values with a pre-release. The server and CLI files are never code-signed.

### Windows: Azure Artifact Signing

Certificate authorities no longer hand out code signing keys as files, so the key stays in
[Azure Artifact Signing](https://learn.microsoft.com/en-us/azure/artifact-signing/quickstart)
(formerly Trusted Signing). In Azure: create an Artifact Signing account, have the company's identity
validated, create a "Public Trust" certificate profile, register an app in Microsoft Entra ID, give it
a client secret and the role "Artifact Signing Certificate Profile Signer" on the account.

| Secret | Value |
|---|---|
| `AZURE_TENANT_ID` | "Directory (tenant) ID" of the app registration |
| `AZURE_CLIENT_ID` | "Application (client) ID" of the app registration |
| `AZURE_CLIENT_SECRET` | the value of its client secret; it expires, note the date |

| Variable | Value |
|---|---|
| `AZURE_SIGNING_ENDPOINT` | endpoint of the account's region, for example `https://weu.codesigning.azure.net` |
| `AZURE_SIGNING_ACCOUNT` | name of the Artifact Signing account |
| `AZURE_SIGNING_PROFILE` | name of the certificate profile |

`AZURE_CLIENT_ID` switches signing on; the other five must then be set too.

### macOS: Developer ID and notarisation

You need a membership of the [Apple Developer Program](https://developer.apple.com/programs/).

| Secret | Value |
|---|---|
| `APPLE_CERTIFICATE` | a "Developer ID Application" certificate with its private key, exported from Keychain Access as `.p12`, then base64: `openssl base64 -A -in certificate.p12`. Only the Account Holder can [create it](https://developer.apple.com/account/resources/certificates/list) |
| `APPLE_CERTIFICATE_PASSWORD` | the password chosen for the export |
| `APPLE_API_ISSUER` | "Issuer ID" on App Store Connect, [Users and Access, Integrations](https://appstoreconnect.apple.com/access/integrations/api) |
| `APPLE_API_KEY` | "Key ID" of a team key with the role "Developer" created there |
| `APPLE_API_KEY_P8` | the whole text of the key file `AuthKey_<Key ID>.p8`; it can be downloaded once |

`APPLE_CERTIFICATE` switches signing on, `APPLE_API_KEY` notarisation. Without a certificate the app
gets an ad-hoc signature.

### In-app updater signing

The desktop app verifies updates against the minisign public key embedded in
`ui/desktop/src-tauri/tauri.conf.json` (`plugins.updater.pubkey`).

| Secret | Value |
|---|---|
| `TAURI_SIGNING_PRIVATE_KEY` | Minisign private key matching `plugins.updater.pubkey` (required on tag pushes) |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | Passphrase for the key, if encrypted |

On a tag push the `package` job fails fast if `TAURI_SIGNING_PRIVATE_KEY` is unset, enables
`createUpdaterArtifacts` via a temporary config overlay, and `release` assembles `latest.json`.
Manual trial runs (`workflow_dispatch`) omit both secrets and skip `.sig` files, `.app.tar.gz`
archives and `latest.json`. Keep an offline backup of the private key and never rotate it lightly:
losing or replacing it strands already-installed copies, which refuse signatures from any other key.
