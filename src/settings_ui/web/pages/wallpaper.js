// Settings page "wallpaper" (sidebar order is fixed in settings_ui/mod.rs). Rows: see controls.js.
Islet.page("wallpaper", (ui) => [
  ui.head("live_wallpaper"),
  ui.toggle("wallpaper.enabled"),
  ui.note("ui.safe_mode_off", { when: () => Islet.meta().safe_mode }),
  ui.text("wallpaper.video", { wide: true, pick: "video" }),
  ui.head("picture"),
  ui.slider("wallpaper.hue", -180, 180, 1, "°"),
  ui.slider("wallpaper.saturation", 0, 200, 5, "%"),
  ui.slider("wallpaper.brightness", -100, 100, 5, "%"),
  ui.slider("wallpaper.contrast", 0, 200, 5, "%"),
  ui.actions("ui.reset_picture", [["ui.reset", () => {
    Islet.set("wallpaper.hue", 0);
    Islet.set("wallpaper.saturation", 100);
    Islet.set("wallpaper.brightness", 0);
    Islet.set("wallpaper.contrast", 100);
  }]], { plain: true }),
]);
