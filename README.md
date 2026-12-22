<p align="center">
  <img src="ast/morfin.png" width="150" alt="Morfin">
</p>
<p align="center">
  <a href="https://github.com/xmorvay/Morfin/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/xmorvay/Morfin?label=Version&amp;style=flat-square&amp;color=bb3027&amp;labelColor=291517"></a>&nbsp;&nbsp;&nbsp;
  <a href="https://github.com/xmorvay/Morfin/releases/tag/v0.9.0"><img alt="Morfin.exe in the launcher package, 9.65 MiB" src="https://img.shields.io/badge/Morfin.exe-9.65%20MiB-bb3027?style=flat-square&amp;labelColor=291517"></a>&nbsp;&nbsp;&nbsp;
  <a href="https://github.com/xmorvay/Morfin/search?l=rust"><img alt="Rust 48.3% of code on GitHub" src="https://img.shields.io/badge/Rust-48.3%25-bb3027?style=flat-square&amp;labelColor=291517"></a>
</p>
<p align="center">
  <a href="https://github.com/xmorvay/Morfin/releases/download/v0.9.0/Morfin-0.9.0-win-x64-r6.zip"><img src="ast/nav/download.svg" alt="Download for Windows x64" align="middle"></a> &nbsp;&nbsp;·&nbsp;&nbsp;
  <a href="#build-from-source"><img src="ast/nav/build.svg" alt="Build from source" align="middle"></a> &nbsp;&nbsp;·&nbsp;&nbsp;
  <a href="config/KEYBINDS.txt"><img src="ast/nav/keys.svg" alt="Key bindings" align="middle"></a>
</p>

![Morfin launcher](ast/launcher.png)

Morfin runs Grand Theft Auto VI on Windows x64. You’ll need your own copy of game build `1.0.2.1`.

## Getting started

1. Extract the `Morfin` folder and run `MorfinSetup.exe` to install the required libraries.
2. Open `Morfin.exe` and click **Play**.
3. Select the folder that contains `MicrosoftGame.config`. Morfin remembers it the next time you play.

Click the gear in the upper right to open Settings. Launcher animations follow the refresh rate of the current monitor and respect the Windows animation setting.

| Settings | Options |
| --- | --- |
| [General](ast/settings.png) | Game folder and renderer |
| [Graphics](ast/graphics.png) | Upscaling, sharpness, and frame generation |
| [Display](ast/display.png) | Window mode, frame rate, HDR10, motion blur, and first-person camera |
| [Controls](ast/controls.png) | Aim sensitivity, sprint, driving, and weapon switching |

In game, press <kbd>Esc</kbd> and select **Morfin** to adjust settings. Press <kbd>F9</kbd> to cycle through the performance overlays.

## Renderer

**DirectX 12** is the default in the launcher and on the command line. To try the experimental Vulkan path, choose **Vulkan** under **General**. It handles selected passes and final SDR composition while DirectX 12 renders the scene.

You can also select a renderer from PowerShell. Include the game folder to skip the launcher.

```powershell
.\Morfin.exe "D:\Games\GTA VI"
.\Morfin.exe --dx12
.\Morfin.exe --vulkan
```

### Image quality on DirectX 12

Morfin uses the Series S profile by default. To try the Series X settings for terrain, shadows, lighting and water, set `console_profile` under `[display]` in [config.toml](config/config.example.toml) next to `Morfin.exe`.

```toml
[display]
console_profile = "series-x"
```

Series X defaults to 1920 × 1080. To run either profile at 1440p, add `resolution = "2560x1440"` under `[display]` in `config.toml` and restart Morfin. Use `"1920x1080"` for 1080p. The launcher reads this setting before the game creates its display buffers. `LARP_RESOLUTION` takes precedence. Keep resolution and DLSS mode fixed when comparing profiles.

For a sharper picture, select **DLSS** in **Graphics** and change **Quality mode**. At 1080p, each step gives the renderer more pixels to work with.

