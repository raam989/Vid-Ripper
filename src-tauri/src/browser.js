// Loaded into every page (and embedded frame) of the "Search in a browser window" window, before
// the page's own code. Watches which video starts, and shows a bar at the bottom. The page gets no
// access to the app: the Rust side asks for the results (__vr.poll).
(() => {
  const TEXTS = __TEXTS__;
  const MEDIA = /\.(m3u8|mpd|mp4|webm|m4v)(\/|$)/i;
  const top = window === window.top;
  const items = [];
  const push = (m) => { if (items.length < 500) items.push(m); };
  // which element of the main page holds the video (the <video> itself or its frame): for selecting
  const page = Math.random().toString(36).slice(2);
  const hosts = [];
  const hostId = (el) => {
    if (!el) return "";
    let i = hosts.indexOf(el);
    if (i < 0) i = hosts.push(el) - 1;
    return `${page}-${i}`;
  };
  const send = (m, el) => {
    if (m.url.length > 8000) return; // a data: link, this will not be downloadable
    m.frame = location.href;
    if (top) { m.host = hostId(el); push(m); }
    else try { window.top.postMessage({ __vr: m }, "*"); } catch {}
  };

  // downloaded files: for a video served in pieces (blob:) these reveal the link of its playlist
  const seen = new Set();
  const asked = (u) => {
    try { u = new URL(u, location.href); } catch { return; }
    if (!/^https?:$/.test(u.protocol) || seen.has(u.href) || !MEDIA.test(u.pathname)) return;
    seen.add(u.href);
    send({ kind: "file", url: u.href });
  };
  try { new PerformanceObserver((l) => l.getEntries().forEach((e) => asked(e.name))).observe({ type: "resource", buffered: true }); } catch {}
  const realFetch = window.fetch;
  if (realFetch) window.fetch = function (r) { try { asked(r && r.url ? r.url : String(r)); } catch {} return realFetch.apply(this, arguments); };
  const realOpen = XMLHttpRequest.prototype.open;
  XMLHttpRequest.prototype.open = function (_method, u) { try { asked(String(u)); } catch {} return realOpen.apply(this, arguments); };

  // the player itself: link, length and picture height
  const video = (e) => {
    const v = e.target;
    if (!(v instanceof HTMLVideoElement)) return;
    send({ kind: "video", url: v.currentSrc || "", duration: Number.isFinite(v.duration) ? v.duration : null, height: v.videoHeight || null }, v);
  };
  for (const type of ["loadedmetadata", "playing", "resize"]) document.addEventListener(type, video, true);

  if (!top) return;
  window.addEventListener("message", (e) => {
    const d = e.data && e.data.__vr;
    if (!d) return;
    e.stopImmediatePropagation();
    // anyone can send this: only data of the expected shape goes on, else the whole answer would be
    // unreadable
    const text = (v) => (typeof v === "string" && v.length <= 8000 ? v : "");
    const m = { kind: text(d.kind), url: text(d.url), frame: text(d.frame), duration: Number.isFinite(d.duration) ? d.duration : null, height: Number.isSafeInteger(d.height) ? d.height : null };
    // the outermost iframe of the sending frame (which may be nested several levels deep)
    let w = e.source;
    try { while (w && w.parent !== window && w.parent !== w) w = w.parent; } catch {}
    m.host = hostId([...document.querySelectorAll("iframe")].find((f) => f.contentWindow === w));
    push(m);
  }, true);

  // ---------- selecting the video ----------
  // the selected element (video, frame, or whatever is in its place now) and its last position on
  // the page: if the page replaces the picture with a player, the position identifies it
  let chosen = null, chosenBox = null, around = [], picking = null, frame = null;
  const own = (el) => el === bar || el === picking || el === frame;
  const boxOf = (el) => { const r = el.getBoundingClientRect(); return { x: r.left + scrollX, y: r.top + scrollY, w: r.width, h: r.height }; };
  const hit = (b, x, y) => x >= b.x && x <= b.x + b.w && y >= b.y && y <= b.y + b.h;
  /** The element under the cursor: the video, else the smallest frame, else the larger element there. */
  const under = (x, y) => {
    const at = (sel) => [...document.querySelectorAll(sel)].map((el) => [el, boxOf(el)])
      .filter(([, b]) => b.w >= 120 && b.h >= 70 && hit(b, x + scrollX, y + scrollY)).sort((a, b) => a[1].w * a[1].h - b[1].w * b[1].h).map(([el]) => el);
    const known = at("video")[0] || at("iframe")[0];
    if (known) return known;
    let el = document.elementsFromPoint(x, y).find((e) => !own(e));
    while (el && el.parentElement && (el.offsetWidth || 0) < 240) el = el.parentElement;
    return el && el !== document.documentElement && el !== document.body ? el : null;
  };
  const outline = (el, fixedBox) => {
    if (!el && !fixedBox) { if (frame) frame.remove(); return; }
    if (!frame) frame = document.createElement("div");
    const b = el && el.isConnected ? boxOf(el) : fixedBox;
    frame.style.cssText = `all:initial;position:absolute;box-sizing:border-box;pointer-events:none;z-index:2147483645;border:3px solid #0a84ff;border-radius:4px;left:${b.x}px;top:${b.y}px;width:${b.w}px;height:${b.h}px;`;
    if (frame.parentNode !== document.documentElement) document.documentElement.append(frame);
  };
  const choose = (el) => {
    chosen = el;
    chosenBox = el ? boxOf(el) : null;
    around = [];
    for (let p = el && el.parentElement; p && p !== document.body; p = p.parentElement) around.push(p);
    outline(chosen, chosenBox);
  };
  /** The selected place now (the element's position while it exists). */
  const chosenNow = () => {
    if (chosen && !chosen.isConnected) {
      // the page replaced it: the nearest surviving container of a similar size takes its place
      const next = around.find((p) => p.isConnected);
      const b = next && boxOf(next);
      if (b && b.w && b.h && b.w * b.h <= 2.5 * chosenBox.w * chosenBox.h) chosen = next;
    }
    if (chosen && chosen.isConnected) { const b = boxOf(chosen); if (b.w && b.h) chosenBox = b; }
    return chosenBox;
  };
  /** The videos in the selected place, or null if nothing is selected. */
  const chosenHosts = () => {
    const c = chosenNow();
    if (!c) return null;
    outline(chosen, c);
    return hosts.flatMap((el, i) => {
      if (el === chosen) return [`${page}-${i}`];
      if (!el.isConnected) return [];
      const b = boxOf(el);
      const inside = b.w > 0 && (hit(c, b.x + b.w / 2, b.y + b.h / 2) || hit(b, c.x + c.w / 2, c.y + c.h / 2));
      return inside && b.w * b.h <= 4 * c.w * c.h ? [`${page}-${i}`] : [];
    });
  };
  const stopPicking = () => { if (picking) picking.remove(); picking = null; refresh(); };
  const startPicking = () => {
    choose(null);
    picking = document.createElement("div");
    // a transparent layer over the page: the click does not reach the page (or its ads)
    picking.style.cssText = "all:initial;position:fixed;inset:0;z-index:2147483646;cursor:crosshair;background:rgba(10,132,255,.08);";
    picking.addEventListener("mousemove", (e) => { const el = under(e.clientX, e.clientY); outline(el, null); });
    picking.addEventListener("click", (e) => {
      e.preventDefault(); e.stopPropagation();
      const el = under(e.clientX, e.clientY);
      if (el) { choose(el); stopPicking(); }
    });
    document.documentElement.append(picking);
    refresh();
  };
  window.addEventListener("keydown", (e) => { if (e.key === "Escape" && picking) { e.stopImmediatePropagation(); outline(null, null); stopPicking(); } }, true);

  // ---------- the bottom bar ----------
  let action = null, label = null, ok = null, pick = null, back = null, open = null;
  var bar = null;
  let text = TEXTS.hint, ready = false, canBack = false, blocked = false;
  const button = (caption, main, name) => {
    const b = document.createElement("button");
    b.textContent = caption;
    b.style.cssText = `all:initial;flex:none;box-sizing:border-box;height:34px;padding:0 16px;border-radius:9px;cursor:pointer;font:600 13px -apple-system,"Segoe UI",sans-serif;`
      + (main ? "background:#0a84ff;color:#fff;" : "background:#38383c;color:#f2f2f4;border:1px solid #55555a;");
    b.addEventListener("click", (e) => { if (!e.isTrusted) return; if (typeof name === "function") name(); else action = name; });
    return b;
  };
  const refresh = () => {
    if (!bar) return;
    label.textContent = picking ? TEXTS.picking : text;
    label.style.fontWeight = ready && !picking ? "700" : "400";
    ok.style.display = ready && !picking ? "block" : "none";
    pick.textContent = picking || chosenBox ? TEXTS.unpick : TEXTS.pick;
    open.style.display = blocked && !picking ? "block" : "none";
    back.style.opacity = canBack ? "1" : "0.4";
    back.style.pointerEvents = canBack ? "auto" : "none";
  };
  const mount = () => {
    if (!document.documentElement) return;
    if (!bar) {
      bar = document.createElement("div");
      bar.style.cssText = "all:initial;position:fixed;left:0;right:0;bottom:0;z-index:2147483647;";
      const row = document.createElement("div");
      row.style.cssText = "display:flex;align-items:center;gap:12px;padding:11px 16px;background:#2a2a2d;border-top:1px solid #3d3d41;";
      label = document.createElement("span");
      label.style.cssText = `flex:1;min-width:0;color:#f2f2f4;font:13px/1.4 -apple-system,"Segoe UI",sans-serif;`;
      ok = button(TEXTS.accept, true, "ok");
      back = button("←  " + TEXTS.back, false, "back");
      pick = button(TEXTS.pick, false, () => {
        if (picking || chosenBox) { choose(null); stopPicking(); } else startPicking();
      });
      open = button(TEXTS.open, false, "open");
      row.append(back, label, open, pick, button(TEXTS.cancel, false, "cancel"), ok);
      bar.attachShadow({ mode: "closed" }).append(row);
      refresh();
    }
    if (bar.parentNode !== document.documentElement) document.documentElement.append(bar);
  };
  mount();
  document.addEventListener("DOMContentLoaded", mount);
  setInterval(mount, 1000);

  let sentHead = null;
  Object.defineProperty(window, "__vr", { value: Object.freeze({
    /** What happened since the last call. The head data (length, picture) is sent only when it changes. */
    poll: () => {
      const tags = [...document.querySelectorAll('meta[property],meta[itemprop],script[type="application/ld+json"]')].map((e) => e.outerHTML).join("\n").slice(0, 300000);
      const head = tags === sentHead ? null : tags;
      sentHead = tags;
      const did = action;
      action = null;
      return JSON.stringify({ items: items.splice(0), action: did, picked: chosenHosts(), head, title: document.title, page: location.href, doc: page, ua: navigator.userAgent });
    },
    show: (t, r, b, o) => { text = t; ready = r; canBack = b; blocked = o; refresh(); },
  }) });
})();
