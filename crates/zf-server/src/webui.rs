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
<link rel="manifest" href="/manifest.webmanifest" />
<meta name="apple-mobile-web-app-capable" content="yes" />
<meta name="theme-color" content="#0d0e11" />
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
  .nav-item .left { display: flex; align-items: center; gap: 9px; min-width: 0; }
  .nav-item .left span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  svg.ic { width: 15px; height: 15px; flex-shrink: 0; display: inline-block; vertical-align: middle; stroke: currentColor; fill: none; stroke-width: 1.7; stroke-linecap: round; stroke-linejoin: round; }
  .seg { display: inline-flex; align-items: center; gap: 5px; padding: 5px 8px; border-radius: 7px; font-size: 12px; color: var(--text-2); background: var(--surface-2); border: 1px solid var(--border); transition: border-color .12s, color .12s; }
  .seg:hover { border-color: var(--border-strong); color: var(--text); }
  .seg svg.ic { width: 14px; height: 14px; }

  /* Workspace switcher */
  .ws-switch { margin-top: 8px; display: flex; flex-direction: column; gap: 6px; }
  .ws-select-row { display: flex; align-items: center; gap: 6px; }
  .ws-select {
    flex: 1; min-width: 0; background: var(--surface-2); border: 1px solid var(--border);
    border-radius: 8px; padding: 6px 8px; font-size: 12.5px; color: var(--text); outline: none;
  }
  .ws-select:focus { border-color: var(--accent); }
  .ws-select option { background: var(--surface-2); color: var(--text); }
  .ws-browse-btn {
    display: inline-flex; align-items: center; gap: 5px; flex-shrink: 0;
    padding: 6px 9px; border-radius: 8px; font-size: 12px; color: var(--text-2);
    background: var(--surface); border: 1px solid var(--border);
    transition: border-color .12s, color .12s, background .12s;
  }
  .ws-browse-btn:hover { border-color: var(--border-strong); color: var(--text); background: var(--hover); }
  .ws-browse-btn svg.ic { width: 13px; height: 13px; }
  .ws-current-path { font-family: var(--mono); font-size: 10.5px; color: var(--text-3); padding: 0 2px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }

  /* Workspace picker modal */
  dialog.workspace-picker { width: min(600px, 94vw); }
  .picker-crumbs { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; font-family: var(--mono); font-size: 11.5px; color: var(--text-2); }
  .picker-crumbs button { padding: 2px 6px; border-radius: 6px; color: var(--text-2); }
  .picker-crumbs button:hover { background: var(--hover); color: var(--text); }
  .picker-list {
    border: 1px solid var(--border); border-radius: 10px; background: var(--surface);
    max-height: 44vh; overflow-y: auto; display: flex; flex-direction: column; padding: 4px;
  }
  .picker-row {
    display: flex; align-items: center; gap: 9px; width: 100%; text-align: left;
    padding: 8px 10px; border-radius: 7px; font-size: 13px; color: var(--text-2);
  }
  .picker-row:hover { background: var(--hover); color: var(--text); }
  .picker-row.up { color: var(--text-3); }
  .picker-row.selected { background: var(--surface-2); color: var(--text); }
  .picker-row svg.ic { width: 15px; height: 15px; color: var(--text-3); }
  .picker-recent { display: flex; flex-wrap: wrap; gap: 6px; }
  .picker-recent button { font-size: 11.5px; padding: 4px 10px; border-radius: 99px; background: var(--surface-2); border: 1px solid var(--border); color: var(--text-2); }
  .picker-recent button:hover { border-color: var(--border-strong); color: var(--text); }
  .picker-status { font-size: 12px; color: var(--text-3); min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .badge.err { background: rgba(241, 96, 110, 0.18); color: var(--err); }
  .badge {
    font-size: 11px; padding: 1px 6px; border-radius: 99px;
    background: var(--accent-soft); color: var(--accent); font-weight: 600;
  }
  .badge.warn { background: rgba(229, 181, 76, 0.18); color: var(--warn); }
  .badge.ok { background: rgba(76, 201, 140, 0.18); color: #4cc98c; }
  .section-label {
    font-size: 11px; font-weight: 600; color: var(--text-3);
    padding: 14px 10px 6px; letter-spacing: .3px;
  }
  .run-list { flex: 1; overflow-y: auto; display: flex; flex-direction: column; gap: 2px; }
  /* Workspace groups: one collapsible header per workspace_root. */
  .ws-group { display: flex; flex-direction: column; gap: 1px; margin-bottom: 4px; }
  .ws-head {
    display: flex; align-items: center; gap: 7px; width: 100%; text-align: left;
    padding: 6px 8px; border-radius: 7px; font-size: 11.5px; font-weight: 600;
    color: var(--text-3); letter-spacing: .2px; text-transform: none;
  }
  .ws-head:hover { background: var(--hover); color: var(--text-2); }
  .ws-head .caret { font-size: 9px; width: 9px; transition: transform .12s; }
  .ws-group.collapsed .ws-head .caret { transform: rotate(-90deg); }
  .ws-head .ws-name { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--text-2); }
  .ws-head .ws-count {
    font-size: 10.5px; font-weight: 600; padding: 0 6px; border-radius: 99px;
    background: var(--surface-2); color: var(--text-3); border: 1px solid var(--border);
  }
  .ws-group.collapsed .ws-items { display: none; }
  .ws-items { display: flex; flex-direction: column; gap: 1px; padding-left: 6px; border-left: 1px solid var(--border); margin-left: 12px; }
  .run-item {
    display: flex; align-items: center; gap: 8px; width: 100%; text-align: left;
    padding: 7px 9px; border-radius: 7px; color: var(--text-2); font-size: 13px;
    transition: background .12s, color .12s;
  }
  .run-item:hover { background: var(--hover); color: var(--text); }
  .run-item.active { background: var(--surface-2); color: var(--text); }
  .run-item .label { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .run-item .turns { font-size: 11px; color: var(--text-3); flex-shrink: 0; font-family: var(--mono); }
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
  .cu-pill {
    display: none; align-items: center; gap: 6px; font-size: 11px; color: #fff; cursor: pointer;
    padding: 3px 10px; border-radius: 99px; border: 1px solid var(--err);
    background: rgba(239, 68, 68, 0.18); transition: background .12s;
  }
  .cu-pill:hover { background: rgba(239, 68, 68, 0.32); }
  .cu-pill.resume { border-color: var(--ok); background: rgba(34, 197, 94, 0.16); }
  .cu-pill.resume:hover { background: rgba(34, 197, 94, 0.3); }
  .live-dot { width: 7px; height: 7px; border-radius: 50%; background: var(--text-3); }
  .live-dot.on { background: var(--ok); box-shadow: 0 0 8px var(--ok); }
  .icon-btn {
    width: 30px; height: 30px; border-radius: 7px; display: inline-flex; align-items: center; justify-content: center;
    color: var(--text-2); transition: background .12s, color .12s;
  }
  .icon-btn:hover, .icon-btn.active { background: var(--hover); color: var(--text); }

  /* Thread + turn rail (Antigravity-style jump dots) */
  .stage-body { flex: 1; display: flex; min-height: 0; position: relative; }
  .turn-rail {
    width: 34px; flex-shrink: 0; overflow: hidden; position: relative;
    display: none; padding: 28px 6px 18px 2px;
  }
  .turn-rail.has-turns { display: flex; }
  .turn-rail-inner {
    display: flex; flex-direction: column; gap: 14px; align-items: center;
    margin-left: auto; margin-right: auto;
  }
  .turn-dot {
    width: 8px; height: 8px; border-radius: 50%; flex-shrink: 0;
    background: var(--border-strong); border: none; padding: 0; cursor: pointer;
    transition: background .15s, transform .15s, box-shadow .15s;
    position: relative;
  }
  .turn-dot::after { content: ''; position: absolute; inset: -5px; border-radius: 50%; }
  .turn-dot:hover { background: var(--text-2); transform: scale(1.3); }
  .turn-dot.active { background: #fff; box-shadow: 0 0 8px rgba(255,255,255,.65); transform: scale(1.15); }
  .turn-dot .tip {
    position: absolute; right: 18px; top: 50%; transform: translateY(-50%);
    max-width: 280px; padding: 5px 9px; border-radius: 7px; white-space: nowrap;
    overflow: hidden; text-overflow: ellipsis; text-align: left;
    background: var(--surface-2); color: var(--text); border: 1px solid var(--border-strong);
    font-size: 12px; font-weight: 400; pointer-events: none; opacity: 0;
    transition: opacity .12s; z-index: 25; box-shadow: 0 6px 18px rgba(0,0,0,.5);
  }
  .turn-dot:hover .tip { opacity: 1; }
  .thread-wrap { flex: 1; overflow-y: auto; padding: 28px 20px 18px; scroll-behavior: smooth; min-width: 0; }
  .thread { max-width: 780px; margin: 0 auto; display: flex; flex-direction: column; gap: 22px; }
  .turn {
    display: flex; flex-direction: column; gap: 12px; padding: 8px 10px; margin: -8px -10px;
    border-radius: 14px; transition: background .2s;
  }
  .turn.current { background: rgba(255, 255, 255, 0.025); }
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
  .artifact-link { display: inline-block; vertical-align: middle; margin: 6px 0; }
  .artifact-img {
    display: block; max-width: min(100%, 520px); max-height: 360px; border-radius: 10px;
    border: 1px solid var(--border); background: var(--surface-2);
  }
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
  .composer-wrap { padding: 8px 20px 18px; flex-shrink: 0; position: relative; }
  .slash-menu {
    position: absolute; left: 50%; transform: translateX(-50%); bottom: 100%;
    width: min(780px, calc(100% - 40px)); margin-bottom: 6px;
    background: #141720; border: 1px solid var(--border-strong); border-radius: 12px;
    box-shadow: 0 12px 36px rgba(0, 0, 0, 0.65); padding: 6px; display: none; z-index: 30;
    max-height: 260px; overflow-y: auto;
  }
  .slash-menu.open { display: block; }
  .slash-item {
    display: flex; align-items: center; justify-content: space-between; width: 100%;
    padding: 8px 10px; border-radius: 8px; text-align: left; font-size: 13px; color: var(--text-2);
  }
  .slash-item:hover, .slash-item.active { background: var(--hover); color: var(--text); }
  .slash-item .cmd { font-family: var(--mono); color: var(--accent); font-weight: 600; }
  .slash-item .desc { font-size: 12px; color: var(--text-3); }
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

  /* Token meter + context bar */
  .token-pill {
    display: inline-flex; align-items: center; gap: 8px; font-size: 11.5px; color: var(--text-2);
    padding: 3px 10px; border-radius: 99px; background: var(--surface); border: 1px solid var(--border);
    white-space: nowrap;
  }
  .ctx-bar { width: 64px; height: 5px; border-radius: 99px; background: var(--surface-2); overflow: hidden; }
  .ctx-bar > span { display: block; height: 100%; width: 0%; background: var(--accent); transition: width .25s ease; }
  .ctx-bar.warn > span { background: var(--warn); }
  .ctx-bar.err > span { background: var(--err); }
  .turn-usage { font-family: var(--mono); font-size: 11px; color: var(--text-3); }

  /* Workspace / sandbox badge */
  .ws-pill {
    display: inline-flex; align-items: center; gap: 6px; font-size: 11.5px; color: var(--text-2);
    padding: 3px 10px; border-radius: 99px; background: var(--surface); border: 1px solid var(--border);
    max-width: 240px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
  }
  .ws-pill .mono { font-family: var(--mono); font-size: 11px; overflow: hidden; text-overflow: ellipsis; }
  .mode-badge {
    font-size: 10.5px; font-weight: 600; padding: 2px 7px; border-radius: 6px;
    text-transform: uppercase; letter-spacing: .3px;
  }
  .mode-badge.workspace_write { background: rgba(62, 207, 142, 0.16); color: var(--ok); }
  .mode-badge.read_only { background: var(--accent-soft); color: var(--accent); }
  .mode-badge.danger_full_access { background: rgba(241, 96, 110, 0.16); color: var(--err); }
  .mode-badge.approval { background: rgba(229, 181, 76, 0.16); color: var(--warn); }

  /* Composer pills row */
  .composer-pills { display: flex; align-items: center; gap: 7px; flex-wrap: wrap; }
  .select-pill {
    display: inline-flex; align-items: center; gap: 5px;
    padding: 4px 8px; border-radius: 99px; font-size: 12px; color: var(--text-2);
    background: var(--surface-2); border: 1px solid var(--border); cursor: pointer;
  }
  .select-pill:hover { border-color: var(--border-strong); color: var(--text); }
  .select-pill select { background: transparent; border: none; outline: none; color: inherit; font-size: 12px; }
  .select-pill select option { background: var(--surface-2); color: var(--text); }
  .stop-btn {
    padding: 5px 12px; border-radius: 99px; font-size: 12px; font-weight: 600;
    background: rgba(241, 96, 110, 0.18); color: var(--err); border: 1px solid rgba(241, 96, 110, 0.45);
  }

  /* Topbar inspector trigger with pending-approval count badge */
  .inspector-btn { position: relative; }
  .inspector-btn .badge {
    position: absolute; top: -4px; right: -4px; min-width: 15px; height: 15px;
    padding: 0 4px; display: inline-flex; align-items: center; justify-content: center;
    font-size: 9.5px; line-height: 1; border-radius: 99px;
  }

  /* Right Inspector Drawer */
  aside.drawer {
    width: 360px; flex-shrink: 0; background: var(--sidebar);
    border-left: 1px solid var(--border);
    display: none; flex-direction: column;
  }
  aside.drawer.open { display: flex; }
  .drawer-tabs {
    display: flex; flex-wrap: wrap; gap: 4px; padding: 10px 10px 8px; border-bottom: 1px solid var(--border);
  }
  .tab-btn {
    display: inline-flex; align-items: center; gap: 6px;
    padding: 5px 8px; border-radius: 7px; font-size: 12px; color: var(--text-2); white-space: nowrap;
  }
  .tab-btn svg.ic { width: 14px; height: 14px; }
  .tab-btn:hover { background: var(--hover); color: var(--text); }
  .tab-btn.active { background: var(--surface-2); color: var(--text); font-weight: 500; }

  /* Bots panel: last scheduled timestamp, inline edit and memory entries */
  .bot-edit { margin-top: 8px; }
  .bot-edit textarea, .bot-edit input { font-size: 12.5px; }
  .bot-memories { margin-top: 8px; }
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
    padding: 0; width: min(620px, 94vw);
    box-shadow: 0 24px 60px rgba(0, 0, 0, 0.7);
  }
  dialog.modal::backdrop { background: rgba(0, 0, 0, 0.65); backdrop-filter: blur(4px); }
  .modal-head {
    display: flex; justify-content: space-between; align-items: center;
    padding: 14px 18px; border-bottom: 1px solid var(--border);
  }
  .modal-head h3 { margin: 0; font-size: 15px; font-weight: 600; }
  .modal-tabs {
    display: flex; gap: 4px; padding: 10px 18px 0; border-bottom: 1px solid var(--border);
  }
  .modal-tab {
    padding: 7px 12px; border-radius: 8px 8px 0 0; font-size: 12.5px; color: var(--text-2);
    border-bottom: 2px solid transparent;
  }
  .modal-tab:hover { color: var(--text); }
  .modal-tab.active { color: var(--text); border-bottom-color: var(--accent); font-weight: 500; }
  .modal-body { padding: 16px 18px; display: flex; flex-direction: column; gap: 12px; max-height: 62vh; overflow-y: auto; }
  .modal-body label { display: flex; flex-direction: column; gap: 5px; font-size: 12px; color: var(--text-2); }
  .modal-foot {
    padding: 12px 18px; border-top: 1px solid var(--border);
    display: flex; align-items: center; justify-content: space-between; gap: 10px;
  }
  .profile-card {
    border: 1px solid var(--border); border-radius: 10px; padding: 10px 12px;
    background: var(--surface); display: flex; flex-direction: column; gap: 8px;
  }
  .profile-card.active { border-color: var(--accent); box-shadow: 0 0 0 1px var(--accent-soft); }
  .profile-head { display: flex; align-items: center; justify-content: space-between; gap: 8px; }
  .profile-head .who { display: flex; align-items: center; gap: 7px; font-size: 13px; font-weight: 500; }
  .profile-grid { display: grid; grid-template-columns: 1fr 1fr; gap: 8px; }
  .profile-grid label { font-size: 11px; }
  .tab-pane { display: none; flex-direction: column; gap: 12px; }
  .tab-pane.active { display: flex; }
  .hint { font-size: 11.5px; color: var(--text-3); line-height: 1.5; }
  .muted { color: var(--text-3); font-size: 12px; }

  /* Top-of-thread live approval summary (visible even with no active run). */
  .approval-summary {
    max-width: 780px; margin: 0 auto 16px;
    background: rgba(229, 181, 76, 0.1); border: 1px solid rgba(229, 181, 76, 0.45);
    border-radius: 12px; padding: 12px 14px; display: flex; align-items: center;
    justify-content: space-between; gap: 12px; flex-wrap: wrap;
  }
  .approval-summary .info { display: flex; flex-direction: column; gap: 2px; min-width: 0; }
  .approval-summary .title { font-weight: 600; color: var(--warn); font-size: 13px; }
  .approval-summary .summary { font-family: var(--mono); font-size: 12px; color: var(--text);
    overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 460px; }

  /* Mobile topbar hamburger + slide-over sidebar drawer + backdrop. */
  .menu-btn { display: none; }
  .sidebar-backdrop {
    display: none; position: fixed; inset: 0; background: rgba(0, 0, 0, 0.55);
    z-index: 24; -webkit-backdrop-filter: blur(2px); backdrop-filter: blur(2px);
  }
  .sidebar-backdrop.open { display: block; }

  /* Devices pairing pane. */
  .pair-code {
    font-family: var(--mono); font-size: 30px; font-weight: 700; letter-spacing: 8px;
    color: var(--text); padding: 10px 14px; border-radius: 10px; text-align: center;
    background: var(--surface-2); border: 1px solid var(--border-strong);
  }
  .pair-url { font-family: var(--mono); font-size: 12px; color: var(--accent); word-break: break-all; }
  /* QR pairing card: white-framed scannable code beside the code/link. */
  .pair-grid { display: flex; gap: 14px; align-items: flex-start; flex-wrap: wrap; }
  .pair-qr {
    background: #ffffff; border-radius: 12px; padding: 10px; line-height: 0;
    box-shadow: 0 0 0 1px var(--border-strong), 0 6px 18px rgba(0, 0, 0, 0.35);
    flex: 0 0 auto;
  }
  .pair-qr svg { display: block; width: 196px; height: 196px; }
  .pair-side { flex: 1 1 220px; min-width: 0; display: flex; flex-direction: column; gap: 8px; }
  .pair-host-row { display: flex; gap: 8px; align-items: center; flex-wrap: wrap; }
  .pair-host-row input { flex: 1 1 160px; min-width: 0; }
  .pair-host-row .suffix { font-family: var(--mono); font-size: 12px; color: var(--text-2); white-space: nowrap; }
  .device-card {
    border: 1px solid var(--border); border-radius: 10px; padding: 9px 12px;
    background: var(--surface); display: flex; align-items: center;
    justify-content: space-between; gap: 8px;
  }
  .device-card .who { display: flex; flex-direction: column; gap: 2px; min-width: 0; }
  .device-card .name { font-size: 13px; font-weight: 500; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .device-card .meta { font-size: 11px; color: var(--text-3); }

  /* Pairing confirmation toast. */
  .pair-toast {
    position: fixed; left: 50%; top: 14px; transform: translateX(-50%);
    z-index: 60; padding: 9px 16px; border-radius: 10px; font-size: 13px;
    background: rgba(62, 207, 142, 0.16); border: 1px solid rgba(62, 207, 142, 0.5);
    color: var(--ok); box-shadow: 0 8px 24px rgba(0, 0, 0, 0.5); display: none;
  }
  .pair-toast.show { display: block; }
  .pair-toast.err { background: rgba(241, 96, 110, 0.16); border-color: rgba(241, 96, 110, 0.5); color: var(--err); }

  /* Teams panel: preset launchers, task builder and DAG cards. */
  .panel-row { display: flex; gap: 8px; flex-wrap: wrap; }
  .panel-row .btn { flex: 1; min-width: 120px; }
  .dag { display: flex; flex-direction: column; gap: 8px; margin-top: 8px; }
  .dag-task {
    background: var(--surface-2); border: 1px solid var(--border); border-radius: 10px; padding: 9px 11px;
    position: relative;
  }
  .dag-task::after {
    content: ''; position: absolute; left: 18px; bottom: -9px; width: 1px; height: 8px; background: var(--border-strong);
  }
  .dag-task:last-child::after { display: none; }
  .dag-head { display: flex; align-items: center; gap: 7px; flex-wrap: wrap; }
  .dag-head .task-id { font-family: var(--mono); font-size: 12px; color: var(--text); font-weight: 600; }
  .dag-head .spacer { flex: 1; }
  .role-pill {
    font-size: 10.5px; font-weight: 600; padding: 1px 7px; border-radius: 99px;
    background: var(--accent-soft); color: var(--accent); text-transform: capitalize;
  }
  .status-badge {
    font-size: 10.5px; font-weight: 600; padding: 1px 7px; border-radius: 99px;
    background: var(--surface); color: var(--text-3); text-transform: capitalize;
  }
  .status-badge.succeeded { background: rgba(62, 207, 142, 0.16); color: var(--ok); }
  .status-badge.failed { background: rgba(241, 96, 110, 0.16); color: var(--err); }
  .status-badge.skipped { background: rgba(154, 161, 174, 0.14); color: var(--text-3); }
  .status-badge.running { background: var(--accent-soft); color: var(--accent); }
  .dag-task .meta { font-size: 11px; color: var(--text-3); margin-top: 4px; font-family: var(--mono); }
  .dag-task .summary { font-size: 12px; color: var(--text-2); margin-top: 5px; word-break: break-word; white-space: pre-wrap; }
  .dag-task .summary.err { color: var(--err); }
  .board-toggle { margin-top: 8px; font-size: 11.5px; color: var(--text-3); display: inline-flex; align-items: center; gap: 5px; }
  .board-toggle:hover { color: var(--text); }
  .board-timeline {
    margin-top: 6px; border-left: 2px solid var(--border-strong); padding-left: 10px;
    display: flex; flex-direction: column; gap: 7px;
  }
  .board-msg { font-size: 11.5px; }
  .board-msg .who { font-family: var(--mono); color: var(--text-2); font-size: 11px; }
  .board-msg .kind {
    font-size: 9.5px; text-transform: uppercase; letter-spacing: .4px; font-weight: 700;
    color: var(--text-3); margin-left: 5px;
  }
  .board-msg .kind.result { color: var(--accent); }
  .board-msg .kind.question { color: var(--warn); }
  .board-msg .body { color: var(--text-3); margin-top: 1px; word-break: break-word; }
  .team-error { color: var(--err); font-size: 12px; margin-top: 6px; }

  /* Artifacts gallery: responsive thumbnail grid + file cards. */
  .artifact-grid {
    display: grid; grid-template-columns: repeat(auto-fill, minmax(130px, 1fr));
    gap: 10px; margin-top: 6px;
  }
  .artifact-thumb {
    position: relative; aspect-ratio: 4 / 3; border-radius: 10px; overflow: hidden;
    background: var(--surface-2); border: 1px solid var(--border); padding: 0;
    transition: border-color .12s, transform .12s;
  }
  .artifact-thumb:hover { border-color: var(--accent); transform: translateY(-1px); }
  .artifact-thumb img { width: 100%; height: 100%; object-fit: cover; display: block; }
  .artifact-thumb .thumb-label {
    position: absolute; left: 0; right: 0; bottom: 0; padding: 14px 8px 5px;
    font-size: 10px; color: var(--text-2); font-family: var(--mono);
    background: linear-gradient(transparent, rgba(0, 0, 0, 0.78));
    white-space: nowrap; overflow: hidden; text-overflow: ellipsis; text-align: left;
  }
  .artifact-file {
    display: flex; flex-direction: column; gap: 3px; text-align: left;
    background: var(--surface); border: 1px solid var(--border); border-radius: 10px;
    padding: 10px 11px; min-height: 84px;
  }
  .artifact-file:hover { border-color: var(--border-strong); background: var(--hover); }
  .artifact-file .af-name { font-size: 12.5px; color: var(--text); word-break: break-all; }
  .artifact-file .af-meta { font-size: 10.5px; color: var(--text-3); font-family: var(--mono); word-break: break-all; }
  .artifact-file .af-icon { color: var(--text-3); display: inline-flex; }
  .artifact-file .af-icon svg.ic { width: 17px; height: 17px; }

  /* Lightbox: dark full-screen viewer for one image artifact. */
  dialog.lightbox {
    background: transparent; border: none; padding: 0; margin: 0;
    max-width: 100vw; max-height: 100vh; width: 100vw; height: 100vh;
    display: none;
  }
  dialog.lightbox[open] { display: flex; align-items: center; justify-content: center; }
  dialog.lightbox::backdrop { background: rgba(2, 3, 5, 0.92); }
  .lightbox-inner {
    display: flex; flex-direction: column; align-items: center; gap: 12px;
    max-width: 94vw; max-height: 94vh;
  }
  .lightbox-img { display: flex; align-items: center; justify-content: center; min-height: 0; }
  .lightbox-img img {
    max-width: 94vw; max-height: 78vh; border-radius: 10px; box-shadow: 0 20px 60px rgba(0, 0, 0, 0.8);
  }
  .lightbox-meta {
    display: flex; align-items: center; gap: 14px; flex-wrap: wrap; justify-content: center;
    font-size: 12px; color: var(--text-2); text-align: center;
  }
  .lightbox-meta .lb-name { color: var(--text); font-weight: 500; }
  .lightbox-meta .lb-detail { font-family: var(--mono); font-size: 11px; color: var(--text-3); }
  .lightbox-close {
    position: fixed; top: 16px; right: 18px; width: 40px; height: 40px; border-radius: 50%;
    font-size: 24px; line-height: 1; color: var(--text); background: rgba(255, 255, 255, 0.08);
  }
  .lightbox-close:hover { background: rgba(255, 255, 255, 0.18); }

  /* Desktop panel: status badge grid and inline preview. */
  .status-grid { display: grid; grid-template-columns: 1fr 1fr; gap: 8px; }
  .status-cell {
    background: var(--surface); border: 1px solid var(--border); border-radius: 10px; padding: 9px 11px;
  }
  .status-cell .sc-label { font-size: 10.5px; color: var(--text-3); text-transform: uppercase; letter-spacing: .3px; }
  .status-cell .sc-value { font-size: 13px; font-weight: 600; margin-top: 2px; color: var(--text); }
  .status-cell .sc-value.on { color: var(--ok); }
  .status-cell .sc-value.off { color: var(--text-3); }
  .status-cell .sc-value.danger { color: var(--err); }
  .status-cell .sc-value.warn { color: var(--warn); }
  .shot-preview {
    margin-top: 8px; border-radius: 10px; overflow: hidden; border: 1px solid var(--border);
  }
  .shot-preview img { width: 100%; display: block; cursor: zoom-in; }

  @media (max-width: 900px) {
    aside.sidebar { width: 210px; }
    .ws-current-path { display: none; }
    aside.drawer { position: fixed; right: 0; top: 46px; bottom: 0; z-index: 20; }
  }

  @media (max-width: 768px) {
    /* Slide-over sidebar drawer instead of a permanently visible column. */
    aside.sidebar {
      position: fixed; left: 0; top: 0; bottom: 0; width: min(280px, 82vw);
      z-index: 25; transform: translateX(-100%); transition: transform .22s ease;
      box-shadow: 0 0 40px rgba(0, 0, 0, 0.6);
    }
    aside.sidebar.open { transform: translateX(0); }
    .menu-btn {
      display: inline-flex; align-items: center; justify-content: center;
      width: 40px; height: 40px; border-radius: 9px; color: var(--text-2);
      font-size: 20px;
    }
    .menu-btn:hover, .menu-btn:active { background: var(--hover); color: var(--text); }

    /* Touch-friendly controls. */
    button, .nav-item, .run-item, .btn, .tab-btn, .modal-tab, .chip, .slash-item {
      min-height: 44px;
    }
    .icon-btn { width: 40px; height: 40px; }
    .new-btn { padding: 11px 12px; font-size: 14px; }
    .nav-item, .run-item { font-size: 14px; padding: 9px 10px; }
    .btn { padding: 10px 14px; font-size: 13.5px; }
    .tab-btn, .modal-tab { padding: 10px 12px; }
    .field, input, select, textarea {
      min-height: 44px; font-size: 16px; /* 16px avoids iOS focus zoom */
    }
    .composer textarea { font-size: 16px; min-height: 44px; }
    .send-btn { width: 42px; height: 42px; }
    .select-pill { min-height: 40px; padding: 6px 10px; }
    .select-pill select { font-size: 16px; min-height: 38px; }

    /* Narrow-screen padding and full-width composer. */
    header.topbar { padding: 0 10px; gap: 6px; }
    .topbar-right { gap: 6px; }
    .topbar-right .ws-pill, .topbar-right .token-pill { display: none; }
    .thread-wrap { padding: 16px 12px 12px; }
    .composer-wrap { padding: 6px 10px 12px; }
    .composer { max-width: none; width: 100%; border-radius: 14px; padding: 10px; }
    .slash-menu { width: calc(100% - 20px); }
    .msg-user { max-width: 92%; }
    .approval-summary { flex-direction: column; align-items: stretch; }
    .approval-summary .summary { max-width: 100%; }
    .approval-summary .btn-row { width: 100%; }
    .approval-summary .btn-row .btn { flex: 1; }
    .turn-rail { display: none; }
    aside.drawer { width: 100%; left: 0; top: 46px; }
    .ws-select { min-height: 40px; font-size: 16px; }
    .ws-browse-btn { min-height: 40px; }
    .picker-row { min-height: 44px; }
    .modal-tabs { overflow-x: auto; }
    .modal-body { padding: 14px 12px; max-height: 64vh; }
    .modal-foot { padding: 12px; }
    .profile-grid { grid-template-columns: 1fr; }
    .pair-code { font-size: 26px; letter-spacing: 6px; }
  }
</style>
</head>
<body>
<div class="sidebar-backdrop" id="sidebarBackdrop"></div>
<div class="pair-toast" id="pairToast"></div>
<div class="app">
  <aside class="sidebar" id="sidebar">
    <button class="new-btn" id="newChat"><svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 5v14M5 12h14"/></svg><span>New Conversation</span></button>

    <div class="ws-switch" id="workspaceSwitcher">
      <div class="ws-select-row">
        <select class="ws-select" id="workspaceSelect" title="Switch workspace" aria-label="Workspace"></select>
        <button class="ws-browse-btn" id="openWorkspacePicker" title="Browse for a workspace folder"><svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7z"/></svg><span>Browse...</span></button>
      </div>
      <span class="ws-current-path" id="workspaceCurrentPath"></span>
    </div>

    <div class="nav-group">
      <button class="nav-item" data-drawer="bots" id="openBots">
        <span class="left"><svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><rect x="5" y="8" width="14" height="11" rx="3"/><path d="M12 8V5M9 5h6M9 13h.01M15 13h.01M9 16.5h6"/></svg><span>Bots</span></span>
      </button>
    </div>

    <div class="section-label">Conversations</div>
    <div class="run-list" id="runList"></div>

    <div class="sidebar-footer">
      <button class="nav-item" id="openSettings">
        <span class="left"><svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.7 1.7 0 0 0 .34 1.87l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.7 1.7 0 0 0-1.87-.34 1.7 1.7 0 0 0-1.03 1.56V21a2 2 0 1 1-4 0v-.09A1.7 1.7 0 0 0 8.9 19.3a1.7 1.7 0 0 0-1.87.34l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06A1.7 1.7 0 0 0 4.6 15a1.7 1.7 0 0 0-1.56-1.03H3a2 2 0 1 1 0-4h.09A1.7 1.7 0 0 0 4.7 8.9a1.7 1.7 0 0 0-.34-1.87l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06A1.7 1.7 0 0 0 9 4.6a1.7 1.7 0 0 0 1.03-1.56V3a2 2 0 1 1 4 0v.09A1.7 1.7 0 0 0 15.1 4.7a1.7 1.7 0 0 0 1.87-.34l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06A1.7 1.7 0 0 0 19.4 9v.03a1.7 1.7 0 0 0 1.56 1.03H21a2 2 0 1 1 0 4h-.09A1.7 1.7 0 0 0 19.4 15z"/></svg><span>Settings</span></span>
        <span class="badge" id="sidebarProvider">fake</span>
      </button>
    </div>
  </aside>

  <section class="stage">
    <header class="topbar">
      <button class="menu-btn" id="menuBtn" aria-label="Open menu" title="Menu">&#9776;</button>
      <div class="crumb">
        <span id="crumbWorkspace">zenforge-rs</span>
        <span>/</span>
        <strong id="activeTitle">Zenforge Console</strong>
      </div>
      <div class="topbar-right">
        <span class="ws-pill" id="workspacePill" title="Workspace &amp; safety mode">
          <span class="mono" id="workspacePath">workspace</span>
          <span class="mode-badge workspace_write" id="workspaceMode">workspace_write</span>
        </span>
        <span class="token-pill" id="tokenPill" title="Session token usage">
          <span id="tokenText">0 / 128k tokens</span>
          <span class="ctx-bar" id="ctxBar"><span id="ctxFill"></span></span>
        </span>
        <span class="live-pill"><span class="live-dot" id="liveDot"></span><span id="liveLabel">Idle</span></span>
        <button class="cu-pill" id="cuPill" title="Desktop computer-use kill switch">Stop Desktop</button>
        <button class="icon-btn inspector-btn" id="inspectorApprovals" title="Pending approvals" aria-label="Pending approvals">
          <svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 3l7 3v6c0 4.5-3 7.7-7 9-4-1.3-7-4.5-7-9V6l7-3z"/><path d="M9 12l2 2 4-4"/></svg>
          <span class="badge warn" id="approvalCount" style="display:none">0</span>
        </button>
        <button class="icon-btn" id="toggleDrawer" title="Toggle Inspector" aria-label="Toggle Inspector"><svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M15 4v16"/></svg></button>
      </div>
    </header>

    <div class="stage-body">
      <nav class="turn-rail" id="turnRail" aria-label="Turn navigation">
        <div class="turn-rail-inner" id="turnRailInner"></div>
      </nav>
      <div class="thread-wrap" id="threadWrap">
        <div class="approval-summary" id="approvalSummary" style="display:none"></div>
        <div class="thread" id="thread"></div>
      </div>
    </div>

    <div class="composer-wrap">
      <div class="slash-menu" id="slashMenu"></div>
      <div class="composer">
        <textarea id="prompt" rows="1" placeholder="Ask anything, type / for commands... (Enter to send, Shift+Enter for newline)"></textarea>
        <div class="composer-bar">
          <div class="composer-pills">
            <button class="model-pill" id="modelPill" title="Switch model profile">
              <span class="spark" style="display:inline-flex"><svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 2l1.8 5.6L19 9l-5.2 1.4L12 16l-1.8-5.6L5 9l5.2-1.4L12 2z"/></svg></span>
              <span id="modelPillText">fake</span>
              <span>&#9662;</span>
            </button>
            <span class="select-pill" title="Reasoning effort">
              <svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 4a4 4 0 0 0-3.5 5.9A3.5 3.5 0 0 0 7 16.5V17a2 2 0 0 0 2 2h6a2 2 0 0 0 2-2v-.5a3.5 3.5 0 0 0-1.5-6.6A4 4 0 0 0 12 4z"/><path d="M10 21h4"/></svg>
              <select id="reasoningSelect">
                <option value="auto">Auto</option>
                <option value="low">Low</option>
                <option value="medium">Medium</option>
                <option value="high">High</option>
              </select>
            </span>
            <span class="ws-pill" id="composerModePill" title="Sandbox &amp; approval mode">
              <span class="mode-badge workspace_write" id="composerModeBadge">workspace_write</span>
            </span>
          </div>
          <div style="display:flex;align-items:center;gap:8px">
            <button class="stop-btn" id="stopBtn" style="display:none">Stop</button>
            <button class="send-btn" id="sendBtn" title="Send">&#8593;</button>
          </div>
        </div>
      </div>
    </div>
  </section>
</div>

<aside class="drawer" id="drawer">
  <div class="drawer-tabs" id="drawerTabs">
    <button class="tab-btn active" data-tab="approvals"><svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 3l7 3v6c0 4.5-3 7.7-7 9-4-1.3-7-4.5-7-9V6l7-3z"/><path d="M9 12l2 2 4-4"/></svg><span>Approvals</span></button>
    <button class="tab-btn" data-tab="teams"><svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><circle cx="9" cy="8" r="3"/><path d="M3 20a6 6 0 0 1 12 0"/><circle cx="17" cy="9" r="2.5"/><path d="M16 14.5a5 5 0 0 1 5 5.1"/></svg><span>Teams</span></button>
    <button class="tab-btn" data-tab="artifacts"><svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><rect x="4" y="5" width="16" height="14" rx="2"/><path d="M4 16l5-4 4 3 3-2 4 3"/><circle cx="9" cy="10" r="1.4"/></svg><span>Artifacts</span></button>
    <button class="tab-btn" data-tab="goals"><svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><path d="M7 4h10v3a5 5 0 0 1-10 0V4z"/><path d="M7 6H4a3 3 0 0 0 3 4M17 6h3a3 3 0 0 1-3 4M12 12v4M9 20h6M10 16h4"/></svg><span>Goals &amp; Memory</span></button>
    <button class="tab-btn" data-tab="jobs"><svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><rect x="5" y="5" width="14" height="14" rx="2"/><path d="M9 10h6M9 14h6"/></svg><span>Jobs &amp; Schedules</span></button>
    <button class="tab-btn" data-tab="desktop"><svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8 20h8M12 16v4"/></svg><span>Desktop</span></button>
  </div>
  <div class="drawer-body" id="drawerBody"></div>
</aside>

<dialog class="modal" id="settingsModal">
  <div class="modal-head">
    <h3>Settings</h3>
    <button class="icon-btn" id="closeSettings">&times;</button>
  </div>
  <div class="modal-tabs">
    <button class="modal-tab active" data-mtab="models">Models</button>
    <button class="modal-tab" data-mtab="workspace">Workspace &amp; Sandbox</button>
    <button class="modal-tab" data-mtab="web">Web Search</button>
    <button class="modal-tab" data-mtab="devices">Devices</button>
  </div>
  <div class="modal-body">
    <div class="tab-pane active" id="pane-models">
      <div id="profileList" class="stack"></div>
      <button class="btn" id="addProfile">+ Add Profile</button>
      <div class="profile-card" id="newProfileCard" style="display:none">
        <div class="profile-head"><span class="who">New profile</span></div>
        <div class="profile-grid">
          <label>Name
            <input class="field" id="npName" placeholder="Work" />
          </label>
          <label>Preset
            <select class="field" id="npProvider">
              <option value="opencode">OpenCode Zen (DeepSeek)</option>
              <option value="openai">OpenAI</option>
              <option value="anthropic">Anthropic</option>
              <option value="fake">Fake Offline</option>
            </select>
          </label>
          <label>Base URL
            <input class="field" id="npBaseUrl" placeholder="https://opencode.ai/zen/v1" />
          </label>
          <label>Model ID
            <input class="field" id="npModel" placeholder="deepseek-v4.1-flash" />
          </label>
        </div>
        <label>API Key
          <input class="field" id="npApiKey" type="password" placeholder="Leave blank to use public / keep existing" />
        </label>
        <div class="btn-row">
          <button class="btn primary" id="npSave">Save Profile</button>
          <button class="btn" id="npCancel">Cancel</button>
        </div>
      </div>
      <div class="hint">Active profile is used for new messages. Probe a profile with “Test” to check connectivity.</div>
    </div>
    <div class="tab-pane" id="pane-workspace">
      <label>Workspace root
        <input class="field" id="rtWorkspace" placeholder="/path/to/workspace" />
      </label>
      <div class="hint">Must be an existing directory. New shell/tool calls run relative to this root.</div>
      <label>Sandbox mode
        <select class="field" id="rtSandbox">
          <option value="read_only">read_only — no shell, no writes</option>
          <option value="workspace_write">workspace_write — sandboxed to workspace</option>
          <option value="danger_full_access">danger_full_access — unrestricted</option>
        </select>
      </label>
      <label>Approval mode
        <select class="field" id="rtApproval">
          <option value="ask">ask — prompt the operator</option>
          <option value="auto">auto — approve automatically</option>
          <option value="deny_all">deny_all — refuse all gated calls</option>
        </select>
      </label>
      <div class="btn-row">
        <button class="btn primary" id="rtSave">Save Runtime Config</button>
      </div>
    </div>
    <div class="tab-pane" id="pane-web">
      <label>SearXNG URL
        <input class="field" id="wsSearxng" placeholder="https://searx.example (self-hosted, free)" />
      </label>
      <div class="hint">Self-hosted SearXNG is tried first. When empty the router falls back to DuckDuckGo HTML then Wikipedia.</div>
      <label>Exa API Key
        <input class="field" id="wsExa" type="password" placeholder="exa key — blank keeps existing" />
      </label>
      <label>Tavily API Key
        <input class="field" id="wsTavily" type="password" placeholder="tavily key — blank keeps existing" />
      </label>
      <label>Brave API Key
        <input class="field" id="wsBrave" type="password" placeholder="brave key — blank keeps existing" />
      </label>
      <label style="flex-direction:row; align-items:center; gap:8px">
        <input type="checkbox" id="wsJina" />
        <span>Jina Reader fallback (L2) for short JS-shell pages</span>
      </label>
      <label>Firecrawl Local URL (L2)
        <input class="field" id="wsFirecrawl" placeholder="http://127.0.0.1:3002 (optional)" />
      </label>
      <div class="hint">When set, the local Firecrawl <code>/v1/scrape</code> endpoint is tried first; any failure falls back cleanly to native Rust extraction.</div>
      <label style="flex-direction:row; align-items:center; gap:8px">
        <input type="checkbox" id="wsRrf" />
        <span>Merge providers in parallel with Reciprocal Rank Fusion (RRF)</span>
      </label>
      <div class="hint" id="wsKeyState">Loading key state...</div>
      <div class="btn-row">
        <button class="btn primary" id="wsSave">Save Web Config</button>
        <button class="btn" id="wsTest">Test Search</button>
      </div>
      <div class="muted" id="wsTestResult"></div>
    </div>
    <div class="tab-pane" id="pane-devices">
      <div class="btn-row">
        <button class="btn primary" id="pairStart">Pair Mobile Device</button>
      </div>
      <div id="pairResult" style="display:none" class="stack">
        <div class="pair-grid">
          <div class="pair-qr" id="pairQr"></div>
          <div class="pair-side">
            <div class="pair-code" id="pairCode">------</div>
            <div class="muted" id="pairExpiry"></div>
            <label class="hint" for="pairHost">Host / IP reachable from your phone:</label>
            <div class="pair-host-row">
              <input class="field" id="pairHost" placeholder="192.168.x.x" autocomplete="off" spellcheck="false" />
              <span class="suffix" id="pairSuffix">:8787</span>
            </div>
            <div class="hint">用 iPhone 版 ZenForge App 扫码（或直接用手机相机扫码打开 PWA），注意需用 <code>--addr 0.0.0.0:8787</code> 监听局域网/Tailscale</div>
          </div>
        </div>
        <div class="stack" style="flex-direction:row;align-items:center;gap:8px">
          <span class="pair-url" id="pairUrl"></span>
          <button class="btn" id="pairCopy">Copy</button>
        </div>
      </div>
      <div class="section-label" style="padding:6px 0 2px">Paired devices</div>
      <div id="deviceList" class="stack"></div>
    </div>
  </div>
  <div class="modal-foot">
    <span class="muted" id="cfgStatus">Loading...</span>
    <div class="btn-row">
      <button class="btn" id="cancelSettings">Close</button>
    </div>
  </div>
</dialog>

<dialog class="lightbox" id="artifactLightbox">
  <div class="lightbox-inner">
    <button class="lightbox-close" id="lightboxClose" aria-label="Close">&times;</button>
    <div class="lightbox-img" id="lightboxImg"></div>
    <div class="lightbox-meta" id="lightboxMeta"></div>
  </div>
</dialog>

<dialog class="modal workspace-picker" id="workspacePickerModal">
  <div class="modal-head">
    <h3>Choose Workspace Folder</h3>
    <button class="icon-btn" id="closeWorkspacePicker" aria-label="Close">&times;</button>
  </div>
  <div class="modal-body">
    <div class="picker-crumbs" id="pickerCrumbs"></div>
    <div class="section-label" style="padding:0 0 2px">Recent</div>
    <div class="picker-recent" id="pickerRecent"></div>
    <div class="picker-list" id="pickerList"></div>
  </div>
  <div class="modal-foot">
    <span class="picker-status" id="pickerStatus"></span>
    <div class="btn-row">
      <button class="btn" id="cancelWorkspacePicker">Cancel</button>
      <button class="btn primary" id="pickWorkspace">Select This Folder</button>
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
// Workspaces whose group the operator collapsed; groups default to open.
const collapsedWorkspaces = new Set();
// Zero-based index of the turn whose dot is highlighted on the rail.
let activeTurnIdx = -1;
let activeTab = 'approvals';
let modalTab = 'models';
let sse = null;
let approvalsCache = [];
let jobsCache = [];
let botActivityCache = {};
// Persistent console WebSocket to /ws (multiplexed streams: run, approvals,
// jobs). `activeWsRunSub` tracks which run/turn the `sub-run` stream feeds so
// a mid-run drop can hand off to SSE without losing events.
let ws = null;
let wsBackoff = 1000;
let wsReady = false;
let activeWsRunSub = null;
let modelDoc = null;
let runtimeCfg = null;
let webCfg = null;
// Running session token totals (cumulative across the active conversation).
let sessionUsage = { input: 0, output: 0, cached: 0, context: 0 };
const CONTEXT_WINDOW = 128000;

function fmtTokens(n) {
  if (n >= 1000000) return (n / 1000000).toFixed(1) + 'M';
  if (n >= 1000) return (n / 1000).toFixed(1) + 'k';
  return String(n);
}

function resetUsage() {
  sessionUsage = { input: 0, output: 0, cached: 0, context: 0 };
  renderTokenMeter();
}

function addUsage(usage) {
  if (!usage) return;
  const input = Number(usage.input_tokens || 0);
  const output = Number(usage.output_tokens || 0);
  const cached = Number(usage.cached_tokens || 0);
  sessionUsage.input += input;
  sessionUsage.output += output;
  sessionUsage.cached += cached;
  // Context occupancy tracks the most recent prompt+completion window.
  sessionUsage.context = input + output;
  renderTokenMeter();
}

function renderTokenMeter() {
  const total = sessionUsage.input + sessionUsage.output;
  $('tokenText').textContent = `${fmtTokens(total)} / ${fmtTokens(CONTEXT_WINDOW)} tokens`;
  const pct = Math.min(100, Math.round((sessionUsage.context / CONTEXT_WINDOW) * 100));
  $('ctxFill').style.width = pct + '%';
  const bar = $('ctxBar');
  bar.classList.remove('warn', 'err');
  if (pct >= 90) bar.classList.add('err');
  else if (pct >= 70) bar.classList.add('warn');
}

function usageLine(usage) {
  if (!usage) return '';
  const input = Number(usage.input_tokens || 0);
  const output = Number(usage.output_tokens || 0);
  const cached = Number(usage.cached_tokens || 0);
  const parts = [`in ${fmtTokens(input)}`, `out ${fmtTokens(output)}`];
  if (cached > 0) parts.push(`cached ${fmtTokens(cached)}`);
  return `<span class="turn-usage">${parts.join(' · ')}</span>`;
}

function esc(s) {
  return String(s ?? '').replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
}

// Renders one `[artifact:image id=.. url=/artifacts/.. mime=.. bytes=..]`
// marker (as emitted by zf-mcp for tool image blocks) as a clickable inline
// preview. The `?token=` query is appended when a device token is stored, so
// the image loads under `--require-auth` too.
function renderArtifactRef(match) {
  const attrs = {};
  match.replace(/(\w+)=([^\s\]]+)/g, (_, k, v) => { attrs[k] = v; return ''; });
  const id = attrs.id || '';
  const mime = attrs.mime || '';
  const bytes = attrs.bytes || '';
  if (mime && !mime.startsWith('image/')) {
    const href = attrs.url || (`/artifacts/${id}`);
    return `<a class="artifact-link" href="${esc(href)}" target="_blank" rel="noopener">${esc(id || mime)} (${esc(bytes)} bytes)</a>`;
  }
  const base = attrs.url && attrs.url.startsWith('/artifacts/') ? attrs.url : `/artifacts/${id}`;
  const token = deviceToken();
  const src = token ? `${base}${base.includes('?') ? '&' : '?'}token=${encodeURIComponent(token)}` : base;
  return `<a class="artifact-link" href="${esc(src)}" target="_blank" rel="noopener"><img class="artifact-img" src="${esc(src)}" alt="${esc(id || 'screenshot')}" loading="lazy"></a>`;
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
    .replace(/\[artifact:(image|file)\s+([^\]]*)\]/g, '\u0000ARTIFACT$1 $2\u0000')
    .replace(/\*\*(.+?)\*\*/g, '<strong>$1</strong>')
    .replace(/`([^`\n]+)`/g, '<code class="inline">$1</code>')
    .replace(/^\s*[-*] (.+)$/gm, '<li>$1</li>');
  html = html.replace(/\u0000ARTIFACT(image|file) ([^\u0000]*)\u0000/g, (_, kind, rest) => renderArtifactRef(`[artifact:${kind} ${rest}]`))
    .replace(/(?<![="'>/])\/artifacts\/(art_[A-Za-z0-9_-]+)(\.(?:png|jpe?g|gif|webp|svg))?/g, (_, id, ext) => {
      const token = deviceToken();
      const src = `/artifacts/${id}${token ? `?token=${encodeURIComponent(token)}` : ''}`;
      if (ext) {
        return `<a class="artifact-link" href="${esc(src)}" target="_blank" rel="noopener"><img class="artifact-img" src="${esc(src)}" alt="${esc(id)}" loading="lazy"></a>`;
      }
      return `<a class="artifact-link" href="${esc(src)}" target="_blank" rel="noopener">${esc(id)}</a>`;
    });
  html = html.replace(/(<li>.*<\/li>\n?)+/g, (m) => `<ul>${m}</ul>`);
  html = html.split(/\n{2,}/).map((p) => {
    const t = p.trim();
    if (!t || t.startsWith('<h') || t.startsWith('<ul') || t.startsWith('@@BLOCK_')) return t;
    return `<p>${t.replace(/\n/g, '<br>')}</p>`;
  }).join('');
  blocks.forEach((b, i) => { html = html.replace(`@@BLOCK_${i}@@`, b); });
  return html;
}

const TOKEN_KEY = 'zf_device_token';
function deviceToken() {
  try { return localStorage.getItem(TOKEN_KEY) || ''; } catch { return ''; }
}
function setDeviceToken(token) {
  try {
    if (token) localStorage.setItem(TOKEN_KEY, token);
    else localStorage.removeItem(TOKEN_KEY);
  } catch {}
}

async function api(path, opts) {
  opts = opts || {};
  const headers = Object.assign({}, opts.headers || {});
  const token = deviceToken();
  if (token) headers['Authorization'] = 'Bearer ' + token;
  const r = await fetch(path, Object.assign({}, opts, { headers }));
  const txt = await r.text();
  let data = null;
  try { data = JSON.parse(txt); } catch { data = { raw: txt }; }
  if (!r.ok) throw new Error(data?.error || `${r.status} ${r.statusText}`);
  return data;
}

function activeRun() { return runs.find((r) => r.id === activeRunId) || null; }

// Short directory name of a workspace path, mirroring the server's
// workspace_name so a locally created run groups identically.
function workspaceName(path) {
  const parts = String(path || '').split('/').filter(Boolean);
  return parts.length ? parts[parts.length - 1] : String(path || '');
}

function workspaceOf(run) {
  return (run && (run.workspace || (runtimeCfg && runtimeCfg.workspace_root))) || 'workspace';
}

function turnCountOf(run) {
  const n = (run.turns || []).filter((t) => t.prompt).length;
  return Math.max(n, Number(run.turnCount || 0));
}

// Groups runs by workspace_root, workspace groups ordered by their newest
// member so an active session's group sits near the top.
function groupRunsByWorkspace() {
  const groups = new Map();
  runs.forEach((r, idx) => {
    const ws = workspaceOf(r);
    if (!groups.has(ws)) groups.set(ws, { ws, name: workspaceName(ws), items: [] });
    groups.get(ws).items.push({ run: r, idx });
  });
  return [...groups.values()].sort((a, b) => Math.min(...a.items.map((x) => x.idx)) - Math.min(...b.items.map((x) => x.idx)));
}

function renderSidebar() {
  const el = $('runList');
  if (!runs.length) {
    el.innerHTML = '<div class="muted" style="padding:8px 10px">No conversations yet</div>';
    return;
  }
  el.innerHTML = groupRunsByWorkspace().map((g) => {
    const collapsed = collapsedWorkspaces.has(g.ws);
    const items = g.items.map(({ run: r }) => `
      <button class="run-item ${r.id === activeRunId ? 'active' : ''}" data-run="${esc(r.id)}">
        <span class="status-dot ${esc(r.status)}"></span>
        <span class="label">${esc(r.title || r.id)}</span>
        <span class="turns">${turnCountOf(r)}t</span>
      </button>`).join('');
    return `
      <div class="ws-group ${collapsed ? 'collapsed' : ''}" data-ws="${esc(g.ws)}">
        <button class="ws-head" title="${esc(g.ws)}">
          <span class="caret">&#9662;</span>
          <span class="ws-name">${esc(g.name)}</span>
          <span class="ws-count">${g.items.length}</span>
        </button>
        <div class="ws-items">${items}</div>
      </div>`;
  }).join('');
  el.querySelectorAll('.ws-head').forEach((head) => {
    head.onclick = () => {
      const group = head.closest('.ws-group');
      const ws = group.dataset.ws;
      if (collapsedWorkspaces.has(ws)) collapsedWorkspaces.delete(ws); else collapsedWorkspaces.add(ws);
      group.classList.toggle('collapsed');
    };
  });
  el.querySelectorAll('.run-item').forEach((btn) => {
    btn.onclick = () => selectRun(btn.dataset.run);
  });
}

// Topbar breadcrumb: `<workspace_name> / <session_title>`.
function renderCrumb() {
  const run = activeRun();
  $('crumbWorkspace').textContent = run ? workspaceName(workspaceOf(run)) : 'zenforge-rs';
  $('activeTitle').textContent = run ? (run.title || run.id) : 'Zenforge Console';
}

// Renders one jump dot per user turn, with the prompt as its hover tooltip.
function renderTurnRail() {
  const rail = $('turnRail');
  const inner = $('turnRailInner');
  const run = activeRun();
  const prompts = run ? (run.turns || []).map((t, i) => ({ t, i })).filter(({ t }) => t.prompt) : [];
  rail.classList.toggle('has-turns', prompts.length > 0);
  inner.innerHTML = prompts.map(({ t, i }) => `
    <button class="turn-dot ${i === activeTurnIdx ? 'active' : ''}" data-turn="${i}" aria-label="Jump to turn ${prompts.findIndex((p) => p.i === i) + 1}">
      <span class="tip">${esc(String(t.prompt).slice(0, 120))}</span>
    </button>`).join('');
  inner.querySelectorAll('.turn-dot').forEach((dot) => {
    dot.onclick = () => jumpToTurn(Number(dot.dataset.turn));
  });
}

function jumpToTurn(idx) {
  const target = $('thread').querySelector(`[data-turn-idx="${idx}"] .msg-user`);
  if (!target) return;
  // Land the turn's user message at the top of the scroll container.
  target.scrollIntoView({ behavior: 'smooth', block: 'start' });
  setActiveTurn(idx);
}

function setActiveTurn(idx) {
  if (idx === activeTurnIdx) return;
  activeTurnIdx = idx;
  document.querySelectorAll('#turnRail .turn-dot').forEach((dot) => {
    dot.classList.toggle('active', Number(dot.dataset.turn) === idx);
  });
  document.querySelectorAll('#thread .turn').forEach((t) => {
    t.classList.toggle('current', Number(t.dataset.turnIdx) === idx);
  });
}

// Highlights the dot of the turn occupying the top of the viewport.
function trackActiveTurn() {
  const wrap = $('threadWrap');
  const turns = [...$('thread').querySelectorAll('.turn')];
  if (!turns.length) { setActiveTurn(-1); return; }
  let current = -1;
  for (const t of turns) {
    if (t.offsetTop - wrap.scrollTop <= 72) current = Number(t.dataset.turnIdx);
  }
  if (current === -1) current = Number(turns[0].dataset.turnIdx);
  // At the very bottom, treat the last turn as current even if it cannot
  // reach the top.
  if (wrap.scrollTop + wrap.clientHeight >= wrap.scrollHeight - 4) {
    current = Number(turns[turns.length - 1].dataset.turnIdx);
  }
  setActiveTurn(current);
}

function renderThread() {
  const el = $('thread');
  const run = activeRun();
  renderCrumb();
  renderTurnRail();
  if (!run) {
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
    const reasoningHtml = turn.reasoning ? `
      <details class="trace">
        <summary>Thinking &middot; ${turn.reasoning.length} chars &rsaquo;</summary>
        <div class="trace-list"><div class="trace-item"><span class="tag">reasoning</span>${esc(turn.reasoning)}</div></div>
      </details>` : '';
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
      <div class="turn ${idx === activeTurnIdx ? 'current' : ''}" data-turn-idx="${idx}">
        <div class="msg-user">${esc(turn.prompt)}</div>
        <div class="msg-assistant">
          ${traceHtml}
          ${reasoningHtml}
          ${isLast ? approvalHtml : ''}
          <div class="md">${renderMarkdown(bodyContent)}</div>
          ${turn.status !== 'running' ? `<div class="msg-actions"><button data-copy-turn="${idx}">Copy</button><span>${esc(turn.status)}</span>${usageLine(turn.usage)}</div>` : ''}
        </div>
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
    case 'reasoning_delta': return '(thinking)';
    case 'run_completed': return 'completed';
    case 'run_failed': return rec.error || 'failed';
    case 'run_cancelled': return 'cancelled';
    default: return rec.prompt ? rec.prompt.slice(0, 140) : '';
  }
}

function wsOpen() { return !!ws && ws.readyState === WebSocket.OPEN; }

function wsSend(frame) {
  if (!wsOpen()) return false;
  try { ws.send(JSON.stringify(frame)); return true; } catch { return false; }
}

function approvalsUpdated() {
  const b = $('approvalCount');
  b.textContent = String(approvalsCache.length);
  b.style.display = approvalsCache.length ? '' : 'none';
  const trigger = $('inspectorApprovals');
  if (trigger) trigger.classList.toggle('has-pending', approvalsCache.length > 0);
  renderApprovalSummary();
}

// Top-of-thread live approval banner, visible regardless of the active run so
// a mobile user sees prompts pushed over /ws and can approve/deny immediately.
function renderApprovalSummary() {
  const el = $('approvalSummary');
  if (!el) return;
  if (!approvalsCache.length) { el.style.display = 'none'; el.innerHTML = ''; return; }
  const first = approvalsCache[0];
  const more = approvalsCache.length > 1 ? ` (+${approvalsCache.length - 1} more)` : '';
  el.style.display = '';
  el.innerHTML = `
    <div class="info">
      <div class="title"><svg class="ic" viewBox="0 0 24 24" aria-hidden="true" style="vertical-align:-3px;margin-right:4px"><path d="M12 3l9 16H3L12 3z"/><path d="M12 10v4M12 17h.01"/></svg>${approvalsCache.length} pending approval(s)</div>
      <div class="summary">${esc(first.kind || '')} · ${esc(first.summary || first.id || '')}${more}</div>
    </div>
    <div class="btn-row">
      <button class="btn ok" data-quick-approve="${esc(first.id)}">Approve</button>
      <button class="btn err" data-quick-deny="${esc(first.id)}">Deny</button>
    </div>`;
  el.querySelectorAll('[data-quick-approve]').forEach((b) => {
    b.onclick = () => resolveApproval(b.dataset.quickApprove, 'approved');
  });
  el.querySelectorAll('[data-quick-deny]').forEach((b) => {
    b.onclick = () => resolveApproval(b.dataset.quickDeny, 'denied');
  });
}

// Appends a device token as `?token=` / `&token=` to a URL path. The token is
// always placed after any existing query string so `?after_seq=..` is intact.
function withToken(path) {
  const token = deviceToken();
  if (!token) return path;
  return path + (path.includes('?') ? '&' : '?') + 'token=' + encodeURIComponent(token);
}

// Src/href for an artifact blob, carrying the pairing token as `?token=` so
// <img>/<a> tags authenticate on paired mobile and remote devices (fetch()
// adds the bearer header automatically, but plain element loads cannot).
function artifactUrl(id) {
  return withToken('/artifacts/' + encodeURIComponent(id));
}

// Applies one run event record to the transcript; shared by the WS `sub-run`
// stream and the SSE fallback so both transport paths stay in lockstep.
function handleRunEventRecord(run, turn, rec) {
  if (!rec || typeof rec !== 'object') return;
  if (typeof rec.seq === 'number' && rec.seq > run.lastSeq) run.lastSeq = rec.seq;
  if (rec.type === 'model_delta' && typeof rec.content === 'string') {
    turn.content = (turn.content || '') + rec.content;
    if (activeRunId === run.id) renderThread();
    return;
  }
  // Live hidden reasoning streams into its own trace entry so it is never
  // mixed into the visible assistant answer.
  if (rec.type === 'reasoning_delta' && typeof rec.content === 'string') {
    turn.reasoning = (turn.reasoning || '') + rec.content;
    if (activeRunId === run.id) renderThread();
    return;
  }
  if (!turn.events.some((e) => e.seq === rec.seq)) {
    turn.events.push({ seq: rec.seq, type: rec.type, summary: summarizeEvent(rec) });
  }
  if (rec.type === 'model_response' && rec.usage) {
    turn.usage = rec.usage;
    addUsage(rec.usage);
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
  if (activeRunId === run.id) renderThread();
}

// Baseline-SSE fallback: EventSource tail of `/runs/{id}/events`.
function startSse(run, turn, afterSeq) {
  if (sse) { sse.close(); sse = null; }
  const query = afterSeq !== null && afterSeq !== undefined ? `?after_seq=${encodeURIComponent(afterSeq)}` : '';
  sse = new EventSource(withToken(`/runs/${encodeURIComponent(run.id)}/events${query}`));
  const onEvent = (ev) => {
    try { handleRunEventRecord(run, turn, JSON.parse(ev.data)); } catch {}
  };
  ['run_started','run_resumed','run_forked','model_request','model_delta','reasoning_delta','model_response','tool_call','tool_result','context_compacted','run_completed','run_failed','run_cancelled']
    .forEach((t) => sse.addEventListener(t, onEvent));
  sse.onerror = () => {
    if (turn.status !== 'running') finishStream();
  };
}

function subscribeRun(run, turn, afterSeq) {
  if (sse) { sse.close(); sse = null; }
  $('liveDot').classList.add('on');
  if (wsOpen()) {
    activeWsRunSub = { run, turn };
    wsSend({
      op: 'subscribe', id: 'sub-run', stream: 'run',
      run_id: run.id, after_seq: afterSeq !== null && afterSeq !== undefined ? afterSeq : null,
    });
    $('liveLabel').textContent = 'WS · Streaming';
    return;
  }
  activeWsRunSub = null;
  $('liveLabel').textContent = 'Streaming';
  startSse(run, turn, afterSeq);
}

function finishStream() {
  if (wsOpen()) wsSend({ op: 'unsubscribe', id: 'sub-run' });
  activeWsRunSub = null;
  if (sse) { sse.close(); sse = null; }
  $('liveDot').classList.remove('on');
  $('liveLabel').textContent = wsOpen() ? 'WS · Connected' : 'Idle';
  refreshDrawer();
}

function handleWsFrame(frame) {
  if (!frame || typeof frame !== 'object') return;
  if (frame.op === 'ready') {
    wsReady = true;
    wsBackoff = 1000;
    $('liveDot').classList.add('on');
    $('liveLabel').textContent = 'WS · Connected';
    // Refresh the stream subscriptions the server may have dropped with the
    // previous socket: approvals and jobs snapshots plus any active run tail.
    wsSend({ op: 'subscribe', id: 'sub-approvals', stream: 'approvals' });
    wsSend({ op: 'subscribe', id: 'sub-jobs', stream: 'jobs' });
    if (activeWsRunSub && activeWsRunSub.turn.status === 'running') {
      const r = activeWsRunSub.run;
      wsSend({
        op: 'subscribe', id: 'sub-run', stream: 'run', run_id: r.id,
        after_seq: r.lastSeq >= 0 ? r.lastSeq : null,
      });
      $('liveLabel').textContent = 'WS · Streaming';
    }
    return;
  }
  if (frame.op === 'snapshot') {
    if (frame.stream === 'approvals') {
      approvalsCache = Array.isArray(frame.data) ? frame.data : [];
      approvalsUpdated();
      if (activeRun() && activeRun().status === 'running') renderThread();
      if (activeTab === 'approvals' && $('drawer').classList.contains('open')) renderDrawer();
    } else if (frame.stream === 'jobs') {
      jobsCache = Array.isArray(frame.data) ? frame.data : [];
      if (activeTab === 'jobs' && $('drawer').classList.contains('open')) renderDrawer();
    }
    return;
  }
  if (frame.op === 'event' && frame.id === 'sub-run' && frame.stream === 'run') {
    const sub = activeWsRunSub;
    if (sub && frame.run_id === sub.run.id) {
      handleRunEventRecord(sub.run, sub.turn, frame.data);
    }
    return;
  }
  if (frame.op === 'eof' && frame.id === 'sub-run') {
    finishStream();
    return;
  }
  if (frame.op === 'ack') {
    if (frame.action === 'resolve_approval' && frame.ok === false) {
      refreshApprovals().then(renderThread);
    }
    return;
  }
}

// Opens (and keeps re-opening with exponential backoff) the persistent /ws mux.
function connectWs() {
  if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) return;
  const proto = location.protocol === 'https:' ? 'wss://' : 'ws://';
  let socket;
  try { socket = new WebSocket(withToken(`${proto}${location.host}/ws`)); } catch { scheduleReconnect(); return; }
  ws = socket;
  socket.onopen = () => { wsBackoff = 1000; };
  socket.onmessage = (ev) => {
    let frame = null;
    try { frame = JSON.parse(ev.data); } catch { return; }
    handleWsFrame(frame);
  };
  socket.onclose = () => {
    if (ws !== socket) return;
    ws = null;
    wsReady = false;
    $('liveDot').classList.remove('on');
    $('liveLabel').textContent = activeWsRunSub ? 'Streaming' : 'Idle';
    // A dropped socket mid-run must not stall streaming: hand the active run
    // to the SSE tail from our last acknowledged sequence.
    if (activeWsRunSub && activeWsRunSub.turn.status === 'running') {
      const { run, turn } = activeWsRunSub;
      activeWsRunSub = null;
      $('liveLabel').textContent = 'Streaming';
      startSse(run, turn, run.lastSeq >= 0 ? run.lastSeq : null);
    }
    scheduleReconnect();
  };
  socket.onerror = () => { try { socket.close(); } catch {} };
}

function scheduleReconnect() {
  const delay = wsBackoff;
  wsBackoff = Math.min(wsBackoff * 2, 10000);
  setTimeout(connectWs, delay);
}

function selectRun(id) {
  activeRunId = id;
  activeTurnIdx = -1;
  renderSidebar();
  const run = activeRun();
  if (!run) { renderThread(); return; }
  // A persisted run loaded from GET /runs starts with no turns until its
  // transcript is restored from GET /runs/{id}/history.
  if (run.needsHistory) {
    renderThread();
    restoreHistory(run);
    return;
  }
  renderThread();
  const lastTurn = run.turns[run.turns.length - 1];
  if (lastTurn && (lastTurn.status === 'running' || !lastTurn.events.length)) {
    subscribeRun(run, lastTurn, null);
  }
}

// Fetches the full multi-turn transcript of a persisted run and rebuilds its
// turn list, then subscribes for any live tail.
async function restoreHistory(run) {
  try {
    const h = await api(`/runs/${encodeURIComponent(run.id)}/history`);
    run.turns = buildTurnsFromHistory(h.messages || []);
    run.lastSeq = typeof h.last_seq === 'number' ? h.last_seq : -1;
    run.status = h.status || run.status;
    run.title = h.title || run.title;
    if (h.workspace) run.workspace = h.workspace;
    run.turnCount = typeof h.turn_count === 'number' ? h.turn_count : run.turns.length;
    run.needsHistory = false;
    if (activeRunId === run.id) {
      renderSidebar();
      renderThread();
      const lastTurn = run.turns[run.turns.length - 1];
      if (lastTurn && lastTurn.status === 'running') {
        subscribeRun(run, lastTurn, run.lastSeq);
      }
    }
  } catch (e) {
    run.needsHistory = false;
    if (activeRunId === run.id) renderThread();
  }
}

// Pairs consecutive user/assistant history messages into turn objects the
// thread renderer expects.
function buildTurnsFromHistory(messages) {
  const turns = [];
  let current = null;
  for (const m of messages) {
    if (m.role === 'user') {
      if (current) turns.push(current);
      current = { prompt: m.content || '', content: '', reasoning: '', error: '', status: 'completed', events: [] };
    } else if (m.role === 'assistant') {
      if (!current) current = { prompt: '', content: '', reasoning: '', error: '', status: 'completed', events: [] };
      current.content = (current.content ? current.content + '\n\n' : '') + (m.content || '');
    }
  }
  if (current) turns.push(current);
  return turns;
}

// Loads persisted + in-memory conversations on startup so a page refresh
// keeps the sidebar populated.
async function loadRuns() {
  try {
    const data = await api('/runs');
    const persisted = data.runs || [];
    for (const r of persisted) {
      if (runs.some((local) => local.id === r.run_id)) {
        // Keep locally tracked turns, but refresh status/title from server.
        const local = runs.find((x) => x.id === r.run_id);
        local.title = local.title || r.title;
        local.status = r.status;
        if (r.workspace) local.workspace = r.workspace;
        continue;
      }
      runs.push({
        id: r.run_id,
        title: r.title || r.run_id,
        status: r.status || 'completed',
        lastSeq: typeof r.seq === 'number' ? r.seq : -1,
        workspace: r.workspace || '',
        turnCount: typeof r.turn_count === 'number' ? r.turn_count : 0,
        turns: [],
        needsHistory: true,
        time: '',
      });
    }
    renderSidebar();
  } catch {}
}

async function startRun() {
  const input = $('prompt');
  const prompt = input.value.trim();
  if (!prompt) return;
  input.value = '';
  input.style.height = 'auto';
  const existing = activeRun();
  const newTurn = { prompt, content: '', reasoning: '', error: '', status: 'running', events: [] };
  try {
    if (existing) {
      // Make sure a restored conversation has its history before appending.
      if (existing.needsHistory) await restoreHistory(existing);
      const afterSeq = existing.lastSeq >= 0 ? existing.lastSeq : null;
      existing.status = 'running';
      existing.turns.push(newTurn);
      existing.turnCount = existing.turns.length;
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
        status: 'running', lastSeq: -1, turns: [newTurn], turnCount: 1,
        workspace: (runtimeCfg && runtimeCfg.workspace_root) || '',
        time: new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }),
      };
      runs.unshift(run);
      activeRunId = run.id;
      resetUsage();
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
  if (wsSend({ op: 'cancel_run', run_id: run.id })) return;
  try { await api(`/runs/${encodeURIComponent(run.id)}/cancel`, { method: 'POST' }); } catch {}
}

async function resolveApproval(id, decision) {
  const body = decision === 'denied' ? { decision: 'denied', reason: 'operator denied in console' } : { decision };
  if (!wsSend({ op: 'resolve_approval', approval_id: id, decision: body.decision, reason: body.reason })) {
    await api(`/approvals/${encodeURIComponent(id)}`, {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body),
    });
  }
  await refreshApprovals();
  renderThread();
  if (activeTab === 'approvals') renderDrawer();
}

async function refreshApprovals() {
  try {
    const data = await api('/approvals');
    approvalsCache = data.approvals || [];
    approvalsUpdated();
  } catch {}
}

async function loadModelConfig() {
  try {
    const cfg = await api('/config/model');
    modelDoc = cfg;
    $('sidebarProvider').textContent = cfg.provider || 'fake';
    $('modelPillText').textContent = activeProfileLabel();
    if (cfg.reasoning_effort) $('reasoningSelect').value = cfg.reasoning_effort;
    $('cfgStatus').textContent = `${cfg.provider} · ${cfg.model || 'default'} (${cfg.api_key_set ? 'key set' : 'no key'})`;
    renderProfiles();
  } catch (e) {
    $('cfgStatus').textContent = `Error: ${e.message}`;
  }
}

function activeProfileLabel() {
  if (!modelDoc) return 'fake';
  const p = (modelDoc.profiles || []).find((x) => x.active);
  if (p) return `${p.name || p.provider} · ${p.model}`;
  return `${modelDoc.provider} · ${modelDoc.model || 'default'}`;
}

function renderProfiles() {
  const list = $('profileList');
  if (!list) return;
  const profiles = (modelDoc && modelDoc.profiles) || [];
  list.innerHTML = profiles.map((p) => `
    <div class="profile-card ${p.active ? 'active' : ''}" data-profile="${esc(p.id)}">
      <div class="profile-head">
        <span class="who">
          <span>${esc(p.name || p.id)}</span>
          ${p.active ? '<span class="badge">active</span>' : ''}
          <span class="muted">${esc(p.provider)} · ${esc(p.model)}${p.api_key_set ? '' : ' · no key'}</span>
        </span>
        <span class="btn-row">
          ${p.active ? '' : `<button class="btn" data-activate="${esc(p.id)}">Use</button>`}
          <button class="btn" data-test="${esc(p.id)}">Test</button>
          ${p.active ? '' : `<button class="btn err" data-delete="${esc(p.id)}">Delete</button>`}
        </span>
      </div>
      <div class="profile-grid">
        <label>Base URL
          <input class="field" data-field="base_url" data-id="${esc(p.id)}" value="${esc(p.base_url || '')}" />
        </label>
        <label>Model ID
          <input class="field" data-field="model" data-id="${esc(p.id)}" value="${esc(p.model || '')}" />
        </label>
        <label>API Key
          <input class="field" type="password" data-field="api_key" data-id="${esc(p.id)}" placeholder="${p.api_key_set ? 'key set — blank keeps it' : 'enter key'}" />
        </label>
        <label>Provider
          <select class="field" data-field="provider" data-id="${esc(p.id)}">
            ${['opencode','openai','anthropic','fake'].map((v) => `<option value="${v}" ${v === p.provider ? 'selected' : ''}>${v}</option>`).join('')}
          </select>
        </label>
      </div>
      <div class="btn-row"><button class="btn primary" data-save="${esc(p.id)}">Save</button></div>
    </div>
  `).join('') || '<div class="muted">No profiles yet</div>';

  list.querySelectorAll('[data-activate]').forEach((b) => {
    b.onclick = () => activateProfile(b.dataset.activate);
  });
  list.querySelectorAll('[data-delete]').forEach((b) => {
    b.onclick = () => deleteProfile(b.dataset.delete);
  });
  list.querySelectorAll('[data-test]').forEach((b) => {
    b.onclick = () => testProfile(b.dataset.test);
  });
  list.querySelectorAll('[data-save]').forEach((b) => {
    b.onclick = () => saveProfile(b.dataset.id);
  });
}

function collectProfile(id) {
  const base = (modelDoc.profiles || []).find((p) => p.id === id) || {};
  const get = (field) => {
    const el = $('profileList').querySelector(`[data-field="${field}"][data-id="${id}"]`);
    return el ? el.value.trim() : '';
  };
  return {
    id,
    name: base.name || id,
    provider: get('provider') || base.provider,
    base_url: get('base_url') || base.base_url || '',
    model: get('model') || base.model || '',
    api_key: get('api_key') || undefined,
  };
}

async function postProfiles(profiles, activeId) {
  const body = { profiles };
  if (activeId) body.active_profile = activeId;
  const cfg = await api('/config/model', {
    method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body),
  });
  modelDoc = cfg;
  $('sidebarProvider').textContent = cfg.provider;
  $('modelPillText').textContent = activeProfileLabel();
  renderProfiles();
  return cfg;
}

function profilesForSave() {
  return (modelDoc.profiles || []).map((p) => {
    const edited = collectProfile(p.id);
    const out = {
      id: p.id,
      name: p.name || p.id,
      provider: edited.provider,
      base_url: edited.base_url,
      model: edited.model,
    };
    if (edited.api_key) out.api_key = edited.api_key;
    return out;
  });
}

async function saveProfile(id) {
  $('cfgStatus').textContent = 'Saving profile...';
  try {
    const profiles = (modelDoc.profiles || []).map((p) => p.id === id ? collectProfile(p.id) : {
      id: p.id, name: p.name || p.id, provider: p.provider, base_url: p.base_url, model: p.model,
    });
    await postProfiles(profiles, modelDoc.active_profile);
    $('cfgStatus').textContent = 'Profile saved';
  } catch (e) {
    $('cfgStatus').textContent = `Error: ${e.message}`;
  }
}

async function activateProfile(id) {
  $('cfgStatus').textContent = 'Switching profile...';
  try {
    const cfg = await api('/config/model', {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ active_profile: id }),
    });
    modelDoc = cfg;
    $('sidebarProvider').textContent = cfg.provider;
    $('modelPillText').textContent = activeProfileLabel();
    renderProfiles();
    $('cfgStatus').textContent = `Active: ${activeProfileLabel()}`;
  } catch (e) {
    $('cfgStatus').textContent = `Error: ${e.message}`;
  }
}

async function deleteProfile(id) {
  $('cfgStatus').textContent = 'Deleting profile...';
  try {
    const profiles = (modelDoc.profiles || []).filter((p) => p.id !== id).map((p) => ({
      id: p.id, name: p.name || p.id, provider: p.provider, base_url: p.base_url, model: p.model,
    }));
    await postProfiles(profiles, modelDoc.active_profile);
    $('cfgStatus').textContent = 'Profile deleted';
  } catch (e) {
    $('cfgStatus').textContent = `Error: ${e.message}`;
  }
}

async function testProfile(id) {
  $('cfgStatus').textContent = 'Testing connectivity...';
  try {
    const res = await api('/config/model/test', {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ profile_id: id }),
    });
    $('cfgStatus').textContent = res.ok ? `OK: ${res.reply || 'reachable'}` : `Failed: ${res.error}`;
  } catch (e) {
    $('cfgStatus').textContent = `Error: ${e.message}`;
  }
}

async function saveNewProfile() {
  const provider = $('npProvider').value;
  const preset = PRESETS[provider] || {};
  const id = 'p' + Date.now().toString(36);
  const profile = {
    id,
    name: $('npName').value.trim() || provider,
    provider,
    base_url: $('npBaseUrl').value.trim() || preset.base_url || '',
    model: $('npModel').value.trim() || preset.model || '',
  };
  const apiKey = $('npApiKey').value.trim();
  if (apiKey) profile.api_key = apiKey;
  try {
    const profiles = (modelDoc.profiles || []).map((p) => ({
      id: p.id, name: p.name || p.id, provider: p.provider, base_url: p.base_url, model: p.model,
    }));
    profiles.push(profile);
    await postProfiles(profiles, modelDoc.active_profile);
    $('newProfileCard').style.display = 'none';
    $('npName').value = ''; $('npApiKey').value = ''; $('npBaseUrl').value = ''; $('npModel').value = '';
    $('cfgStatus').textContent = 'Profile added';
  } catch (e) {
    $('cfgStatus').textContent = `Error: ${e.message}`;
  }
}

// ---- runtime workspace / sandbox config --------------------------------
async function loadRuntimeConfig() {
  try {
    const cfg = await api('/config/runtime');
    runtimeCfg = cfg;
    $('rtWorkspace').value = cfg.workspace_root || '';
    $('rtSandbox').value = cfg.sandbox_mode || 'workspace_write';
    $('rtApproval').value = cfg.approval_mode || 'ask';
    renderRuntimeBadges();
  } catch (e) {
    // Runtime config may not be managed; leave defaults.
  }
}

function renderRuntimeBadges() {
  const ws = (runtimeCfg && runtimeCfg.workspace_root) || 'workspace';
  const mode = (runtimeCfg && runtimeCfg.sandbox_mode) || 'workspace_write';
  const approval = (runtimeCfg && runtimeCfg.approval_mode) || 'ask';
  $('workspacePath').textContent = ws.split('/').filter(Boolean).slice(-2).join('/') || ws;
  $('workspacePill').title = `Workspace: ${ws} · sandbox: ${mode} · approval: ${approval}`;
  const modeEl = $('workspaceMode');
  modeEl.textContent = mode;
  modeEl.className = 'mode-badge ' + mode;
  const composerBadge = $('composerModeBadge');
  composerBadge.textContent = `${mode} · ${approval}`;
  composerBadge.className = 'mode-badge ' + mode;
  renderWorkspaceSwitcher(ws);
}

// ---- workspace switcher + visual folder picker ---------------------------
let pickerPath = '';
let workspaceRecents = [];

function renderWorkspaceSwitcher(current) {
  const select = $('workspaceSelect');
  const pathEl = $('workspaceCurrentPath');
  if (!select) return;
  const ws = current || (runtimeCfg && runtimeCfg.workspace_root) || '';
  pathEl.textContent = ws;
  pathEl.title = ws;
  const options = [];
  if (ws) options.push(ws);
  workspaceRecents.forEach((r) => { if (r && !options.includes(r)) options.push(r); });
  select.innerHTML = options.map((p) => `<option value="${esc(p)}" ${p === ws ? 'selected' : ''}>${esc(workspaceName(p))}</option>`).join('');
}

async function selectWorkspace(path) {
  if (!path) return;
  $('cfgStatus').textContent = 'Switching workspace...';
  try {
    const cfg = await api('/config/runtime', {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ workspace_root: path }),
    });
    runtimeCfg = cfg;
    renderRuntimeBadges();
    if (!$('rtWorkspace').value) $('rtWorkspace').value = cfg.workspace_root || '';
    $('cfgStatus').textContent = `Workspace: ${cfg.workspace_root}`;
    loadRuns();
    renderCrumb();
  } catch (e) {
    $('cfgStatus').textContent = `Error: ${e.message}`;
    alert(e.message);
  }
}

async function browseWorkspace(path) {
  $('pickerStatus').textContent = 'Loading...';
  try {
    const q = path ? `?path=${encodeURIComponent(path)}` : '';
    const data = await api(`/workspaces/browse${q}`);
    pickerPath = data.current || '';
    workspaceRecents = Array.isArray(data.recent) ? data.recent : [];
    renderWorkspacePicker(data);
  } catch (e) {
    $('pickerStatus').textContent = `Error: ${e.message}`;
  }
}

function renderPickerCrumbs(path) {
  const crumbs = $('pickerCrumbs');
  const parts = String(path || '').split('/').filter(Boolean);
  let soFar = '';
  const items = parts.map((seg) => {
    soFar += '/' + seg;
    return `<button data-crumb="${esc(soFar)}">${esc(seg)}</button>`;
  });
  crumbs.innerHTML = `<button data-crumb="/" title="Root">/</button>` + items.join('');
  crumbs.querySelectorAll('[data-crumb]').forEach((b) => { b.onclick = () => browseWorkspace(b.dataset.crumb); });
}

function renderWorkspacePicker(data) {
  renderPickerCrumbs(pickerPath);
  $('pickerStatus').textContent = pickerPath;
  const recentEl = $('pickerRecent');
  const recent = (data.recent || []).filter(Boolean);
  recentEl.innerHTML = recent.length
    ? recent.map((r) => `<button data-recent="${esc(r)}" title="${esc(r)}">${esc(workspaceName(r))}</button>`).join('')
    : '<span class="muted">No recent workspaces</span>';
  recentEl.querySelectorAll('[data-recent]').forEach((b) => { b.onclick = () => browseWorkspace(b.dataset.recent); });

  const listEl = $('pickerList');
  const rows = [];
  if (data.parent) {
    rows.push(`<button class="picker-row up" data-dir="${esc(data.parent)}"><svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 19V5M5 12l7-7 7 7"/></svg><span>.. (parent folder)</span></button>`);
  }
  (data.dirs || []).forEach((d) => {
    rows.push(`<button class="picker-row" data-dir="${esc(d.path)}"><svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7z"/></svg><span>${esc(d.name)}</span></button>`);
  });
  listEl.innerHTML = rows.join('') || '<div class="muted" style="padding:8px 10px">No subfolders here — you can still select this folder.</div>';
  listEl.querySelectorAll('[data-dir]').forEach((b) => { b.onclick = () => browseWorkspace(b.dataset.dir); });
}

