// Offline smoke for the real named-route listener and mobile app.
// Run in a network namespace with loopback only. Uses synthetic routes and keys.
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import fs from "node:fs/promises";
import net from "node:net";
import os from "node:os";
import path from "node:path";

const rr = process.argv[2];
const chrome = process.argv[3] || "/usr/bin/chromium";
const screenshotDir = process.argv[4];
assert(rr && path.isAbsolute(rr), "pass an absolute rr binary path");
assert.deepEqual(Object.keys(os.networkInterfaces()).sort(), ["lo"], "require loopback-only test namespace");
const root = await fs.mkdtemp(path.join(os.tmpdir(), "rr-app-browser-"));
const env = {PATH: "/usr/bin", HOME: root, XDG_CONFIG_HOME: root, XDG_CACHE_HOME: root};
const key = "app-fixture-key-" + "a".repeat(40);
const wrong = "wrong-fixture-key-" + "b".repeat(40);
let gateway, browser, socket;

async function waitFor(check, message, ms = 6000) {
  const end = Date.now() + ms;
  do {
    try { const value = await check(); if (value) return value; } catch {}
    await new Promise(r => setTimeout(r, 60));
  } while (Date.now() < end);
  throw new Error(message);
}

async function freePort() {
  const srv = net.createServer();
  await new Promise((resolve, reject) => srv.once("error", reject).listen(0, "127.0.0.1", resolve));
  const port = srv.address().port;
  await new Promise(resolve => srv.close(resolve));
  return port;
}

function run(...args) {
  const proc = spawnSync(rr, args, { cwd: root, env, encoding: "utf-8", timeout: 5000 });
  assert.equal(proc.status, 0, proc.stderr);
  return proc.stdout;
}

const events = [];
const waiters = new Map();
let id = 0;
function cdp(method, params = {}) {
  return new Promise((resolve, reject) => {
    const request = ++id;
    const timer = setTimeout(() => { waiters.delete(request); reject(new Error(method + " timed out")); }, 5000);
    waiters.set(request, data => {
      clearTimeout(timer);
      if(data.error) reject(new Error(JSON.stringify(data.error))); else resolve(data.result);
    });
    socket.send(JSON.stringify({id: request, method, params}));
  });
}

async function evaluate(expression) {
  const out = await cdp("Runtime.evaluate", {expression, returnByValue: true, awaitPromise: true});
  assert(!out.exceptionDetails, JSON.stringify(out.exceptionDetails));
  return out.result.value;
}

async function terminate(child) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  child.kill("SIGTERM");
  await Promise.race([
    new Promise(r => child.once("exit", r)),
    new Promise(r => setTimeout(r, 1500))
  ]);
  if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
}

