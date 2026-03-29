# WebTransport Arena

Multiplayer top-down shooter over WebTransport (HTTP/3 + QUIC). Rust server, vanilla JS client.

## Build & Run

```bash
cargo run                    # starts server on :4433 (WebTransport) and :8080 (HTTP)
WT_PORT=4433 HTTP_PORT=8080  # configurable via env vars
```

Open http://localhost:8080 in Chrome/Edge (WebTransport required). Firefox does not support `serverCertificateHashes`.

## Project Structure

- `src/main.rs` — Entire server: game loop, networking, room management
- `index.html` — Entire client: rendering, prediction, interpolation, input handling
- `Cargo.toml` — Dependencies: wtransport, tokio, axum, sha2, hex

There are no tests. The project is a single-binary server with an embedded HTML client.

## Architecture

**Server** (`main.rs`):
- `Room` struct holds `World` (players + projectiles + position history) and per-client `watch` channels
- `Rooms` map (`Arc<RwLock<HashMap<String, Arc<Room>>>>`) allows multiple independent game rooms
- 20Hz tick loop in `tick_room()`: process inputs → lag compensation → move projectiles → collisions → build per-client binary snapshots
- `handle_client()`: reads room name from first stream message, registers player, spawns datagram reader/writer + chat forwarder tasks
- Locking order: always `world` then `clients` (never reversed) to prevent deadlock

**Client** (`index.html`):
- All JS is inline in the HTML file (no build step)
- 9-byte input datagrams: `[u32 seq, u8 mask, u32 last_snap_ack]`
- Binary snapshot parsing with `DataView`
- Client-side prediction with rollback reconciliation on each snapshot
- 100ms interpolation buffer for rendering other players

**Protocol**:
- Datagrams (unreliable): input bitmask (client→server), binary state snapshots (server→client)
- Bidirectional stream (reliable): `!room:NAME\n` (join), `!id:N\n` (assign), chat messages, `* kill events`
- Self-signed ECDSA certs generated at startup; SHA-256 hash injected into HTML via `__CERT_HASH__` placeholder

## Key Constants

Game constants in `main.rs` and `index.html` MUST stay in sync:
- `SPEED` (server) = 10.0 px/tick ↔ `PX_PER_TICK` (client) = 10
- `TICK_MS` = 50 (20 Hz) — both sides
- `PLAYER_RADIUS` = 8, `BULLET_RADIUS` = 3 — both sides
- Canvas size `W`/`H` = 600×300 — both sides

## Conventions

- No frameworks on the client — vanilla JS only
- Server is a single file; keep it that way unless it exceeds ~600 lines
- `index.html` is embedded at compile time via `include_str!("../index.html")`
- Chat messages from players are prefixed with `Player N:` on the server side
- System messages (kills) start with `*` and use sender_id `u64::MAX`