function openWorkspacePickerModal() {
  pickerPath = (runtimeCfg && runtimeCfg.workspace_root) || '';
  $('workspacePickerModal').showModal();
  browseWorkspace(pickerPath);
}

$('workspaceSelect').onchange = (e) => { selectWorkspace(e.target.value); };
$('openWorkspacePicker').onclick = openWorkspacePickerModal;
$('closeWorkspacePicker').onclick = () => $('workspacePickerModal').close();
$('cancelWorkspacePicker').onclick = () => $('workspacePickerModal').close();
$('pickWorkspace').onclick = async () => {
  const target = pickerPath;
  if (!target) return;
  await selectWorkspace(target);
  $('workspacePickerModal').close();
};

async function saveRuntimeConfig() {
  $('cfgStatus').textContent = 'Saving runtime config...';
  try {
    const cfg = await api('/config/runtime', {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        workspace_root: $('rtWorkspace').value.trim(),
        sandbox_mode: $('rtSandbox').value,
        approval_mode: $('rtApproval').value,
      }),
    });
    runtimeCfg = cfg;
    renderRuntimeBadges();
    $('cfgStatus').textContent = 'Runtime config saved';
  } catch (e) {
    $('cfgStatus').textContent = `Error: ${e.message}`;
  }
}

// ---- web retrieval config -----------------------------------------------
async function loadWebConfig() {
  try {
    const cfg = await api('/config/web');
    webCfg = cfg;
    $('wsSearxng').value = cfg.searxng_url || '';
    $('wsJina').checked = !!cfg.jina_fallback;
    $('wsRrf').checked = !!cfg.rrf_merge;
    $('wsFirecrawl').value = cfg.firecrawl_url || '';
    $('wsExa').placeholder = cfg.exa_api_key_set ? 'key set — blank keeps it' : 'enter key';
    $('wsTavily').placeholder = cfg.tavily_api_key_set ? 'key set — blank keeps it' : 'enter key';
    $('wsBrave').placeholder = cfg.brave_api_key_set ? 'key set — blank keeps it' : 'enter key';
    const set = (v, label) => `${label}: ${v ? 'set' : 'not set'}`;
    $('wsKeyState').textContent = [
      set(cfg.exa_api_key_set, 'Exa'),
      set(cfg.tavily_api_key_set, 'Tavily'),
      set(cfg.brave_api_key_set, 'Brave'),
    ].join(' · ');
  } catch (e) {
    $('wsKeyState').textContent = `Web config unavailable: ${e.message}`;
  }
}

