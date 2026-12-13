<h1 align="center">Morfin</h1>

<p align="center"><strong>A Windows runtime for Xbox Series software</strong></p>

Morfin runs the original x86-64 code on your PC. It supplies the platform services the software expects and translates graphics work for Direct3D 12. This version supports build 1.0.2.1. You'll need your own game files.

* [Getting started](#getting-started)
* [How Morfin works](#how-morfin-works)
  * [Drawing a frame with three vertices](#drawing-a-frame-with-three-vertices)
  * [Combining the scene and the interface](#combining-the-scene-and-the-interface)
* [Controls and subtitles](#controls-and-subtitles)
* [Music and activity](#music-and-activity)
* [Building from source](#building-from-source)

## Getting started

Open **morfin-launcher.exe** and select your game folder. The launcher checks for missing graphics components. Install any it lists, then click **Play**.

The [default profile](settings-example.ini) uses Series X settings in a borderless 1080p window. Press **F10** to change the graphics settings while you play.

## How Morfin works

The PC and the console share a CPU instruction set. The [loader](crates/morfin-loader/src/lib.rs) maps the executable into a Windows process. When the program calls a system function, [Morfin](crates/morfin-hle/src/lib.rs) passes compatible calls to Windows and handles console services such as input and storage itself.

Graphics require a separate translation step. Some shaders contain instructions specific to the console GPU. The [shader translator](crates/morfin-shader/src/lib.rs) reads the GFX10 program and [emits DXIL](crates/morfin-shader/src/emit/mod.rs), a shader format Direct3D 12 accepts.

Once the scene is ready, Morfin still has to display it in a window. Two short excerpts from [planes.rs](crates/morfin-gpu/src/planes.rs) show how that last step works.

### Drawing a frame with three vertices

A window has four corners. Why does the [draw call](crates/morfin-gpu/src/planes.rs#L314) ask for just three vertices?

```rust
list.DrawInstanced(3, 1, 0, 0);
```

The [vertex shader](crates/morfin-gpu/src/planes.rs#L41-L46) uses the vertex index to calculate both the texture coordinates and the position of each corner.

```hlsl
Corner corner(uint i : SV_VertexID) {
    Corner c;
    c.uv = float2(float(i & 1), float(i >> 1)) * 2.0;
    c.at = float4(c.uv.x * 2.0 - 1.0, 1.0 - c.uv.y * 2.0, 0.0, 1.0);
    return c;
}
```

For indices 0, 1 and 2, the texture coordinates are (0, 0), (2, 0) and (0, 2). The triangle extends beyond the right and bottom edges of the window. The viewport clips the excess, leaving a rectangle that samples the full texture.

![An oversized triangle, the viewport inside it and the resulting rectangular image](docs/triangle.svg)

### Combining the scene and the interface

The game can supply a single image or send the scene and interface separately. In the second case, the scene sets the output size. Morfin scales the interface to fit, so a 4K menu can sit over a 1080p scene.

![Illustration of a landscape and a separate interface layer combined in one frame](docs/planes.svg)

The [pixel shader](crates/morfin-gpu/src/planes.rs#L52-L54) samples each layer at the same relative position. The interface already stores its colors multiplied by opacity. A transparent pixel leaves the scene untouched, while an opaque one replaces it.

## Controls and subtitles

Morfin ships with a [Turkish Q layout](bindings-trq.ini). Hold Shift to sprint, press Caps Lock to focus and use Space for the handbrake. To remap a key, edit **bindings.ini** in your installation folder.

Menus and subtitles are in Turkish by default. The original dialogue audio is unchanged. To restore the original text, set **enabled = 0** in [tr_yama.ini](subtitles/native/tr_yama.ini) and restart the game.

## Music and activity

Choose a playlist in Spotify for Windows, then tune the radio to Spotify. Playback resumes where you left off. The radio shows the track and artist, and the music slider adjusts playback volume.

If Discord is open, the launcher starts Rich Presence automatically. Your profile shows your current activity and elapsed time. You can turn off activity sharing in Discord.

## Building from source

Install Rust through rustup, Visual Studio Build Tools with the C++ workload, the Windows SDK and the x64 DirectX Shader Compiler. The [launcher](launcher) also needs Node.js 24, pnpm and WebView2.

Run the build script from the repository root in PowerShell.

```powershell
.\build.ps1
```

The script creates **Morfin-play** beside the repository. If that folder already exists, use the **Destination** parameter to choose a new location.

See the [changelog](CHANGELOG.md) for release notes and [check.ps1](scripts/check.ps1) for development checks.

## License

[GNU GPL v3.0 or later](LICENSE) &middot; [Credits](CREDITS.md)

<p align="center"><em>Thanks to Sam Altman</em></p>
