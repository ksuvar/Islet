// Settings page "agents" (sidebar order is fixed in settings_ui/mod.rs). Rows: see controls.js.
// Connectors: Connect / Disconnect send `agents.connect` / `agents.disconnect` with the id; the agents
// feature answers on status key `agents.<id>` (asked once with `agents.status` when the page opens).
const CONNECTORS = [
  ["claude", "Claude Code"], ["codex", "Codex"], ["gemini", "Gemini CLI / Antigravity"], ["t3", "T3 Code"], ["hermes", "Hermes"],
  ["cursor", "Cursor CLI"], ["opencode", "OpenCode"], ["aider", "Aider"], ["copilot", "GitHub Copilot CLI"], ["qwen", "Qwen Code"],
];

// One button per connector that follows the state the feature reports: connected shows Disconnect,
// not connected shows Connect, not installed disables it.
function connector(ui, id, name) {
  const key = "agents." + id;
  const status = ui.el("span", { className: "status" });
  status.dataset.key = key;
  status.setAttribute("aria-live", "polite");
  const b = ui.btn(Islet.t("ui.connect"), () => Islet.action(b._on ? "agents.disconnect" : "agents.connect", id, key), "btn");
  const sync = () => {
    const tone = status.className.replace("status", "").trim();
    b._on = tone === "ok";
    b.textContent = Islet.t(b._on ? "ui.disconnect" : "ui.connect");
    b.disabled = tone === "missing";
  };
  new MutationObserver(sync).observe(status, { attributes: true, attributeFilter: ["class"] });
  const box = ui.el("span", { className: "connector" }, status, b);
  return ui.row("agent." + id, box, { label: name, hint: Islet.t("agent." + id + ".hint", ""), search: name });
}

Islet.page("agents", (ui) => {
  const on = "agents.show";
  const rows = [
    ui.head("on_island"),
    ui.toggle("agents.show"),
    ui.toggle("agents.tab", { when: on }),
    ui.toggle("agents.notify_needs_you", { when: on }),
    ui.toggle("agents.needs_you_sound", { when: (g) => g(on) && g("agents.notify_needs_you") }),
    ui.toggle("agents.notify_done", { when: on }),
    ui.head("limits"),
    ui.toggle("agents.limits"),
    ui.toggle("agents.limits_on_pill", { when: "agents.limits" }),
    connector(ui, "claude_limits", Islet.t("agent.claude_limits", "Claude Code plan limits")),
    ui.head("connectors"),
    CONNECTORS.map(([id, name]) => connector(ui, id, name)),
    ui.head("own_agents"),
    ui.chips("agents.custom", { add: "text" }),
    ui.code(Islet.tf("ui.agent_example", { port: Islet.get("tools.port") })),
  ];
  // Ask for each connector's state once the rows are on screen (not while searching).
  setTimeout(() => { if (rows[1].isConnected) [...CONNECTORS, ["claude_limits"]].forEach(([id]) => Islet.action("agents.status", id)); });
  return rows;
});
