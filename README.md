<h1 align="center">
  <img src="ast/morfin.png" width="120" alt="">
  <br>
  Morfin
</h1>

<p align="center"><em>x64 recompilation</em> &nbsp; ~ &nbsp; Vulkan and D3D12</p>

<p align="center"><a href="https://github.com/xmorvay/Morfin/releases/download/v0.9.0/Morfin-0.9.0-win-x64-r6.zip">Download</a> &nbsp; &middot; &nbsp; <a href="#usage">Usage</a> &nbsp; &middot; &nbsp; <a href="#compile">Compile</a> &nbsp; &middot; &nbsp; <a href="docs/GUIDE.md">Guide</a> &nbsp; &middot; &nbsp; <a href="config/KEYBINDS.txt">Key bindings</a></p>

![Morfin launcher](ast/launcher.png)

> **Experimental**
>
> Vulkan is still in development. DirectX 12 is the default.

## Start

1. Run `MorfinSetup.exe`
2. Open `Morfin.exe` and click **Play**
3. Select your game folder

You need your own copy of game build `1.0.2.1`. <kbd>Esc</kbd> opens settings in game and <kbd>F9</kbd> cycles the overlays.

## Usage

<img src="ast/cli.svg" width="720" alt="Morfin command line options: game folder, --dx12, --vulkan, --vk-frame, --check, --check-compose">

## Config

Place `config.toml` next to `Morfin.exe`. Start from the [example](config/config.example.toml).

<img src="ast/config.svg" width="720" alt="Example config.toml with display and input settings">

## Compile

Requires rustup, Visual Studio C++ Build Tools and a Windows SDK with `dxc.exe`.

```text
git clone https://github.com/xmorvay/Morfin.git
cd Morfin
cargo xtask build
cargo xtask runtimes
.\dist\Morfin\Morfin.exe
```

[License](LICENSE) &nbsp; &middot; &nbsp; [Third party notices](THIRD-PARTY.md)
