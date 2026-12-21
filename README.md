<p align="center">
  <img src="ast/morfin.png" width="150" alt="Morfin">
</p>
<p align="center">
  <a href="https://github.com/xmorvay/Morfin/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/xmorvay/Morfin?label=Version&amp;style=flat-square&amp;color=bd1022&amp;labelColor=343438"></a>
  <a href="https://github.com/xmorvay/Morfin/stargazers"><img alt="GitHub stars" src="https://img.shields.io/github/stars/xmorvay/Morfin?label=Stars&amp;style=flat-square&amp;color=bd1022&amp;labelColor=343438"></a>
  <a href="https://github.com/xmorvay/Morfin/releases/tag/v0.9.0"><img alt="Morfin.exe in v0.9.0, 9.46 MiB" src="https://img.shields.io/badge/Morfin.exe-9.46%20MiB-bd1022?style=flat-square&amp;labelColor=343438"></a>
  <a href="https://github.com/xmorvay/Morfin/search?l=rust"><img alt="Rust 1.100.1" src="https://img.shields.io/badge/Rust-1.100.1-bd1022?style=flat-square&amp;labelColor=343438"></a>
</p>
<p align="center">
  <a href="https://github.com/xmorvay/Morfin/releases/latest"><strong>Download for Windows x64</strong></a> &nbsp;·&nbsp;
  <a href="#build-from-source">Build from source</a> &nbsp;·&nbsp;
  <a href="KEYBINDS.txt">Key bindings</a>
</p>

Morfin runs Grand Theft Auto VI build `1.0.2.1` on Windows x64. It includes a Rust launcher, in-game graphics settings, and a frame-time monitor. You supply the game files.

![The Windows launcher on the main branch](ast/launcher.png)

## Getting started

**Release 0.9.0** ships with the original settings window. The launcher pictured above is available on `main`.

1. Download the **FULL** archive and extract the `Morfin` folder to a new location.
2. Run `MorfinSetup.exe` once. It downloads the required runtimes and verifies their SHA-256 checksums.
3. Drag your game folder onto `Morfin.exe`. The first launch can take a few minutes while shaders compile.

With a build from `main`, open `Morfin.exe`, choose **Select game folder**, then click **Play**. Use **Settings** to switch renderers or adjust texture resolution, draw distance, and controls. The launcher remembers the folder on this PC.

In game, press <kbd>Esc</kbd> and select **Morfin** to open settings. Press <kbd>F9</kbd> to cycle the performance display.

## Rendering

Hybrid mode runs selected passes and final composition in Vulkan. D3D12 still draws most of the world, including buildings, vehicles, and roads. The Vulkan mesh tests run separately from the visible frame.

| Option | Rendering path |
| --- | --- |
| `--play-native` | Hybrid, with selected Vulkan passes and SDR composition |
| `--play-compose` | D3D12 scene with Vulkan SDR composition |
| `--play` | D3D12 reference |

Run these commands from the folder containing `Morfin.exe`. Substitute the path to your own installation.

```powershell
$game = "D:\Games\GTA VI"
.\Morfin.exe --check-game $game
.\Morfin.exe --play-native $game
```

To check the GPU and shared texture support without starting the game, run `.\Morfin.exe --check` and `.\Morfin.exe --check-compose`.

## Configuration

The launcher writes `config.toml` next to `Morfin.exe`. To edit it by hand, start with [config.example.toml](config.example.toml). This example keeps full-resolution textures and the default tree distance.

```toml
[launcher]
renderer = "hybrid"

[display]
texture_detail = "full"
tree_lod_distance = 1
small_objects = "default"
load_ray_tracing = true
```

Saves, caches, and local preferences live under `%LOCALAPPDATA%\Morfin\Windows` by default. Back up your saves before switching builds.

## Build from source

Install Rust through rustup, the Visual Studio C++ build tools, and a Windows SDK that includes the x64 DirectX Shader Compiler (`dxc.exe`). The repository pins the Rust toolchain.

```powershell
git clone https://github.com/xmorvay/Morfin.git
cd Morfin
cargo test --locked -p morfin -p morfin-vk -p morfin-text -p xtask
cargo xtask build
cargo xtask runtimes
.\dist\Morfin\Morfin.exe
```

The build creates `dist\Morfin`. For a second build, pass the same `--destination` path to both `xtask` commands and choose a new folder.

<details>
<summary><strong>Source map</strong></summary>

| Path | Contents |
| --- | --- |
| `apps/morfin` | Windows launcher, settings, and pause menu |
| `ast` | Artwork, icons, and fonts |
| `x64/heart` | Configuration and shared runtime services |
| `x64/formats` | File formats and texture decoding |
| `x64/game` | Game integration and text resources |
| `x64/gpu`, `x64/shader`, `x64/vk` | GPU commands, shader translation, and Vulkan rendering |
| `x64/host`, `x64/bridge` | Windows host and shared graphics resources |
| `xtask` | Builds, packaging, and runtime installation |

</details>

[License](LICENSE) · [Third-party notices](THIRD-PARTY.md)
