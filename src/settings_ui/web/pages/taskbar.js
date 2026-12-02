// Settings page "taskbar" (sidebar order is fixed in settings_ui/mod.rs). Rows: see controls.js.
Islet.page("taskbar", (ui) => [
  ui.toggle("taskbar.enabled"),
  ui.select("taskbar.style", ["notch", "island"]),
  ui.select("taskbar.position", ["bottom", "left", "right"]),
  ui.toggle("taskbar.every_screen"),
  ui.toggle("taskbar.per_screen_apps"),
  ui.toggle("taskbar.hide_over_maximized"),
  ui.toggle("taskbar.previews"),
  ui.toggle("taskbar.start_menu"),
  ui.toggle("taskbar.win_number"),
  ui.toggle("taskbar.dock_effect"),
  ui.slider("taskbar.dock_size", 100, 200, 5, "%"),
  ui.toggle("taskbar.alt_tab"),
  ui.select("taskbar.alt_tab_style", ["ring", "fan", "flip3d"]),
  ui.toggle("taskbar.show_all_tray_icons"),
  ui.toggle("taskbar.hide_windows_taskbar"),
  ui.toggle("taskbar.autohide_when_side"),
]);
