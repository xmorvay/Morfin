<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="ast/banner-dark.svg">
    <img src="ast/banner.svg" width="100%" alt="Morfin">
  </picture>
</h1>

<p align="center"><em>Windows x64</em> &nbsp; &middot; &nbsp; DirectX 12 &nbsp; &middot; &nbsp; Vulkan</p>

<p align="center"><a href="https://github.com/xmorvay/Morfin/releases/download/v0.10.1/Morfin-0.10.1-win-x64.exe">Windows installer</a> &nbsp; &middot; &nbsp; <a href="https://github.com/xmorvay/Morfin/releases/download/v0.10.1/Morfin-0.10.1-win-x64.zip">Portable ZIP</a> &nbsp; &middot; &nbsp; <a href="#speed">Speed</a> &nbsp; &middot; &nbsp; <a href="#play">Play</a> &nbsp; &middot; &nbsp; <a href="#shaders">Shaders</a> &nbsp; &middot; &nbsp; <a href="#from-src">Build from source</a></p>

![Morfin launcher](ast/launcher.png)

<br>

<a name="speed"></a>

## <picture><source media="(prefers-color-scheme: dark)" srcset="ast/head/speed-dark.svg"><img src="ast/head/speed.svg" height="32" alt="Speed"></picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="ast/speed-dark.webp">
  <img src="ast/speed.webp" width="100%" alt="Earlier 1080p benchmark. Vodka 0.9.0 averaged 51.8 FPS and a preview of Morfin 0.10.0 averaged 63.4 FPS.">
</picture>

<br>

<a name="play"></a>

## <picture><source media="(prefers-color-scheme: dark)" srcset="ast/head/play-dark.svg"><img src="ast/head/play.svg" height="32" alt="Play"></picture>

Morfin requires your own copy of Grand Theft Auto VI, build `1.0.2.1`.

Run the [Windows installer](https://github.com/xmorvay/Morfin/releases/download/v0.10.1/Morfin-0.10.1-win-x64.exe). It verifies the required libraries and opens the launcher. Choose the folder containing `MicrosoftGame.config` and click **Play**.

For a portable installation, extract the [ZIP](https://github.com/xmorvay/Morfin/releases/download/v0.10.1/Morfin-0.10.1-win-x64.zip), run `MorfinSetup.exe` once, then open `Morfin.exe`.

Use **Esc → Morfin** for graphics and controls, or launch directly from PowerShell.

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
