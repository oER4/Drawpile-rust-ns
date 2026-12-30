// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdirSync, mkdtempSync } from "node:fs";
import { createServer, request } from "node:http";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";
import { PNG } from "pngjs";

const cwd = fileURLToPath(new URL("../../src/web/", import.meta.url));
mkdirSync("results", { recursive: true });
const database = resolve(mkdtempSync("results/auth-"), "test.redb");
let server, backend, browser, member;
async function start(mode, admins = "") {
  server = spawn(process.env.RUSTCANV_SERVER || "target/native/debug/server", [], {
    cwd, windowsHide: true, stdio: ["ignore", "pipe", "inherit"],
    env: { ...process.env, RUSTCANV_AUTH: mode, RUSTCANV_ROOM_ADMINS: admins,
      RUSTCANV_STORAGE: mode === "local" ? "redb" : process.env.RUSTCANV_STORAGE || "redb", RUSTCANV_ADDR: "127.0.0.1:0", RUSTCANV_DB: database },
  });
  const [line] = await once(server.stdout, "data", { signal: AbortSignal.timeout(10000) });
  backend = line.toString().trim();
}
async function stop() {
  if (server?.exitCode === null && !server.killed) {
    const exit = once(server, "exit");
    server.kill();
    await exit;
  }
}

// Stand in for the trusted ingress. Preserve Host on HTTP and WS, and
// overwrite the header on the server side only, never on icon requests.
function forward(req) {
  return request(backend + req.url, {
    method: req.method,
    headers: { ...req.headers, "x-forwarded-user": member },
  });
}
const proxy = createServer((req, res) => {
  const upstream = forward(req);
  upstream.on("response", response => {
    res.writeHead(response.statusCode, response.headers);
    response.pipe(res);
  });
  upstream.end();
});
proxy.on("upgrade", (req, socket, head) => {
  const upstream = forward(req);
  upstream.on("upgrade", (response, remote, rest) => {
    socket.write("HTTP/1.1 101 Switching Protocols\r\n");
    for (const [key, value] of Object.entries(response.headers)) socket.write(key + ": " + value + "\r\n");
    socket.write("\r\n");
    socket.write(rest);
    remote.write(head);
    socket.on("error", () => remote.destroy());
    remote.on("error", () => socket.destroy());
    socket.pipe(remote).pipe(socket);
  });
  upstream.on("response", () => socket.destroy());
  upstream.end();
});

async function denied(headers, status) {
  const req = request(backend + "/ws/test?epoch=0&offset=0", {
    headers: { Connection: "Upgrade", Upgrade: "websocket", Origin: backend,
      "Sec-WebSocket-Version": "13", "Sec-WebSocket-Key": "MDEyMzQ1Njc4OWFiY2RlZg==", ...headers },
  });
  req.end();
  const [res] = await once(req, "response", { signal: AbortSignal.timeout(3000) });
  res.resume();
  assert.equal(res.statusCode, status);
}

// Use a fresh browser context (no tab key) for each independent client.
async function pageFor(name, url) {
  member = name;
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  page.setDefaultTimeout(10000);
  await page.addInitScript(() => {
    window.WebSocket = class extends WebSocket {
      constructor(...args) {
        super(...args);
        window.firstSocket ??= this;
        this.addEventListener("close", event => { window.lastClose = event.code; });
      }
    };
  });
  let bobMisses = 2;
  await page.route("https://q.trap.jp/**", route => {
    assert.match(route.request().url(), /^https:\/\/q\.trap\.jp\/api\/v3\/public\/icon\/(Alice_1|Bob)$/);
    assert.equal(route.request().headers().referer, undefined);
    // The profile and first roster attempt both fail for Bob. Alice's icon
    // can already be in the browser image cache from rendering her layer.
    if (name === "Bob" && route.request().url().endsWith("/Bob") && bobMisses-- > 0) {
      return route.fulfill({status:404, headers: {"Access-Control-Allow-Origin":"*"},
        contentType:"text/plain", body:"Not Found"});
    }
    return route.fulfill({ status: 200,
      headers: { "Access-Control-Allow-Origin": "*" }, contentType: "image/svg+xml",
      body: `<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><circle cx="16" cy="16" r="16" fill="${route.request().url().endsWith("/Bob") ? "#36af9e" : "#5264bf"}"/></svg>` });
  });
  const response = await page.goto(url + "/?room=test");
  assert.equal(await page.title(), "rustcanv");
  assert.equal(response.headers()["cache-control"], "private, no-store");
  assert.equal(await page.locator("#account-name").textContent(), "@" + name);
  if (name === "Bob") assert.equal(await page.locator("#avatar").textContent(), "B");
  else await page.waitForSelector("#avatar img");
  return page;
}

