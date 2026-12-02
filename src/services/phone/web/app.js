// Islet phone app: pairing, Files (send to / receive from the PC), and the PC Deck tabs (Now, Pad, Apps,
// Modes, PC). Talks only to the PC that served it; the token lives in this origin's localStorage.
"use strict";
const $ = (s) => document.querySelector(s);
const main = $("#main");
let S = {};
const t = (k) => S["pw." + k] || k;
const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let token = localStorage.getItem("islet.token") || "";
let info = null;
let timer = 0;
let tick = null;

// Own simple line icons (24x24).
const svg = (d, extra = "") => `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" ${extra}>${d}</svg>`;
const IC = {
  files: svg('<path d="M4 7h6l2 2h8v9a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2z"/>'),
  now: svg('<path d="M9 18V6l10-2v12"/><circle cx="6.5" cy="18" r="2.5"/><circle cx="16.5" cy="16" r="2.5"/>'),
  pad: svg('<rect x="3" y="5" width="18" height="14" rx="3"/><path d="M3 14h18M12 14v5"/>'),
  apps: svg('<rect x="4" y="4" width="6.5" height="6.5" rx="1.5"/><rect x="13.5" y="4" width="6.5" height="6.5" rx="1.5"/><rect x="4" y="13.5" width="6.5" height="6.5" rx="1.5"/><rect x="13.5" y="13.5" width="6.5" height="6.5" rx="1.5"/>'),
  modes: svg('<path d="M4 7h9M18 7h2M4 17h3M12 17h8"/><circle cx="15.5" cy="7" r="2.2"/><circle cx="9.5" cy="17" r="2.2"/>'),
  pc: svg('<rect x="3" y="4" width="18" height="12" rx="2"/><path d="M9 20h6M12 16v4"/>'),
  prev: svg('<path d="M6 5v14M19 5l-10 7 10 7z"/>'),
  next: svg('<path d="M18 5v14M5 5l10 7-10 7z"/>'),
  play: svg('<path d="M7 4.5l12.5 7.5L7 19.5z" fill="currentColor"/>'),
  pause: svg('<path d="M8 5v14M16 5v14" stroke-width="3"/>'),
  vol: svg('<path d="M4 9.5h3.5L12 6v12l-4.5-3.5H4z"/><path d="M15.5 9a4 4 0 0 1 0 6"/>'),
};

async function call(method, path, body, raw) {
  const headers = { "x-islet-token": token };
  if (body !== undefined && !raw) {
    headers["content-type"] = "application/json";
    body = JSON.stringify(body);
  }
  const r = await fetch(path, { method, headers, body, cache: "no-store" });
  if (r.status === 401) {
    token = "";
    localStorage.removeItem("islet.token");
    pairScreen();
    throw new Error("not paired");
  }
  if (!r.ok) throw new Error(await r.text());
  return r;
}
const json = async (m, p, b) => (await call(m, p, b)).json();

function every(ms, fn) {
  stop();
  tick = () => fn().catch(() => {});
  tick();
  timer = setInterval(() => document.hidden || tick(), ms);
}
function stop() {
  clearInterval(timer);
  timer = 0;
  tick = null;
}
document.addEventListener("visibilitychange", () => !document.hidden && tick && tick());

// ---- pairing ------------------------------------------------------------------------------------------
function guessName() {
  const ua = navigator.userAgent;
  if (/iPad/.test(ua)) return "iPad";
  if (/iPhone/.test(ua)) return "iPhone";
  if (/Android/.test(ua)) return /Mobile/.test(ua) ? "Android phone" : "Android tablet";
  return "Phone";
}

function pairScreen() {
  stop();
  $("#tabs").innerHTML = "";
  const code = (location.hash.match(/pair=(\d{6})/) || [])[1] || "";
  main.innerHTML = `<h1>${t("pair_title")}</h1><p class="sub">${t("pair_sub")}</p>
    <div class="card"><div class="muted">${t("code")}</div><input type="text" id="code" inputmode="numeric" maxlength="7" value="${esc(code)}">
    <div class="muted" style="margin-top:10px">${t("name")}</div><input type="text" id="name" maxlength="40" value="${esc(guessName())}"></div>
    <button class="btn accent" id="go" style="width:100%">${t("connect")}</button><p class="muted center" id="msg"></p>`;
  $("#go").onclick = pair;
  if (code) pair();
}