function collectWebConfig() {
  const body = {
    searxng_url: $('wsSearxng').value.trim(),
    jina_fallback: $('wsJina').checked,
    rrf_merge: $('wsRrf').checked,
    firecrawl_url: $('wsFirecrawl').value.trim(),
  };
  const exa = $('wsExa').value.trim();
  const tavily = $('wsTavily').value.trim();
  const brave = $('wsBrave').value.trim();
  if (exa) body.exa_api_key = exa;
  if (tavily) body.tavily_api_key = tavily;
  if (brave) body.brave_api_key = brave;
  return body;
}

async function saveWebConfig() {
  $('cfgStatus').textContent = 'Saving web config...';
  try {
    const cfg = await api('/config/web', {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify(collectWebConfig()),
    });
    webCfg = cfg;
    $('wsExa').value = ''; $('wsTavily').value = ''; $('wsBrave').value = '';
    await loadWebConfig();
    $('cfgStatus').textContent = 'Web config saved';
  } catch (e) {
    $('cfgStatus').textContent = `Error: ${e.message}`;
  }
}

async function testWebSearch() {
  $('wsTestResult').textContent = 'Testing search...';
  try {
    const body = Object.assign({ kind: 'search' }, collectWebConfig());
    const res = await api('/config/web/test', {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
    });
    if (res.ok) {
      const first = (res.results || [])[0];
      const preview = first ? ` — ${first.title || first.url}` : '';
      $('wsTestResult').textContent = `OK: ${res.count} result(s) · provider: ${res.provider || 'none'} · ${res.elapsed_ms} ms${preview}`;
    } else {
      $('wsTestResult').textContent = `Failed after ${res.elapsed_ms} ms: ${res.error || 'unknown error'}`;
    }
  } catch (e) {
    $('wsTestResult').textContent = `Error: ${e.message}`;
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
    } else if (activeTab === 'goals') {
      await renderGoalsAndMemory(body);
    } else if (activeTab === 'jobs') {
      await renderJobsAndSchedules(body);
    } else if (activeTab === 'bots') {
      await renderBots(body);
    } else if (activeTab === 'teams') {
      await renderTeams(body);
    } else if (activeTab === 'artifacts') {
      await renderArtifacts(body);
    } else if (activeTab === 'desktop') {
      await renderDesktop(body);
    }
  } catch (e) {
    body.innerHTML = `<div class="muted">${esc(e.message)}</div>`;
  }
}

