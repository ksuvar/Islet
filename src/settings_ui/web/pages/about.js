// Settings page "about" (sidebar order is fixed in settings_ui/mod.rs). Rows: see controls.js.
Islet.page("about", (ui) => {
  const m = Islet.meta();
  return [
    ui.info("ui.version", m.version),
    ui.info("ui.settings_file", m.settings_file),
    ui.info("ui.log_file", m.log),
    m.safe_mode ? ui.info("ui.safe_mode", Islet.t("ui.on")) : null,
    ui.actions("ui.data_folder", [["ui.open", "about.open_folder"]]),
  ];
});
