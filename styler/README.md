# islet_styler

Restyles Windows 11 shell flyouts to match Islet while Islet runs (ARCHITECTURE.md "Shell styling").
The host side is `src/services/styler.rs`; the shared protocol is `src/proto.rs` (compiled into both).

Build and ship (its own workspace, `panic = "unwind"`):

```
cargo build --release --manifest-path styler/Cargo.toml
copy styler\target\release\islet_styler.dll next to islet.exe
```

Without the DLL Islet logs one warning and the panels stay stock. Selectors can be overridden without a
new build by `%APPDATA%\Islet\styler-selectors.json` (same format as `selectors.json`, version 1).

## Runtime test plan (Windows 11, release build)

1. Start Islet, wait 2 s: the log shows `styler: attaching to <pid> (Shell)`; no `InitializeXamlDiagnosticsEx`
   failure. Open notification center, calendar and quick settings: they take the island surface and accent.
2. Change Settings > Appearance > surface (Black, OLED, Pure white, Acrylic, Glass, a tinted theme) and the
   accent with a flyout open: it restyles live. Pure white switches the flyouts to the light theme.
3. Toggle single panels off/on: only that panel returns to stock / is styled again.
4. Turn "Style Windows panels" off: every flyout returns to stock; the log shows the DLL report (matched rule
   ids, errors). Turn it on again within 6 s: the attach waits for the revert, then succeeds.
5. Turn Start on: StartMenuExperienceHost is attached; Start takes the surface.
6. Quit Islet from the tray: flyouts return to stock. Then end islet.exe from Task Manager while attached:
   flyouts return to stock within a few seconds (the DLL saw the process handle signal). In both cases
   `islet_styler.dll` is no longer listed in ShellExperienceHost's modules (Process Explorer) after a moment.
7. Restart Explorer once: Islet re-attaches. Restart it twice within 2 minutes: styling turns off, the
   "Explorer keeps restarting" dialog shows; check each button (Restart Explorer / Keep styling off / safe mode).
8. `islet.exe --safe`: nothing is attached. On Windows 10 the "Windows panels" rows are not shown and nothing
   is attached.
9. Start a fullscreen game before Islet attaches: no attach until the game leaves the front.
10. Unmatched selectors after a Windows update: the report in the log lists which rule ids matched; fix names
    in `styler-selectors.json` and toggle the setting to reload.
