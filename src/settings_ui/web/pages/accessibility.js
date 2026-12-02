// Settings page "accessibility" (sidebar order is fixed in settings_ui/mod.rs). Rows: see controls.js.
Islet.page("accessibility", (ui) => [
  ui.head("reading"),
  ui.select("accessibility.text_size", ["system", "default", "large", "larger", "largest", "extra_large"]),
  ui.select("accessibility.higher_contrast", ["system", "on", "off"]),
  ui.head("motion_timing"),
  ui.select("accessibility.reduce_motion", ["system", "on", "off"]),
  ui.toggle("accessibility.keep_notices_longer"),
], { preview: true });
