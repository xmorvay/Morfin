# Guide

### Vulkan

> **Experimental**

Vulkan handles selected passes and the final SDR composition. DirectX 12 still renders the scene.

Source builds can preview a single frame. This opens a separate window for eight seconds.

```text
.\Morfin.exe --vk-frame 4030 "D:\Games\Game"
```

The preview draws the largest supported mesh pass into six Vulkan color targets with its own depth and stencil, then shows the first material attachment before lighting. The game keeps running on DirectX 12 and supplies the input buffers and textures. The preview never reads the finished image or writes results back.

Geometry lives in sparse device memory. Texture layers and mip levels are uploaded into a separate image heap. The log lists draw commands, missing views, uploaded bytes and bound geometry pages for the preview pass. Load times and camera position can change the draw list, even at the same frame number.

```text
$env:MORFIN_VK_FRAME_STATS = '1'                  # percentage of nonzero pixels
$env:MORFIN_VK_FRAME_OUT   = 'D:\frame4030.png'   # save the attachment, must be a new file
```

Leave both unset to skip the readback.

## Configuration

For manual overrides, copy [config.example.toml](../config/config.example.toml) to `config.toml` next to `Morfin.exe`.

```toml
[display]
console_profile   = "series-s"    # "series-x" for higher detail
resolution        = "2560x1440"   # DirectX 12 output, omit for the profile default
tree_lod_distance = 1.25          # 1 to 10 in steps of 0.25
colour_filter     = true          # natural light for the SDR scene

[input]
key_binds = "tr-q"                # "tr-q" or "built-in"
```

### Image quality

Morfin starts with the Series S profile. The Series X profile changes terrain, shadows, lighting and water, and defaults to 1920 × 1080. Either profile runs at 1440p with `resolution = "2560x1440"`. Restart after changing it. `LARP_RESOLUTION` takes precedence over the file. Keep resolution and DLSS mode fixed when comparing profiles.

For a sharper image, select **DLSS** under **Graphics** and raise the quality mode.

| Quality mode | Render resolution | Output |
| --- | ---: | ---: |
| Quality | 1280 × 720 | 1920 × 1080 |
| Ultra Quality | 1472 × 832 | 1920 × 1080 |
| Fine detail | 1696 × 960 | 1920 × 1080 |
| Native (DLAA) | 1920 × 1080 | 1920 × 1080 |
| Quality | 1712 × 960 | 2560 × 1440 |

The [Fine detail profile](../config/dlss-detail.ini) uses DLSS at 88.5% of the output size, aligned to 16-pixel tiles. At 1080p, this renders 33% more pixels than Ultra Quality. It uses high texture quality and local shadows, medium texture streaming, volumetric lighting and grass shadows, and high global illumination. For steadier frame times, try **Ultra Quality** first if Fine detail runs below your target.

Native mode is experimental on Series S. Compare modes on the same stretch of road with frame generation off. Check thin branches and roof tiles, then watch frame times as you turn the camera. With frame generation on, the F9 overlay shows the output rate above the render rate, and the low FPS readings use rendered frames.

The [DLSS Quality profile](../config/dlss-quality.ini) raises texture distances for buildings and distant models by 50% over the Series S defaults. It uses medium detail for trees, distant stand ins and transparent shadows, with high global illumination. Motion blur, depth of field and heat haze are off. With the game closed, copy the entries you want into `%LOCALAPPDATA%\Morfin\Windows\data\7952987A\settings.ini`.

World textures use up to 16× anisotropic filtering, with mip selection matched to the render resolution. Restore the game's own filtering to compare.

```text
$env:LARP_ANISO_16 = '0'
$env:LARP_MIP_BIAS = '0'
.\Morfin.exe
```

### Colour filter

`colour_filter = true` reduces the warm cast in SDR. It adjusts the world image before the HUD is drawn, and is skipped in HDR and on frames without a separate UI layer. Tune it with a `colour.toml` next to `Morfin.exe`. These are the defaults.

```toml
temperature = 1.0     # -2.0 to 2.0
tint        = 0.0     # -1.0 to 1.0
saturation  = 1.0     #  0.0 to 2.0
vibrance    = 0.35    # -1.0 to 1.0
contrast    = 1.12    #  0.5 to 1.5
highlights  = 0.7     #  0.0 to 1.0
```

For a warmer picture with gentler contrast, copy [config/colour.example.toml](../config/colour.example.toml) to `colour.toml` beside `Morfin.exe` and restart. Rename that copy to restore the standard filter, or set `colour_filter = false` to keep the original game colors.

The Direct3D 12 pass in [grade.hlsl](../x64/host/crates/larp-gpu/src/planes/grade.hlsl) finishes with an S curve in display space.

```hlsl
float3 a = pow(e, CONTRAST);
return a / (a + pow(1.0 - e, CONTRAST));
```

## Files and logs

Saves, cached shaders and the game folder preference live in `%LOCALAPPDATA%\Morfin\Windows`.

The startup log uses green for success, yellow for warnings and red for failures. Redirected logs are plain text.

```text
$env:MORFIN_COLOR   = 'never'    # disable console colors
$env:MORFIN_VERBOSE = '1'        # full paths, memory addresses and import counts
.\Morfin.exe
```

## Tests

```text
cargo test --locked -p morfin -p morfin-vk -p morfin-text -p xtask
.\dist\Morfin\Morfin.exe --check
.\dist\Morfin\Morfin.exe --check-compose
```
