// SPDX-License-Identifier: GPL-3.0-or-later
// Loaded only while editing. Rust owns the saved settings and the response math.
const presets = { Soft: [48, 72, 90], Linear: [25, 50, 75], Firm: [10, 28, 52] };

export function editDynamics(preview, json, diameter, erase) {
  const profile = JSON.parse(json);
  const dialog = document.createElement("dialog");
  dialog.id = "dynamics";
  dialog.setAttribute("aria-labelledby", "dynamics-title");
  dialog.innerHTML = `
    <style>
      #dynamics { width:min(352px, 86vw); padding:18px; color:#edf2fa; background:#242830;
        border:1px solid #465064; border-radius:14px; font:14px/1.4 system-ui; color-scheme:dark;
        box-shadow:0 16px 52px #0008; accent-color:#78abff; }
      #dynamics::backdrop { background:#090d16a0; }
      #dynamics form { display:grid; gap:12px; }
      #dynamics .row, #dynamics label { display:flex; align-items:center; gap:6px; }
      #dynamics .between { justify-content:space-between; }
      #dynamics strong { font-size:17px; }
      #dynamics small, #dynamics output { color:#b9c8dc; font-size:12px; font-variant-numeric:tabular-nums; }
      #dynamics button { background:#343c49; color:inherit; padding:7px 11px; font-size:13px; }
      #dynamics button:hover { background:#48576e; }
      #dynamics button[aria-pressed=true], #dynamics button[type=submit] { background:#3069bc; }
      #dynamics .presets button, #dynamics label { flex:1; }
      #dynamics svg { display:block; width:100%; border-radius:8px; background:#181c23; }
      #dynamics .graph { position:relative; margin-top:6px; touch-action:none; cursor:crosshair; }
      #dynamics .handle { position:absolute; width:16px; height:16px; padding:0;
        border:3px solid #91bdff; background:#243351; border-radius:50%; transform:translate(-50%,-50%); cursor:ns-resize; }
      #dynamics input[type=range] { margin:0; width:100%; }
      #dynamics input[type=checkbox] { width:16px; height:16px; margin:0; }
      #dynamics footer { border-top:1px solid #3a4250; padding-top:12px; }
    </style>
    <form method="dialog">
      <div class="row between"><strong id="dynamics-title"></strong><small id="diameter"></small></div>
      <div class="row presets">
        <button type="button">Soft</button><button type="button">Linear</button><button type="button">Firm</button>
      </div>
      <div>
        <div class="row between"><span>Pressure curve</span><output id="levels"></output></div>
        <div class="graph">
          <svg viewBox="0 0 320 144" aria-hidden="true">
            <path d="M84 12V132 M160 12V132 M236 12V132 M8 42H312 M8 72H312 M8 102H312" stroke="#343d49"/>
            <path d="M8 132L312 12" stroke="#636f80" stroke-dasharray="4 4"/>
            <polyline fill="none" stroke="#88b8ff" stroke-width="2.5"/>
          </svg>
          <button type="button" class="handle" role="slider" aria-label="Output at 25%"></button>
          <button type="button" class="handle" role="slider" aria-label="Output at 50%"></button>
          <button type="button" class="handle" role="slider" aria-label="Output at 75%"></button>
        </div>
        <div class="row between"><small>Light</small><small>Input pressure</small><small>Heavy</small></div>
      </div>
      <div class="row">
        <label><input id="size-pressure" type="checkbox">Size</label>
        <label><input id="opacity-pressure" type="checkbox">Opacity</label>
      </div>
      <div>
        <div class="row between"><label for="minimum">Minimum size</label><output id="minimum-value"></output></div>
        <input id="minimum" type="range" min="0" max="100" step="2">
      </div>
      <div>
        <svg id="preview" viewBox="0 0 320 56" aria-label="Brush response preview"></svg>
        <small id="reading">Press here with a pen to test the response</small>
      </div>
      <footer class="row">
        <button type="button" id="reset-pressure">Reset</button><span style="flex:1"></span>
        <button type="button" id="cancel-pressure">Cancel</button><button type="submit" value="apply">Apply</button>
      </footer>
    </form>`;
  const find = s => dialog.querySelector(s);
  find("strong").textContent = (erase ? "Eraser" : "Brush") + " dynamics";
  find("#diameter").textContent = diameter + " px";
  const handles = [...dialog.querySelectorAll(".handle")];
  const graph = find(".graph");
  const pad = find("#preview");
  pad.style.touchAction = "none";
  const size = find("#size-pressure"), opacity = find("#opacity-pressure"), minimum = find("#minimum");
  const presetButtons = [...dialog.querySelectorAll(".presets button")];
  const low = i => profile.curve[i-1] ?? 1;
  const high = i => profile.curve[i+1] ?? 100;
  let values;
  function render() {
    const {curve} = profile;
    values = preview(JSON.stringify(profile), diameter);
    for (const b of presetButtons) b.setAttribute("aria-pressed", String(curve.join() === presets[b.textContent].join()));
    size.checked = profile.size;
    opacity.checked = profile.opacity;
    minimum.value = profile.minimum;
    minimum.disabled = !profile.size;
    find("#minimum-value").textContent = profile.size
      ? profile.minimum + "% · " + values[0].toFixed(1) + " px" : "Fixed · " + diameter + " px";
    find("#levels").textContent = curve.join("%  ·  ") + "%";
    const points = ["8,132"];
    handles.forEach((handle, i) => {
      const x = 84 + i * 76, y = 132 - 1.2 * curve[i];
      points.push(x + "," + y);
      handle.style.left = x / 3.2 + "%";
      handle.style.top = y / 1.44 + "%";
      handle.setAttribute("aria-valuemin", low(i));
      handle.setAttribute("aria-valuemax", high(i));
      handle.setAttribute("aria-valuenow", curve[i]);
    });
    find("polyline").setAttribute("points", points.concat("312,12").join(" "));
    let dots = "";
    for (let i = 1; i <= 100; i++) {
      const r = Math.max(.5, values[2*i] * 19 / diameter);
      dots += '<circle cx="' + (22 + i * 2.76) + '" cy="28" r="' + r + '" fill="#abd0ff" opacity="' + values[2*i+1] + '"/>';
    }
    pad.innerHTML = dots;
  }
  function setPoint(i, v) {
    profile.curve[i] = Math.max(low(i), Math.min(high(i), Math.round(v)));
    render();
  }
  handles.forEach((h, i) => {
    h.onkeydown = e => {
      const delta = {ArrowLeft:-1, ArrowDown:-1, ArrowRight:1, ArrowUp:1}[e.key];
      if (!delta) return;
      e.preventDefault();
      setPoint(i, profile.curve[i] + delta * (e.shiftKey ? 5 : 1));
    };
  });
  let active;
  graph.onpointerdown = e => {
    if (!e.isPrimary || e.button !== 0) return;
    const rect = graph.getBoundingClientRect();
    active = Math.max(0, Math.min(2, Math.round(((e.clientX - rect.left) * 320 / rect.width - 84) / 76)));
    graph.setPointerCapture(e.pointerId);
    if (!handles.includes(e.target)) graph.onpointermove(e);
  };
  graph.onpointermove = e => {
    if (!graph.hasPointerCapture(e.pointerId)) return;
    const rect = graph.getBoundingClientRect();
    setPoint(active, (132 - (e.clientY - rect.top) * 144 / rect.height) / 1.2);
  };
  pad.onpointerdown = e => { pad.setPointerCapture(e.pointerId); pad.onpointermove(e); };
  pad.onpointermove = e => {
    if (!e.buttons) return;
    const i = e.pointerType === "mouse" ? 100 : Math.round(e.pressure * 100);
    find("#reading").textContent = i + "% input · " + values[2*i].toFixed(1) + " px · " +
      Math.round(values[2*i+1] * 100) + "% opacity";
  };
  for (const b of presetButtons) b.onclick = () => { profile.curve = [...presets[b.textContent]]; render(); };
  size.oninput = opacity.oninput = minimum.oninput = () => {
    Object.assign(profile, {size:size.checked, opacity:opacity.checked, minimum:Number(minimum.value)});
    render();
  };
  find("#reset-pressure").onclick = () => {
    Object.assign(profile, { curve:[...presets.Linear], minimum:0, size:true, opacity:true });
    render();
  };
  find("#cancel-pressure").onclick = () => dialog.close();
  dialog.onkeydown = event => event.stopPropagation();
  render();
  document.body.append(dialog);
  return new Promise(resolve => {
    dialog.onclose = () => {
      dialog.remove();
      resolve(dialog.returnValue === "apply" ? JSON.stringify(profile) : null);
    };
    dialog.showModal();
  });
}
