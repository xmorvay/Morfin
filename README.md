<h1 align="center">
  <img src="ast/morfin.png" width="120" alt="">
  <br>
  morfin
</h1>

<p align="center"><em>x64 recompilation</em> &nbsp; ~ &nbsp; vulkan and d3d12</p>

<p align="center"><a href="https://github.com/xmorvay/Morfin/releases/download/v0.9.0/Morfin-0.9.0-win-x64-r6.zip">download</a> &nbsp; &middot; &nbsp; <a href="#usage">usage</a> &nbsp; &middot; &nbsp; <a href="#shaders">shaders</a> &nbsp; &middot; &nbsp; <a href="#build">build</a> &nbsp; &middot; &nbsp; <a href="docs/GUIDE.md">guide</a></p>

![morfin launcher](ast/launcher.png)

## start

run `MorfinSetup.exe` once then open `Morfin.exe` and hit **play**

bring your own copy of game build `1.0.2.1`

## usage

```powershell
.\Morfin.exe "D:\Games\Game"    # skip the launcher
.\Morfin.exe --dx12             # default
.\Morfin.exe --vulkan
.\Morfin.exe --check
```

`config.toml` lives next to the exe ([full example](config/config.example.toml))

```toml
[display]
console_profile   = "series-s"
resolution        = "2560x1440"
tree_lod_distance = 1.25
colour_filter     = true

[input]
key_binds         = "tr-q"
```

## shaders

xbox series shaders ship as dxbc containers that carry gfx10 machine code<br>
morfin translates that code back into shaders your gpu can run

```text
dxbc container
  └─ gfx10 code
      └─ ir
          ├─ control flow
          ├─ resources
          └─ stage i/o
              └─ host shader
                  └─ validator
```

the same path in code with error handling trimmed

```rust
let container  = Container::parse(&bytes)?;
let dxil       = container.part(FourCC::DXIL)?.data;
let programs   = native_programs(dxil)?;

// for each program
let program    = larp_shader::spill::build(p)?;
let structured = structure::structure(&program)?;
let lanes      = Some(&structured);
let resources  = resource::track(
    &program, &p.layout, p.stage, lanes,
)?;
let io         = io::raise(&program, p)?;

let mut shader = emit::emit(
    &container, p, &program,
    &structured, &io, &resources,
)?;
validator.validate(&mut shader.dxil)?;
```

the full pass lives in [translate.rs](x64/host/apps/larp/src/translate.rs) and [larp-shader](x64/host/crates/larp-shader/src/lib.rs)

## build

you need rustup, the msvc build tools and a windows sdk that has `dxc.exe`

```powershell
git clone https://github.com/xmorvay/Morfin.git
cd Morfin
cargo xtask build
cargo xtask runtimes
```

## experimental

> vulkan is still in the oven so dx12 stays the default

[license](LICENSE) &nbsp; &middot; &nbsp; [third party notices](THIRD-PARTY.md) &nbsp; &middot; &nbsp; [key bindings](config/KEYBINDS.txt)
