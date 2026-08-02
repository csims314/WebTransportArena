# WebTransport Arena

**Forest Run** — a cartoon-forest battle royale over WebTransport (HTTP/3 + QUIC).
Rust server, vanilla JS client, no build step.

The game is a port of the vendored `forest-run/` onto server-authoritative networking.
Upstream simulates everything in the browser and elects one PlayroomKit peer as authority
for bots and the storm; here the server owns the entire simulation.

> **History:** this repo was an agar.io clone until the forest-run port. If you find
> references to cells, mass, pellets, viruses, ejected mass or splitting anywhere, they
> are stale — that model is gone.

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
| `MIN_PLAYERS` | `150`    | Bots kept alive per room. Set low (e.g. `6`) for local testing — 150 bots make it nearly impossible to grow. |
| `WT_CERT_DIR` | *(unset)* | If set, the self-signed cert is persisted to this directory and **reused across restarts**. Without it the cert is regenerated on every start, which invalidates the browser's security exception and forces you to click through the warning after every rebuild. Local dev: `WT_CERT_DIR=.dev-cert` (gitignored). |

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

Client → server:
- `!room:NAME:PLAYERNAME` — join
- `!reconnect:TOKEN` — resume a session
- `!class:N` — pick class (sent on join and on every change; server resets the ability cooldown on change so you can't bank a charge)
- `!respawn` — respawn after death
- Chat messages (plain text lines)

Server → client (sender_id = `u64::MAX` for system messages):
- `!id:N`, `!name:ID:NAME`, `!dead:ID`, `!leaders:`, `!stats:`, `!viruses:`, `!pellet:*`
- `!pclasses:id:c;id:c;…` — every player's class, every 40 ticks (2s). Class changes rarely, so this is far cheaper than a byte on every cell in every snapshot, and it self-heals for clients that join mid-match.
- `!storm:cx:cy:r:tcx:tcy:tr:timer` — every 10 ticks (0.5s). Sends **both** current and target so the client reproduces the server's easing locally instead of stepping at 2Hz.
- `!nova:casterId:x:y` — a Frost Nova went off (client draws the expanding ring)
- `!event:eat:EATER:VICTIM`, `!event:leave:NAME`
- `!event:storm` — the zone is shrinking
- `!event:storm_reset` — the zone fully closed and has reopened
- `!event:storm_kill:NAME` — a player was drained to nothing by the storm

**Self-signed ECDSA certs** generated at startup; SHA-256 hash injected into HTML via `__CERT_HASH__` placeholder.

### Input Actions Bitmask

Movement is **not** a bitmask — direction is sent as two signed bytes (`dirX`, `dirY`,
each `-127..127`, normalized on the server by `/127.0`). The third byte per input entry
is the action bitmask:

| Bit | Action  | Trigger |
|-----|---------|---------|
| 1   | Split   | **Edge** — fires once on press |
| 2   | Eject   | Level — held, server rate-limits via `eject_cooldown` |
| 4   | Ability | **Edge** — fires once on press (`Q`) |

**Edge-triggered bits must survive packet loss.** Inputs are sent with redundancy (up to
`MAX_INPUT_REDUNDANCY` past entries per datagram). The server OR-s bits 1 and 4 across
every *unapplied* entry (`edge_bits |= actions & 5`) and preserves unconsumed ones in
`prev_actions` until a tick consumes them. `tick_room()` clears both with
`prev_actions &= !5u8` — the only place they're cleared. Taking the newest entry alone
would silently drop a split or a cast whenever one datagram is lost.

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

| Constant        | Server (`main.rs`)        | Client (`index.html`) |
|-----------------|---------------------------|-----------------------|
| Tick interval   | `TICK_MS` = 50 (20 Hz)    | `TICK_MS` = 50        |
| Map size        | `MAP_W`/`MAP_H` = 5000    | `MAP_W`/`MAP_H` = 5000|
| Radius curve    | `RADIUS_FACTOR` = 5.0     | `RADIUS_FACTOR` = 5.0 |
| Cursor distance | `CURSOR_DISTANCE` = 200   | `CURSOR_DISTANCE`     |
| Storm easing    | `STORM_R_SPEED` = 13, `STORM_C_SPEED` = 11 | same |
| Storm floor     | `STORM_MIN_RADIUS` = 400  | `STORM_MIN_RADIUS` = 400 |
| Nova radius     | `NOVA_RADIUS` = 420       | `NOVA_RADIUS` = 420   |
| Ability cooldown| `ABILITY_COOLDOWN_TICKS` = 160 | `ABILITY_COOLDOWN_TICKS` = 160 |

### Storm constants (server)

| Constant              | Value | Description                                        |
|-----------------------|-------|----------------------------------------------------|
| `STORM_PERIOD_TICKS`  | 300   | 15s between shrinks                                |
| `STORM_SHRINK_STEP`   | 400.0 | Radius removed per period                          |
| `STORM_MIN_RADIUS`    | 400.0 | Final zone size                                    |
| `STORM_CENTER_PULL`   | 0.6   | How far the centre moves toward the focus per shrink |
| `STORM_DRAIN_FRAC`    | 0.06  | Fraction of cell mass drained per second outside   |
| `STORM_DRAIN_MIN`     | 2.0   | Mass/sec floor so small cells still feel it        |
| `CELL_MIN_MASS`       | 1.0   | Cells drained below this are removed               |

### Ability constants (server)

| Constant                 | Value | Description                              |
|--------------------------|-------|------------------------------------------|
| `ABILITY_COOLDOWN_TICKS` | 160   | 8s, shared by every class                |
| `ABILITY_MIN_MASS`       | 25.0  | Casting below this is blocked            |
| `BLINK_DISTANCE`         | 260.0 | Wizard teleport distance                 |
| `BULWARK_TICKS`          | 60    | Tank uneatable duration (3s)             |
| `DASH_TICKS` / `DASH_SPEED_MUL` | 40 / 2.1 | Glass Cannon burst (2s)         |
| `NOVA_RADIUS`            | 420.0 | Cryomancer blast radius                  |
| `NOVA_SLOW_TICKS` / `SLOW_SPEED_MUL` | 50 / 0.45 | Slow duration (2.5s) and factor |
| `RECALL_PULL`            | 55.0  | Units each Ranger cell is yanked inward  |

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

## Forest-run crossover

`forest-run/` is a vendored copy of https://github.com/Acherchu/forest-run (no LICENSE
upstream). It is **not** built or served — it's a reference for porting mechanics into
the arena. Two systems have been ported so far.