| Quality mode | Render resolution | Output |
| --- | ---: | ---: |
| Quality | 1280 × 720 | 1920 × 1080 |
| Ultra Quality | 1472 × 832 | 1920 × 1080 |
| Native (DLAA) | 1920 × 1080 | 1920 × 1080 |
| Quality | 1712 × 960 | 2560 × 1440 |

Native mode is experimental on Series S. Compare the same stretch of road with frame generation off. Check thin branches and roof tiles, then watch frame times as you turn the camera.

The [DLSS Quality profile](config/dlss-quality.ini) raises the texture distance settings for buildings and distant models by 50% over the Series S defaults. It uses medium detail for trees, distant stand-ins and transparent shadows, with high global illumination. Motion blur, depth of field and heat haze are off. Copy the entries you want into `%LOCALAPPDATA%\Morfin\Windows\data\7952987A\settings.ini` while the game is closed. Use the launcher setting above to choose the output resolution.

World textures use up to 16× anisotropic filtering and adjust mip selection to the render resolution. Set `LARP_ANISO_16=0` and `LARP_MIP_BIAS=0` to compare against the game's own filtering.

For distant trees, try `tree_lod_distance = 1.25` under `[display]` in `config.toml`. This keeps the detailed tree models visible farther down the road. The default is `1`. Increase it in steps of `0.25` and check your frame times in wooded areas.

To reduce the warm cast in SDR, add `colour_filter = true` to the same section and restart. Morfin adjusts white balance, vibrance and contrast on the world image before drawing the HUD. It skips HDR and frames without a separate UI layer. To tune the effect, place a `colour.toml` file beside `Morfin.exe`. For example, `temperature = 0.5` halves the default temperature correction.

With DLSS frame generation active, F9 shows the output rate above the render rate. The low FPS readings use rendered frames.

### Vulkan frame preview

From a source build, pass a title frame number and the game folder to open an eight-second preview in a separate window.

```powershell
.\Morfin.exe --vk-frame 4030 "D:\Games\GTA VI"
```

The preview draws the largest supported mesh pass into six Vulkan color targets with its own depth and stencil. It shows the first material attachment before lighting. The game continues on DirectX 12 and supplies the input buffers and textures. The preview never reads the game's finished image or writes its results back.

Vulkan stores geometry in sparse device memory and uploads texture layers and mip levels into its own image heap. The log lists draw commands, missing views, uploaded bytes and bound geometry pages. These figures cover the preview pass only. Loading times and camera position can change the draw list even at the same frame number.

Set `MORFIN_VK_FRAME_STATS=1` to measure the percentage of pixels with a nonzero value in the first material attachment. Set `MORFIN_VK_FRAME_OUT` to a new PNG path to save that attachment and report the same measurement. Leave both unset to skip the readback.

## Files and logs

Morfin stores saves, cached shaders, and your game folder preference in `%LOCALAPPDATA%\Morfin\Windows`. For manual overrides, copy [config.example.toml](config/config.example.toml) to `config.toml` next to `Morfin.exe`.

The startup log uses green for successful steps, yellow for warnings, and red for failures. Redirected logs use plain text. Set `MORFIN_COLOR=never` to disable color in the console.

For full paths, memory addresses, and import counts, run these commands in a new PowerShell window.

```powershell
$env:MORFIN_VERBOSE = '1'
.\Morfin.exe
```

## Build from source

Install rustup, the Visual Studio C++ Build Tools, and a Windows SDK that includes the x64 DirectX Shader Compiler (`dxc.exe`). The repository pins the Rust toolchain.

```powershell
git clone https://github.com/xmorvay/Morfin.git
cd Morfin
cargo xtask build
cargo xtask runtimes
.\dist\Morfin\Morfin.exe
```

The build goes into `dist\Morfin`. The `runtimes` command downloads the required libraries and verifies their SHA-256 hashes. To use another output folder, pass `--destination` to both commands.

<details>
<summary>Tests and GPU checks</summary>

```powershell
cargo test --locked -p morfin -p morfin-vk -p morfin-text -p xtask
.\dist\Morfin\Morfin.exe --check
.\dist\Morfin\Morfin.exe --check-compose
```

</details>

[License](LICENSE) · [Third-party notices](THIRD-PARTY.md)
