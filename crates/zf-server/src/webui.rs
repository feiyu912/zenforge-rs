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
    --bg: #09090b;
    --sidebar: #111216;
    --surface: #14161c;
    --surface-2: #1a1d25;
    --hover: #1e212b;
    --border: #222530;
    --border-strong: #2f3444;
    --text: #eceef2;
    --text-2: #9aa1ae;
    --text-3: #636a78;
    --accent: #5b8cff;
    --accent-soft: rgba(91, 140, 255, 0.14);
    --ok: #3ecf8e;
    --warn: #e5b54c;
    --err: #f1606e;
    --mono: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
    --sans: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, "PingFang SC", "Hiragino Sans GB", sans-serif;
  }
  * { box-sizing: border-box; }
  html, body { height: 100%; margin: 0; background: var(--bg); color: var(--text); font: 14px/1.6 var(--sans); -webkit-font-smoothing: antialiased; }
  button, input, select, textarea { font: inherit; color: inherit; }
  button { cursor: pointer; border: none; background: transparent; }

  .app { display: flex; height: 100dvh; overflow: hidden; }

  /* Left Sidebar */
  aside.sidebar {
    width: 260px; flex-shrink: 0; background: var(--sidebar);
    border-right: 1px solid var(--border);
    display: flex; flex-direction: column; padding: 12px 10px;
  }
  .new-btn {
    display: flex; align-items: center; gap: 8px; width: 100%;
    padding: 9px 12px; border-radius: 10px;
    background: var(--surface); border: 1px solid var(--border-strong);
    color: var(--text); font-weight: 500; font-size: 13px;
    transition: background .15s, border-color .15s;
  }
  .new-btn:hover { background: var(--hover); border-color: #3b4254; }
  .nav-group { margin-top: 10px; display: flex; flex-direction: column; gap: 2px; }
  .nav-item {
    display: flex; align-items: center; justify-content: space-between;
    padding: 7px 10px; border-radius: 8px; color: var(--text-2); font-size: 13px;
    transition: background .12s, color .12s;
  }
  .nav-item:hover, .nav-item.active { background: var(--hover); color: var(--text); }
  .nav-item .left { display: flex; align-items: center; gap: 9px; }
  .badge {
    font-size: 11px; padding: 1px 6px; border-radius: 99px;
    background: var(--accent-soft); color: var(--accent); font-weight: 600;
  }
  .badge.warn { background: rgba(229, 181, 76, 0.18); color: var(--warn); }
  .section-label {
    font-size: 11px; font-weight: 600; color: var(--text-3);
    padding: 14px 10px 6px; letter-spacing: .3px;
  }
  .run-list { flex: 1; overflow-y: auto; display: flex; flex-direction: column; gap: 2px; }
  .run-item {
    display: flex; align-items: center; gap: 8px; width: 100%; text-align: left;
    padding: 8px 10px; border-radius: 8px; color: var(--text-2); font-size: 13px;
    transition: background .12s, color .12s;
  }
  .run-item:hover { background: var(--hover); color: var(--text); }
  .run-item.active { background: var(--surface-2); color: var(--text); }
  .run-item .label { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .run-item .time { font-size: 11px; color: var(--text-3); flex-shrink: 0; }
  .status-dot { width: 7px; height: 7px; border-radius: 50%; flex-shrink: 0; background: var(--text-3); }
  .status-dot.running { background: var(--accent); box-shadow: 0 0 8px var(--accent); }
  .status-dot.completed { background: var(--ok); }
  .status-dot.failed { background: var(--err); }

  .sidebar-footer {
    border-top: 1px solid var(--border); padding-top: 10px; margin-top: 8px;
    display: flex; flex-direction: column; gap: 4px;
  }

  /* Main Conversation Stage */
  .stage { flex: 1; display: flex; flex-direction: column; min-width: 0; background: var(--bg); position: relative; }
  header.topbar {
    height: 46px; flex-shrink: 0; display: flex; align-items: center; justify-content: space-between;
    padding: 0 18px; border-bottom: 1px solid var(--border); background: #0c0d11;
  }
  .crumb { display: flex; align-items: center; gap: 8px; font-size: 13px; color: var(--text-2); min-width: 0; }
  .crumb strong { color: var(--text); font-weight: 500; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .topbar-right { display: flex; align-items: center; gap: 10px; }
  .live-pill {
    display: inline-flex; align-items: center; gap: 6px; font-size: 11px; color: var(--text-2);
    padding: 3px 9px; border-radius: 99px; background: var(--surface); border: 1px solid var(--border);
  }
  .live-dot { width: 7px; height: 7px; border-radius: 50%; background: var(--text-3); }
  .live-dot.on { background: var(--ok); box-shadow: 0 0 8px var(--ok); }
  .icon-btn {
    width: 30px; height: 30px; border-radius: 7px; display: inline-flex; align-items: center; justify-content: center;
    color: var(--text-2); transition: background .12s, color .12s;
  }
  .icon-btn:hover, .icon-btn.active { background: var(--hover); color: var(--text); }

  /* Thread */
  .thread-wrap { flex: 1; overflow-y: auto; padding: 28px 20px 18px; scroll-behavior: smooth; }
  .thread { max-width: 780px; margin: 0 auto; display: flex; flex-direction: column; gap: 22px; }
  .empty-state {
    margin: 12vh auto 0; max-width: 560px; text-align: center;
  }
  .empty-state h2 { font-size: 22px; font-weight: 600; margin: 0 0 8px; letter-spacing: -.3px; }
  .empty-state p { color: var(--text-2); margin: 0 0 22px; font-size: 14px; }
  .chips { display: flex; flex-wrap: wrap; justify-content: center; gap: 8px; }
  .chip {
    padding: 8px 13px; border-radius: 99px; font-size: 12.5px; color: var(--text-2);
    background: var(--surface); border: 1px solid var(--border);
    transition: border-color .15s, color .15s, background .15s;
  }
  .chip:hover { border-color: var(--border-strong); color: var(--text); background: var(--surface-2); }

  .msg-user {
    align-self: flex-end; max-width: 82%;
    background: var(--surface-2); border: 1px solid var(--border-strong);
    padding: 10px 15px; border-radius: 16px 16px 4px 16px;
    white-space: pre-wrap; word-break: break-word;
  }
  .msg-assistant { display: flex; flex-direction: column; gap: 10px; }
  details.trace {
    border-left: 2px solid var(--border-strong); padding-left: 12px; color: var(--text-2); font-size: 12.5px;
  }
  details.trace summary {
    cursor: pointer; list-style: none; display: inline-flex; align-items: center; gap: 6px;
    color: var(--text-3); user-select: none;
  }
  details.trace summary::-webkit-details-marker { display: none; }
  details.trace summary:hover { color: var(--text-2); }
  .trace-list { margin-top: 8px; display: flex; flex-direction: column; gap: 6px; }
  .trace-item {
    font-family: var(--mono); font-size: 11.5px; padding: 7px 10px; border-radius: 8px;
    background: var(--surface); border: 1px solid var(--border);
    white-space: pre-wrap; word-break: break-word; color: var(--text-2);
  }
  .trace-item .tag { color: var(--accent); font-weight: 600; margin-right: 6px; }
  .trace-item.err .tag { color: var(--err); }
  .trace-item.ok .tag { color: var(--ok); }

  .md { color: var(--text); font-size: 14.5px; line-height: 1.7; word-break: break-word; }
  .md p { margin: 0 0 10px; }
  .md p:last-child { margin-bottom: 0; }
  .md h1, .md h2, .md h3 { margin: 14px 0 8px; font-weight: 600; line-height: 1.35; }
  .md h1 { font-size: 18px; } .md h2 { font-size: 16px; } .md h3 { font-size: 14.5px; }
  .md ul, .md ol { margin: 6px 0 10px; padding-left: 22px; }
  .md li { margin: 3px 0; }
  .md code.inline {
    font-family: var(--mono); font-size: 12.5px; padding: 1px 6px; border-radius: 5px;
    background: var(--surface-2); border: 1px solid var(--border); color: #c7d4ff;
  }
  .code-block {
    margin: 10px 0; border-radius: 10px; overflow: hidden;
    border: 1px solid var(--border); background: #0d0f14;
  }
  .code-head {
    display: flex; justify-content: space-between; align-items: center;
    padding: 6px 12px; background: #13161e; border-bottom: 1px solid var(--border);
    font-family: var(--mono); font-size: 11.5px; color: var(--text-3);
  }
  .code-head button { font-size: 11px; color: var(--text-2); padding: 2px 7px; border-radius: 5px; }
  .code-head button:hover { background: var(--hover); color: var(--text); }
  .code-block pre {
    margin: 0; padding: 12px 14px; overflow-x: auto;
    font-family: var(--mono); font-size: 12.5px; line-height: 1.55; color: #dbe2f0;
  }
  .msg-actions { display: flex; align-items: center; gap: 10px; color: var(--text-3); font-size: 12px; }
  .msg-actions button { color: var(--text-3); padding: 3px 6px; border-radius: 6px; font-size: 12px; }
  .msg-actions button:hover { background: var(--hover); color: var(--text); }

  .approval-banner {
    background: rgba(229, 181, 76, 0.08); border: 1px solid rgba(229, 181, 76, 0.35);
    border-radius: 12px; padding: 12px 14px; display: flex; flex-direction: column; gap: 8px;
  }
  .approval-banner .title { font-weight: 600; color: var(--warn); font-size: 13px; }
  .approval-banner .summary { font-family: var(--mono); font-size: 12px; color: var(--text); }
  .btn-row { display: flex; gap: 8px; flex-wrap: wrap; }
  .btn {
    padding: 6px 12px; border-radius: 8px; font-size: 12.5px; font-weight: 500;
    background: var(--surface-2); border: 1px solid var(--border-strong); color: var(--text);
  }
  .btn:hover { background: var(--hover); }
  .btn.primary { background: var(--accent); border-color: var(--accent); color: #fff; }
  .btn.primary:hover { filter: brightness(1.08); }
  .btn.ok { background: rgba(62, 207, 142, 0.16); border-color: rgba(62, 207, 142, 0.45); color: var(--ok); }
  .btn.err { background: rgba(241, 96, 110, 0.14); border-color: rgba(241, 96, 110, 0.45); color: var(--err); }

  /* Floating Composer */
  .composer-wrap { padding: 8px 20px 18px; flex-shrink: 0; }
  .composer {
    max-width: 780px; margin: 0 auto;
    background: linear-gradient(180deg, #13151c, #101218);
    border: 1px solid var(--border-strong); border-radius: 16px;
    padding: 12px 14px 10px;
    box-shadow: 0 8px 30px rgba(0, 0, 0, 0.45);
    transition: border-color .15s, box-shadow .15s;
  }
  .composer:focus-within {
    border-color: #46506b;
    box-shadow: 0 8px 32px rgba(91, 140, 255, 0.12);
  }
  .composer textarea {
    width: 100%; border: none; background: transparent; resize: none; outline: none;
    color: var(--text); font-size: 14.5px; line-height: 1.55; max-height: 200px; min-height: 26px;
  }
  .composer textarea::placeholder { color: var(--text-3); }
  .composer-bar {
    display: flex; align-items: center; justify-content: space-between; margin-top: 8px;
  }
  .model-pill {
    display: inline-flex; align-items: center; gap: 6px;
    padding: 5px 10px; border-radius: 99px; font-size: 12.5px; color: var(--text-2);
    background: var(--surface-2); border: 1px solid var(--border);
    transition: border-color .12s, color .12s;
  }
  .model-pill:hover { border-color: var(--border-strong); color: var(--text); }
  .model-pill .spark { color: var(--accent); }
  .send-btn {
    width: 32px; height: 32px; border-radius: 50%;
    background: #eceef2; color: #09090b;
    display: inline-flex; align-items: center; justify-content: center;
    transition: transform .1s, opacity .15s;
  }
  .send-btn:hover { transform: scale(1.04); }
  .send-btn:disabled { opacity: .35; cursor: not-allowed; transform: none; }
  .stop-btn {
    padding: 5px 12px; border-radius: 99px; font-size: 12px; font-weight: 600;
    background: rgba(241, 96, 110, 0.18); color: var(--err); border: 1px solid rgba(241, 96, 110, 0.45);
  }

  /* Right Inspector Drawer */
  aside.drawer {
    width: 340px; flex-shrink: 0; background: var(--sidebar);
    border-left: 1px solid var(--border);
    display: none; flex-direction: column;
  }
  aside.drawer.open { display: flex; }
  .drawer-tabs {
    display: flex; gap: 4px; padding: 10px 10px 8px; border-bottom: 1px solid var(--border);
    overflow-x: auto;
  }
  .tab-btn {
    padding: 5px 9px; border-radius: 7px; font-size: 12px; color: var(--text-2); white-space: nowrap;
  }
  .tab-btn:hover { background: var(--hover); color: var(--text); }
  .tab-btn.active { background: var(--surface-2); color: var(--text); font-weight: 500; }
  .drawer-body { flex: 1; overflow-y: auto; padding: 12px; display: flex; flex-direction: column; gap: 10px; }
  .card {
    background: var(--surface); border: 1px solid var(--border); border-radius: 10px; padding: 10px 12px;
  }
  .card .title { font-family: var(--mono); font-size: 12px; color: var(--accent); word-break: break-all; }
  .card .sub { font-size: 12px; color: var(--text-2); margin-top: 3px; word-break: break-word; }
  .field {
    width: 100%; background: var(--surface-2); border: 1px solid var(--border);
    border-radius: 8px; padding: 7px 10px; font-size: 13px; outline: none;
  }
  .field:focus { border-color: var(--accent); }
  .stack { display: flex; flex-direction: column; gap: 8px; }

  /* Settings Modal */
  dialog.modal {
    background: var(--sidebar); color: var(--text);
    border: 1px solid var(--border-strong); border-radius: 14px;
    padding: 0; width: min(460px, 92vw);
    box-shadow: 0 24px 60px rgba(0, 0, 0, 0.7);
  }
  dialog.modal::backdrop { background: rgba(0, 0, 0, 0.65); backdrop-filter: blur(4px); }
  .modal-head {
    display: flex; justify-content: space-between; align-items: center;
    padding: 14px 18px; border-bottom: 1px solid var(--border);
  }
  .modal-head h3 { margin: 0; font-size: 15px; font-weight: 600; }
  .modal-body { padding: 16px 18px; display: flex; flex-direction: column; gap: 12px; }
  .modal-body label { display: flex; flex-direction: column; gap: 5px; font-size: 12px; color: var(--text-2); }
  .modal-foot {
    padding: 12px 18px; border-top: 1px solid var(--border);
    display: flex; align-items: center; justify-content: space-between; gap: 10px;
  }
  .muted { color: var(--text-3); font-size: 12px; }

  @media (max-width: 900px) {
    aside.sidebar { width: 210px; }
    aside.drawer { position: fixed; right: 0; top: 46px; bottom: 0; z-index: 20; }
  }
</style>
</head>
<body>
<div class="app">
  <aside class="sidebar">
    <button class="new-btn" id="newChat">+ New Conversation</button>
    <div class="nav-group">
      <button class="nav-item" data-drawer="approvals">
        <span class="left">&#9888; Approvals</span>
        <span class="badge warn" id="approvalCount" style="display:none">0</span>
      </button>
      <button class="nav-item" data-drawer="jobs">
        <span class="left">&#9776; Jobs &amp; Schedules</span>
      </button>
      <button class="nav-item" data-drawer="goals">
        <span class="left">&#9733; Goals &amp; Memory</span>
      </button>
    </div>

    <div class="section-label">Conversations</div>
    <div class="run-list" id="runList"></div>

    <div class="sidebar-footer">
      <button class="nav-item" id="openSettings">
        <span class="left">&#9881; Model Provider</span>
        <span class="badge" id="sidebarProvider">fake</span>
      </button>
    </div>
  </aside>

  <section class="stage">
    <header class="topbar">
      <div class="crumb">
        <span>zenforge-rs</span>
        <span>/</span>
        <strong id="activeTitle">Zenforge Console</strong>
      </div>
      <div class="topbar-right">
        <span class="live-pill"><span class="live-dot" id="liveDot"></span><span id="liveLabel">Idle</span></span>
        <button class="icon-btn" id="toggleDrawer" title="Toggle Inspector">&#9783;</button>
      </div>
    </header>

    <div class="thread-wrap" id="threadWrap">
      <div class="thread" id="thread"></div>
    </div>

    <div class="composer-wrap">
      <div class="composer">
        <textarea id="prompt" rows="1" placeholder="Ask anything... (Enter to send, Shift+Enter for newline)"></textarea>
        <div class="composer-bar">
          <button class="model-pill" id="modelPill" title="Configure Model Provider">
            <span class="spark">&#10022;</span>
            <span id="modelPillText">fake</span>
            <span>&#9662;</span>
          </button>
          <div style="display:flex;align-items:center;gap:8px">
            <button class="stop-btn" id="stopBtn" style="display:none">Stop</button>
            <button class="send-btn" id="sendBtn" title="Send">&#8593;</button>
          </div>
        </div>
      </div>
    </div>
  </section>

  <aside class="drawer" id="drawer">
    <div class="drawer-tabs">
      <button class="tab-btn active" data-tab="approvals">Approvals</button>
      <button class="tab-btn" data-tab="jobs">Jobs</button>
      <button class="tab-btn" data-tab="goals">Goals</button>
      <button class="tab-btn" data-tab="schedules">Schedules</button>
      <button class="tab-btn" data-tab="memories">Memories</button>
    </div>
    <div class="drawer-body" id="drawerBody"></div>
  </aside>
</div>

<dialog class="modal" id="settingsModal">
  <div class="modal-head">
    <h3>Model Provider</h3>
    <button class="icon-btn" id="closeSettings">&times;</button>
  </div>
  <div class="modal-body">
    <label>Preset
      <select class="field" id="cfgProvider">
        <option value="opencode">OpenCode Zen (DeepSeek)</option>
        <option value="openai">OpenAI</option>
        <option value="anthropic">Anthropic</option>
        <option value="fake">Fake Offline</option>
      </select>
    </label>
    <label>Base URL
      <input class="field" id="cfgBaseUrl" placeholder="https://opencode.ai/zen/v1" />
    </label>
    <label>Model ID
      <input class="field" id="cfgModel" placeholder="deepseek-v4.1-flash" />
    </label>
    <label>API Key
      <input class="field" id="cfgApiKey" type="password" placeholder="Leave blank to keep existing (or public)" />
    </label>
  </div>
  <div class="modal-foot">
    <span class="muted" id="cfgStatus">Loading...</span>
    <div class="btn-row">
      <button class="btn" id="cancelSettings">Cancel</button>
      <button class="btn primary" id="saveModel">Save &amp; Apply</button>
    </div>
  </div>
</dialog>

<script>
const $ = (id) => document.getElementById(id);
const PRESETS = {
  opencode: { base_url: 'https://opencode.ai/zen/v1', model: 'deepseek-v4.1-flash' },
  openai: { base_url: 'https://api.openai.com/v1', model: 'gpt-4o-mini' },
  anthropic: { base_url: 'https://api.anthropic.com', model: 'claude-sonnet-4-5' },
  fake: { base_url: '', model: 'fake' },
};

let runs = [];
let activeRunId = null;
let activeTab = 'approvals';
let sse = null;
let approvalsCache = [];

function esc(s) {
  return String(s ?? '').replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
}

function renderMarkdown(raw) {
  const blocks = [];
  const text = String(raw || '').replace(/```([\w-]*)\n([\s\S]*?)```/g, (_, lang, code) => {
    const idx = blocks.length;
    blocks.push(`<div class="code-block"><div class="code-head"><span>${esc(lang || 'text')}</span><button data-copy="${idx}">Copy</button></div><pre><code>${esc(code.replace(/\n$/, ''))}</code></pre></div>`);
    return `@@BLOCK_${idx}@@`;
  });
  let html = esc(text)
    .replace(/^### (.+)$/gm, '<h3>$1</h3>')
    .replace(/^## (.+)$/gm, '<h2>$1</h2>')
    .replace(/^# (.+)$/gm, '<h1>$1</h1>')
    .replace(/\*\*(.+?)\*\*/g, '<strong>$1</strong>')
    .replace(/`([^`\n]+)`/g, '<code class="inline">$1</code>')
    .replace(/^\s*[-*] (.+)$/gm, '<li>$1</li>');
  html = html.replace(/(<li>.*<\/li>\n?)+/g, (m) => `<ul>${m}</ul>`);
  html = html.split(/\n{2,}/).map((p) => {
    const t = p.trim();
    if (!t || t.startsWith('<h') || t.startsWith('<ul') || t.startsWith('@@BLOCK_')) return t;
    return `<p>${t.replace(/\n/g, '<br>')}</p>`;
  }).join('');
  blocks.forEach((b, i) => { html = html.replace(`@@BLOCK_${i}@@`, b); });
  return html;
}

async function api(path, opts) {
  const r = await fetch(path, opts);
  const txt = await r.text();
  let data = null;
  try { data = JSON.parse(txt); } catch { data = { raw: txt }; }
  if (!r.ok) throw new Error(data?.error || `${r.status} ${r.statusText}`);
  return data;
}

function activeRun() { return runs.find((r) => r.id === activeRunId) || null; }

function renderSidebar() {
  const el = $('runList');
  if (!runs.length) {
    el.innerHTML = '<div class="muted" style="padding:8px 10px">No conversations yet</div>';
    return;
  }
  el.innerHTML = runs.map((r) => `
    <button class="run-item ${r.id === activeRunId ? 'active' : ''}" data-run="${esc(r.id)}">
      <span class="status-dot ${esc(r.status)}"></span>
      <span class="label">${esc(r.title || r.id)}</span>
      <span class="time">${esc(r.time || '')}</span>
    </button>
  `).join('');
  el.querySelectorAll('.run-item').forEach((btn) => {
    btn.onclick = () => selectRun(btn.dataset.run);
  });
}

function renderThread() {
  const el = $('thread');
  const run = activeRun();
  if (!run) {
    $('activeTitle').textContent = 'Zenforge Console';
    $('stopBtn').style.display = 'none';
    el.innerHTML = `
      <div class="empty-state">
        <h2>What can I help you build?</h2>
        <p>Connected to your local Rust agent runtime with AST policy, sandbox, and live SSE streaming.</p>
        <div class="chips">
          <button class="chip" data-sample="Inspect the current workspace and summarize key files">Inspect workspace</button>
          <button class="chip" data-sample="List available tools and explain how sandbox policy works">Explain tools &amp; sandbox</button>
          <button class="chip" data-sample="Check git status and review recent changes">Review recent changes</button>
        </div>
      </div>`;
    el.querySelectorAll('.chip').forEach((c) => {
      c.onclick = () => { $('prompt').value = c.dataset.sample; startRun(); };
    });
    return;
  }

  $('activeTitle').textContent = run.title || run.id;
  $('stopBtn').style.display = run.status === 'running' ? '' : 'none';

  const approvalHtml = approvalsCache.map((a) => `
    <div class="approval-banner">
      <div class="title">Approval required &middot; ${esc(a.kind)}</div>
      <div class="summary">${esc(a.summary || a.id)}</div>
      <div class="btn-row">
        <button class="btn ok" data-approve="${esc(a.id)}" data-dec="approved">Approve</button>
        <button class="btn" data-approve="${esc(a.id)}" data-dec="approved_for_session">Approve Session</button>
        <button class="btn err" data-approve="${esc(a.id)}" data-dec="denied">Deny</button>
      </div>
    </div>`).join('');

  el.innerHTML = run.turns.map((turn, idx) => {
    const isLast = idx === run.turns.length - 1;
    const traceHtml = turn.events.length ? `
      <details class="trace" ${turn.status === 'running' ? 'open' : ''}>
        <summary>Worked &middot; ${turn.events.length} events &rsaquo;</summary>
        <div class="trace-list">
          ${turn.events.map((ev) => {
            const cls = ev.type === 'run_failed' || ev.type === 'run_cancelled' ? 'err' : ev.type === 'run_completed' ? 'ok' : '';
            return `<div class="trace-item ${cls}"><span class="tag">#${ev.seq} ${esc(ev.type)}</span>${esc(ev.summary)}</div>`;
          }).join('')}
        </div>
      </details>` : '';
    const bodyContent = turn.content || (turn.error ? `**Error:** ${turn.error}` : (turn.status === 'running' ? '_Thinking..._' : ''));
    return `
      <div class="msg-user">${esc(turn.prompt)}</div>
      <div class="msg-assistant">
        ${traceHtml}
        ${isLast ? approvalHtml : ''}
        <div class="md">${renderMarkdown(bodyContent)}</div>
        ${turn.status !== 'running' ? `<div class="msg-actions"><button data-copy-turn="${idx}">Copy</button><span>${esc(turn.status)}</span></div>` : ''}
      </div>`;
  }).join('');

  el.querySelectorAll('[data-approve]').forEach((b) => {
    b.onclick = () => resolveApproval(b.dataset.approve, b.dataset.dec);
  });
  el.querySelectorAll('[data-copy]').forEach((b) => {
    b.onclick = () => {
      const pre = b.closest('.code-block')?.querySelector('pre');
      if (pre) navigator.clipboard?.writeText(pre.textContent || '');
      b.textContent = 'Copied'; setTimeout(() => { b.textContent = 'Copy'; }, 1200);
    };
  });
  el.querySelectorAll('[data-copy-turn]').forEach((b) => {
    b.onclick = () => {
      const t = run.turns[Number(b.dataset.copyTurn)];
      if (t) navigator.clipboard?.writeText(t.content || '');
      b.textContent = 'Copied'; setTimeout(() => { b.textContent = 'Copy'; }, 1200);
    };
  });
  $('threadWrap').scrollTop = $('threadWrap').scrollHeight;
}

function summarizeEvent(rec) {
  switch (rec.type) {
    case 'tool_call': return `${rec.name}(${JSON.stringify(rec.args || {})})`;
    case 'tool_result': return `${rec.call_id}: ${(rec.output || '').slice(0, 260)}`;
    case 'model_response': return rec.tool_calls?.length ? `${rec.tool_calls.length} tool call(s)` : (rec.content || '').slice(0, 180);
    case 'run_completed': return 'completed';
    case 'run_failed': return rec.error || 'failed';
    case 'run_cancelled': return 'cancelled';
    default: return rec.prompt ? rec.prompt.slice(0, 140) : '';
  }
}

function subscribeRun(run, turn, afterSeq) {
  if (sse) { sse.close(); sse = null; }
  $('liveDot').classList.add('on');
  $('liveLabel').textContent = 'Streaming';
  const query = afterSeq !== null && afterSeq !== undefined ? `?after_seq=${encodeURIComponent(afterSeq)}` : '';
  sse = new EventSource(`/runs/${encodeURIComponent(run.id)}/events${query}`);
  const onEvent = (ev) => {
    try {
      const rec = JSON.parse(ev.data);
      if (typeof rec.seq === 'number' && rec.seq > run.lastSeq) run.lastSeq = rec.seq;
      if (rec.type === 'model_delta' && typeof rec.content === 'string') {
        turn.content = (turn.content || '') + rec.content;
        renderThread();
        return;
      }
      if (!turn.events.some((e) => e.seq === rec.seq)) {
        turn.events.push({ seq: rec.seq, type: rec.type, summary: summarizeEvent(rec) });
      }
      if (rec.type === 'run_completed') {
        turn.status = 'completed';
        run.status = 'completed';
        turn.content = rec.content || turn.content;
        finishStream();
      } else if (rec.type === 'run_failed' || rec.type === 'run_cancelled') {
        turn.status = 'failed';
        run.status = 'failed';
        turn.error = rec.error || rec.type;
        finishStream();
      }
      renderSidebar();
      renderThread();
    } catch {}
  };
  ['run_started','run_resumed','run_forked','model_request','model_delta','model_response','tool_call','tool_result','context_compacted','run_completed','run_failed','run_cancelled']
    .forEach((t) => sse.addEventListener(t, onEvent));
  sse.onerror = () => {
    if (turn.status !== 'running') finishStream();
  };
}

function finishStream() {
  if (sse) { sse.close(); sse = null; }
  $('liveDot').classList.remove('on');
  $('liveLabel').textContent = 'Idle';
  refreshDrawer();
}

function selectRun(id) {
  activeRunId = id;
  renderSidebar();
  renderThread();
  const run = activeRun();
  const lastTurn = run?.turns?.[run.turns.length - 1];
  if (run && lastTurn && (lastTurn.status === 'running' || !lastTurn.events.length)) {
    subscribeRun(run, lastTurn, null);
  }
}

async function startRun() {
  const input = $('prompt');
  const prompt = input.value.trim();
  if (!prompt) return;
  input.value = '';
  input.style.height = 'auto';
  const existing = activeRun();
  const newTurn = { prompt, content: '', error: '', status: 'running', events: [] };
  try {
    if (existing) {
      const afterSeq = existing.lastSeq >= 0 ? existing.lastSeq : null;
      existing.status = 'running';
      existing.turns.push(newTurn);
      renderSidebar();
      renderThread();
      await api(`/runs/${encodeURIComponent(existing.id)}/messages`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ prompt }),
      });
      subscribeRun(existing, newTurn, afterSeq);
    } else {
      const res = await api('/runs', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ prompt }),
      });
      const run = {
        id: res.run_id, title: prompt.slice(0, 36),
        status: 'running', lastSeq: -1, turns: [newTurn],
        time: new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }),
      };
      runs.unshift(run);
      activeRunId = run.id;
      renderSidebar();
      renderThread();
      subscribeRun(run, newTurn, null);
    }
  } catch (e) {
    newTurn.status = 'failed';
    newTurn.error = e.message;
    if (existing) existing.status = 'failed';
    renderSidebar();
    renderThread();
  }
}

async function cancelActiveRun() {
  const run = activeRun();
  if (!run) return;
  try { await api(`/runs/${encodeURIComponent(run.id)}/cancel`, { method: 'POST' }); } catch {}
}

async function resolveApproval(id, decision) {
  const body = decision === 'denied' ? { decision: 'denied', reason: 'operator denied in console' } : { decision };
  await api(`/approvals/${encodeURIComponent(id)}`, {
    method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body),
  });
  await refreshApprovals();
  renderThread();
  if (activeTab === 'approvals') renderDrawer();
}

async function refreshApprovals() {
  try {
    const data = await api('/approvals');
    approvalsCache = data.approvals || [];
    const b = $('approvalCount');
    b.textContent = String(approvalsCache.length);
    b.style.display = approvalsCache.length ? '' : 'none';
  } catch {}
}

async function loadModelConfig() {
  try {
    const cfg = await api('/config/model');
    $('cfgProvider').value = cfg.provider || 'fake';
    $('cfgBaseUrl').value = cfg.base_url || '';
    $('cfgModel').value = cfg.model || '';
    $('cfgApiKey').value = '';
    $('cfgStatus').textContent = `${cfg.provider} · ${cfg.model || 'default'} (${cfg.api_key_set ? 'key set' : 'no key'})`;
    $('sidebarProvider').textContent = cfg.provider;
    $('modelPillText').textContent = `${cfg.provider} · ${cfg.model || 'default'}`;
  } catch (e) {
    $('cfgStatus').textContent = `Error: ${e.message}`;
  }
}

async function saveModelConfig() {
  const payload = {
    provider: $('cfgProvider').value,
    base_url: $('cfgBaseUrl').value.trim() || null,
    model: $('cfgModel').value.trim() || null,
    api_key: $('cfgApiKey').value.trim() || null,
  };
  $('cfgStatus').textContent = 'Applying...';
  try {
    const cfg = await api('/config/model', {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(payload),
    });
    $('cfgApiKey').value = '';
    $('cfgStatus').textContent = `Active: ${cfg.provider} · ${cfg.model}`;
    $('sidebarProvider').textContent = cfg.provider;
    $('modelPillText').textContent = `${cfg.provider} · ${cfg.model}`;
    setTimeout(() => $('settingsModal').close(), 350);
  } catch (e) {
    $('cfgStatus').textContent = `Error: ${e.message}`;
  }
}

async function renderDrawer() {
  const body = $('drawerBody');
  try {
    if (activeTab === 'approvals') {
      await refreshApprovals();
      body.innerHTML = approvalsCache.length ? approvalsCache.map((a) => `
        <div class="card">
          <div class="title">${esc(a.kind)} &middot; ${esc(a.id)}</div>
          <div class="sub">${esc(a.summary || '')}</div>
          <div class="btn-row" style="margin-top:8px">
            <button class="btn ok" data-a="${esc(a.id)}" data-d="approved">Approve</button>
            <button class="btn err" data-a="${esc(a.id)}" data-d="denied">Deny</button>
          </div>
        </div>`).join('') : '<div class="muted">No pending approvals</div>';
      body.querySelectorAll('[data-a]').forEach((b) => { b.onclick = () => resolveApproval(b.dataset.a, b.dataset.d); });
    } else if (activeTab === 'jobs') {
      const d = await api('/jobs');
      const list = d.jobs || [];
      body.innerHTML = list.length ? list.map((j) => `<div class="card"><div class="title">${esc(j.id)}</div><div class="sub">${esc(j.status)}</div></div>`).join('') : '<div class="muted">No background jobs</div>';
    } else if (activeTab === 'goals') {
      const d = await api('/goals');
      const list = d.goals || [];
      body.innerHTML = `
        <div class="stack">
          <input class="field" id="goalTitle" placeholder="New goal title..." />
          <button class="btn primary" id="addGoal">Add Goal</button>
        </div>
        ${list.map((g) => `<div class="card"><div class="title">${esc(g.title)}</div><div class="sub">${esc(g.status)} &middot; ${esc(g.id)}</div></div>`).join('') || '<div class="muted">No goals yet</div>'}`;
      $('addGoal').onclick = async () => {
        const title = $('goalTitle').value.trim(); if (!title) return;
        await api('/goals', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ title }) });
        renderDrawer();
      };
    } else if (activeTab === 'schedules') {
      const d = await api('/schedules');
      const list = d.schedules || [];
      body.innerHTML = list.length ? list.map((s) => `<div class="card"><div class="title">${esc(s.name || s.id)}</div><div class="sub">${esc(s.spec || s.cron || '')}</div></div>`).join('') : '<div class="muted">No schedules</div>';
    } else if (activeTab === 'memories') {
      const d = await api('/memories');
      const list = d.memories || [];
      body.innerHTML = `
        <div class="stack">
          <input class="field" id="memText" placeholder="Store a memory note..." />
          <button class="btn primary" id="addMem">Save Memory</button>
        </div>
        ${list.map((m) => `<div class="card"><div class="title">${esc(m.id || m.scope || 'memory')}</div><div class="sub">${esc(m.content || m.text || '')}</div></div>`).join('') || '<div class="muted">No memories yet</div>'}`;
      $('addMem').onclick = async () => {
        const text = $('memText').value.trim(); if (!text) return;
        await api('/memories', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ text, scope: 'user' }) });
        renderDrawer();
      };
    }
  } catch (e) {
    body.innerHTML = `<div class="muted">${esc(e.message)}</div>`;
  }
}

function refreshDrawer() { if ($('drawer').classList.contains('open')) renderDrawer(); }

function openDrawerTab(tab) {
  activeTab = tab;
  $('drawer').classList.add('open');
  $('toggleDrawer').classList.add('active');
  document.querySelectorAll('.tab-btn').forEach((b) => b.classList.toggle('active', b.dataset.tab === tab));
  renderDrawer();
}

// Wire events
$('newChat').onclick = () => { activeRunId = null; finishStream(); renderSidebar(); renderThread(); $('prompt').focus(); };
$('sendBtn').onclick = startRun;
$('stopBtn').onclick = cancelActiveRun;
$('prompt').addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); startRun(); }
});
$('prompt').addEventListener('input', (e) => {
  e.target.style.height = 'auto';
  e.target.style.height = Math.min(e.target.scrollHeight, 200) + 'px';
});
$('toggleDrawer').onclick = () => {
  const open = $('drawer').classList.toggle('open');
  $('toggleDrawer').classList.toggle('active', open);
  if (open) renderDrawer();
};
document.querySelectorAll('[data-drawer]').forEach((b) => { b.onclick = () => openDrawerTab(b.dataset.drawer); });
document.querySelectorAll('.tab-btn').forEach((b) => { b.onclick = () => openDrawerTab(b.dataset.tab); });

const openModal = () => { loadModelConfig(); $('settingsModal').showModal(); };
$('openSettings').onclick = openModal;
$('modelPill').onclick = openModal;
$('closeSettings').onclick = () => $('settingsModal').close();
$('cancelSettings').onclick = () => $('settingsModal').close();
$('saveModel').onclick = saveModelConfig;
$('cfgProvider').onchange = () => {
  const p = PRESETS[$('cfgProvider').value];
  if (p) { $('cfgBaseUrl').value = p.base_url; $('cfgModel').value = p.model; }
};

loadModelConfig();
refreshApprovals();
renderSidebar();
renderThread();
setInterval(refreshApprovals, 4000);
</script>
</body>
</html>
"##;

/// Handler for `GET /`: serves the embedded console HTML.
pub(crate) async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}
