//! Built-in single-file operator console served at `GET /`.
//!
//! Mirrors the shape of the Go `webui` package: one self-contained HTML
//! document, no build step, no external assets. It talks to the same JSON and
//! SSE endpoints the CLI and other clients use, so nothing here is privileged.

use axum::response::Html;

/// The embedded console document. Deliberately a raw string so it travels
/// with the binary and requires no asset pipeline.
pub const INDEX_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>Zenforge Console</title>
<style>
  :root {
    --bg: #0b0d10;
    --panel: #12161c;
    --panel-2: #171c24;
    --border: #232a34;
    --text: #e6ebf2;
    --muted: #8794a5;
    --accent: #4f8cff;
    --ok: #46c08a;
    --warn: #e0b341;
    --err: #ef5d6b;
    --mono: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  }
  * { box-sizing: border-box; }
  body {
    margin: 0; background: var(--bg); color: var(--text);
    font: 14px/1.5 system-ui, -apple-system, Segoe UI, Roboto, sans-serif;
  }
  header {
    display: flex; align-items: center; gap: 12px;
    padding: 14px 20px; border-bottom: 1px solid var(--border);
    background: linear-gradient(180deg, #141922, #0f1318);
    position: sticky; top: 0; z-index: 5;
  }
  header h1 { font-size: 15px; margin: 0; font-weight: 600; letter-spacing: .3px; }
  header .dot { width: 9px; height: 9px; border-radius: 50%; background: var(--muted); }
  header .dot.on { background: var(--ok); box-shadow: 0 0 10px var(--ok); }
  main {
    display: grid; grid-template-columns: 320px 1fr; gap: 16px; padding: 16px;
    max-width: 1400px; margin: 0 auto;
  }
  section {
    background: var(--panel); border: 1px solid var(--border); border-radius: 10px;
    padding: 14px; margin-bottom: 16px;
  }
  section h2 {
    font-size: 12px; text-transform: uppercase; letter-spacing: 1px;
    color: var(--muted); margin: 0 0 10px;
  }
  input, textarea, button {
    font: inherit; color: var(--text);
    background: var(--panel-2); border: 1px solid var(--border);
    border-radius: 7px; padding: 8px 10px;
  }
  textarea { width: 100%; resize: vertical; min-height: 64px; }
  input:focus, textarea:focus { outline: none; border-color: var(--accent); }
  button {
    cursor: pointer; background: var(--accent); border-color: var(--accent);
    color: #fff; font-weight: 600;
  }
  button.ghost { background: transparent; color: var(--text); border-color: var(--border); }
  button.ok { background: var(--ok); border-color: var(--ok); }
  button.err { background: var(--err); border-color: var(--err); }
  button:disabled { opacity: .5; cursor: not-allowed; }
  .row { display: flex; gap: 8px; }
  .row > input { flex: 1; }
  .list { display: flex; flex-direction: column; gap: 8px; max-height: 220px; overflow: auto; }
  .card { background: var(--panel-2); border: 1px solid var(--border); border-radius: 8px; padding: 10px; }
  .card .title { font-family: var(--mono); font-size: 12px; color: var(--accent); word-break: break-all; }
  .card .sub { color: var(--muted); font-size: 12px; margin-top: 2px; }
  .muted { color: var(--muted); }
  #stream {
    font-family: var(--mono); font-size: 12px; line-height: 1.55;
    background: #080a0d; border: 1px solid var(--border); border-radius: 8px;
    padding: 12px; height: 460px; overflow: auto; white-space: pre-wrap; word-break: break-word;
  }
  .ev { padding: 2px 0; border-bottom: 1px dashed #1a2029; }
  .ev .k { color: var(--accent); }
  .ev.done .k { color: var(--ok); }
  .ev.fail .k { color: var(--err); }
  .pill {
    display: inline-block; font-size: 11px; padding: 1px 7px; border-radius: 99px;
    background: #1f2630; color: var(--muted); margin-left: 6px;
  }
  @media (max-width: 860px) { main { grid-template-columns: 1fr; } }
</style>
</head>
<body>
<header>
  <span class="dot" id="live"></span>
  <h1>Zenforge Console</h1>
  <span class="muted" id="hint">embedded webui &middot; no external assets</span>
</header>
<main>
  <div>
    <section>
      <h2>Model Provider <span class="pill" id="modelPill">loading…</span></h2>
      <div class="row" style="margin-bottom:8px">
        <select id="modelPreset" style="flex:1">
          <option value="opencode">OpenCode Zen (DeepSeek)</option>
          <option value="openai">OpenAI</option>
          <option value="anthropic">Anthropic</option>
          <option value="fake">Fake Offline</option>
        </select>
      </div>
      <div class="row" style="margin-bottom:8px">
        <input id="modelBaseUrl" placeholder="Base URL" style="flex:1" />
      </div>
      <div class="row" style="margin-bottom:8px">
        <input id="modelId" placeholder="Model ID" style="flex:1" />
      </div>
      <div class="row" style="margin-bottom:8px">
        <input id="modelApiKey" type="password" placeholder="API Key (blank keeps current)" style="flex:1" autocomplete="off" />
      </div>
      <div class="row">
        <button id="saveModel">Save &amp; Apply</button>
      </div>
      <div class="card" id="modelState" style="margin-top:10px"></div>
    </section>

    <section>
      <h2>Start a run</h2>
      <textarea id="prompt" placeholder="Describe the task…"></textarea>
      <div class="row" style="margin-top:8px">
        <button id="start">Run</button>
        <button class="ghost" id="refreshRuns">Refresh runs</button>
      </div>
      <div class="list" id="runs" style="margin-top:10px"></div>
    </section>

    <section>
      <h2>Approvals</h2>
      <div class="list" id="approvals"></div>
    </section>

    <section>
      <h2>Jobs</h2>
      <div class="list" id="jobs"></div>
    </section>

    <section>
      <h2>Goals</h2>
      <div class="row">
        <input id="goalText" placeholder="Objective…" />
        <button id="addGoal">Add</button>
      </div>
      <div class="list" id="goals" style="margin-top:10px"></div>
    </section>

    <section>
      <h2>Schedules</h2>
      <div class="row">
        <input id="schedSpec" placeholder="every 1h" style="max-width:110px" />
        <input id="schedTask" placeholder="Task…" />
        <button id="addSched">Add</button>
      </div>
      <div class="list" id="schedules" style="margin-top:10px"></div>
    </section>

    <section>
      <h2>Memories</h2>
      <div class="row">
        <input id="memText" placeholder="Remember…" />
        <button id="addMem">Save</button>
      </div>
      <div class="row" style="margin-top:8px">
        <input id="memQuery" placeholder="Search…" />
        <button class="ghost" id="searchMem">Search</button>
      </div>
      <div class="list" id="memories" style="margin-top:10px"></div>
    </section>
  </div>

  <section>
    <h2>Live events <span class="pill" id="runId">no run selected</span></h2>
    <div id="stream"><span class="muted">Start or select a run to stream its events.</span></div>
  </section>
</main>

<script>
(() => {
  const $ = (id) => document.getElementById(id);
  const api = (path, opts) => fetch(path, opts);

  async function jget(path) {
    const r = await api(path);
    if (!r.ok) throw new Error((await r.json().catch(() => ({}))).error || r.statusText);
    return r.json();
  }
  async function jpost(path, body) {
    const r = await api(path, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(body),
    });
    const data = await r.json().catch(() => ({}));
    if (!r.ok) throw new Error(data.error || r.statusText);
    return data;
  }

  const card = (title, sub, actions) => {
    const el = document.createElement("div");
    el.className = "card";
    const t = document.createElement("div");
    t.className = "title"; t.textContent = title;
    el.appendChild(t);
    if (sub) { const s = document.createElement("div"); s.className = "sub"; s.textContent = sub; el.appendChild(s); }
    if (actions) { const row = document.createElement("div"); row.className = "row"; row.style.marginTop = "8px"; actions.forEach(a => row.appendChild(a)); el.appendChild(row); }
    return el;
  };

  const placeholder = (text) => {
    const d = document.createElement("div");
    d.className = "muted"; d.style.fontSize = "12px"; d.textContent = text;
    return d;
  };

  // ---- runs ------------------------------------------------------------
  const runs = new Map();
  async function refreshRuns() {
    const list = $("runs"); list.replaceChildren();
    if (runs.size === 0) list.appendChild(placeholder("No runs yet this session."));
    for (const [id, status] of runs) {
      const watch = document.createElement("button"); watch.className = "ghost"; watch.textContent = "Watch";
      watch.onclick = () => watchRun(id);
      const open = document.createElement("button"); open.className = "ghost"; open.textContent = "Status";
      open.onclick = () => jget("/runs/" + encodeURIComponent(id)).then(v => alert(JSON.stringify(v, null, 2))).catch(e => alert(e.message));
      list.appendChild(card(id, "tracked in this server process · " + status, [watch, open]));
    }
  }

  $("start").onclick = async () => {
    const prompt = $("prompt").value.trim();
    if (!prompt) return;
    try {
      const v = await jpost("/runs", { prompt });
      runs.set(v.run_id, "running");
      await refreshRuns();
      watchRun(v.run_id);
    } catch (e) { alert(e.message); }
  };
  $("refreshRuns").onclick = refreshRuns;

  // ---- SSE with Last-Event-ID resume -----------------------------------
  let source = null;
  let lastEventId = "0";
  function watchRun(runId) {
    if (source) source.close();
    $("runId").textContent = runId;
    const stream = $("stream");
    stream.replaceChildren();
    lastEventId = "0";
    // Passing the opaque `after=` query is not part of the contract; the
    // browser EventSource natively replays `Last-Event-ID` on reconnect, so
    // reconnects resume exactly where they left off.
    source = new EventSource("/runs/" + encodeURIComponent(runId) + "/events");
    $("live").classList.add("on");
    source.onmessage = (ev) => {
      if (ev.lastEventId) lastEventId = ev.lastEventId;
      renderFrame("message", ev);
    };
    [
      "run_started","run_resumed","model_request","model_response","model_delta",
      "tool_call","tool_result","run_completed","run_failed","run_cancelled",
      "run_forked","context_compacted",
    ].forEach((name) => source.addEventListener(name, (ev) => {
      if (ev.lastEventId) lastEventId = ev.lastEventId;
      renderFrame(name, ev);
      if (name === "run_completed") { runs.set(runId, "completed"); refreshRuns(); }
      if (name === "run_failed") { runs.set(runId, "failed"); refreshRuns(); refreshApprovals(); }
      if (name === "run_cancelled") { runs.set(runId, "cancelled"); refreshRuns(); }
    }));
    source.onerror = () => { $("live").classList.remove("on"); };
    source.onopen = () => { $("live").classList.add("on"); };
  }

  function renderFrame(kind, ev) {
    const stream = $("stream");
    const el = document.createElement("div");
    el.className = "ev" + (kind === "run_completed" ? " done" : kind === "run_failed" ? " fail" : "");
    const k = document.createElement("span"); k.className = "k"; k.textContent = kind;
    const id = document.createElement("span"); id.className = "pill"; id.textContent = "#" + (ev.lastEventId || "?");
    el.appendChild(k); el.appendChild(id);
    const body = document.createElement("div");
    body.textContent = ev.data;
    el.appendChild(body);
    stream.appendChild(el);
    stream.scrollTop = stream.scrollHeight;
  }

  // ---- approvals -------------------------------------------------------
  async function refreshApprovals() {
    const list = $("approvals"); list.replaceChildren();
    let data;
    try { data = await jget("/approvals"); } catch (e) { list.appendChild(placeholder(e.message)); return; }
    const items = data.approvals || [];
    if (items.length === 0) list.appendChild(placeholder("Nothing waiting."));
    for (const a of items) {
      const approve = document.createElement("button"); approve.className = "ok"; approve.textContent = "Approve";
      approve.onclick = () => jpost("/approvals/" + encodeURIComponent(a.id), { decision: "approved" }).then(refreshApprovals).catch(e => alert(e.message));
      const deny = document.createElement("button"); deny.className = "err"; deny.textContent = "Deny";
      deny.onclick = () => jpost("/approvals/" + encodeURIComponent(a.id), { decision: "denied", reason: "denied from webui" }).then(refreshApprovals).catch(e => alert(e.message));
      list.appendChild(card(a.id, (a.kind && a.kind.type ? a.kind.type : "request") + " · " + a.reason, [approve, deny]));
    }
  }

  // ---- jobs ------------------------------------------------------------
  async function refreshJobs() {
    const list = $("jobs"); list.replaceChildren();
    let data;
    try { data = await jget("/jobs"); } catch (e) { list.appendChild(placeholder(e.message)); return; }
    const items = data.jobs || [];
    if (items.length === 0) list.appendChild(placeholder("No jobs."));
    for (const j of items) {
      list.appendChild(card(j.id + " · " + j.status, j.name || "", null));
    }
  }

  // ---- goals -----------------------------------------------------------
  async function refreshGoals() {
    const list = $("goals"); list.replaceChildren();
    let data;
    try { data = await jget("/goals"); } catch (e) { list.appendChild(placeholder(e.message)); return; }
    const items = data.goals || [];
    if (items.length === 0) list.appendChild(placeholder("No goals."));
    for (const g of items) list.appendChild(card(g.id, g.objective || g.status || "", null));
  }
  $("addGoal").onclick = () => {
    const objective = $("goalText").value.trim();
    if (!objective) return;
    jpost("/goals", { objective }).then(() => { $("goalText").value = ""; refreshGoals(); }).catch(e => alert(e.message));
  };

  // ---- schedules -------------------------------------------------------
  async function refreshSchedules() {
    const list = $("schedules"); list.replaceChildren();
    let data;
    try { data = await jget("/schedules"); } catch (e) { list.appendChild(placeholder(e.message)); return; }
    const items = data.schedules || [];
    if (items.length === 0) list.appendChild(placeholder("No schedules."));
    for (const s of items) list.appendChild(card(s.id, (s.spec || "") + " · " + (s.task || ""), null));
  }
  $("addSched").onclick = () => {
    const spec = $("schedSpec").value.trim(), task = $("schedTask").value.trim();
    if (!spec || !task) return;
    jpost("/schedules", { spec, task }).then(() => { $("schedTask").value = ""; refreshSchedules(); }).catch(e => alert(e.message));
  };

  // ---- memories --------------------------------------------------------
  async function refreshMemories(query) {
    const list = $("memories"); list.replaceChildren();
    const q = query ? "?query=" + encodeURIComponent(query) : "";
    let data;
    try { data = await jget("/memories" + q); } catch (e) { list.appendChild(placeholder(e.message)); return; }
    const items = data.memories || [];
    if (items.length === 0) list.appendChild(placeholder("No memories."));
    for (const m of items) list.appendChild(card(m.id || "(memory)", m.text || "", null));
  }
  $("addMem").onclick = () => {
    const text = $("memText").value.trim();
    if (!text) return;
    jpost("/memories", { text }).then(() => { $("memText").value = ""; refreshMemories(); }).catch(e => alert(e.message));
  };
  $("searchMem").onclick = () => refreshMemories($("memQuery").value.trim());

  // ---- model provider --------------------------------------------------
  // Defaults each preset fills in; mirrors the server-side presets.
  const PRESETS = {
    opencode:  { baseUrl: "https://opencode.ai/zen/v1", model: "deepseek-v4.1-flash" },
    openai:    { baseUrl: "https://api.openai.com/v1",  model: "gpt-4o-mini" },
    anthropic: { baseUrl: "https://api.anthropic.com",  model: "claude-sonnet-4-5" },
    fake:      { baseUrl: "",                           model: "fake" },
  };
  function renderModel(v) {
    const pill = $("modelPill");
    pill.textContent = v.provider + (v.api_key_set ? " · key set" : " · no key");
    const box = $("modelState"); box.replaceChildren();
    box.appendChild(card(
      "active: " + v.provider,
      (v.base_url || "(built-in)") + " · " + (v.model || "-") + " · " +
      (v.api_key_set ? "api key set" : "api key unset"),
      null
    ));
  }

  async function refreshModel() {
    let v;
    try { v = await jget("/config/model"); }
    catch (e) { $("modelState").replaceChildren(placeholder(e.message)); return; }
    $("modelPreset").value = v.provider;
    $("modelBaseUrl").value = v.base_url || "";
    $("modelId").value = v.model || "";
    // Never populate the secret; the field stays blank to mean "unchanged".
    $("modelApiKey").value = "";
    $("modelApiKey").placeholder = v.api_key_set ? "API Key (set — blank keeps it)" : "API Key";
    renderModel(v);
  }

  $("modelPreset").onchange = () => {
    const p = PRESETS[$("modelPreset").value];
    if (!p) return;
    $("modelBaseUrl").value = p.baseUrl;
    $("modelId").value = p.model;
  };
  $("saveModel").onclick = async () => {
    const body = {
      provider: $("modelPreset").value,
      base_url: $("modelBaseUrl").value.trim(),
      model: $("modelId").value.trim(),
      api_key: $("modelApiKey").value.trim(),
    };
    const btn = $("saveModel");
    btn.disabled = true;
    try {
      const v = await jpost("/config/model", body);
      $("modelApiKey").value = "";
      renderModel(v);
    } catch (e) { alert(e.message); }
    finally { btn.disabled = false; }
  };

  // ---- boot ------------------------------------------------------------
  refreshRuns(); refreshApprovals(); refreshJobs(); refreshGoals();
  refreshSchedules(); refreshMemories(); refreshModel();
  setInterval(() => { refreshApprovals(); refreshJobs(); }, 4000);
})();
</script>
</body>
</html>
"##;

/// Serves the embedded console.
pub async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}