// ---- Goals & Memory: tracked goals + durable cross-conversation memories ---
async function renderGoalsAndMemory(body) {
  let goals = [];
  let memories = [];
  try { goals = ((await api('/goals')).goals) || []; } catch {}
  try { memories = ((await api('/memories')).memories) || []; } catch {}
  body.innerHTML = `
    <div class="section-label" style="padding:0 0 2px">Goals</div>
    <div class="stack">
      <input class="field" id="goalTitle" placeholder="New goal title..." />
      <button class="btn primary" id="addGoal">Add Goal</button>
    </div>
    ${goals.map((g) => `<div class="card"><div class="title">${esc(g.title)}</div><div class="sub">${esc(g.status)} &middot; ${esc(g.id)}</div></div>`).join('') || '<div class="muted">No goals yet</div>'}
    <div class="section-label" style="padding:6px 0 2px">Memories</div>
    <div class="stack">
      <input class="field" id="memText" placeholder="Store a memory note..." />
      <button class="btn primary" id="addMem">Save Memory</button>
    </div>
    ${memories.map((m) => `<div class="card"><div class="title">${esc(m.id || m.scope || 'memory')}</div><div class="sub">${esc(m.content || m.text || '')}</div></div>`).join('') || '<div class="muted">No memories yet</div>'}`;
  $('addGoal').onclick = async () => {
    const title = $('goalTitle').value.trim(); if (!title) return;
    await api('/goals', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ title }) });
    renderDrawer();
  };
  $('addMem').onclick = async () => {
    const text = $('memText').value.trim(); if (!text) return;
    await api('/memories', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ text, scope: 'user' }) });
    renderDrawer();
  };
}

