<p align="center">
  <img src="ast/morfin.png" width="150" alt="Morfin">
</p>
<p align="center">
  <a href="https://github.com/xmorvay/Morfin/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/xmorvay/Morfin?label=Version&amp;style=flat-square&amp;color=bd1022&amp;labelColor=343438"></a>
  <a href="https://github.com/xmorvay/Morfin/stargazers"><img alt="GitHub stars" src="https://img.shields.io/github/stars/xmorvay/Morfin?label=Stars&amp;style=flat-square&amp;color=bd1022&amp;labelColor=343438"></a>
  <a href="https://github.com/xmorvay/Morfin/releases/tag/v0.9.0"><img alt="Morfin.exe in the launcher package, 9.38 MiB" src="https://img.shields.io/badge/Morfin.exe-9.38%20MiB-bd1022?style=flat-square&amp;labelColor=343438"></a>
  <a href="https://github.com/xmorvay/Morfin/search?l=rust"><img alt="Rust 48.3% of code on GitHub" src="https://img.shields.io/badge/Rust-48.3%25-bd1022?style=flat-square&amp;labelColor=343438"></a>
</p>
<p align="center">
  <a href="https://github.com/xmorvay/Morfin/releases/download/v0.9.0/morfin-v0.9.0-windows-x64-LAUNCHER.zip"><strong>Download for Windows x64</strong></a> &nbsp;·&nbsp;
  <a href="#build-from-source">Build from source</a> &nbsp;·&nbsp;
  <a href="config/KEYBINDS.txt">Key bindings</a>
</p>

![Morfin launcher](ast/launcher.png)

Morfin runs Grand Theft Auto VI build `1.0.2.1` on Windows x64. You'll need your own game files.

## First launch

1. Download the [Windows x64 launcher](https://github.com/xmorvay/Morfin/releases/download/v0.9.0/morfin-v0.9.0-windows-x64-LAUNCHER.zip) and extract the `Morfin` folder.
2. Run `MorfinSetup.exe` once to install the runtime libraries.
3. Open `Morfin.exe` and click **Play**. Select the folder containing `MicrosoftGame.config` when prompted. Morfin remembers the folder for next time.

Use the gear in the upper right to change the folder or renderer. Press <kbd>Esc</kbd> in game and choose **Morfin** for graphics and controls. <kbd>F9</kbd> cycles the performance display.

<details>
<summary>Launcher settings</summary>

![Launcher settings](ast/settings.png)

</details>

### Choose a renderer

The launcher defaults to **Vulkan hybrid**. Vulkan handles selected passes and final composition. DirectX 12 still renders most of the world.

| Launch option | Renderer |
| --- | --- |
| `--vulkan` | Vulkan hybrid, the default |
| `--dx12` | DirectX 12 only |

These switches apply to one session. Run either command from the Morfin folder.

```powershell
.\Morfin.exe --vulkan
.\Morfin.exe --dx12
```

To skip the launcher, pass your game folder as the last argument.

```powershell
.\Morfin.exe --dx12 "D:\Games\GTA VI"
```

## Build from source

Install rustup, the Visual Studio C++ build tools, and a Windows SDK with the x64 DirectX Shader Compiler (`dxc.exe`). The repository pins the Rust toolchain.

```powershell
git clone https://github.com/xmorvay/Morfin.git
cd Morfin
cargo xtask build
cargo xtask runtimes
.\dist\Morfin\Morfin.exe
```

`cargo xtask build` creates `dist\Morfin`. The runtime installer downloads the required libraries and checks their SHA-256 hashes. If you keep multiple builds, specify a fresh folder with `--destination` on both commands.

## Files and controls

| Location | Contents |
| --- | --- |
| `%LOCALAPPDATA%\Morfin\Windows` | Saves, cache, and the last game folder you selected |
| `config\KEYBINDS.txt` | [Keyboard and mouse controls](config/KEYBINDS.txt) |
| `config\config.example.toml` | [Optional overrides](config/config.example.toml). Copy to `config.toml` next to `Morfin.exe` to use them. |

<details>
<summary><strong>Build and GPU checks</strong></summary>

```powershell
cargo test --locked -p morfin -p morfin-vk -p morfin-text -p xtask
.\dist\Morfin\Morfin.exe --check
.\dist\Morfin\Morfin.exe --check-compose
```

The launcher and pause menu live in [apps/morfin](apps/morfin). [x64/host](x64/host) runs the Windows backend. [x64/bridge](x64/bridge) shares graphics resources with [x64/vk](x64/vk). Shader translation lives in [x64/shader](x64/shader).

</details>

[License](LICENSE) · [Third-party notices](THIRD-PARTY.md)
