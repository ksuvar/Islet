// Settings page "streaming" (sidebar order is fixed in settings_ui/mod.rs). Rows: see controls.js.
Islet.page("streaming", (ui) => [
  ui.head("obs"),
  ui.toggle("streaming.obs"),
  ui.text("streaming.obs_host"),
  ui.number("streaming.obs_port", 1, 65535),
  ui.password("streaming.obs_password"),
  ui.head("chat"),
  ui.toggle("streaming.chat_overlay"),
  ui.text("streaming.twitch_channel"),
  ui.text("streaming.youtube_channel"),
]);
