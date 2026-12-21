# Releasing Brazier

For iOS TestFlight builds from `master`, see the
[mobile cloud build setup](../apps/mobile/README.md#testflight-with-xcode-cloud).
Mobile builds use Xcode Cloud and are independent of the desktop release tags below.

Release tags must match the root package, Cargo workspace and GPUI installer
versions. The workflow verifies the exact tagged commit and builds these packages.

- **Brazier.dmg** contains the Apple Silicon GPUI app and the verified daemon and safety helper. Apple Developer ID signing and notarization are mandatory.
- **latest-mac.yml** points existing Electron installations to **Brazier-<version>-arm64-mac.zip**, made from the same stapled GPUI app. Keep the bundle identifier `com.brazier.desktop` and Developer ID team unchanged. The GPUI Sparkle feed uses this same ZIP.
- **Brazier-appcast.xml** is the GPUI application’s Sparkle feed and is required for publication. It uses the workflow run number for the build and keeps beta releases on the beta channel.
- **Brazier.AppImage** contains the x86_64 GPUI client, daemon, safety helper and input guard.
- **latest-linux.yml** lets existing x86_64 Electron AppImages update to that GPUI AppImage. The Linux installer check verifies the generated feed against the packaged file before publication.
- **Brazier-Setup.exe** installs the x86_64 GPUI app, daemon and safety helper. Windows remains experimental.

Linux and Windows use electron-builder only to wrap a prepackaged directory.
The directory comes from `apps/gpui/stage.mjs` and contains Rust executables and
license files. The Arch source package installs the same binaries directly.
The installer metadata preserves the historical package name and application
ID so existing installations keep their identity.
Windows and AppImage GPUI builds verify the Ed25519 signature in `gpui.json.sig`
against the public key in `apps/gpui/update-key.txt`. The release workflow signs
`gpui.json` with the Sparkle signing key, binding the version to each package's
SHA-512 digest. After verification, **Install and restart** replaces the running
AppImage or runs NSIS against the existing Windows installation after exit.
Arch packages use the system package manager. Windows Electron installations
and older GPUI builds without in-place updates require a one-time manual migration.

After publishing, check the first public release containing `latest-mac.yml`
in the GitHub releases API (`?per_page=100`). The shipped Electron client uses
the first match, even if another version is marked latest. Verify the ZIP against
the manifest's base64 SHA-512 digest. For a manual Mac migration, quit Brazier
and replace the Electron app in Applications with the app from Brazier.dmg.
Both clients use `~/Library/Application Support/Brazier` for daemon data.
A push to master builds and smoke-tests unsigned Linux, macOS, and Windows packages on
the CI runners without invoking the release workflow. Windows remains experimental.

`PKGBUILD-appimage` installs the published AppImage, so its checksums exist only
after a release. Set its `pkgver` to the new version (`-` becomes `_`), then run
`updpkgsums PKGBUILD-appimage`. `pnpm version:bump` updates only `PKGBUILD`.

Build a local macOS candidate with `bash apps/gpui/bundle.sh release`. It uses
ad hoc signing. The release workflow separately signs and notarizes the app
and DMG. The installed-package probe starts a private daemon, runs the client
session worker, opens and removes a temporary agent session and checks shutdown.
It runs without a GPU and does not exercise window rendering or model inference.

All GPUI macOS release bundles include Sparkle. The bundle script defaults to the
production public key. CI supplies `SPARKLE_PUBLIC_KEY` from the repository variable
`MACOS_NATIVE_SPARKLE_PUBLIC_KEY`. Keep the default in sync with that variable.
The release step requires `SPARKLE_PRIVATE_KEY` from the secret
`MACOS_NATIVE_SPARKLE_PRIVATE_KEY` and verifies the archive signature against the
embedded public key before writing the appcast. Test installation and relaunch with two signed builds
and increasing build numbers.

## Release credentials

The `Release` workflow intentionally fails rather than produce an unsigned
macOS application. Configure these repository Action secrets before the first
tag:

- `MACOS_CERTIFICATE_P12` containing the base64-encoded Developer ID Application certificate and private key,
- `MACOS_CERTIFICATE_PASSWORD`,
- `APPLE_ID`, `APPLE_APP_SPECIFIC_PASSWORD`, and `APPLE_TEAM_ID` for notarization.
- `WINDOWS_CERTIFICATE_P12` and `WINDOWS_CERTIFICATE_PASSWORD` for the optional
  Windows Authenticode signature. Use a base64-encoded P12. Windows packaging always runs. Without either
  secret it produces an installer without Authenticode, which can
  trigger Windows publisher/SmartScreen warnings. Configuring either requires
  both, and signed builds enforce successful signing. The workflow verifies the signed payload before packaging.

GitHub's OIDC token signs each executable distribution, the macOS ZIP, the SPDX
SBOM, and `SHA512SUMS` with Sigstore; no Linux private signing key is stored in
GitHub. Published appcasts also get a Sigstore bundle. Verify the fixed-name AppImage (and its bundle) with:

```sh
cosign verify-blob \
  --bundle Brazier.AppImage.sigstore.json \
  --certificate-identity-regexp 'https://github.com/dylancvdean/brazier/.github/workflows/release.yml@refs/tags/v.*' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  Brazier.AppImage
```

The same command works with the matching bundle for the macOS DMG/ZIP, Windows
installer, SPDX SBOM, and `SHA512SUMS`. The certificate identity pins the
signature to this repository's tagged release workflow.

## Build reuse and caches

Every push to `master` warms the release Rust profiles for Linux, macOS and
Windows. Release jobs use matching shared cache keys and restore those trusted
branch caches; they do not rely on a previous tag's isolated cache. The first
run after a toolchain or dependency change can still be cold. Stale branch CI
runs are canceled when a newer commit is pushed.

Each platform job checks out the exact validated commit SHA (`needs.validate.outputs.commit`)
and builds its own release binaries directly from that commit. The macOS job
compiles the GPUI app, daemon, and safety helper in a single job with a macOS 14
deployment target before signing, notarizing, and smoke-testing the DMG.

Release verification reuses the `rust` and `qualification-contracts` jobs from a
`master` push of the **exact tagged commit**. It waits for those jobs
without waiting for optional platform tests or cache warming. Failed, canceled or
skipped required checks block publication. If no matching branch CI run exists,
the release runs its full standalone verification suite. The helper tests are
included in `npm run qualification:test`.

The Windows workspace test suite includes the AppContainer tests, so CI runs
those tests once rather than repeating the entire module in a second step.

## Optional voice qualification

Voice qualification is an optional hardware-regression workflow. It does not
block ordinary releases. To assess a particular commit, check it out on both
hosts listed in `qualification/beta-manifest.json`, run the in-app **Qualify
voice** protocol, and submit the two compact saved JSON objects:

```sh
gh workflow run beta-voice-qualification.yml \
  -f commit="$(git rev-parse HEAD)" \
  -f macos_result="$(jq -c . macos-apple-silicon.json)" \
  -f linux_result="$(jq -c . linux-nvidia-x64.json)"
```

The evidence workflow validates and retains a commit-named artifact for bug
investigation. It is intentionally independent of release publication.

## Beta channels

Use normal semver prerelease tags, such as `v0.3.0-beta.1`. The workflow marks
them as full GitHub releases so the README's `/releases/latest/download/` links
continue to resolve. Do not retag or replace a published version: issue a
higher version instead, so updater metadata and provenance stay immutable.
