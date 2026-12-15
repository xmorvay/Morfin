Source history and licenses
===========================

Morfin is independently maintained. Changes from upstream are reviewed and ported manually.

- **Runtime** — [skuza-oss/vodka](https://github.com/skuza-oss/vodka/tree/0585b4086b34ce767e0e2e16274ddab240ceba9a) v0.7.1, adapted for Morfin from b419376 onward, licensed under [GPL-3.0-or-later](../LICENSE).
- **GPU, shader translation, streaming and input updates** — [upstream v0.7.2](https://github.com/skuza-oss/vodka/tree/eeb86aeed707beb080e1be68b2aec411ac8d9cbd), adapted for Morfin on 2026-12-14. See the [contributor acknowledgements](https://github.com/skuza-oss/vodka/blob/v0.7.2/CHANGELOG.md).
- **NVIDIA shadow tiles and constant buffer refresh** — adapted from [upstream v0.7.3](https://github.com/skuza-oss/vodka/releases/tag/v0.7.3). Thanks to PandaChanMan for isolating the depth pass.
- **Streaming and scheduling** — adapted from [descriptor updates](https://github.com/skuza-oss/vodka/commit/24c529af), [writer contention](https://github.com/skuza-oss/vodka/commit/4d323f03), [submission sizing](https://github.com/skuza-oss/vodka/commit/3ab56a90), [presentation queue reuse](https://github.com/skuza-oss/vodka/commit/a99e7d95) and [RDNA texture scheduling](https://github.com/VGLALALA/vodka-rdna/commit/ff63505b).
- **Radio integration** — adapted from [fxceless/bbc-mods](https://github.com/fxceless/bbc-mods/tree/bb8d1a4a60ab6babcc72fe759110e43e4cb70560) under GPL-3.0-or-later.
- **Turkish dictionaries** — [emretascii/gta6-tr-yama](https://github.com/emretascii/gta6-tr-yama/tree/500850c5b3d6972347fb7db2353d6244acf27fb3), distributed under the [MIT license](../subtitles/native/LICENSE).

Additional GPU contributions from [CGBJ/VIctory](https://github.com/CGBJ/VIctory) via TokyoMkt and hodenbaer. See the [upstream credits](UPSTREAM-CHANGELOG.md).

## Native launcher

The Windows launcher uses [Dear ImGui](../launcher/native/licenses/imgui-LICENSE.txt) and [JSON for Modern C++](../launcher/native/licenses/json-LICENSE.txt) under the MIT license

[Mona Sans](../launcher/native/f/monasans-OFL.txt) and [Oswald](../launcher/native/f/oswald-OFL.txt) use the SIL Open Font License

The opening sequence is rendered in HLSL and uses audio from the supplied Saturn UI showcase

Runtime components downloaded by `scripts/get-runtimes.ps1` keep their publisher licenses beside the binaries: the AMD FidelityFX SDK (`bin/fsr/LICENSE.md`), the Microsoft Direct3D 12 Agility SDK (`bin/D3D12/LICENSE.txt` and `LICENSE-CODE.txt`), and SDL3 (`bin/sdl3-license.txt`).

## Upstream notices

The following credits are preserved from the Vodka README.


VODKA is licensed under **GPL-3.0-or-later**. Third-party source retains its upstream notices. Publish each binary release alongside equivalent access to the complete corresponding source for that exact build at no additional charge, including its build scripts, shader sources, and launcher sources when applicable. See [LICENSE](../LICENSE) and [GPLv3 section 6](https://www.gnu.org/licenses/gpl-3.0.html#section6).

- **VIctory**, by Marvisak and contributors, provides the original Xbox Series compatibility layer. [VIctory](https://github.com/Marvisak/VIctory).
- **XCL**, by ivall and contributors, served as a reference for title behavior. The resulting fixes were written in VIctory's code. [XCL](https://github.com/ivall/xcl).
- **Darner**, by TrustNo1 and contributors, provided mouse and keyboard bindings, 1:1 mouse look, map and menu hooks, and post-processing shader/hook strips (`depth_of_field`, `vignette`, `aim_vignette`, `dark_edges`, originally by way of VIda and ZiZc3's VI-Patch) ported from `v2026.12.04.01`. Darner also provided the benchmark baseline. [Darner](https://git.gtahub.st/TrustNo1/Darner).
- **larp (CNF build)** and its contributors provided the direct source base for this fork. [CNF-larp-GTA-6](https://github.com/roystonfernz21/CNF-larp-GTA-6).
- **Community Enhanced larp** (`gamingwithhomie/larp`) and its contributors provided several ported correctness, stability, performance, and screen-effect toggles (save recovery, indirect-record validation, BC7 dictionary decoding, GPU buffer sync/readback, `Wait32BitValueX` mask, Chapter 1 hang fix, upload deduplication, VRAM/RT/query optimizations, and PR #591 screen-effect wiring). [gamingwithhomie/larp](https://github.com/gamingwithhomie/larp).
- **VI-Ultrawide**, by outcome, provides ultrawide and any-resolution support with a scaled HUD (v0.1.9, built in as `crates/larp-ultrawide`). [outcome/VI-Ultrawide](https://github.com/outcome/VI-Ultrawide).
- **Universal MFG-Unlocker** (`dashdogy/MFG-Unlocker`), downloaded on demand with pinned SHA-256 verification by the launcher and `scripts/get-runtimes.ps1`, unlocks native Streamline DLSS Frame Generation on RTX 20/30/40 GPUs. [dashdogy/MFG-Unlocker](https://github.com/dashdogy/MFG-Unlocker).
- **OceanDrive**, by SpaYco and contributors (GPL-3.0), provided async depth-tested geometry / depth-only / shadow / quad-mask PSO compilation, slow PSO stall diagnostics, Series S native TAAU upscaler fallback, and automatic NVIDIA shader-heap profile setup. [OceanDrive](https://oceanport.site/SpaYco/OceanDrive).
- **Upstream `larpcity/larp`** contributors (GPL-3.0-or-later) provided dozens of ported CPU/GPU/DXR/shader/correctness improvements integrated across `v0.3.0`–`v0.4.0` (including `#930`, `#1017`, `#1092`, `#1127`, `#1140`, `#1400`, `#1403`, `#1418`, `#1432`, `#1436`, `#1437`, `#1444`, `#1447`, `#1459`, `#1465`, `#1477`, `#1526`, `#1549`, `#1585`, `#1640`, `#1679`, `#1684`, `#1700`, `#1712`, `#1713`, `#1716`, `#1717`, `#1719`, `#1735`, `#1755`, `#1769`, `#1774`, `#1818`, `#1820`, `#1837`, `#1860`, `#1864`, `#1874`, `#1965`, `#2458`, `#3096`, `#3121`, `#3145`, `#3251`, `#3531`). [larpcity/larp](https://github.com/larpcity/larp).
- **GIMZZY** (`GimzzyLarpSrcV3.0.0`, GPL-3.0-or-later) provided the audio crackling fix suite (MMCSS `"Pro Audio"` + `THREAD_PRIORITY_TIME_CRITICAL`, x86_64 MXCSR FTZ+DAZ denormal flushing, 60 ms XMA decoded-ahead lead buffer, pooled XMA/Opus buffers, non-blocking refill, 50 ms dry-hold), RAM/VRAM leak & settle-hitch cures (`drivercache` NVIDIA DXCache working-set trimmer, `sweepfree`, `cardwait`, placed-view shape ring & descriptor normalization), GPU overlap/RT improvements (`sendprep`, `placeline`, `cullfirst`, `LARP_RT_FAST_TRACE`), and `larp-shader` passes (`meshexact`, `interphigh`, `f16native`).
- **DropItLikeItsHot** (`RicerBoy/DropItLikeItsHot`, GPL-3.0-or-later), **MiniXS** (`Androtim/MiniXS`, GPL-3.0-or-later), and **Boxon** (`CaullenOmdahl/Boxon`, GPL-3.0-or-later) provided `LARP_FILLED_LEVELS` (`#764`), the `descriptor::remake` / `with_host_or_pending` fixes (`#469`/`#471`), 64-way address-striped `watch.rs` + 4 KiB dirty tracking + 2 MiB `cold_skip` + hybrid `frame.rs` spin-sleep + dynamic MMCSS `"Games"` worker boost (`MiniXS #482`).
