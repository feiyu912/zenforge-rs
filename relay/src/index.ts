/**
 * ZenForge Relay — Cloudflare Worker + SQLite Durable Object.
 *
 * Routes:
 *   GET /health          -> service health
 *   GET /host/:hostId    -> desktop host WebSocket registration
 *   ANY /r/:hostId/*     -> HTTP / SSE / WebSocket tunnelling to the host
 *
 * The Durable Object uses the WebSocket Hibernation API so idle rooms
 * (no connected desktop host) cost nothing on the Workers Free Plan.
 */

// Minimal ambient declarations so `tsc --noEmit` works before installing
// @cloudflare/workers-types. They mirror the official definitions and are
// superseded by them once the package is installed.
declare const WebSocketPair: { new (): { 0: WebSocket; 1: WebSocket } };
declare interface DurableObjectNamespace {
  idFromName(name: string): { toString(): string };
  get(id: { toString(): string }): { fetch(input: Request | string, init?: RequestInit): Promise<Response> };
}
declare class WebSocketRequestResponsePair {
  constructor(request: string, response: string);
}
declare interface DurableObjectState {
  storage: {
    get<T = unknown>(key: string): Promise<T | undefined>;
    put<T>(key: string, value: T): Promise<void>;
  };
  acceptWebSocket(ws: WebSocket, tags?: string[]): void;
  getWebSockets(tag?: string): WebSocket[];
  getTags(ws: WebSocket): string[];
  setWebSocketAutoResponse(pair: WebSocketRequestResponsePair): void;
}

interface Env {
  RELAY_ROOM: DurableObjectNamespace;
}

const CORS_HEADERS: Record<string, string> = {
  "Access-Control-Allow-Origin": "*",
  "Access-Control-Allow-Methods": "GET, POST, PUT, PATCH, DELETE, OPTIONS",
  "Access-Control-Allow-Headers": "*",
  "Access-Control-Max-Age": "86400",
};

const WS_OPEN = 1;
const REQUEST_TIMEOUT_MS = 45_000;

interface HostRoute {
  hostId: string;
}

interface RelayRoute {
  hostId: string;
  rest: string;
}

// ---------------------------------------------------------------------------
// Pure helpers (also exercised by src/protocol.test.mjs)
// ---------------------------------------------------------------------------

export function parseHostRoute(pathname: string): HostRoute | null {
  const match = /^\/host\/([^/]+)\/?$/.exec(pathname);
  return match ? { hostId: decodeURIComponent(match[1]) } : null;
}

export function parseRelayRoute(pathname: string): RelayRoute | null {
  const match = /^\/r\/([^/]+)(?:\/(.*))?$/.exec(pathname);
  if (!match) return null;
  return { hostId: decodeURIComponent(match[1]), rest: match[2] ?? "" };
}

/** `/r/host123/runs` -> `/{rest}`; `/r/host123` -> `/`. */
export function applyRelayPath(rest: string, search: string): string {
  return (rest ? `/${rest}` : "/") + search;
}

/** `/r/host123/runs?x=1` -> `/runs?x=1`, `/r/host123` -> `/`. */
export function rewriteRelayPath(pathname: string, search: string): string | null {
  const route = parseRelayRoute(pathname);
  return route ? applyRelayPath(route.rest, search) : null;
}

/**
 * Browser GETs for a bare host path (`/r/:hostId`, no trailing slash) are
 * upgraded to `${pathname}/${search}` so relative `./assets/...` URLs resolve
 * against the host's root.
 */
export function bareHostRedirectTarget(request: Request, url: URL): string | null {
  if (request.method !== "GET") return null;
  const isUpgrade = request.headers.get("upgrade")?.toLowerCase() === "websocket";
  const accept = request.headers.get("accept") ?? "";
  if (isUpgrade || !accept.includes("text/html")) return null;
  const route = parseRelayRoute(url.pathname);
  if (!route || route.rest !== "") return null;
  if (/^\/r\/[^/]+\/$/.test(url.pathname)) return null;
  return `${url.pathname}/${url.search}`;
}

