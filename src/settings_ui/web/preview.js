// Live island preview for the Accessibility / Appearance / Island pages: a small desktop with the island
// on it, Resting or Open, drawn in CSS from the current settings (shape, size, open size, corners,
// surface, accent, font, progress style, visualizer, position, motion). Sliders feed it while dragging.
"use strict";

const Preview = (() => {
  const { el, icon } = UI;
  const t = (k, f) => Islet.t(k, f);
  let root = null, isl = null, mode = "rest", hoverTimer = 0, hoverOpen = false;
  const over = new Map(); // path -> value shown while a slider is being dragged

  /** Island surfaces: background, text, secondary text, hairlines, solid colour (notch corners), theme
   *  accent (used when the accent is left at white on a light surface), light/glass flags. */
  const SURFACES = {
    black: { bg: "#000", fg: "#fff", fg2: "rgba(255,255,255,.62)", line: "rgba(255,255,255,.2)", solid: "#000" },
    pure_black: { bg: "#000", fg: "#d6d6d6", fg2: "rgba(255,255,255,.5)", line: "rgba(255,255,255,.22)", solid: "#000", oled: true },
    pure_white: { bg: "#fff", fg: "#111", fg2: "#5c5c5c", line: "rgba(0,0,0,.16)", solid: "#fff", light: true, acc: "#0a64d8" },
    graphite: { bg: "#2c2c2f", fg: "#f2f2f2", fg2: "rgba(255,255,255,.6)", line: "rgba(255,255,255,.18)", solid: "#2c2c2f" },
    liquid_glass: { bg: "rgba(255,255,255,{tint})", fg: "#fff", fg2: "rgba(255,255,255,.75)", line: "rgba(255,255,255,.3)", solid: "#4a4f70", glass: true },
    acrylic: { bg: "rgba(36,36,40,.66)", fg: "#fff", fg2: "rgba(255,255,255,.66)", line: "rgba(255,255,255,.2)", solid: "#2a2a30", glass: true, blur: 30 },
    rose: { bg: "#f6d8de", fg: "#4c2430", fg2: "rgba(76,36,48,.7)", line: "rgba(76,36,48,.2)", solid: "#f6d8de", light: true, acc: "#c2456a" },
    lavender: { bg: "#e4dcf8", fg: "#33285a", fg2: "rgba(51,40,90,.7)", line: "rgba(51,40,90,.2)", solid: "#e4dcf8", light: true, acc: "#6b4fd8" },
    peach: { bg: "#fbe1cf", fg: "#5a3218", fg2: "rgba(90,50,24,.7)", line: "rgba(90,50,24,.2)", solid: "#fbe1cf", light: true, acc: "#e0703a" },
    sakura: { bg: "#fce4ee", fg: "#5a2440", fg2: "rgba(90,36,64,.7)", line: "rgba(90,36,64,.2)", solid: "#fce4ee", light: true, acc: "#e0558f" },
    candy_glass: { bg: "linear-gradient(120deg, rgba(255,150,200,{tint}), rgba(140,180,255,{tint}))", fg: "#fff", fg2: "rgba(255,255,255,.8)", line: "rgba(255,255,255,.35)", solid: "#8a6fb0", glass: true },
  };
  /** Swatch colour for each surface in the Appearance selector. */
  const DOTS = {
    black: "#000", pure_black: "#000", pure_white: "#fff", graphite: "#2c2c2f", liquid_glass: "linear-gradient(135deg,#cfe3ff,#7d8fb8)",
    acrylic: "linear-gradient(135deg,#55555c,#2a2a30)", rose: "#f6d8de", lavender: "#e4dcf8", peach: "#fbe1cf", sakura: "#fce4ee",
    candy_glass: "linear-gradient(135deg,#ff96c8,#8cb4ff)",
  };
  const FONTS = { system: "'Segoe UI Variable Text','Segoe UI'", geist: "Geist", inter: "Inter", roboto: "Roboto", noto_sans: "'Noto Sans'", manrope: "Manrope", nunito: "Nunito" };
  const SPEED = { normal: 0.45, relaxed: 0.65, quick: 0.3 };
  const ART = "linear-gradient(180deg, #ffb35c 0%, #ff6a5a 38%, #c2367a 62%, #3b1d5e 100%)";
  // Base sizes at 100 %: the resting pill and the open music card (DIP).
  const PILL = [212, 36], CARD = [420, 160];

  const get = (path) => (over.has(path) ? over.get(path) : Islet.get(path));

  function wavePath(w) {
    let d = "M0 7";
    for (let x = 2; x <= w; x += 2) d += " L" + x + " " + (7 + Math.sin((x / 24) * Math.PI * 2) * 3).toFixed(2);
    return d;
  }

  function build() {
    const ns = "http://www.w3.org/2000/svg";
    const svg = document.createElementNS(ns, "svg");
    const path = document.createElementNS(ns, "path");
    path.setAttribute("d", wavePath(CARD[0] + 48));
    path.setAttribute("fill", "none");
    path.setAttribute("stroke", "var(--acc2)");
    path.setAttribute("stroke-width", "2");
    path.setAttribute("stroke-linecap", "round");
    svg.append(path);
    const heights = [3, 6, 9, 5, 8, 4, 10, 7, 5, 9, 6, 3, 8, 11, 6, 4, 9, 7, 5, 10, 8, 4, 6, 9, 3, 7, 10, 5, 8, 6, 4, 9];
    const shape = el("div", { className: "shape" }, ...heights.map((h, i) => el("i", { className: i < 13 ? "p" : "", style: "height:" + h + "px" })));
    const tabs = ["", "", "", "", "", "", "", "", "", ""];
    const card = el("div", { className: "card" },
      el("div", { className: "tabs" }, ...tabs.map((c) => icon(c)), el("span", { className: "div" }), icon("")),
      el("div", { className: "body" },
        el("div", { className: "big", style: "background:" + ART }, el("span", { className: "badge icon", textContent: "" })),
        el("div", { className: "meta" }, el("b", { textContent: t("pv.title") }), el("span", { textContent: t("pv.artist") })),
        el("div", { className: "ctrls icon" }, el("span", { textContent: "" }), el("span", { textContent: "" }), el("span", { textContent: "" }))),
      el("div", { className: "bar" }, el("div", { className: "rest-line" }), el("div", { className: "played" }, svg), shape, el("div", { className: "thumb" })),
      el("div", { className: "times" }, el("span", { textContent: "1:42" }), el("span", { className: "vol" }, "", el("i")), el("span", { textContent: "-2:05" })));
    const rest = el("div", { className: "rest" },
      el("div", { className: "art", style: "background:" + ART }),
      el("div", { className: "title", textContent: t("pv.title") }),
      el("div", { className: "viz" }, el("i"), el("i"), el("i"), el("i"), el("i")));
    const bg = el("div", { className: "clip" });
    isl = el("div", { className: "isl" }, bg, rest, card);
    isl.setAttribute("role", "img");
    isl.onpointerenter = () => { if (mode === "rest") hoverTimer = setTimeout(() => { hoverOpen = true; update(); }, Number(get("island.open_delay_ms")) || 150); };
    isl.onpointerleave = () => { clearTimeout(hoverTimer); if (hoverOpen) { hoverOpen = false; update(); } };
    const toggle = el("div", { className: "seg" });
    toggle.setAttribute("role", "radiogroup");
    toggle.setAttribute("aria-label", t("pv.state"));
    for (const m of ["rest", "open"]) {
      const b = el("button", { type: "button", textContent: t("pv." + m) });
      b.setAttribute("role", "radio");
      b.dataset.m = m;
      b.onclick = () => { mode = m; hoverOpen = false; update(); };
      toggle.append(b);
    }
    root = el("div", { className: "pv" },
      el("div", { className: "desk", ariaHidden: "true" }, el("i"), el("i")),
      el("div", { className: "stage" }, isl),
      el("div", { className: "foot" }, el("span", { textContent: t("pv.hint") }), toggle));
    new ResizeObserver(() => update()).observe(root);
  }

  /** Puts the preview into `slot` (built once per language). */
  function mount(slot) {
    if (!root || root.dataset.lang !== Islet.meta().language) { build(); root.dataset.lang = Islet.meta().language; }
    if (root.parentNode !== slot) slot.replaceChildren(root);
    update();
  }

  /** Shows `value` for `path` right away (slider drags, colour wheel) until settings catch up. */
  function live(path, value) {
    over.set(path, value);
    if (root && root.isConnected) update();
  }

  /** Pure layout: where the island sits in a `fw` x `fh` frame. Exported for reasoning and tests. */
  function layout(s, open, fw, fh) {
    const side = s.position === "left_side" || s.position === "right_side";
    const notch = s.shape === "notch";
    let [w, h] = open ? CARD : PILL;
    if (!open && s.titleInPill) w += 70;
    if (!open && side) [w, h] = [h, Math.round(w * 0.6)];
    const room = [fw - 24, fh - 52];
    const k = Math.min(0.9 * (s.size / 100) * (open ? s.openSize / 100 : 1), room[0] / w, room[1] / h);
    const W = w * k, H = h * k, gap = notch ? 0 : s.gap;
    let x, y = gap;
    if (side) {
      x = s.position === "left_side" ? gap : fw - gap - W;
      y = Math.max(0, Math.min(fh - 44 - H, (s.sideHeight / 100) * (fh - 44) - H / 2));
    } else {
      const em = Math.min(s.edge * 0.5, (fw - W) / 2);
      x = s.position === "left" ? em : s.position === "right" ? fw - em - W : (fw - W) / 2;
    }
    const r = open ? 6 + (s.corners / 100) * 26 : Math.max(4, (s.corners / 100) * Math.min(w, h) / 2);
    return { w, h, k, x, y, r, side, notch: notch && !side };
  }

  function update() {
    if (!root || !root.isConnected) return;
    const S = Islet.settings();
    for (const [p, v] of over) if (Islet.get(p) === v) over.delete(p);
    const surface = SURFACES[get("appearance.surface")] || SURFACES.black;
    const open = mode === "open" || hoverOpen;
    const s = {
      shape: get("appearance.shape"), size: Number(get("appearance.size")) || 100, openSize: Number(get("appearance.open_size")) || 100,
      corners: Number(get("appearance.corners")), gap: Number(get("appearance.top_gap")) || 0, position: get("island.position") || "center",
      edge: Number(get("island.edge_margin")) || 0, sideHeight: Number(get("island.side_height")) || 50, titleInPill: !!get("island.title_in_pill"),
    };
    const L = layout(s, open, root.clientWidth, root.clientHeight);
    const tint = ((Number(get("appearance.glass_tint")) || 0) / 100) * 0.35 + 0.05;
    let acc = String(get("appearance.accent") || "#FFFFFF");
    // "system" = the Windows accent in the shade the island uses (Dark1 on light surfaces, Light2 on dark).
    if (acc === "system") acc = ((Islet.meta().theme || {}).accent || {})[surface.light ? "dark1" : "light2"] || "#FFFFFF";
    if (surface.light && /^#f{6}$/i.test(acc)) acc = surface.acc || surface.fg;
    const reduce = (S.accessibility || {}).reduce_motion === "on";
    const v = isl.style;
    v.setProperty("--w", L.w + "px");
    v.setProperty("--h", L.h + "px");
    v.setProperty("--r", L.r + "px");
    v.setProperty("--rk", String(s.corners / 100));
    v.setProperty("--cc", Math.round(L.r * 0.6 + 4) + "px");
    v.setProperty("--t", reduce ? "0s" : (SPEED[get("island.animation_speed")] || 0.45) + "s");
    v.setProperty("--sbg", surface.bg.replace(/\{tint\}/g, tint.toFixed(3)));
    v.setProperty("--sbg-solid", surface.solid);
    v.setProperty("--sfg", surface.fg);
    v.setProperty("--sfg2", surface.fg2);
    v.setProperty("--sline", surface.line);
    v.setProperty("--acc2", acc);
    v.setProperty("--font", FONTS[get("appearance.font")] || FONTS.system);
    v.setProperty("--blur", (surface.blur || Number(get("appearance.glass_blur")) || 0) * 0.6 + "px");
    v.setProperty("--hl", String((Number(get("appearance.glass_highlight")) || 0) / 100));
    v.setProperty("--sshadow", surface.oled || L.notch ? "none" : "0 6px 18px rgba(0,0,0,.35)");
    v.width = L.w + "px";
    v.height = L.h + "px";
    v.left = L.x + "px";
    v.top = L.y + "px";
    v.transform = "scale(" + L.k + ")";
    isl.classList.toggle("open", open);
    isl.classList.toggle("notch", L.notch);
    isl.classList.toggle("side", L.side);
    isl.classList.toggle("glass", !!surface.glass);
    isl.classList.toggle("oled", !!surface.oled);
    isl.classList.toggle("fringe", !!surface.glass && get("appearance.glass_fringe") !== false && get("appearance.surface") !== "acrylic");
    isl.setAttribute("aria-label", t(open ? "pv.open" : "pv.rest") + " · " + t("c." + get("appearance.surface"), ""));
    // Album colours: soft streaks of the cover's palette behind the open card.
    isl.firstChild.style.background = open && get("appearance.music_background") === "album_colours"
      ? "radial-gradient(80% 120% at 20% 50%, rgba(255,106,90,.55), transparent 60%), radial-gradient(70% 120% at 85% 30%, rgba(194,54,122,.5), transparent 65%)" : "";
    const bar = isl.querySelector(".bar");
    const style = get("appearance.progress_style") || "wave";
    bar.className = "bar " + style;
    const played = bar.querySelector(".played");
    played.firstChild.style.display = style === "wave" ? "" : "none";
    played.style.display = style === "song_shape" ? "none" : "";
    bar.querySelector(".shape").style.display = style === "song_shape" ? "" : "none";
    bar.querySelector(".rest-line").style.display = style === "song_shape" ? "none" : "";
    const hearts = style === "hearts";
    if (hearts !== (played.dataset.h === "1")) {
      if (hearts) played.append("♥".repeat(30));
      else played.lastChild.remove();
      played.dataset.h = hearts ? "1" : "";
    }
    isl.querySelector(".viz").className = "viz " + (get("appearance.visualizer") || "pixels");
    for (const b of root.querySelectorAll(".foot button")) b.setAttribute("aria-checked", String(b.dataset.m === (open ? "open" : "rest")));
  }

  return { mount, update, live, layout, DOTS, SURFACES };
})();
