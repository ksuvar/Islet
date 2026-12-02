// Settings page "wallpaper" (sidebar order is fixed in settings_ui/mod.rs). Rows: see controls.js.
Islet.page("wallpaper", (ui) => [
  ui.toggle("wallpaper.enabled"),
  ui.text("wallpaper.video"),
  ui.slider("wallpaper.hue", -180, 180, 1, "°"),
  ui.slider("wallpaper.saturation", 0, 200, 5, "%"),
  ui.slider("wallpaper.brightness", -100, 100, 5, "%"),
  ui.slider("wallpaper.contrast", 0, 200, 5, "%"),
]);