// ---- Jobs & Schedules: background job snapshot + durable schedules ----------
async function renderJobsAndSchedules(body) {
  // Prefer the live WS `sub-jobs` snapshot; fall back to one HTTP read
  // until the first snapshot lands.
  if (!wsReady) {
    const d = await api('/jobs');
    jobsCache = d.jobs || [];
  }
  let schedules = [];
  try { schedules = ((await api('/schedules')).schedules) || []; } catch {}
  body.innerHTML = `
    <div class="section-label" style="padding:0 0 2px">Schedules</div>
    <div class="stack">
      <input class="field" id="schedSpec" placeholder="Spec (e.g. every 1h or */10 * * * *)" />
      <input class="field" id="schedTask" placeholder="Task prompt to run..." />
      <button class="btn primary" id="addSched">Add Schedule</button>
    </div>
    ${schedules.map((s) => `
      <div class="card">
        <div class="title">${esc(s.spec || s.id)}</div>
        <div class="sub">${esc(s.task || '')}</div>
        <div class="btn-row" style="margin-top:8px">
          <button class="btn" data-run-sched="${esc(s.task || '')}">Run Now</button>
        </div>
      </div>`).join('') || '<div class="muted">No schedules yet</div>'}
    <div class="section-label" style="padding:6px 0 2px">Background Jobs</div>
    ${(jobsCache || []).map((j) => `<div class="card"><div class="title">${esc(j.id)}</div><div class="sub">${esc(j.status)}</div></div>`).join('') || '<div class="muted">No background jobs</div>'}`;
  $('addSched').onclick = async () => {
    const spec = $('schedSpec').value.trim();
    const task = $('schedTask').value.trim();
    if (!spec || !task) return;
    await api('/schedules', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ spec, task }) });
    renderDrawer();
  };
  body.querySelectorAll('[data-run-sched]').forEach((b) => {
    b.onclick = () => { $('prompt').value = b.dataset.runSched; startRun(); };
  });
}

