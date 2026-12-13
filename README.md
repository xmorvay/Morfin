<h1 align="center">Morfin</h1>

<p align="center">An Xbox Series runtime for Windows x64</p>

Morfin runs the original x86-64 instructions on your CPU. It supplies the system services the game expects and translates GPU programs for Direct3D 12.

[Getting started](#getting-started) &middot; [Shader translation](#shader-translation) &middot; [Settings](#settings) &middot; [Building from source](#building-from-source)

## Getting started

You'll need your own copy of build **1.0.2.1**.

Open **morfin-launcher.exe** and select your game folder. The launcher checks which graphics components are installed. If anything is missing, install it from the launcher, then click **Play**.

The [default profile](settings-example.ini) opens a borderless 1080p window with Series X settings. Press **F10** to change the graphics settings while you play.

## Shader translation

The [loader](crates/morfin-loader/src/lib.rs) can run the game's CPU code directly because both machines use the same instruction set. A shader, however, can contain instructions specific to the console GPU.

Morfin [decodes the GFX10 program](crates/morfin-shader/src/gfx10/mod.rs), tracks the values each instruction reads and writes, and [emits DXIL](crates/morfin-shader/src/emit/mod.rs) for Direct3D 12.

### Where does the overflow flag go?

Consider a small [compute shader from the test suite](crates/morfin-shader/tests/scalar_scc.rs#L35-L111). It adds two signed integers and writes a single value to a buffer. The value is **1** if the sum overflows and **0** otherwise.

These are the two instructions that make the decision.

```asm
s_add_i32 s7, s0, s1
s_cselect_b32 s6, 1, 0
```

The first instruction puts the sum in **s7** and records whether it overflowed in the scalar condition code (**SCC**). The second instruction reads that flag to choose between 1 and 0.

The sum itself never reaches the output buffer. So why keep the addition?

### The Windows output

Here are the corresponding lines from the DXIL that Morfin generated for this test. The two inputs are **%4** and **%5**.

```llvm
%6 = add i32 %4, %5
%7 = xor i32 %4, %6
%8 = xor i32 %5, %6
%9 = and i32 %7, %8
%10 = icmp slt i32 %9, 0
%11 = select i1 %10, i32 1, i32 0
```

The sum is **%6**. Each XOR compares the sign of one input with the sign of the sum. If the sum has the opposite sign to both inputs, the AND result has its top bit set. The signed comparison turns that bit into the condition for **select**.

![DXIL data flow from the two inputs through addition, XOR, AND and the signed comparison to the final selection](docs/overflow.svg)

Take the largest signed 32-bit integer and add one. The result wraps from 2,147,483,647 to −2,147,483,648. Both inputs were positive, but the result is negative. The shader writes **1**.

That is why Morfin keeps the sum. The [translation rule](crates/morfin-shader/src/emit/lower.rs#L9012-L9029) uses it to reconstruct the flag, even though the game only asks for the flag's value.

<details>
<summary>Reproduce the checks</summary>

The example uses a synthetic shader, so the tests need no game files. Run them from the repository root.

```powershell
cargo test --locked -p morfin-shader --test scalar_scc
```

The [arithmetic test](crates/morfin-shader/tests/scalar_scc.rs#L129) compares the overflow rule with Rust's checked arithmetic. The translation tests also validate the generated shader when the Windows SDK's dxil.dll is available.

The listing above is an excerpt from the DirectX Shader Compiler's dump of the generated Shader Model 6.6 compute shader.

</details>

## Settings

### Keyboard and subtitles

The [default bindings](bindings-trq.ini) follow the Turkish Q layout. Hold Shift to sprint, press Caps Lock to focus and use Space for the handbrake. To change a binding, edit **bindings.ini** in the installation folder.

Turkish menus and subtitles are on by default. The original dialogue audio is unchanged. To restore the original text, set **enabled = 0** in [tr_yama.ini](subtitles/native/tr_yama.ini) and restart the game.

### Spotify and Discord

Choose a playlist in Spotify for Windows, then tune the radio to Spotify. Playback resumes where you left off. The radio displays the track and artist. Use the music slider to adjust the volume.

With Discord open, start the game from the launcher to share your activity and elapsed time. You can turn off activity sharing in Discord.

## Building from source

Install Rust through rustup, Visual Studio Build Tools with the C++ workload, the Windows SDK and the x64 DirectX Shader Compiler. The [launcher](launcher) also needs Node.js 24, pnpm and WebView2.

From the repository root, run the build script in PowerShell.

```powershell
.\build.ps1
```

The script creates **Morfin-play** beside the repository. If that folder already exists, choose a new location with the **Destination** parameter.

[Release notes](CHANGELOG.md) &middot; [Development checks](scripts/check.ps1) &middot; [GNU GPL v3.0 or later](LICENSE) &middot; [Credits](CREDITS.md)

<p align="center"><em>Thanks to Sam Altman</em></p>
