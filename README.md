<a href="docs/readme/cover.png"><img src="docs/readme/cover.png" alt="Revka: a gaming companion for Windows that stays out of your game's way."></a>

<p align="center"><b>A gaming companion for Windows that stays out of your game's way.</b></p>
<p align="center">Boosts each game while it runs, shows what matters on top of it, saves your best moments,<br>keeps an eye on your gear, and records every change so you can put it back.</p>

<p align="center">
  <img src="https://img.shields.io/badge/version-1.0.1-f97316" alt="Version 1.0.1">
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011%20(x64)-0078d4" alt="Windows 10 and 11, x64">
  <img src="https://img.shields.io/badge/made%20with-Rust%20%2B%20Slint-b7410e" alt="Made with Rust and Slint">
  <a href="LICENSE"><img src="https://img.shields.io/badge/licence-MIT-22c55e" alt="MIT licence"></a>
</p>

<p align="center">
  <a href="https://github.com/elbetaa/Revka/releases/latest"><img src="https://img.shields.io/badge/Download%20for%20Windows-Revka.zip-f97316?style=for-the-badge" alt="Download for Windows"></a>
</p>

<table>
<tr>
<td align="center" width="25%"><h3>37 MB</h3>of memory while recording CS2 with the recording on the disk; 332 MB keeping 5 minutes in memory. Medal: 600 MB (<a href="#revka-vs-medal">the test</a>)</td>
<td align="center" width="25%"><h3>0 %</h3>graphics card for its window and overlay: both are drawn on the CPU (the window can use the GPU instead, in Settings › Rendering)</td>
<td align="center" width="25%"><h3>10 MB</h3>download, no installer: Revka.exe and a small tools folder (<a href="#whats-in-the-download">what's in it</a>)</td>
<td align="center" width="25%"><h3>0</h3>accounts, ads or telemetry</td>
</tr>
</table>

<a href="docs/readme/home.png"><img src="docs/readme/home.png" alt="Revka's Home page: a gaming-readiness score, quick fixes and live readings"></a>

## What it does

<table>
<tr>
<td width="50%" valign="top">

### 🚀 Game Boost
Notices a game starting and makes temporary changes for it: higher priority, the high-performance power plan, no power throttling, the fast cores and memory clean-up. Focus mode silences notifications and pauses OneDrive and Windows Update. Auto-tune measures each game and keeps only what helps. Everything goes back when the game closes, even after a crash.

</td>
<td width="50%" valign="top">

### 🎬 Replay
Keeps the last moments of your game and saves them as a clip when you press your key (F8 by default). Recorded on the graphics card's video encoder, with each sound source on its own track if you want. A clip library, an editor with a picture timeline and a volume for each sound track, clips made smaller after you play (or one at a time, whenever you like), and a Share button that gives you a link to paste in Discord (Litterbox or Catbox, only when you press it).

</td>
</tr>
<tr>
<td valign="top">

### 📊 Overlay
FPS, 1 % and 0.1 % lows, a frame-time graph, graphics and CPU load, temperatures, memory and ping on top of your game. Reorder, rename and recolour each reading, plus a crosshair. Ctrl+Shift+O shows or hides it from anywhere.

</td>
<td valign="top">

### 🔋 Devices
Battery levels of wireless mice, keyboards, headsets and controllers (Logitech, Razer, PlayStation, Xbox, HyperX and more), on the page, next to the taskbar clock or as tray icons, with low-battery warnings.

</td>
</tr>
<tr>
<td valign="top">

### 🛠️ Tweaks
Privacy, debloat, services, performance and system settings, each explained, rated and undoable. Start-up apps, apps to remove, and Windows features to add.

</td>
<td valign="top">

### 🌡️ Monitor and Cooling
Every sensor with its source, your case drawn in 3D with its fans, and optional fan control with safety limits.

</td>
</tr>
<tr>
<td valign="top">

### 🧰 Memory, Network and Maintenance
What's using RAM and a one-click trim; ping, jitter and packet loss with the fastest DNS; clean-up, disk space, repairs, drivers and backups.

</td>
<td valign="top">

### 🕘 History
Every change Revka made, with when and why, and a button to put it back, one at a time or all together.

</td>
</tr>
</table>

## Revka vs Medal

Tested on 23 December 2026 with the version of Medal current that day. Both apps recorded the same game at the same time with the same settings: Counter-Strike 2 (a practice deathmatch on Dust II), H.265 on the graphics card's encoder, 1080p, 60 fps (variable), 10 Mbps, keeping the last 5 minutes. The NVIDIA driver confirmed both were encoding H.265 at 1920×1080 and 60 fps, and a 5-minute Revka clip from the test came out at 9.8 Mbps. The PC was a laptop with an RTX 5070 Laptop GPU and 32 CPU threads. We ran it twice: once keeping Revka's recording in memory, as Medal does, and once on the disk (Revka's default). Each run is the average of 2 minutes, measured once both 5-minute buffers were full, with the comparison tool in [`dev/compare`](dev/compare):

| | Revka, in memory | Revka, on the disk | Medal |
|---|---:|---:|---:|
| **RAM in use** (as Task Manager shows it) | 332 MB | **37 MB** | 600 MB |
| **Memory set aside** (private bytes) | 700 MB | 325 MB | 1,650 MB |
| **CPU** (whole processor) | 0.34 % | 0.32 % | 1.72 % |
| **Graphics card** (video encoder) | 4.8 % | 5.5 % | 11.7 % |
| **Graphics card** (3D, taken from the game) | 0.0 % | 0.0 % | 1.6 % |
| **Video memory** | 168 MB | 168 MB | 288 MB |
| **Written to the disk** while playing | nothing | 1.2 MB/s (about 4 GB an hour) | nothing |

- **RAM.** Windows takes memory an app isn't touching out of RAM now and then, so "RAM in use" moves around for both apps; "memory set aside" is what each app holds and stays steady. Either way Revka uses about half of Medal's memory with its cache in memory, and much less with its cache on the disk (the default). Replay settings, Cache shows what each choice costs for your quality and clip length.
- **CPU and graphics card.** At the same settings, Revka's video encoder works less than half as hard as Medal's, and Revka uses about a fifth of the CPU.
- **Frame rate.** Set to 120 fps, Medal still records 60 (the NVIDIA driver showed it at 60 while Revka recorded every frame the game drew), so this test uses 60 fps for both.
- Medal runs as 10 processes (Medal, MedalEncoder, medal-overlay and MedalSteamUtils); Revka is one. Medal's figures are the average of both runs. The comparison tool counted 3.6 MB/s of writes for Medal, but the disk didn't see them (the whole PC wrote 0.6 MB/s): they pass between Medal's own processes.

Every second's readings: [in memory](docs/readme/revka-vs-medal-memory.csv), [on the disk](docs/readme/revka-vs-medal-disk.csv). Run `Compare Revka and Medal.cmd` to measure it on your own PC.

### Which codec?

Revka recorded the same game three times on an RTX 5070 Laptop GPU, once with each codec at its High setting (1080p, 60 fps), its cache on the disk:

| | H.264, 20 Mbps | H.265, 12 Mbps | AV1, 10 Mbps |
|---|---:|---:|---:|
| **Graphics card** (video encoder) | 7.9 % | **4.9 %** | 6.6 % |
| **Encoder time** per frame | 1.40 ms | **0.96 ms** | 1.17 ms |
| **CPU** | 0.25 % | 0.24 % | 0.20 % |
| **RAM in use** | 32 MB | 31 MB | 30 MB |
| **Written to the disk** while playing | 2.4 MB/s | 1.4 MB/s | **1.2 MB/s** |
| **A 30-second clip** | 71 MB | 44 MB | **36 MB** |

The three clips look the same. H.265 is the least work for the graphics card and about 40 % smaller than H.264, so it's Revka's standard choice. AV1 is smaller still, for a little more work, on cards that can record it (NVIDIA RTX 40, AMD RX 7000, Intel Arc and newer); Revka only offers the codecs your card can really record. H.264 plays in every app.

## A look around

| | |
|---|---|
| <a href="docs/readme/replay.png"><img src="docs/readme/replay.png" alt="Replay library"></a><br>**Replay**: your clips by game and day | <a href="docs/readme/player.png"><img src="docs/readme/player.png" alt="Clip editor"></a><br>**Clip editor**: trim on a picture timeline |
| <a href="docs/readme/replay-quality.png"><img src="docs/readme/replay-quality.png" alt="Replay quality with recommended settings"></a><br>**Quality**: a recommended setting for each choice, and what it costs | <a href="docs/readme/replay-cache.png"><img src="docs/readme/replay-cache.png" alt="Replay cache: on the disk or in memory"></a><br>**Cache**: on the disk or in memory, with what each costs |
| <a href="docs/readme/game-boost.png"><img src="docs/readme/game-boost.png" alt="Game Boost while a game runs"></a><br>**Game Boost**: your game live, and what holds it back | <a href="docs/readme/overlay.png"><img src="docs/readme/overlay.png" alt="Overlay settings with a live preview"></a><br>**Overlay**: pick, reorder and style each reading |
| <a href="docs/readme/devices.png"><img src="docs/readme/devices.png" alt="Device batteries"></a><br>**Devices**: batteries on the page and the taskbar | <a href="docs/readme/monitor.png"><img src="docs/readme/monitor.png" alt="Live sensor readings"></a><br>**Monitor**: every reading and where it comes from |
| <a href="docs/readme/privacy.png"><img src="docs/readme/privacy.png" alt="Privacy tweaks"></a><br>**Tweaks**: explained, rated and undoable | <a href="docs/readme/cooling.png"><img src="docs/readme/cooling.png" alt="Cooling page"></a><br>**Cooling**: your case, its fans and their headers |
| <a href="docs/readme/memory.png"><img src="docs/readme/memory.png" alt="Memory page"></a><br>**Memory**: what's using RAM, trim and clear | <a href="docs/readme/network.png"><img src="docs/readme/network.png" alt="Network page"></a><br>**Network**: ping, jitter, packet loss and DNS |
| <a href="docs/readme/settings.png"><img src="docs/readme/settings.png" alt="Appearance settings"></a><br>**Appearance**: backgrounds, light or dark, any accent | <a href="docs/readme/home-light.png"><img src="docs/readme/home-light.png" alt="Home in the light theme"></a><br>**Light theme** |

## Install

> [!IMPORTANT]
> Download Revka only from this page's [Releases](https://github.com/elbetaa/Revka/releases). Revka doesn't sell anything and has no other download site.

1. Download `Revka-<version>-win64.zip` from the [latest release](https://github.com/elbetaa/Revka/releases/latest) and unzip it anywhere, keeping the `tools` folder next to `Revka.exe`.
2. Run `Revka.exe` and allow the administrator prompt. Temperatures, fans and some boosts need it. **Settings › Start-up › Start with Windows** starts Revka when you sign in, without asking again.
3. For CPU temperatures and fans, **Monitor › Settings** installs the free PawnIO driver.

### What's in the download

The zip is about 10 MB and unzips to about 22 MB. Nothing is installed: Revka runs from wherever you put it, and deleting the folder removes the program.

| File | Size | What it's for |
|---|---:|---|
| `Revka.exe` | 19 MB | The whole app: every page, the overlay, Game Boost, Replay and the tweaks. |
| `tools\PresentMon.exe` | 1 MB | Intel's frame-time reader, used for the overlay's FPS only when Revka's own reader can't start. |
| `tools\HeadsetControl\headsetcontrol.exe` | 1.4 MB | Reads the battery of SteelSeries, Logitech, Corsair and other headsets that don't report it to Windows. |
| `LICENSE.txt`, `THIRD-PARTY-NOTICES.txt` | small | Revka's licence, and the licences of everything built into it. |
| `tools\*-LICENSE.txt`, `HeadsetControl-SOURCE.txt`, `TWEAK-CREDITS.md` | small | Licences, source links and credits for the two tools and the tweak lists. |

Revka works without the `tools` folder; you'd only lose the FPS fallback and those headset batteries. When Revka updates itself, it replaces `Revka.exe` only.

Revka keeps itself up to date from **Settings › Updates**: it tells you when a new version is out, and can install updates by itself (never while you're playing). Each download is checked against the checksum GitHub publishes before it replaces anything.

> [!NOTE]
> Revka isn't code-signed yet, so Windows may say it's from an unknown publisher. Choose **More info**, then **Run anyway**.

<details>
<summary><b>Uninstalling</b></summary>

Turn off **Start with Windows** in Settings › Start-up, quit Revka from its tray icon, and delete its folder. Your settings are in `%APPDATA%\Revka` (Settings › About › Revka's data folder) and your clips in `Videos\Revka`.
</details>

<details>
<summary><b>Building from source</b></summary>

Needs Rust (stable) and the Visual Studio Build Tools with the Windows SDK.

```powershell
git clone https://github.com/elbetaa/Revka.git
cd Revka/slint-preview
cargo build --release
# target\release\revka.exe; copy tools\ next to it for FPS and headsets
```
</details>

## Under the hood

Written in Rust with [Slint](https://slint.dev) using its software renderer by default, so the window costs no graphics-card time and little memory (Settings › Rendering can switch it to the GPU). The overlay is drawn with Direct2D on the CPU into a click-through window. Replay captures with Windows Graphics Capture and encodes with Media Foundation on the graphics card.

| Folder | What's in it |
|---|---|
| `slint-preview/ui` | The window: pages, controls and theme (`.slint`) |
| `slint-preview/src/boost` | Game Boost: detection, changes and their undo record |
| `slint-preview/src/recorder` | Replay: capture, encoding, sound, the clip library and editor |
| `slint-preview/src/overlay` | The in-game overlay and frame-rate reading |
| `slint-preview/src/devices` | Device batteries (HID, Bluetooth, HeadsetControl) |
| `slint-preview/src/tweaks` | Tweaks, start-up apps, History |
| `slint-preview/src/hw` | Sensors and fan control |
| `slint-preview/src/update.rs` | Checking for and installing updates |

## Thanks

[Slint](https://slint.dev) (royalty-free licence) for the window, [Lucide](https://lucide.dev) icons (ISC), [rustyfiles](https://github.com/gelenmedya/rustyfiles) for the Solid look (MIT), [PawnIO](https://github.com/namazso/PawnIO.Modules)'s signed modules for sensors (LGPL-2.1), [Intel PresentMon](https://github.com/GameTechDev/PresentMon) for frame rates (MIT), [HeadsetControl](https://github.com/Sapd/HeadsetControl) for headset batteries (GPL-3.0, shipped unchanged as its own program), Chris Titus Tech's WinUtil and Raphire's Win11Debloat (both MIT) for many tweaks, and Zheer Khalid's SnapForge for the Replay approach (MIT).

## Licence

Revka is free software under the [MIT licence](LICENSE). What it includes keeps its own licence: the full texts are in [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) (in the download too), and next to each program in the `tools` folder.

Revka isn't affiliated with or endorsed by any company named on this page. Medal, NVIDIA, AMD, Intel, Counter-Strike 2, Logitech, Razer, PlayStation, Xbox and the other product names are trademarks of their owners, used here only to say what Revka works with or was compared with.
