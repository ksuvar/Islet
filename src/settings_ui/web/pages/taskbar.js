// Settings page "taskbar" (sidebar order is fixed in settings_ui/mod.rs). Rows: see controls.js.
Islet.page("taskbar", (ui) => {
  const on = "taskbar.enabled";
  return [
    ui.head("islet_taskbar"),
    // Turning our taskbar on also hides Windows' one; the user can show it again below.
    ui.toggle("taskbar.enabled", { onSet: (v) => v && Islet.set("taskbar.hide_windows_taskbar", true) }),
    ui.note("ui.safe_mode_off", { when: () => Islet.meta().safe_mode }),
    ui.seg("taskbar.style", ["notch", "island"], { when: on }),
    ui.seg("taskbar.position", ["bottom", "left", "right"], { when: on }),
    ui.toggle("taskbar.every_screen", { when: on }),
    ui.toggle("taskbar.per_screen_apps", { when: (g) => g(on) && g("taskbar.every_screen") }),
    ui.toggle("taskbar.hide_over_maximized", { when: on }),
    ui.toggle("taskbar.previews", { when: on }),
    ui.toggle("taskbar.start_menu", { when: on }),
    ui.toggle("taskbar.win_number", { when: on }),
    ui.toggle("taskbar.dock_effect", { when: on }),
    ui.slider("taskbar.dock_size", 100, 200, 5, "%", { when: (g) => g(on) && g("taskbar.dock_effect") }),
    ui.chips("taskbar.pinned", { add: "app", full: true, when: on }),
    ui.head("tray"),
    ui.actions("ui.tray_choose", [["ui.open_windows_settings", () => Islet.call("settings_ui.open_uri", "ms-settings:taskbar")]], { plain: true, when: on }),
    ui.head("windows_taskbar"),
    ui.toggle("taskbar.hide_windows_taskbar", { when: on }),
    ui.toggle("taskbar.autohide_when_side", { when: (g) => g(on) && g("taskbar.position") !== "bottom" }),
  ];
});
