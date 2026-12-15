# Audit closure matrix (2026-12-15)

Source audit: `Morfin-AMD-Calisma-Notlari.md` (vodka / vodka-rdna / Whiskey=Tequila / Morfin).
This file is the living closure view; the original notes remain historical evidence.

## Code status

| Item | Status | Morfin implementation / note |
|---|---|---|
| P0-1 build probe | Done | False positive; workspace builds. |
| P0-2 release integrity | Done | Release shader-pack manifest and packaging checks. |
| P0-3 third-party licenses | Done | Opus/libdeflate/license files packaged and checked. |
| P0-4 security hygiene | Done | Path/DLL containment, explicit `dxil.dll`, signature checks, Reflex off without NVIDIA; Tauri-only updater surface N/A. |
| P0-5 test/CI | Partial | Local Runtime/GPU tests pass; `.github/workflows/ci.yml` added for format/check/portable tests/packaging. Four hardware/fixture/NVIDIA ignored tests remain outside hosted CI; see TODO. |
| P0-6 v0.7.3 core | Done | Ported vendor-free/AMD deltas; NVIDIA-only DLSS5 NR/openNR remains NVIDIA owner. |
| P1-1..P1-11, P1-13 | Done | 19 AMD commits, FSR proxy/HUDless/Anti-Lag 2/pins/pacing/4K UI/knobs/reflection/shaders ported. |
| P1-12 FSR FG 3x/4x | Skipped (capability) | FidelityFX frame generation emits one intermediate frame; `FSR_MOST = 1`. Runtime clamps 3x/4x to 2x. Launcher offers 3x/4x for DLSS/XeSS and clamps FSR. |
| P2-1..P2-7 | Done | Shader guards/heap/RDNA reflection/RT shadow/mip bias/RCAS/shader pack in main. |
| P3-1..P3-10 | Done | Vendor-free performance/stability ports in main. |
| P4-1 | Done | Launcher runtime paths, diagnostics, Flu (AMD)/Morvay (NVIDIA) auto-default. |
| P4-2 | Partial | Functional native launcher options (3x/4x, FSR clamp, diagnostics, profile auto-selection). Tauri visual/layout parity intentionally not ported. |
| P4-3 12 locale/i18n | Skipped | Native C++ launcher is English-only; Tauri locale tree intentionally out of scope without UI redesign. |
| P4-4 | Done | Native GPU/driver diagnostics, runtime file check, release file list. |
| P4-5 | Partial | Morfin-side pins/signatures/workflow checks done; upstream Tequila/vodka-rdna repo hygiene intentionally untouched. |
| P5 NVIDIA-only (N-1..N-11) | Skipped | Owner scope: DLSS5 NR, FrameWarp v2, Aftermath/nvprofile, MFG, etc. |
| v0.7.4/v0.7.5 vendor-free/AMD | Done | Wave 1+2, audio/APU/DirectStorage, XMA SIMD, replay thunk, subrender LPT, Rain Fix, launcher fixes. |
| v0.7.4/v0.7.5 NVIDIA-only | Skipped | Reflex 2 FrameWarp predictor/runtime installer and Tauri locale/UI changes. |

## Remaining TODO (manual / follow-up)

- [ ] RX 7800 XT soak and visual A/B: Flu profile, 1080p/1440p, FSR SR on/off, FG off/2x, Anti-Lag on/off, RDNA reflection optional; record FPS, 1% low, frame-time P95/P99, VRAM, crashes/device-removed logs.
- [ ] NVIDIA hardware validation (owner side).
- [ ] Linux `linux/tests/launcher.sh` under a real Linux/WSL distribution (Windows WSL stub only passed `bash -n`).
- [ ] Resolve packaged shadow fixture DXC provenance: requires exact DXC `1.8.2502.11` (local 1.10 emits 40704 bytes; official 1.8.2502.8 emits 40636 with a different digest). Do not weaken the test.
- [ ] Private `MORFIN_TEST_COMPUTE_CONTAINER` fixture for `pipeline::cache_hardware` and `pipeline::created::warp_preparation_keeps_drawn_history_without_opening_hardware` (currently ignored).
- [ ] `framewarp::field::tests::gpu_rotation_and_identity_match_reference` remains NVIDIA-only ignored.
- [ ] Optional: expose existing `hdr`, `reflex`, `anti_lag` runtime keys in a future launcher layout pass; currently available through F10/settings.ini without changing the launcher design.