### Storm (shrinking safe zone)

A `Storm` on `World`: current `(cx, cy, r)` eases toward a target `(tcx, tcy, tr)` at
capped per-tick rates, so the edge slides instead of teleporting on each shrink.

Forest-run deals **flat HP damage**; the arena has no HP, only mass. So the drain is
`max(6%/s of the cell's mass, 2/s)` — a flat rate would delete a 10-mass cell instantly
and mean nothing to a 5000-mass one. Cells drained below `CELL_MIN_MASS` are removed,
which drops the player into the **existing** death sweep (`cells.is_empty()`) with no
killer. No separate death path.

Two deliberate divergences from upstream:

1. **The zone reopens.** Forest-run ends the match when the storm finishes closing. This
   arena is a persistent room with no match lifecycle, so a one-way collapse leaves a
   5000×5000 map permanently uninhabitable outside a 400-unit circle (and starves bots
   below the ability mass threshold). Once at minimum it holds one period, then resets to
   full via `Storm::new()` and announces `!event:storm_reset`. Full cycle ≈ 2m15s.
2. **The final zone is randomised.** Forest-run always converges on the map centre because
   its P2P peers had to agree without a server. We're authoritative and broadcast the
   centre, so each cycle picks a fresh `focus_x/focus_y` to converge on.

Bots caught outside abandon their AI target and run for the centre (section 13b).

