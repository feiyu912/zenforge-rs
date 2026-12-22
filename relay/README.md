# ZenForge Relay

A tiny Cloudflare Workers + SQLite Durable Object relay that gives ZenForge
remote mobile clients (iOS / Android / PWA) access to your desktop host.

- One Durable Object per desktop host (`RELAY_ROOM`, hibernatable WebSockets
  so idle rooms cost $0 on the Workers Free Plan).
- Tunnels regular HTTP, live SSE chat streams, and WebSocket connections
  through a single desktop connection.
- Clean CORS headers for Capacitor / native mobile clients.

## Deploy to your own free Cloudflare account

1. Install dependencies and log in:

   ```bash
   cd relay
   npm install
   npx wrangler login
   ```

2. Deploy:

   ```bash
   npx wrangler deploy
   ```

3. Copy the resulting URL, e.g. `https://zenforge-relay.<subdomain>.workers.dev`.

4. In ZenForge open **Settings → Devices → Remote Access**, paste that URL,
   and connect.

## Endpoints

| Route              | Purpose                                              |
| ------------------ | ---------------------------------------------------- |
| `GET /health`      | `200 {"ok":true,"service":"zenforge-relay"}`         |
| `GET /host/:hostId`| Desktop host WebSocket registration (secret-gated)   |
| `ANY /r/:hostId/*` | HTTP / SSE / WebSocket tunnel to the desktop host    |

The desktop host authenticates with `Authorization: Bearer <secret>` (or
`?secret=...`). The first connection pins the secret for that room; later
connections with a different secret receive `403`.

## Local development

```bash
npm run dev         # wrangler dev
npm run typecheck   # tsc --noEmit
npm test            # node --test src/protocol.test.mjs
```
