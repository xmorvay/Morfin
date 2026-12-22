<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="ast/banner-dark.svg">
    <img src="ast/banner.svg" width="100%" alt="Morfin">
  </picture>
</h1>

<p align="center"><em>x64 recompilation</em> &nbsp; ~ &nbsp; vulkan and directX</p>

<p align="center"><a href="https://github.com/xmorvay/Morfin/releases/download/v0.9.0/Morfin-0.9.0-win-x64-r6.zip">Download</a> &nbsp; &middot; &nbsp; <a href="#speed">Speed</a> &nbsp; &middot; &nbsp; <a href="#play">Play</a> &nbsp; &middot; &nbsp; <a href="#shaders">Shaders</a> &nbsp; &middot; &nbsp; <a href="#from-src">From Src</a></p>

![Morfin launcher](ast/launcher.png)

<br>

<a name="speed"></a>

## <picture><source media="(prefers-color-scheme: dark)" srcset="ast/head/speed-dark.svg"><img src="ast/head/speed.svg" height="32" alt="Speed"></picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="ast/speed-dark.webp">
  <img src="ast/speed.webp" width="100%" alt="Vodka 0.9.0 runs at 51.8 fps and Morfin 0.10.0 at 63.4 fps at 1080p 1696x960, about 22% more frames">
</picture>

<br>

<a name="play"></a>

## <picture><source media="(prefers-color-scheme: dark)" srcset="ast/head/play-dark.svg"><img src="ast/head/play.svg" height="32" alt="Play"></picture>

Run `MorfinSetup.exe` once then open `Morfin.exe` and hit **Play**

Bring your own copy of game build `1.0.2.1`

```powershell
.\Morfin.exe "D:\Games\Game"
.\Morfin.exe --dx12
.\Morfin.exe --vulkan
```

> vulkan is still in the oven so directX 12 stays the default

<br>

<a name="shaders"></a>

## <picture><source media="(prefers-color-scheme: dark)" srcset="ast/head/shaders-dark.svg"><img src="ast/head/shaders.svg" height="32" alt="Shaders"></picture>

Console shaders go in and PC shaders come out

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

Snippets are trimmed, the full pass lives in [translate.rs](x64/host/apps/larp/src/translate.rs)

<br>

<a name="from-src"></a>

## <picture><source media="(prefers-color-scheme: dark)" srcset="ast/head/from-src-dark.svg"><img src="ast/head/from-src.svg" height="32" alt="From Src"></picture>

You need rustup, the MSVC build tools and a Windows SDK that has `dxc.exe`

```powershell
git clone https://github.com/xmorvay/Morfin.git
cd Morfin
cargo xtask build
cargo xtask runtimes
```

<br>

[License](LICENSE) &nbsp; &middot; &nbsp; [Third party notices](THIRD-PARTY.md) &nbsp; &middot; &nbsp; [Key bindings](config/KEYBINDS.txt)
