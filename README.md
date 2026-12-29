# Polka

Polka is an independent Windows compatibility project. The game runs its x86-64 code on the CPU.
Polka handles console interfaces, translates GPU commands to Direct3D 12 and builds PC shaders locally.

Latest release: [Polka v1.2.1](https://github.com/polka-port/polka/releases/tag/v1.2.1-native).

Community: [Fluxer](https://fluxer.gg/9Ef1mNl0).

**Bring your own lawfully obtained copy of console build 1.0.2.1.** The release contains the tools and renderer.
It includes no game executable, assets, saves or generated game shader pack. Do not upload these files to issues or pull requests.
Polka is unaffiliated with the game publisher and console manufacturer.

## What is in it

- Direct3D 12 renderer with hardware ray tracing.
- NVIDIA DLSS (DLAA and upscaling), Ray Reconstruction, DLSS frame generation up to 4x, Reflex and Frame Warp.
- Settings menu (F10), speed panel (F9: off, compact, full) and notices (F11 dismisses one).
  The full speed panel also says how the picture is made (resolution, DLAA or upscaling, Ray Reconstruction, frame generation, Reflex)
  and how the card's memory stands.
- Tree detail and fade distances use the performance defaults. Explicit overrides take priority.
- Raw reflections for Ray Reconstruction: a ray for every pixel, mirrored light as bright as the engine makes it, and glass.
- Mouse and keyboard, Xbox and PlayStation controllers.

## State

- **NVIDIA RTX cards only.** Nothing here was written or tried for AMD or Intel cards.
- Tried on one PC only (Ryzen 7 9800X3D, RTX 5070 Ti, Windows 11). Expect rough edges on anything else.
- The VIrage benchmark is **BETA**. Runs use a temporary copy of save data. Keep your own backup before testing.
- Some settings and profiles inherited from earlier launchers still need compatibility work.
- Making the shader pack and the first start were tried on one PC.

## Starting

Unpack the release into a folder of its own and start `Polka.exe`. That is the launcher. It needs nothing else beside it but your
copy of the game:

1. It asks for the folder of your copy of the game.
2. It downloads Microsoft's Direct3D library and NVIDIA's DLSS file from their own pages (System, Runtimes shows them; Streamline for
   frame generation is installed from there too).
3. **Prepare shaders** makes the shader pack from your game files (once, a few minutes) and compiles the pipelines, with a bar that says
   how far it is. **Play** does the same on its own if you skip that.
4. **Play** starts the game.

Settings, the console quality (Series S, Series X, PS5 Pro), saves (with import from another install), key bindings and logs are all
pages of the launcher. Settings, saves and caches go to `%APPDATA%\app.polka.launcher` unless you choose other folders
(Settings, Launcher, Folders). The active profile keeps achievements alongside its save data.
On upgrade Polka imports missing progress and pins from the old Darner directory. Keep the old files until you verify your progress.

When switching folders, check **Settings → Launcher → Folders → Polka core**. Select the `polka-core.exe` that came with this copy.
Version 1.2.1 rebuilds the local shader pack on first use. Let it finish.

If Resizable BAR is enabled and shader preparation or Play reports missing CPU-visible VRAM on NVIDIA,
try **Settings → Advanced → Memory → NVIDIA CPU-visible VRAM (NVAPI)**. Leave it at default if you can already start the game.

### Experimental HUD and shadow options

Close the launcher completely before opening one of these files. Each option lasts for that launch.
Open `Polka.exe` normally to return to your usual settings.

- `Test-HUD.cmd` draws the separate HUD at 2560×1440 when that is your output resolution. Try this if the compass changes size or the map disappears.
  Fine lines may look different. The 3D render resolution stays the same.
- `Test-Shadows.cmd` keeps active contact shadow data longer when memory allows. This can use more VRAM.
- `Test-Both.cmd` enables both options.

If the problem persists, include a short video of the same scene with and without the option, plus the launcher log for each run.

What is in the release:

```
Polka.exe                the launcher
polka-core.exe           what the launcher starts: makes the pack and the game's Windows program, starts the game
bin\polka_native.dll     the port
bin\polka-native.exe     makes the game's Windows program from your copy
bin\make-pack.exe        makes the shader pack from your copy
```

The shader pack holds the game's programs in PC form. They are content of the game, so nobody can hand them to you: each PC makes
its own from its owner's game files. `native/docs/MAKING_THE_PACK.md` says how it is made.

## Building

Use a Rust toolchain with edition 2024, MSVC, the Windows SDK with DXC, Node.js and npm.
Build the DLL before the executables. The Windows targets share a Rust crate name.
Set `DXC` to the compiler path if the SDK is outside its standard folder.

```
cd native
cargo build --locked --release -p darner-native --lib
cargo build --locked --release -p darner-native -p darner-pack --bin polka-native --bin polka-core --bin make-pack

cd ../launcher
npm ci
npm run build
cargo build --locked --release --manifest-path src-tauri/Cargo.toml --bin polka-launcher
```

The first makes `polka_native.dll`, `polka-native.exe`, `polka-core.exe` and `make-pack.exe` in `native/target/release`; the second
makes the launcher (`polka-launcher.exe`, which the release calls `Polka.exe`).

Run `python scripts/package.py --out <folder-outside-the-repository>` from the project root to build the Windows ZIP.
Only the listed programs, the three experimental launch scripts, README and licence notices enter the archive. The tool checks the contents again after writing.
The game generates local files on first use. Distribute only the original ZIP.

## Developer overrides

Put a file named `overrides.ini` beside your `settings.ini`, a line for each switch:

```
[overrides]
POLKA_LIGHT = "off"
POLKA_RAYS_ON_SCREEN = "1"
POLKA_OWN_RAYS = "0"
```

Each line counts as if the game had been started with that variable; the log lists them. Only names that begin with `POLKA_` or `DARNER_`
are taken. `POLKA_LIGHT=off`: bounced light as the game has it. `POLKA_LIGHT=crisp`: the faster bounced light at any render size (below
1080 rows it is the game's own by itself). `POLKA_SHADOW_REACH=20`: the sun's sharp shadows reach 20 m further, and are coarser near you.
`POLKA_RAW_FROM_1080=1`: raw reflections only when the picture is drawn with 1080 rows or more (below that the game's own filters stay).
`POLKA_RAW_FINEST=0`: the game's reflection quality stays as it is while raw reflections are on (they hold it at Ultra, which costs the card more).
`POLKA_KEEP_RAYS=0`: while reflections are raw the game deals their rays out by its own budget again (fewer rays, faster, reflections
can come and go). `POLKA_RR_SPECULAR_MOTION=1`: Ray Reconstruction is told again how mirrored things moved (off since rc3: grain on glass
and metal while moving). Experimental lighting uses `POLKA_PATH_TRACING=1` with `POLKA_PT_TRACE=sun,gi`. The reflection cleaner
uses `POLKA_OWN_CLEANER=1` with `DARNER_RR=off`. Costs and coverage depend on the scene. `POLKA_PINS_FOLLOW=1`: markers pinned to the world go along with it in generated pictures (texts on the screen may stand double).
`POLKA_OWN_WAIT_ALWAYS=0`: without generated pictures the driver waits before a tick again (since v1.2.0 the wait is ours there too).
The release uses the shaders built by `make-pack`. Install in a new directory to avoid inheriting an old `bin\swap` override.
`POLKA_RAYS_ON_SCREEN=1`: reflections look in the picture first (a little faster, worse mirrors). `POLKA_OWN_RAYS=0`: glass and water without
the pass that gives each point its own ray. `POLKA_RR_TRIAL=1`: for finding faults: every six seconds one part of what is done for mirrored
light is left out, and the log says which.

## Keys

| Key | What |
|---|---|
| F9 | speed panel: off, compact, full |
| F10 | settings |
| F11 | dismiss a notice |
| F12 | raw reflections on and off |
| F5 | on-foot controls for a moment |
| F6 | lock or free the cursor |
| F7 | switch views |
| F8 | vehicle camera auto-centre |
| [ and ] | aim sensitivity |

## Team

- **tomk134**: lead developer.
- **GASBOGAMES** ([GASBO-web](https://github.com/GASBO-web)): co-lead developer.

## Credits and licence

GPL-3.0-or-later (see `LICENSE`). Polka uses code from these projects under the same licence:

- **Suspect** (DKSus17): the base this port was made from.
- **Darner** (TrustNo1): the native engine and renderer.
- **VODKA** (skuza and contributors): the launcher (`launcher/`), the menu and panels (`native/crates/darner-overlay`), Reflex and
  Frame Warp work, the tree fix.
- **Tequila** (recompdev), **Coroq** (InternalEXE), **Fidelity**, **Nerr**, **Hustler** and **CoinTosser**: fixes and renderer
  work taken from each; the files say where.
- **LarpSandwich Native** (MochaMishu) and **Clyxly Native** (tikD1337): the driver's background threads kept off the game's cores,
  the profile build switch.
- **Beer / larp-more-better**: the Ray Reconstruction hand-off ideas.
- **VIPT** (noasden): the list of the game's lighting passes that the first step of path tracing looks for (`render/pt.rs`).
- **VIrage** is embedded in the launcher for optional benchmarking. See [source revision](launcher/src-tauri/virage/SOURCE.txt),
  [licence](launcher/src-tauri/virage/LICENSE) and [third-party notices](launcher/src-tauri/virage/THIRD_PARTY_LICENSES.txt).
- **Archivo** is distributed under the SIL Open Font License. See [font credit](launcher/public/brand/OFL-PolkaDisplay.txt).
