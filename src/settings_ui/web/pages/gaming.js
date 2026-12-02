// Settings page "gaming" (sidebar order is fixed in settings_ui/mod.rs). Rows: see controls.js.
Islet.page("gaming", (ui) => {
  const strip = "gaming.gamer_overlay";
  return [
    ui.head("fullscreen"),
    ui.seg("island.fullscreen_games", ["strip", "hide", "keep"]),
    ui.toggle("gaming.hide_in_fullscreen"),
    ui.head("overlay"),
    ui.toggle("gaming.gamer_overlay"),
    ui.actions("ui.fps_permission", [["ui.allow", "gaming.allow_fps"]], { plain: true, when: strip }),
    ui.toggle("gaming.overlay_everywhere", { when: strip }),
    ui.toggle("gaming.overlay_every_fullscreen", { when: strip }),
    ui.toggle("gaming.fps", { when: strip }),
    ui.toggle("gaming.cpu", { when: strip }),
    ui.toggle("gaming.gpu", { when: strip }),
    ui.toggle("gaming.ram", { when: strip }),
    ui.toggle("gaming.network", { when: strip }),
    ui.toggle("gaming.upload", { when: strip }),
    ui.toggle("gaming.clock", { when: strip }),
    ui.toggle("gaming.usage_bars", { when: strip }),
    ui.seg("gaming.strip_background", ["black", "glass", "none"], { when: strip }),
    ui.head("rules"),
    ui.rules("gaming.rules", ["hide", "strip", "normal"]),
    ui.note("ui.anticheat"),
  ];
});