export function extractHostSecret(request: Request, url: URL): string {
  const auth = request.headers.get("authorization");
  const bearer = auth ? /^Bearer\s+(\S.*)$/i.exec(auth.trim()) : null;
  if (bearer) return bearer[1].trim();
  return url.searchParams.get("secret")?.trim() ?? "";
}

export function encodeBase64(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
}

export function decodeBase64(input: string): Uint8Array {
  return Uint8Array.from(atob(input), (char) => char.charCodeAt(0));
}

export function encodeFrame(frame: unknown): string {
  return JSON.stringify(frame);
}

export function decodeFrame(text: string): Record<string, unknown> | null {
  try {
    const value: unknown = JSON.parse(text);
    return value !== null && typeof value === "object" ? (value as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

export function forwardableHeaders(headers: Headers): Record<string, string> {
  const out: Record<string, string> = {};
  headers.forEach((value, key) => {
    const lower = key.toLowerCase();
    if (lower === "host" || lower === "connection" || lower === "upgrade" || lower === "content-length") return;
    out[key] = value;
  });
  return out;
}

export function buildResponseHeaders(
  source: Record<string, string> | undefined,
  sse: boolean,
): Headers {
  const out = new Headers(CORS_HEADERS);
  if (source) {
    for (const [key, value] of Object.entries(source)) {
      const lower = key.toLowerCase();
      if (lower === "content-length" || lower === "transfer-encoding" || lower === "connection") continue;
      out.set(key, value);
    }
  }
  if (sse) out.set("Cache-Control", "no-cache");
  return out;
}

export function errorResponse(status: number, message: string): Response {
  return new Response(JSON.stringify({ error: message }), {
    status,
    headers: { ...CORS_HEADERS, "Content-Type": "application/json" },
  });
}

// ---------------------------------------------------------------------------
// Worker entry
// ---------------------------------------------------------------------------

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    if (request.method === "OPTIONS") {
      return new Response(null, { status: 204, headers: CORS_HEADERS });
    }

    const url = new URL(request.url);

    if (url.pathname === "/health") {
      return Response.json({ ok: true, service: "zenforge-relay" }, { headers: CORS_HEADERS });
    }

    const hostId =
      (url.pathname.startsWith("/host/") && parseHostRoute(url.pathname)?.hostId) ||
      (url.pathname.startsWith("/r/") && parseRelayRoute(url.pathname)?.hostId) ||
      null;
    if (!hostId) return errorResponse(404, "not found");

    return env.RELAY_ROOM.get(env.RELAY_ROOM.idFromName(hostId)).fetch(request);
  },
};

// ---------------------------------------------------------------------------
// Durable Object
// ---------------------------------------------------------------------------

// Cloudflare's runtime base class. Under `node --test` the global is absent,
// so fall back to a minimal stand-in with the same surface.
class DurableObjectBase {
  protected readonly ctx: DurableObjectState;
  protected readonly env: Env;

  constructor(ctx: DurableObjectState, env: Env) {
    this.ctx = ctx;
    this.env = env;
  }
}

const DurableObjectCtor: typeof DurableObjectBase =
  (globalThis as { DurableObject?: typeof DurableObjectBase }).DurableObject ?? DurableObjectBase;

export class RelayRoom extends DurableObjectCtor {
  private hostSecret: string | null = null;
  private readonly inbox = new Map<string, Record<string, unknown>[]>();
  private readonly waiters = new Map<string, () => void>();
  private readonly streams = new Map<string, WritableStreamDefaultWriter<Uint8Array>>();

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    const isUpgrade = request.headers.get("upgrade")?.toLowerCase() === "websocket";

    if (parseHostRoute(url.pathname)) {
      if (!isUpgrade) return errorResponse(400, "expected websocket upgrade");
      return this.registerHost(request, url);
    }

    const route = parseRelayRoute(url.pathname);
    if (!route) return errorResponse(404, "not found");
    const redirectTarget = bareHostRedirectTarget(request, url);
    if (redirectTarget !== null) {
      return new Response(null, { status: 302, headers: { ...CORS_HEADERS, Location: redirectTarget } });
    }
    if (isUpgrade) return this.openClientSocket(request, route);
    return this.forwardHttp(request, url, route);
  }

  // ---- Host registration (/host/:hostId) ----------------------------------

  private async registerHost(request: Request, url: URL): Promise<Response> {
    const secret = extractHostSecret(request, url);
    if (!secret) return errorResponse(401, "missing host secret");

    const stored = this.hostSecret ?? (await this.ctx.storage.get<string>("host_secret")) ?? null;
    if (stored === null) {
      await this.ctx.storage.put("host_secret", secret);
      this.hostSecret = secret;
    } else if (stored !== secret) {
      return errorResponse(403, "invalid host secret");
    }

    for (const previous of this.ctx.getWebSockets("host")) {
      try {
        previous.close(1000, "superseded");
      } catch {
        /* already closed */
      }
    }

    const [client, server] = Object.values(new WebSocketPair()) as [WebSocket, WebSocket];
    this.ctx.acceptWebSocket(server, ["host"]);
    return new Response(null, { status: 101, webSocket: client });
  }

  // ---- HTTP + SSE tunnelling (/r/:hostId/*) -------------------------------

  private async forwardHttp(request: Request, url: URL, route: RelayRoute): Promise<Response> {
    const host = this.hostSocket();
    if (!host) return errorResponse(503, "desktop host is offline");

    const id = crypto.randomUUID();
    const body = request.body ? new Uint8Array(await request.arrayBuffer()) : new Uint8Array(0);
    this.sendFrame(host, {
      type: "http_req",
      id,
      method: request.method,
      path: applyRelayPath(route.rest, url.search),
      headers: forwardableHeaders(request.headers),
      body_b64: body.byteLength ? encodeBase64(body) : "",
    });

    let first: Record<string, unknown>;
    try {
      first = await this.waitForFrame(
        id,
        (frame) =>
          frame.id === id &&
          (frame.type === "http_res" || frame.type === "http_stream_start" || frame.type === "http_stream_chunk"),
      );
    } catch {
      if (!this.hostSocket()) return errorResponse(503, "desktop host is offline");
      return errorResponse(504, "desktop host timed out");
    }

    const status = Number(first.status) || 200;
    const sourceHeaders = (first.headers ?? {}) as Record<string, string>;
    const isSse = `${sourceHeaders["content-type"] ?? ""}`.toLowerCase().includes("text/event-stream");
    const headers = buildResponseHeaders(sourceHeaders, isSse);

    if (first.type === "http_res") {
      return new Response(decodeBase64(String(first.body_b64 ?? "")), { status, headers });
    }

    const { readable, writable } = new TransformStream<Uint8Array, Uint8Array>();
    this.streams.set(id, writable.getWriter());
    if (first.type === "http_stream_chunk") this.handleStreamFrame(id, first);
    return new Response(readable, { status, headers });
  }

  // ---- Client WebSocket tunnelling (Upgrade: websocket on /r/:hostId/ws*) --

  private openClientSocket(request: Request, route: RelayRoute): Response {
    const host = this.hostSocket();
    if (!host) return errorResponse(503, "desktop host is offline");

    const url = new URL(request.url);
    const cid = crypto.randomUUID();
    const [client, server] = Object.values(new WebSocketPair()) as [WebSocket, WebSocket];
    this.ctx.acceptWebSocket(server, [`client:${cid}`]);

    this.sendFrame(host, {
      type: "ws_open",
      cid,
      path: applyRelayPath(route.rest, url.search),
      headers: forwardableHeaders(request.headers),
    });
    return new Response(null, { status: 101, webSocket: client });
  }

  // ---- Hibernation handlers ----------------------------------------------

  async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    const cid = this.clientIdFor(ws);
    if (cid === undefined) {
      const text = typeof message === "string" ? message : new TextDecoder().decode(message);
      const frame = decodeFrame(text);
      if (frame) this.routeHostFrame(frame);
      return;
    }

    const host = this.hostSocket();
    if (!host) return;
    if (typeof message === "string") {
      this.sendFrame(host, { type: "ws_msg", cid, data: message, binary: false });
    } else {
      this.sendFrame(host, { type: "ws_msg", cid, data: encodeBase64(new Uint8Array(message)), binary: true });
    }
  }

  async webSocketClose(ws: WebSocket, code: number, reason: string): Promise<void> {
    const cid = this.clientIdFor(ws);
    if (cid === undefined) {
      for (const socket of this.ctx.getWebSockets()) {
        if (socket === ws) continue;
        try {
          socket.close(1011, "host closed");
        } catch {
          /* already closed */
        }
      }
      for (const writer of this.streams.values()) void writer.abort().catch(() => {});
      this.streams.clear();
      return;
    }
    const host = this.hostSocket();
    if (host) this.sendFrame(host, { type: "ws_close", cid, code, reason });
  }

  async webSocketError(ws: WebSocket): Promise<void> {
    await this.webSocketClose(ws, 1006, "socket error");
  }

  // ---- Frame routing ------------------------------------------------------

  private routeHostFrame(frame: Record<string, unknown>): void {
    switch (frame.type) {
      case "http_res":
      case "http_stream_start":
      case "http_stream_chunk":
      case "http_stream_end": {
        const id = String(frame.id);
        this.pushFrame(id, frame);
        this.handleStreamFrame(id, frame);
        if (frame.type === "http_stream_end") this.streams.delete(id);
        break;
      }
      case "ws_msg":
      case "ws_close":
      case "ws_open_error": {
        const target = this.clientSocket(String(frame.cid));
        if (target) this.dispatchToClient(target, frame);
        break;
      }
    }
  }

  private handleStreamFrame(id: string, frame: Record<string, unknown>): void {
    const writer = this.streams.get(id);
    if (!writer) return;
    if (frame.type === "http_stream_chunk") {
      void writer.write(decodeBase64(String(frame.chunk_b64 ?? ""))).catch(() => {});
    } else if (frame.type === "http_stream_end") {
      void writer.close().catch(() => {});
    }
  }

  private dispatchToClient(target: WebSocket, frame: Record<string, unknown>): void {
    if (frame.type === "ws_close") {
      try {
        target.close(1000, "closed");
      } catch {
        /* already closed */
      }
      return;
    }
    if (frame.type === "ws_open_error") {
      try {
        target.close(1011, String(frame.error ?? "ws open failed"));
      } catch {
        /* already closed */
      }
      return;
    }
    if (frame.type !== "ws_msg") return;
    const binary = Boolean(frame.binary);
    const data = String(frame.data ?? "");
    try {
      target.send(binary ? decodeBase64(data) : data);
    } catch {
      /* client gone */
    }
  }

  private pushFrame(id: string, frame: Record<string, unknown>): void {
    const line = this.inbox.get(id) ?? [];
    line.push(frame);
    this.inbox.set(id, line);
    this.waiters.get(id)?.();
  }

  private waitForFrame(
    id: string,
    accept: (frame: Record<string, unknown>) => boolean,
    timeoutMs = REQUEST_TIMEOUT_MS,
  ): Promise<Record<string, unknown>> {
    return new Promise((resolve, reject) => {
      const cleanup = () => {
        clearTimeout(timer);
        this.waiters.delete(id);
      };
      const check = () => {
        const line = this.inbox.get(id);
        if (!line) return;
        const index = line.findIndex(accept);
        if (index === -1) return;
        const [hit] = line.splice(index, 1);
        cleanup();
        resolve(hit);
      };
      const timer = setTimeout(() => {
        cleanup();
        reject(new Error("timeout"));
      }, timeoutMs);
      this.waiters.set(id, check);
      check();
    });
  }

  // ---- Socket helpers -----------------------------------------------------

  private clientIdFor(ws: WebSocket): string | undefined {
    const prefix = "client:";
    for (const tag of this.ctx.getTags(ws)) {
      if (tag.startsWith(prefix)) return tag.slice(prefix.length);
    }
    return undefined;
  }

  private hostSocket(): WebSocket | null {
    return this.ctx.getWebSockets("host").find((ws) => ws.readyState === WS_OPEN) ?? null;
  }

  private clientSocket(cid: string): WebSocket | null {
    return this.ctx.getWebSockets(`client:${cid}`).find((ws) => ws.readyState === WS_OPEN) ?? null;
  }

  private sendFrame(ws: WebSocket, frame: unknown): void {
    try {
      ws.send(encodeFrame(frame));
    } catch {
      /* socket went away; the next request reports offline */
    }
  }
}
