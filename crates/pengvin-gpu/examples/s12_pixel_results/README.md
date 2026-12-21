# S12 pixel audit on RX 7900 XTX

Refs [#2535](https://github.com/lobomfz/PengVIn/issues/2535), following the
[separate S12 assignment](https://github.com/lobomfz/PengVIn/issues/2535#issuecomment-7716331518).
This measures the shared livery-off pixel with S12's own production translated
mesh and skinned inputs. It does not enable a native selector.

Baseline: `1d939d7d96d5ccec4e2ca3553a5f3669082ac230` on `main`, graphics17987
(`0x4643`), mesh `852595d3`, pixel `64160f58`. The later `main` change to
`287ce6e42dc4c862ac0099f592e2980259c1330f` affects the launcher only; GPU,
shader, build and dependency sources used here are unchanged. Environment and
native pixel compilation are the same as the separate [S01 package](../s01_pixel_results/README.md).

## Result

All 120 comparisons clear the conservative noise rule across 92,160 timestamp
durations, both pipeline creation orders, five coverages and independent copies
of each pipeline. Every output parity, frozen-input and skin-control check
passes. Ranges cover 24 raw/block, ABBA/BAAB and cross-pipeline comparisons per
scene. The reduction median minus three MADs must exceed the largest matching
A/A or B/B absolute median plus three MADs.

| Case | Draws/batch | PS invocations/draw | Paired median reduction | Same-arm noise bound | Paired GPU time saved/draw |
|---|---:|---:|---:|---:|---:|
| `large` | 2 | 2,192,238 | 8.04–8.74% | 0.77–1.54% | 17.34–18.44 µs |
| `large_all` | 2 | 2,192,238 | 9.44–10.11% | 0.82–1.45% | 27.20–29.05 µs |
| `medium` | 16 | 65,536 | 6.92–9.07% | 0.95–2.71% | 0.666–0.885 µs |
| `half` | 16 | 32,768 | 6.99–9.51% | 1.11–2.87% | 0.676–0.926 µs |
| `small` | 64 | 1,474 | 7.77–9.24% | 0.74–2.46% | 0.162–0.195 µs |

All four arms have identical invocation counts within each case. S12 counts
differ from S01 where skinning changes coverage; no S01 invocation count is
assumed. Timestamps include rendering setup and repeated draws. Per-draw values
normalize those measured batches, not an isolated pixel stage. Do not multiply
these synthetic figures by draw counts from the title. There is no title route,
frame-time or full-program performance claim.

The pixel uses 96 VGPR / 108 SGPR with zero spills in both arms; driver code is
46,644 → 33,896 bytes and 8,951 → 6,354 instructions. The fixed S12 mesh uses
84 VGPR / 108 SGPR with zero spills, 15,416 bytes and 3,023 instructions in
both arms. `compiler-stats.json` retains the numeric driver reports.

| Module | SHA-256 |
|---|---|
| S12 translated mesh | `8c5a526690e992ee7df161f0d2ea2409b0cc72534db691c83a9d2edbe80874ec` |
| Translated pixel | `30ad4203d566cc67e49a7bb97004ccb7eccc9dfe9e9fda65bac2ff8b145567e1` |
| Native pixel | `9ed56354cf3e23bb58d9b475d34f2046b239adfdc698da74aab97826b55fbb39` |

## Skinned inputs and correctness

The production pixel ABI and six attachment formats match S01, but complete
target metadata differs. Both S12 arms retain S12's own target metadata and
byte-identical translated mesh. `abi.json` records this distinction. Actual
execution uses GFX11 native buffers, native wave64, float mode `0xc0`, and the
hardware quad-mask path. There is no push-mask activation or matcher change.

The supplied exact smoke/edge fixture applies `skin::patch` per input set. It
passes all masks and 304 edge calls per arm, comparing all six targets plus
depth and stencil. The one/four-influence control changes exactly 1,056 RT4
pixels, while equivalent-index/view controls remain equal.

The timing fixture retains S01's coverage cases but provides valid skinned
streams: unorm8x4 weights, bone indices `[0, 1, 0, 1]`, and the handoff's four
weight patterns across vertices. Thus one through four influences are exercised
using two distinct bone indices. Before timing each scene, replacing those
weights with a single influence must change the GPU output digest. Restoring
them must reproduce the original digest exactly. Both checks compare the same
masks and repeated-draw sequence on all four arms. The complete material/mask
matrix also passes before timing; no mismatch was ignored.

## Reproduction and evidence

Use the [S01 setup and compiler instructions](../s01_pixel_results/README.md),
but export `s12` into a separate directory. Copy graphics17987's translated mesh
and target metadata into that directory's candidate arm; replace only its pixel
module. Run `s01_pixel_edges` with `--skinned`, then `s01_pixel_replay` with
`--skinned --parity-only`. Continue only after exact parity and all five
`SKIN_CONTROL ... changed=true restored=true` markers.

Run `s01_pixel_replay --skinned` for `--coverage high`, then `mixed`, then
`small`, once normally and once with `--reverse`. Keep debug flags unset during
timing. Use fresh output files and retain the pre/post checks.

For example, from this results directory, the archived high-coverage analysis
can be reproduced without a GPU:

```sh
python3 ../s01_pixel_results/analyze-timing.py high-forward.log.gz high-reverse.log.gz --coverage high --absolute --out /tmp/s12-high-summary.json
```

All six logs are lossless gzip files and reproduce every saved summary field.
The summaries include each comparison's batch size, invocation count, bounds
and paired GPU time difference. `measured-replay.rs.gz` preserves the exact
source used for these runs; `measured-source-sha256.json` pins that source, the
shared pipeline helper, GLSL and executable. Separate gzip files preserve the
full skinned replay preflight and exact edge proof. Guest code, translated
modules and disassembly are not included. S01's original evidence remains
unchanged in its own directory.
