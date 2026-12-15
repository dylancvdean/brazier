# Bundled assets

## `silero_vad_v5.onnx`

Streaming Silero VAD v5 model used by the GPUI desktop client. It is the same
file bundled with the Electron renderer at
`apps/desktop/src/renderer/src/assets/silero_vad_v5.onnx`.

- Source: https://github.com/snakers4/silero-vad
- License: MIT (see `THIRD_PARTY_NOTICES.md` at the repository root)
- SHA-256: `2623a2953f6ff3d2c1e61740c6cdb7168133479b267dfef114a4a3cc5bdd788f`

The model runs locally in-process through ONNX Runtime via the `ort` crate.
Captured microphone audio is not sent anywhere for voice activity detection.
