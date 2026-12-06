<h1 align="center">
  <br>
  <a href="https://github.com/c4k3ss/GTA-VI-RPC"><img src="https://raw.githubusercontent.com/c4k3ss/GTA-VI-RPC/main/logo.png" alt="GTA VI RPC" width="200"></a>
  <br>
  GTA VI RPC
  <br>
</h1>

<h4 align="center">Discord Rich Presence for GTA VI on PC</h4>

<p align="center">
  <a href="#key-features">Key Features</a> •
  <a href="#upcoming">Upcoming</a> •
  <a href="#how-to-use">How To Use</a> •
  <a href="#download">Download</a> •
  <a href="#how-it-works">How It Works</a> •
  <a href="#for-layer-developers">For Layer Developers</a> •
  <a href="#building-from-source">Building From Source</a> •
  <a href="#license">License</a>
</p>

<p align="center"><img src="https://raw.githubusercontent.com/c4k3ss/GTA-VI-RPC/main/presence.png"></p>

## Key Features

* **Works with every VIctory-based build** - VIctory, victory-fork, Belobug, DexNom, AvatarManz, CGBJ, Flamingo, VItoriaBr and their forks
* **Live game state** - Menus, loading and the world, with the in-game clock read from the game itself
* **Where you are** - The area the game's HUD last named ("Exploring Hamlet"), read from the game too
* **Conditional** - Shows up when the game is running, clears when it closes
* **Tray icon** - Lives in the system tray; its menu pauses the presence, starts it with Windows, shows the console, checks for updates
* **Pause presence** - One click hides what you are doing without closing the tool
* **Start with Windows** - Optional, from the tray menu
* **Nothing touched** - No injection, no patches, no game files; it reads the layer's window and the game's memory
* **Auto-update** - Fetches new releases itself (on start, every six hours, or from the tray), checks their size and SHA-256 against GitHub, and keeps the previous exe as `vi-rpc.old.exe` until the new one has run for two minutes
* **Logging** - What it does goes to `%LOCALAPPDATA%\vi-rpc\vi-rpc.log` and to the console the tray can show
* **Lightweight** - One small exe, nothing to configure, no runtime to install
* **Installs itself** - Optional: a Start Menu shortcut and a Settings > Apps entry from the exe itself, no installer download

## Upcoming

* The area from the first moment of a session (today it appears once the game has shown an area name)
* Other layers (XCL) and other game builds

## How To Use

Run `vi-rpc.exe`, play... done! The first start offers to install it (a copy under `%LOCALAPPDATA%\Programs\GTA VI RPC`, a Start Menu shortcut, an entry in Settings > Apps to remove it); say no and it runs from where it is, and the tray menu can install it later. It sits in the system tray; right-click the icon for **Pause presence**, **Start with Windows**, **Show console**, **Check for updates**, **About** and **Quit**. Hover it to see what is being shown. Start it before or after the game; the presence appears once the game runs and clears when it closes. No account, no setup: the Discord application is the project's own.

> **Note**
> A layer's launcher can start it for you: add `start "" "C:\path\to\vi-rpc.exe" --exit-with-game` above the `victory.exe run ...` line; with that flag it quits when the game does.

Settings go in `vi-rpc.toml` next to the exe; every key is optional (see `vi-rpc.example.toml`): `app_id` for your own Discord application (your name and art), `auto_update`, `hide_console`, `interval`.

## Download

You can [download](https://github.com/c4k3ss/GTA-VI-RPC/releases) the latest version for Windows.

**Requirements:** Windows 10/11, Discord running on your PC, a VIctory-based layer.

## How It Works

The layer names its window `<title> | <layer> <fps> fps <ms> ms/frame <draws> draws/frame` (`VIctory`, a fork such as `VIctory-NVIDIA`, or `larp`); the draw count tells menus from the world. For a known game build, a few values are read from the running process: the clock (day, month, year, hour, minute, second) and the camera position, at fixed offsets in the game's image. The offsets are keyed by the build's hash, which the layer puts in the image's module name (`victory-image-<hash>.dll`, `larp-image-<hash>.dll`), so other builds can be added in `src/title.rs`.

The area comes from the HUD: when the game shows an area name it makes a text object for it (the name, then its font markup), owned by a string object a live widget points at; old labels lose that owner. The tool finds the heap region holding those objects once per game process (a sweep on a thread of its own, usually a few seconds; larp's gigabyte-sized heaps are looked through in 256 MiB windows) and reads it every tick for the live label. The HUD's prompts ("Turn Right") and buttons go through the same text path, so a label counts only when the game's own place-name tables list it: the game keys its text by a hash of the lowercase label and keeps, per text block, a table of those hashes sorted; the tool finds the tables once per game process (another sweep, 20 s or so, reading a few GB of the game's memory) and checks each label against them. Until the game has shown an area once in a session there is nothing to read, so the presence says "Somewhere in Leonida" until the first border.

The same exe contains the scanner that found those offsets (`vi-rpc clock`, `scan`, `snap`, `diff`, ...). The scripts in `tools/` drive it; `PLAN.md` has the notes.

## For Layer Developers

Three ways to support it, from nothing to full:

1. **Bundle it.** Ship `vi-rpc.exe` next to your launcher and start it before the game: `start "" vi-rpc.exe --exit-with-game --no-tray` in a batch file, or `Command::new("vi-rpc.exe").args(["--exit-with-game", "--no-tray"]).spawn()` in Rust. It runs once at a time and quits with the game; `--no-tray` keeps it invisible (no icon, no console, no install prompt), so your users see only your launcher. It updates itself from this repository's releases, so you never rebuild for it. Make it opt-in or opt-out as you prefer.
2. **Keep the window title.** All the tool needs from the layer is the title `<name> | VIctory <fps> fps <ms> ms/frame <draws> draws/frame`. Keep that format and you are supported.
3. **Tell it more.** Things the layer knows (the scene, the mission, the street) can go into `%LOCALAPPDATA%\vi-rpc\state.json`, rewritten whenever they change; the tool prefers that file over its own readings. Fields, all optional:
   ```json
   { "scene": "world", "mission": "Gone Fishing", "street": "Sunset Dr", "area": "Key Lento", "activity": "driving" }
   ```
   `mission` replaces "Playing Story Mode"; the others make the second line. A file older than ten minutes is ignored.

## Building From Source

```bash
# Prerequisites: Rust (stable), Windows

git clone https://github.com/c4k3ss/GTA-VI-RPC.git
cd GTA-VI-RPC
cargo build --release
# target\release\vi-rpc.exe
```

## License

[MIT](LICENSE). VIctory and its forks are GPL-3.0; this tool contains none of their code.
