// Settings page "general" (sidebar order is fixed in settings_ui/mod.rs). Rows: see controls.js.
Islet.page("general", (ui) => [
  ui.language("general.language"),
  ui.toggle("general.run_at_startup"),
  ui.toggle("general.slim_strip"),
  ui.select("general.open_on", ["last_tab", "music"]),
  ui.toggle("general.cpu_rendering"),
]);
