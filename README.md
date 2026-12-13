<h1 align="center">Morfin</h1>

<p align="center">An Xbox Series runtime for Windows x64</p>

<p align="center"><a href="#getting-started">Getting started</a> &nbsp; &middot; &nbsp; <a href="#shader-translation">Shader translation</a> &nbsp; &middot; &nbsp; <a href="#building-from-source">Building from source</a></p>

<br>

## Shader translation

Morfin runs the original CPU instructions directly on your PC

The [shader translator](crates/morfin-shader/src/lib.rs) decodes the Xbox GPU instructions and follows the values held in each register

It then [emits DXIL](crates/morfin-shader/src/emit/mod.rs) for Direct3D 12 so the graphics driver can compile the shader for your GPU

<br>

### Why add zero?

Some NVIDIA drivers can return stale data when a pixel shader reads a fixed row of constants

The result can be as visible as a flickering surface or an object turning black

Morfin [checks the GPU and shader stage](crates/morfin-shader/src/emit/lower.rs#L2903-L2906) before changing the read

```rust
fn user_zero_for(nvidia: bool, stage: HwStage) -> bool {
    nvidia && stage != HwStage::Cs
}
```

The workaround applies to NVIDIA graphics shaders and leaves compute shaders alone

<br>

![Direct buffer read and the same read with a runtime offset](docs/nvidia-read.png)

### How does the shader find a value?

Each row holds four 32bit values

The [translator](crates/morfin-shader/src/emit/lower.rs#L5073-L5110) divides the index by four to find the row and uses the remainder to select a value within it

### Can we recover the original index?

The upper 30 bits select the row and the lower two select the slot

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

### When does Morfin recompile a shader?

Some shaders have a [replacement written in HLSL](shaders/replace)

The [Windows build](apps/morfin/build.rs#L107-L115) uses the DirectX Shader Compiler to turn those files into DXIL ahead of time

An edit to a replacement takes effect after you rebuild and install the updated shader files

<br>

## Getting started

Open **morfin-launcher.exe** and select the folder containing your copy of build **1.0.2.1**

Install any missing components listed by the launcher and choose **Play**

Press **F10** to adjust the [default 1080p profile](settings-example.ini) during play

### Controls and language

Edit **bindings.ini** to customize the [Turkish Q layout](bindings-trq.ini)

Turkish menus and subtitles are enabled by default with the original voice recordings

To restore the original text set **enabled = 0** in [the translation settings](subtitles/native/tr_yama.ini) and restart the game

### Spotify and Discord

Choose a playlist in Spotify for Windows and tune the radio to **Spotify** to resume playback

Open Discord before launching the game to share your activity and elapsed time through Rich Presence

<br>

## Building from source

**Runtime** &nbsp; Rust and Visual Studio Build Tools with the C++ workload<br>
**Graphics** &nbsp; Windows SDK and the x64 DirectX Shader Compiler<br>
**[Launcher](launcher)** &nbsp; Node.js 24 with pnpm and WebView2

Run **.\build.ps1** in PowerShell from the repository root

The script creates **Morfin-play** beside the repository and leaves existing installations untouched

Use the **Destination** parameter to choose another folder

<br>

[Release notes](CHANGELOG.md) &middot; [Development checks](scripts/check.ps1) &middot; [GNU GPL v3.0 or later](LICENSE) &middot; [Credits](CREDITS.md)

<p align="center"><em>Thanks to Sam Altman</em></p>
