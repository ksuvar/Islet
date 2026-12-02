// Islet settings app: IPC with Rust, the page registry, the sidebar (order comes from pages.json, which
// the Rust asset table fixes), cross-page search, and in-place refresh when settings change anywhere.
"use strict";

const Islet = (() => {
  const ipc = window.chrome && window.chrome.webview;
  const send = (m) => ipc && ipc.postMessage(JSON.stringify(m));
  const builders = new Map(); // page id -> (ui) => [rows]
  let S = {}, T = {}, M = {}, order = [], cur = "general", query = "";
  const $ = (id) => document.getElementById(id);

  const t = (key, fallback) => (key in T ? T[key] : fallback !== undefined ? fallback : key);
  const get = (path) => path.split(".").reduce((o, k) => (o == null ? undefined : o[k]), S);

  /** Registers a page: `build(ui)` returns an array of rows (see controls.js). */
  function page(id, build) { builders.set(id, build); }

  function toast(text) {
    const el = $("toast");
    el.textContent = text;
    el.hidden = !text;
    clearTimeout(toast.timer);
    if (text) toast.timer = setTimeout(() => (el.hidden = true), 5000);
  }

  function rowsOf(id) {
    const b = builders.get(id);
    try { return b ? b(UI).filter(Boolean) : []; } catch (e) { console.error(e); return []; }
  }

  function nav() {
    const box = $("pages");
    box.replaceChildren(...order.map((id) => {
      const b = document.createElement("button");
      b.role = "tab";
      b.textContent = t("section." + id);
      b.setAttribute("aria-selected", String(id === cur && !query));
      b.onclick = () => { cur = id; query = ""; $("search").value = ""; render(); $("main").scrollTop = 0; };
      return b;
    }));
  }

  function render() {
    nav();
    const rows = $("rows");
    if (!query) {
      $("title").textContent = t("section." + cur);
      rows.replaceChildren(...rowsOf(cur));
      return;
    }
    $("title").textContent = t("ui.search_results");
    const q = query.toLowerCase();
    const out = [];
    for (const id of order) {
      const hits = rowsOf(id).filter((r) => (r.dataset.search || "").includes(q));
      if (!hits.length) continue;
      const h = document.createElement("h2");
      h.className = "page";
      h.textContent = t("section." + id);
      h.onclick = () => { cur = id; query = ""; $("search").value = ""; render(); };
      out.push(h, ...hits);
    }
    if (!out.length) {
      const e = document.createElement("div");
      e.className = "empty";
      e.textContent = t("ui.no_results");
      out.push(e);
    }
    rows.replaceChildren(...out);
  }

  /** Re-reads every control's value in place (no re-render: keeps focus and scroll). */
  function refresh() {
    for (const el of document.querySelectorAll("[data-path]")) if (el._sync) el._sync();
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
      if (["ar"].includes(M.language)) document.documentElement.dir = "rtl";
      $("search").placeholder = t("ui.search");
      $("search").setAttribute("aria-label", t("ui.search"));
      const banner = $("banner");
      banner.hidden = !M.safe_mode;
      banner.textContent = t("ui.safe_banner");
      render();
    } else if (m.op === "changed") {
      S = m.settings;
      // A language change re-translates the whole page.
      if ((m.paths || []).some((p) => p === "general" || p.startsWith("general.language"))) send({ op: "get" });
      else refresh();
    } else if (m.op === "error") {
      S = m.settings;
      refresh();
      toast(m.error);
    }
  }

  document.addEventListener("DOMContentLoaded", () => {
    $("search").addEventListener("input", (e) => { query = e.target.value.trim(); render(); });
    ipc && ipc.addEventListener("message", (e) => onMessage(e.data));
    fetch("pages.json").then((r) => r.json()).then(loadPages).then(() => send({ op: "get" }));
  });

  return {
    page, t, get, toast,
    meta: () => M,
    set: (path, value) => send({ op: "set", path, value }),
    action: (name, arg) => send({ op: "action", name, arg: arg === undefined ? null : arg }),
  };
})();
