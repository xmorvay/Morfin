# Morfin

## Unreleased

- Added the Flu (AMD) preset, FSR frame generation and Radeon shader fixes; the launcher auto-selects Flu on AMD and Morvay on NVIDIA unless a profile was saved.
- Fixed FSR frame generation's AMD swap-chain proxy on AMD by releasing the layer's extra swap-chain reference before wrapping, avoiding a white screen from `Access is denied`.
- Native launcher exposes 3x/4x frame generation for DLSS and XeSS; FSR is clamped to its 2x limit, with format/check/portable-test/packaging CI on Windows.
- Recover incomplete texture chains on a full read and reuse spare upload buffers for up to a minute.
- Preserve the Series S tree setting and validate bundled profiles before installation.
- Rotate missing texture checks so a busy area cannot block later textures indefinitely.
- Distribute texture reads across up to four workers and scale the default file staging budget with system memory.
- Refresh persistent descriptors after direct writes and reuse the DLSS presentation queue.

## 0.8.2 - Morfin for Windows (2026-12-15)

- Direct runtime launches now prefer the launcher's keyboard layout over legacy bindings.
- Turkish dialogue translation is opt-in under File locations.
- Updated Discord artwork handling and reset frame generation history on abrupt camera rolls and aspect changes.
- Refined shadow and lighting handling, added the Morvay Ultra profile and reduced allocations during draw preparation.

## 0.8.1 - Morfin for Windows (2026-12-14)

- Updated the Windows runtime and replacement shaders using [upstream 0.7.1](UPSTREAM-CHANGELOG.md).
- Play prepares the shader cache automatically on first launch.
- Added Fast and Balanced alongside Compile all in Settings → Recompile.
- Includes fixes for particle rendering, water reflections, streaming memory, F10 input recovery and Radeon startup.
- Keep your cache. CPU translations refresh once, and compatible driver pipelines can be reused.

## 0.8.0 - Morfin for Windows (2026-12-14)

- Discord switches from Morfin to Grand Theft Auto VI during gameplay, including with older launcher profiles.
- Build progress uses green [+] markers and purple warnings.
- The loading logo lights up earlier with a moving silver highlight.
- `cargo xtask build` packages the Windows launcher and runtime in MorfinVI, including from a source ZIP.

- The runtime now builds the shader translator fingerprint at compile time. The first launch after upgrading may rebuild cached shaders.
- Ultrawide settings now use the Morfin name.

## 0.7.0 - Morfin for Windows (2026-12-13)

Independent Windows build with TR-Q controls, Turkish text, Spotify radio, local presence and the Morfin launcher.

[Earlier upstream history](UPSTREAM-CHANGELOG.md) · [Credits](CREDITS.md)
