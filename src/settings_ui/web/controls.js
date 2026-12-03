// Setting rows for the pages. Every builder takes a dotted settings path; its label is the i18n key
// "s.<path>" (hint "s.<path>.hint"), choice labels are "c.<value>" (or "<prefix><value>").
// Each control keeps an `_sync` that re-reads its value when settings change anywhere.
// The last argument of every builder is an optional options object:
//   when   row applies only if true: "path" (truthy), "path=a|b", "path!=a", or a function (get) => bool
//   label / hint   override the i18n label / hint;   tall   control goes under the label
//   icon   Segoe Fluent Icons code point for the card (default: guessed from the path, else the page's)
"use strict";

const UI = (() => {
  const t = (k, f) => Islet.t(k, f);
  const pretty = (path) => {
    const s = String(path).split(".").pop().replace(/_/g, " ");
    return s.charAt(0).toUpperCase() + s.slice(1);
  };
  const el = (tag, props = {}, ...kids) => {
    const e = Object.assign(document.createElement(tag), props);
    for (const k of kids) if (k != null && k !== false) e.append(k);
    return e;
  };
  const icon = (cp, cls = "icon") => el("span", { className: cls, textContent: cp, ariaHidden: "true" });
  const btn = (label, onclick, cls = "btn") => el("button", { className: cls, type: "button", textContent: label, onclick });
  const ibtn = (cp, label, onclick) => {
    const b = el("button", { className: "ib", type: "button", title: label, onclick }, icon(cp));
    b.setAttribute("aria-label", label);
    return b;
  };

  /** Condition for `when`: see the file comment. */
  function cond(w) {
    if (typeof w === "function") return () => w(Islet.get);
    const m = /^([\w.]+)(!?=)?(.*)$/.exec(w);
    const [, path, op, list] = m;
    if (!op) return () => !!Islet.get(path);
    const vals = list.split("|");
    return () => vals.includes(String(Islet.get(path))) === (op === "=");
  }

  /** Card icons by topic, first match on the setting path wins (Segoe Fluent Icons). */
  const ICONS = [
    [/volume|sound|audio/, ""], [/brightness|night/, ""], [/battery/, ""], [/bluetooth/, ""],
    [/[._]mic/, ""], [/camera|mirror/, ""], [/music|lyrics|song|visuali[sz]er|progress/, ""],
    [/notif|notice/, ""], [/clipboard/, ""], [/shelf|folder|download/, ""], [/language/, ""],
    [/calendar|ics|[._]date/, ""], [/weather/, ""], [/clock|time|delay|_ms$|hour/, ""],
    [/font|text_size/, ""], [/accent|colou?r|surface|tint/, ""], [/monitor|display/, ""],
    [/fps|game|fullscreen/, ""], [/obs|twitch|youtube|chat|stream/, ""], [/phone|deck|lan_|[._]port/, ""],
    [/hidden|hide|capture/, ""], [/rule|ignore|filter/, ""], [/startup|power/, ""],
  ];
  const guessIcon = (path) => (ICONS.find(([re]) => re.test(path)) || [])[1];

  /** A labelled row; `ctl` is the control (or a box of controls). */
  function row(path, ctl, opts = {}) {
    const label = opts.label || t("s." + path, pretty(path));
    const hint = opts.hint !== undefined ? opts.hint : t("s." + path + ".hint", "");
    const glyph = opts.icon || guessIcon(String(path));
    const r = el("div", { className: "row" + (opts.tall ? " tall" : "") }, glyph ? icon(glyph, "icon ricon") : null,
      el("div", { className: "label" }, el("span", { textContent: label }), hint ? el("span", { className: "hint", textContent: hint }) : null),
      el("div", { className: "ctl" }, ctl));
    r.dataset.search = [label, hint, path, opts.search || ""].join(" ").toLowerCase();
    if (opts.when) r._when = cond(opts.when);
    const field = ctl.matches && ctl.matches("input,select,textarea,.seg,.hotkey") ? ctl : ctl.querySelector && ctl.querySelector("input,select,textarea,.seg,.hotkey");
    if (field && !field.getAttribute("aria-label")) field.setAttribute("aria-label", label);
    return r;
  }

  function bind(ctl, path, read) {
    ctl.dataset.path = path;
    ctl._sync = () => read(Islet.get(path));
    ctl._sync();
    return ctl;
  }

  function toggle(path, o = {}) {
    const box = el("input", { type: "checkbox", className: "switch" });
    box.setAttribute("role", "switch");
    const state = el("span", { className: "state", ariaHidden: "true" });
    const show = (v) => { box.checked = !!v; state.textContent = t(v ? "ui.on" : "ui.off"); };
    bind(box, path, show);
    box.onchange = () => { show(box.checked); Islet.set(path, box.checked); if (o.onSet) o.onSet(box.checked); };
    return row(path, el("span", { className: "ctl" }, state, box), o);
  }

  const args = (prefix, o) => (typeof prefix === "object" ? ["c.", prefix] : [prefix || "c.", o || {}]);

  /** Dropdown choice from `values` (the JSON strings of a settings enum); labels "<prefix><value>". */
  function select(path, values, prefix, o) {
    [prefix, o] = args(prefix, o);
    const s = el("select");
    const fill = (v) => {
      const all = values.includes(v) || v == null ? values : [...values, v];
      s.replaceChildren(...all.map((x) => el("option", { value: x, textContent: t(prefix + x, pretty(String(x))) })));
      s.value = v;
    };
    bind(s, path, fill);
    s.onchange = () => Islet.set(path, s.value);
    return row(path, s, { search: values.map((v) => t(prefix + v, "")).join(" "), ...o });
  }

  /** Segmented choice (Fluent "selector bar" look); arrow keys move, like radio buttons.
   *  `o.dots` = {value: css colour} draws a colour dot before each label (surfaces); `o.labels` =
   *  {value: text} for values that are data, not words (display names). */
  function seg(path, values, prefix, o) {
    [prefix, o] = args(prefix, o);
    const box = el("div", { className: "seg" });
    box.setAttribute("role", "radiogroup");
    const items = values.map((v) => {
      const b = el("button", { type: "button" });
      b.setAttribute("role", "radio");
      if (o.dots && o.dots[v]) b.append(el("span", { className: "dot", style: "background:" + o.dots[v] }));
      b.append((o.labels && o.labels[v]) || t(prefix + v, pretty(String(v))));
      b.onclick = () => { show(v); Islet.set(path, o.number ? Number(v) : v); };
      b.onkeydown = (e) => {
        const d = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[e.key];
        if (!d) return;
        e.preventDefault();
        const i = (values.indexOf(v) + d + values.length) % values.length;
        items[i].focus();
        items[i].click();
      };
      return b;
    });
    const show = (cur) => items.forEach((b, i) => {
      const on = String(values[i]) === String(cur);
      b.setAttribute("aria-checked", String(on));
      b.tabIndex = on ? 0 : -1;
    });
    box.append(...items);
    bind(box, path, show);
    const wide = o.tall !== undefined ? o.tall : values.length > 4;
    return row(path, box, { search: values.map((v) => t(prefix + v, "")).join(" "), tall: wide, ...o });
  }

  /** The language picker: "auto" + native names from the app. */
  function language(path, o = {}) {
    const s = el("select");
    bind(s, path, (v) => {
      s.replaceChildren(...(Islet.meta().languages || []).map(([code, name]) => el("option", { value: code, textContent: code === "auto" ? t("c.auto", name) : name })));
      s.value = v;
    });
    s.onchange = () => Islet.set(path, s.value);
    return row(path, s, o);
  }

  /** Number slider; `unit` is shown after the value (i18n "u.<unit>" when it exists). */
  function slider(path, min, max, step = 1, unit = "", o = {}) {
    const r = el("input", { type: "range", min, max, step });
    const val = el("span", { className: "val" });
    const u = unit ? t("u." + unit, unit) : "";
    const show = (v) => {
      r.value = v;
      val.textContent = (o.zero && Number(v) === 0 ? o.zero : Math.round(v * 100) / 100 + (u === "%" || u === "°" ? u : u ? " " + u : ""));
      r.style.setProperty("--p", ((v - min) / (max - min)) * 100 + "%");
      r.setAttribute("aria-valuetext", val.textContent);
    };
    bind(r, path, show);
    r.oninput = () => {
      show(Number(r.value));
      if (o.live) Preview.live(path, Number(r.value));
    };
    r.onchange = () => Islet.set(path, Number(r.value));
    return row(path, el("span", { className: "ctl" }, val, r), o);
  }

  /** Field + Save button: Save lights up when the text differs, Enter saves, Esc reverts. */
  function saved(field, path, read, write, extra = []) {
    const save = btn(t("ui.save"), () => commit());
    save.disabled = true;
    const value = () => (field.type === "number" ? Number(field.value) : field.value);
    const dirty = () => (save.disabled = String(value()) === String(read(Islet.get(path)) ?? ""));
    const commit = () => { if (!save.disabled) { write(value()); save.disabled = true; } };
    bind(field, path, (v) => { if (document.activeElement !== field) { field.value = read(v) ?? ""; save.disabled = true; } });
    field.oninput = dirty;
    field.onkeydown = (e) => {
      if (e.key === "Enter") commit();
      if (e.key === "Escape") { field.value = read(Islet.get(path)) ?? ""; dirty(); }
    };
    field.onblur = dirty;
    return el("span", { className: "ctl" }, field, ...extra, save);
  }

  function number(path, min, max, o = {}) {
    const n = el("input", { type: "number", min, max });
    return row(path, saved(n, path, (v) => v, (v) => Islet.set(path, Math.min(max, Math.max(min, Math.round(v))))), o);
  }

  /** Text + Save. `o.pick` = "folder" | "video" | "ics" | "file" adds a Browse button;
   *  `o.input` = "date" | "password"; `o.wide` makes the field wider. */
  function text(path, placeholder = "", o = {}) {
    if (typeof placeholder === "object") [o, placeholder] = [placeholder, ""];
    const i = el("input", { type: o.input || "text", placeholder, spellcheck: false, className: o.wide ? "wide" : "" });
    const extra = [];
    if (o.pick) extra.push(btn(t("ui.browse"), async () => {
      const p = await Islet.call("settings_ui.pick", o.pick);
      if (p) Islet.set(path, p);
    }));
    return row(path, saved(i, path, (v) => v, (v) => Islet.set(path, o.input === "password" ? v : String(v).trim()), extra), { tall: !!o.wide, ...o });
  }

  const password = (path, o = {}) => text(path, "", { ...o, input: "password" });

  // ---- hotkeys --------------------------------------------------------------------------------------
  const KEYNAMES = {
    Space: "Space", Enter: "Enter", Tab: "Tab", Backquote: "`", Minus: "-", Equal: "=", BracketLeft: "[", BracketRight: "]",
    Backslash: "\\", Semicolon: ";", Quote: "'", Comma: ",", Period: ".", Slash: "/", Home: "Home", End: "End",
    PageUp: "PageUp", PageDown: "PageDown", Insert: "Insert", Delete: "Delete", Pause: "Pause", PrintScreen: "PrintScreen",
    ArrowUp: "Up", ArrowDown: "Down", ArrowLeft: "Left", ArrowRight: "Right", NumpadAdd: "NumAdd", NumpadSubtract: "NumSubtract",
    NumpadMultiply: "NumMultiply", NumpadDivide: "NumDivide", NumpadDecimal: "NumDecimal",
    MediaPlayPause: "MediaPlayPause", MediaTrackNext: "MediaNext", MediaTrackPrevious: "MediaPrev",
  };
  /** "Ctrl+Alt+Shift+Win+<key>" from a keydown, "" while only modifiers are down, null for keys we refuse. */
  function combo(e) {
    const c = e.code;
    const key = /^Key[A-Z]$/.test(c) ? c.slice(3) : /^Digit\d$/.test(c) ? c.slice(5) : /^F\d{1,2}$/.test(c) ? c
      : /^Numpad\d$/.test(c) ? "Num" + c.slice(6) : KEYNAMES[c];
    if (/^(Control|Alt|Shift|Meta|OS)/.test(c) || /^(Control|Alt|Shift|Meta)$/.test(e.key)) return "";
    if (!key) return null;
    const mods = [e.ctrlKey && "Ctrl", e.altKey && "Alt", e.shiftKey && "Shift", e.metaKey && "Win"].filter(Boolean);
    // A bare letter or digit would type nowhere else: require a modifier unless it is an F-key or media key.
    if (!mods.length && !/^(F\d+|Media|Pause|PrintScreen)/.test(key)) return null;
    return [...mods, key].join("+");
  }

  /** Every hotkey path + index in the keys section, for clash warnings. */
  function hotkeyOwners() {
    const k = Islet.settings().keys || {};
    const out = [];
    for (const [name, v] of Object.entries(k)) {
      if (Array.isArray(v)) v.forEach((x, i) => out.push([name + "." + i, x, Islet.tf("s.keys.launcher_slot", { n: i + 1 })]));
      else out.push([name, v, t("s.keys." + name, pretty(name))]);
    }
    return out;
  }

  /** Click the box, press the combination, then Save or Enter. Backspace / Delete clears. `o.index` picks
   *  one entry of a list (launcher slots). */
  function hotkey(path, o = {}) {
    const full = o.index === undefined ? path : path + "." + o.index;
    const read = () => { const v = Islet.get(path); return (o.index === undefined ? v : (v || [])[o.index]) || ""; };
    const box = el("div", { className: "hotkey", tabIndex: 0 });
    box.setAttribute("role", "textbox");
    const save = btn(t("ui.save"), () => commit());
    const clash = el("span", { className: "clash" });
    let draft = null;
    const show = (v) => {
      box.textContent = v || t("ui.no_key");
      box.classList.toggle("empty", !v);
      save.disabled = draft === null || draft === read();
      const other = v && hotkeyOwners().find(([p, x]) => p !== full && x && x.toLowerCase() === v.toLowerCase());
      clash.textContent = other ? Islet.tf("ui.key_clash", { name: other[2] }) : "";
    };
    const commit = () => { if (draft !== null) { Islet.set(full, draft); draft = null; box.classList.remove("listening"); show(read()); } };
    box.dataset.path = path;
    box._sync = () => { if (draft === null) show(read()); };
    box.onfocus = () => { box.classList.add("listening"); if (draft === null) box.textContent = read() || t("ui.press_keys"); };
    box.onblur = () => { box.classList.remove("listening"); show(draft === null ? read() : draft); };
    box.onkeydown = (e) => {
      if (e.key === "Tab" && !e.ctrlKey && !e.altKey) return;
      e.preventDefault();
      if (e.key === "Enter" && draft !== null) return commit();
      if (e.key === "Escape") { draft = null; show(read()); return box.blur(); }
      if ((e.key === "Backspace" || e.key === "Delete") && !e.ctrlKey && !e.altKey) { draft = ""; return show(""); }
      const c = combo(e);
      if (c === "") { box.textContent = [e.ctrlKey && "Ctrl", e.altKey && "Alt", e.shiftKey && "Shift", e.metaKey && "Win"].filter(Boolean).join("+") + "+"; return; }
      if (c === null) return;
      draft = c;
      show(c);
    };
    box.onkeyup = () => { if (draft === null && box.classList.contains("listening")) box.textContent = read() || t("ui.press_keys"); };
    box._sync();
    const opts = o.index === undefined ? o : { label: Islet.tf("s.keys.launcher_slot", { n: o.index + 1 }), hint: "", ...o };
    return row(path, el("span", { className: "ctl" }, clash, box, save), opts);
  }

  // ---- colours ---------------------------------------------------------------------------------------
  const HEX = /^#[0-9a-f]{6}$/i;
  function hsv2hex(h, s, v) {
    const f = (n) => { const k = (n + h / 60) % 6; return v - v * s * Math.max(0, Math.min(k, 4 - k, 1)); };
    return "#" + [f(5), f(3), f(1)].map((x) => Math.round(x * 255).toString(16).padStart(2, "0")).join("").toUpperCase();
  }
  function hex2hsv(hex) {
    const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255);
    const max = Math.max(r, g, b), d = max - Math.min(r, g, b);
    const h = d === 0 ? 0 : max === r ? 60 * (((g - b) / d) % 6) : max === g ? 60 * ((b - r) / d + 2) : 60 * ((r - g) / d + 4);
    return [(h + 360) % 360, max === 0 ? 0 : d / max, max];
  }

  /** A colour wheel (hue around, saturation outwards) + brightness slider + hex field. Calls `onpick(hex,
   *  final)` while dragging (final=false) and on release (final=true). Returns {el, set(hex)}. */
  function wheelPicker(onpick) {
    const shade = el("div", { className: "shade" });
    const knob = el("div", { className: "knob" });
    const w = el("div", { className: "wheel" }, shade, knob);
    w.setAttribute("role", "slider");
    w.setAttribute("aria-label", t("ui.colour_wheel"));
    w.tabIndex = 0;
    const bright = el("input", { type: "range", min: 0, max: 100, step: 1 });
    bright.setAttribute("aria-label", t("ui.brightness"));
    const chip = el("div", { className: "chip" });
    const hex = el("input", { type: "text", spellcheck: false, maxLength: 7 });
    hex.setAttribute("aria-label", t("ui.hex"));
    let hsv = [0, 0, 1];
    const draw = () => {
      const [h, s, v] = hsv;
      const a = (h * Math.PI) / 180;
      knob.style.left = 50 + Math.cos(a) * s * 50 + "%";
      knob.style.top = 50 - Math.sin(a) * s * 50 + "%";
      shade.style.opacity = String(1 - v);
      const c = hsv2hex(h, s, v);
      knob.style.background = c;
      chip.style.background = c;
      if (document.activeElement !== hex) hex.value = c;
      bright.value = Math.round(v * 100);
      bright.style.setProperty("--p", bright.value + "%");
      w.setAttribute("aria-valuetext", c);
      return c;
    };
    const at = (e) => {
      const r = w.getBoundingClientRect();
      const x = (e.clientX - r.left) / r.width - 0.5, y = 0.5 - (e.clientY - r.top) / r.height;
      hsv = [((Math.atan2(y, x) * 180) / Math.PI + 360) % 360, Math.min(1, Math.hypot(x, y) * 2), hsv[2] || 1];
      return draw();
    };
    w.onpointerdown = (e) => { w.setPointerCapture(e.pointerId); onpick(at(e), false); };
    w.onpointermove = (e) => { if (w.hasPointerCapture(e.pointerId)) onpick(at(e), false); };
    w.onpointerup = (e) => { if (w.hasPointerCapture(e.pointerId)) onpick(at(e), true); };
    w.onkeydown = (e) => {
      const d = { ArrowRight: [10, 0], ArrowLeft: [-10, 0], ArrowUp: [0, 0.1], ArrowDown: [0, -0.1] }[e.key];
      if (!d) return;
      e.preventDefault();
      hsv = [(hsv[0] + d[0] + 360) % 360, Math.max(0, Math.min(1, hsv[1] + d[1])), hsv[2]];
      onpick(draw(), true);
    };
    bright.oninput = () => { hsv[2] = bright.value / 100; onpick(draw(), false); };
    bright.onchange = () => onpick(draw(), true);
    hex.onchange = () => {
      const v = hex.value.trim().replace(/^([0-9a-f]{6})$/i, "#$1");
      if (HEX.test(v)) { hsv = hex2hsv(v); onpick(draw(), true); } else draw();
    };
    return {
      el: el("div", { className: "wheelbox" }, w, el("div", { className: "wheelside" }, chip, hex, bright)),
      set: (c) => { if (HEX.test(c || "")) { hsv = hex2hsv(c); draw(); } },
    };
  }

  /** Colour wheel row (day clock colour). */
  function wheel(path, o = {}) {
    const p = wheelPicker((c, final) => { if (final) Islet.set(path, c); });
    const box = p.el;
    bind(box, path, (v) => p.set(v));
    return row(path, box, { tall: true, ...o });
  }

  /** Accent swatches (a "system" entry follows Windows) + "Custom" that opens the wheel. */
  function swatches(path, colours, o = {}) {
    const box = el("div", { className: "swatches" });
    box.setAttribute("role", "radiogroup");
    const picker = wheelPicker((c, final) => {
      Preview.live(path, c);
      if (final) Islet.set(path, c);
    });
    picker.el.hidden = true;
    // "system" = follow the Windows accent colour.
    const items = colours.map((c) => {
      const name = c === "system" ? t("c.system") : c;
      const b = el("button", { type: "button", className: "swatch" + (c === "system" ? " system" : ""), style: c === "system" ? "" : "background:" + c, title: name });
      b.setAttribute("role", "radio");
      b.setAttribute("aria-label", name);
      b.onclick = () => { Islet.set(path, c); picker.el.hidden = true; };
      return b;
    });
    const custom = el("button", { type: "button", className: "swatch custom", title: t("ui.custom_colour") });
    custom.setAttribute("role", "radio");
    custom.setAttribute("aria-label", t("ui.custom_colour"));
    custom.onclick = () => { picker.el.hidden = !picker.el.hidden; picker.set(Islet.get(path)); };
    box.append(...items, custom);
    bind(box, path, (v) => {
      let hit = false;
      items.forEach((b, i) => { const on = colours[i].toLowerCase() === String(v).toLowerCase(); hit = hit || on; b.setAttribute("aria-checked", String(on)); });
      custom.setAttribute("aria-checked", String(!hit));
      if (!hit) custom.style.background = "conic-gradient(red, yellow, lime, cyan, blue, magenta, red)";
      picker.set(v);
    });
    return row(path, el("div", { className: "chips" }, box, picker.el), { tall: true, ...o });
  }

  /** Plain colour input (kept for features that want a tiny picker). */
  function color(path, o = {}) {
    const c = el("input", { type: "color" });
    bind(c, path, (v) => (c.value = HEX.test(v || "") ? v : "#ffffff"));
    c.onchange = () => Islet.set(path, c.value.toUpperCase());
    return row(path, c, o);
  }

  // ---- lists -------------------------------------------------------------------------------------------
  /** Popover menu anchored under `anchor`; items = [{label, sub, run}] or "-" (separator). */
  function menu(anchor, items) {
    document.querySelectorAll(".menu").forEach((m) => m.remove());
    const m = el("div", { className: "menu" });
    m.setAttribute("role", "menu");
    const fill = (list) => m.replaceChildren(...list.map((it) => it === "-" ? el("hr") : typeof it === "string" ? el("div", { className: "wait", textContent: it })
      : el("button", { type: "button", role: "menuitem", onclick: () => { close(); it.run(); } }, el("span", { textContent: it.label }), it.sub ? el("small", { textContent: it.sub }) : null)));
    fill(items);
    const r = anchor.getBoundingClientRect();
    document.body.append(m);
    const z = Number(document.body.style.zoom) || 1;
    m.style.left = Math.min(r.left, window.innerWidth / z - m.offsetWidth - 8) + "px";
    m.style.top = (r.bottom + 4 + m.offsetHeight > window.innerHeight / z ? Math.max(8, r.top - m.offsetHeight - 4) : r.bottom + 4) + "px";
    const close = () => { m.remove(); document.removeEventListener("pointerdown", out, true); document.removeEventListener("keydown", esc, true); };
    const out = (e) => { if (!m.contains(e.target)) close(); };
    const esc = (e) => {
      if (e.key === "Escape") { close(); anchor.focus(); }
      const b = [...m.querySelectorAll("button")];
      const d = { ArrowDown: 1, ArrowUp: -1 }[e.key];
      if (d && b.length) { e.preventDefault(); b[(b.indexOf(document.activeElement) + d + b.length) % b.length].focus(); }
    };
    setTimeout(() => { document.addEventListener("pointerdown", out, true); document.addEventListener("keydown", esc, true); });
    const first = m.querySelector("button");
    if (first) first.focus();
    return { fill: (list) => { fill(list); const f = m.querySelector("button"); if (f) f.focus(); }, close };
  }

  /** Running apps + "Browse..." in a popover; resolves `{exe, path}` through `done`. */
  function pickApp(anchor, done) {
    const browse = { label: t("ui.browse"), sub: t("ui.browse_apps"), run: async () => {
      const p = await Islet.call("settings_ui.pick", "exe");
      if (p) done({ exe: p.split("\\").pop(), path: p });
    } };
    const m = menu(anchor, [t("ui.loading"), "-", browse]);
    Islet.call("settings_ui.apps").then((apps) => {
      const list = (apps || []).map((a) => ({ label: a.exe, sub: a.title, run: () => done(a) }));
      m.fill([...(list.length ? list : [t("ui.no_apps")]), "-", browse]);
    });
  }

  /** Chip list editor over a string list (or a `o.sep`-separated string). `o.add`: "app" (exe names via
   *  the app picker; `o.full` keeps full paths), "text" (a field + Add), "folder" (Browse), or none.
   *  `o.label(value)` sets the text a chip shows (default: the value). */
  function chips(path, o = {}) {
    const box = el("div", { className: "chips" });
    const name = (v) => (o.label ? o.label(v) : v);
    const read = () => { const v = Islet.get(path); return o.sep ? String(v || "").split(o.sep).map((s) => s.trim()).filter(Boolean) : (v || []).slice(); };
    const write = (list) => Islet.set(path, o.sep ? list.join(o.sep + " ") : list);
    const add = (v) => { v = String(v).trim(); const l = read(); if (v && !l.some((x) => x.toLowerCase() === v.toLowerCase())) write([...l, v]); };
    const list = el("div", { className: "chips" });
    bind(list, path, () => {
      const l = read();
      list.replaceChildren(...(l.length ? l.map((v, i) => el("span", { className: "chip", title: name(v) },
        el("span", { textContent: o.full ? v.split("\\").pop() : name(v) }),
        ibtn("", t("ui.remove") + " " + name(v), () => { const n = read(); n.splice(i, 1); write(n); })))
        : [el("span", { className: "none", textContent: t(o.empty || "ui.none_yet") })]));
    });
    box.append(list);
    const adder = el("div", { className: "adder" });
    if (o.add === "app") {
      const b = btn(t("ui.add_app"), () => pickApp(b, (a) => add(o.full ? a.path : a.exe)));
      adder.append(b);
    } else if (o.add === "text") {
      const i = el("input", { type: "text", placeholder: o.placeholder || "", spellcheck: false });
      i.setAttribute("aria-label", t(o.addLabel || "ui.add"));
      const go = () => { add(i.value); i.value = ""; };
      i.onkeydown = (e) => { if (e.key === "Enter") go(); };
      adder.append(i, btn(t(o.addLabel || "ui.add"), go));
    } else if (o.add === "folder") {
      adder.append(btn(t("ui.add_folder"), async () => { const p = await Islet.call("settings_ui.pick", "folder"); if (p) add(p); }));
    }
    if (adder.childNodes.length) box.append(adder);
    return row(path, box, { tall: true, ...o });
  }
  /** Older pages: one string per line. */
  const list = (path, o = {}) => chips(path, { add: "text", ...o });

  /** One app slot inside a list (launcher slots, Win+number): name + Choose + Clear. */
  function appSlot(path, index, o = {}) {
    const name = el("code");
    const choose = btn(t("ui.choose"), () => pickApp(choose, (a) => Islet.set(path + "." + index, a.path)));
    const clear = ibtn("", t("ui.clear"), () => Islet.set(path + "." + index, ""));
    bind(name, path, (v) => {
      const p = (v || [])[index] || "";
      name.textContent = p ? p.split("\\").pop() : t("ui.empty_slot");
      name.title = p;
      clear.hidden = !p;
    });
    return row(path, el("span", { className: "ctl" }, name, choose, clear), { label: Islet.tf(o.labelKey || "ui.slot", { n: index + 1 }), hint: "", ...o });
  }

  /** Per-app rules for games: app (picker) + what the island does while it is in front. */
  function rules(path, actionsList, o = {}) {
    const box = el("div", { className: "rules" });
    const listBox = el("div", { className: "rules" });
    const read = () => (Islet.get(path) || []).map((r) => ({ exe: r.exe, action: r.action }));
    bind(listBox, path, () => {
      const l = read();
      listBox.replaceChildren(...(l.length ? l.map((r, i) => {
        const s = el("select");
        s.append(...actionsList.map((a) => el("option", { value: a, textContent: t("c.rule." + a, pretty(a)) })));
        s.value = r.action;
        s.setAttribute("aria-label", r.exe);
        s.onchange = () => { const n = read(); n[i].action = s.value; Islet.set(path, n); };
        return el("div", { className: "rule" }, el("span", { className: "exe", textContent: r.exe }), s,
          ibtn("", t("ui.remove") + " " + r.exe, () => { const n = read(); n.splice(i, 1); Islet.set(path, n); }));
      }) : [el("span", { className: "note", textContent: t("ui.no_rules") })]));
    });
    const add = btn(t("ui.add_rule"), () => pickApp(add, (a) => {
      const n = read();
      if (!n.some((r) => r.exe.toLowerCase() === a.exe.toLowerCase())) Islet.set(path, [...n, { exe: a.exe, action: actionsList[0] }]);
    }));
    box.append(listBox, el("div", { className: "adder" }, add));
    return row(path, box, { tall: true, ...o });
  }

  /** Widget gallery over an ordered id list: click a card's + to add (it goes last), − to remove,
   *  arrows to move. `catalogue` = [{id, icon, name, desc}] (names/descs are i18n keys). */
  function gallery(path, catalogue, o = {}) {
    const grid = el("div", { className: "gallery" });
    const count = el("div", { className: "note" });
    const known = new Map(catalogue.map((w) => [w.id, w]));
    // The build's own list (`[id, translated name]`) decides what can be added; the catalogue adds icons and
    // descriptions, and shows as is only while no widget is registered.
    const reg = Islet.meta().widgets || [];
    const all = reg.length ? reg.map(([id, label]) => ({ icon: "", desc: "", ...known.get(id), id, label })) : catalogue;
    bind(grid, path, (v) => {
      const on = v || [];
      count.textContent = Islet.tf("ui.widgets_count", { n: on.length, total: all.length });
      grid.replaceChildren(...all.map((w) => {
        const i = on.indexOf(w.id);
        const name = w.label || t(w.name, pretty(w.id));
        const set = (l) => Islet.set(path, l);
        const move = (d) => { const l = on.slice(); [l[i], l[i + d]] = [l[i + d], l[i]]; set(l); };
        const tools = el("span", { className: "top" }, el("b", { textContent: name }),
          i >= 0 && i > 0 ? ibtn("", t("ui.move_earlier"), () => move(-1)) : null,
          i >= 0 && i < on.length - 1 ? ibtn("", t("ui.move_later"), () => move(1)) : null,
          i >= 0 ? el("span", { className: "num", textContent: String(i + 1), title: t("ui.position") }) : null,
          i >= 0 ? ibtn("", t("ui.remove") + " " + name, () => set(on.filter((x) => x !== w.id)))
            : ibtn("", t("ui.add") + " " + name, () => set([...on, w.id])));
        const card = el("div", { className: "wcard" + (i >= 0 ? " on" : "") },
          el("div", { className: "art" }, icon(w.icon)), tools, el("span", { className: "desc", textContent: t(w.desc, "") }));
        card.dataset.search = (name + " " + t(w.desc, "")).toLowerCase();
        return card;
      }));
    });
    const r = row(path, el("div", { className: "chips" }, count, grid), { tall: true, ...o });
    r.dataset.search += " " + all.map((w) => (w.label || t(w.name, w.id)) + " " + t(w.desc, "")).join(" ").toLowerCase();
    return r;
  }

  /** Raw JSON for structured values nobody has a nicer editor for yet. */
  function json(path, o = {}) {
    const a = el("textarea", { spellcheck: false });
    bind(a, path, (v) => { if (document.activeElement !== a) a.value = JSON.stringify(v, null, 1); });
    a.onchange = () => {
      try { Islet.set(path, JSON.parse(a.value)); } catch (e) { Islet.toast(e.message); }
    };
    return row(path, a, { tall: true, ...o });
  }

  // ---- structure, actions, info --------------------------------------------------------------------
  /** A group heading inside a page (i18n "h.<key>", optional note "h.<key>.hint"). */
  function head(key, o = {}) {
    const hint = t("h." + key + ".hint", "");
    const h = el("div", { className: "head" }, el("h2", { textContent: t("h." + key, pretty(key)) }), hint ? el("div", { className: "hint", textContent: hint }) : null);
    h.dataset.search = "";
    if (o.when) h._when = cond(o.when);
    return h;
  }

  /** A short paragraph (i18n key) between rows; searchable. */
  function note(key, o = {}) {
    const text = o.text || t(key);
    const n = el("div", { className: "note", textContent: text });
    n.dataset.search = text.toLowerCase();
    if (o.when) n._when = cond(o.when);
    return n;
  }

  /** Monospace example block. */
  const code = (text) => el("pre", { className: "code", textContent: text });

  /** A row of buttons. `label` is an i18n key (or a proper name). `buttons` = [[labelKey, actionName, arg],
   *  ...] (sent as feature actions) or [labelKey, () => {...}] (run here). `o.status` = the key the
   *  owning feature answers on (shown right of the buttons). `o.danger` = red (critical) buttons. */
  function actions(label, buttons, o = {}) {
    if (typeof o === "string") o = { hint: o };
    const status = o.status ? el("span", { className: "status", ariaLive: "polite" }) : null;
    if (status) status.dataset.key = o.status;
    const box = el("span", { className: "ctl" }, status, ...buttons.map(([k, name, arg], i) =>
      btn(t(k), typeof name === "function" ? name : () => Islet.action(name, arg, o.status), "btn" + (o.danger ? " danger" : i === 0 && !o.plain ? " accent" : ""))));
    return row(label, box, { label: t(label), hint: o.hint !== undefined ? o.hint : t(label + ".hint", ""), ...o });
  }

  /** A read-only value. */
  function info(labelKey, value, o = {}) {
    return row(labelKey, el("code", { textContent: value == null ? "" : String(value) }), { label: t(labelKey), hint: "", ...o });
  }

  /** Live memory / CPU of Islet itself, sampled every 2 s while the row is on screen. */
  function footprint() {
    const mb = el("b"), cpu = el("b");
    const meter = el("div", { className: "meter" }, el("span", {}, mb, " ", el("small", { textContent: t("u.mb") })), el("span", {}, cpu, " ", el("small", { textContent: t("ui.cpu") })));
    mb.textContent = cpu.textContent = "…";
    const r = row("ui.footprint", meter, { label: t("ui.footprint"), hint: t("ui.footprint.hint") });
    const tick = () => {
      if (!r.isConnected) return;
      Islet.call("about.footprint").then((v) => {
        mb.textContent = v.mb.toFixed(1);
        cpu.textContent = v.cpu.toFixed(1) + " %";
      });
      setTimeout(tick, 2000);
    };
    setTimeout(tick, 0);
    return r;
  }

  return {
    row, toggle, select, seg, language, slider, number, text, password, hotkey, color, swatches, wheel, list, chips,
    appSlot, rules, gallery, json, head, note, code, actions, info, footprint, menu, pickApp, el, btn, icon,
  };
})();
