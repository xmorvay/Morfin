# S35 GFX11 offline replay

This diagnostic adapts the repository's pinned S14 C generator (`764164725`) using the S35 fixture recipe in #2600 and material boundaries in #2603. It requires the matching patched RADV driver and an RX 7900 XTX. It does not launch the title. Keep exported title code and resources private.

Build the exporter with `cargo build --release --locked -p pengvin-gpu --example s35_export`. Run:

```
s35_export TITLE_DIR NATIVE_ROOTS OUT_DIR
```

The exporter reads compute 470 and its recorded root flags, obtains the real device target, and exports `production.spv` through `translation_requests_asked` / `compute_translation`. That path applies the patched code, production compute options, and native registry selection. `stock.spv` is a direct translation cross-check with the runtime's table-CBV specialization. Check the printed target: GFX11, raw descriptors, identity addresses, and native buffers. Do not use `translation_dump --target native`: that named target is GFX10.3.

Export the control on the parent revision without the S35 registry entry, then export the candidate on this revision. Preserve both files under distinct names. Require the control production export to equal the direct stock export, and the selected candidate export to equal the replay candidate. A module mismatch invalidates prior timing and requires renewed parity and timing. S14 must retain its own selection and unchanged modules.

Build and run the hardware diagnostic outside the checkout:

```
gcc -O2 -Wall -Wextra -Wno-missing-field-initializers \
  crates/pengvin-gpu/examples/s35_replay/s35_parity_radv.c \
  -o /tmp/s35-parity -lvulkan -lm
/tmp/s35-parity production-stock.spv production-candidate.spv --parity
/tmp/s35-parity production-stock.spv production-candidate.spv --large
/tmp/s35-parity production-stock.spv production-candidate.spv --large --bench
/tmp/s35-parity production-stock.spv production-candidate.spv --large --bench --reverse-create
```

Set `VK_ICD_FILENAMES` to the matching patched RADV ICD and `VK_LOADER_LAYERS_DISABLE='~implicit~'`. Run these commands sequentially; concurrent GPU work invalidates the comparison. Both small and large parity runs must pass before timing.

Small cases compare all six complete output images, require nonzero writes, and check untouched borders. They cover 32 uniform classes, mixed classes, class 27's 63/255–64/255 boundary, negative-opacity classes 5/7, six separately misaligned typed buffers, and an even-row NaN clamp case. The stock-input witnesses must change the discriminating outputs. The misaligned t391 case encodes (32,32), but its stock load yields origin zero; pixels outside the first 16×16 tile must remain untouched. A one-bit readback mutation checks the comparator. Changing the candidate's signed-opacity rule to clamp class 5 also causes real output differences.

The nine larger fixtures combine uniform class 0, uniform class 5, and mixed classes with three clear/output configurations. They use 1280×720 images, 28,800 groups, and four layers. Each timing case warms both arms for two seconds, then takes 48 interleaved rounds. Six separate submissions per round follow A0,A1,B,B,A1,A0 or B,A1,A0,A0,A1,B; each submission contains 16 dispatches with intervening memory barriers. The two samples per arm are averaged. A0 and A1 use the same stock pipeline. The second session reverses pipeline creation as well. `TRIPLE` rows retain every round for analysis by submission order.

`xtx-results.json` records the qualified sequential runs on #2607 (`e28d6042c`) plus this S35 change, RX 7900 XTX, patched RADV Mesa `fec8830e9c94`. Stock SPIR-V SHA-256 is `03619e393d93751c1c0d5b9f2d2ecc3c527affde59efbc92e67f9a11da8320eb`; candidate is `38a400e22048a5f2bb56ffd73e254acc1c85ebd7a3f51988d4273f695ce4aee6`. Median reductions were 8.72–12.43%, with median absolute A/A 0.07–0.21%. These are synthetic dispatch results, not title frame-time gains. The existing profile intervals do not identify dispatch dimensions or material weights.
