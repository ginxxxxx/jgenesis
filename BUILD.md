# Dependencies

## Rust

This project requires the latest stable version of the [Rust toolchain](https://doc.rust-lang.org/book/ch01-01-installation.html) to build.

## SDL3

This project uses [SDL3](https://www.libsdl.org/) for windowing, audio playback, and reading keyboard/gamepad/mouse inputs.

By default, SDL3 is fetched and built from source while building this project, and it is dynamically linked at runtime.
This behavior is customizable using [Cargo features](https://doc.rust-lang.org/cargo/reference/features.html):

| Feature                  | Description                      | Default |
|--------------------------|----------------------------------|---------|
| `sdl3-build-from-source` | Fetch and build SDL3 from source | Yes     |
| `sdl3-static-link`       | Statically link SDL3             | No      |

Building SDL3 from source requires a C build toolchain. See also:
* [SDL3 Linux README](https://github.com/libsdl-org/SDL/blob/main/docs/README-linux.md)
* [SDL3 Windows README](https://github.com/libsdl-org/SDL/blob/main/docs/README-windows.md)

On macOS, install the Xcode Command Line Tools (`xcode-select --install`) to provide the compiler and SDK used to build SDL3.
The default graphics backend uses Metal.

Example command to disable building SDL3 from source:

```shell
cargo build --no-default-features
```

Example command to build while statically linking SDL3:

```shell
cargo build --features sdl3-static-link
```

If SDL3 is not statically linked, it must be available in the dynamic library path at runtime. `cargo run` handles
this automatically when the `sdl3-build-from-source` feature is enabled.

If `sdl3-build-from-source` is disabled, SDL3 headers and libraries must be available at build time, e.g. by installing
the `libsdl3-dev` package on Linux. If they are not in the system library path then you may need to use `RUSTFLAGS` to
pass `-I` and `-L` arguments to the linker.

## Windows SDK (Windows only)

Building for Windows requires the Windows SDK or MinGW to build a resource bundle containing the application icon, see: <https://crates.io/crates/winresource>

This is controlled by an enabled-by-default Cargo feature (`windows-icon`), so you can disable this functionality by building with the `--no-default-features` flag.

## DirectX Shader Compiler (Windows DX12 backend only)

The DirectX 12 wgpu backend is currently configured in such a way that it requires DLLs for Microsoft's DirectX shader compiler. The latest release is available here: <https://github.com/microsoft/DirectXShaderCompiler/releases>

`dxcompiler.dll` must be present in the current working directory for the DirectX 12 backend to work.

# Build & Run

The default app is the Bevy Genesis sprite-card game. Launch it with a Genesis/Mega Drive ROM:

```shell
cargo run --release -- /path/to/game.bin
```

Use arrow keys and Z/X/C/A/S/D to play; press Space to collect the next visible sprite as a card.
Each distinct sprite card adds one point. Game audio plays through the system's default output device.
Cards show a best-effort automatic `TEXT`, `NUMBER`, or `ART` tag with a matching border color. Text
detection handles both transparent and solid-color sprite backgrounds. Click a card to cycle its tag
and return to automatic classification; manual tags are saved next to the ROM in the
`<rom filename>.cards` sidecar file.
Use two-finger trackpad or mouse-wheel scrolling over the card gallery or the second window. The
second window shows live Genesis VDP counters, interrupt/DMA state, and registers.
The third window, **jgenesis Card Creator Sandbox**, shows collected cards as camera-facing 2D
billboards inside a perspective 3D world with three times the original width, height, and depth.
The world map tracks card locations and the flying camera. Click cards in the library to add them and
drag them through the world. Number cards bounce, text cards seek number cards, and artwork cards
nudge nearby cards; collisions create additional motion. Right-drag to look around, use WASD to fly,
E/Q to rise or dive, and hold Shift to move faster. A subtle grid and starfield provide depth cues.
The scene autosaves beside the ROM as `<rom filename>.sandbox`. A fourth window, **jgenesis ROM
World**, mirrors the shared card world and map with the emulator's live ROM frame displayed as its
textured backdrop. The world includes the ROM's live Genesis VDP Plane A level tiles and Plane B
background tiles, decoded from the active VRAM tilemaps, with a compact overlay preview of both
planes and a live game-frame inset.

The original multi-console emulator UI remains available explicitly:

```shell
cargo run --release -p jgenesis-gui
```

For local development, the `dev-fast` profile has a lower optimization level and should have faster incremental compile times (at the cost of worse runtime performance):

```shell
cargo run --profile dev-fast -- /path/to/game.bin
```

For one-time builds, the `release-lto` profile enables fat LTOs and a few other build settings that improve runtime performance and decrease binary size at the cost of much longer compile times:

```shell
cargo build --profile release-lto
```

...After which the binaries will be in `target/release-lto/`.

If you are building for usage solely on your own machine, you can additionally set the compiler flag `-C target-cpu=native` to tell the compiler that it can use any CPU instruction that your computer's CPU supports, which may slightly improve performance:

```shell
RUSTFLAGS="-C target-cpu=native" cargo build --profile release-lto
```

`-C target-cpu=native` is not recommended for shared or distributed builds because the binaries may contain instructions that are only supported on recent CPUs, e.g. AVX-512 instructions. For shared/distributed builds it is better to use a specific CPU target such as `-C target-cpu=x86-64-v3` (allows the compiler to use AVX2, FMA, LZCNT, etc).

On Linux, the following command will build AppImage packages (requires [cargo-packager](https://github.com/crabnebula-dev/cargo-packager)):

```shell
cargo packager --profile release-lto -f appimage
```
