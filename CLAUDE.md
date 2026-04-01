# WebTransport Arena

Agar.io clone over WebTransport (HTTP/3 + QUIC). Rust server, vanilla JS client.

## Build & Run

```bash
cargo run                    # starts server on :4433 (WebTransport) and :8080 (HTTPS)
```

Open https://localhost:8080 and accept the self-signed cert warning.

**Browser support:**
- Chrome/Edge (desktop + Android): full support
- Safari 26.4+ (macOS/iOS/iPadOS): supported (added March 2026)
- Firefox: WebTransport works but `serverCertificateHashes` is unsupported (can't use self-signed certs)

**Note:** WebTransport port is injected into the client HTML dynamically — local dev uses 4433, production uses 443 (set via `WT_PORT` env var).

### Environment Variables

| Env var    | Default     | Description                                           |
|------------|-------------|-------------------------------------------------------|
| `WT_PORT`  | `4433`      | WebTransport (QUIC/UDP) port                          |
| `HTTP_PORT`| `8080`      | HTTPS server port                                     |
| `WT_HOST`  | `localhost` | Hostname added to self-signed cert SAN entries (cert always also includes `localhost`, `127.0.0.1`, `::1`) |

## Project Structure

- `src/main.rs` — Entire server: game loop, networking, room management (~480 lines)
- `index.html` — Entire client: rendering, prediction, interpolation, input handling (~375 lines, inline JS)
- `Cargo.toml` — Dependencies (binary name: `webtransport-chat`)
- `Dockerfile` — Multi-stage build: `rust:1.94-slim` builder → `debian:bookworm-slim` runtime
- `README.md` — User-facing readme with architecture diagram
- `screenshot.png` — Gameplay screenshot for README
- `.gitignore` — Ignores `/target` and `*.key`

There are no tests. The project is a single-binary server with an embedded HTML client.

### Dependencies

`wtransport`, `tokio`, `axum`, `axum-server` (TLS), `rustls`, `sha2`, `hex`

## Tech Stack & Network Flow

### Tech Stack

**Server (Rust)**
| Layer | Library | Role |
|---|---|---|
| Async runtime | `tokio` | Task scheduling, timers, sync primitives |
| WebTransport / QUIC | `wtransport` 0.6 | QUIC endpoint, datagrams, bidirectional streams |
| HTTPS (game page) | `axum` + `axum-server` | Serves `index.html` over TLS on port 8080 |
| TLS | `rustls` (ring backend) | Crypto provider; also used by axum-server |
| Self-signed cert | `wtransport::Identity::self_signed()` | Generates ECDSA cert at startup for both QUIC and HTTPS |
| Cert hash | `sha2` + `hex` | SHA-256 fingerprint injected into HTML for client cert pinning |
| Binary encoding | Manual LE byte packing | No serde — snapshots hand-packed into `Vec<u8>` |

**Client (Vanilla JS, no build step)**
| Layer | API / Feature | Role |
|---|---|---|
| Transport | `WebTransport` browser API | QUIC datagrams + bidirectional stream |
| Cert pinning | `serverCertificateHashes` | Accepts self-signed cert using SHA-256 hash from HTML |
| Rendering | `Canvas 2D` | Game world, players, projectiles, HUD |
| Binary parsing | `DataView` | Parses little-endian binary snapshots |
| Input loop | `setInterval` @ 20 Hz | Sends 9-byte input datagrams at server tick rate |
| Render loop | `requestAnimationFrame` | Frame-rate-independent prediction + interpolated rendering |

---

### Network Flow

#### 1. Connection Setup
```
Browser                                     Server
  |                                           |
  |── HTTPS GET / ──────────────────────────→ | axum serves index.html
  |   (TLS, port 8080)                        | with __CERT_HASH__ replaced by
  |← 200 OK (HTML + inline JS) ─────────────|   SHA-256 of QUIC cert
  |                                           |
  |── WebTransport CONNECT ─────────────────→ | wtransport QUIC endpoint
  |   https://<host>:4433/                    |   (same cert as HTTPS)
  |   serverCertificateHashes: [sha256]       |
  |← transport.ready ────────────────────────|
  |                                           |
  |── bidi stream open ────────────────────→ |
  |── "!room:default\n" ────────────────────→ | get_or_create_room()
  |                                           | insert Player into World
  |← "!id:2\n" ────────────────────────────← | assign u64 ID
```

#### 2. Per-Frame Game Loop (server, 20 Hz / 50ms)
```
Every 50ms tick_room() runs for each room:
  1. Process inputs   — apply bitmask to each alive player (normalize diagonals, clamp to bounds)
  2. Edge-detect shoot — fire projectile only on Space press→transition (prev_input XOR)
  3. Lag compensation — check NEW projectiles against historical positions rewound by client RTT
  4. Move projectiles — advance by velocity, decrement TTL
  5. Normal collision  — check live projectiles against players, send kill event to broadcast channel
  6. Push history      — snapshot player positions into VecDeque (capped at HISTORY_LEN=20 ticks)
  7. Build snapshots   — per-client binary blobs (visibility-filtered), sent via watch channels
```

#### 3. Client → Server (unreliable datagrams, 20 Hz)
```
Every 50ms setInterval:
  [u32 seq | u8 mask | u32 last_snap_ack]   (9 bytes, little-endian)
         ↑                    ↑
  monotone input seq     tick of last received snapshot
  (used to reject           (used for RTT estimate + lag comp rewind)
   out-of-order inputs)
```

#### 4. Server → Client (unreliable datagrams, per tick)
```
Per-client binary snapshot (little-endian):
  [u32 tick]
  [u16 player_count]
  per player × 23 bytes:
    [u16 id | f32 x | f32 y | f32 fx | f32 fy | u8 alive | u32 last_input_seq]
  [u16 proj_count]
  per projectile × 10 bytes:
    [u16 owner | f32 x | f32 y]

Delivery: tokio::sync::watch channel per client
  → always-latest semantics: stale snapshots are silently dropped if writer
    outpaces the reader (zero-copy for the common case)
```

#### 5. Client Snapshot Handling
```
onSnapshot(raw):
  1. Parse binary → {tick, players[], projs[]}
  2. Detect lost packets from tick gaps → update lostPackets counter
  3. Find self in players[] → reconcile():
       - discard inputs server has confirmed (seq ≤ lastInputSeq)
       - replay remaining buffered inputs from server position
       - update myPos (corrects any prediction drift)
  4. Measure RTT: now - inputSendTimes[confirmedSeq] → smoothed EWMA
  5. Push snapshot to interpBuffer (capped at 30 entries)

render() via requestAnimationFrame:
  - Self:   predict position locally using keys + dt (frame-rate-independent)
  - Others: getInterpState() finds two buffered snapshots bracketing
            (now - 100ms), lerps between them → smooth despite jitter
  - Projs:  render from latest snapshot only (move too fast to interpolate)
```

#### 6. Chat & Kill Events (reliable, bidirectional stream)
```
Client → Server:  plain UTF-8 lines  "hello world\n"
Server → Client:  "Player 2: hello world\n"   (chat, prefixed with sender)
                  "* Player 0 eliminated Player 1\n"  (kill event, sender_id=u64::MAX)

Internally: tokio::sync::broadcast channel (capacity 256) per room.
Each client's chat-forwarder task subscribes, forwards to its bidi stream write half.
```

#### 7. Concurrency Model
```
Per connected client (4 concurrent tasks):
  ┌─ dgram_reader  — receive input datagrams, update World + rewind_ticks
  ├─ dgram_writer  — watch rx.changed() → send latest snapshot datagram
  ├─ chat_forwarder— broadcast rx → write to bidi stream (spawned task)
  └─ main task     — bidi stream read loop (chat + "!id:" + disconnect cleanup)

Shared state:
  Rooms: Arc<RwLock<HashMap<String, Arc<Room>>>>
    └─ Room:
         world:    Mutex<World>     ← always locked before clients
         clients:  Mutex<HashMap>   ← always locked after world (deadlock prevention)
         chat_tx:  broadcast::Sender
         tick_count: AtomicU32
```

## Architecture

### Server (`main.rs`)

- `Room` struct holds `World` (players + projectiles + position history) and per-client `watch` channels
- `Rooms` map (`Arc<RwLock<HashMap<String, Arc<Room>>>>`) allows multiple independent game rooms
- 20Hz tick loop in `tick_room()`: process inputs → lag compensation → move projectiles → collisions → build per-client binary snapshots
- `handle_client()`: reads room name from first stream message, registers player, spawns datagram reader/writer + chat forwarder tasks
- Locking order: always `world` then `clients` (never reversed) to prevent deadlock
- HTTPS served via `axum-server` with TLS using the same self-signed cert (writes temp PEM files to `$TMPDIR`)
- Custom `base64_encode()` function for PEM encoding (no base64 crate dependency)
- `watch` channels for snapshot delivery: always-latest semantics, stale frames are dropped automatically
- Lag compensation: new projectiles checked against historical positions rewound by estimated client RTT

### Client (`index.html`)

- All JS is inline in the HTML file (no build step)
- 9-byte input datagrams: `[u32 seq, u8 mask, u32 last_snap_ack]`
- Binary snapshot parsing with `DataView`
- Client-side prediction with rollback reconciliation on each snapshot
- 100ms interpolation buffer for rendering other players
- HUD displays RTT, packet loss %, interpolation buffer depth

### Protocol

**Datagrams (unreliable):**
- Client → Server: 9-byte input `[u32 seq, u8 mask, u32 last_snap_ack]`
- Server → Client: binary state snapshots (per-client, visibility-filtered)

**Bidirectional stream (reliable):**
- `!room:NAME\n` (client sends to join room)
- `!id:N\n` (server assigns player ID)
- Chat messages (plain text lines)
- `* kill events` (system messages, sender_id = `u64::MAX`)

**Self-signed ECDSA certs** generated at startup; SHA-256 hash injected into HTML via `__CERT_HASH__` placeholder.

### Input Bitmask

| Bit | Key       |
|-----|-----------|
| 1   | W / Up    |
| 2   | A / Left  |
| 4   | S / Down  |
| 8   | D / Right |
| 16  | Space (shoot) |

Shoot is **edge-triggered** — fires once on press, not continuously while held.

### Binary Snapshot Format

```
Header:      [u32 tick]
Players:     [u16 count] then per player (23 bytes each):
               [u16 id, f32 x, f32 y, f32 fx, f32 fy, u8 alive_flag, u32 last_input_seq]
Projectiles: [u16 count] then per projectile (10 bytes each):
               [u16 owner, f32 x, f32 y]
```

All values are **little-endian**.

## Key Constants

Game constants in `main.rs` and `index.html` MUST stay in sync:

| Constant                  | Server (`main.rs`)   | Client (`index.html`)     |
|---------------------------|----------------------|---------------------------|
| Movement speed            | `SPEED` = 10.0 px/tick | `PX_PER_TICK` = 10      |
| Tick interval             | `TICK_MS` = 50 (20 Hz) | `TICK_MS` = 50           |
| Player radius             | `PLAYER_RADIUS` = 8.0 | `RADIUS` = 8              |
| Bullet radius             | `BULLET_RADIUS` = 3.0 | `BULLET_R` = 3            |
| Canvas size               | `W`/`H` = 600×300    | `CW`/`CH` = 600×300       |

### Server-only constants

| Constant           | Value | Description                                    |
|--------------------|-------|------------------------------------------------|
| `BULLET_SPEED`     | 15.0  | Projectile speed (px/tick)                     |
| `BULLET_TTL`       | 30    | Projectile lifetime (ticks = 1.5s)             |
| `RESPAWN_TICKS`    | 40    | Death timer (ticks = 2s)                       |
| `HISTORY_LEN`      | 20    | Position history depth for lag comp (1s)       |
| `VISIBILITY_RADIUS`| 1000.0| Interest management radius (covers full map)   |

### Client-only constants

| Constant           | Value | Description                                    |
|--------------------|-------|------------------------------------------------|
| `INTERP_DELAY_MS`  | 100   | Interpolation buffer delay (2 ticks behind)    |
| `SPEED_PX_S`       | 200   | Movement speed in px/sec (for frame-rate-independent prediction) |

## Deployment

### deploy.sh (Production — always use this)

```bash
./deploy.sh
```

This is the **only** way to deploy. It builds locally via Docker (cross-compiling for linux/amd64), uploads the binary, and restarts the server. Takes ~45s with warm cache. Do NOT build on the VM — it takes 40+ minutes on the e2-micro.

The script does:
1. `docker build --platform linux/amd64` — cross-compile for the x86_64 VM
2. Extract the binary from the Docker image
3. `gcloud compute scp` the binary to `/tmp` on the VM
4. Kill the old process (via PID file at `/tmp/wt-server.pid`), swap the binary, start new process

**Requires Docker Desktop running** — if not running, `open -a Docker` and wait ~15s.

### Docker (local testing)

```bash
docker build -t webtransport-arena .
docker run -p 8080:8080 -p 4433:4433/udp webtransport-arena
```

### Google Cloud (Production)

The server runs on a GCE VM named `webtransport-arena` in zone `us-central1-a`, project `webtransport-arena`.
External IP: `34.10.23.32`

**Connecting via gcloud CLI** (requires `gcloud` authenticated locally — SDK at `~/C2/google-cloud-sdk/`):

```bash
# SSH into the VM
gcloud compute ssh webtransport-arena --zone=us-central1-a

# Run a one-off command
gcloud compute ssh webtransport-arena --zone=us-central1-a --command="<cmd>"

# List VM status
gcloud compute instances list
```

**Server binary location on VM:** `/home/ubuntu/WebTransportArena/target/release/webtransport-chat`

**PID file:** `/tmp/wt-server.pid` (written by `deploy.sh`, used to kill the old process on next deploy)

**Viewing logs:**

```bash
gcloud compute ssh webtransport-arena --zone=us-central1-a --command="tail -f /tmp/wt-server.log"
```

**Firewall rules required:**
- TCP 8080 (HTTPS game page)
- UDP 443 (QUIC/WebTransport — uses port 443 so mobile carriers don't block it)

Check/update via:
```bash
gcloud compute firewall-rules list --filter="network=default"
```

**Important deployment notes:**
- Always use `deploy.sh`. Never `cargo build` on the VM (e2-micro takes 40 min).
- The old PEM cert files (`/tmp/wt-cert.pem`, `/tmp/wt-key.pem`) must be removed before restart (owned by previous process user). `deploy.sh` handles this.
- Do NOT use `pkill -f webtransport` over SSH — the pattern matches the SSH command itself and kills the session. Use the PID file instead.

## Background Agents on Push

Before every `git push`, launch two background agents in parallel:

1. **PRD updater** — Reads the full codebase (`src/main.rs`, `index.html`, `Cargo.toml`, `Dockerfile`, `deploy.sh`) and rewrites `PRDs/agar-io-clone.md` so it contains enough detail for Claude to one-shot recreate the entire project from scratch. This means: complete protocol specs, binary formats, all constants, full game logic, rendering pipeline, networking architecture, deployment setup, and every non-obvious implementation detail. The PRD should be a standalone document — someone with no access to the repo should be able to rebuild it faithfully.

2. **README updater** — Reads the current state of the project and updates `README.md` to reflect the latest user-facing information: features, how to play, screenshots, browser support, and deployment.

Both agents should read the actual source files (not just CLAUDE.md) to ensure accuracy.

## Conventions

- No frameworks on the client — vanilla JS only
- Server is a single file; split into modules (`world.rs`, `protocol.rs`, etc.) if `main.rs` exceeds ~1000 lines
- `index.html` is embedded at compile time via `include_str!("../index.html")`
- Chat messages from players are prefixed with `Player N:` on the server side
- System messages (kills) start with `*` and use sender_id `u64::MAX`

## Gotchas

- **Client hardcodes WebTransport port to 443** — changing `WT_PORT` on the server without updating the client `wtPort` constant will break the connection
- **HTTPS cert is self-signed** — browsers will show a security warning; the client uses `serverCertificateHashes` to pin the cert hash
- **Shoot is edge-triggered** — `prev_input` tracking in `tick_room()` means holding Space fires once, not continuously
- **Player IDs are `u64` internally but truncated to `u16` in snapshots** — limits to 65535 unique IDs per snapshot
- **Temp PEM files** written to `$TMPDIR/wt-cert.pem` and `$TMPDIR/wt-key.pem` on every startup
- **Player spawns at center** (W/2, H/2) on both initial join and respawn after death
