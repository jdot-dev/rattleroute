"use strict";
(() => {
  const $ = (id) => document.getElementById(id);
  const node = (tag, text, group) => {
    const el = document.createElement(tag);
    if (text !== undefined) el.textContent = text;
    if (group) el.className = group;
    return el;
  };
  const str = (value) => typeof value === "string" && value ? value : "Not reported";
  const num = (value) => Number.isSafeInteger(value) && value >= 0 ? value.toLocaleString() : "Not reported";
  const time = (value) => Number.isSafeInteger(value) && value > 0 ? new Date(value * 1000).toLocaleString() : "Not reported";
  const pending = (candidate) => Number.isSafeInteger(candidate.pending) && candidate.pending >= 0;
  const pair = (list, name, value) => list.append(node("dt", name), node("dd", value));
  const tag = (value, warning) => node("span", value, "tag " + (warning ? "warn" : "good"));
  const getRoutes = (value) => {
    if (!value || value.source !== "live" || !Array.isArray(value.routes) ||
        !Number.isSafeInteger(value.observed_at) || !Number.isSafeInteger(value.sequence) ||
        typeof value.allow_unpriced !== "boolean" ||
        value.routes.some(r => !r || typeof r.id !== "string" || !Array.isArray(r.candidates) ||
          r.candidates.some(c => !c || typeof c.account !== "string" || typeof c.model !== "string"))) {
      throw new Error("Unexpected router status. Connect to a named-route listener.");
    }
    return value;
  };
  const trustedOrigin = location.protocol === "http:" && location.hostname === "127.0.0.1";
  const originMessage = "Open the named-route listener using http://127.0.0.1:<port>/app/.";
  let key = "";
  let snapshot = null;
  let active = null;
  let view = "overview";
  let installPrompt = null;
  let editors = [];
  function disposeEditors() { for (const editor of editors) editor.destroy(); editors=[]; }

  async function editorRequest(path,signal,payload=null) {
    if (!trustedOrigin || !key || !["/v1/routes/config","/v1/routes/config/preview"].includes(path)) throw new Error("locked");
    const res=await fetch(path,{method:payload===null?"GET":"PATCH",credentials:"omit",mode:"same-origin",cache:"no-store",redirect:"error",referrerPolicy:"no-referrer",signal,headers:{"Authorization":"Bearer "+key,"Accept":"application/json",...(payload===null?{}:{"Content-Type":"application/json"})},...(payload===null?{}:{body:JSON.stringify(payload)})});
    if(!res.ok){const error=new Error("listener");error.status=res.status;throw error;}
    if(!(res.headers.get("content-type")||"").includes("application/json"))throw new Error("invalid-response");
    return await res.json();
  }

  function notice(message) {
    $("notice").hidden = !message;
    $("notice").textContent = message;
  }

  function connection(message, state) {
    $("connection").textContent = message;
    $("connection").dataset.state = state || "";
  }

  function clearSnapshot() {
    disposeEditors();
    snapshot = null;
    $("snapshot").textContent = "";
    $("overview").replaceChildren();
    $("route-list").replaceChildren();
    $("accounts").replaceChildren();
    $("filter").value = "";
  }

  function lock(message, status = "Locked") {
    if (active) active.abort();
    active = null;
    key = "";
    clearSnapshot();
    $("key").value = "";
    $("workspace").hidden = true;
    $("login").hidden = false;
    $("lock").hidden = true;
    $("connect-button").disabled = false;
    $("refresh").disabled = false;
    connection(status, message ? "error" : "");
    notice(message || "");
  }

  function accounts() {
    const map = new Map();
    for (const r of snapshot.routes) {
      for (const c of r.candidates) {
        if (!map.has(c.account)) map.set(c.account, { candidate: c, aliases: new Set() });
        map.get(c.account).aliases.add(r.id);
      }
    }
    return [...map.values()];
  }

  function overview() {
    const ready = snapshot.routes.filter(r => r.selected !== null && r.selected !== undefined).length;
    const rows = accounts();
    const metrics = [
      ["Routes", snapshot.routes.length],
      ["Selected now", ready],
      ["Unique accounts", rows.length],
      ["Pending accounts", rows.filter(a => pending(a.candidate)).length]
    ];
    const grid = node("div", undefined, "grid");
    for (const [label, value] of metrics) {
      const cell = node("div", undefined, "metric");
      cell.append(node("strong", num(value)), node("span", label));
      grid.append(cell);
    }
    const panel = node("article", undefined, "panel");
    panel.append(node("h2", "Gateway policy"));
    const list = node("dl");
    pair(list, "Snapshot source", "Live listener");
    pair(list, "Unpriced routes", snapshot.allow_unpriced ? "Operator-enabled" : "Disabled");
    pair(list, "Journal sequence", num(snapshot.sequence));
    pair(list, "Journal updated", time(snapshot.state_updated_at));
    panel.append(list);
    panel.append(node("p", "Selected now means the router's default-request preview. It does not prove provider health, future eligibility or zero cost.", "note"));
    $("overview").replaceChildren(grid, panel);
  }

  function routes() {
    disposeEditors();
    const filter = $("filter").value.trim().toLowerCase();
    const out = $("route-list");
    out.replaceChildren();
    for (const r of snapshot.routes) {
      if (filter && ![r.id, ...r.candidates.flatMap(c => [c.account, c.model])].some(v => v.toLowerCase().includes(filter))) continue;
      const card = node("article", undefined, "panel route-card");
      const header = node("div", undefined, "row");
      header.append(node("h2", str(r.id)), tag(r.selected ? "Selected now" : "Blocked", !r.selected));
      card.append(header, node("p", str(r.access) + " · " + str(r.strategy) + " · " + num(r.max_attempts) + " max attempts", "subtitle"));
      const text = r.selected ? str(r.selected.account) + " / " + str(r.selected.model) : "No eligible target for the default request";
      card.append(node("p", text, "selected"));
      const details = node("details");
      details.append(node("summary", num(r.candidates.length) + " candidate targets"));
      for (const c of r.candidates) {
        const item = node("div", undefined, "candidate");
        item.append(node("h3", str(c.account) + " / " + str(c.model)));
        item.append(node("p", str(c.api), "subtitle"));
        item.append(tag(c.blocked === null ? "Eligible" : str(c.blocked), c.blocked !== null));
        const list = node("dl");
        pair(list, "Priority", num(c.priority));
        pair(list, "Daily attempts left", num(c.daily_left));
        pair(list, "Minute attempts left", num(c.minute_left));
        pair(list, "Cooldown seconds", num(c.cooldown_seconds));
        pair(list, "Pending state", c.pending_state ?? "None");
        pair(list, "Streaming", c.stream === true ? "Yes" : "No");
        pair(list, "Tools", c.tools === true ? "Yes" : "No");
        pair(list, "Max output tokens", num(c.max_tokens));
        item.append(list);
        details.append(item);
      }
      card.append(details);
      const editor=window.RRRouteEditor.create({routeId:r.id,request:editorRequest,onUnauthorized:()=>lock("Route draft key rejected.")});
      editors.push(editor); card.append(editor.root);
      out.append(card);
    }
    if (!out.childElementCount) out.append(node("p", "No matching routes.", "note"));
  }

  function accountCards() {
    const out = $("accounts");
    out.replaceChildren(node("p", "Each account appears once, even when used by more than one alias. These are recorded request/token counters, not invoices or dollar spend.", "note"));
    for (const {candidate: c, aliases} of accounts()) {
      const card = node("article", undefined, "panel account-card");
      const header = node("div", undefined, "row");
      header.append(node("h2", str(c.account)), tag(pending(c) ? str(c.pending_state) : c.pending === null ? "No pending debit" : "Pending not reported", pending(c) || c.pending !== null));
      card.append(header, node("p", str(c.api) + " · " + [...aliases].join(", "), "subtitle"));
      const list = node("dl");
      pair(list, "Daily attempts left", num(c.daily_left));
      pair(list, "Minute attempts left", num(c.minute_left));
      pair(list, "Completed", num(c.completed));
      pair(list, "Usage reports", num(c.usage_reports));
      pair(list, "Reported prompt tokens", num(c.prompt_tokens));
      pair(list, "Reported output tokens", num(c.completion_tokens));
      pair(list, "Last outcome", str(c.last_outcome));
      card.append(list);
      out.append(card);
    }
  }

  function selectView(next) {
    view = next;
    if (next === "routes" && snapshot) routes(); else disposeEditors();
    const labels = {overview: "Overview", routes: "Routes", accounts: "Accounts"};
    $("view-title").textContent = labels[next];
    for (const id of Object.keys(labels)) $(id).hidden = id !== next;
    for (const button of document.querySelectorAll("[data-view]")) {
      button.setAttribute("aria-pressed", String(button.dataset.view === next));
    }
  }

  async function update() {
    if (!trustedOrigin) { lock(originMessage); return; }
    if (!key || active) return;
    const controller = new AbortController();
    active = controller;
    const timer = setTimeout(() => controller.abort(), 8000);
    notice("");
    connection("Connecting");
    $("connect-button").disabled = true;
    $("refresh").disabled = true;
    $("lock").hidden = false;
    clearSnapshot();
    $("workspace").hidden = true;
    try {
      const res = await fetch("/v1/routes", {
        method: "GET", credentials: "omit", cache: "no-store", redirect: "error",
        referrerPolicy: "no-referrer", signal: controller.signal,
        headers: {"Authorization": "Bearer " + key, "Accept": "application/json"}
      });
      if (!res.ok) throw new Error(res.status === 401 ? "Client key rejected." : "Router status unavailable (HTTP " + res.status + ").");
      const value = getRoutes(await res.json());
      if (active !== controller) return;
      snapshot = value;
      $("snapshot").textContent = "Observed " + time(snapshot.observed_at) + " · live snapshot";
      overview();
      accountCards();
      selectView(view);
      $("workspace").hidden = false;
      $("login").hidden = true;
      connection("Connected", "ready");
    } catch (e) {
      if (active === controller) lock(
        e instanceof Error && (e.message === "Client key rejected." || e.message.startsWith("Router status unavailable") || e.message.startsWith("Unexpected router")) ?
          e.message : "Could not reach a valid router status. Connect again.",
        "Disconnected"
      );
    } finally {
      clearTimeout(timer);
      if (active === controller) {
        active = null;
        $("connect-button").disabled = false;
        $("refresh").disabled = false;
      }
    }
  }

  $("connect").addEventListener("submit", (e) => {
    e.preventDefault();
    if (!trustedOrigin) { lock(originMessage); return; }
    if (active) return;
    key = $("key").value;
    $("key").value = "";
    update();
  });
  $("refresh").addEventListener("click", update);
  $("lock").addEventListener("click", () => lock());
  $("filter").addEventListener("input", () => snapshot && routes());
  for (const button of document.querySelectorAll("[data-view]")) {
    button.addEventListener("click", () => selectView(button.dataset.view));
  }
  addEventListener("pagehide", () => lock());
  document.addEventListener("visibilitychange", () => { if (document.hidden) lock(); });
  addEventListener("beforeinstallprompt", (e) => {
    e.preventDefault();
    installPrompt = e;
    $("install").hidden = false;
  });
  $("install").addEventListener("click", async () => {
    if (!installPrompt) return;
    const prompt = installPrompt;
    installPrompt = null;
    $("install").hidden = true;
    await prompt.prompt();
  });
})();
