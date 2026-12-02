// Settings page "keys" (sidebar order is fixed in settings_ui/mod.rs). Rows: see controls.js.
Islet.page("keys", (ui) => [
  ui.hotkey("keys.toggle_card"),
  ui.hotkey("keys.play_pause"),
  ui.hotkey("keys.timer"),
  ui.hotkey("keys.hide"),
  ui.hotkey("keys.mic_mute"),
  ui.hotkey("keys.obs_record"),
  ui.hotkey("keys.obs_stream"),
  ui.hotkey("keys.next_audio_output"),
  ui.hotkey("keys.power_mode"),
  ui.hotkey("keys.colour_pick"),
  ui.hotkey("keys.screenshot"),
  ui.hotkey("keys.screen_record"),
  ui.hotkey("keys.new_reminder"),
  ui.hotkey("keys.stream_chat"),
  ui.hotkey("keys.mirror"),
  ui.list("keys.launcher"),
]);