// Check rendered GPUI pixels with the roster closed. The HTML account icon is
// above the clip, and no other drawing or UI element uses these fixture colors.
async function layerIcon(page, user, file) {
  const color = user === "Bob" ? [54,175,158] : [82,100,191];
  const until = Date.now()+8000;
  for (;;) {
    const bytes=await page.screenshot({clip:{x:1050,y:180,width:70,height:230}});
    const png=PNG.sync.read(bytes);
    let pixels=0;
    for(let i=0;i<png.data.length;i+=4) {
      if(color.every((c,j)=>Math.abs(png.data[i+j]-c)<=2)) pixels++;
    }
    if(pixels>100) break;
    assert(Date.now()<until, user+" layer icon missing");
  }
  if(file) await page.screenshot({path:"results/"+file+".png"});
}

// Exercise the protocol separately from the real WASM client, including
// deliberately invalid claims and attempts to rename someone else's layer.
async function probe(page, hello, editAs) {
  return page.evaluate(({ hello, editAs }) => new Promise((resolve, reject) => {
    const socket = new WebSocket("ws://" + location.host + "/ws/test?epoch=0&offset=0");
    const timer = setTimeout(() => reject(new Error("WebSocket timeout")), 5000);
    socket.binaryType = "arraybuffer";
    let identity, synced = false, echoedId;
    socket.onopen = () => socket.send(hello);
    socket.onmessage = ({ data }) => {
      if (typeof data === "string") {
        if (!data.startsWith("{")) identity = data.split(":");
      } else if (editAs && !synced) {
        synced = true;
        const json = new TextEncoder().encode(editAs === "extra" ? '[{"AddLayer":456}]' : '[{"Rename":[0,"New name"]}]');
        const bytes = new Uint8Array(17 + json.length);
        const view = new DataView(bytes.buffer);
        view.setBigUint64(0, BigInt(["self","extra"].includes(editAs) ? identity[0] : editAs), true);
        view.setBigUint64(8, BigInt(identity[2]) + 1n, true);
        bytes.set(json, 17);
        socket.send(bytes);
      } else {
        if (synced) echoedId = String(new DataView(data).getBigUint64(23, true));
        socket.close();
      }
    };
    socket.onclose = ({ code }) => {
      clearTimeout(timer);
      resolve({ identity, code, echoedId });
    };
  }), { hello, editAs });
}

const catalog = (user = "Alice_1") => fetch(backend + "/api/rooms", {
  headers: { "X-Forwarded-User": user }
}).then(r => r.json());
const change = async (user, name, generation, origin = backend) => (await fetch(backend + "/api/rooms/" + name, {
  method: generation ? "DELETE" : "PUT",
  headers: { "X-Forwarded-User": user, Origin: origin, ...(generation && { "If-Match": '"' + generation + '"' }) }
})).status;