function refreshDrawer() { if ($('drawer').classList.contains('open')) renderDrawer(); }

// ---- Teams: preset launchers, editable task builder, DAG run history -------
const TEAM_PRESETS = {
  three: {
    label: 'Research + Critique + Synthesize',
    build: () => ([
      { id: 'research', role: 'researcher', prompt: 'Research the topic and list the key facts and open questions.' },
      { id: 'critique', role: 'critic', prompt: 'Critique the research above and flag gaps or errors.', depends_on: ['research'] },
      { id: 'synth', role: 'writer', prompt: 'Synthesize the research and critique into a concise brief.', depends_on: ['critique'] },
    ]),
  },
  dual: {
    label: 'Parallel Dual Check',
    build: () => ([
      { id: 'check_a', role: 'checker', prompt: 'Independently verify the claim and report your verdict.' },
      { id: 'check_b', role: 'checker', prompt: 'Independently verify the claim from a different angle.' },
    ]),
  },
};
function statusClass(s) {
  const v = String(s || '').toLowerCase();
  if (v === 'completed' || v === 'succeeded') return 'succeeded';
  if (v === 'failed') return 'failed';
  if (v === 'running') return 'running';
  if (v === 'skipped' || v === 'cancelled' || v === 'pending') return 'skipped';
  return '';
}
function boardMessageHtml(m) {
  const kind = String(m.kind || '').toLowerCase();
  return `<div class="board-msg">
    <span class="who">${esc(m.from || '?')} &rarr; ${esc(m.to || 'team')}</span><span class="kind ${esc(kind)}">${esc(kind || 'msg')}</span>
    <div class="body">${esc(m.body || '')}</div>
  </div>`;
}
function teamRunCardHtml(run, idx) {
  const tasks = run.results || [];
  const tasksHtml = tasks.map((t) => {
    const st = statusClass(t.status);
    const summary = t.error ? t.error : (t.summary || '');
    return `<div class="dag-task">
      <div class="dag-head">
        <span class="task-id">${esc(t.task_id || '')}</span>
        <span class="role-pill">${esc(t.role || 'worker')}</span>
        <span class="spacer"></span>
        <span class="status-badge ${esc(st)}">${esc(t.status || 'pending')}</span>
      </div>
      <div class="meta">${fmtTokens(Number(t.tokens_used || 0))} tok &middot; ${Number(t.duration_ms || 0)} ms</div>
      ${summary ? `<div class="summary${t.error ? ' err' : ''}">${esc(String(summary).slice(0, 400))}</div>` : ''}
    </div>`;
  }).join('');
  const msgs = run.board_messages || [];
  const boardHtml = msgs.length
    ? `<button class="board-toggle" data-board="${idx}">&#9656; MessageBoard (${msgs.length})</button>
       <div class="board-timeline" data-board-body="${idx}" style="display:none">${msgs.map(boardMessageHtml).join('')}</div>`
    : '';
  const metaBits = [fmtTokens(Number(run.total_tokens || 0)) + ' tok'];
  if (run.created_at) metaBits.push(String(run.created_at).replace('T', ' ').slice(0, 19));
  return `<div class="card">
    <div class="title">${esc(run.team_id || 'team')} <span class="status-badge ${esc(statusClass(run.status))}">${esc(run.status || '')}</span></div>
    <div class="sub mono" style="font-size:11px;color:var(--text-3)">${esc(metaBits.join(' · '))}</div>
    <div class="dag">${tasksHtml || '<div class="muted">No task results</div>'}</div>
    ${run.error ? `<div class="team-error">${esc(run.error)}</div>` : ''}
    ${boardHtml}
  </div>`;
}
async function renderTeams(body) {
  const d = await api('/teams');
  const runs = d.teams || [];
  body.innerHTML = `
    <div class="stack">
      <div class="section-label" style="padding:0 0 2px">Quick presets</div>
      <div class="panel-row">
        <button class="btn" data-preset="three">${esc(TEAM_PRESETS.three.label)}</button>
        <button class="btn" data-preset="dual">${esc(TEAM_PRESETS.dual.label)}</button>
      </div>
      <textarea class="field mono" id="teamTasks" rows="7" spellcheck="false"
        style="font-family:var(--mono);font-size:11.5px;line-height:1.5"></textarea>
      <div class="panel-row">
        <input class="field" id="teamConcurrency" type="number" min="1" max="8" value="3" title="max_concurrency" style="max-width:120px" />
        <input class="field" id="teamMaxTokens" type="number" min="0" placeholder="team_max_tokens" style="max-width:180px" />
      </div>
      <button class="btn primary" id="teamRunBtn">Run Team</button>
      <div id="teamStatus" class="muted"></div>
    </div>
    <div class="section-label" style="padding:4px 0 0">Recent runs</div>
    ${runs.length ? runs.map(teamRunCardHtml).join('') : '<div class="muted">No team runs yet</div>'}`;

  $('teamTasks').value = JSON.stringify(TEAM_PRESETS.three.build(), null, 2);
  body.querySelectorAll('[data-preset]').forEach((b) => {
    b.onclick = () => {
      $('teamTasks').value = JSON.stringify(TEAM_PRESETS[b.dataset.preset].build(), null, 2);
    };
  });
  body.querySelectorAll('[data-board]').forEach((b) => {
    b.onclick = () => {
      const pane = body.querySelector(`[data-board-body="${b.dataset.board}"]`);
      if (!pane) return;
      const open = pane.style.display === 'none';
      pane.style.display = open ? '' : 'none';
      b.innerHTML = (open ? '&#9662;' : '&#9656;') + ` MessageBoard (${pane.children.length})`;
    };
  });
  $('teamRunBtn').onclick = async () => {
    const status = $('teamStatus');
    let tasks;
    try {
      tasks = JSON.parse($('teamTasks').value);
      if (!Array.isArray(tasks) || !tasks.length) throw new Error('tasks must be a non-empty array');
    } catch (e) {
      status.innerHTML = `<span style="color:var(--err)">Invalid JSON: ${esc(e.message)}</span>`;
      return;
    }
    const payload = { tasks };
    const conc = Number($('teamConcurrency').value);
    if (conc >= 1) payload.max_concurrency = conc;
    const cap = Number($('teamMaxTokens').value);
    if (cap > 0) payload.team_max_tokens = cap;
    status.textContent = 'Running team DAG...';
    $('teamRunBtn').disabled = true;
    try {
      const run = await api('/teams/run', {
        method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(payload),
      });
      status.textContent = `Run ${run.status || 'done'} — ${fmtTokens(Number(run.total_tokens || 0))} tokens`;
      renderDrawer();
    } catch (e) {
      status.innerHTML = `<span style="color:var(--err)">${esc(e.message)}</span>`;
      $('teamRunBtn').disabled = false;
    }
  };
}

