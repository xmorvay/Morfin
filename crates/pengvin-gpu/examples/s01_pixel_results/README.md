# S01 pixel audit on RX 7900 XTX

Refs [#2535](https://github.com/lobomfz/PengVIn/issues/2535).
This is evidence for the GFX11 raw-buffer descriptor correction in
`vehicle.frag`. It does not enable a native shader selector. The image descriptor
path stays unchanged on GFX11; raw buffer descriptors use `0x30016fac`.

## Recorded result

Production baseline: `1d939d7d96d5ccec4e2ca3553a5f3669082ac230` on `main`,
graphics17990, mesh `daabbc9b`, livery-off pixel `64160f58`.
RX 7900 XTX 24 GB (gfx1100), patched RADV 26.3.1
`fec8830e9c94b1d67f3d8469467d5529fb2978cd`. Actual path: raw descriptors,
native GFX11 buffers, native wave64, hardware quad mask, pixel float mode `0xc0`.
The translated mesh is byte-identical across both pixel arms.

| Coverage | Paired median reduction | Same-arm noise bound | PS invocations per draw |
|---|---:|---:|---:|
| `large` | 8.00–8.52% | 0.40–0.97% | 2,196,480 |
| `large_all` | 9.20–10.47% | 0.44–0.89% | 2,196,480 |
| `medium` | 6.68–9.11% | 1.22–3.10% | 65,536 |
| `half` | 6.96–9.45% | 0.93–3.25% | 32,768 |
| `small` | 7.58–9.27% | 1.11–3.16% | 1,444 |

All 120 comparisons clear the conservative noise rule across 92,160 timestamp
durations. Each process uses 16 measured blocks, eight quartets per pair/order,
ABBA and BAAB, and independent copies of both pipelines. Normal and reverse
creation processes are separate. The paired reduction median minus three MADs
must exceed the maximum matching A/A or B/B absolute median plus three MADs,
for both raw samples and block medians. The JSON summaries retain every bound.
Invocation counts match on all four arms. Full output comparisons and frozen
input checks pass before and after each timed scene.

Pixel register allocation stays at 96 VGPR / 108 SGPR, with zero spills. Driver
code decreases from 46,644 to 33,896 bytes and from 8,951 to 6,354 instructions.
These are synthetic linked-replay results. There is no title route, frame-time
or full-program performance claim. S12 timing is not included in this result.

| Module | SHA-256 |
|---|---|
| Translated mesh | `d7c4a2bd5a4be73b8869bacd178fef4818150e561c78e960d0ad9d47e732b762` |
| Translated pixel | `30ad4203d566cc67e49a7bb97004ccb7eccc9dfe9e9fda65bac2ff8b145567e1` |
| Native pixel | `9ed56354cf3e23bb58d9b475d34f2046b239adfdc698da74aab97826b55fbb39` |

## Parity and provenance

The procedural fixture comes from the maintainer's
[handoff](https://github.com/lobomfz/PengVIn/issues/2535#issuecomment-7715762028).
`s01_fixture/scene.rs`, `edge.rs`, `skin.rs` and `compare.rs` are unchanged;
`extra.rs` and `replay-excerpts.rs` preserve the remaining handoff source.
`fixture-sha256.json` records our extracted files, not a separately supplied
upstream hash manifest. `gpu.rs` is shared local Vulkan support.

The hardware-only S01 suite covers the 64² smoke/material cases, every quad
mask, and 16 edge cases × 16 masks plus three control rounds: 304 edge calls per
arm. It compares all six render targets, depth and stencil, including partial
quads and helper lanes. Ignored-mask and output-bit controls detect mutations;
texture, gradient and emissive probes produce nonzero responses. Stencil is
read separately and checked on every frame. The exact fixture uses reversed
depth (`GE`, clear 0), stencil replace 0 / clear 90, and actual tiled viewports.
The timing fixture uses always-passing depth and a distinct stencil marker so
every repeated draw shades the same coverage; it has its own parity checks.

The handoff's independently reproduced offline input fingerprints are:

- Rigid: `86fca55237d3ea26f418066b38ac30716e1c0f6ef4e3cb441af2ca5e1e8024d3`.
- Skinned: `fb83498a273f37fe49cbd356fe91fa8253cad2780c9ffa8aaeebb3ff888c3628`.

These are procedural input fingerprints, not GPU output hashes. The five smoke
mask probes use `[1, 2, 4, 8, 6]`, matching the handoff's analytic coverage
counts; the full 16-mask sweep is also run.

`measured-replay.rs.gz` preserves the exact timing source before consolidating
the duplicated Vulkan support. Its SHA-256 is
`d05e95d5d610ec8981e66b4153442a5171bcd9ce9fd55b2ca2d7245b61cf2a8e`.
`measured-source-sha256.json` pins the original source and executable. Current
examples share attachment and pipeline setup, with explicit depth/stencil
parameters preserving each fixture's state. Raw logs are lossless gzip files;
the analyzer checks their uncompressed content. No guest code, translated
modules or disassembly is distributed here.

## Reproduction

Use the patched RADV driver with identity-mapped memory, raw descriptors,
hardware quad masks and indirect mesh support. Set `VK_ICD_FILENAMES` to that
driver, disable implicit layers with `VK_LOADER_LAYERS_DISABLE=~implicit~`, and
leave `RADV_DEBUG` and `MESA_SHADER_CACHE_DISABLE` unset for timing. Use an idle
GPU. Set `TITLE_DIR` to the local installed title and `AUDIT_DIR` to a fresh
absolute directory outside the repository. Exporting the existing shipped
programs does not run the title.

From the repository root:

```sh
cargo build --release -p pengvin-gpu --example s01_pixel_audit --example s01_pixel_edges --example s01_pixel_replay
cargo run --release -p pengvin-gpu --example s01_pixel_audit -- "$TITLE_DIR" "$AUDIT_DIR/stock" s01
rustc --edition 2024 crates/pengvin-gpu/examples/s01_pixel_results/compile-pixel.rs -o "$AUDIT_DIR/compile-pixel"
mkdir "$AUDIT_DIR/native" "$AUDIT_DIR/candidate"
OUT_DIR="$AUDIT_DIR/native" "$AUDIT_DIR/compile-pixel" crates/pengvin-gpu/src/d3d12x/vehicle.frag
spirv-val --target-env vulkan1.3 "$AUDIT_DIR/native/vehicle_pixel_gfx11.validation.spv"
spirv-val --target-env vulkan1.3 "$AUDIT_DIR/native/vehicle_pixel_gfx11.quad.validation.spv"
cp "$AUDIT_DIR/stock/17990/production-ms.spv" "$AUDIT_DIR/stock/17990/guest.targets.bin" "$AUDIT_DIR/candidate/"
cp "$AUDIT_DIR/native/vehicle_pixel_gfx11.spv" "$AUDIT_DIR/candidate/production-ps.spv"
cargo run --release -p pengvin-gpu --example s01_pixel_edges -- "$AUDIT_DIR/stock/17990" "$AUDIT_DIR/candidate"
```

Only continue after exact parity. For each coverage in `high`, `mixed`, `small`,
run the replay once normally and once with `--reverse`, saving stdout and stderr
to separate files. Complete high coverage first. For example:

```sh
cargo run --release -p pengvin-gpu --example s01_pixel_replay -- --stock-dir "$AUDIT_DIR/stock/17990" --candidate-dir "$AUDIT_DIR/candidate" --coverage high > "$AUDIT_DIR/high-forward.log" 2>&1
cargo run --release -p pengvin-gpu --example s01_pixel_replay -- --stock-dir "$AUDIT_DIR/stock/17990" --candidate-dir "$AUDIT_DIR/candidate" --coverage high --reverse > "$AUDIT_DIR/high-reverse.log" 2>&1
python3 crates/pengvin-gpu/examples/s01_pixel_results/analyze-timing.py "$AUDIT_DIR/high-forward.log" "$AUDIT_DIR/high-reverse.log" --coverage high --out "$AUDIT_DIR/high-summary.json"
```

The analyzer also accepts the packaged `.log.gz` files directly. To reproduce
the precise recorded executable source, decompress `measured-replay.rs.gz` into
a separate checkout's example path before building; do not overwrite local work.

Add `--absolute` to include the batch size, PS invocation count, and paired GPU
time difference normalized per draw. Timestamps include rendering setup and
repeated draws, not just the pixel stage. Do not multiply these synthetic
figures by draw counts from the title.

For separate S12 parity, export with `s12` (graphics17987), preserve that variant's
own mesh and target metadata in its candidate directory, and pass `--skinned`
to `s01_pixel_edges`. It applies `skin::patch` per input set. S12 parity passed
with mesh SHA-256 `8c5a526690e992ee7df161f0d2ea2409b0cc72534db691c83a9d2edbe80874ec`;
the one/four-bone control changed 1,056 RT4 pixels. This does not establish S12
timing or permit reusing the rigid timing fixture without adapting its inputs.
