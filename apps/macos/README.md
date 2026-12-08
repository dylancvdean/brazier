# Brazier Native for macOS

Brazier Native is a SwiftUI app for Apple Silicon running macOS 14 or later.
It installs alongside Electron as `Brazier Native.app` (`com.brazier.macos`).
Its app preferences, Keychain entries and update feed are separate.

## Build and run

From the repository root, with Xcode and the pinned Rust toolchain installed:

```sh
cargo build --release --locked -p brazierd
swift test --package-path apps/macos
bash apps/macos/scripts/bundle.sh
open 'apps/macos/dist/Brazier Native.app'
```

`BrazierKit` implements the daemon client, SSE decoder and wire models without
a UI dependency. The app executable is a separate SwiftPM target with
feature folders under `Sources/BrazierMac`. SwiftPM and the bundling script
are the project source of truth; there is no generated Xcode project to commit.
For an isolated local run, set `BRAZIER_DATA_DIR` in the app process environment.
For a debug bundle, pass `CONFIGURATION=debug` and set `BRAZIER_DAEMON_PATH`
to an absolute path to `target/debug/brazierd` when bundling.

## Local and remote

The apps share the default `~/Library/Application Support/Brazier` data
directory. Both need a build with data-directory locking; quit older
pre-lock builds first. The app that starts the daemon owns the child;
the other can reconnect if that app closes. The selected remote profile
and its credential are stored separately in the native app and Keychain.
Paste a pairing invitation or use an HTTPS origin and an API key. For direct
LAN HTTPS, the host requires hybrid post-quantum TLS; a macOS release without
that TLS capability needs an HTTPS reverse proxy with a trusted certificate.
See [remote daemon trust](../../docs/remote-access.md).

## Distribution

The release workflow signs a separate native DMG and ZIP with the existing
macOS Developer ID and notarization credentials. Sparkle uses the distinct
`BrazierNative-appcast.xml` release asset and the workflow's monotonically
increasing run number as its build version. The displayed release version
comes from `version.txt` and is updated by the repository version bump script.

Before the first updater-enabled release, generate a dedicated EdDSA key
with Sparkle's `generate_keys` tool. Store its public key as the repository
variable `MACOS_NATIVE_SPARKLE_PUBLIC_KEY` and export the private key to the
repository secret `MACOS_NATIVE_SPARKLE_PRIVATE_KEY`. Keep these keys distinct
from Electron's signing configuration and retain them for future releases.
With neither configured, CI can still publish signed, notarized installers;
automatic updates will be disabled until users install an updater-enabled build.
