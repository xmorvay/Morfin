<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="ast/banner-dark.svg">
    <img src="ast/banner.svg" width="100%" alt="Morfin">
  </picture>
</h1>

<p align="center"><em>Windows x64</em> &nbsp; &middot; &nbsp; DirectX 12 &nbsp; &middot; &nbsp; Experimental Vulkan composition</p>

<p align="center"><a href="https://github.com/xmorvay/Morfin/releases/download/v0.10.0/Morfin-0.10.0-win-x64.zip">Download 0.10.0</a> &nbsp; &middot; &nbsp; <a href="#speed">Speed</a> &nbsp; &middot; &nbsp; <a href="#play">Play</a> &nbsp; &middot; &nbsp; <a href="#shaders">Shaders</a> &nbsp; &middot; &nbsp; <a href="#from-src">Build from source</a></p>

![Morfin launcher](ast/launcher.png)

<br>

<a name="speed"></a>

## <picture><source media="(prefers-color-scheme: dark)" srcset="ast/head/speed-dark.svg"><img src="ast/head/speed.svg" height="32" alt="Speed"></picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="ast/speed-dark.webp">
  <img src="ast/speed.webp" width="100%" alt="Earlier 1080p benchmark. Vodka 0.9.0 averaged 51.8 FPS and a preview of Morfin 0.10.0 averaged 63.4 FPS.">
</picture>

The chart shows an earlier 1080p benchmark at a render resolution of 1696 × 960. Results vary by scene. Press **F9** to check frame times and VRAM use on your system. With DLSS Frame Generation enabled, the counter includes only the extra frames that DLSS reports as presented.

<br>

<a name="play"></a>

## <picture><source media="(prefers-color-scheme: dark)" srcset="ast/head/play-dark.svg"><img src="ast/head/play.svg" height="32" alt="Play"></picture>

Morfin requires your own copy of Grand Theft Auto VI, build `1.0.2.1`.

1. [Download the Windows x64 package](https://github.com/xmorvay/Morfin/releases/tag/v0.10.0) and extract the full `Morfin` folder.
2. Run `MorfinSetup.exe` once to download and verify the required libraries.
3. Open `Morfin.exe`, choose the folder containing `MicrosoftGame.config`, and click **Play**.

Press **Esc → Morfin** to adjust graphics and input settings. The launcher remembers your game folder.

To launch directly from PowerShell, pass the game folder on the command line.

```powershell
.\Morfin.exe "D:\Games\GTAVI"
.\Morfin.exe --dx12 "D:\Games\GTAVI"
.\Morfin.exe --vulkan "D:\Games\GTAVI"
```

DirectX 12 is the default. The experimental `--vulkan` option uses Vulkan for the final composition pass. DirectX 12 still renders the game world.

<br>

<a name="shaders"></a>

## <picture><source media="(prefers-color-scheme: dark)" srcset="ast/head/shaders-dark.svg"><img src="ast/head/shaders.svg" height="32" alt="Shaders"></picture>

Morfin extracts each shader program from its container, reconstructs control flow and resource bindings, then emits and validates DXIL.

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
let program    = larp_shader::spill::build(p)?;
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

See [translate.rs](x64/host/apps/larp/src/translate.rs) for the complete translation pass.

<br>

<a name="from-src"></a>

## <picture><source media="(prefers-color-scheme: dark)" srcset="ast/head/from-src-dark.svg"><img src="ast/head/from-src.svg" height="32" alt="From Src"></picture>

Install Rust with rustup, the MSVC build tools, and a Windows SDK that includes `dxc.exe`.

```powershell
git clone https://github.com/xmorvay/Morfin.git
cd Morfin
cargo xtask build
cargo xtask runtimes
```

The build writes a fresh installation to `dist/Morfin`. If that folder already exists, pass a new `--destination` to both commands.

<br>

[License](LICENSE) &nbsp; &middot; &nbsp; [Third party notices](THIRD-PARTY.md) &nbsp; &middot; &nbsp; [Key bindings](config/KEYBINDS.txt)