async function pair() {
  const msg = (s) => ($("#msg").textContent = s);
  $("#go").disabled = true;
  try {
    const r = await fetch("/api/pair", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ code: $("#code").value, name: $("#name").value }) });
    if (!r.ok) return msg(r.status === 429 ? t("too_many") : t("wrong_code"));
    const { id, poll } = await r.json();
    history.replaceState(null, "", location.pathname); // the code is used up
    msg(t("approve_on_pc"));
    for (let i = 0; i < 150; i++) {
      await sleep(1500);
      const s = await fetch(`/api/pair?id=${encodeURIComponent(id)}&poll=${encodeURIComponent(poll)}`, { cache: "no-store" }).then((x) => x.json()).catch(() => ({ state: "denied" }));
      if (s.state === "approved") {
        token = s.token;
        localStorage.setItem("islet.token", token);
        return start();
      }
      if (s.state !== "waiting") return msg(t("denied"));
    }
    msg(t("denied"));
  } finally {
    const go = $("#go");
    if (go) go.disabled = false;
  }
}

// ---- shell --------------------------------------------------------------------------------------------
const TABS = { files: Files, now: Now, pad: Pad, apps: Apps, modes: Modes, pc: Pc };

async function start() {
  try {
    info = await json("GET", "/api/hello");
  } catch (e) {
    if (token) main.innerHTML = `<p class="sub center">${esc(t("offline"))}</p>`;
    return;
  }
  $("#pc").textContent = info.pc;
  const ids = [...(info.files ? ["files"] : []), ...(info.deck ? ["now", "pad", "apps", "modes", "pc"] : [])];
  if (!ids.length) {
    main.innerHTML = `<h1>${t("all_off")}</h1>`;
    return;
  }
  $("#tabs").innerHTML = ids.map((id) => `<button data-id="${id}">${IC[id]}<span>${t("tab_" + id)}</span></button>`).join("");
  for (const b of document.querySelectorAll("#tabs button")) b.onclick = () => show(b.dataset.id);
  const last = localStorage.getItem("islet.tab");
  show(ids.includes(last) ? last : ids[0]);
}

function show(id) {
  stop();
  for (const b of document.querySelectorAll("#tabs button")) b.classList.toggle("on", b.dataset.id === id);
  localStorage.setItem("islet.tab", id);
  main.innerHTML = "";
  main.scrollTop = 0;
  TABS[id]();
}

const fmtSize = (n) => (n < 1024 ? `${n} B` : n < 1 << 20 ? `${(n / 1024).toFixed(0)} KB` : n < 1 << 30 ? `${(n / (1 << 20)).toFixed(1)} MB` : `${(n / (1 << 30)).toFixed(2)} GB`);
const fmtTime = (s) => {
  s = Math.max(0, Math.floor(s));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
};

// ---- Files --------------------------------------------------------------------------------------------
function Files() {
  main.innerHTML = `
    <div class="card"><div class="row"><div class="grow"><b>${t("send_to_pc")}</b><div class="muted">${t("send_to_pc_sub")}</div></div>
      <label class="btn accent">${t("choose")}<input type="file" multiple hidden id="pick"></label></div><div id="up"></div></div>
    <div class="card"><textarea id="txt" placeholder="${esc(t("text_ph"))}"></textarea>
      <div class="row" style="margin-top:8px"><span class="grow muted" id="txtmsg"></span><button class="btn" id="sendtxt">${t("send_text")}</button></div></div>
    <div class="card ${info.clip ? "" : "hidden"}"><b>${t("copied_on_pc")}</b>
      <div id="clip" class="muted" style="white-space:pre-wrap;word-break:break-word;margin:8px 0;max-height:30vh;overflow:auto"></div>
      <button class="btn" id="copy">${t("copy")}</button></div>
    <div class="card"><b>${t("from_pc")}</b><div class="list" id="files"></div></div>`;
  $("#pick").onchange = (e) => uploadAll([...e.target.files]);
  $("#sendtxt").onclick = async () => {
    const v = $("#txt").value;
    if (!v.trim()) return;
    try {
      await call("POST", "/api/text", v, true);
      $("#txt").value = "";
      $("#txtmsg").textContent = t("sent");
    } catch (e) {
      $("#txtmsg").textContent = t("failed");
    }
  };
  $("#copy").onclick = async () => {
    const text = $("#clip").textContent;
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      getSelection().selectAllChildren($("#clip"));
    }
  };
  every(3000, async () => {
    const [f, c] = await Promise.all([json("GET", "/api/files"), info.clip ? json("GET", "/api/clip") : null]);
    if (c) $("#clip").textContent = c.text ?? t("nothing_copied");
    const box = $("#files");
    if (!box) return;
    box.innerHTML = f.files.length ? "" : `<div class="muted">${t("no_files")}</div>`;
    for (const x of f.files) {
      const row = document.createElement("div");
      row.className = "item";
      row.innerHTML = `<div class="grow"><div class="name"></div><div class="muted">${fmtSize(x.size)}</div></div><button class="btn">${t("download")}</button>`;
      row.querySelector(".name").textContent = x.name;
      row.querySelector("button").onclick = async () => {
        const { url } = await json("POST", `/api/ticket?i=${x.i}`);
        const a = document.createElement("a");
        a.href = url;
        a.download = x.name;
        document.body.appendChild(a);
        a.click();
        a.remove();
      };
      box.appendChild(row);
    }
  });
}