// ---- Artifacts gallery: thumbnail grid + file cards + lightbox -------------
function isImageArtifact(a) {
  if (String(a.mime_type || '').toLowerCase().startsWith('image/')) return true;
  return /\.(png|jpe?g|gif|webp|avif|svg)$/i.test(a.filename || '');
}
function fmtBytes(n) {
  n = Number(n || 0);
  if (n < 1024) return n + ' B';
  if (n < 1024 * 1024) return (n / 1024).toFixed(1) + ' KB';
  return (n / (1024 * 1024)).toFixed(1) + ' MB';
}
function openArtifactLightbox(a) {
  const dlg = $('artifactLightbox');
  $('lightboxImg').innerHTML = `<img src="${esc(artifactUrl(a.id))}" alt="${esc(a.filename || a.id)}" />`;
  $('lightboxMeta').innerHTML = `
    <span class="lb-name">${esc(a.filename || a.id)}</span>
    <span class="lb-detail">${esc(a.mime_type || '')} &middot; ${fmtBytes(a.size_bytes)}</span>
    <span class="lb-detail">sha256:${esc(String(a.sha256 || '').slice(0, 16))}</span>
    <a class="btn" href="${esc(artifactUrl(a.id))}" download="${esc(a.filename || a.id)}">Download</a>`;
  if (!dlg.open) dlg.showModal();
}
async function renderArtifacts(body) {
  let list = [];
  try {
    const d = await api('/artifacts');
    list = (d.artifacts || []).slice().reverse();
  } catch (e) {
    body.innerHTML = `<div class="muted">${esc(e.message)}</div>`;
    return;
  }
  const cards = list.map((a) => {
    if (isImageArtifact(a)) {
      return `<button class="artifact-thumb" data-art="${esc(a.id)}" title="${esc(a.filename || a.id)}">
        <img src="${esc(artifactUrl(a.id))}" alt="${esc(a.filename || a.id)}" loading="lazy" />
        <span class="thumb-label">${esc(a.filename || a.id)}</span>
      </button>`;
    }
    return `<button class="artifact-file" data-art="${esc(a.id)}" data-file="1" title="${esc(a.filename || a.id)}">
      <span class="af-icon"><svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8l-5-5z"/><path d="M14 3v5h5"/></svg></span>
      <span class="af-name">${esc(a.filename || a.id)}</span>
      <span class="af-meta">${esc(a.mime_type || '')}</span>
      <span class="af-meta">${fmtBytes(a.size_bytes)} &middot; ${esc(String(a.sha256 || '').slice(0, 10))}</span>
    </button>`;
  }).join('');
  body.innerHTML = `
    <div class="section-label" style="padding:0 0 2px">${list.length} artifact${list.length === 1 ? '' : 's'}</div>
    <div class="artifact-grid">${cards || '<div class="muted">No artifacts yet</div>'}</div>`;
  body.querySelectorAll('[data-art]').forEach((b) => {
    b.onclick = () => {
      const a = list.find((x) => x.id === b.dataset.art);
      if (!a) return;
      if (isImageArtifact(a) && b.dataset.file !== '1') {
        openArtifactLightbox(a);
      } else {
        window.open(artifactUrl(a.id), '_blank');
      }
    };
  });
}

// ---- Desktop: live status, screenshot capture, kill switch -----------------
async function renderDesktop(body) {
  let status = { enabled: false, killed: false, browser_enabled: false, platform: 'unknown' };
  try {
    status = await api('/computer/status');
  } catch { /* keep defaults */ }
  computerUseState = { enabled: !!status.enabled, killed: !!status.killed };
  renderComputerUsePill();
  const dot = (on, yes, no, dangerWhenOff) => on
    ? `<span class="sc-value ${dangerWhenOff ? 'warn' : 'on'}">${yes}</span>`
    : `<span class="sc-value ${dangerWhenOff ? 'danger' : 'off'}">${no}</span>`;
  body.innerHTML = `
    <div class="status-grid">
      <div class="status-cell"><div class="sc-label">Browser MCP</div>${dot(status.browser_enabled, 'On', 'Off')}</div>
      <div class="status-cell"><div class="sc-label">Desktop Control</div>${dot(status.enabled, 'Enabled', 'Disabled')}</div>
      <div class="status-cell"><div class="sc-label">Kill Switch</div>${status.killed
        ? '<span class="sc-value danger">Active</span>'
        : '<span class="sc-value on">Ready</span>'}</div>
      <div class="status-cell"><div class="sc-label">Platform</div><span class="sc-value">${esc(status.platform || 'unknown')}</span></div>
    </div>
    <button class="btn primary" id="shotBtn"${status.enabled && !status.killed ? '' : ' disabled'}>Capture Screenshot</button>
    <button class="btn ${status.killed ? 'ok' : 'err'}" id="killBtn"${status.enabled ? '' : ' disabled'}>${status.killed ? 'Resume Desktop' : 'Stop Desktop'}</button>
    <div id="desktopStatus" class="muted"></div>
    <div class="shot-preview" id="shotPreview"></div>`;

  $('shotBtn').onclick = async () => {
    const st = $('desktopStatus');
    st.textContent = 'Capturing screenshot...';
    $('shotBtn').disabled = true;
    try {
      const res = await api('/computer/screenshot', { method: 'POST' });
      if (res.artifact_id) {
        $('shotPreview').innerHTML = `<img src="${esc(artifactUrl(res.artifact_id))}" alt="Desktop screenshot" />`;
        $('shotPreview').querySelector('img').onclick = () => openArtifactLightbox({
          id: res.artifact_id, filename: 'desktop-screenshot.png', mime_type: 'image/png',
        });
        st.textContent = 'Screenshot captured';
      } else {
        st.textContent = res.output || 'Screenshot captured';
      }
    } catch (e) {
      st.innerHTML = `<span style="color:var(--err)">${esc(e.message)}</span>`;
    } finally {
      $('shotBtn').disabled = false;
    }
  };
  $('killBtn').onclick = async () => {
    await toggleComputerUse();
    renderDesktop(body);
  };
}

function renderBotActivity(botId) {
  const entries = botActivityCache[botId] || [];
  if (!entries.length) return '<div class="muted">No activity yet</div>';
  return `<div class="stack" style="margin-top:8px">${entries.slice(0, 8).map((a) => `
    <div class="sub">
      <strong>${esc(a.status)}</strong> &middot; ${esc(a.trigger || '')} &middot; ${esc((a.started_at || '').slice(0, 19))}
      ${a.run_id ? `&middot; run <span class="mono">${esc(a.run_id)}</span>` : ''}
      ${a.summary ? `<br>${esc(a.summary)}` : ''}
      ${a.error ? `<br>${esc(a.error)}` : ''}
    </div>`).join('')}</div>`;
}

function renderBotMemories(botId) {
  const entries = botMemoriesCache[botId];
  if (!entries) return '<div class="muted">No memories yet</div>';
  if (!entries.length) return '<div class="muted">No memories yet</div>';
  return `<div class="stack">${entries.map((m) => `
    <div class="sub">
      <strong>${esc(m.scope || 'project')}</strong>${m.created_at ? ` &middot; ${esc(String(m.created_at).slice(0, 19))}` : ''}
      <br>${esc(m.text || m.content || '')}
      ${Array.isArray(m.tags) && m.tags.length ? `<br><span class="muted">tags: ${esc(m.tags.join(', '))}</span>` : ''}
    </div>`).join('')}</div>`;
}

let botMemoriesCache = {};
let botEditing = null;

async function renderBots(body) {
  const d = await api('/bots');
  const list = d.bots || [];
  body.innerHTML = `
    <div class="stack" id="botForm">
      <input class="field" id="botName" placeholder="Bot name" />
      <textarea class="field" id="botInstructions" rows="3" placeholder="Instructions for the bot..."></textarea>
      <input class="field" id="botSchedule" placeholder="Schedule (optional, e.g. every 1h or @daily)" />
      <label class="muted" style="display:flex;align-items:center;gap:6px">
        <input type="checkbox" id="botOverlap" /> Allow overlap (start even if already running)
      </label>
      <button class="btn primary" id="addBot">Create Bot</button>
    </div>
    ${list.map((b) => `
      <div class="card" data-bot="${esc(b.id)}">
        <div class="title">${esc(b.name || b.id)} <span class="badge ${b.enabled ? 'ok' : ''}">${b.enabled ? 'enabled' : 'disabled'}</span></div>
        <div class="sub">namespace: ${esc(b.memory_namespace || b.id)}${b.schedule_spec ? ` &middot; schedule: ${esc(b.schedule_spec)}` : ''}</div>
        ${b.last_scheduled_at ? `<div class="sub">last scheduled: ${esc(String(b.last_scheduled_at).slice(0, 19).replace('T', ' '))}</div>` : ''}
        <div class="btn-row" style="margin-top:8px">
          <button class="btn ok" data-bot-run="${esc(b.id)}">Run Now</button>
          <button class="btn" data-bot-toggle="${esc(b.id)}" data-bot-enabled="${b.enabled ? '1' : '0'}">${b.enabled ? 'Disable' : 'Enable'}</button>
          <button class="btn" data-bot-edit="${esc(b.id)}">Edit</button>
          <button class="btn" data-bot-memories="${esc(b.id)}">Memories</button>
          <button class="btn" data-bot-activity="${esc(b.id)}">Activity</button>
          <button class="btn err" data-bot-delete="${esc(b.id)}">Delete</button>
        </div>
        <div class="bot-edit" data-bot-edit-body="${esc(b.id)}" style="display:none">
          <div class="stack">
            <input class="field" data-e-name="${esc(b.id)}" placeholder="Bot name" value="${esc(b.name || '')}" />
            <input class="field" data-e-desc="${esc(b.id)}" placeholder="Description (optional)" value="${esc(b.description || '')}" />
            <textarea class="field" data-e-instructions="${esc(b.id)}" rows="3" placeholder="Instructions...">${esc(b.instructions || '')}</textarea>
            <input class="field" data-e-schedule="${esc(b.id)}" placeholder="Schedule (optional)" value="${esc(b.schedule_spec || '')}" />
            <label class="muted" style="display:flex;align-items:center;gap:6px">
              <input type="checkbox" data-e-overlap="${esc(b.id)}" ${b.allow_overlap ? 'checked' : ''} /> Allow overlap
            </label>
            <div class="btn-row">
              <button class="btn primary" data-bot-save="${esc(b.id)}">Save</button>
              <button class="btn" data-bot-cancel="${esc(b.id)}">Cancel</button>
            </div>
          </div>
        </div>
        <div class="bot-memories" data-bot-memories-body="${esc(b.id)}" style="display:none">${botMemoriesCache[b.id] ? renderBotMemories(b.id) : ''}</div>
        <div data-bot-activity-body="${esc(b.id)}">${botActivityCache[b.id] ? renderBotActivity(b.id) : ''}</div>
      </div>`).join('') || '<div class="muted">No bots yet</div>'}`;

  $('addBot').onclick = async () => {
    const name = $('botName').value.trim();
    const instructions = $('botInstructions').value.trim();
    if (!name) return;
    const payload = { name, instructions, allow_overlap: $('botOverlap').checked };
    const spec = $('botSchedule').value.trim();
    if (spec) payload.schedule_spec = spec;
    try {
      await api('/bots', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(payload) });
      renderDrawer();
    } catch (e) {
      alert(e.message);
    }
  };

  body.querySelectorAll('[data-bot-run]').forEach((b) => {
    b.onclick = async () => {
      try {
        const res = await api(`/bots/${encodeURIComponent(b.dataset.botRun)}/trigger`, {
          method: 'POST', headers: { 'content-type': 'application/json' }, body: '{}',
        });
        if (res && res.run_id) {
          await loadRuns();
          selectRun(res.run_id);
          $('drawer').classList.remove('open');
        }
        renderDrawer();
      } catch (e) {
        alert(e.message);
        renderDrawer();
      }
    };
  });

  body.querySelectorAll('[data-bot-toggle]').forEach((b) => {
    b.onclick = async () => {
      const enabled = b.dataset.botEnabled !== '1';
      await api(`/bots/${encodeURIComponent(b.dataset.botToggle)}/toggle`, {
        method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ enabled }),
      });
      renderDrawer();
    };
  });

  body.querySelectorAll('[data-bot-edit]').forEach((b) => {
    b.onclick = () => {
      const id = b.dataset.botEdit;
      botEditing = botEditing === id ? null : id;
      body.querySelectorAll('[data-bot-edit-body]').forEach((el) => {
        el.style.display = el.dataset.botEditBody === botEditing ? '' : 'none';
      });
    };
  });

  body.querySelectorAll('[data-bot-cancel]').forEach((b) => {
    b.onclick = () => {
      botEditing = null;
      const pane = body.querySelector(`[data-bot-edit-body="${b.dataset.botCancel}"]`);
      if (pane) pane.style.display = 'none';
    };
  });

  body.querySelectorAll('[data-bot-save]').forEach((b) => {
    b.onclick = async () => {
      const id = b.dataset.botSave;
      const val = (attr) => {
        const el = body.querySelector(`[${attr}="${CSS.escape(id)}"]`);
        return el ? el.value : '';
      };
      const payload = {
        name: val('data-e-name'),
        description: val('data-e-desc'),
        instructions: val('data-e-instructions'),
        schedule_spec: val('data-e-schedule'),
        allow_overlap: (body.querySelector(`[data-e-overlap="${CSS.escape(id)}"]`) || {}).checked || false,
      };
      try {
        await api(`/bots/${encodeURIComponent(id)}`, {
          method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(payload),
        });
        botEditing = null;
        renderDrawer();
      } catch (e) {
        alert(e.message);
      }
    };
  });

  body.querySelectorAll('[data-bot-memories]').forEach((b) => {
    b.onclick = async () => {
      const id = b.dataset.botMemories;
      const bot = list.find((x) => x.id === id) || {};
      const namespace = bot.memory_namespace || id;
      try {
        const res = await api(`/memories?scope=project&project=${encodeURIComponent(namespace)}`);
        botMemoriesCache[id] = res.memories || [];
      } catch (e) {
        alert(e.message);
        return;
      }
      renderDrawer();
      const pane = $('drawerBody').querySelector(`[data-bot-memories-body="${CSS.escape(id)}"]`);
      if (pane) { pane.style.display = ''; pane.innerHTML = renderBotMemories(id); }
    };
  });

  body.querySelectorAll('[data-bot-activity]').forEach((b) => {
    b.onclick = async () => {
      const id = b.dataset.botActivity;
      try {
        const res = await api(`/bots/${encodeURIComponent(id)}/activity`);
        botActivityCache[id] = (res.activity || []).slice().reverse();
      } catch (e) {
        alert(e.message);
      }
      renderDrawer();
    };
  });

  body.querySelectorAll('[data-bot-delete]').forEach((b) => {
    b.onclick = async () => {
      await api(`/bots/${encodeURIComponent(b.dataset.botDelete)}`, { method: 'DELETE' });
      delete botActivityCache[b.dataset.botDelete];
      delete botMemoriesCache[b.dataset.botDelete];
      renderDrawer();
    };
  });
}

// Keeps the portal'd inspector drawer to the right edge of the stage so it
// never covers the composer and reflows when a topbar toggle opens it.
const stageEl = document.querySelector('.stage');
function positionDrawer() {
  const el = $('drawer');
  const rect = stageEl.getBoundingClientRect();
  el.style.top = innerWidth > 768 ? Math.max(0, rect.top) + 'px' : '46px';
  el.style.right = innerWidth > 768 ? Math.max(0, innerWidth - rect.right) + 'px' : '0';
}
addEventListener('resize', positionDrawer);

