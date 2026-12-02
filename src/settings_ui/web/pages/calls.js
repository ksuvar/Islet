// Settings page "calls" (sidebar order is fixed in settings_ui/mod.rs). Rows: see controls.js.
Islet.page("calls", (ui) => [
  ui.head("calls"),
  ui.toggle("calls.call_timer"),
  ui.toggle("calls.mic_hud"),
  ui.toggle("calls.call_tab"),
  ui.toggle("calls.meeting_clock"),
  ui.head("mirror"),
  ui.toggle("calls.mirror"),
  ui.toggle("calls.mirror_ring_light", { when: "calls.mirror" }),
  ui.text("calls.camera", Islet.t("ui.default_camera")),
]);