const CHUNK = 8 << 20;
async function uploadAll(list) {
  const box = $("#up");
  for (const f of list) {
    const row = document.createElement("div");
    row.innerHTML = `<div class="row" style="margin-top:10px"><span class="grow name"></span><span class="muted"></span></div><div class="bar"><i></i></div>`;
    row.querySelector(".name").textContent = f.name;
    box.appendChild(row);
    const bar = row.querySelector("i");
    const note = row.querySelector(".muted");
    const id = [...crypto.getRandomValues(new Uint8Array(12))].map((b) => b.toString(16).padStart(2, "0")).join("");
    try {
      let off = 0;
      do {
        const part = f.slice(off, off + CHUNK);
        await call("POST", `/api/upload?up=${id}&name=${encodeURIComponent(f.name)}&off=${off}&total=${f.size}`, part, true);
        off += part.size;
        bar.style.width = `${f.size ? (off / f.size) * 100 : 100}%`;
      } while (off < f.size);
      note.textContent = t("sent");
    } catch (e) {
      note.textContent = t("failed");
    }
  }
}

// ---- Now ----------------------------------------------------------------------------------------------
function Now() {
  main.innerHTML = `<div class="art" id="art"></div><div class="title" id="ttl"></div><div class="artist" id="who"></div>
    <input type="range" id="pos" min="0" max="1000" value="0"><div class="times"><span id="t0">0:00</span><span id="t1">0:00</span></div>
    <div class="transport"><button class="round" id="prev">${IC.prev}</button><button class="round big" id="play">${IC.play}</button><button class="round" id="next">${IC.next}</button></div>
    <div class="row"><span class="muted">${IC.vol.replace("<svg", '<svg width="22" height="22"')}</span><input type="range" id="vol" min="0" max="100" class="grow"></div>`;
  let dur = 0;
  let artKey = null;
  let seeking = false;
  let volBusy = 0;
  const media = (cmd, to) => call("POST", "/api/media", { cmd, to }).then(() => setTimeout(() => tick && tick(), 300)).catch(() => {});
  $("#prev").onclick = () => media("prev");
  $("#next").onclick = () => media("next");
  $("#play").onclick = () => media("play");
  $("#pos").oninput = () => (seeking = true);
  $("#pos").onchange = () => {
    seeking = false;
    media("seek", ($("#pos").value / 1000) * dur);
  };
  $("#vol").oninput = () => {
    volBusy = Date.now();
    call("POST", "/api/volume", { v: $("#vol").value / 100 }).catch(() => {});
  };
  every(1000, async () => {
    const s = await json("GET", "/api/now");
    if (!$("#ttl")) return;
    const n = s.now;
    $("#ttl").textContent = n ? n.title || t("unknown") : t("nothing_playing");
    $("#who").textContent = n ? n.artist : "";
    $("#play").innerHTML = n && n.playing ? IC.pause : IC.play;
    dur = n ? n.dur : 0;
    if (!seeking) $("#pos").value = dur > 0 ? (n.pos / dur) * 1000 : 0;
    $("#t0").textContent = fmtTime(n ? n.pos : 0);
    $("#t1").textContent = "-" + fmtTime(n ? dur - n.pos : 0);
    if (Date.now() - volBusy > 1500) $("#vol").value = s.muted ? 0 : Math.round(s.vol * 100);
    const key = n && n.art;
    if (key !== artKey) {
      artKey = key;
      const el = $("#art");
      if (!key) el.style.backgroundImage = "";
      else {
        const blob = await (await call("GET", "/api/art")).blob();
        el.style.backgroundImage = `url(${URL.createObjectURL(blob)})`;
      }
    }
  });
}

// ---- Pad ----------------------------------------------------------------------------------------------
const VK = { back: 8, tab: 9, enter: 13, shift: 16, ctrl: 17, alt: 18, esc: 27, space: 32, left: 37, up: 38, right: 39, down: 40, del: 46, win: 91 };
let inflight = false;
const acc = { mx: 0, my: 0, sx: 0, sy: 0 };
const send = (body) => call("POST", "/api/input", body).catch(() => {});

