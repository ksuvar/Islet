// Settings page "tools" (sidebar order is fixed in settings_ui/mod.rs). Rows: see controls.js.
Islet.page("tools", (ui) => [
  ui.head("video_photo"),
  ui.chips("tools.export_folders", { add: "folder", sep: ";" }),
  ui.toggle("tools.night_light_warning"),
  ui.toggle("tools.media_info_on_drop"),
  ui.note("", { text: Islet.tf("ui.colour_picker_note", { key: Islet.get("keys.colour_pick") || Islet.t("ui.no_key") }) }),
  ui.head("scripts"),
  ui.toggle("tools.notify_endpoint"),
  ui.note("ui.safe_mode_off", { when: () => Islet.meta().safe_mode }),
  ui.number("tools.port", 1024, 65535, { when: "tools.notify_endpoint" }),
  ui.code(Islet.tf("ui.endpoint_examples", { port: Islet.get("tools.port") })),
]);
