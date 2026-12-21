<p align="center">
  <img src="ast/morfin.png" width="150" alt="Morfin">
</p>
<p align="center">
  <a href="https://github.com/xmorvay/Morfin/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/xmorvay/Morfin?label=Version&amp;style=flat-square&amp;color=bd1022&amp;labelColor=343438"></a>
  <a href="https://github.com/xmorvay/Morfin/stargazers"><img alt="GitHub stars" src="https://img.shields.io/github/stars/xmorvay/Morfin?label=Stars&amp;style=flat-square&amp;color=bd1022&amp;labelColor=343438"></a>
  <a href="https://github.com/xmorvay/Morfin/releases/tag/v0.9.0"><img alt="Morfin.exe in the launcher package, 9.55 MiB" src="https://img.shields.io/badge/Morfin.exe-9.55%20MiB-bd1022?style=flat-square&amp;labelColor=343438"></a>
  <a href="https://github.com/xmorvay/Morfin/search?l=rust"><img alt="Rust 48.3% of code on GitHub" src="https://img.shields.io/badge/Rust-48.3%25-bd1022?style=flat-square&amp;labelColor=343438"></a>
</p>
<p align="center">
  <a href="https://github.com/xmorvay/Morfin/releases/download/v0.9.0/morfin-v0.9.0-windows-x64-LAUNCHER-r3.zip"><strong>Download for Windows x64</strong></a> &nbsp;·&nbsp;
  <a href="#build-from-source">Build from source</a> &nbsp;·&nbsp;
  <a href="config/KEYBINDS.txt">Key bindings</a>
</p>

![Morfin launcher](ast/launcher.png)

Morfin runs Grand Theft Auto VI on Windows x64. You'll need your own copy of build `1.0.2.1`.

## First launch

1. Extract the `Morfin` folder and run `MorfinSetup.exe` once.
2. Open `Morfin.exe` and click **Play**.
3. Select the folder containing `MicrosoftGame.config`. Morfin remembers it for next time.

Resize the launcher by dragging its edges. Click the fullscreen icon next to the gear or press <kbd>F11</kbd> or <kbd>Alt</kbd> + <kbd>Enter</kbd> to toggle fullscreen. The launcher follows the Windows animation setting.

Click the gear to change the [game folder or renderer](ast/settings.png). The other three tabs save changes as you make them.

- [Graphics](ast/graphics.png) covers upscaling, sharpness, frame generation, and NVIDIA Reflex.
- [Display](ast/display.png) sets window mode, frame rate, sync interval, HDR, motion blur, and the first-person camera.
- [Controls](ast/controls.png) adjusts mouse sensitivity, sprint, keyboard driving, and weapon switching for the TR-Q profile.

While playing, press <kbd>Esc</kbd> and choose **Morfin** for in-game settings. <kbd>F9</kbd> cycles the performance display.

## Renderer

**Vulkan** is the default. It handles selected passes and final composition while DirectX 12 still draws most of the world. Choose **DirectX 12** to run without Vulkan.

To select a renderer for one session, run either command from the Morfin folder.

```powershell
.\Morfin.exe --vulkan
.\Morfin.exe --dx12
```

Pass a game folder to launch directly, for example `.\Morfin.exe --dx12 "D:\Games\GTA VI"`.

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