function syncDrawerTabs() {
  const tabs = $('drawerTabs');
  let bots = tabs.querySelector('[data-tab="bots"]');
  if (activeTab === 'bots') {
    if (!bots) {
      bots = document.createElement('button');
      bots.className = 'tab-btn';
      bots.dataset.tab = 'bots';
      bots.innerHTML = '<svg class="ic" viewBox="0 0 24 24" aria-hidden="true"><rect x="5" y="8" width="14" height="11" rx="3"/><path d="M12 8V5M9 5h6M9 13h.01M15 13h.01M9 16.5h6"/></svg><span>Bots</span>';
      bots.onclick = () => openDrawerTab('bots');
      tabs.appendChild(bots);
    }
  } else if (bots) {
    bots.remove();
  }
  tabs.querySelectorAll('.tab-btn').forEach((b) => b.classList.toggle('active', b.dataset.tab === activeTab));
}

function openDrawerTab(tab) {
  activeTab = tab;
  syncDrawerTabs();
  positionDrawer();
  $('drawer').classList.add('open');
  $('toggleDrawer').classList.add('active');
  const botsBtn = $('openBots');
  if (botsBtn) botsBtn.classList.toggle('active', tab === 'bots');
  renderDrawer();
}

// Wire events
$('newChat').onclick = () => { activeRunId = null; activeTurnIdx = -1; finishStream(); renderSidebar(); renderThread(); $('prompt').focus(); };
// Scroll-driven rail highlight; also keeps the bottom turn authoritatively
// current once the newest user message is docked at the viewport end.
$('threadWrap').addEventListener('scroll', trackActiveTurn, { passive: true });
$('sendBtn').onclick = startRun;
$('stopBtn').onclick = cancelActiveRun;
const SLASH_COMMANDS = [
  { cmd: '/new', desc: 'Start a new conversation', run: () => $('newChat').click() },
  { cmd: '/model', desc: 'Manage Model Profiles & test connection', run: () => openSettings('models') },
  { cmd: '/workspace', desc: 'Configure Workspace, Sandbox & Approval mode', run: () => openSettings('runtime') },
  { cmd: '/memory', desc: 'Inspect or save durable cross-conversation memories', run: () => openDrawerTab('goals') },
  { cmd: '/schedule', desc: 'Create or trigger scheduled tasks', run: () => openDrawerTab('jobs') },
  { cmd: '/goal', desc: 'Inspect or create tracked goals', run: () => openDrawerTab('goals') },
  { cmd: '/bots', desc: 'Manage personal agent bots', run: () => openDrawerTab('bots') },
  { cmd: '/team', desc: 'Launch or inspect multi-agent team DAG runs', run: () => openDrawerTab('teams') },
  { cmd: '/artifacts', desc: 'Browse captured images and generated artifacts', run: () => openDrawerTab('artifacts') },
  { cmd: '/desktop', desc: 'Desktop computer-use status, screenshot & kill switch', run: () => openDrawerTab('desktop') },
  { cmd: '/approvals', desc: 'Review pending tool approvals', run: () => openDrawerTab('approvals') },
  { cmd: '/search', desc: 'Ask agent to search the web using web_search', insert: 'Use web_search to look up ' },
  { cmd: '/review', desc: 'Ask agent to review recent workspace changes', insert: 'Inspect git status and review recent workspace changes.' },
];
let slashIdx = 0;
let slashFiltered = [];

function hideSlash() {
  $('slashMenu').classList.remove('open');
  slashFiltered = [];
}

function execSlash(item) {
  hideSlash();
  if (item.run) {
    $('prompt').value = '';
    item.run();
  } else if (item.insert) {
    $('prompt').value = item.insert;
    $('prompt').focus();
  }
}

function updateSlashMenu() {
  const val = $('prompt').value;
  if (!val.startsWith('/') || val.includes('\n')) { hideSlash(); return; }
  const q = val.trim().toLowerCase();
  slashFiltered = SLASH_COMMANDS.filter((c) => c.cmd.startsWith(q));
  if (!slashFiltered.length) { hideSlash(); return; }
  slashIdx = Math.min(slashIdx, slashFiltered.length - 1);
  const menu = $('slashMenu');
  menu.innerHTML = slashFiltered.map((c, i) => `
    <button class="slash-item ${i === slashIdx ? 'active' : ''}" data-sidx="${i}">
      <span class="cmd">${esc(c.cmd)}</span>
      <span class="desc">${esc(c.desc)}</span>
    </button>`).join('');
  menu.classList.add('open');
  menu.querySelectorAll('.slash-item').forEach((b) => {
    b.onclick = () => execSlash(slashFiltered[Number(b.dataset.sidx)]);
  });
}

$('prompt').addEventListener('keydown', (e) => {
  if ($('slashMenu').classList.contains('open') && slashFiltered.length) {
    if (e.key === 'ArrowDown') { e.preventDefault(); slashIdx = (slashIdx + 1) % slashFiltered.length; updateSlashMenu(); return; }
    if (e.key === 'ArrowUp') { e.preventDefault(); slashIdx = (slashIdx - 1 + slashFiltered.length) % slashFiltered.length; updateSlashMenu(); return; }
    if (e.key === 'Escape') { e.preventDefault(); hideSlash(); return; }
    if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); execSlash(slashFiltered[slashIdx]); return; }
  }
  if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); startRun(); }
});
$('prompt').addEventListener('input', (e) => {
  e.target.style.height = 'auto';
  e.target.style.height = Math.min(e.target.scrollHeight, 200) + 'px';
  updateSlashMenu();
});
$('toggleDrawer').onclick = () => {
  const open = $('drawer').classList.toggle('open');
  $('toggleDrawer').classList.toggle('active', open);
  const botsBtn = $('openBots');
  if (botsBtn) botsBtn.classList.toggle('active', open && activeTab === 'bots');
  if (open) { positionDrawer(); syncDrawerTabs(); renderDrawer(); }
};
$('inspectorApprovals').onclick = () => openDrawerTab('approvals');
document.querySelectorAll('[data-drawer]').forEach((b) => { b.onclick = () => openDrawerTab(b.dataset.drawer); });
document.querySelectorAll('.tab-btn').forEach((b) => { b.onclick = () => openDrawerTab(b.dataset.tab); });
// The workspace switcher lives under the collapsed mobile sidebar, so tapping
// any workspace control closes the slide-over first.
$('workspaceSwitcher').addEventListener('click', closeSidebar);

function showModalTab(tab) {
  modalTab = tab;
  document.querySelectorAll('.modal-tab').forEach((b) => b.classList.toggle('active', b.dataset.mtab === tab));
  $('pane-models').classList.toggle('active', tab === 'models');
  $('pane-workspace').classList.toggle('active', tab === 'workspace');
  $('pane-web').classList.toggle('active', tab === 'web');
  $('pane-devices').classList.toggle('active', tab === 'devices');
  if (tab === 'devices') loadDevices();
}

// ---- Devices: pairing + revoke ------------------------------------------
async function loadDevices() {
  const list = $('deviceList');
  if (!list) return;
  try {
    const data = await api('/devices');
    const devices = data.devices || [];
    list.innerHTML = devices.length ? devices.map((d) => `
      <div class="device-card">
        <div class="who">
          <span class="name">${esc(d.name || 'Unnamed device')}</span>
          <span class="meta">${esc(d.id ? d.id.slice(0, 8) : '')}${d.created_at ? ' · ' + esc(d.created_at) : ''}${d.last_seen_at ? ' · seen ' + esc(d.last_seen_at) : ''}</span>
        </div>
        <button class="btn err" data-revoke="${esc(d.id)}">Revoke</button>
      </div>`).join('') : '<div class="muted">No paired devices yet</div>';
    list.querySelectorAll('[data-revoke]').forEach((b) => {
      b.onclick = () => revokeDevice(b.dataset.revoke);
    });
  } catch (e) {
    list.innerHTML = `<div class="muted">${esc(e.message)}</div>`;
  }
}

async function revokeDevice(id) {
  $('cfgStatus').textContent = 'Revoking device...';
  try {
    await api('/devices/' + encodeURIComponent(id), { method: 'DELETE' });
    $('cfgStatus').textContent = 'Device revoked';
    loadDevices();
  } catch (e) {
    $('cfgStatus').textContent = `Error: ${e.message}`;
  }
}

let pairCodeValue = '';
let pairPortValue = '8787';
let pairDefaultHost = '';
let pairQrTimer = 0;

// Normalizes a host[:port] the operator typed into an `authority`, adding
// the server's port when none was given.
function pairAuthority(raw) {
  const host = (raw || '').trim();
  if (!host) return '';
  if (host.startsWith('[')) {
    return host.includes(']:') ? host : `${host}:${pairPortValue}`;
  }
  return host.includes(':') ? host : `${host}:${pairPortValue}`;
}

// Rebuilds the pair link from the editable host field and the active code,
// then refreshes the QR card (debounced) when the host differs from default.
function applyPairHost() {
  const raw = ($('pairHost').value || '').trim();
  const authority = pairAuthority(raw);
  const hasPort = raw.includes(':') && !(raw.startsWith('[') && !raw.includes(']:'));
  $('pairSuffix').textContent = hasPort ? '' : `:${pairPortValue}`;
  const url = authority ? `http://${authority}/?pair=${pairCodeValue}` : '';
  $('pairUrl').textContent = url;
  if (!url) return;
  clearTimeout(pairQrTimer);
  pairQrTimer = setTimeout(async () => {
    try {
      const qr = await api('/pairing/qr', {
        method: 'POST', headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ url }),
      });
      if (qr.qr_svg && $('pairUrl').textContent === url) $('pairQr').innerHTML = qr.qr_svg;
    } catch {}
  }, 180);
}

async function startPairing() {
  $('cfgStatus').textContent = 'Starting pairing...';
  try {
    const res = await api('/pairing/start', {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: '{}',
    });
    pairCodeValue = res.code || '';
    const origin = new URL(location.origin);
    pairPortValue = origin.port || (origin.protocol === 'https:' ? '443' : '80');
    pairDefaultHost = res.lan_ip || origin.hostname;
    $('pairHost').value = pairDefaultHost;
    $('pairQr').innerHTML = res.qr_svg || '';
    $('pairResult').style.display = '';
    $('pairCode').textContent = res.code || '------';
    applyPairHost();
    if (res.expires_at) {
      const when = new Date(res.expires_at);
      $('pairExpiry').textContent = `Expires at ${isNaN(when.getTime()) ? res.expires_at : when.toLocaleTimeString()}`;
    } else {
      $('pairExpiry').textContent = '';
    }
    $('cfgStatus').textContent = 'Pairing code ready — scan the QR or open the link on your phone';
  } catch (e) {
    $('cfgStatus').textContent = `Error: ${e.message}`;
  }
}
$('pairHost').addEventListener('input', applyPairHost);

function showPairToast(msg, isErr) {
  const el = $('pairToast');
  el.textContent = msg;
  el.classList.toggle('err', !!isErr);
  el.classList.add('show');
  setTimeout(() => el.classList.remove('show'), 3200);
}

// Completes a `?pair=123456` (QR link) or `#pair=123456` link opened on a
// mobile browser: exchanges the code for a device token, saves it, strips the
// param, reconnects and reloads.
async function completePairFromHash() {
  const fromQuery = new URLSearchParams(location.search).get('pair');
  const fromHash = location.hash.match(/^#pair=(\d{6})$/)?.[1];
  const code = /^\d{6}$/.test(fromQuery || '') ? fromQuery : fromHash;
  if (!code) return;
  const deviceName = (navigator.userAgent || '').slice(0, 48) || 'Mobile Browser';
  try {
    const res = await api('/pairing/complete', {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ code, device_name: deviceName }),
    });
    if (!res.token) throw new Error('no token returned');
    setDeviceToken(res.token);
    history.replaceState(null, '', location.pathname + location.search);
    showPairToast('Device paired — connected', false);
  } catch (e) {
    history.replaceState(null, '', location.pathname + location.search);
    showPairToast(`Pairing failed: ${e.message}`, true);
  }
}

const openModal = () => {
  loadModelConfig();
  loadRuntimeConfig();
  loadWebConfig();
  showModalTab(modalTab);
  if (modalTab === 'devices') loadDevices();
  $('settingsModal').showModal();
};
$('pairStart').onclick = startPairing;
$('pairCopy').onclick = () => {
  const url = $('pairUrl').textContent || '';
  navigator.clipboard?.writeText(url);
  $('pairCopy').textContent = 'Copied';
  setTimeout(() => { $('pairCopy').textContent = 'Copy'; }, 1200);
};

// Mobile drawer: hamburger opens the sidebar, backdrop closes it.
function closeSidebar() {
  $('sidebar').classList.remove('open');
  $('sidebarBackdrop').classList.remove('open');
}
$('menuBtn').onclick = () => {
  $('sidebar').classList.toggle('open');
  $('sidebarBackdrop').classList.toggle('open');
};
$('sidebarBackdrop').onclick = closeSidebar;
// Tapping a conversation/action in the drawer closes it on mobile.
$('sidebar').addEventListener('click', (e) => {
  if (e.target.closest('.run-item, .nav-item, .new-btn')) closeSidebar();
});
$('openSettings').onclick = openModal;
$('closeSettings').onclick = () => $('settingsModal').close();
$('cancelSettings').onclick = () => $('settingsModal').close();
document.querySelectorAll('.modal-tab').forEach((b) => { b.onclick = () => showModalTab(b.dataset.mtab); });

// Quick profile switcher capsule: opens Settings on the Models tab.
$('modelPill').onclick = () => { modalTab = 'models'; openModal(); };

$('addProfile').onclick = () => { $('newProfileCard').style.display = ''; };
$('npCancel').onclick = () => { $('newProfileCard').style.display = 'none'; };
$('npSave').onclick = saveNewProfile;
$('npProvider').onchange = () => {
  const p = PRESETS[$('npProvider').value];
  if (p) { $('npBaseUrl').value = p.base_url; $('npModel').value = p.model; }
};
$('rtSave').onclick = saveRuntimeConfig;
$('wsSave').onclick = saveWebConfig;
$('wsTest').onclick = testWebSearch;

$('reasoningSelect').onchange = async () => {
  const effort = $('reasoningSelect').value;
  try {
    const cfg = await api('/config/model', {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ reasoning_effort: effort }),
    });
    modelDoc = cfg;
    $('cfgStatus').textContent = `Reasoning: ${effort}`;
  } catch (e) { $('cfgStatus').textContent = `Error: ${e.message}`; }
};

// Desktop computer-use kill switch: shown only when the server enables it.
let computerUseState = { enabled: false, killed: false };
function renderComputerUsePill() {
  const pill = $('cuPill');
  if (!pill) return;
  if (!computerUseState.enabled) { pill.style.display = 'none'; return; }
  pill.style.display = 'inline-flex';
  const stopped = !!computerUseState.killed;
  pill.textContent = stopped ? 'Resume Desktop' : 'Stop Desktop';
  pill.classList.toggle('resume', stopped);
  pill.title = stopped
    ? 'Desktop computer-use is stopped — click to resume'
    : 'Click to stop all desktop computer-use tools immediately';
}
async function loadComputerUseStatus() {
  try {
    const d = await api('/computer/status');
    computerUseState = { enabled: !!d.enabled, killed: !!d.killed };
  } catch { computerUseState = { enabled: false, killed: false }; }
  renderComputerUsePill();
}
async function toggleComputerUse() {
  const target = computerUseState.killed ? '/computer/resume' : '/computer/kill';
  try {
    const d = await api(target, { method: 'POST' });
    computerUseState = { enabled: d.enabled !== undefined ? !!d.enabled : computerUseState.enabled, killed: !!d.killed };
  } catch (e) { console.error('computer-use toggle failed', e); }
  renderComputerUsePill();
}
$('cuPill').onclick = toggleComputerUse;

// Artifact lightbox: close on the button, backdrop click, or Escape.
$('lightboxClose').onclick = () => $('artifactLightbox').close();
$('artifactLightbox').addEventListener('click', (e) => {
  if (e.target === e.currentTarget) e.currentTarget.close();
});

// Complete a pairing link first (mobile arrives with `#pair=123456`), then
// load the console with the newly stored device token.
completePairFromHash().finally(() => {
  loadModelConfig();
  loadRuntimeConfig();
  loadWebConfig();
  loadComputerUseStatus();
  loadRuns();
  refreshApprovals();
  renderTokenMeter();
  renderSidebar();
  renderThread();
  connectWs();
});
// HTTP polling only kicks in when the WS mux is down; while it is open the
// `sub-approvals` snapshot stream is the source of truth.
setInterval(() => { if (!wsOpen()) refreshApprovals(); }, 4000);
</script>
</body>
</html>
"##;

/// Handler for `GET /`: serves the embedded console HTML.
pub(crate) async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}
