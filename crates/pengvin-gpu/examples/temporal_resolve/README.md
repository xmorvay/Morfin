# S22 GFX11 offline qualification

This opt-in hardware diagnostic restores the temporal-resolve replay from
`4515b70feb9210fc9c776d6294b7c233442d9409` and adds GFX11 descriptor witnesses,
production-module checks and paired timings. It requires the matching patched
RADV driver and a local copy of the title. It does not launch the title. Keep
exported modules and title data private.

Build `translation_dump` and `temporal_resolve` with the normal release build:

```sh
cargo build --release --locked -p pengvin-gpu \
  --example translation_dump --example temporal_resolve
```

For the Low GI regression on GFX11 or GFX12, run
`temporal_resolve TITLE_DIR --random 1024 --edges` on patched RADV.
Without a stock module, the replay translates with fast shaders disabled and
compares every output and guard against the normal build's fast module.
The `weak-normal` case uses zero previous normals and a disabled normal test.
Valid interior history must advance from age five to six. The `low-depth`,
`low-material` and `low-cut` cases must reset to age one. Independent stock
exports for this comparison must include the same Low GI correction.

On an independent control checkout without the GFX11 registry entry, export
compute pipeline 523 with `translation_dump TITLE_DIR STOCK_DIR --compute 523`.
Repeat on the candidate checkout with a separate output directory. Use the actual
device target; `--target native` names GFX10.3 and is not the RX 7900 XTX target.
The exporter uses `translation_requests_asked` and the production compute path,
including the runtime table-CBV specialization.
Use separate Cargo target directories for the control and candidate checkouts.
Shared build artifacts can leave an exporter linked to the other checkout's
registry; the production selection and digest checks must pass before timing.

Set `VK_ICD_FILENAMES` to the patched RADV ICD and
`VK_LOADER_LAYERS_DISABLE='~implicit~'`. Pass the independent stock export as
`--stock-module STOCK` and the candidate export as `--expected-module CANDIDATE`.
The replay requires the normal-build candidate to match that export. Timing also
requires the production callback to select the candidate. The stock and candidate
must differ. Any digest mismatch invalidates the timing qualification.

Run these sequentially, with no concurrent GPU workload:

```sh
modules="--stock-module STOCK --expected-module CANDIDATE"
temporal_resolve TITLE_DIR $modules --mip-witness
temporal_resolve TITLE_DIR $modules --descriptor-witnesses
temporal_resolve TITLE_DIR $modules --random 1024 --edges
temporal_resolve TITLE_DIR $modules --random 128 --mip 1
temporal_resolve TITLE_DIR $modules --random 128 --mip 2
temporal_resolve TITLE_DIR $modules --random 128 --mip 3
temporal_resolve TITLE_DIR $modules --large
temporal_resolve TITLE_DIR $modules --time
temporal_resolve TITLE_DIR $modules --time --candidate-first
```

The mip witness uses one 8×4 group and a 32×32 RGB9E5 image with five levels:
mip 1 is red and mip 2 is black. Only the GFX11 descriptor's base-mip field changes
from 1 to 2; last mip stays 4. Stock must change all 32 diffuse pixels before
candidate parity is accepted. Both complete output snapshots and borders match.

The separate sampler witness samples a 2×2 motion texture over an 8×4 output.
Changing the input changes 10 stock diffuse pixels. Constant-buffer witnesses
change exposure, relocate its address, vary normalized descriptor fields, and
test byte bounds 0/1/3/4/5/7/8/9/16. Each case compares all outputs and guards
and checks that the shader did not modify descriptor or constant-buffer memory.

`--module FILE` overrides only the candidate used for parity, allowing
negative controls. Timing rejects this override. In the qualified candidate,
changing the single `OpConstant` value `0x04000000` to `0x04500000` changes point
motion sampling to linear and fails the sampler witness. Changing the constant
buffer mask from `0x3fffffff` to `0x0000ffff` drops stride and fails output parity.
Changing that mask to `0xffffffff` still passes on this device; retaining those
high flags is not a discriminating control. The sampler input witness does not
claim that reserved sampler bit 28 itself changes hardware behavior.

The ten large fixtures use 2288×960 outputs and first pass complete byte and
border comparisons. The handwritten mixed-motion age expectation applies only
to the small fixture: the same quarter-pixel shift can fall below the normalized
motion threshold at full resolution. Full-size age bytes still require exact
stock/candidate parity.

Each timing fixture warms both shaders for three seconds, then records 48
rounds. A0 and A1 are separate submissions of the same stock pipeline. Each round
uses A0,A1,B,B,A1,A0 or B,A1,A0,A0,A1,B, alternating order. Each submission warms
four dispatches, then timestamps 32 dispatches separated by compute barriers.
`TRIPLE` rows contain the average of the two submission medians and p95 values,
in microseconds, for each arm. The second process reverses pipeline creation.
Analyze A/A variation and A/B reductions separately by submission and creation
order. These are synthetic GPU dispatch measurements, not title frame times.

The short `clear` fixture uses 32 warmup and 256 sampled dispatches per submission
to reduce variation between submissions. `--time --case clear` repeats only that
fixture. Its initial 4/32 run was inconclusive against A/A in three of four
order groups and is preserved in the results. With the longer window its median
reduction is 4.29–4.71%, versus p95 absolute A/A of 0.46–0.73%. The other nine
fixtures use 4/32 and reduce median GPU time by 1.00–23.42% beyond p95 A/A in
every order group. No live fixture weights or frame-time gain are established.

`xtx-results.json` records the hardware, production digests, parity evidence,
compiler statistics, initial timings and extended empty-path control. All five
GFX12 build modules were byte-identical to the control; both GFX11 validation
forms passed `spirv-val --target-env vulkan1.3`.
