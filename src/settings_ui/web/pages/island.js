// Settings page "island" (sidebar order is fixed in settings_ui/mod.rs). Rows: see controls.js.
Islet.page("island", (ui) => {
  const side = "island.position=left_side|right_side";
  // Displays: main, every, or one by its Windows device name, labelled "Display 2 · 2560 × 1440".
  const mons = Islet.meta().monitors || [];
  const labels = {};
  mons.forEach((m, i) => (labels[m.device] = Islet.tf("ui.display_n", { n: i + 1, w: m.w, h: m.h })));
  const displays = ["main", "every", ...(mons.length > 1 ? mons.map((m) => m.device) : [])];
  return [
    ui.head("layout"),
    ui.seg("island.layout_mode", ["floating", "bar"]),
    ui.seg("island.floating_behaviour", ["pass_through", "make_way"], { when: "island.layout_mode=floating" }),
    ui.seg("island.fullscreen_apps", ["handle", "hide", "keep"]),
    ui.head("placement"),
    ui.seg("island.position", ["left", "center", "right", "left_side", "right_side"]),
    ui.slider("island.edge_margin", 0, 200, 4, "px", { live: true, when: "island.position=left|right" }),
    ui.slider("island.side_height", 0, 100, 1, "%", { live: true, when: side }),
    ui.seg("island.monitor", displays, { labels, tall: mons.length > 1 }),
    ui.toggle("island.hidden_until_hover"),
    ui.slider("island.open_delay_ms", 0, 1000, 10, "ms"),
    ui.toggle("island.reverse_scroll"),
    ui.seg("island.animation_speed", ["relaxed", "normal", "quick"]),
    ui.head("huds"),
    ui.toggle("huds.volume"),
    ui.toggle("huds.hide_windows_flyout", { when: "huds.volume" }),
    ui.toggle("huds.brightness"),
    ui.toggle("huds.battery"),
    ui.toggle("island.battery_time_left", { when: "huds.battery" }),
    ui.toggle("huds.bluetooth"),
    ui.toggle("huds.lock_keys"),
    ui.head("live"),
    ui.toggle("island.downloads"),
    ui.toggle("island.sensor_indicator"),
    ui.toggle("island.privacy_dot_pill", { when: "island.sensor_indicator" }),
    ui.chips("island.sensor_ignore", { add: "app", when: "island.sensor_indicator" }),
    ui.head("now_playing"),
    ui.toggle("island.lyrics"),
    ui.toggle("island.title_in_pill"),
    ui.seg("island.music_from", ["every", "only", "all_but"], "c.music_from."),
    ui.chips("island.music_apps", { add: "app", when: "island.music_from!=every" }),
    ui.head("captures"),
    ui.toggle("island.hide_from_captures"),
    ui.toggle("island.glass_in_captures"),
  ];
}, { preview: true });
