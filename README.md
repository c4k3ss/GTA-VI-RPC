<h1 align="center">
  <br>
  <a href="https://github.com/c4k3ss/GTA-VI-RPC"><img src="https://raw.githubusercontent.com/c4k3ss/GTA-VI-RPC/main/logo.png" alt="GTA VI RPC" width="200"></a>
  <br>
  GTA VI RPC
  <br>
</h1>

<h4 align="center">Discord Rich Presence for GTA VI on PC</h4>

<p align="center">
  <a href="#features">Features</a> •
  <a href="#requirements">Requirements</a> •
  <a href="#install">Install</a> •
  <a href="#what-it-touches">What It Touches</a> •
  <a href="#how-it-works">How It Works</a> •
  <a href="#building-from-source">Building From Source</a> •
  <a href="#license">License</a>
</p>

<p align="center"><img src="https://raw.githubusercontent.com/c4k3ss/GTA-VI-RPC/main/presence.png"></p>

## Features

* **Where you are** - the area and city ("Exploring Bayside, Vice City"), the building you're in ("In VC Heights Apts,
  Bayside") and the street you're on, read from the game itself
* **The in-game time** - from the game's own clock, next to the street
* **Runs inside the game** - one file, `vi_rpc.asi`, loaded from your runtime's `mods` folder or through an .asi
  loader; no separate app to start
* **Reads only** - it changes nothing in the game and calls none of its code
* **Shows up with the game** - the presence appears once the game runs and clears when it closes
* **Updates itself** - new releases download in the background and load at the next game start

What it shows:

| Where you are | First line | Second line |
| --- | --- | --- |
| Outside, on a road | Exploring *area*, *city* | *street* · *time* |
| Outside, off the road | Exploring *area*, *city* | *time* |
| Inside a building | In *building*, *area* | *time* |
| Before the game knows where you are | Playing Story Mode | Somewhere in Leonida · *time* |
| Loading | Loading | |

## Requirements

* GTA VI, the Xbox Series build **1.0.2.1**, running on PC under a runtime that loads .asi files, from its own `mods`
  folder or through an .asi loader. Tested on VODKA (0.7.0 with VISE, 0.7.6, 0.8.1, 0.9.0 and 0.9.1). The mod finds the game by its code;
  on any other game build it logs it and stays out of the way.
* The **Discord desktop app**, running on the same PC
* **Windows 10 or 11**

## Install

1. Download `vi_rpc.zip` from [Releases](../../releases) and check its SHA-256 against `SHA256SUMS.txt`.
2. Close the game.
3. Copy `vi_rpc.asi` into the folder your runtime loads .asi files from:
   * **A runtime with its own `mods` folder**: that folder (make it if it isn't there).
   * **Other runtimes**: an .asi loader such as [VISE](https://github.com/letilav0/VISE) (its `plugins\` folder) or
     [ViceASI](https://github.com/PEVsufferer/ViceASI) (its own folder, `plugins\` or `scripts\`).
4. Start the game with Discord open.

**Coming from the old app (`vi-rpc.exe`, v0.3.x):** it updates itself to v0.4.0, its last version, which shows a box
once: **Uninstall** removes the app and opens the release page, **Keep this version** leaves it working as before.
Install the .asi as above and uninstall or quit the app, so the two don't both set your presence.

**Settings** go in a `vi_rpc.toml` text file next to `vi_rpc.asi`, one per line. Both are optional:

* `auto_update = on` (the default) updates by itself, `ask` asks you first in a Yes / No box when the game starts,
  and `off` never checks.
* `auto_update_rc = off` (the default) leaves release candidates (test versions before a release) alone; `on` or
  `ask` takes them as well. It is never freer than `auto_update`: with `auto_update = off` nothing updates.

**Updates:** when the game starts, it checks this repository's latest release. A newer `vi_rpc.asi` is downloaded,
checked against the size and SHA-256 GitHub reports for it, and put in place for the next game start; the previous one
stays as `vi_rpc.asi.old` until the new one has run a minute. If a new version doesn't get going (it rejects your game
build, or a few starts go by without it running a minute), the previous one comes back by itself and that version is
skipped.

**Uninstall:** delete `vi_rpc.asi` and the `vi_rpc*` files it wrote next to it.

**Something wrong?** [Open an issue](../../issues) and attach `vi_rpc.log` (next to `vi_rpc.asi`); it says what the
mod did.

## What It Touches

* **The running game's memory, read only:** the game's clock, the place the player is in, the street the game last
  found under them, and the game's own text for those names. Nothing is written to the game, and no game file is
  changed.
* **Discord:** its local connection on your PC (the `discord-ipc` pipe), to set and clear the presence. No account,
  no setup: the Discord application is the project's own.
* **The internet, for updates only:** once per game start it asks GitHub's API for this repository's latest release
  (and, with `auto_update_rc` on, its list of recent releases) and, if there is a newer one, downloads its
  `vi_rpc.asi` from GitHub. Nothing else is fetched, and nothing is sent but a plain HTTPS request. Turned off with
  `auto_update = off`.
* **A message box**, only with `auto_update = ask` (or `auto_update_rc = ask`) and only when an update is out.
* **Files next to the DLL:** `vi_rpc.log` (what it did; `vi_rpc.old.log` once it passes 1 MiB), and after an update
  `vi_rpc.asi.old` and `vi_rpc_update.txt` for a while.

## How It Works

* **Finding the game:** it checks a few places in the game's code against the build it knows. On another build it
  logs that and does nothing else.
* **The time:** the game's own clock, read from the running game.
* **The place:** the game keeps a record of where the player is, from the state down to the neighbourhood and the
  building (the same names its HUD shows), and the street its road lookup last found. The mod reads those and looks
  their names up in the game's own text, while the game runs, so it ships no game text.
* **Discord:** its own small client for Discord's local pipe, on a thread of its own, with a timeout on every read
  and write, so a stuck Discord never holds the game up. The presence is brought up to date every 15 seconds.

Also by me: [GTA VI Spotify Radio](https://github.com/c4k3ss/GTA-VI-Spotify-Radio), a Spotify station on the game's
radio wheel.

## Building From Source

Needs Rust (MSVC toolchain) installed through rustup. `asi/rust-toolchain.toml` pins the compiler the releases are
built with (rustc 1.100.1).

```
cd asi
cargo build --release
```

The DLL is `asi/target/release/vi_rpc.dll`; rename it to `vi_rpc.asi`. The repository root still holds the old app
(`src/`, its last version) and the memory scanner that found the clock; `tools/` and `PLAN.md` are its notes.

## License

[MIT](LICENSE). Not affiliated with Rockstar Games, Take-Two Interactive or Discord. Contains no game files or game
code.