try {
  await start("hard");
  assert.equal((await fetch(backend + "/api/rooms")).status, 401);
  assert.deepEqual(await catalog(), {canManage:false,rooms:[]});
  assert.equal(await change("Alice_1","test"),403);
  await denied({"X-Forwarded-User":"Alice_1"},404);
  await stop();
  const admins = "Other, Alice_1";
  await start("hard", admins);
  assert.equal((await catalog("Other")).canManage,true);
  assert.equal(await change("alice_1","test"),403);
  assert.equal(await change("Bob","test"),403);
  assert.equal(await change("Alice_1","test",null,"https://other.invalid"),403);
  assert.equal(await change("Alice_1","bad.name"),400);
  assert.equal(await change("Alice_1","test"),201);
  assert.equal(await change("Alice_1","test"),409);
  assert.equal(await change("Other","test2"),201);
  const generation = (await catalog()).rooms[0].generation;
  assert.equal(await change("Bob","test",generation),403);
  assert.equal(await change("Alice_1","test","stale"),412);
  for (const path of ["/?user=Alice", "/rustcanv.js", "/rustcanv_bg.wasm", "/history.js", "/brush.js", "/online.js", "/export-worker.js"]) {
    assert.equal((await fetch(backend + path)).status, 401);
  }
  await denied({}, 401);
  await denied({ "X-Forwarded-User": "A,B" }, 401);
  await denied({ "X-Forwarded-User": "Alice", Origin: "https://other.invalid" }, 403);
  proxy.listen(0, "127.0.0.1");
  await once(proxy, "listening");
  const url = "http://127.0.0.1:" + proxy.address().port;
  browser = await chromium.launch({ channel: "chrome" });
  const alice = await pageFor("Alice_1", url);
  await alice.waitForSelector("#lobby form");
  await alice.locator("#lobby input").fill("sketch-3");
  await alice.locator("#lobby form button").click();
  const row = alice.locator("#lobby li").filter({hasText:"sketch-3"});
  await row.waitFor();
  alice.once("dialog", dialog => dialog.accept());
  await row.locator(".delete").click();
  await row.waitFor({state:"detached"});
  const ws = alice.waitForEvent("websocket");
  const identity = ws.then(socket => socket.waitForEvent("framereceived")).then(frame => frame.payload.split(":"));
  await alice.locator("#startup button").first().click();
  const [owner, base] = await identity;
  assert.equal(owner, base);
  assert.equal((await catalog("Bob")).rooms[0].online,1);
  assert.equal(await change("Alice_1","test",generation),409);
  await alice.waitForSelector("body[data-ready]:not([data-catching-up])");
  assert.equal(await alice.evaluate(() => sessionStorage.getItem("rustcanv-member:test")), null);
  assert.equal((await probe(alice, "traq:Alice_1")).code, 4009);
  const echo = (await ws).waitForEvent("framereceived");
  await alice.mouse.click(450, 320);
  await echo;
  const secondPage = await pageFor("Bob",url);
  await secondPage.locator("#lobby li").filter({hasText:/^test1人/}).getByText("参加").click();
  await secondPage.waitForSelector("body[data-ready]:not([data-catching-up])");
  await layerIcon(alice,"Bob");
  await layerIcon(secondPage,"Alice_1");
  await alice.locator("#people").click();
  const online = alice.locator("#people-list button");
  const peer = online.filter({hasText:"@Bob"});
  await peer.waitFor();
  assert.equal(await online.count(),2);
  assert.match(await peer.textContent(), /#2 · Layer 2/);
  assert.match(await online.first().textContent(), /@Alice_1.*#1/);
  const peerIcon = peer.locator("img");
  await peerIcon.waitFor({timeout:5000});
  assert.equal(await peerIcon.evaluate(img => img.naturalWidth),32);
  assert.equal(await peerIcon.getAttribute("src"),"https://q.trap.jp/api/v3/public/icon/Bob");
  const failedIcon = secondPage.waitForResponse(response => response.url().endsWith("/icon/Bob"));
  await secondPage.locator("#people").click();
  assert.equal((await failedIcon).status(),404);
  const retryRow = secondPage.locator("#people-list button").filter({hasText:"@Bob"});
  await retryRow.locator("span[data-retry]").waitFor();
  assert.equal(await retryRow.locator("span").textContent(),"B");
  await secondPage.locator("#people").click();
  await secondPage.locator("#people").click();
  await retryRow.locator("img").waitFor();
  await secondPage.locator("#people").click();
  await secondPage.mouse.click(420,340);
  await peer.getByText("描画中").waitFor();
  await alice.screenshot({path:"results/online.png"});
  await peer.getByText("待機中").waitFor();
  await alice.locator("#roster input").fill("Bob");
  assert.equal(await online.filter({visible:true}).count(),1);
  await peer.click();
  await alice.waitForSelector("#roster",{state:"hidden"});
  const until = Date.now() + 5000;
  for (;;) {
    const png = PNG.sync.read(await alice.screenshot({path:"results/assigned-layer.png"}));
    // The highlighted row has a teal background. Wait for the GPUI render
    // rather than assuming the next animation frame has reached the screen.
    if (png.data.includes(Buffer.from([33,86,79,255]))) break;
    assert(Date.now() < until, "selected participant layer was not highlighted");
  }
  await secondPage.close();
  await alice.waitForFunction(()=>document.querySelector("#people").textContent==="1人");
  await layerIcon(alice,"Bob");
  // Change the proxy identity between the page load and a real WASM retry.
  member = "Bob";
  await alice.evaluate(() => window.firstSocket.close());
  await alice.waitForFunction(() => window.lastClose === 4001);
  assert.equal(await alice.locator("#account-name").textContent(), "@Alice_1");
  await alice.close();

  const bob = await pageFor("Bob", url);
  await bob.waitForSelector("#lobby li");
  assert.equal(await bob.isVisible("#lobby form"),false);
  assert.equal(await bob.locator("#lobby .delete").count(),0);
  assert.equal((await probe(bob, "traq:Alice_1")).code, 4001);
  assert.equal((await probe(bob, "a".repeat(64))).code, 4001);
  const other = await probe(bob, "traq:Bob", "self");
  assert.notEqual(other.identity[0], owner);
  assert.equal(other.identity[1], owner);
  assert.equal(other.code, 1008);
  assert.equal(other.identity[3],other.identity[0]);
  assert.equal((await probe(bob, "traq:Bob", "extra")).code, 1008);
  assert.equal((await probe(bob, "traq:Bob", owner)).code, 1008);
  await bob.close();
  await stop();
  await start("hard");
  assert.deepEqual((await catalog()).rooms.map(r=>r.name),["test","test2"]);
  assert.equal(await change("Alice_1","test",generation),403);
  const alone = await pageFor("Alice_1",url);
  await alone.locator("#startup button").first().click();
  await alone.waitForSelector("body[data-ready]:not([data-catching-up])");
  await alone.waitForFunction(()=>document.querySelector("#people").textContent==="1人");
  await layerIcon(alone,"Bob","offline-owner");
  await alone.locator("#people").click();
  assert.equal(await alone.locator("#people-list button").count(),1);
  await alone.close();
  const returning = await pageFor("Bob",url);
  const reopened = await probe(returning,"traq:Bob");
  assert.equal(reopened.identity[3],other.identity[3]);
  assert(BigInt(reopened.identity[2]) > 1n);
  await returning.close();
  const again = await pageFor("Alice_1", url);
  const resumed = await probe(again, "traq:Alice_1", "self");
  assert.equal(resumed.identity[0], owner);
  assert.equal(resumed.identity[1], owner);
  assert(BigInt(resumed.identity[2]) > 0n);
  assert.equal(resumed.echoedId, String(BigInt(resumed.identity[2]) + 1n));
  await again.close();
  await stop();
  await start("hard", admins);
  const second = (await catalog()).rooms[1].generation;
  assert.equal(await change("Other","test",generation),204);
  await denied({"X-Forwarded-User":"Alice_1"},404);
  assert.equal(await change("Other","test"),201);
  assert.equal(await change("Other","test",generation),412);
  await stop();
  await start("hard", admins);
  const fresh = (await catalog()).rooms[0].generation;
  assert.notEqual(fresh, generation);
  assert.equal(await change("Other","test",fresh),204);
  assert.equal(await change("Other","test2",second),204);
  assert.deepEqual((await catalog()).rooms,[]);
  await stop();
  await start("local");
  const local = await browser.newPage();
  await local.goto(url);
  assert.equal(await local.locator("#account").isVisible(), false);
  const anon = await probe(local, "a".repeat(64));
  assert.notEqual(anon.identity[1], owner);
  assert.equal(anon.identity[2], "0");
  console.log("Online roster, activity, assigned layers, room catalog, permissions, create/delete, hard auth, avatar, WS binding, layer ownership, restart and local isolation passed");
} finally {
  await browser?.close();
  proxy.close();
  await stop();
}