try {
  const port = await freePort();
  const manifest = JSON.parse(run("routes", "example", path.join(root, "attempts")));
  manifest.port = port;
  // The only local endpoint is inert; model status must not contact it.
  manifest.accounts[0].base_url = "http://127.0.0.1:9/v1";
  manifest.routes.push({...manifest.routes[0], id: "private-backup"});
  const file = path.join(root, "routes.json");
  await fs.writeFile(file, JSON.stringify(manifest), {mode: 0o600});
  run("routes", "init", file);
  gateway = spawn(rr, ["routes","serve",file], {
    cwd: root, env: {...env, RR_CLIENT_KEY:key}, stdio: ["ignore", "ignore", "pipe"]
  });
  gateway.stderr.resume();
  const base = "http://127.0.0.1:" + port;
  await waitFor(async () => (await fetch(base + "/app/")).ok, "gateway did not start");
  assert.equal((await fetch(base + "/v1/routes")).status, 401, "public app must not exempt the API guard");
  const webmanifest = await (await fetch(base + "/app/manifest.webmanifest")).json();
  assert.equal(webmanifest.display, "standalone");
  assert.equal(webmanifest.scope, "/app/");
  assert.equal(webmanifest.start_url, "/app/");
  for(const icon of webmanifest.icons) {
    const resp = await fetch(base + icon.src);
    assert.equal(resp.headers.get("content-type"), "image/png");
    const bytes = Buffer.from(await resp.arrayBuffer());
    const [w, h] = icon.sizes.split("x").map(Number);
    assert.equal(bytes.readUInt32BE(16), w);
    assert.equal(bytes.readUInt32BE(20), h);
  }

  const profile = path.join(root,"chrome");
  browser = spawn(chrome, [
    "--headless=new", "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage",
    "--disable-background-networking", "--no-first-run", "--disable-default-apps",
    "--disable-extensions", "--disable-sync", "--disable-component-update",
    "--host-resolver-rules=MAP localhost 127.0.0.1",
    "--remote-debugging-port=0", "--remote-allow-origins=*",
    "--user-data-dir="+profile, "about:blank"
  ], {cwd: root, env, stdio: ["ignore","ignore","pipe"]});
  browser.stderr.resume();
  const devtools = await waitFor(async () => (await fs.readFile(path.join(profile,"DevToolsActivePort"),"utf8")).split("\n")[0], "Chromium did not start", 10000);
  const tab = await waitFor(async () => (await (await fetch("http://127.0.0.1:"+devtools+"/json/list")).json()).find(x => x.type === "page"), "No Chromium page");
  socket = new WebSocket(tab.webSocketDebuggerUrl);
  await new Promise((resolve,reject) => {socket.addEventListener("open",resolve,{once:true});socket.addEventListener("error",reject,{once:true});});
  socket.addEventListener("message", ev => {
    const data = JSON.parse(ev.data);
    if (data.id && waiters.has(data.id)) {const done = waiters.get(data.id); waiters.delete(data.id); done(data);}
    if (data.method === "Network.requestWillBeSent") events.push({url: data.params.request.url, method: data.params.request.method});
  });
  await cdp("Page.enable");
  await cdp("Network.enable");
  await cdp("Emulation.setDeviceMetricsOverride", {width:360,height:780,deviceScaleFactor:2,mobile:true});
  await cdp("Page.navigate",{url:base+"/app/"});
  await waitFor(() => evaluate("document.readyState==='complete' && !!document.querySelector('#connect')"),"app did not load");
  const get = id => "document.getElementById(" + JSON.stringify(id) + ")";
  const text = id => evaluate(get(id)+".textContent");
  const hidden = id => evaluate(get(id)+".hidden");
  const click = id => evaluate(get(id)+".click(); true");
  const login = value => evaluate(get("key")+".value="+JSON.stringify(value)+"; "+get("connect")+".requestSubmit(); true");
  const select = view => evaluate("document.querySelector('[data-view="+view+"]').click(); true");

  assert.equal(await text("connection"), "Locked");
  assert.equal(events.filter(e => e.url === base+"/v1/routes").length, 0);
  await login(wrong);
  await waitFor(async () => (await text("connection")) === "Disconnected","unauthorized login not rejected");
  assert.equal(await text("notice"),"Client key rejected.");
  assert(await hidden("workspace"));
  await login(key);
  await waitFor(async () => (await text("connection")) === "Connected","authorized login not ready");
  assert.equal(await evaluate("document.querySelector('#key').value"),"");
  assert(await hidden("login"));
  assert((await text("snapshot")).includes("live snapshot"));
  assert.equal(await evaluate("Array.from(document.querySelectorAll('.metric strong')).map(e=>e.textContent).join(',')"),"3,2,3,0");
  assert(await evaluate("document.documentElement.scrollWidth <= innerWidth"));
  if (screenshotDir) {
    await fs.mkdir(screenshotDir,{recursive:true,mode:0o700});
    const image = await cdp("Page.captureScreenshot",{format:"png"});
    await fs.writeFile(path.join(screenshotDir,"app-overview-360.png"),Buffer.from(image.data,"base64"),{mode:0o600});
  }
  await select("routes");
  assert((await text("route-list")).includes("private-backup"));
  assert((await text("route-list")).includes("unpriced_disabled"));
  await evaluate("document.querySelector('#filter').value='private-backup'; document.querySelector('#filter').dispatchEvent(new Event('input')); true");
  assert.equal(await evaluate("document.querySelectorAll('.route-card').length"),1);
  assert((await text("route-list")).includes("private-backup"));
  await select("accounts");
  assert.equal(await evaluate("document.querySelectorAll('.account-card').length"),3);
  assert((await text("accounts")).includes("private, private-backup"));
  await click("refresh");
  await waitFor(async () => (await text("connection")) === "Connected","refresh did not settle");
  assert.equal(await evaluate("localStorage.length + sessionStorage.length"),0);
  assert.equal(await evaluate("document.cookie"),"");
  assert.equal(await evaluate("typeof caches === 'undefined' ? 0 : caches.keys().then(keys=>keys.length)"),0);
  assert(await evaluate("!document.documentElement.outerHTML.includes("+JSON.stringify(key)+")"));
  await click("lock");
  assert(await hidden("workspace"));
  assert.equal(await text("overview"),"");
  assert.equal(await text("accounts"),"");
  assert.equal(await text("route-list"),"");
  await login(key);
  await waitFor(async () => (await text("connection")) === "Connected","second login not ready");
  await cdp("Page.reload");
  await waitFor(async () => (await text("connection")) === "Locked","reload did not lock");
  assert.equal(events.filter(e => e.url === base+"/v1/routes").length,4);
  assert(events.filter(e => /^https?:/.test(e.url)).every(e => e.url.startsWith(base+"/") && e.method==="GET"));
  await cdp("Page.navigate",{url:"http://localhost:"+port+"/app/"});
  await waitFor(() => evaluate("document.readyState==='complete' && !!document.querySelector('#connect')"),"nonliteral-origin app did not load");
  await login(key);
  assert((await text("notice")).includes("127.0.0.1"));
  assert(await hidden("workspace"));
  assert.equal(await evaluate("document.querySelector('#key').value"),"");
  assert(events.every(e => !e.url.startsWith("http://localhost:"+port+"/v1/")));
  console.log("PASS: 360px real browser; manifest icons; 401/connected; real counts; route filtering; accounts dedup; refresh; lock/reload; no persisted key; GET-only same origin; rejects nonliteral origin");
} finally {
  if(socket) socket.close();
  await terminate(browser);
  await terminate(gateway);
  await fs.rm(root,{recursive:true,force:true});
}
