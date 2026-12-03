<p align="center"><img src="assets/png/i256.png" width="96" alt="Islet Desktop logo"></p>

# Islet Desktop

Islet Desktop puts a small island at the top of your screen on Windows 10 and 11. Rest the pointer on it and it opens
into a card with your music, notifications, files and more. When you change the volume or brightness, it shows
the level there. When nothing moves, Islet uses 0% CPU and very little memory.

Islet Desktop, Windows 10 ve 11'de ekranın üstüne küçük bir ada koyar. İmleci üzerinde bekletince müzik, bildirimler,
dosyalar ve daha fazlasını gösteren bir karta dönüşür. Ses ya da parlaklık değişince seviyeyi orada gösterir.
Hiçbir şey hareket etmezken işlemci kullanımı %0'dır.

Islet is in early development. Some features are still being built.

## Features

- **Music:** cover art, playback controls, a progress bar you can drag, and a live visualizer on the resting pill.
  Synced lyrics are optional.
- **Indicators:** volume, brightness, battery, Bluetooth, lock keys and microphone mute. A coloured dot shows when
  an app uses your microphone, camera or screen.
- **Card tabs:** notifications, a files shelf, clipboard history, quick controls, a web drawer, a launcher, a
  camera mirror, calls and AI agent sessions.
- **Widgets:** clock, calendar, weather, reminders, focus timer, to-do, notes, system stats and many more, in the
  island or on the desktop.
- **Gaming:** hides in fullscreen games and can show a small FPS strip. Islet never touches game processes.
- **Look:** island or notch shape, several surfaces (black, OLED black, glass, tinted themes), your accent colour,
  an optional taskbar and live wallpaper.
- **Languages:** 21 languages.

The island never takes your clicks. Clicks on the resting pill go to the window below it, such as a browser tab.

## Install

1. Open the [Releases](https://github.com/ksuvar/Islet/releases) page.
2. Download the setup from the latest release and run it.
3. Islet Desktop starts and shows its icon in the tray. Right click the icon for Settings.

No install wanted? Download `Islet-<version>-portable.exe` instead. It is the same app as one file and runs from
any folder.

The downloads are plain .exe files. They are not packed or obfuscated. GitHub Actions builds every release
from this repository. Each download has a `.sha256` file next to it, and GitHub keeps a record of the build that
made it. To check a download in PowerShell with the [GitHub CLI](https://cli.github.com):

```
Get-FileHash .\IsletSetup-<version>.exe -Algorithm SHA256
gh attestation verify .\IsletSetup-<version>.exe --repo ksuvar/Islet
```

Islet Desktop needs Windows 10 or 11. The settings window and the web tab use the Microsoft Edge WebView2 Runtime.
Windows 11 includes it. On Windows 10 the setup offers to install it. Without it the island still runs, but
Settings and the web tab do not open.

Release files are not code signed, so Windows SmartScreen may warn before the first start. Use the checks
above to make sure the file is the one GitHub built from this repository.

## Privacy

The full policy is in [PRIVACY.md](PRIVACY.md).

- Islet has no telemetry and no account. It does not collect or send anything about you.
- The update check asks GitHub for the latest release. When you click Update, it downloads the setup and its
  checksum from GitHub. You can turn automatic checks off in Settings.
- Some features you turn on use the network, and each sends only what its request needs: weather and air
  quality (Open-Meteo), lyrics (LRCLIB), exchange rates (European Central Bank), the stock and coin ticker
  (Yahoo Finance), stream chat (Twitch or YouTube), OBS, and the web sites you add. The phone connection opens
  a server on your local network for the phones you pair. The full list is in
  [PRIVACY.md](PRIVACY.md).
- Settings live in `%APPDATA%\Islet\settings.json` and the log in `%APPDATA%\Islet\islet.log`. They stay on your
  PC.

## Support

If you like Islet, a star on GitHub helps.

- [Star on GitHub](https://github.com/ksuvar/Islet)
- [Sponsor on GitHub](https://github.com/sponsors/ksuvar)
- [Support Islet Desktop (Buy Me a Coffee)](https://www.buymeacoffee.com/keremsuvar)

## Building from source

You need Rust 1.85 or newer (edition 2024).

```
powershell -ExecutionPolicy Bypass -File tools\build.ps1
cargo test
cargo test --manifest-path setup/Cargo.toml
```

`tools\build.ps1` builds `islet_styler.dll` (the shell styler, a separate crate in `styler/`), then
`islet.exe` with the DLL inside it, then the installer (`setup/`). A plain `cargo build --release` gives an
`islet.exe` without the DLL; the Windows panel styling settings are hidden then. The release files go to `dist\`:
`IsletSetup-<version>.exe`, `Islet-<version>-portable.exe`, a `.sha256` for each and `SHA256SUMS.txt`. Pass
`-Zip` to add a portable zip and `-NoSetup` to skip the installer.

```
target\release\islet.exe              # starts the island (one instance at a time)
target\release\islet.exe --settings   # opens Settings in the running instance
target\release\islet.exe --safe       # starts with risky or optional features off for this session
```

Set `ISLET_TRACE=1` to also log island states, window rectangles, hover events, card open and close, and frame
start and stop:

```
set ISLET_TRACE=1 && target\release\islet.exe        (cmd)
$env:ISLET_TRACE=1; .\target\release\islet.exe       (PowerShell)
```

[ARCHITECTURE.md](ARCHITECTURE.md) describes the module layout, the `Feature`, `Tab`, `Activity`, `HudView`
and `Material` interfaces, and the one line each new feature adds to register itself.

## Contributing

Issues and pull requests are welcome. By sending a pull request you agree that your change is released under
the same license as Islet (GPL-3.0-or-later).

## License

Islet Desktop is free software under the GNU General Public License v3.0 or later. The full text is in
[LICENSE](LICENSE). You may use, study, change and share it. If you share a changed version, you must share its
source code under the same license.

The names "Islet" and "Islet Desktop" and the Islet logo are not covered by the license. A fork or a changed version must use a
different name and logo.


Copyright The Islet Authors.
