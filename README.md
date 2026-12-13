<h1 align="center">Morfin</h1>

<p align="center">An Xbox Series runtime for Windows x64</p>

Morfin runs the original game code on your CPU and translates graphics work for Direct3D 12

[Getting started](#getting-started) &middot; [Shader translation](#shader-translation) &middot; [Recompiling a shader](#recompiling-a-shader) &middot; [Settings](#settings) &middot; [Building from source](#building-from-source)

## Shader translation

### What changes when a shader moves to the PC?

Take a 32bit addition from a small compute shader. These three GFX10 instructions add two inputs and write the result to a buffer

```asm
s_add_u32 s7, s0, s1
v_mov_b32 v0, s7
buffer_store_dword v0, v0, s[8:11], 0
```

Here is the corresponding arithmetic from Morfin's DirectX Intermediate Language (DXIL) output

```llvm
%4 = extractvalue %dx.types.CBufRet.i32 %3, 0
%5 = extractvalue %dx.types.CBufRet.i32 %3, 1
%6 = add i32 %4, %5
```

The first two lines read the inputs from a constant buffer. The third adds them. The buffer store later uses **%6** directly, so the register move needs no separate instruction in the output.

### How does Morfin get there?

The [loader](crates/morfin-loader/src/lib.rs) can run x64 CPU instructions directly. GPU instructions need a different path.

Morfin [decodes the GFX10 instructions](crates/morfin-shader/src/gfx10/mod.rs) and tracks what each register holds. It reconstructs branches, identifies the buffers the shader uses and maps the inputs and outputs for each shader stage.

These are the four passes in the [compute shader test](crates/morfin-shader/tests/scalar_scc.rs#L84-L97). Error handling is shortened here for clarity

```rust
let p = ir::build(&native.code, native.wave64, native.vgprs)?;
let st = structure::structure(&p)?;
let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
let io = io::raise(&p, &native)?;
```

The [emitter](crates/morfin-shader/src/emit/mod.rs) turns that information into a Shader Model 6.6 program. The graphics driver compiles the DXIL for the GPU in your PC.

The addition above comes from a small variation of the test shader that writes the sum itself. The Windows SDK validator accepted the generated DXIL.

## Recompiling a shader

### Which pixels belong to a strand of hair?

For some shaders Morfin ships a replacement written in HLSL. The Windows build compiles these files with the DirectX Shader Compiler (DXC).

The [hair visibility shader](shaders/replace/2d0cace65bc05bb2.pixel.hlsl#L57-L76) starts with a group of four pixels. The last bit of each coordinate tells the shader which of the four positions it is shading

```hlsl
uint px = uint(inp.pos.x);
uint py = uint(inp.pos.y);
uint quadBit = 1u << ((px & 1u) | ((py & 1u) << 1u));
```

The shader checks that position against a coverage mask. If the bit is clear it can discard the pixel before reading the frame data

```hlsl
[branch]
if (((maskWord >> 24u) & quadBit) == 0u)
{
    discard;
    return uint2(0u, 0u);
}
```

### What did the compiler keep?

These lines come from the compiled pixel shader. **%21** holds the bit for the current pixel and **%49** holds the mask word

```llvm
%50 = lshr i32 %49, 24
%51 = and i32 %50, %21
%52 = icmp eq i32 %51, 0
br i1 %52, label %53, label %54, !dx.controlflow.hints !26
```

Follow block **37** in the graph below. If the test succeeds the shader jumps to **53** and discards the pixel. Otherwise it continues through **54** to a second visibility test.

![Path tree and control flow graph extracted from the compiled hair visibility shader](docs/shader-flow.png)

The tree on the left repeats a block each time another path reaches it. The graph on the right draws each of the 12 blocks once. The shaded blocks discard pixels. Block **92** packs the surviving pixel's depth and strand data into two 32bit values.

<details>
<summary>Rebuild the pixel shader and inspect the output</summary>

Run these commands from the repository root in PowerShell with dxc.exe on your path

```powershell
$source = "shaders/replace/2d0cace65bc05bb2.pixel.hlsl"
$output = Join-Path $env:TEMP "morfin-hair.dxil"

dxc -nologo -T ps_6_6 -E main -HV 2021 -O3 -Qstrip_reflect $source -Fo $output
dxc -dumpbin $output
```

The flags match the [Windows build](apps/morfin/build.rs#L107-L115). The graph uses the branch targets from the dump. Block numbers can change between compiler versions.

</details>

## Getting started

You'll need your own copy of build **1.0.2.1**

Open **morfin-launcher.exe** and choose your game folder. Install any graphics components the launcher reports as missing, then click **Play**.

The [default profile](settings-example.ini) opens a borderless 1080p window using Series X settings. Press **F10** to adjust the picture while you play.

## Settings

### Keyboard and subtitles

The [default layout](bindings-trq.ini) follows Turkish Q. Hold Shift to sprint, press Caps Lock to focus and use Space for the handbrake. Edit **bindings.ini** in your installation folder to change the controls.

Turkish menus and subtitles are on by default. To restore the original text, set **enabled = 0** in [tr_yama.ini](subtitles/native/tr_yama.ini) and restart the game. The original voice recordings stay the same.

### Spotify and Discord

Choose a playlist in Spotify for Windows and tune the radio to Spotify. Playback resumes where you left off. The radio shows the track and artist.

Start the game from the launcher with Discord open to share your activity and elapsed time. You can disable activity sharing in Discord.

## Building from source

Install Rust through rustup, Visual Studio Build Tools with the C++ workload, the Windows SDK and the x64 DirectX Shader Compiler. The [launcher](launcher) also needs Node.js 24, pnpm and WebView2.

Run the build script from the repository root in PowerShell

```powershell
.\build.ps1
```

The script creates **Morfin-play** beside the repository. If that folder already exists, use the **Destination** parameter to choose a new one.

[Release notes](CHANGELOG.md) &middot; [Development checks](scripts/check.ps1) &middot; [GNU GPL v3.0 or later](LICENSE) &middot; [Credits](CREDITS.md)

<p align="center"><em>Thanks to Sam Altman</em></p>
