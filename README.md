<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="ast/banner-dark.svg">
    <img src="ast/banner.svg" width="100%" alt="Morfin">
  </picture>
</h1>

<p align="center"><em>Windows x64</em> &nbsp; &nbsp; &nbsp; DirectX 12 &nbsp; &nbsp; &nbsp; Vulkan</p>

<p align="center"><a href="https://github.com/xmorvay/Morfin/releases/download/v0.10.3/Morfin-0.10.3-win-x64.exe">Windows installer</a> &nbsp; &nbsp; &nbsp; <a href="https://github.com/xmorvay/Morfin/releases/download/v0.10.3/Morfin-0.10.3-win-x64.zip">portable zip</a> &nbsp; &nbsp; &nbsp; <a href="#speed">speed</a> &nbsp; &nbsp; &nbsp; <a href="#play">play</a> &nbsp; &nbsp; &nbsp; <a href="#shaders">shaders</a> &nbsp; &nbsp; &nbsp; <a href="#from-src">build from source</a></p>

![Morfin launcher](ast/launcher.png)

<br>

<a name="speed"></a>

## <picture><source media="(prefers-color-scheme: dark)" srcset="ast/head/speed-dark.svg"><img src="ast/head/speed.svg" height="32" alt="Speed"></picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="ast/speed-dark.webp">
  <img src="ast/speed.webp" width="100%" alt="1080p benchmark at 1696 × 960 with 51.8 FPS on Vodka 0.9.0 and 63.4 FPS on the Morfin 0.10.0 preview">
</picture>

<br>

<a name="play"></a>

## <picture><source media="(prefers-color-scheme: dark)" srcset="ast/head/play-dark.svg"><img src="ast/head/play.svg" height="32" alt="Play"></picture>

Requires Grand Theft Auto VI build `1.0.2.1`

**Windows installer**<br>
The installer opens the launcher when setup is complete

**Portable zip**<br>
Extract the archive and run `MorfinSetup.exe` once<br>
Start Morfin with `MorfinLauncher.exe`

Choose the folder containing `MicrosoftGame.config` and select **Play**<br>
Press **Esc → Morfin** for graphics and controls

Everything is set in the launcher, including Series S or Series X, the output resolution, upscaling, frame generation and mods

New DirectX 12 installs use the [Morfin Series S profile](config/series-s.toml) at 1080p with high resolution textures and 1.25× tree distance

Frame generation runs at 2× on supported hardware with a 120 FPS cap

Existing settings stay in place

The experimental Vulkan mode is under **Settings → General → Renderer**. It uses DirectX 12 to draw the scene and Vulkan to compose the final frame

<br>

<a name="shaders"></a>

## <picture><source media="(prefers-color-scheme: dark)" srcset="ast/head/shaders-dark.svg"><img src="ast/head/shaders.svg" height="32" alt="Shaders"></picture>

Morfin rebuilds control flow and resource bindings before it generates and validates DXIL

<p align="center"><code>Xbox GFX10</code> &nbsp; → &nbsp; <code>IR</code> &nbsp; → &nbsp; <code>your GPU</code></p>

<a name="unbox"></a>

### <picture><source media="(prefers-color-scheme: dark)" srcset="ast/head/unbox-dark.svg"><img src="ast/head/unbox.svg" height="25" alt="Unbox"></picture>

```rust
let container = Container::parse(&bytes)?;
let dxil      = container.part(FourCC::DXIL)?.data;
let programs  = native_programs(dxil)?;
```

<br>

<a name="ir"></a>

### <picture><source media="(prefers-color-scheme: dark)" srcset="ast/head/ir-dark.svg"><img src="ast/head/ir.svg" height="25" alt="IR"></picture>

```rust
let program    = morfin_host_shader::spill::build(p)?;
let structured = structure::structure(&program)?;
```

```rust
let lanes      = Some(&structured);
let resources  = resource::track(
    &program, &p.layout, p.stage, lanes,
)?;
let io         = io::raise(&program, p)?;
```

<br>

<a name="rebuild"></a>

### <picture><source media="(prefers-color-scheme: dark)" srcset="ast/head/rebuild-dark.svg"><img src="ast/head/rebuild.svg" height="25" alt="Rebuild"></picture>

```rust
let mut shader = emit::emit(
    &container, p, &program,
    &structured, &io, &resources,
)?;

validator.validate(&mut shader.dxil)?;
```

[View the shader translator](x64/host/apps/morfin-host/src/translate.rs)

<br>

<a name="from-src"></a>

## <picture><source media="(prefers-color-scheme: dark)" srcset="ast/head/from-src-dark.svg"><img src="ast/head/from-src.svg" height="32" alt="From Src"></picture>

Install Rust through rustup<br>
Use the MSVC build tools with a Windows SDK that includes `dxc.exe`

```powershell
git clone https://github.com/xmorvay/Morfin.git
cd Morfin
cargo xtask build
cargo xtask runtimes
```

The build creates `dist/Morfin`

Use `--destination` on both commands to build in a different folder

<br>

[license](LICENSE) &nbsp; &nbsp; &nbsp; [third party notices](THIRD-PARTY.md) &nbsp; &nbsp; &nbsp; [key bindings](config/KEYBINDS.txt)
