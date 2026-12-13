<h1 align="center">Morfin</h1>

<p align="center">An Xbox Series runtime for Windows x64</p>

<p align="center"><a href="#getting-started">Getting started</a> &nbsp; &middot; &nbsp; <a href="#shader-translation">Shader translation</a> &nbsp; &middot; &nbsp; <a href="#building-from-source">Building from source</a></p>

<br>

## Shader translation

Morfin runs the original CPU instructions directly on your PC

The [shader translator](crates/morfin-shader/src/lib.rs) decodes the Xbox GPU instructions and follows the values held in each register

It then [emits DXIL](crates/morfin-shader/src/emit/mod.rs) for Direct3D 12 so the graphics driver can compile the shader for your GPU

<br>

### Why add zero?

Some NVIDIA drivers can return stale data when a pixel shader reads a fixed row of constants

On screen this can make objects flicker or turn black

Morfin keeps the same row but changes how the shader addresses it

![Two expression trees showing a direct buffer read and a read with a runtime offset](docs/nvidia-read.png)

The [NVIDIA graphics path](crates/morfin-shader/src/emit/lower.rs#L5085-L5109) reduces to this expression in pseudocode

```text
(load buffer
    (add row
         (read host_zero)))
```

The trick is **when** the value becomes known

Morfin supplies a [32bit zero](crates/morfin-shader/src/emit/shader.rs#L253-L261) at runtime so the compiler sees a variable index while the GPU still reads the intended row

[Compute shaders skip this step](crates/morfin-shader/src/emit/lower.rs#L2897-L2906)

<br>

### When does Morfin recompile a shader?

Some shaders have a [replacement written in HLSL](shaders/replace)

The [Windows build](apps/morfin/build.rs#L107-L115) uses the DirectX Shader Compiler to turn those files into DXIL ahead of time

An edit to a replacement takes effect after you rebuild and install the updated shader files

<br>

## Getting started

Open **morfin-launcher.exe** and select the folder containing your copy of build **1.0.2.1**

Install any missing components listed by the launcher and choose **Play**

Press **F10** to adjust the [default 1080p profile](settings-example.ini) during play

### Controls and language

Edit **bindings.ini** to customize the [Turkish Q layout](bindings-trq.ini)

Turkish menus and subtitles are enabled by default with the original voice recordings

To restore the original text set **enabled = 0** in [the translation settings](subtitles/native/tr_yama.ini) and restart the game

### Spotify and Discord

Choose a playlist in Spotify for Windows and tune the radio to **Spotify** to resume playback

Open Discord before launching the game to share your activity and elapsed time through Rich Presence

<br>

## Building from source

**Runtime** &nbsp; Rust and Visual Studio Build Tools with the C++ workload<br>
**Graphics** &nbsp; Windows SDK and the x64 DirectX Shader Compiler<br>
**[Launcher](launcher)** &nbsp; Node.js 24 with pnpm and WebView2

Run **.\build.ps1** in PowerShell from the repository root

The script creates **Morfin-play** beside the repository and leaves existing installations untouched

Use the **Destination** parameter to choose another folder

<br>

[Release notes](CHANGELOG.md) &middot; [Development checks](scripts/check.ps1) &middot; [GNU GPL v3.0 or later](LICENSE) &middot; [Credits](CREDITS.md)

<p align="center"><em>Thanks to Sam Altman</em></p>