function flush() {
  if (inflight) return;
  const m = [Math.trunc(acc.mx), Math.trunc(acc.my)];
  const s = [Math.trunc(acc.sx), Math.trunc(acc.sy)];
  if (!m[0] && !m[1] && !s[0] && !s[1]) return;
  acc.mx -= m[0];
  acc.my -= m[1];
  acc.sx -= s[0];
  acc.sy -= s[1];
  inflight = true;
  send({ m, s }).finally(() => {
    inflight = false;
    flush();
  });
}

function Pad() {
  main.innerHTML = `<div class="pad" id="pad">${t("pad_hint")}</div>
    <div class="row" style="margin-top:8px"><button class="btn grow" id="lb">${t("left")}</button><button class="btn grow" id="rb">${t("right")}</button></div>
    <div class="row" style="margin-top:8px"><input type="text" id="kb" class="grow" placeholder="${esc(t("type_here"))}" autocomplete="off" autocapitalize="off" spellcheck="false"><button class="btn" id="kbsend">${t("send")}</button></div>
    <div class="keys" id="keys"></div>`;
  const keys = [["Esc", [VK.esc]], ["Tab", [VK.tab]], ["Enter", [VK.enter]], ["⌫", [VK.back]], ["Del", [VK.del]], ["←", [VK.left]], ["↑", [VK.up]], ["↓", [VK.down]], ["→", [VK.right]], ["Win", [VK.win]],
    ["Alt+Tab", [VK.alt, VK.tab]], ["Ctrl+C", [VK.ctrl, 67]], ["Ctrl+V", [VK.ctrl, 86]], ["Ctrl+Z", [VK.ctrl, 90]], ["Space", [VK.space]]];
  for (const [label, k] of keys) {
    const b = document.createElement("button");
    b.className = "btn";
    b.textContent = label;
    b.onclick = () => send({ k });
    $("#keys").appendChild(b);
  }
  $("#lb").onclick = () => send({ b: "l" });
  $("#rb").onclick = () => send({ b: "r" });
  const typeIt = () => {
    const v = $("#kb").value;
    if (v) send({ t: v });
    $("#kb").value = "";
  };
  $("#kbsend").onclick = typeIt;
  $("#kb").onkeydown = (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      $("#kb").value ? typeIt() : send({ k: [VK.enter] });
    }
  };
  trackpad($("#pad"));
}

/// One finger moves, two fingers scroll, tap = click, two-finger tap = right click, hold then move = drag.
function trackpad(el) {
  const SPEED = 1.6;
  const pts = new Map();
  let maxPts = 0;
  let moved = 0;
  let downAt = 0;
  let holdTimer = 0;
  let dragging = false;
  el.onpointerdown = (e) => {
    el.setPointerCapture(e.pointerId);
    if (!pts.size) {
      maxPts = 0;
      moved = 0;
      downAt = performance.now();
      holdTimer = setTimeout(() => {
        if (moved < 8 && pts.size === 1) {
          dragging = true;
          send({ b: "l", h: "down" });
          navigator.vibrate && navigator.vibrate(15);
        }
      }, 450);
    }
    pts.set(e.pointerId, { x: e.clientX, y: e.clientY });
    maxPts = Math.max(maxPts, pts.size);
  };
  el.onpointermove = (e) => {
    const p = pts.get(e.pointerId);
    if (!p) return;
    const dx = e.clientX - p.x;
    const dy = e.clientY - p.y;
    p.x = e.clientX;
    p.y = e.clientY;
    moved += Math.abs(dx) + Math.abs(dy);
    if (pts.size === 1) {
      acc.mx += dx * SPEED;
      acc.my += dy * SPEED;
    } else {
      // Two fingers: average them by halving each finger's share; content follows the fingers.
      acc.sy += (dy * 4) / pts.size;
      acc.sx -= (dx * 4) / pts.size;
    }
    flush();
  };
  const up = (e) => {
    if (!pts.delete(e.pointerId) || pts.size) return;
    clearTimeout(holdTimer);
    if (dragging) {
      dragging = false;
      send({ b: "l", h: "up" });
    } else if (moved < 10 && performance.now() - downAt < 300) {
      send({ b: maxPts > 1 ? "r" : "l" });
    }
  };
  el.onpointerup = up;
  el.onpointercancel = up;
}

