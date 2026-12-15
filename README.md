<h1 align="center">Morfin</h1>

<p align="center">An Xbox Series runtime for Windows x64</p>

<p align="center"><a href="#getting-started">Getting started</a> &nbsp; &middot; &nbsp; <a href="#shader-translation">Shader translation</a> &nbsp; &middot; &nbsp; <a href="#compile">Compile</a></p>

## Shader translation

Morfin runs the original CPU instructions directly on your PC

The [shader translator](crates/morfin-shader/src/lib.rs) decodes the Xbox GPU instructions and follows the values held in each register

It then [emits DXIL](crates/morfin-shader/src/emit/mod.rs) for Direct3D 12 so the graphics driver can compile the shader for your GPU

<br>

### Why add zero?

On some Nvidia drivers a pixel shader can read an old value from a fixed row in a constant buffer

The result can be as visible as a flickering surface or an object turning black

Morfin [checks the GPU and shader stage](crates/morfin-shader/src/emit/lower.rs#L2903-L2906) before changing the read

```rust
fn user_zero_for(nvidia: bool, stage: HwStage) -> bool {
    nvidia && stage != HwStage::Cs
}
```

<br>

![Direct buffer read and the same read with a runtime offset](docs/1.png)

### How does the shader find a value?

Each row holds four 32bit values

The [translator](crates/morfin-shader/src/emit/lower.rs#L5073-L5110) splits an index into a row and a slot

```rust
let row = index / 4;
let slot = index % 4;
```

The same calculation in HLSL uses the low two bits for the slot and the remaining bits for the row

```hlsl
uint2 locate(uint index)
{
    return uint2(index >> 2u, index & 3u);
}
```

<br>

### Can we recover the original index?

This SMT expression asks Z3 to find a 32bit index that changes when we split it and put it back together

```smt
(set-logic QF_BV)
(declare-const index (_ BitVec 32))

(assert
  (distinct index
    (bvor
      (bvshl
        (bvlshr index #x00000002)
        #x00000002)
      (bvand index #x00000003))))

(check-sat)
```

Z3 returns **unsat** because no such index exists

<br>

### What changes at runtime?

For index 14 both reads land 56 bytes from the start of the buffer

```toml
direct = { row = 3, slot = 2, offset = 0x38 }
nvidia = { row = 3, slot = 2, offset = 0x38 }
```

The difference is **when the row becomes known**

Morfin [supplies zero at runtime](crates/morfin-shader/src/emit/shader.rs#L253-L261) so the driver sees a variable row while compiling the shader

<br>

## Comparing graphics and FPS

Use the same save, route, weather, camera, driver and graphics settings for both runs. Let the shader cache warm up first. For image comparisons, turn off frame generation and capture the same view of foliage, power lines and headlights. Check moving shadows in a clip as well as a still frame.

For live scenery comparisons, launch with `MORFIN_CAPTURE` set to a fresh writable folder and `MORFIN_SCENERY_TEST=1`. After entering the world, replace `scenery.txt` in that folder with one setting per line, for example `imposter_quality=high` and `lod_scale=1.5`. The other supported keys are `tree_quality`, `grass_lod` and `small_cull_threshold`. Each change starts from the saved choices. Clear the file to restore them. Check the `scenery` lines in the play log for the applied values. Capture a frame by creating an empty `now` file. Exclude readback and focus changes from timing samples as these can interrupt frame generation.

```powershell
./scripts/compare-fps.ps1 -Path .\before.err.log,.\after.err.log
```

Morfin saves runtime logs under `%TEMP%\Morfin\logs\play-*.err.log`. The script accepts logs with the same host format. It reports render FPS over logged intervals, excluding intervals below 3,001 draws per frame by default. Use `-MinDraws 0` to include menus and loading. PresentFPS divides the number of recorded present intervals by their combined duration. It stays blank if the log lacks complete timing data. P05 and P95 describe interval averages. They cannot measure individual frame stutters or 1% lows.

## Getting started

Extract the [Windows x64 package](https://github.com/xmorvay/Morfin/releases/latest) to a writable folder

Open **Morfin.exe** and select the folder containing your copy of build **1.0.2.1**

For older release archives with no **bin/D3D12/D3D12Core.dll**, run [get-runtimes.ps1](scripts/get-runtimes.ps1) in **bin/scripts** before choosing **Play**.

**Play** prepares shaders automatically in Balanced mode on the first launch and starts the game when ready. Later launches reuse the cache.

The VSH5 upgrade rebuilds older shader translations locally once. Keep your cache and update `bin/shader-replace` together with the runtime. The four optimized compute shaders need their `.cbvs`, `.srvs`, `.tsrvs` and `.tuavs` files.

To copy progress, close the game and open **Settings → File locations → Import saves**. Choose another Morfin installation or a saves folder. Select the slots to copy. Matching slots are unchecked by default. The launcher backs up existing saves under **save-backups** and leaves the source untouched.

Under **Settings → Recompile**, **Fast** translates shaders, **Balanced** also checks compute and previously used graphics pipelines, and **Compile all** checks every supported pipeline.

Turkish dialogue translation is off by default. Enable **Turkish subtitles** under **File locations**, save the profile and restart the game. This setting leaves the keyboard layout unchanged.

The launcher shows the number of shaders found during scanning and the completed count once the total is known

For more distant detail, select **Morvay Ultra** in the launcher's profile list and save before pressing Play. At 1080p it requests DLSS Ultra Quality (1472×832), the Scenery + grass draw distance and the game's own texture bias. **Scenery detail** requests High texture streaming and, on Series X, High trees, with increased texture distances for buildings, objects and distant models. It also raises the per-frame texture upgrade limit from 5 to 10 on Series S. Find the foliage preset under **Graphics → Draw distance → Scenery + grass**. This requests 110% object distance, grass LOD 1 and medium grass shadows. Explicit F10 field values take priority. Switching back to Game default restores the original grass settings. Higher draw distance can increase CPU load. **Clear distance** disables depth of field and heat haze, including during cutscenes. Turn it off and restart to restore the game's effect settings.

If shadows flicker in blocks, try **Sun shadow correction** under Game and **Original lighting** under Diagnostics, then restart. The latter uses the game's translated shaders for five passes and can cost GPU time. The installed shader pack stays intact. **Remove edge shading** is experimental and can introduce square artifacts. **Retain textures** allows up to 1 GiB of recently used texture data on cards with spare VRAM. It does not preload the map.

In **Graphics**, change **Distant textures** back to **Default** if fine edges shimmer in motion. **Draw distance** controls object and grass detail separately. Existing profiles are preserved on upgrade.

Press **F10** to adjust the [default 1080p profile](keyboard/settings-example.ini) during play

<br>

## Graphics profiles

**Flu** is the AMD profile: 1080p with FSR Quality and FSR frame generation (2×). **Morvay** uses DLSS Quality on supported NVIDIA cards. The launcher picks **Flu** for AMD and **Morvay** for NVIDIA on first setup; a manually saved profile is kept. Frame generation offers 2×/3×/4× for DLSS and XeSS; FSR is capped at its 2× limit. Check the active upscaler in the runtime log before comparing frame rates.

**Morvay Ultra** extends scenery detail. Scenery + grass requests Medium trees on Series S and High distant stand-ins. With the default texture setting, filtered samplers compensate for upscaling without adding a second negative mip bias. Set Draw distance to Game default to remove these overrides.

## Compile

**Runtime** &nbsp; Rust and Visual Studio Build Tools with the C++ workload<br>
**Graphics** &nbsp; Windows SDK and the x64 DirectX Shader Compiler<br>
**[Launcher](launcher/native)** &nbsp; CMake 3.24 or newer with MSVC and the Windows SDK

From a writable folder, run

```sh
git clone https://github.com/xmorvay/Morfin.git
cd Morfin
cargo xtask build
```

For a source ZIP, extract it and run the last command beside **Cargo.toml**.

Open **MorfinVI/Morfin.exe** beside the source folder and select your game folder. The first build needs internet access and Windows PowerShell. It verifies the required Direct3D 12 Agility SDK and installs DLSS, Streamline, FSR, XeSS and SDL3 when available. Optional download failures appear as warnings. Game files are separate.

Run `cargo xtask runtimes` to verify and repair an existing installation without recompiling. For a custom folder, add `--destination <path>`. This leaves saves, settings and shader caches in place.

If **MorfinVI** exists, new binaries stay in **target**. Use `cargo xtask build --stage-only --destination ../MorfinVI-new` to package them without rebuilding.

<br>

[Release notes](docs/CHANGELOG.md) &middot; [Development checks](scripts/check.ps1) &middot; [GNU GPL v3.0 or later](LICENSE) &middot; [Credits](docs/CREDITS.md)

<br>

<p align="center"><em>Thanks to Sam Altman</em></p>


love
