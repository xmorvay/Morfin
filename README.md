<h1 align="center">
  <img src="ast/morfin.png" width="120" alt="">
  <br>
  Morfin
</h1>

<p align="center"><em>x64 recompilation</em> &nbsp; ~ &nbsp; Vulkan and D3D12</p>

<p align="center"><a href="https://github.com/xmorvay/Morfin/releases/download/v0.9.0/Morfin-0.9.0-win-x64-r6.zip">Download</a> &nbsp; &middot; &nbsp; <a href="#usage">Usage</a> &nbsp; &middot; &nbsp; <a href="#compile">Compile</a> &nbsp; &middot; &nbsp; <a href="docs/GUIDE.md">Guide</a> &nbsp; &middot; &nbsp; <a href="config/KEYBINDS.txt">Key bindings</a></p>

![Morfin launcher](ast/launcher.png)

> **Experimental**
>
> Vulkan is still in development. DirectX 12 is the default.

## Start

1. Run `MorfinSetup.exe`
2. Open `Morfin.exe` and click **Play**
3. Select your game folder

You need your own copy of game build `1.0.2.1`. <kbd>Esc</kbd> opens settings in game and <kbd>F9</kbd> cycles the overlays.

## Usage

```asm
Morfin.exe  <folder>                  ; open the game directly
Morfin.exe  --dx12                    ; Direct3D 12 (default)
Morfin.exe  --vulkan                  ; Vulkan composition, D3D12 scene
Morfin.exe  --vk-frame 4030 <folder>  ; preview one frame in Vulkan
Morfin.exe  --check                   ; check the GPU
Morfin.exe  --check-compose           ; verify D3D12 and Vulkan sharing
```

## Config

Place `config.toml` next to `Morfin.exe`. Start from the [example](config/config.example.toml).

```toml
[display]
console_profile   = "series-s"     # "series-s" or "series-x"
resolution        = "2560x1440"    # DirectX 12 output
tree_lod_distance = 1.25           # 1 to 10, steps of 0.25
colour_filter     = true           # natural light in SDR

[input]
key_binds         = "tr-q"         # "tr-q" or "built-in"
```

## Internals

Renderer selection in [main.rs](apps/morfin/src/main.rs)

```rust
fn flag(s: &str) -> Option<Renderer> {
    match s {
        "--vulkan" => Some(Renderer::Vulkan),
        "--dx12" => Some(Renderer::Dx12),
        _ => None,
    }
}
```

SDR grading in [grade.hlsl](x64/host/crates/larp-gpu/src/planes/grade.hlsl)

```hlsl
float high = max(c.r, max(c.g, c.b));
float low = min(c.r, min(c.g, c.b));
float chroma = (high - low) / max(high, 1e-6);
float factor = SATURATION * (1.0 + VIBRANCE * (1.0 - chroma));
float y = dot(c, luma);
c = saturate(y + (c - y) * factor);
```

## Compile

Requires rustup, Visual Studio C++ Build Tools and a Windows SDK with `dxc.exe`.

```powershell
git clone https://github.com/xmorvay/Morfin.git
cd Morfin
cargo xtask build
cargo xtask runtimes
.\dist\Morfin\Morfin.exe
```

[License](LICENSE) &nbsp; &middot; &nbsp; [Third party notices](THIRD-PARTY.md)
