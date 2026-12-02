# Islet

Islet is a notch-style island for Windows 10 and 11, written in Rust. A small pill sits at the top of the screen.
Rest the pointer on it and it opens into a music card. When the volume changes, it shows a volume indicator.
Islet draws everything on the GPU with Direct3D 11, Direct2D and DirectComposition. When nothing animates, it
uses 0% CPU.

Islet, Windows 10 ve 11 için Rust ile yazılmış bir ada (notch) uygulamasıdır. Ekranın üstünde küçük bir hap
durur. İmleci üzerinde bekletince müzik kartına dönüşür. Ses değişince ses göstergesini gösterir. Her şeyi
Direct3D 11, Direct2D ve DirectComposition ile GPU'da çizer. Hiçbir şey hareket etmezken işlemci kullanımı %0'dır.

Islet is in early development. Many features are still being built.

## Build

```
cargo build --release
cargo test
```

Building needs Rust 1.85 or newer (edition 2024). The settings window needs the WebView2 runtime, which
Windows 11 includes.

## Run

```
target\release\islet.exe              # starts the island (one instance at a time)
target\release\islet.exe --settings   # opens Settings in the running instance
```

- Rest the pointer on the pill and the card opens after `island.open_delay_ms` (150 ms by default). Move the
  pointer away and the card closes.
- The mouse wheel over the island changes the volume. A right click shows Settings, Hide and Quit.
- A left click on the tray icon opens the card. A right click shows the same menu.
- Islet keeps settings in `%APPDATA%\Islet\settings.json` and the previous version in `settings.json.bak`.
- Islet writes its log to `%APPDATA%\Islet\islet.log`. Set `ISLET_TRACE=1` to also log island states,
  window rectangles, hover events, card open and close, and frame start and stop:

```
set ISLET_TRACE=1 && target\release\islet.exe        (cmd)
$env:ISLET_TRACE=1; .\target\release\islet.exe       (PowerShell)
```

## Architecture

[ARCHITECTURE.md](ARCHITECTURE.md) describes the module layout, the `Feature`, `Tab`, `Activity`, `HudView`
and `Material` interfaces, and the one line each new feature adds to register itself.

## License

Islet is free software under the GNU General Public License v3.0 or later. The full text is in
[LICENSE](LICENSE). You may use, study, change and share it. If you share a changed version, you must share its
source code under the same license.

The name "Islet" and the Islet logo are not covered by the license. A fork or a changed version must use a
different name and logo.

Bug reports and feature ideas are welcome in Issues.

Copyright The Islet Authors.
