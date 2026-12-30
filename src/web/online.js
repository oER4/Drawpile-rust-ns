// SPDX-License-Identifier: GPL-3.0-or-later
// The engine supplies authenticated IDs and committed edits. No extra requests
// for pen movement, and no avatar fan-out until the participant list is opened.
export function installRoster(member, focus) {
  const account = document.querySelector("#account");
  const toggle = document.createElement("button");
  toggle.id = "people";
  toggle.title = "オンラインの参加者";
  toggle.setAttribute("aria-controls","roster");
  toggle.setAttribute("aria-expanded","false");
  account.prepend(toggle);
  const panel = document.createElement("aside");
  panel.id = "roster";
  panel.hidden = true;
  panel.innerHTML = `<header>参加者<button aria-label="閉じる">×</button></header>
    <input type="search" placeholder="ユーザー・レイヤーを検索" aria-label="参加者を検索">
    <div id="people-list"></div>`;
  document.body.append(panel);
  const search = panel.querySelector("input");
  const list = panel.querySelector("#people-list");
  const online = new Map();
  const names = new Map();
  const active = new Map();
  const rows = new Map();
  // Observe the visible placeholder, not a detached lazy image. A detached
  // image may never start loading until it is already in the browser cache.
  const avatars = new IntersectionObserver(entries => {
    for (const {target, isIntersecting} of entries) {
      if (!isIntersecting || !target.isConnected) continue;
      avatars.unobserve(target);
      const icon = new Image();
      icon.alt = "";
      icon.crossOrigin = "anonymous";
      icon.referrerPolicy = "no-referrer";
      icon.onload = () => target.replaceChildren(icon);
      icon.onerror = () => { target.dataset.retry = "true"; };
      icon.src = "https://q.trap.jp/api/v3/public/icon/" + encodeURIComponent(target.dataset.user);
    }
  }, {root:list, rootMargin:"96px 0px"});
  const selected = () => document.body.dataset.focusedLayer;
  function select(id) {
    if (id) document.body.dataset.focusedLayer = id;
    else delete document.body.dataset.focusedLayer;
    focus(id || "");
  }
  let timer;

  function paintStatus() {
    const now = performance.now();
    let drawing = false;
    for (const [id, row] of rows) {
      const live = active.get(id) > now;
      if (row.classList.contains("drawing") !== live) {
        row.classList.toggle("drawing",live);
        row.querySelector("em").textContent = live ? "描画中" : "待機中";
      }
      drawing ||= live;
    }
    if (drawing && !timer) timer = setInterval(paintStatus, 250);
    if (!drawing && timer) { clearInterval(timer); timer = null; }
  }

  function filter() {
    const text = search.value.trim().toLowerCase();
    for (const row of rows.values()) row.hidden = !row.textContent.toLowerCase().includes(text);
  }

  function render() {
    toggle.textContent = online.size + "人";
    toggle.setAttribute("aria-label","オンライン " + online.size + "人");
    if (panel.hidden) return;
    const sorted = [...online.values()].sort((a,b) => a.number - b.number);
    for (const [id,row] of rows) {
      if (!online.has(id)) {
        avatars.unobserve(row.querySelector("span"));
        row.remove();
        rows.delete(id);
      }
    }
    for (const entry of sorted) {
      let row = rows.get(entry.client);
      if (!row) {
        row = document.createElement("button");
        row.innerHTML = '<span></span><div><strong></strong><small></small></div><em>待機中</em>';
        const avatar = row.querySelector("span");
        avatar.textContent = entry.user[0].toUpperCase();
        avatar.dataset.user = entry.user;
        avatars.observe(avatar);
        row.querySelector("strong").textContent = "@" + entry.user + (member === entry.user ? "（自分）" : "");
        row.onclick = () => {
          select(selected() === entry.layer ? undefined : entry.layer);
          show(false);
        };
        rows.set(entry.client, row);
      }
      row.setAttribute("aria-pressed", String(selected() === entry.layer));
      row.querySelector("small").textContent = "#" + entry.number + " · " + (names.get(entry.layer) || "Layer " + entry.number);
      list.append(row);
    }
    filter();
    paintStatus();
  }

  function show(open) {
    panel.hidden = !open;
    toggle.setAttribute("aria-expanded",String(open));
    if (open) {
      render();
      for (const avatar of list.querySelectorAll("span[data-retry]")) {
        delete avatar.dataset.retry;
        avatars.observe(avatar);
      }
      search.focus();
    }
    else { clearInterval(timer); timer = null; toggle.focus(); }
  }
  toggle.onclick = () => show(panel.hidden);
  panel.querySelector("button").onclick = () => show(false);
  search.oninput = filter;
  panel.onkeydown = e => { e.stopPropagation(); if (e.key === "Escape") show(false); };
  panel.onwheel = e => e.stopPropagation();
  window.rustcanvRoster = text => {
    const event = JSON.parse(text);
    if (event.online) {
      online.clear();
      active.clear();
      for (const entry of event.online) online.set(entry.client,entry);
    }
    if (event.join) online.set(event.join.client,event.join);
    if (event.leave) { online.delete(event.leave); active.delete(event.leave); }
    if (selected() && ![...online.values()].some(e => e.layer === selected())) {
      queueMicrotask(() => select());
    }
    render();
  };
  window.rustcanvNames = text => {
    names.clear();
    for (const [id,name] of JSON.parse(text)) names.set(id,name);
    render();
  };
  window.rustcanvDrawing = client => {
    const id = client.toString();
    if (!online.has(id)) return;
    const now = performance.now();
    const wasDrawing = active.get(id) > now;
    active.set(id,now + 1500);
    if (!wasDrawing && !panel.hidden) paintStatus();
  };
}

// Discard full resolution peer images after conversion. GPUI retains only
// the small circular BGRA thumbnail. The local profile already has an image.
export async function avatarPixels(user, member) {
  let icon;
  if (user === member) {
    icon = document.querySelector("#avatar img") || await window.rustcanvIcon;
  } else {
    icon = new Image();
    icon.crossOrigin = "anonymous";
    icon.referrerPolicy = "no-referrer";
    icon.src = "https://q.trap.jp/api/v3/public/icon/" + encodeURIComponent(user);
    try { await icon.decode(); } catch { icon = null; }
  }
  const canvas = document.createElement("canvas");
  canvas.width = canvas.height = 48;
  const ctx = canvas.getContext("2d");
  ctx.beginPath();
  ctx.arc(24,24,24,0,2*Math.PI);
  ctx.clip();
  ctx.fillStyle = "#465568";
  ctx.fillRect(0,0,48,48);
  if (icon) ctx.drawImage(icon,0,0,48,48);
  else {
    ctx.fillStyle = "#fff";
    ctx.font = "bold 26px system-ui";
    ctx.textAlign = "center";
    ctx.fillText(user[0].toUpperCase(),24,33);
  }
  const bytes = ctx.getImageData(0,0,48,48).data;
  for (let i=0; i<bytes.length; i+=4) {
    const red = bytes[i];
    bytes[i] = bytes[i+2];
    bytes[i+2] = red;
  }
  return new Uint8Array(bytes.buffer);
}
