<p align="center">
  <img src="ast/morfin.png" width="150" alt="Morfin">
</p>
<p align="center">
  <a href="https://github.com/xmorvay/Morfin/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/xmorvay/Morfin?label=Version&amp;style=flat-square&amp;color=bd1022&amp;labelColor=343438"></a>
  <a href="https://github.com/xmorvay/Morfin/stargazers"><img alt="GitHub stars" src="https://img.shields.io/github/stars/xmorvay/Morfin?label=Stars&amp;style=flat-square&amp;color=bd1022&amp;labelColor=343438"></a>
  <a href="https://github.com/xmorvay/Morfin/releases/tag/v0.9.0"><img alt="Morfin.exe in v0.9.0, 9.46 MiB" src="https://img.shields.io/badge/Morfin.exe-9.46%20MiB-bd1022?style=flat-square&amp;labelColor=343438"></a>
  <a href="https://github.com/xmorvay/Morfin/search?l=rust"><img alt="Rust 48.3% of code on GitHub" src="https://img.shields.io/badge/Rust-48.3%25-bd1022?style=flat-square&amp;labelColor=343438"></a>
</p>
<p align="center">
  <a href="https://github.com/xmorvay/Morfin/releases/latest"><strong>Download for Windows x64</strong></a> &nbsp;·&nbsp;
  <a href="#build-from-source">Build from source</a> &nbsp;·&nbsp;
  <a href="config/KEYBINDS.txt">Key bindings</a>
</p>

**Morfin** is a Windows x64 runtime for Grand Theft Auto VI. It supports build `1.0.2.1`. You'll need your own game files.

![Morfin launcher](ast/launcher.png)

## Play

**Using the [0.9.0 release](https://github.com/xmorvay/Morfin/releases/tag/v0.9.0)?** Extract the **FULL** archive to a new folder. Run `MorfinSetup.exe` once, then drag your game folder onto `Morfin.exe`. The first launch takes longer while the game compiles shaders.

**Using the launcher shown above?** [Build from source](#build-from-source), open `Morfin.exe`, and click **Select game folder**. Choose the directory containing `MicrosoftGame.config`. Click **Play**. Morfin remembers the folder for next time.

Press <kbd>Esc</kbd> and select **Morfin** to change settings in game. <kbd>F9</kbd> cycles the performance display.

## Rendering

Hybrid mode uses Vulkan for selected passes and final composition. D3D12 still draws most of the world. To compare both paths, load the same save and use the same camera angle for each run.

```powershell
$game = "D:\Games\GTA VI"
.\Morfin.exe --check-game $game
.\Morfin.exe --play-native $game
```

| Command | What it runs |
| --- | --- |
| `--play-native` | Hybrid rendering |
| `--play-compose` | D3D12 scene with Vulkan composition |
| `--play` | D3D12 only |
| `--check-compose` | A GPU test for shared textures and synchronization |

## Files

- **Launcher** · `config.toml` next to `Morfin.exe`. Start with the [sample configuration](config/config.example.toml) or use **Settings**.
- **Game data** · `%LOCALAPPDATA%\Morfin\Windows`. Back up your saves before switching builds.
- **Controls** · [Keyboard and mouse reference](config/KEYBINDS.txt).

## Build from source

Install rustup, the Visual Studio C++ build tools, and a Windows SDK with the x64 DirectX Shader Compiler (`dxc.exe`). Morfin pins the Rust version in [rust-toolchain.toml](rust-toolchain.toml).

```powershell
git clone https://github.com/xmorvay/Morfin.git
cd Morfin
cargo xtask build
cargo xtask runtimes
.\dist\Morfin\Morfin.exe
```

The first command after `cd` builds the launcher, Windows host, and replacement shaders. The next downloads the required libraries and verifies their checksums. To keep several builds, pass the same new `--destination` folder to both `xtask` commands.

<details>
<summary><strong>Development and tests</strong></summary>

```powershell
cargo test --locked -p morfin -p morfin-vk -p morfin-text -p xtask
.\dist\Morfin\Morfin.exe --check
.\dist\Morfin\Morfin.exe --check-compose
```

The launcher and pause menu live in [apps/morfin](apps/morfin). [x64/host](x64/host) runs the Windows backend. [x64/bridge](x64/bridge) shares graphics resources with [x64/vk](x64/vk). Shader translation lives in [x64/shader](x64/shader).

</details>

[License](LICENSE) · [Third-party notices](THIRD-PARTY.md)
