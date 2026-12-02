// Settings page "general" (sidebar order is fixed in settings_ui/mod.rs). Rows: see controls.js.
Islet.page("general", (ui) => [
  ui.head("language"),
  ui.language("general.language"),
  ui.head("general"),
  ui.toggle("general.run_at_startup"),
  ui.toggle("general.slim_strip"),
  ui.seg("general.open_on", ["last_tab", "music"]),
  ui.toggle("general.cpu_rendering"),
  ui.head("updates"),
  ui.toggle("general.check_updates"),
  ui.info("upd.current", "Islet " + Islet.meta().version),
  ui.actions("upd.check", [["upd.check_now", "update.check_now"]], { status: "update", plain: true }),
  available(ui),
]);

/** "Islet <v> is available": the label follows the version while the page is open (a later check may find a newer one). */
function available(ui) {
  const text = () => Islet.tf("upd.available", { v: Islet.get("general.update_available") || "" });
  const r = ui.actions("upd.available", [["upd.update", "update.install"], ["upd.later", "update.later"], ["upd.skip", "update.skip"]], {
    label: text(),
    when: "general.update_available!=",
    hint: "",
  });
  const span = r.querySelector(".label span");
  span.dataset.path = "general.update_available";
  span._sync = () => { span.textContent = text(); };
  return r;
}