// ---- Apps ---------------------------------------------------------------------------------------------
function Apps() {
  main.innerHTML = `<input type="text" id="q" placeholder="${esc(t("search"))}"><div class="card list" id="apps" style="margin-top:12px"></div>`;
  json("GET", "/api/apps").then(({ apps }) => {
    const draw = () => {
      const q = $("#q").value.toLowerCase();
      const box = $("#apps");
      box.innerHTML = "";
      for (const a of apps.filter((a) => a.name.toLowerCase().includes(q)).slice(0, 200)) {
        const row = document.createElement("div");
        row.className = "item";
        row.innerHTML = `<div class="grow name"></div><button class="btn">${t("open")}</button>`;
        row.querySelector(".name").textContent = a.name;
        row.querySelector("button").onclick = () => call("POST", "/api/launch", { i: a.i }).catch(() => {});
        box.appendChild(row);
      }
    };
    $("#q").oninput = draw;
    draw();
  }).catch(() => {});
}

// ---- Modes --------------------------------------------------------------------------------------------
const MODES = {
  slides: [["prev_slide", [VK.left]], ["next_slide", [VK.right]], ["start_show", [116]], ["from_here", [VK.shift, 116]], ["black", [66]], ["end_show", [VK.esc]]],
  movies: [["play_pause", [VK.space]], ["back", [VK.left]], ["forward", [VK.right]], ["vol_down", [0xae]], ["vol_up", [0xaf]], ["mute", [0xad]], ["fullscreen", [70]], ["prev_track", [0xb1]], ["next_track", [0xb0]]],
  games: [["jump", [VK.space]], ["use", [69]], ["reload", [82]], ["menu", [VK.esc]], ["enter", [VK.enter]], ["map", [VK.tab]]],
};

function Modes() {
  const mode = localStorage.getItem("islet.mode") || "slides";
  main.innerHTML = `<div class="seg">${Object.keys(MODES).map((m) => `<button data-m="${m}" class="${m === mode ? "on" : ""}">${t("mode_" + m)}</button>`).join("")}</div><div id="mode"></div>`;
  for (const b of document.querySelectorAll(".seg button")) {
    b.onclick = () => {
      localStorage.setItem("islet.mode", b.dataset.m);
      Modes();
    };
  }
  const box = $("#mode");
  if (mode === "games") {
    // Held keys: pressed while the finger is down.
    box.innerHTML = `<div class="dpad">${["", "W", "", "A", "S", "D"].map((k) => (k ? `<button class="btn" data-vk="${k.charCodeAt(0)}">${k}</button>` : "<span></span>")).join("")}</div>`;
    for (const b of box.querySelectorAll("[data-vk]")) {
      const vk = +b.dataset.vk;
      b.onpointerdown = (e) => {
        b.setPointerCapture(e.pointerId);
        send({ kd: vk });
      };
      b.onpointerup = b.onpointercancel = () => send({ ku: vk });
    }
  }
  const grid = document.createElement("div");
  grid.className = "grid";
  for (const [label, k] of MODES[mode]) {
    const b = document.createElement("button");
    b.className = "btn";
    b.textContent = t(label);
    b.onclick = () => send({ k });
    grid.appendChild(b);
  }
  box.appendChild(grid);
}

// ---- PC -----------------------------------------------------------------------------------------------
function Pc() {
  main.innerHTML = `<div class="grid" style="grid-template-columns:1fr 1fr">
      <button class="btn" data-do="lock">${t("lock")}</button><button class="btn" data-do="sleep">${t("sleep")}</button>
      <button class="btn" data-do="restart">${t("restart")}</button><button class="btn danger" data-do="shutdown">${t("shutdown")}</button></div>
    <p class="muted center" id="pcmsg"></p>
    <div class="card" style="margin-top:24px"><div class="row"><div class="grow"><b>${t("this_phone")}</b><div class="muted">${t("forget_sub")}</div></div>
      <button class="btn danger" id="forget">${t("forget")}</button></div></div>`;
  for (const b of document.querySelectorAll("[data-do]")) {
    b.onclick = async () => {
      const what = b.dataset.do;
      if (what !== "lock" && !confirm(t("confirm_" + what))) return;
      try {
        await call("POST", "/api/power", { do: what, confirm: true });
        $("#pcmsg").textContent = t("done");
      } catch {
        $("#pcmsg").textContent = t("failed");
      }
    };
  }
  $("#forget").onclick = async () => {
    if (!confirm(t("forget_confirm"))) return;
    await call("POST", "/api/forget").catch(() => {});
    token = "";
    localStorage.removeItem("islet.token");
    pairScreen();
  };
}

// ---- boot ---------------------------------------------------------------------------------------------
fetch("strings.json", { cache: "no-store" })
  .then((r) => r.json())
  .catch(() => ({}))
  .then((s) => {
    S = s;
    document.documentElement.lang = S["pw.lang"] || "en";
    token ? start() : pairScreen();
  });
