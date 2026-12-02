// Setting rows for the pages. Every builder takes a dotted settings path; its label is the i18n key
// "s.<path>" (optional hint "s.<path>.hint"), choice labels are "c.<value>" (or "<prefix><value>").
// Each control keeps an `_sync` that re-reads its value when settings change anywhere.
"use strict";

const UI = (() => {
  const t = (k, f) => Islet.t(k, f);
  const pretty = (path) => {
    const s = path.split(".").pop().replace(/_/g, " ");
    return s.charAt(0).toUpperCase() + s.slice(1);
  };
  const el = (tag, props = {}, ...kids) => {
    const e = Object.assign(document.createElement(tag), props);
    for (const k of kids) if (k != null) e.append(k);
    return e;
  };

  /** A labelled row; `ctl` is the control (or a box of controls). */
  function row(path, ctl, opts = {}) {
    const label = opts.label || t("s." + path, pretty(path));
    const hint = opts.hint !== undefined ? opts.hint : t("s." + path + ".hint", "");
    const r = el("div", { className: "row" + (opts.tall ? " tall" : "") },
      el("div", { className: "label" }, el("span", { textContent: label }), hint ? el("span", { className: "hint", textContent: hint }) : null),
      el("div", { className: "ctl" }, ctl));
    r.dataset.search = (label + " " + hint + " " + path).toLowerCase();
    const field = ctl.matches("input,select,textarea") ? ctl : ctl.querySelector("input,select,textarea");
    if (field) field.setAttribute("aria-label", label);
    return r;
  }

  function bind(ctl, path, read) {
    ctl.dataset.path = path;
    ctl._sync = () => read(Islet.get(path));
    ctl._sync();
    return ctl;
  }

  function toggle(path) {
    const box = el("input", { type: "checkbox", className: "switch", role: "switch" });
    const state = el("span", { className: "state" });
    const show = (v) => { box.checked = !!v; state.textContent = t(v ? "ui.on" : "ui.off"); };
    bind(box, path, show);
    box.onchange = () => { show(box.checked); Islet.set(path, box.checked); };
    return row(path, el("span", { className: "ctl" }, state, box));
  }

  /** Choice from `values` (the JSON strings of a settings enum); labels "<prefix><value>". */
  function select(path, values, prefix = "c.") {
    const s = el("select");
    const fill = (v) => {
      const all = values.includes(v) || v == null ? values : [...values, v];
      s.replaceChildren(...all.map((x) => el("option", { value: x, textContent: t(prefix + x, pretty(String(x))) })));
      s.value = v;
    };
    bind(s, path, fill);
    s.onchange = () => Islet.set(path, s.value);
    return row(path, s);
  }

  /** The language picker: "auto" + native names from the app. */
  function language(path) {
    const s = el("select");
    bind(s, path, (v) => {
      s.replaceChildren(...(Islet.meta().languages || []).map(([code, name]) => el("option", { value: code, textContent: code === "auto" ? t("c.auto", name) : name })));
      s.value = v;
    });
    s.onchange = () => Islet.set(path, s.value);
    return row(path, s);
  }

  /** Number slider; `unit` is shown after the value (i18n "u.<unit>" when it exists). */
  function slider(path, min, max, step = 1, unit = "") {
    const r = el("input", { type: "range", min, max, step });
    const val = el("span", { className: "val" });
    const u = unit ? t("u." + unit, unit) : "";
    const show = (v) => {
      r.value = v;
      val.textContent = Math.round(v * 100) / 100 + (u === "%" ? "%" : u ? " " + u : "");
      r.style.setProperty("--p", ((v - min) / (max - min)) * 100 + "%");
      r.setAttribute("aria-valuetext", val.textContent);
    };
    bind(r, path, show);
    r.oninput = () => show(Number(r.value));
    r.onchange = () => Islet.set(path, Number(r.value));
    return row(path, el("span", { className: "ctl" }, val, r));
  }

  function number(path, min, max) {
    const n = el("input", { type: "number", min, max });
    bind(n, path, (v) => (n.value = v));
    n.onchange = () => Islet.set(path, Number(n.value));
    return row(path, n);
  }

  function text(path, placeholder = "", type = "text") {
    const i = el("input", { type, placeholder, spellcheck: false });
    bind(i, path, (v) => { if (document.activeElement !== i) i.value = v == null ? "" : v; });
    i.onchange = () => Islet.set(path, i.value);
    return row(path, i);
  }

  const password = (path) => text(path, "", "password");
  /** A global hotkey like "Ctrl+Alt+N" ("" = none). */
  const hotkey = (path) => text(path, t("ui.no_key"));

  function color(path) {
    const c = el("input", { type: "color" });
    bind(c, path, (v) => (c.value = /^#[0-9a-f]{6}$/i.test(v || "") ? v : "#ffffff"));
    c.onchange = () => Islet.set(path, c.value.toUpperCase());
    return row(path, c);
  }

  /** A list of strings, one per line. */
  function list(path) {
    const a = el("textarea", { spellcheck: false });
    bind(a, path, (v) => { if (document.activeElement !== a) a.value = (v || []).join("\n"); });
    a.onchange = () => Islet.set(path, a.value.split("\n").map((s) => s.trim()).filter(Boolean));
    return row(path, a, { tall: true, hint: t("s." + path + ".hint", t("ui.one_per_line")) });
  }

  /** Raw JSON for structured values (e.g. per-app rules). */
  function json(path) {
    const a = el("textarea", { spellcheck: false });
    bind(a, path, (v) => { if (document.activeElement !== a) a.value = JSON.stringify(v, null, 1); });
    a.onchange = () => {
      try { Islet.set(path, JSON.parse(a.value)); } catch (e) { Islet.toast(e.message); }
    };
    return row(path, a, { tall: true });
  }

  /** A group heading inside a page (i18n "h.<key>", optional note "h.<key>.hint"). */
  function head(key) {
    const hint = t("h." + key + ".hint", "");
    const h = el("div", { className: "head" }, el("h2", { textContent: t("h." + key, pretty(key)) }), hint ? el("div", { className: "hint", textContent: hint }) : null);
    h.dataset.search = "";
    return h;
  }

  /** A row of buttons that send `{op:"action"}`: `label` is an i18n key (or a proper name), `buttons` =
   *  [[labelKey, actionName, arg], ...]. */
  function actions(label, buttons, hint = "") {
    const box = el("span", { className: "ctl" }, ...buttons.map(([k, name, arg], i) =>
      el("button", { className: "btn" + (i === 0 ? " accent" : ""), textContent: t(k), onclick: () => Islet.action(name, arg) })));
    return row(label, box, { label: t(label), hint });
  }

  /** A read-only value (About). */
  function info(labelKey, value) {
    return row(labelKey, el("code", { textContent: value == null ? "" : String(value) }), { label: t(labelKey) });
  }

  return { row, toggle, select, language, slider, number, text, password, hotkey, color, list, json, head, actions, info };
})();
