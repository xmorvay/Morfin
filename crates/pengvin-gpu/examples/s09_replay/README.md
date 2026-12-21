# S09 GFX11 raw-buffer replay

The opt-in `ped_skinning_parity` example uses synthetic inputs and the shipped S09 program (`4af3d052`, compute 132). It does not launch the title. The candidate shares `ped_skinning.comp` and enables only `PED_NATIVE_RAW`. GFX11 keeps its existing math, remap handling and batch search. GFX12's compiled module is unchanged.

The hardware replay requires RX 7900 XTX with the matching patched RADV ICD. Set `VK_ICD_FILENAMES` accordingly and `VK_LOADER_LAYERS_DISABLE='~implicit~'`.

Build `s09_export` and `ped_skinning_parity` with Cargo's release profile. The exporter takes:

```
s09_export TITLE_DIR NATIVE_ROOTS OUT_DIR
```

Export the control on a checkout without this registry entry and the candidate on this branch. `production.spv` comes from the production `translation_requests_asked` / `compute_translation` path, using recorded roots, patched code, compute options and actual host target. Verify GFX11, raw descriptors, identity addresses and native buffers. Preserve both exports separately. `stock.spv` is the direct-translation cross-check with the runtime's table CBVs; it must match the control production export. Keep title code and resources private.

```
modules="--stock-module /path/to/control/production.spv --expected-module /path/to/candidate/production.spv"
ped_skinning_parity --game TITLE_DIR $modules --parity-only
ped_skinning_parity --game TITLE_DIR $modules
ped_skinning_parity --game TITLE_DIR $modules --reverse-create
```

Run these sequentially. The replay compares its stock bytes with the production control and its compiled registry variant with the production candidate before dispatch. A mismatch fails the run. Timing requires the expected production candidate, and any parity failure prevents timing. `--module FILE` can supply a deliberately mutated module for a parity-only negative control; do not use mutated modules for performance claims.

Coverage includes mixed batches, dual-quaternion skinning, distinct current/previous palettes, equal and unequal R16 remaps, output/remap formats, motion tags, zero/NaN/infinite velocity, subnormal behavior, a 65,536-vertex angle sweep, six batch layouts, and 46 partial bone-palette/output byte limits. Both output streams and guards are compared byte for byte. In the 12-byte store with only eight bytes available, stock writes two dwords and leaves the following sentinel intact. A mutation that skips only that partial store fails this exact case.

Timing uses 896 groups × 16 batches, 1492 × 23, and 2011 × 32. Each case warms both arms for two seconds and takes 48 interleaved rounds with mirrored submission orders A0,A1,B,B,A1,A0 and B,A1,A0,A0,A1,B. Both A arms use the stock pipeline. A second process reverses pipeline creation. Raw `TRIPLE` records retain every round; `xtx-results.json` includes medians and ranges for each order and the full session.

The qualified run used `fast-shaders` `cbc1df793` plus this raw-only change on RX 7900 XTX, patched RADV Mesa `fec8830e9c94`. Both arms matched production:

- Stock SHA-256: `10ed4ea0b883e0514205a26edc25caa3dc0cf7a28d51ecd52dd1bbc24db10836`.
- Selected candidate SHA-256: `a6e907dff729cd48ccbf6927e0412d99cfc821ce5d19f44cbd0d0186d5d20e09`.

| Groups × batches | Candidate delta, forward / reverse | Median absolute A/A, forward / reverse |
|---|---:|---:|
| 896 × 16 | −2.234% / −2.175% | 0.307% / 0.207% |
| 1492 × 23 | −4.611% / −4.906% | 1.374% / 0.563% |
| 2011 × 32 | −3.288% / −2.036% | 0.270% / 0.138% |

Every submission-order subset also wins beyond its A/A median. Both modules use 96 VGPRs / 108 SGPRs with zero spills or scratch; ISA size is 38,980 → 31,616 bytes. These are synthetic isolated dispatch results, not title frame-time gains. Earlier S09 timing reports omitted the runtime's table-CBV specialization and were withdrawn; they are not the evidence in this directory.
