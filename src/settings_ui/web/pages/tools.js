// Settings page "tools" (sidebar order is fixed in settings_ui/mod.rs). Rows: see controls.js.
Islet.page("tools", (ui) => [
  ui.text("tools.export_folders", Islet.t("ui.folders_hint")),
  ui.toggle("tools.night_light_warning"),
  ui.toggle("tools.media_info_on_drop"),
  ui.toggle("tools.notify_endpoint"),
  ui.number("tools.port", 1024, 65535),
]);
