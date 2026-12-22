// Protocol + path-rewriting tests. Run with: node --test src/protocol.test.mjs
// Uses Node's native TypeScript stripping (Node >= 22.6), so no npm install is needed.

import { test } from "node:test";
import assert from "node:assert/strict";

import {
  parseHostRoute,
  parseRelayRoute,
  applyRelayPath,
  rewriteRelayPath,
  extractHostSecret,
  encodeBase64,
  decodeBase64,
  encodeFrame,
  decodeFrame,
  forwardableHeaders,
  buildResponseHeaders,
  bareHostRedirectTarget,
} from "./index.ts";

test("rewrites relay paths: /r/host123/runs?x=1 -> /runs?x=1", () => {
  assert.equal(rewriteRelayPath("/r/host123/runs", "?x=1"), "/runs?x=1");
});

test("rewrites bare host path to root: /r/host123 -> /", () => {
  assert.equal(rewriteRelayPath("/r/host123", ""), "/");
  assert.equal(rewriteRelayPath("/r/host123/", ""), "/");
});

test("preserves query strings on the root path", () => {
  assert.equal(rewriteRelayPath("/r/host123", "?a=1&b=2"), "/?a=1&b=2");
});

test("preserves nested paths", () => {
  assert.equal(rewriteRelayPath("/r/host123/api/v1/chat/stream", ""), "/api/v1/chat/stream");
});

test("decodes percent-encoded host ids", () => {
  assert.deepEqual(parseRelayRoute("/r/host%20123/runs"), { hostId: "host 123", rest: "runs" });
});

test("rejects malformed relay paths", () => {
  assert.equal(rewriteRelayPath("/health", ""), null);
  assert.equal(rewriteRelayPath("/r/", ""), null);
  assert.equal(parseRelayRoute("/r"), null);
});

test("parses host routes", () => {
  assert.deepEqual(parseHostRoute("/host/abc"), { hostId: "abc" });
  assert.deepEqual(parseHostRoute("/host/abc/"), { hostId: "abc" });
  assert.equal(parseHostRoute("/host/abc/extra"), null);
  assert.equal(parseHostRoute("/host/"), null);
});

test("applyRelayPath builds the forwarded path", () => {
  assert.equal(applyRelayPath("runs", "?x=1"), "/runs?x=1");
  assert.equal(applyRelayPath("", ""), "/");
});

test("extracts host secret from Authorization Bearer or ?secret", () => {
  const bearer = new Request("https://relay.test/host/abc", {
    headers: { authorization: "Bearer s3cr3t" },
  });
  assert.equal(extractHostSecret(bearer, new URL(bearer.url)), "s3cr3t");

  const query = new Request("https://relay.test/host/abc?secret=s3cr3t");
  assert.equal(extractHostSecret(query, new URL(query.url)), "s3cr3t");

  const none = new Request("https://relay.test/host/abc");
  assert.equal(extractHostSecret(none, new URL(none.url)), "");
});

test("base64 round-trips binary and utf-8 payloads", () => {
  for (const sample of ["", "hello", "zenforge", "line1\nline2\n", "\u4f60\u597d"]) {
    const bytes = new TextEncoder().encode(sample);
    const encoded = encodeBase64(bytes);
    assert.equal(Buffer.from(encoded, "base64").toString("utf8"), sample);
    assert.deepEqual(Buffer.from(decodeBase64(encoded)), Buffer.from(bytes));
  }
});

test("base64 round-trips arbitrary bytes", () => {
  const bytes = new Uint8Array([0, 1, 2, 255, 127, 128, 42]);
  assert.deepEqual(Array.from(decodeBase64(encodeBase64(bytes))), Array.from(bytes));
});

test("frame encode/decode round-trips protocol messages", () => {
  const frame = { type: "http_res", id: "1", status: 200, headers: {}, body_b64: "" };
  assert.equal(encodeFrame(frame), JSON.stringify(frame));
  assert.deepEqual(decodeFrame(encodeFrame(frame)), frame);
});

test("decodeFrame rejects invalid JSON and non-objects", () => {
  assert.equal(decodeFrame("not json"), null);
  assert.equal(decodeFrame("42"), null);
  assert.equal(decodeFrame("null"), null);
  assert.deepEqual(decodeFrame("[1,2]"), [1, 2]);
});

test("forwardableHeaders strips hop-by-hop headers", () => {
  const headers = new Headers({
    host: "relay.test",
    connection: "keep-alive",
    upgrade: "websocket",
    "content-length": "9",
    "content-type": "application/json",
    "x-zenforge-token": "abc",
  });
  const out = forwardableHeaders(headers);
  assert.equal(out["host"], undefined);
  assert.equal(out["connection"], undefined);
  assert.equal(out["upgrade"], undefined);
  assert.equal(out["content-length"], undefined);
  assert.equal(out["content-type"], "application/json");
  assert.equal(out["x-zenforge-token"], "abc");
});

test("buildResponseHeaders preserves CORS and sets SSE no-cache", () => {
  const sse = buildResponseHeaders({ "content-type": "text/event-stream", "connection": "keep-alive" }, true);
  assert.equal(sse.get("access-control-allow-origin"), "*");
  assert.equal(sse.get("content-type"), "text/event-stream");
  assert.equal(sse.get("cache-control"), "no-cache");
  assert.equal(sse.get("connection"), null);

  const plain = buildResponseHeaders(undefined, false);
  assert.equal(plain.get("access-control-allow-origin"), "*");
  assert.equal(plain.get("cache-control"), null);
});

test("bareHostRedirectTarget upgrades browser GETs on /r/:hostId", () => {
  const html = new Request("https://relay.test/r/host123?a=1", { headers: { accept: "text/html" } });
  assert.equal(bareHostRedirectTarget(html, new URL(html.url)), "/r/host123/?a=1");

  const ws = new Request("https://relay.test/r/host123", {
    headers: { accept: "text/html", upgrade: "websocket" },
  });
  assert.equal(bareHostRedirectTarget(ws, new URL(ws.url)), null);

  const post = new Request("https://relay.test/r/host123", {
    method: "POST",
    headers: { accept: "text/html" },
  });
  assert.equal(bareHostRedirectTarget(post, new URL(post.url)), null);

  const json = new Request("https://relay.test/r/host123", { headers: { accept: "application/json" } });
  assert.equal(bareHostRedirectTarget(json, new URL(json.url)), null);

  const trailing = new Request("https://relay.test/r/host123/", { headers: { accept: "text/html" } });
  assert.equal(bareHostRedirectTarget(trailing, new URL(trailing.url)), null);

  const subpath = new Request("https://relay.test/r/host123/runs", { headers: { accept: "text/html" } });
  assert.equal(bareHostRedirectTarget(subpath, new URL(subpath.url)), null);
});