### Classes & abilities (`src/sim.rs`)

Eight classes, each with a basic attack plus a Q/E/R kit. Stats and kits are forest-run's
verbatim (see `Class::stats()` and `Class::kit()`).

**Abilities are data, not code.** Upstream writes ~60 bespoke `run:()` closures; every one
is a combination of a few primitives, so they're expressed as `Effect` values:

```
Projectile { speed, dmg, count, spread, slow }   // fans of shots
Nova       { radius, dmg, slow }                 // instant radial burst
Beam       { range, dmg }                        // instant forward line
Dash       { dist, dmg }                         // blink / lunge / roll
HealSelf   { frac }        HealArea { radius, per_sec, dur }
Shield     { dur }         Whirl    { radius, dmg, dur }
```

Adding the remaining 12 classes is a table entry, not a new code path needing separate
verification. One tested implementation per primitive.

`apply_effect()` is the single dispatch point. Anything that reaches *across* players
(novas, beams, whirl ticks) collects victim ids first and applies afterwards, because the
enclosing loop already holds a mutable borrow of the caster.

Abilities are **not locally predicted** — the client sends the intent and the server
resolves it on the next snapshot.

### Combat rules worth knowing

- Melee hits everything inside a forward arc (`MELEE_RANGE`, `MELEE_ARC`); ranged classes
  spawn projectiles instead.
- Shields fully absorb a hit, but **not** storm damage (`attacker == u64::MAX`).
- Crits multiply by 1.75 at the class's crit chance.
- Health regenerates `REGEN_PER_SEC` after `REGEN_DELAY` seconds without damage.
- **Death happens inside `damage()`, not in an end-of-tick sweep.** Several sources can
  land in one tick (a whirl tick plus a projectile); if `alive` stayed true until a sweep,
  each would see `hp <= 0` and report its own kill, and the feed would show the same
  elimination two or three times.

## Gotchas

- **Client hardcodes WebTransport port to 443** — changing `WT_PORT` on the server without updating the client `wtPort` constant will break the connection
- **HTTPS cert is self-signed** — browsers will show a security warning; the client uses `serverCertificateHashes` to pin the cert hash
- **The cert is regenerated on every start unless `WT_CERT_DIR` is set** — which invalidates the browser exception and forces a fresh click-through after every rebuild. Chrome's security interstitial also cannot be dismissed by automation, so browser-driven testing stalls without it. Always set `WT_CERT_DIR=.dev-cert` locally.
- **Split and ability are edge-triggered** — see the input bitmask section; both are OR-ed across unapplied redundant entries so packet loss can't swallow them
- **Player IDs are `u64` internally but truncated to `u16` in snapshots** — limits to 65535 unique IDs per snapshot
- **Temp PEM files** written to `$TMPDIR/wt-cert.pem` and `$TMPDIR/wt-key.pem` on every startup
- **Spawns use `safe_spawn_pos()`**, not the map centre — it samples uniformly *inside the storm's safe zone* (with a `SPAWN_STORM_MARGIN` buffer) and picks a spot clear of other players. Sampling the whole map would be an instant death sentence once the zone has shrunk. It takes `&Storm`, so every call site needs the world's storm.
- **The reliable stream loop drains `leftover` before reading** — the handshake read can pull `!room:` and whatever followed it (e.g. `!class:`) in one chunk. Reading first would strand that second message until the client happened to send something else.
- **Respawn re-sends the class.** If a dead player has already been evicted from the world, `!respawn` rebuilds it with `Player::new()`, which would otherwise silently reset the class to Wizard.
- **`MIN_PLAYERS` defaults to 150 bots** — a fresh 10-mass spawn will almost always be eaten before reaching `ABILITY_MIN_MASS`. Set `MIN_PLAYERS=6` when testing abilities by hand.
- **Client prediction runs in whole server ticks**, not fractional frame deltas — the server re-derives its distance damping every discrete tick, so scaling one step by frame time drifts near the target point. Display interpolates between the last two steps.
