// Settings page "about" (sidebar order is fixed in settings_ui/mod.rs). Rows: see controls.js.
Islet.page("about", (ui) => {
  const m = Islet.meta();
  const link = (name) => () => Islet.call("links.open", name);
  const exportLog = async () => {
    const r = await Islet.call("about.export_log");
    Islet.toast(r && r.ok ? Islet.tf("ui.log_saved", { path: r.path }) : Islet.tf("ui.log_failed", { error: (r && r.error) || "" }));
  };
  const top = ui.head("about");
  top.prepend(ui.el("img", { src: "islet.svg", alt: "", width: 64, height: 64 }));
  return [
    top,
    ui.info("ui.version", "Islet Desktop " + m.version),
    ui.note("ui.licence"),
    ui.head("support"),
    ui.actions("links.star_hint", [["links.star", link("star")], ["links.sponsor", link("sponsor")], ["links.coffee", link("coffee")]]),
    ui.head("footprint"),
    ui.footprint(),
    ui.head("troubleshooting"),
    ui.actions("ui.export_log", [["ui.save_log", exportLog]], { plain: true }),
    ui.actions("ui.data_folder", [["ui.open", "about.open_folder"]], { plain: true }),
    ui.info("ui.settings_file", m.settings_file),
    ui.info("ui.log_file", m.log),
    ui.actions("ui.restart", [["ui.restart_btn", "restart", ""], ["ui.restart_safe", "restart", "safe"]], { plain: true }),
    m.safe_mode ? ui.info("ui.safe_mode", Islet.t("ui.on")) : null,
    ui.actions("uninstall.row", [["uninstall.settings_button", "uninstall"]], { danger: true }),
  ];
});
