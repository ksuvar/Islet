// Islet settings app: IPC with Rust, the page registry, the sidebar (order comes from pages.json, which
// the Rust asset table fixes), cross-page search, the live island preview slot, action status, and
// in-place refresh when settings change anywhere.
"use strict";

const Islet = (() => {
  const ipc = window.chrome && window.chrome.webview;
  const send = (m) => ipc && ipc.postMessage(JSON.stringify(m));
  const pages = new Map(); // page id -> { build: (ui) => [rows], opts }
  let S = {}, T = {}, M = {}, order = [], cur = "general", query = "";
  const $ = (id) => document.getElementById(id);
  const ICONS = {
    general: "", accessibility: "", appearance: "", island: "", taskbar: "", panels: "",
    widgets: "", wallpaper: "", calls: "", streaming: "", gaming: "", agents: "",
    tools: "", keys: "", about: "",
  };

  const t = (key, fallback) => (key in T ? T[key] : fallback !== undefined ? fallback : key);
  /** `t` with `{name}` placeholders filled from `vars`. */
  const tf = (key, vars, fallback) => t(key, fallback).replace(/\{(\w+)\}/g, (m, k) => (k in vars ? vars[k] : m));
  const get = (path) => path.split(".").reduce((o, k) => (o == null ? undefined : o[k]), S);

  /** Registers a page: `build(ui)` returns an array of rows (see controls.js); `opts.preview` shows the
   *  live island above it. */
  function page(id, build, opts = {}) { pages.set(id, { build, opts }); }

  function toast(text) {
    const el = $("toast");
    el.textContent = text;
    el.hidden = !text;
    clearTimeout(toast.timer);
    if (text) toast.timer = setTimeout(() => (el.hidden = true), 5000);
  }

  // ---- request / reply for actions the settings window answers itself -------------------------------
  let nextId = 1;
  const waiting = new Map();
  /** Sends an action and resolves with Rust's `{op:"reply"}` value (only for `settings_ui.*` / `about.*`). */
  function call(name, arg) {
    const id = nextId++;
    send({ op: "action", name, arg: arg === undefined ? null : arg, id });
    return new Promise((ok) => waiting.set(id, ok));
  }

  // ---- action status (features answer with {op:"status", key, text, tone}) ---------------------------
  const statuses = new Map(); // key -> {text, tone}
  const pending = new Map(); // key -> timer
  function showStatus(key) {
    const s = statuses.get(key) || { text: "", tone: "" };
    for (const el of document.querySelectorAll(".status")) {
      if (el.dataset.key !== key) continue;
      el.textContent = s.text;
      el.className = "status " + (s.tone || "");
    }
  }
  function setStatus(key, text, tone = "") {
    clearTimeout(pending.get(key));
    pending.delete(key);
    statuses.set(key, { text, tone });
    showStatus(key);
  }
  /** Sends a feature action; the row whose status key is `key` shows "Working..." until it answers. */
  function action(name, arg, key) {
    send({ op: "action", name, arg: arg === undefined ? null : arg });
    if (!key) return;
    setStatus(key, t("ui.working"), "");
    pending.set(key, setTimeout(() => { if (statuses.get(key).text === t("ui.working")) setStatus(key, ""); }, 15000));
  }

  // ---- rendering --------------------------------------------------------------------------------------
  function rowsOf(id) {
    const p = pages.get(id);
    let rows;
    try { rows = p ? p.build(UI).flat().filter(Boolean) : []; } catch (e) { console.error(e); return []; }
    // Every card shows an icon on its left: its own (controls.js picks one from the path) or the page's.
    for (const r of rows) if (r.classList && r.classList.contains("row") && !r.querySelector(":scope > .ricon")) r.prepend(UI.icon(ICONS[id] || "", "icon ricon"));
    return rows;
  }

  function go(id) {
    cur = id; query = ""; $("search").value = "";
    try { localStorage.setItem("islet.page", id); } catch (e) { /* storage may be unavailable */ }
    render();
    $("scroll").scrollTop = 0;
  }

  function nav() {
    const box = $("pages");
    box.replaceChildren(...order.map((id) => {
      const b = document.createElement("button");
      b.setAttribute("role", "tab");
      const sel = id === cur && !query;
      b.setAttribute("aria-selected", String(sel));
      b.tabIndex = sel || (query && id === order[0]) ? 0 : -1;
      b.dataset.id = id;
      const i = document.createElement("span");
      i.className = "icon";
      i.setAttribute("aria-hidden", "true");
      i.textContent = ICONS[id] || "";
      const l = document.createElement("span");
      l.textContent = t("section." + id);
      b.append(i, l);
      b.onclick = () => go(id);
      return b;
    }));
  }

  function render() {
    nav();
    const rows = $("rows");
    const p = pages.get(cur);
    const pv = $("preview");
    pv.hidden = !!query || !(p && p.opts.preview);
    if (!pv.hidden) Preview.mount(pv);
    if (!query) {
      $("title").textContent = t("section." + cur);
      rows.replaceChildren(...rowsOf(cur));
      refresh();
      return;
    }
    $("title").textContent = t("ui.search_results");
    const words = query.toLowerCase().split(/\s+/).filter(Boolean);
    const out = [];
    for (const id of order) {
      const title = t("section." + id).toLowerCase();
      const hits = rowsOf(id).filter((r) => {
        const s = (r.dataset.search || "") + " " + title;
        return r.dataset.search && words.every((w) => s.includes(w));
      });
      if (!hits.length) continue;
      const h = document.createElement("h2");
      h.className = "page";
      h.tabIndex = 0;
      const i = document.createElement("span");
      i.className = "icon";
      i.textContent = ICONS[id] || "";
      h.append(i, t("section." + id));
      h.onclick = h.onkeydown = (e) => { if (!e.key || e.key === "Enter") go(id); };
      out.push(h, ...hits);
    }
    if (!out.length) {
      const e = document.createElement("div");
      e.className = "empty";
      e.textContent = t("ui.no_results");
      out.push(e);
    }
    rows.replaceChildren(...out);
    refresh();
  }

  /** Re-reads every control's value in place (no re-render: keeps focus and scroll), re-checks which
   *  rows apply, and updates the preview. */
  function refresh() {
    for (const el of document.querySelectorAll("[data-path]")) if (el._sync) el._sync();
    for (const r of document.querySelectorAll(".row, .head, .note")) if (r._when) {
      const on = !!r._when();
      r.classList.toggle("off", !on);
      r.setAttribute("aria-disabled", String(!on));
      for (const f of r.querySelectorAll("input,select,button,textarea,[tabindex]")) f.toggleAttribute("inert", !on);
    }
    for (const key of statuses.keys()) showStatus(key);
    if (!$("preview").hidden) Preview.update();
    applyAccessibility();
  }

  /** The Accessibility page also applies to this window: text size, contrast, motion. */
  function applyAccessibility() {
    const a = S.accessibility || {};
    const steps = { default: 1, large: 1.1, larger: 1.2, largest: 1.3, extra_large: 1.45 };
    const z = a.text_size === "system" || !a.text_size ? (M.text_scale || 100) / 100 : steps[a.text_size] || 1;
    document.body.style.zoom = String(z);
    const html = document.documentElement.classList;
    html.toggle("hc", a.higher_contrast === "on");
    html.toggle("hc-system", a.higher_contrast === "system");
    html.toggle("rm", a.reduce_motion === "on");
    html.toggle("rm-system", a.reduce_motion !== "off" && a.reduce_motion !== "on");
    applyGlass();
  }

  /** Glass look (Rust decides from the surface, the option, the OS, transparency effects and higher
   *  contrast); higher contrast keeps the solid page here too, so a change shows before Rust restyles. */
  function applyGlass() {
    const hc = (S.accessibility || {}).higher_contrast;
    const high = hc === "on" || (hc !== "off" && matchMedia("(prefers-contrast: more)").matches);
    document.documentElement.classList.toggle("glass", !!(M.theme || {}).glass && !high);
  }

  /** Windows light/dark, glass and accent (`meta.theme`, refreshed by `{op:"theme"}`). Windows Settings
   *  fills accent controls with AccentDark1 on light and AccentLight2 on dark; links use Dark2 / Light3. */
  function applyTheme(th = {}) {
    const html = document.documentElement;
    html.classList.toggle("dark", !!th.dark);
    applyGlass();
    const a = th.accent || {};
    const set = (k, c) => (c ? html.style.setProperty(k, c) : html.style.removeProperty(k));
    set("--acc-l", a.dark1); set("--acc-d", a.light2); set("--link-l", a.dark2); set("--link-d", a.light3);
  }

  function banner() {
    const b = $("banner");
    b.hidden = !M.safe_mode;
    if (b.hidden) return;
    const i = document.createElement("span");
    i.className = "icon";
    i.textContent = "";
    const txt = document.createElement("span");
    txt.textContent = t("ui.safe_banner");
    const btn = document.createElement("button");
    btn.className = "btn";
    btn.textContent = t("ui.restart_normally");
    btn.onclick = () => send({ op: "action", name: "restart", arg: "" });
    b.replaceChildren(i, txt, btn);
  }

  function loadPages(ids) {
    order = ids;
    let chain = Promise.resolve();
    for (const id of ids) {
      chain = chain.then(() => new Promise((ok) => {
        const s = document.createElement("script");
        s.src = "pages/" + id + ".js";
        s.onload = s.onerror = ok;
        document.body.appendChild(s);
      }));
    }
    return chain;
  }

  function onMessage(m) {
    if (m.op === "settings") {
      S = m.settings; T = m.strings || {}; M = m.meta || {};
      document.documentElement.lang = M.language || "en";
      document.documentElement.dir = ["ar"].includes(M.language) ? "rtl" : "ltr";
      document.title = t("settings.title", "Islet Desktop");
      applyTheme(M.theme);
      $("brand").textContent = t("app.name", "Islet Desktop");
      $("ver").textContent = M.version || "";
      $("search").placeholder = t("ui.search");
      $("search").setAttribute("aria-label", t("ui.search"));
      $("pages").setAttribute("aria-label", t("settings.title", "Islet Desktop"));
      banner();
      render();
    } else if (m.op === "changed") {
      S = m.settings;
      // A language change re-translates the whole page.
      if ((m.paths || []).some((p) => p === "" || p === "general" || p.startsWith("general.language"))) send({ op: "get" });
      else refresh();
    } else if (m.op === "error") {
      S = m.settings;
      refresh();
      toast(m.error);
    } else if (m.op === "reply") {
      const ok = waiting.get(m.id);
      waiting.delete(m.id);
      if (ok) ok(m.value);
    } else if (m.op === "theme") {
      M.theme = m.theme;
      applyTheme(M.theme);
      if (!$("preview").hidden) Preview.update();
    } else if (m.op === "status") {
      setStatus(m.key, m.text || "", m.tone || "");
    }
  }

  document.addEventListener("DOMContentLoaded", () => {
    // Until meta.theme arrives: WebView2 reports the Windows theme too, so the first frame is not inverted.
    document.documentElement.classList.toggle("dark", matchMedia("(prefers-color-scheme: dark)").matches);
    try { cur = localStorage.getItem("islet.page") || cur; } catch (e) { /* storage may be unavailable */ }
    const search = $("search");
    search.addEventListener("input", () => { query = search.value.trim(); render(); });
    search.addEventListener("keydown", (e) => { if (e.key === "Escape" && search.value) { search.value = ""; query = ""; render(); } });
    document.addEventListener("keydown", (e) => {
      if ((e.ctrlKey && e.key.toLowerCase() === "f") || (e.key === "/" && !/INPUT|TEXTAREA|SELECT/.test(document.activeElement.tagName))) {
        e.preventDefault();
        search.focus();
        search.select();
      }
    });
    // Arrow keys move through the sidebar like a Windows navigation view.
    $("pages").addEventListener("keydown", (e) => {
      const i = order.indexOf(document.activeElement.dataset.id);
      const n = { ArrowDown: 1, ArrowUp: -1 }[e.key];
      if (i < 0 || (!n && e.key !== "Home" && e.key !== "End")) return;
      e.preventDefault();
      const next = e.key === "Home" ? 0 : e.key === "End" ? order.length - 1 : (i + n + order.length) % order.length;
      go(order[next]);
      $("pages").children[next].focus();
    });
    ipc && ipc.addEventListener("message", (e) => onMessage(e.data));
    fetch("pages.json").then((r) => r.json()).then(loadPages).then(() => {
      if (!order.includes(cur)) cur = order[0];
      send({ op: "get" });
    });
  });

  return {
    page, t, tf, get, toast, call, action, refresh,
    settings: () => S,
    meta: () => M,
    set: (path, value) => send({ op: "set", path, value }),
  };
})();
