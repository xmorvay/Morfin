<h1 align="center">
  <img src="ast/morfin.png" width="120" alt="">
  <br>
  Morfin
</h1>

<p align="center"><em>x64 recompilation</em> &nbsp; ~ &nbsp; vulkan and directX</p>

<p align="center"><a href="https://github.com/xmorvay/Morfin/releases/download/v0.9.0/Morfin-0.9.0-win-x64-r6.zip">Download</a> &nbsp; &middot; &nbsp; <a href="#usage">Usage</a> &nbsp; &middot; &nbsp; <a href="#shaders">Shaders</a> &nbsp; &middot; &nbsp; <a href="#build">Build</a> &nbsp; &middot; &nbsp; <a href="docs/GUIDE.md">Guide</a></p>

![Morfin launcher](ast/launcher.png)

## Start

Run `MorfinSetup.exe` once then open `Morfin.exe` and hit **Play**

Bring your own copy of game build `1.0.2.1`

## Usage

```powershell
.\Morfin.exe "D:\Games\Game"
.\Morfin.exe --dx12
.\Morfin.exe --vulkan
```

Drop a `config.toml` next to the exe to make it yours

```toml
[display]
console_profile   = "series-s"
resolution        = "2560x1440"
tree_lod_distance = 1.25
colour_filter     = true

[input]
key_binds         = "tr-q"
```

## Shaders

Console shaders go in and PC shaders come out

<p align="center"><code>Xbox GFX10</code> &nbsp; → &nbsp; <code>IR</code> &nbsp; → &nbsp; <code>your GPU</code></p>

### Unpack

Open the container and pull out every native program

```rust
let container = Container::parse(&bytes)?;
let dxil      = container.part(FourCC::DXIL)?.data;
let programs  = native_programs(dxil)?;
```

### Analyze

Lift each program to IR then recover its flow, resources and I/O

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

### Emit

Write the host shader and let the validator have the last word

```rust
let mut shader = emit::emit(
    &container, p, &program,
    &structured, &io, &resources,
)?;

validator.validate(&mut shader.dxil)?;
```

Snippets are trimmed, the full pass lives in [translate.rs](x64/host/apps/larp/src/translate.rs)

## Build

You need rustup, the MSVC build tools and a Windows SDK that has `dxc.exe`

```powershell
git clone https://github.com/xmorvay/Morfin.git
cd Morfin
cargo xtask build
cargo xtask runtimes
```

## Experimental

> vulkan is still in the oven so directX 12 stays the default

[License](LICENSE) &nbsp; &middot; &nbsp; [Third party notices](THIRD-PARTY.md) &nbsp; &middot; &nbsp; [Key bindings](config/KEYBINDS.txt)
