# PRD: Agar.io Clone over WebTransport

## Implementation Instructions

**Read this before starting.** These rules govern how you implement this PRD:

1. **Implement one phase at a time.** After each phase, run `cargo build` and test before proceeding to the next phase.
2. **Each phase builds on the previous.** Do not read ahead -- implement and verify the current phase first.
3. **The server is a single file (`src/main.rs`) and the client is a single file (`index.html`).** No modules, no splitting, no separate JS files. All JS is inline in `index.html`.
4. **Do not create any test files.** There are no automated tests. Manual testing only.
5. **Constants on client and server must match exactly.** If you change a constant on one side, change it on the other.
6. **The client has zero dependencies.** No npm, no build step, no frameworks. Vanilla JS only.

---

## Common Pitfalls and Gotchas

These are the most common mistakes when implementing this project. Read carefully before starting.

1. **`rustls::crypto::ring::default_provider().install_default()` MUST be the first line in `main()` or TLS will panic at runtime.** This is easy to forget and the error message is not obvious.

2. **`include_str!("../index.html")` -- the path is relative to `src/`, not the project root.** Since `main.rs` is in `src/`, the relative path goes up one directory to find `index.html`.

3. **Dockerfile: `touch src/main.rs` is required after copying source.** Docker layer caching preserves file timestamps from the cached layer, so cargo won't detect that the source has changed. The `touch` forces cargo to recompile.

4. **`swap_remove` when deleting entities changes indices -- must iterate in reverse when removing multiple.** If you remove index 3, then the item formerly at the end moves to index 3. Iterating forward will skip or double-process items.

5. **Cell IDs are `u16` wrapping (`& 0xFFFF`).** This works for snapshots but collisions are theoretically possible with very long-running servers. Don't try to use them as unique keys across the entire session.

6. **Locking order: ALWAYS lock `world` before `clients`, never reversed.** Violating this causes deadlock. The tick loop locks `world` first, then `clients` for snapshot delivery.

7. **Bot `prev_actions` must be cleared with `&= !1u8` after processing in `tick_room`.** Without this, bots whose AI only runs every 5 ticks will cascade-split on every tick instead of once.

8. **The PRNG is thread-local xorshift seeded from system time.** Not cryptographic, just game randomness. Don't use it for session tokens.

9. **`serverCertificateHashes` uses the raw DER bytes SHA-256 hash, not the PEM.** The client receives the hex hash and converts it to bytes for the WebTransport constructor.

10. **`watch` channels: writer overwrites without waiting for reader.** This is intentional -- it provides always-latest semantics where stale snapshots are silently dropped.

11. **PEM temp files must be removed on restart** (they are owned by the previous process). The deploy script handles this, but be aware during local development.

12. **`pkill -f webtransport` over SSH matches the SSH command itself** and kills the session. Always use the PID file instead.

13. **Pellets are sent on the reliable stream, NOT in datagrams.** This is a common source of confusion. Datagrams contain only player cells, ejected mass, viruses, leaderboard, self-state, and server stats.

14. **Entity type tag 0 (`E_END`) terminates the snapshot.** If you forget the end marker, the client parser will read garbage bytes and crash.

15. **The `occluded()` check for ejected mass is an optimization, not required for correctness.** If you skip it in early phases, the game still works -- you can add it later for bandwidth savings.

16. **Client `moveCellsToTarget` must hardcode `6.6` for BASE_SPEED, matching the server constant.** If the client uses a different speed value, prediction will drift and reconciliation will produce visible jitter.

17. **Bot personality is assigned at spawn using weighted random, NOT uniform.** The distribution is: 35% Grazer (0), 15% Hunter (1), 35% Opportunist (2), 15% Coward (3). Using `rand_f32()` thresholds: `< 0.35` = Grazer, `< 0.50` = Hunter, `< 0.85` = Opportunist, else Coward.

18. **`onSnapshot` must guard self-state processing with `myId !== null`.** Without this, stale snapshots from a closing connection can set `alive = false` and trigger the death screen during the new game session, before the fresh connection assigns a new ID.

19. **The spectate timer must be checked in `render()`, not in `onSnapshot()`.** Checking in onSnapshot couples the timing to network tick rate (20Hz), causing inconsistent spectate durations. The render loop checks `!alive && deathTime > 0 && now - deathTime > SPECTATE_DURATION` per-frame for precise timing.

20. **`resetGameState()` must set `myId = null` and `sessionToken = null`.** This prevents the old connection's snapshots from being processed while the new connection is being established.

21. **Dark mode uses the same `darkMode` variable for both lobby CSS and canvas rendering.** The `body.dark` class controls lobby appearance (CSS), while the `darkMode` JS variable is read directly in `drawGrid()`, `drawMapBorder()`, and `render()` clear color. Both must be updated together.

22. **The client movement smoothing system has three independent layers that ALL must be present.** Removing any single layer noticeably degrades visual smoothness. See the dedicated "Client Movement Smoothing System" section for full details. This is the most important visual system in the client.

23. **`moveCellsToTarget` accepts an optional `scale` parameter for fractional-tick prediction.** When called from `render()` at 60fps, pass `dt / TICK_MS` as scale. When called for input replay during reconciliation, omit the parameter (defaults to 1.0 for a full tick). The 20Hz `setInterval` only sends datagrams -- it does NOT run prediction.

---

## Overview

A multiplayer agar.io clone built on WebTransport (HTTP/3 + QUIC). Rust server, vanilla JS client, no frameworks. Players control circular cells on a 5000x5000 map, eat pellets and smaller players to grow, split, eject mass, and compete for the leaderboard. 40 AI bots with four distinct personality types fill each room.

This PRD documents the **complete current implementation** and serves as a blueprint to recreate the project from scratch.

---

## Project Structure

```
Cargo.toml          # Binary name: webtransport-chat
Cargo.lock          # Pinned dependency versions
src/main.rs         # Entire server: game loop, networking, room management, debug dashboard (~1939 lines)
index.html          # Entire client: rendering, prediction, interpolation, input, UI (~1265 lines, inline JS)
Dockerfile          # Multi-stage build: rust:1.94-slim builder -> debian:bookworm-slim runtime
deploy.sh           # Production deploy script (Docker cross-compile + upload to GCE VM)
README.md           # User-facing readme
screenshot.png      # Gameplay screenshot for README
CLAUDE.md           # Dev instructions
PRDs/               # This document
.gitignore          # Ignores /target, *.key
```

There are no tests. The project is a single-binary server with an embedded HTML client (`include_str!("../index.html")`).

---

## Dependencies

### Cargo.toml

```toml
[package]
name = "webtransport-chat"
version = "0.1.0"
edition = "2021"

[dependencies]
wtransport = "0.6"
tokio = { version = "1", features = ["full"] }
axum = "0.8"
hex = "0.4"
sha2 = "0.10"
axum-server = { version = "0.7", features = ["tls-rustls"] }
rustls = "0.23"
```

### Role of Each Dependency

| Crate | Version | Purpose |
|---|---|---|
| `wtransport` | 0.6 | WebTransport/QUIC endpoint, datagrams, bidirectional streams, self-signed cert identity |
| `tokio` | 1 (full) | Async runtime, timers, `broadcast` and `watch` channels, `Mutex`, task spawning |
| `axum` | 0.8 | HTTP routing for serving the HTML page and debug dashboard |
| `axum-server` | 0.7 (tls-rustls) | TLS-enabled HTTPS server using the same self-signed cert |
| `rustls` | 0.23 | TLS crypto provider (ring backend); must call `ring::default_provider().install_default()` at startup |
| `sha2` | 0.10 | SHA-256 hash of DER cert bytes for client cert pinning |
| `hex` | 0.4 | Hex-encode the cert hash; also hex-encode session tokens |

**No base64 crate** -- there is a custom `base64_encode()` function for PEM encoding.

---

## Environment Variables

| Env var | Default | Description |
|---------|---------|-------------|
| `WT_PORT` | `4433` | WebTransport (QUIC/UDP) port |
| `HTTP_PORT` | `8080` | HTTPS server port |
| `WT_HOST` | `localhost` | Hostname added to self-signed cert SAN entries (cert always also includes `localhost`, `127.0.0.1`, `::1`) |

---

## All Constants

### Server Constants (main.rs)

#### Tick Profiling

| Constant | Value | Description |
|----------|-------|-------------|
| `TICK_LOG_CAP` | `1200` | Ring buffer capacity for tick samples (60 seconds at 20Hz) |

#### Core Simulation

| Constant | Value | Description |
|----------|-------|-------------|
| `TICK_MS` | `50` | Tick interval in ms (20 Hz) |
| `MAP_W` | `5000.0` | Map width in game units |
| `MAP_H` | `5000.0` | Map height in game units |
| `START_MASS` | `10.0` | Initial mass for new players |
| `MAX_CELLS` | `16` | Max cells per player |
| `RADIUS_FACTOR` | `5.0` | `radius = sqrt(mass) * RADIUS_FACTOR` |
| `BASE_SPEED` | `6.6` | Base movement speed (units/tick), 1.5x the original 4.4 |
| `SPEED_EXPONENT` | `-0.15` | `speed = BASE_SPEED * mass^SPEED_EXPONENT` |
| `CURSOR_DISTANCE` | `200.0` | Virtual cursor distance from center of mass |

#### Pellets

| Constant | Value | Description |
|----------|-------|-------------|
| `PELLET_COUNT` | `1000` | Target pellet count per room |
| `PELLET_MASS` | `1.0` | Mass gained per pellet eaten |
| `PELLET_RADIUS` | `5.0` | Collision radius for pellets |

#### Viruses

| Constant | Value | Description |
|----------|-------|-------------|
| `VIRUS_COUNT` | `30` | Target virus count per room |
| `VIRUS_MASS` | `100.0` | Mass used to compute virus display radius |

#### Eating

| Constant | Value | Description |
|----------|-------|-------------|
| `EAT_RATIO` | `1.1` | Eater radius must exceed `victim_radius * EAT_RATIO` |
| `EAT_OVERLAP` | `0.6` | Eat when distance < `eater_radius - victim_radius * EAT_OVERLAP` |

#### Ejecting Mass

| Constant | Value | Description |
|----------|-------|-------------|
| `MIN_MASS_EJECT` | `35.0` | Minimum cell mass to eject |
| `EJECT_MASS_COST` | `16.0` | Mass subtracted from cell |
| `EJECT_PELLET_MASS` | `13.0` | Mass of ejected pellet |
| `EJECT_SPEED` | `10.0` | Initial ejected mass speed (units/tick) |
| `EJECT_DECEL_TICKS` | `20` | Ticks to decelerate to zero |
| `EJECT_COOLDOWN_TICKS` | `5` | Ticks between eject actions |

#### Splitting

| Constant | Value | Description |
|----------|-------|-------------|
| `MIN_MASS_SPLIT` | `35.0` | Minimum cell mass to split |
| `SPLIT_LAUNCH_SPEED` | `16.0` | Initial speed of launched cell (units/tick) |
| `SPLIT_LAUNCH_TICKS` | `12` | Ticks to decelerate launch to zero |
| `MERGE_DELAY_TICKS` | `600` | Ticks before cells can merge (30 seconds at 20Hz) |

#### Mass Decay

| Constant | Value | Description |
|----------|-------|-------------|
| `DECAY_THRESHOLD` | `200.0` | Mass above which decay applies |
| `DECAY_RATE` | `0.0002` | Per-tick fraction of mass lost (applied every 5 ticks, scaled by 5) |

#### Spatial Grid

| Constant | Value | Description |
|----------|-------|-------------|
| `GRID_SIZE` | `200.0` | Spatial hash grid cell size for collision detection |

#### Networking / Security

| Constant | Value | Description |
|----------|-------|-------------|
| `CLIENT_TIMEOUT_TICKS` | `200` | Ticks of inactivity before disconnect (10 seconds) |
| `RECONNECT_GRACE_TICKS` | `600` | Ticks to hold player state for reconnection (30 seconds) |
| `MAX_DGRAMS_PER_SEC` | `60` | Max datagrams per 20-tick (1s) window per client |
| `MAX_INPUT_REDUNDANCY` | `10` | Max input entries in a single datagram |
| `MAX_ROOM_NAME_LEN` | `32` | Max room name length |
| `MAX_ROOMS` | `100` | Max simultaneous rooms |
| `MAX_PLAYER_NAME_LEN` | `20` | Max player name length |
| `MAX_CHAT_MSG_LEN` | `200` | Max chat message length |
| `MAX_STREAM_BUFFER` | `65536` | Max leftover stream buffer (64 KB) |
| `STREAM_MSG_RATE_TICKS` | `4` | Min ticks (200ms) between stream messages |

#### Bots

| Constant | Value | Description |
|----------|-------|-------------|
| `MIN_PLAYERS` | `40` | Target player count (bots fill to this number) |

#### Snapshot Entity Type Tags

| Tag | Value | Per-entity bytes | Description |
|-----|-------|------------------|-------------|
| `ENTITY_END` | `0` | -- | Terminates the snapshot |
| `ENTITY_PLAYER_CELL` | `1` | 19 | Player cell: `[u16 owner, u16 cell_id, f32 x, f32 y, f32 radius, u8 color]` |
| `ENTITY_EJECTED` | `4` | 13 | Ejected mass: `[f32 x, f32 y, f32 radius, u8 color]` |
| `ENTITY_VIRUS` | `5` | 8 | Virus: `[f32 x, f32 y]` |
| `ENTITY_LEADERBOARD` | `6` | 6 | Leaderboard entry: `[u16 id, f32 mass]` |
| `ENTITY_SELF_STATE` | `7` | 8 | Self-state: `[u16 id, u32 last_input_seq, u16 cell_count]` |
| `ENTITY_SERVER_STATS` | `8` | 20 | Server stats: `[u32 tick_us, u16 player_count, u16 budget_bps, u32 mem_kb, u32 peak_tick_us, u16 cell_count, u16 ejected_count]` |

#### Bot Names

```rust
const BOT_NAMES: &[&str] = &[
    "Munch", "Blob", "NomNom", "Chomper", "Jelly",
    "Dot", "Splat", "Goober", "Nibble", "Morsel",
    "Snack", "Gulp", "Bloop", "Ooze", "Wiggles",
];
```

#### Bot Personality System

Bots are assigned one of four personalities at spawn using weighted random selection:

| Personality | ID | Weight | Description |
|------------|-----|--------|-------------|
| Grazer | 0 | 35% | Passive pellet farmer, avoids conflict |
| Hunter | 1 | 15% | Aggressive predator, chases players |
| Opportunist | 2 | 35% | Balanced, context-sensitive behavior |
| Coward | 3 | 15% | Survival-focused, hugs map edges |

Assignment logic uses `rand_f32()` thresholds:
```rust
let roll = rand_f32();
bot.personality = if roll < 0.35 { 0 } else if roll < 0.50 { 1 } else if roll < 0.85 { 2 } else { 3 };
```

Human players have `personality: 255`.

**BotParams struct** -- each personality maps to a parameter set via `bot_params(personality)`:

```rust
struct BotParams {
    flee_ratio: f32,       // how much bigger a threat must be to trigger flee
    flee_range: f32,       // detection range for threats
    chase_range: f32,      // detection range for prey
    chase_ratio: f32,      // how much bigger bot must be to chase (1.1 = barely bigger)
    chase_bots: bool,      // whether this personality chases other bots
    split_chance: f32,     // probability of split-killing when in range
    pellet_range: f32,     // pellet-seeking detection range
    wander_min: u32,       // minimum ticks per wander direction
    wander_max: u32,       // maximum ticks per wander direction
    eject_chance: f32,     // probability of random W-key eject per AI cycle
    edge_bias: f32,        // 0.0 = no bias, 0.6 = strongly prefer edges
}
```

**Per-personality parameter values:**

| Parameter | Grazer (0) | Hunter (1) | Opportunist (2) | Coward (3) |
|-----------|-----------|------------|-----------------|------------|
| `flee_ratio` | 1.05 | 1.5 | 1.2 | 1.0 |
| `flee_range` | 400.0 | 200.0 | 300.0 | 500.0 |
| `chase_range` | 100.0 | 400.0 | 250.0 | 80.0 |
| `chase_ratio` | 1.5 | 1.1 | 1.3 | 1.1 |
| `chase_bots` | false | true | true | false |
| `split_chance` | 0.0 | 0.15 | 0.08 | 0.0 |
| `pellet_range` | 350.0 | 150.0 | 200.0 | 250.0 |
| `wander_min` | 80 | 15 | 40 | 100 |
| `wander_max` | 140 | 40 | 80 | 200 |
| `eject_chance` | 0.0 | 0.0 | 0.02 | 0.0 |
| `edge_bias` | 0.0 | 0.0 | 0.0 | 0.6 |

### Client Constants (index.html)

| Constant | Value | Must Match Server |
|----------|-------|-------------------|
| `TICK_MS` | `50` | Yes |
| `MAP_W` | `5000` | Yes |
| `MAP_H` | `5000` | Yes |
| `RADIUS_FACTOR` | `5.0` | Yes |
| `CURSOR_DISTANCE` | `200` | Yes |
| `GRID_SPACING` | `40` | No (visual grid line spacing) |
| `INPUT_REDUNDANCY` | `3` | No (client-side buffer) |
| `INTERP_DELAY_MIN` | `50` | No |
| `INTERP_DELAY_MAX` | `200` | No |
| `EXTRAP_MAX_MS` | `150` | No (max extrapolation time) |
| `SMOOTH_HALFLIFE_MS` | `60` | No (exponential smoothing halflife for other players) |
| `WOBBLE_POINTS` | `30` | No (boundary wobble vertices) |
| `WOBBLE_AMP` | `0.06` | No (max displacement as fraction of radius) |
| `WOBBLE_MIN_SCREEN_R` | `12` | No (min screen radius for wobble) |
| `SPECTATE_DURATION` | `3000` | No (ms to spectate killer before death screen) |
| `KILL_FEED_MAX` | `5` | No |
| `KILL_FEED_DURATION` | `4000` | No (ms) |

**Important**: The client's `moveCellsToTarget` function hardcodes `6.6` for the speed calculation (`const maxSpd = 6.6 * Math.pow(c.mass, -0.15)`), matching the server's `BASE_SPEED`. This is NOT a named constant but a literal in the function body.

#### Client Color Arrays

```javascript
const CELL_COLORS = [
  "#ff1a1a","#33ff33","#3333ff","#ffff33",
  "#ff33ff","#33ffff","#ff8800","#ff3388",
  "#88ff33","#3388ff","#ff5533","#8833ff"
];
const PELLET_COLORS = [
  "#ff0000","#ff7700","#ffff00","#00ff00",
  "#00ffff","#0077ff","#ff00ff","#ff0077"
];
```

#### Entity Type Tags (client must match server)

```javascript
const E_END = 0, E_CELL = 1, E_EJECTED = 4, E_VIRUS = 5, E_LEADER = 6, E_SELF = 7, E_STATS = 8;
```

---

## Server Architecture (main.rs)

### Tick Profiling System

The server maintains a ring buffer of tick performance samples for the `/debug` dashboard:

```rust
const TICK_LOG_CAP: usize = 1200; // 60 seconds at 20Hz

struct TickSample {
    tick: u32,
    duration_us: u32,
    players: u16,
    cells: u16,
    ejected: u16,
    mem_kb: u32,
    wall_ms: u64, // milliseconds since server start
}

struct TickLog {
    samples: Mutex<Vec<TickSample>>,
    start: std::time::Instant,
}
```

The `TickLog` is stored in a `static TICK_LOG: OnceLock<TickLog>`. After each tick, a sample is pushed. The `to_json()` method serializes all samples as a JSON array of arrays: `[[tick, duration_us, players, cells, ejected, mem_kb, wall_ms], ...]`.

### Data Structures

#### Cell

Represents a single physical cell belonging to a player. Each player can have up to `MAX_CELLS` (16) cells.

```rust
struct Cell {
    id: u16,            // unique cell ID, wrapping u16 from AtomicU64 & 0xFFFF
    x: f32,
    y: f32,
    mass: f32,
    launch_dx: f32,     // launch direction X (set on split)
    launch_dy: f32,     // launch direction Y (set on split)
    launch_ticks: u32,  // remaining ticks of launch motion (decelerating)
    merge_timer: u32,   // ticks before this cell can merge with siblings
}
```

- `Cell::new(x, y, mass)` assigns a unique `id` from a global `NEXT_CELL_ID: AtomicU64`.
- `Cell::radius()` returns `mass_to_radius(self.mass)` = `mass.sqrt() * RADIUS_FACTOR`.

#### Player

```rust
struct Player {
    cells: Vec<Cell>,       // all cells owned by this player (1..MAX_CELLS)
    target_x: f32,          // normalized direction X (-1..1) from client input
    target_y: f32,          // normalized direction Y (-1..1) from client input
    last_input_seq: u32,    // last processed input sequence number
    prev_actions: u8,       // action bitmask from last input
    name: String,
    color: u8,              // index into CELL_COLORS (0..11)
    eject_cooldown: u8,     // ticks remaining before next eject allowed
    is_bot: bool,
    wander_ticks: u32,      // ticks remaining in current wander direction
    wander_dx: f32,         // current wander direction X
    wander_dy: f32,         // current wander direction Y
    ai_cooldown: u8,        // ticks until next AI re-evaluation
    personality: u8,         // 0=Grazer, 1=Hunter, 2=Opportunist, 3=Coward, 255=human
}
```

Key methods:
- `Player::new(name, color)` spawns a single cell at a random position with `START_MASS`. Sets `personality: 255` (human).
- `Player::total_mass()` sums all cell masses.
- `Player::center_of_mass()` returns mass-weighted average position of all cells.
- `Player::zoom()` returns `(64.0 / total_mass).min(1.0).powf(0.4).clamp(0.05, 1.0)`.
- `Player::viewport_radius()` returns `(1200.0 / zoom).max(600.0)` -- used for visibility culling.

Spawn position: random within map bounds minus pellet radius border.

```rust
let spawn_x = PELLET_RADIUS + rand_f32() * (MAP_W - 2.0 * PELLET_RADIUS);
let spawn_y = PELLET_RADIUS + rand_f32() * (MAP_H - 2.0 * PELLET_RADIUS);
```

#### Pellet

```rust
struct Pellet {
    id: u16,    // unique ID from AtomicU64 & 0xFFFF
    x: f32,
    y: f32,
    color: u8,  // index 0..7 into PELLET_COLORS
}
```

Created by `random_pellet()`: position anywhere on map, random color 0..7.

#### EjectedMass

```rust
struct EjectedMass {
    x: f32,
    y: f32,
    mass: f32,           // EJECT_PELLET_MASS (13.0)
    vx: f32,             // velocity X component
    vy: f32,             // velocity Y component
    boost_ticks: u32,    // remaining deceleration ticks
    color: u8,           // matches the ejecting player's color
}
```

#### Virus

```rust
struct Virus {
    x: f32,
    y: f32,
    fed_count: u8,   // how many ejected masses have been absorbed (pops at 7)
}
```

Created by `random_virus()`: position within 100..MAP_W-100, 100..MAP_H-100 range.

#### World

```rust
struct World {
    players: HashMap<u64, Player>,
    pellets: Vec<Pellet>,
    ejected: Vec<EjectedMass>,
    viruses: Vec<Virus>,
}
```

`World::new()` spawns `PELLET_COUNT` (1000) pellets and `VIRUS_COUNT` (30) viruses.

#### Session (for reconnection)

```rust
struct Session {
    id: u64,
    name: String,
    room_name: String,
    disconnected_tick: Option<u32>,   // set on disconnect, cleared on reconnect
}
```

Sessions are stored in `Sessions = Arc<RwLock<HashMap<String, Session>>>` keyed by token string.

#### ClientHandle

```rust
struct ClientHandle {
    snap_tx: watch::Sender<Vec<u8>>,      // snapshot delivery channel
    rewind_ticks: f32,                     // smoothed RTT estimate in ticks
    last_active_tick: u32,                 // for timeout detection
    dgram_count: u32,                      // rate limiter counter
    rate_window_tick: u32,                 // start of current rate window
    killed_by: Option<u64>,                // killer player ID (for spectate camera)
    spectate_pos: Option<(f32, f32, f32)>, // (x, y, zoom) last known killer position
}
```

The `spectate_pos` field caches the killer's last known camera position. It is updated every tick during snapshot building (via `clients.iter_mut()`) when the killer is still alive. If the killer subsequently dies or disconnects, `spectate_pos` retains the last known position so the dead player's camera doesn't jump to map center.

#### Room

```rust
struct Room {
    name: String,
    world: Mutex<World>,
    clients: Mutex<HashMap<u64, ClientHandle>>,
    event_tx: broadcast::Sender<(u64, String)>,  // capacity 256
    tick_count: AtomicU32,
    last_tick_us: AtomicU32,    // smoothed tick duration in microseconds
    peak_tick_us: AtomicU32,    // peak tick duration (reset every stats send)
}
```

`Rooms = Arc<RwLock<HashMap<String, Arc<Room>>>>`

#### Spatial Grids

Two spatial grids for collision detection:

**SpatialGrid** (player cells):
```rust
struct SpatialGrid {
    cells: HashMap<(i32, i32), Vec<(u64, usize)>>,  // (player_id, cell_index)
}
```

**PelletGrid** (pellets):
```rust
struct PelletGrid {
    cells: HashMap<(i32, i32), Vec<usize>>,  // pellet index
}
```

Both use `key(x, y) = ((x / GRID_SIZE) as i32, (y / GRID_SIZE) as i32)` and query a 3x3 neighborhood around the target cell.

### PRNG

Thread-local xorshift64 PRNG seeded from system time:

```rust
fn rand_f32() -> f32 {
    thread_local! {
        static STATE: Cell<u64> = Cell::new(
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as u64
        );
    }
    STATE.with(|s| {
        let mut x = s.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        s.set(x);
        (x as u32 as f32) / (u32::MAX as f32)
    })
}
```

### Core Formulas

**Mass to radius:** `radius = sqrt(mass) * RADIUS_FACTOR`

**Speed for mass:** `speed = BASE_SPEED * mass^SPEED_EXPONENT` = `6.6 * mass^(-0.15)`

**Zoom level:** `zoom = (64.0 / total_mass).min(1.0).powf(0.4).clamp(0.05, 1.0)`

**Viewport radius:** `(1200.0 / zoom).max(600.0)` -- half-diagonal of viewport in game units.

### Game Loop (tick_room)

Called at 20 Hz (every 50ms) for each room. Steps execute in order within a single `Mutex<World>` lock:

#### Step 1: Process Inputs and Move Cells

For each player:
1. Decrement `eject_cooldown`.
2. Compute center of mass `(cx, cy)`.
3. Compute target point: `target = center_of_mass + normalized(target_x, target_y) * CURSOR_DISTANCE`.
4. For each cell:
   - **If launching** (`launch_ticks > 0`): move in launch direction with decelerating speed:
     ```
     frac = launch_ticks / SPLIT_LAUNCH_TICKS
     x += launch_dx * SPLIT_LAUNCH_SPEED * frac
     y += launch_dy * SPLIT_LAUNCH_SPEED * frac
     launch_ticks -= 1
     ```
   - **Otherwise**: move toward target point:
     ```
     dx, dy = target - cell_position
     dist = length(dx, dy)
     if dist > 1.0:
         max_speed = speed_for_mass(cell.mass)  // 6.6 * mass^(-0.15)
         speed = max_speed * min(dist / CURSOR_DISTANCE, 1.0)
         cell.x += (dx / dist) * speed
         cell.y += (dy / dist) * speed
     ```
   - Clamp to map bounds: `x.clamp(radius, MAP_W - radius)`, same for y.
   - Decrement `merge_timer`.

#### Step 1 (continued): Split

Edge-triggered on action bit 0:
1. Collect indices of cells with mass >= `MIN_MASS_SPLIT`, sorted by mass descending.
2. For each eligible cell (while total cells < `MAX_CELLS`):
   - Halve the cell's mass.
   - Create a new cell at same position with the halved mass.
   - Set `launch_dx`, `launch_dy` to normalized `target_x/target_y`.
   - Set `launch_ticks = SPLIT_LAUNCH_TICKS` (12).
   - Set `merge_timer = MERGE_DELAY_TICKS` (600).
3. After processing, clear the split flag: `player.prev_actions &= !1u8`.

#### Step 1 (continued): Eject Mass

Level-triggered on action bit 1, rate-limited by `eject_cooldown`:
1. Find largest cell with mass >= `MIN_MASS_EJECT`.
2. Subtract `EJECT_MASS_COST` (16) from the cell.
3. Create an `EjectedMass` at `cell_position + direction * (radius + 5.0)` with:
   - `mass = EJECT_PELLET_MASS` (13)
   - `vx = direction_x * EJECT_SPEED`, `vy = direction_y * EJECT_SPEED`
   - `boost_ticks = EJECT_DECEL_TICKS` (20)
   - `color = player.color`
4. Set `player.eject_cooldown = EJECT_COOLDOWN_TICKS` (5).

#### Step 1b: Push Apart Same-Player Cells

For each pair of cells belonging to the same player:
- Skip cells that are launching (`launch_ticks > 0`).
- Skip cells that can both merge (`both merge_timer == 0`).
- If overlapping (`dist < ri + rj`):
  - `push = overlap * 0.4`
  - If coincident (`dist < 0.01`): push along deterministic axis using `cell.id.wrapping_mul(7) * 0.01` as angle.
  - Otherwise: push along the normal between centers.
- Re-clamp all cells to map bounds after pushing.

#### Step 2: Merge Same-Player Cells

For each pair of cells belonging to the same player:
- Both must have `merge_timer == 0` and `mass >= 0.1`.
- If overlapping (`dist_sq < (ri + rj)^2`): absorb smaller into larger (larger gets all mass, smaller set to 0).
- Remove cells with `mass < 0.1`.

#### Step 3: Build Spatial Grid

Insert all player cells into `SpatialGrid` for efficient cross-player collision detection.

#### Step 4: Player Eating Player (Cross-Player)

For each player cell, query `SpatialGrid::nearby()` for other players' cells:
- Must be different player.
- Eater radius must exceed `victim_radius * EAT_RATIO` (1.1x).
- Eat when `distance < eater_radius - victim_radius * EAT_OVERLAP` (0.6).
- Track eat events, apply mass transfer.
- If all of a player's cells are eaten, they are killed:
  - Send kill event via `event_tx`: `!event:eat:{eater_name}:{victim_name}`
  - Set `killed_by` on the victim's ClientHandle for spectating.
  - Remove the dead player from the world.

#### Step 5: Pellet Consumption

Build `PelletGrid` from all pellets. For each player cell, query nearby pellets:
- Eat if `distance_sq < (cell_radius + PELLET_RADIUS)^2`.
- Add `PELLET_MASS` to cell.
- Send eaten pellet IDs via event: `!pellet:eat:{id}`.
- Remove eaten pellets.

#### Step 6: Ejected Mass Consumption

For each player cell, check all ejected masses:
- Skip if `boost_ticks > 0` (still moving).
- Eat if `distance_sq < (cell_radius + ejected_radius)^2` AND `cell_radius > ejected_radius * EAT_RATIO`.
- Remove eaten ejected mass (using reverse-order `swap_remove`).

#### Step 7: Virus Interaction

**Feeding viruses:** Check moving ejected mass (`boost_ticks > 0`) against viruses. If overlapping, increment `virus.fed_count`. At `fed_count >= 7`, spawn a new virus in the direction the ejected mass was traveling (100 units away), clamped to 50..MAP-50.

**Virus pop:** For player cells larger than virus radius, check overlap. When a large cell hits a virus:
- Split the largest cell into up to `min(8, MAX_CELLS - current_count)` fragments.
- Each fragment gets `cell_mass / (fragment_count + 1)` mass.
- Fragments launch radially at evenly spaced angles.
- Each fragment has `launch_ticks = SPLIT_LAUNCH_TICKS`, `merge_timer = MERGE_DELAY_TICKS`.
- Remove the popped virus.

#### Step 8: Move Ejected Mass

For each ejected mass with `boost_ticks > 0`:
```
frac = boost_ticks / EJECT_DECEL_TICKS
x += vx * frac
y += vy * frac
boost_ticks -= 1
clamp x to [0, MAP_W], y to [0, MAP_H]
```

#### Step 9: Mass Decay (every 5 ticks, `tick % 5 == 0`)

For each cell with `mass > DECAY_THRESHOLD` (200):
```
cell.mass -= cell.mass * DECAY_RATE * 5.0
// = cell.mass * 0.001 per cycle (compensated for 5-tick interval)
```

#### Step 10: Respawn Pellets (every 5 ticks, `tick % 5 == 2`)

While `pellets.len() < PELLET_COUNT`, spawn random pellets. Send pellet spawn event via `event_tx`: `!pellet:spawn:{id}:{x}:{y}:{color}`.

#### Step 11: Respawn Viruses (every 10 ticks, `tick % 10 == 4`)

While `viruses.len() < VIRUS_COUNT`, spawn random viruses.

#### Step 12: Bot Lifecycle

- Count bots and total players.
- While `players.len() < MIN_PLAYERS` (40): spawn bots with:
  - Random name from `BOT_NAMES` (indexed by `bot_id % 15`).
  - `is_bot = true`.
  - Random personality via weighted roll (35% Grazer, 15% Hunter, 35% Opportunist, 15% Coward).
  - Random initial wander direction (angle from `rand_f32() * TAU`).
  - Wander ticks initialized from personality's `wander_min`/`wander_max` range.
  - **Random starting mass from 10 to 500**: `bot.cells[0].mass = START_MASS + rand_f32() * 490.0`.
  - Broadcast `!name:{bot_id}:{name}` event.
- If `total > MIN_PLAYERS && bot_count > 0`: remove the smallest-mass bot (sends `!event:leave:{name}`).

#### Step 13: Bot AI (runs every 5 ticks via `ai_cooldown`)

Each bot re-evaluates every 5 ticks (250ms). Between evaluations, the bot holds its current direction. This prevents oscillation.

Before AI runs, the server collects two lookup tables:
- `other_cells: Vec<(pid, x, y, radius, is_bot)>` -- all player cells.
- `pellet_positions: Vec<(x, y)>` -- all pellet positions.

**Priority-based decision making** using personality-specific `BotParams`:

1. **Flee** (priority 1): If any nearby cell within `flee_range` has radius > `bot_radius * flee_ratio`, flee in the opposite direction. Accumulate flee vectors for all threats (multi-threat handling). If fleeing, set direction and skip remaining priorities.

2. **Chase** (priority 2): Find the nearest cell within `chase_range` that the bot can eat (`bot_radius > target_radius * chase_ratio`). If `chase_bots` is false, skip bot targets. Move toward the target. If within split-kill range (`dist < SPLIT_LAUNCH_SPEED * SPLIT_LAUNCH_TICKS * 2.0`), `split_chance` probability to trigger split (action bit 0). **Hunter-specific**: when chasing, set `ai_cooldown = 10` (500ms) to hold chase direction longer. If chasing, set direction and skip remaining priorities.

3. **Random eject** (between chase and pellet seek): If `eject_chance > 0.0` and bot mass > 200, roll for random eject (action bit 1). This is Opportunist-specific behavior simulating accidental W-taps.

4. **Seek pellet** (priority 3): Find the nearest pellet within `pellet_range`. Move toward it.

5. **Wander** (priority 4): When `wander_ticks` reaches 0, pick a new random direction. If `edge_bias > 0.0` (Coward personality), blend the random direction with a vector toward the nearest corner:
   ```
   edge_dx = if bx < MAP_W/2 then -1 else 1
   edge_dy = if by < MAP_H/2 then -1 else 1
   wx = wx * (1 - edge_bias) + edge_dx * edge_bias
   ```
   Normalize the blended vector. Set `wander_ticks` from personality's `wander_min`/`wander_max` range.

6. **Spontaneous split while wandering**: Hunter (1) and Opportunist (2) personalities have a 1% chance per AI cycle to split while wandering.

#### Step 14: Build Leaderboard (every 5 ticks, `tick % 5 == 3`)

Sort all players by total mass descending, keep top 10.

#### Step 15: Build Per-Client Snapshots

Uses `clients.iter_mut()` (mutable iteration) because the loop updates `spectate_pos` on each client handle.

For each connected client, build a binary snapshot (reusing a single `Vec<u8>` buffer):

1. Determine camera position (priority order):
   a. **Alive player**: own center of mass, own zoom, own viewport radius.
   b. **Dead with killer alive**: killer's center of mass and zoom. **Updates `handle.spectate_pos = Some((cx, cy, zoom))`** to cache the position.
   c. **Dead with killer gone but cached position**: uses `spectate_pos` values. Viewport computed as `(1200.0 / sz).max(600.0)`.
   d. **Dead with no killer info**: map center `(MAP_W/2, MAP_H/2)`, zoom `0.5`, viewport `1200.0`.
2. Compute viewport radius for visibility culling.
3. Collect visible entities:
   - **Player cells**: within `viewport_radius_sq` of camera.
   - **Ejected mass**: within viewport AND not occluded by own large cells.
   - **Viruses**: within viewport.
4. Serialize into the entity-type-length-value binary format (see Network Protocol section).
5. Include leaderboard entries (only when recomputed, every 5 ticks).
6. Include self-state (always, 1 entry). When dead, `cell_count = 0` signals death to client.
7. Include server stats (every 10 ticks, `tick % 10 == 0`).
8. Send via `watch::Sender` -- always-latest semantics.

Occlusion check: skip ejected mass that is behind one of the client's own cells:
```
occluded(x, y, r) = any own cell where dist_sq < (cell_r - r)^2 AND cell_r > r * 2.0
```

### Tick Loop

The tick loop runs in a tokio task with a fixed-timestep accumulator:

```rust
let tick_duration = Duration::from_millis(TICK_MS);
let max_catch_up: u32 = 3;  // cap catch-up to prevent death spiral
let mut last_tick = Instant::now();
loop {
    sleep(Duration::from_millis(TICK_MS / 2)).await;
    let now = Instant::now();
    let elapsed = now.duration_since(last_tick);
    let ticks_due = (elapsed.as_millis() as u32 / TICK_MS as u32).min(max_catch_up);
    if ticks_due == 0 { continue; }
    last_tick += tick_duration * ticks_due;
    // Tick all rooms
    for room in rooms.values() {
        tick_room(room);
        // Smooth tick duration measurement (EMA: prev * 9/10 + new * 1/10)
        // Track peak tick duration (reset on stats send)
        // Log tick sample for /debug dashboard
        // Reap stale clients
    }
}
```

The sleep is `TICK_MS / 2` (25ms) to allow catching up if a tick takes too long, capped at 3 catch-up ticks to prevent death spiral.

Tick duration is measured and stored as a smoothed EMA: `smoothed = prev * 9/10 + new * 1/10`. Stored as `last_tick_us: AtomicU32` on the Room. Peak tick duration is tracked separately via `peak_tick_us: AtomicU32` with `fetch_max`, reset to 0 every time server stats are included in a snapshot.

### Stale Client Reaping

`reap_stale_clients()` runs after each tick:
1. Clients inactive for `CLIENT_TIMEOUT_TICKS` (200) are removed from `clients` map and their session gets `disconnected_tick` set.
2. Sessions with `disconnected_tick` older than `RECONNECT_GRACE_TICKS` (600) are fully removed -- player removed from world, leave event sent.

### Debug Dashboard (/debug)

The server serves a performance debug dashboard at `GET /debug` as an inline HTML page (`DEBUG_HTML` constant in main.rs). It also exposes `GET /debug/data` as a JSON endpoint returning tick profiling data.

**Dashboard features:**
- **Stats bar**: avg tick time, peak (30s), player/cell/ejected counts, memory usage, spike count, uptime
- **Tick duration chart**: canvas-rendered time series with configurable spike threshold (default 5ms) and 50ms budget line
- **Entity count chart**: cells (green) and ejected mass (orange) time series
- **Spike list**: scrollable list of ticks that exceeded the spike threshold
- **Auto-refresh**: polls `/debug/data` every 1 second when enabled

The `/debug/data` endpoint returns the `TickLog` as JSON: an array of 7-element arrays `[tick, duration_us, players, cells, ejected, mem_kb, wall_ms]`.

### Connection Handling (handle_client)

1. Accept incoming WebTransport session.
2. Accept bidirectional stream.
3. Read first line -- either `!room:{name}:{player_name}` or `!reconnect:{token}`.
4. For new connections:
   - Sanitize room name (alphanumeric, `-`, `_`, max 32 chars).
   - Sanitize player name (no `:`, `;`, newlines, max 20 chars).
   - Generate session token: `hex(SHA256("{id}:{nanos}")[..16])` (32 hex chars).
   - Create player, insert into world.
5. For reconnections:
   - Look up session by token, clear `disconnected_tick`.
   - If player still exists, merge all cells into one at center of mass.
   - If player was removed, create new player with same ID.
6. Send `!id:{id}:{token}\n`.
7. Send initial pellet data: `!pellets:{id}:{x}:{y}:{color};{id}:{x}:{y}:{color};...\n` (all pellets at once, integer coords).
8. Send name announcements for all existing players: `!name:{id}:{name}\n` for each.
9. Broadcast own name: `!name:{id}:{name}`.
10. Spawn event forwarder task (broadcast rx -> bidi stream write).
11. Spawn datagram reader task.
12. Spawn datagram writer task.
13. Main task reads chat from bidi stream.

### Datagram Reader

Reads datagrams from the QUIC connection. Each datagram format:

```
[u32 latest_seq, u8 count, u32 last_snap_ack, (i8 dir_x, i8 dir_y, u8 actions) * count]
```

Processing:
1. Validate minimum 9 bytes.
2. Rate limit: track `dgram_count` per 20-tick window, reject if > `MAX_DGRAMS_PER_SEC` (60).
3. Update RTT estimate: `rewind_ticks = rewind_ticks * 0.85 + raw * 0.15` where `raw = current_tick - last_snap_ack`.
4. Parse the last input in the redundancy buffer (most recent).
5. Update player state: `target_x = dir_x / 127.0`, `target_y = dir_y / 127.0`, `prev_actions = actions`, `last_input_seq = latest_seq`.

### Datagram Writer

Watches the per-client `watch::Receiver`. On change, sends the snapshot as a QUIC datagram. Stale snapshots are silently dropped by the watch channel.

### Event Forwarder

Subscribes to the room's `broadcast::Sender`. Forwards all events from other clients (sender ID != own ID) to the bidi stream. Events include: chat, pellet events, kill events, name announcements, leave events.

### Chat Loop

Reads from bidi stream. Rate-limited to one message per `STREAM_MSG_RATE_TICKS` (4 ticks = 200ms). Messages capped at `MAX_CHAT_MSG_LEN` (200 chars). Messages starting with `!` are silently discarded. Sends `"{name}: {message}"` via broadcast.

### Disconnect Cleanup

On disconnect:
1. Remove from `clients` map.
2. Set `disconnected_tick` on session (grace period starts).
3. Abort datagram reader and writer tasks.
4. Print disconnect message.

### HTTPS Routes

The axum server has three routes:

| Route | Handler |
|-------|---------|
| `GET /` | Serves `index.html` with `__CERT_HASH__` and `__WT_PORT__` replaced |
| `GET /debug` | Serves the inline debug dashboard HTML |
| `GET /debug/data` | Returns tick profiling JSON (Content-Type: application/json) |

---

## Client Architecture (index.html)

### HTML Structure

```html
<canvas id="canvas">          <!-- Full-screen game canvas -->
<div id="status">              <!-- Connection status overlay (bottom center) -->
<div id="lobby">               <!-- Pre-game lobby (name/room input, Play button) -->
  <div class="theme-toggle">   <!--   Dark mode toggle (top-right of lobby) -->
  <h1>Agar.io</h1>
  <p>Move with mouse | Space to split | W to eject mass</p>
  <input id="nameInput">       <!--   Player name -->
  <input id="roomInput">       <!--   Room name -->
  <button id="joinBtn">Play</button>
  <p class="hint">             <!--   Keyboard hints -->
</div>
<div id="death">               <!-- Death screen (score, peak, Play Again button) -->
<script>                        <!-- All game logic, inline -->
```

### CSS

- Full-screen canvas with no margin/padding.
- Background: `#111` for body.
- Lobby: centered flexbox, light background (`#f2fbf2`), green buttons (`#4CAF50`).
- Death screen: centered flexbox, semi-transparent black overlay (`rgba(0,0,0,0.6)`), white text.
- Status bar: fixed bottom center, semi-transparent black.
- Meta viewport tag for mobile: `width=device-width, initial-scale=1.0, maximum-scale=1.0, user-scalable=no`.

#### Dark Theme

A toggle switch in the top-right corner of the lobby lets users switch between light and dark themes. State persists via `localStorage.getItem("darkMode")` / `localStorage.setItem("darkMode", darkMode)`.

Dark theme CSS rules (applied via `body.dark` class):
- Lobby background: `#1a1a2e` (instead of `#f2fbf2`)
- Lobby title: `#e0e0e0` (instead of `#333`)
- Lobby subtitle: `#999` (instead of `#666`)
- Input fields: `background: #2a2a3e`, `border-color: #444`, `color: #e0e0e0`, placeholder `#777`
- Hints: `#777`, kbd background `#333`, border `#555`, text `#aaa`
- Theme toggle label: `#999`

The dark theme also affects in-game rendering:
- Canvas clear color: `#1a1a2e` (dark) vs `#f2fbf2` (light)
- Grid lines: `#2a2a40` (dark) vs `#c8c8c8` (light)
- Map border stroke: `#555` (dark) vs `#333333` (light)

Toggle implementation:
```javascript
let darkMode = localStorage.getItem("darkMode") === "true";
function applyTheme() {
    document.body.classList.toggle("dark", darkMode);
    document.getElementById("themeToggle").classList.toggle("on", darkMode);
}
function toggleTheme() {
    darkMode = !darkMode;
    localStorage.setItem("darkMode", darkMode);
    applyTheme();
}
applyTheme();
```

The toggle switch is a styled `.theme-toggle` div with a `.track` and `.thumb` child. The `.on` class slides the thumb right and changes the track to green (`#4CAF50`).

### State Variables

Key client state:

```javascript
let myId = null, myName = "", sessionToken = null;
let alive = true, peakMass = 0, lastMass = 0, deathTime = 0;
const SPECTATE_DURATION = 3000; // ms to spectate killer before death screen
let camX = MAP_W / 2, camY = MAP_H / 2, zoom = 1.0;
let targetCamX = camX, targetCamY = camY, targetZoom = 1.0;
let targetDirX = 0, targetDirY = 0;
let actionFlags = 0, ejectHeld = false;
let inputSeq = 0, lastSnapTick = 0;
const recentInputs = [];    // [{dirX, dirY, actions}] for redundancy
const pellets = new Map();  // id -> {x, y, color} (from reliable stream)
const nameCache = new Map(); // player_id -> name
const interpBuffer = [];     // snapshot interpolation buffer
let smoothRtt = 0, lastSnapTime = 0, smoothInterval = TICK_MS, smoothJitter = 0;
let interpDelay = 100, clockOffset = null;
let lastProcessedTick = 0, packetCount = 0, lostPackets = 0;
let leaderboard = [];        // [{id, mass}]
let serverStats = {tickUs: 0, players: 0, budgetPct: 0, memKb: 0, peakUs: 0, cells: 0, ejected: 0};
const killFeed = [];         // [{text, color, time}]
let selfState = null;        // {id, lastInputSeq, cellCount}
let myCells = [];            // [{x, y, errX, errY, mass, radius, color, cellId}]
const inputBuffer = [];      // [{seq, dirX, dirY, mask}]
const inputSendTimes = new Map(); // seq -> timestamp
const cellVisuals = new Map(); // cellId -> {x, y, radius, color, owner, tx, ty, tr, lastSeen}
const wobblePhases = new Map(); // cellId -> Float32Array of phase/freq/amp triples
let lastRenderTime = performance.now();
```

### Input Handling

#### Mouse Input

```javascript
canvas.addEventListener("mousemove", (e) => {
    const mx = e.clientX - canvas.width / 2;
    const my = e.clientY - canvas.height / 2;
    const dx = mx / zoom;
    const dy = my / zoom;
    const len = Math.sqrt(dx * dx + dy * dy);
    if (len > 5) {  // deadzone
        targetDirX = dx / len;
        targetDirY = dy / len;
    }
});
```

Mouse position is relative to screen center, divided by zoom to get game-world direction. Deadzone of 5 pixels.

#### Keyboard Input

- **Space**: sets `actionFlags |= 1` (split, edge-triggered -- cleared each tick).
- **W**: sets `ejectHeld = true` (level-triggered, cleared on keyup).
- Input handlers skip `<INPUT>` elements (for chat/name fields).

#### Touch Input

Touch-specific constants: `TOUCH_BTN_R = 40`, `TOUCH_BTN_MARGIN = 30`.

Two virtual buttons:
- **Split** button: bottom-left corner.
- **Eject** button: bottom-right corner.

Touch processing:
- `touchstart`: check if touch hits a button (with 10px expanded hitbox). Split button sets `actionFlags |= 1`, eject button sets `ejectHeld = true`.
- `touchmove`: first non-button touch controls movement direction (deadzone 30 pixels, larger than mouse).
- `touchend`: release eject if eject button no longer held.
- All touch handlers use `{ passive: false }` and `e.preventDefault()`.

### Input Sending (20 Hz)

`setInterval` at `TICK_MS` (50ms). **IMPORTANT: This interval ONLY sends datagrams. It does NOT run prediction. Prediction runs in the render loop at display rate.**

1. Increment `inputSeq`.
2. Compute `actions = (actionFlags & 1) | (ejectHeld ? 2 : 0)`.
3. Clear edge-triggered split: `actionFlags &= ~1`.
4. Quantize direction to i8: `Math.round(clamp(targetDirX * 127, -127, 127))`.
5. Maintain redundancy buffer (`INPUT_REDUNDANCY = 3` recent inputs).
6. Build datagram:
   ```
   [u32 inputSeq, u8 count, u32 lastSnapTick, (i8 dirX, i8 dirY, u8 actions) * count]
   Total: 9 + count * 3 bytes
   ```
7. Send via `dgWriter.write(data)`.
8. Push to `inputBuffer` and `inputSendTimes` for prediction/RTT measurement.
9. Cap `inputBuffer` at 200 entries, prune old `inputSendTimes`.

### Client-Side Prediction

`moveCellsToTarget(cells, dirX, dirY, scale)` replicates server movement. The `scale` parameter enables fractional-tick prediction:

```javascript
function moveCellsToTarget(cells, dirX, dirY, scale) {
    if (scale === undefined) scale = 1.0;
    if (cells.length === 0) return;
    // Compute center of mass
    let totalMass = 0, cx = 0, cy = 0;
    for (const c of cells) { cx += c.x * c.mass; cy += c.y * c.mass; totalMass += c.mass; }
    if (totalMass < 0.01) return;
    cx /= totalMass; cy /= totalMass;
    // Normalize direction
    const dlen = Math.sqrt(dirX * dirX + dirY * dirY);
    if (dlen < 0.01) return;
    const ndx = dirX / dlen, ndy = dirY / dlen;
    // Target = center + normalized_dir * CURSOR_DISTANCE
    const tx = cx + ndx * CURSOR_DISTANCE, ty = cy + ndy * CURSOR_DISTANCE;
    for (const c of cells) {
        const dx = tx - c.x, dy = ty - c.y;
        const dist = Math.sqrt(dx * dx + dy * dy);
        if (dist > 1) {
            const maxSpd = 6.6 * Math.pow(c.mass, -0.15);  // hardcoded BASE_SPEED
            const spd = maxSpd * Math.min(dist / CURSOR_DISTANCE, 1.0) * scale;
            c.x = clamp(c.x + (dx / dist) * spd, c.radius, MAP_W - c.radius);
            c.y = clamp(c.y + (dy / dist) * spd, c.radius, MAP_H - c.radius);
        }
    }
}
```

### Snapshot Processing

#### Parsing

Binary format is entity-type-length-value (see Network Protocol section). The parser reads the 16-byte header, then loops over entity blocks until `E_END` (0) or end of buffer. Unknown entity types are skipped using `count * perEntity` bytes.

Returns: `{tick, camX, camY, zoom, cells, ejected, viruses, leaders, self_state}`

#### onSnapshot(raw)

1. **Skip stale**: ignore if `snap.tick <= lastProcessedTick`.
2. **Update visual targets for other players' cells** (skips cells owned by `myId`):
   - New cells: snap to position immediately.
   - Existing cells: update `tx, ty, tr` (smoothing happens in render loop).
   - Remove cells not seen for 500ms.
3. **Track packet loss**: if `tick > lastProcessedTick + 1`, count the gap as lost packets.
4. **Update camera targets** from snapshot (`camX`, `camY`, `zoom`).
5. **Update leaderboard** if new leaders present.
6. **Self-state reconciliation** -- **guarded by `myId !== null`**: this prevents processing stale snapshots during the window between `resetGameState()` (which sets `myId = null`) and receiving a new `!id:` message on the fresh connection. Without this guard, a snapshot from the dying connection could set `alive = false` and trigger the death screen on the new game session.
7. **RTT measurement**: `smoothRtt = smoothRtt * 0.9 + (now - inputSendTimes[confirmed]) * 0.1`.
8. **Adaptive interpolation delay**:
   ```javascript
   smoothInterval = smoothInterval * 0.9 + interval * 0.1;
   smoothJitter = smoothJitter * 0.9 + jitter * 0.1;
   interpDelay = clamp(smoothInterval + 2 * smoothJitter, INTERP_DELAY_MIN, INTERP_DELAY_MAX);
   ```
9. **Clock sync**: slow EWMA to resist RTT jitter:
   ```javascript
   measuredOffset = now - smoothRtt / 2 - snap.tick * TICK_MS;
   clockOffset = clockOffset === null ? measuredOffset : clockOffset * 0.98 + measuredOffset * 0.02;
   ```
10. **Push to interpolation buffer** (capped at 30 entries).

#### Interpolation (getInterpState)

Given `renderTime = now - interpDelay`:

1. Find two bracketing snapshots where `a.time <= renderTime < b.time`.
2. Compute interpolation factor `t = (renderTime - a.time) / (b.time - a.time)`.
3. If no bracket found, extrapolate from the two most recent snapshots (capped at `EXTRAP_MAX_MS`).
4. If only one snapshot, use it directly (`t = 1`).

---

## Client Movement Smoothing System (CRITICAL)

**This is the most important visual system in the client.** It has three independent layers that work together to produce smooth, jitter-free movement. ALL THREE LAYERS MUST BE PRESENT. Removing any single one degrades smoothness noticeably. This is the industry-standard approach used in games like Overwatch and Rocket League.

### Layer 1: 60fps Frame-Rate-Independent Prediction

**What it does**: Eliminates the 20Hz position staircase by running prediction every frame instead of every tick.

**How it works**: `moveCellsToTarget` is called from `render()` (which runs via `requestAnimationFrame` at display rate, typically 60fps or higher) with `scale = dt / TICK_MS`. This means each frame advances the predicted position by a fraction of a full tick, proportional to the time elapsed since the last frame.

**Critical detail**: The 20Hz `setInterval` only sends datagrams. It does NOT call `moveCellsToTarget` or update `myCells` positions. All prediction happens in the render loop.

```javascript
// In render():
if (alive && myCells.length > 0) {
    moveCellsToTarget(myCells, targetDirX, targetDirY, dt / TICK_MS);
    // ... error decay follows
}
```

When called during reconciliation (replaying unconfirmed inputs after a server snapshot), `scale` is omitted (defaults to 1.0 for a full tick):

```javascript
// In onSnapshot reconciliation:
for (const inp of inputBuffer) {
    moveCellsToTarget(myCells, inp.dirX, inp.dirY);  // no scale = full tick
}
```

### Layer 2: Pixel-Snapped Camera Transform

**What it does**: Eliminates sub-pixel anti-aliasing jitter on cell boundaries caused by fractional camera positions.

**How it works**: The world transform uses `Math.round(camX * zoom) / zoom` to snap the camera to pixel boundaries before applying the transform.

```javascript
// In render():
ctx.save();
ctx.translate(canvas.width / 2, canvas.height / 2);
ctx.scale(zoom, zoom);
ctx.translate(-Math.round(camX * zoom) / zoom, -Math.round(camY * zoom) / zoom);
```

This also applies to the map border drawing, which uses its own transform:

```javascript
ctx.translate(-Math.round(camX * zoom) / zoom, -Math.round(camY * zoom) / zoom);
```

**Why it matters**: Without pixel snapping, the camera's sub-pixel position causes cell borders to render at slightly different sub-pixel offsets each frame. Canvas 2D anti-aliases these differently, producing a visible shimmer/jitter effect on cell edges even when the cell is not moving. This is especially noticeable on large cells with thick borders.

### Layer 3: Reconciliation Error Decay

**What it does**: Prevents the periodic micro-jumps that server reconciliation would otherwise cause every time a new snapshot arrives.

**How it works**: On every server snapshot reconciliation, the difference between the old predicted position and the new reconciled position is stored as `errX`/`errY` per cell. The display position is `predicted + error`. The error decays exponentially with a 100ms halflife.

**In onSnapshot (reconciliation)**:

```javascript
// 1. Save old predicted positions before reconciliation
const oldPos = new Map();
for (const c of myCells) {
    oldPos.set(c.cellId, { x: c.x, y: c.y, errX: c.errX || 0, errY: c.errY || 0 });
}

// 2. Rebuild myCells from server state
myCells = serverCells.map(c => ({
    x: c.x, y: c.y, errX: 0, errY: 0,
    mass: c.radius * c.radius / (RADIUS_FACTOR * RADIUS_FACTOR),
    radius: c.radius, color: c.color, cellId: c.cellId
}));

// 3. Replay unconfirmed inputs (full tick scale, no scale parameter)
const confirmed = snap.self_state.lastInputSeq;
while (inputBuffer.length && inputBuffer[0].seq <= confirmed) inputBuffer.shift();
for (const inp of inputBuffer) {
    moveCellsToTarget(myCells, inp.dirX, inp.dirY);
}

// 4. Compute error: difference between where we were and where we should be
for (const c of myCells) {
    const old = oldPos.get(c.cellId);
    if (old) {
        c.errX = old.errX + (old.x - c.x);
        c.errY = old.errY + (old.y - c.y);
    }
}
```

**In render() (error decay)**:

```javascript
// Decay reconciliation error (100ms halflife)
const errDecay = Math.pow(0.5, dt / 100);
let totalMass = 0, cx = 0, cy = 0;
for (const c of myCells) {
    c.errX = (c.errX || 0) * errDecay;
    c.errY = (c.errY || 0) * errDecay;
    // Snap error to zero when negligible
    if (Math.abs(c.errX) < 0.01) c.errX = 0;
    if (Math.abs(c.errY) < 0.01) c.errY = 0;
    // Display position = predicted + decaying error
    const dx = c.x + c.errX, dy = c.y + c.errY;
    cx += dx * c.mass; cy += dy * c.mass; totalMass += c.mass;
}
// Camera targets the display position center of mass
if (totalMass > 0) { targetCamX = cx / totalMass; targetCamY = cy / totalMass; }
```

**In render() (drawing own cells)**:

```javascript
for (const c of sorted) {
    const dx = c.x + (c.errX || 0), dy = c.y + (c.errY || 0);
    drawCell(dx, dy, c.radius, c.color, null, false, c.cellId, wobbleTime);
}
```

### Camera Smoothing

The camera targets the display position (predicted + error) center of mass, with frame-rate-independent 40ms halflife smoothing:

```javascript
const camAlpha = 1 - Math.pow(0.5, dt / 40);   // 40ms halflife
const zoomAlpha = 1 - Math.pow(0.5, dt / 80);   // 80ms halflife
camX += (targetCamX - camX) * camAlpha;
camY += (targetCamY - camY) * camAlpha;
zoom += (targetZoom - zoom) * zoomAlpha;
```

### Summary of Layer Interactions

```
Server snapshot arrives (20Hz):
  -> Reconciliation: rebuild from server state, replay inputs, compute error
  -> errX/errY captures the position correction

render() runs every frame (60fps+):
  -> Layer 1: moveCellsToTarget(myCells, dir, scale=dt/TICK_MS) -- advances prediction
  -> Layer 3: errDecay = pow(0.5, dt/100) -- shrinks error toward zero
  -> Display position = predicted (c.x, c.y) + decaying error (c.errX, c.errY)
  -> Camera targets display position center of mass
  -> Layer 2: pixel-snap camera in transform -- eliminates sub-pixel jitter
  -> Draw own cells at display position (predicted + error)
```

---

### Rendering Pipeline

`requestAnimationFrame` loop. Frame-rate-independent smoothing factors:

```javascript
const cellAlpha = 1 - Math.pow(0.5, dt / SMOOTH_HALFLIFE_MS);    // 60ms halflife
const camAlpha = 1 - Math.pow(0.5, dt / 40);                      // 40ms halflife
const zoomAlpha = 1 - Math.pow(0.5, dt / 80);                     // 80ms halflife
```

#### Draw Order

1. **Clear**: fill with `darkMode ? "#1a1a2e" : "#f2fbf2"`.
2. **Grid** (screen space): lines every `GRID_SPACING` (40) game units, computed from visible range. Color `darkMode ? "#2a2a40" : "#c8c8c8"`. Line coordinates are snapped with `| 0` and offset by `+ 0.5` for crisp 1px lines.
3. **Map border** (own transform): `strokeRect(0, 0, MAP_W, MAP_H)`, color `darkMode ? "#555" : "#333333"`, lineWidth 8. Uses pixel-snapped camera transform.
4. **Pellets** (screen space, manually transformed): draw from `pellets` Map. Each is a circle at radius `5 * zoom`. Skip if off-screen or `sr < 0.5`. Color from `PELLET_COLORS[color % 8]`.
5. **World transform**: `translate(canvas.width/2, canvas.height/2), scale(zoom), translate(-Math.round(camX * zoom) / zoom, -Math.round(camY * zoom) / zoom)`.
6. **Ejected mass** (from latest snapshot): semi-transparent (`globalAlpha = 0.8`), colored circles.
7. **Viruses** (from latest snapshot): green spiky circles with 20 spikes, alternating inner/outer radius (0.85/1.15 of `massToRadius(100)`), `globalAlpha = 0.6`.
8. **Other players' cells**: exponential smoothing toward target positions:
   ```javascript
   vis.x += (vis.tx - vis.x) * cellAlpha;
   vis.y += (vis.ty - vis.y) * cellAlpha;
   vis.radius += (vis.tr - vis.radius) * cellAlpha;
   ```
   Sorted by radius ascending (smallest drawn first). Bodies drawn first, then names in a second pass.
9. **Own cells**: drawn at display position (predicted + error). Sorted by radius ascending. Bodies drawn first, then names in a second pass.
10. **Restore transform**.
11. **HUD elements** (screen space): kill feed, leaderboard, minimap, score, HUD stats, touch buttons.
12. **Spectate timer check**: `if (!alive && deathTime > 0 && now - deathTime > SPECTATE_DURATION)` -- shows death screen and clears `deathTime`. This runs per-frame in render(), not in onSnapshot().

#### Cell Drawing (drawCell)

Each cell is drawn with:
- Fill color from `CELL_COLORS[colorIdx % 12]`.
- Stroke (border) with darkened color (`* 0.7` per channel), lineWidth `max(3, radius * 0.06)`.
- **Wobble physics**: if `cellId != null && screenR > WOBBLE_MIN_SCREEN_R` (12), use `drawWobbleCell`. Otherwise, simple `arc()`.
- **Name text**: if `screenRadius > 20`, draw bold text with font size `max(12, radius * 0.4)`, black outline (lineWidth 3), white fill.

#### Wobble/Jelly Physics (drawWobbleCell)

Each cell has persistent wobble phases (per cellId): `WOBBLE_POINTS` (30) points, each with 3 values: `phase`, `freq` (1.5-3.5 Hz), `amplitude` (0.4-1.0).

For each boundary point:
```javascript
offset = radius * WOBBLE_AMP * relativeAmp * sin(time * freq + phase);
r = radius + offset;
px = x + cos(angle) * r;
py = y + sin(angle) * r;
```

Points are connected with quadratic bezier curves through midpoints to create a smooth closed path.

Pre-allocated scratch buffers (`Float32Array`) avoid per-frame GC.

#### Virus Drawing (drawVirus)

20 spikes, alternating radius: `baseR * 1.15` (outer) and `baseR * 0.85` (inner) where `baseR = massToRadius(100)`. Color: `#33ff33` fill, `#20cc20` stroke, `globalAlpha = 0.6`.

#### Leaderboard

Top-right corner, 200px wide. Header "Leaderboard", then up to 10 entries showing rank and name left-aligned, **mass right-justified** against the right edge of the panel. If the local player is not in top 10, their rank is computed and replaces the 10th slot. Self is highlighted with `rgba(255,255,255,0.2)` background and yellow text (`#ffff44`).

The mass is drawn with `ctx.textAlign = "right"` and positioned at `x + w - 12`, while the rank and name are drawn with `ctx.textAlign = "left"` at `x + 12`.

#### Minimap

Bottom-right corner, 150x150px. Semi-transparent black background. Shows map boundary and own position as a colored dot (size scaled by mass, clamped 3..10).

#### Kill Feed

Top-left corner. Up to `KILL_FEED_MAX` (5) entries, each lasting `KILL_FEED_DURATION` (4000ms). Entries involving the local player are yellow, others white. Leave events are gray (`#888`). Fades out over last 1000ms.

#### Score Display

Bottom center. Bold 20px text "Score: {mass}" with black outline and white fill.

#### HUD Stats

Bottom-left corner, 190x132px semi-transparent box showing:
- Line 1: `FPS: {fps} | RTT: {rtt}ms`
- Line 2: `Loss: {loss}% | Interp: {delay}ms`
- Line 3: `Tick: {ms}ms ({budget}%)` -- color-coded: green < 50%, yellow < 80%, red > 80%
- Line 4: `Peak: {peakMs}ms` -- color-coded: green < 25ms, yellow < 40ms, red > 40ms
- Line 5: `Cells: {cells} | Eject: {ejected}`
- Line 6: `{players}p | {memory}`

Memory is displayed as MB if > 1024 KB, otherwise KB.

- Line 7: `[Debug Dashboard]` -- clickable link (blue `#4af`), opens `/debug` in new tab

All text is 11px monospace, green `#0f0` by default. The debug dashboard link has a click handler on the canvas that checks coordinates within the HUD region.

#### Touch Buttons

Only shown on touch devices (`'ontouchstart' in window`). Two 40px-radius semi-transparent circles:
- Split button: bottom-left
- Eject button: bottom-right (green when held)

### Death/Respawn Flow

1. When server sends `cellCount === 0` in self-state AND `myId !== null` (the guard prevents processing before ID assignment), client sets `alive = false`, clears `myCells`, cleans up wobble phases, and records `deathTime = performance.now()`.
2. Camera follows killer's view -- the server sends the killer's camera position (or cached `spectate_pos`) in the snapshot header fields `camX`, `camY`, `zoom`.
3. **Spectate timer is checked in `render()`, not in `onSnapshot()`**: per-frame, the render loop checks `if (!alive && deathTime > 0 && now - deathTime > SPECTATE_DURATION)`. This decouples the death screen timing from network tick rate, ensuring consistent 3-second spectate regardless of snapshot arrival timing.
4. After `SPECTATE_DURATION` (3000ms), `showDeath()` displays the death screen with score and peak mass, and sets `deathTime = 0` to prevent re-triggering.
5. "Play Again" button calls `resetGameState()` which performs a full state reset:
   ```javascript
   function resetGameState() {
       alive = true;
       peakMass = 0;
       lastMass = 0;
       deathTime = 0;
       myCells = [];
       myId = null;          // critical: prevents onSnapshot from processing stale data
       selfState = null;
       inputBuffer.length = 0;
       inputSeq = 0;
       lastProcessedTick = 0;
       lastSnapTick = 0;
       sessionToken = null;
       interpBuffer.length = 0;
       clockOffset = null;
       smoothRtt = 0;
       lastSnapTime = 0;
       cellVisuals.clear();
       wobblePhases.clear();
       inputSendTimes.clear();
   }
   ```
   Then closes the existing transport connection. The reconnect loop in `main()` starts a fresh connection.

**Important**: Setting `myId = null` in `resetGameState()` is what triggers the guard in `onSnapshot()` (`if (snap.self_state && myId !== null)`). Without this guard, stale snapshots from the closing connection could corrupt the new game's state before the fresh connection assigns a new ID.

### Connection and Reconnection

`main(roomName)` retries up to `MAX_RETRIES` (10) with exponential backoff (1s, 2s, ..., max 5s).

`connect(roomName)`:
1. Create `WebTransport` with `serverCertificateHashes`.
2. Wait for `transport.ready`.
3. Start datagram reader task.
4. Start 20Hz input sender.
5. Open bidirectional stream.
6. Send `!reconnect:{token}\n` if session token exists, otherwise `!room:{room}:{name}\n`.
7. Read stream messages in a loop, parsing commands.

### Stream Message Parsing

| Message | Action |
|---------|--------|
| `!id:{id}:{token}` | Set `myId` and `sessionToken` |
| `!pellets:{data}` | Bulk load all pellets (semicolon-separated `id:x:y:color`) |
| `!pellet:spawn:{id}:{x}:{y}:{color}` | Add single pellet |
| `!pellet:eat:{id}` | Remove pellet |
| `!name:{id}:{name}` | Cache player name |
| `!event:eat:{eater}:{victim}` | Add to kill feed |
| `!event:leave:{name}` | Add "{name} left" to kill feed |
| `!error:*` | Clear session token |

---

## Network Protocol

### Input Datagram (Client -> Server, unreliable, 20 Hz)

```
Offset  Size  Type   Field
0       4     u32    inputSeq (monotonically increasing)
4       1     u8     count (number of input entries, 1..INPUT_REDUNDANCY)
5       4     u32    lastSnapTick (last received snapshot tick)
9+i*3   1     i8     dirX (normalized * 127, clamped to -127..127)
10+i*3  1     i8     dirY (normalized * 127, clamped to -127..127)
11+i*3  1     u8     actions (bit 0: split, bit 1: eject)
```

Total size: `9 + count * 3` bytes. All multi-byte values are little-endian.

The redundancy buffer sends the last `count` inputs (most recent last). The server uses only the last entry. This provides resilience against packet loss without requiring retransmission.

### Snapshot Datagram (Server -> Client, unreliable, per tick)

Uses an entity-type-length-value format. All values are little-endian.

#### Header (16 bytes)

```
Offset  Size  Type   Field
0       4     u32    tick
4       4     f32    camX (camera position X)
8       4     f32    camY (camera position Y)
12      4     f32    zoom (camera zoom level)
```

#### Entity Blocks

After the header, a sequence of entity blocks until `ENTITY_END`:

```
Offset  Size  Type   Field
0       1     u8     entityType (0 = end)
1       2     u16    count (number of entities)
3       1     u8     perEntity (bytes per entity)
4+      ...   ...    count * perEntity bytes of entity data
```

#### ENTITY_PLAYER_CELL (type 1, 19 bytes each)

```
Offset  Size  Type   Field
0       2     u16    owner (player ID, truncated from u64)
2       2     u16    cellId (unique cell identifier)
4       4     f32    x
8       4     f32    y
12      4     f32    radius
16      1     u8     color (index into CELL_COLORS)
```

#### ENTITY_EJECTED (type 4, 13 bytes each)

```
Offset  Size  Type   Field
0       4     f32    x
4       4     f32    y
8       4     f32    radius (computed from mass)
12      1     u8     color
```

#### ENTITY_VIRUS (type 5, 8 bytes each)

```
Offset  Size  Type   Field
0       4     f32    x
4       4     f32    y
```

#### ENTITY_LEADERBOARD (type 6, 6 bytes each) -- only included when recomputed (every 5 ticks)

```
Offset  Size  Type   Field
0       2     u16    playerId
2       4     f32    totalMass
```

#### ENTITY_SELF_STATE (type 7, 8 bytes, always 1 entry)

```
Offset  Size  Type   Field
0       2     u16    playerId
2       4     u32    lastInputSeq (last confirmed input sequence)
6       2     u16    cellCount (0 = dead)
```

#### ENTITY_SERVER_STATS (type 8, 20 bytes, 1 entry, every 10 ticks)

```
Offset  Size  Type   Field
0       4     u32    tickUs (smoothed tick duration in microseconds)
4       2     u16    playerCount
6       2     u16    budgetBps (basis points: tickUs * 10000 / 50000)
8       4     u32    memKb (process RSS in KB, Linux only)
12      4     u32    peakTickUs (peak tick duration since last send)
16      2     u16    cellCount (total cells across all players)
18      2     u16    ejectedCount (total ejected mass entities)
```

#### ENTITY_END (type 0)

Single byte `0x00`. Terminates the snapshot.

### Reliable Stream Messages (bidirectional)

All messages are newline-terminated UTF-8 strings.

#### Server -> Client

| Message | Description |
|---------|-------------|
| `!id:{id}:{token}\n` | Assign player ID and session token |
| `!pellets:{id}:{x}:{y}:{color};...\n` | Bulk pellet load (integer coords) |
| `!pellet:spawn:{id}:{x}:{y}:{color}\n` | New pellet spawned |
| `!pellet:eat:{id}\n` | Pellet eaten |
| `!name:{id}:{name}\n` | Player name announcement |
| `!event:eat:{eater_name}:{victim_name}\n` | Kill event |
| `!event:leave:{name}\n` | Player left |
| `!error:room_full\n` | Room limit reached |
| `!error:server_full\n` | Server room limit reached |
| `!error:invalid_token\n` | Reconnection token invalid |

#### Client -> Server

| Message | Description |
|---------|-------------|
| `!room:{name}:{player_name}\n` | Join room (first message) |
| `!reconnect:{token}\n` | Reconnect with session token (first message) |
| `{text}\n` | Chat message (forwarded as `{name}: {text}`) |

---

## Connection Setup Flow

```
Browser                                     Server
  |                                           |
  |-- HTTPS GET / --------------------------> | axum serves index.html
  |   (TLS, port 8080)                        | with __CERT_HASH__ replaced by
  |<- 200 OK (HTML + inline JS) ------------- |   SHA-256 of QUIC cert DER
  |                                           |   and __WT_PORT__ replaced by
  |                                           |   the WebTransport port
  |                                           |
  |-- WebTransport CONNECT ------------------> | wtransport QUIC endpoint
  |   https://{host}:{WT_PORT}/               |   (same cert as HTTPS)
  |   serverCertificateHashes: [sha256]       |
  |<- transport.ready ----------------------- |
  |                                           |
  |-- bidi stream open ----------------------> |
  |-- "!room:default:MyName\n" --------------> | get_or_create_room()
  |                                           | insert Player into World
  |<- "!id:2:abc123...\n" ------------------- | assign u64 ID + session token
  |<- "!pellets:0:123:456:3;1:..." ---------- | bulk pellet data
  |<- "!name:0:OtherPlayer\n" --------------- | existing player names
  |<- "!name:2:MyName\n" (broadcast) -------- | own name to others
  |                                           |
  |== datagrams begin flowing =============== |
```

---

## Self-Signed Certificate System

### Generation

At startup, the server generates a self-signed ECDSA certificate:

```rust
let identity = Identity::self_signed([&host, "localhost", "127.0.0.1", "::1"])?;
```

The SAN entries include the configured `WT_HOST` plus localhost defaults.

### Hash Computation

```rust
let der_bytes = identity.certificate_chain().as_slice()[0].der();
let cert_hash = hex::encode(Sha256::digest(der_bytes));
```

This is the SHA-256 hash of the raw DER-encoded certificate bytes (NOT the PEM).

### Hash Injection

The HTML is embedded at compile time and the hash is injected at runtime:

```rust
let html = include_str!("../index.html")
    .replace("__CERT_HASH__", &cert_hash)
    .replace("__WT_PORT__", &wt_port.to_string());
```

### PEM Files for HTTPS

The same identity is used for both WebTransport and HTTPS. For axum-server, PEM files are written to temp directory:

```rust
let cert_file = std::env::temp_dir().join("wt-cert.pem");
let key_file = std::env::temp_dir().join("wt-key.pem");
```

A custom `base64_encode()` function handles PEM encoding (no base64 crate). PEM lines are wrapped at 76 characters.

### Client-Side Pinning

The client converts the hex hash to bytes and passes it to the WebTransport constructor:

```javascript
const hashBytes = hexToBytes(certHashHex);
const wtOpts = {
    serverCertificateHashes: [{algorithm: "sha-256", value: hashBytes.buffer}]
};
const transport = new WebTransport(wtUrl, wtOpts);
```

---

## Concurrency Model

### Per-Client Tasks (4 concurrent tasks)

```
Per connected client:
  +-- dgram_reader    -- receive input datagrams, update World state
  +-- dgram_writer    -- watch rx.changed() -> send latest snapshot datagram
  +-- event_forwarder -- broadcast rx -> write to bidi stream (spawned task)
  +-- main task       -- bidi stream read loop (chat + room join + disconnect cleanup)
```

### Shared State

```
Rooms: Arc<RwLock<HashMap<String, Arc<Room>>>>
  +-- Room:
       world:        Mutex<World>        <- always locked BEFORE clients
       clients:      Mutex<HashMap>      <- always locked AFTER world
       event_tx:     broadcast::Sender   (capacity 256)
       tick_count:   AtomicU32
       last_tick_us: AtomicU32
       peak_tick_us: AtomicU32

Sessions: Arc<RwLock<HashMap<String, Session>>>
  (keyed by token string, shared across all rooms)
```

**Locking order: ALWAYS world then clients, never reversed.** The tick loop acquires world lock first, then clients lock for snapshot delivery. Violating this order causes deadlock.

---

## Deployment

### Dockerfile

Multi-stage build with dependency caching:

```dockerfile
FROM rust:1.94-slim AS builder
WORKDIR /app
# Layer 1: cache dependency compilation
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo "fn main(){}" > src/main.rs && cargo build --release && rm -rf src
# Layer 2: build actual source
COPY src ./src
COPY index.html ./
RUN touch src/main.rs && cargo build --release

FROM debian:bookworm-slim
COPY --from=builder /app/target/release/webtransport-chat /usr/local/bin/
WORKDIR /app
ENV WT_PORT=443
ENV HTTP_PORT=8080
EXPOSE 8080/tcp
EXPOSE 443/udp
CMD ["webtransport-chat"]
```

Key detail: `touch src/main.rs` is required because Docker layer caching preserves timestamps, so cargo won't detect the source changed.

### deploy.sh

Production deploy script (the ONLY way to deploy):

```bash
#!/bin/bash
set -e

PROJECT="webtransport-arena"
ZONE="us-central1-a"
VM="webtransport-arena"
REMOTE_BIN="/home/ubuntu/WebTransportArena/target/release/webtransport-chat"
```

Steps:
1. **Docker build**: `docker build --platform linux/amd64` -- cross-compile for x86_64 VM.
2. **Extract binary**: `docker create`, `docker cp`, `docker rm`. Verify with `file` that it's x86-64.
3. **Upload**: `gcloud compute scp` to `/tmp/webtransport-chat` on the VM.
4. **Swap + restart**: SSH in, kill old process (via PID file `/tmp/wt-server.pid`), remove old PEM files, copy binary, start with `WT_PORT=443 nohup`.

Takes ~45s with warm Docker cache. **Never** build on the VM (e2-micro takes 40+ minutes).

### Google Cloud Setup

- **VM**: `webtransport-arena` in `us-central1-a`, project `webtransport-arena`.
- **External IP**: `34.10.23.32`
- **Binary path on VM**: `/home/ubuntu/WebTransportArena/target/release/webtransport-chat`
- **PID file**: `/tmp/wt-server.pid`
- **Log file**: `/tmp/wt-server.log`

### Firewall Rules

- TCP 8080: HTTPS game page
- UDP 443: QUIC/WebTransport (port 443 so mobile carriers don't block it)

### Docker Local Testing

```bash
docker build -t webtransport-arena .
docker run -p 8080:8080 -p 4433:4433/udp webtransport-arena
```

---

## Browser Support

| Browser | Status | Notes |
|---------|--------|-------|
| Chrome/Edge (desktop + Android) | Full support | WebTransport + `serverCertificateHashes` |
| Safari 26.4+ (macOS/iOS/iPadOS) | Supported | Added March 2026 |
| Firefox | Partial | WebTransport works but `serverCertificateHashes` unsupported (can't use self-signed certs) |

The `serverCertificateHashes` option is the limiting factor -- it allows the client to accept the self-signed certificate by pinning its SHA-256 hash. Browsers that don't support this option cannot connect when using self-signed certs.

---

## Phase-by-Phase Implementation Guide

### Phase 1: Minimal Server Skeleton

Create `Cargo.toml` with all dependencies. Create `src/main.rs` with:
- `rustls::crypto::ring::default_provider().install_default()` as first line.
- Self-signed cert generation with `Identity::self_signed`.
- Cert hash computation (SHA-256 of DER bytes, hex encoded).
- Custom `base64_encode()` for PEM encoding.
- PEM temp file writing.
- Axum HTTPS server serving `index.html` with `__CERT_HASH__` and `__WT_PORT__` replaced.
- WebTransport endpoint accepting connections.
- Basic `handle_client` that accepts bi-directional stream and reads the first line.

Create `index.html` with:
- Lobby UI (name input, room input, Play button).
- `WebTransport` connection with `serverCertificateHashes`.
- Basic canvas setup.

Create `Dockerfile` with dependency caching layer.

**Test**: `cargo run`, open `https://localhost:8080`, verify lobby loads and WebTransport connects.

### Phase 2: Room System and Player State

Add all data structures: `Cell`, `Player`, `Pellet`, `EjectedMass`, `Virus`, `World`, `Room`, `Rooms`, `Session`, `ClientHandle`.
Add all constants.
Add `rand_f32()` PRNG.
Add `World::new()` (spawns pellets and viruses).
Add `get_or_create_room()` with room limit.
Add player creation on room join.
Add session token generation.
Add `!id:{id}:{token}` reply.
Add initial pellet data send.
Add name announcement system.

**Test**: Connect two browser tabs, verify both get unique IDs and see each other's names.

### Phase 3: Game Loop Core

Add `tick_room()` with the fixed-timestep accumulator tick loop.
Implement step 1 (movement), step 1b (push apart), step 2 (merge), step 5 (pellet eating), step 9 (decay), step 10 (pellet respawn), step 11 (virus respawn).
Add spatial grids (`SpatialGrid`, `PelletGrid`).
Add snapshot building (entity-type-length-value format).
Add datagram reader and writer.
Add the input datagram format parsing.

On client: add snapshot parser, basic rendering of cells.

**Test**: Move around, eat pellets, see mass grow.

### Phase 4: Splitting and Ejecting

Add split logic (step 1 split, edge-triggered on action bit 0).
Add eject logic (step 1 eject, level-triggered on action bit 1, with cooldown).
Add ejected mass movement (step 8).
Add ejected mass consumption (step 6).

On client: add keyboard handlers for Space (split) and W (eject).

**Test**: Split cells, eject mass, verify merge timer and merge behavior.

### Phase 5: Combat and Viruses

Add player-eating-player (step 4).
Add kill events via broadcast.
Add virus interaction (step 7) -- feeding and popping.
Add kill feed on client.
Add death screen and spectating.

**Test**: Two players can eat each other. Viruses pop large cells.

### Phase 6: Client Movement Smoothing System

**This phase is critical for visual quality. Implement all three layers.**

Add `moveCellsToTarget()` on client with the optional `scale` parameter (must match server exactly, including `6.6` BASE_SPEED literal).
Add input buffer, reconciliation on snapshot with error computation (`errX`/`errY`).
Add 60fps prediction in render loop: `moveCellsToTarget(myCells, targetDirX, targetDirY, dt / TICK_MS)`.
Add error decay in render loop: `errDecay = Math.pow(0.5, dt / 100)` with snap-to-zero at 0.01.
Add pixel-snapped camera transform: `Math.round(camX * zoom) / zoom`.
Add interpolation buffer with adaptive delay for other players.
Add exponential display smoothing for other players' cells (60ms halflife).
Add clock sync.

**Test**: Movement feels smooth with simulated latency. No visible staircase at 20Hz. No micro-jumps on reconciliation. No shimmer on cell borders.

### Phase 7: Polish and AI

Add bot lifecycle (step 12) with personality system:
- `BotParams` struct with all 11 parameters.
- `bot_params()` function mapping personality ID to parameters.
- Weighted random personality assignment at spawn (35/15/35/15).
- Random starting mass 10-500.
- MIN_PLAYERS = 40.

Add bot AI (step 13) with personality-driven behavior:
- Personality-specific flee/chase/pellet ranges and thresholds.
- Hunter holds chase direction 500ms.
- Coward edge bias.
- Opportunist random eject and spontaneous splits.

Add leaderboard (step 14) with mass right-justified.
Add wobble/jelly physics.
Add minimap.
Add touch input support.
Add reconnection with session tokens.
Add stale client reaping and grace period.
Add rate limiting (datagrams and chat).
Add occlusion culling for ejected mass.
Add server stats in snapshots (tick time, peak tick, cell count, ejected count, memory).

**Test**: Room fills with 40 bots of varied personalities and masses, leaderboard works, mobile controls work.

### Phase 8: Debug Dashboard and Deployment

Add tick profiling ring buffer (`TickLog`, `TickSample`).
Add `/debug` route serving the inline performance dashboard HTML.
Add `/debug/data` route serving JSON tick data.
Add expanded HUD stats (FPS, peak tick time, cell/ejected counts).

Create `deploy.sh`.
Set up GCE VM with firewall rules.
Deploy and test on production.

---

## Key Implementation Details

### Custom base64_encode

No base64 crate is used. The server has a manual base64 encoder for PEM files:

```rust
fn base64_encode(data: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    // Process in 3-byte chunks, output 4 chars per chunk, pad with '='
}
```

### process_rss_kb

Server memory reporting. Only works on Linux (reads `/proc/self/statm`), returns 0 on other platforms:

```rust
fn process_rss_kb() -> u32 {
    #[cfg(target_os = "linux")]
    { /* read /proc/self/statm, page count * 4096 / 1024 */ }
    #[cfg(not(target_os = "linux"))]
    { 0 }
}
```

### Color Assignment

Player color is `(player_id % 12) as u8`. The 12 cell colors are shared between server (index assignment) and client (rendering).

### Pellet Color

Random 0..7 index, 8 pellet-specific colors on the client.

### Global Atomic IDs

- `NEXT_ID: AtomicU64` -- player IDs (used as u64 internally, truncated to u16 in snapshots).
- `NEXT_CELL_ID: AtomicU64` -- cell IDs (wrapped to u16 with `& 0xFFFF`).
- `NEXT_PELLET_ID: AtomicU64` -- pellet IDs (wrapped to u16 with `& 0xFFFF`).

### Server Stats Budget Calculation

```rust
let budget_bps = ((tick_us as u64 * 10000) / 50000).min(65535) as u16;
```

This gives basis points (0.01%) of the 50ms tick budget. Displayed on client as percentage (divide by 100).

### Camera Position for Dead Players

When a player is dead and has `killed_by` set, the snapshot building logic determines the camera position in this priority order:

1. **Killer alive**: use killer's center of mass and zoom. Cache this as `handle.spectate_pos = Some((cx, cy, zoom))`.
2. **Killer dead/disconnected but `spectate_pos` cached**: use the cached position. This prevents the camera from jumping to map center when the killer dies.
3. **No killer info at all**: fall back to map center `(MAP_W / 2.0, MAP_H / 2.0)` with zoom `0.5` and viewport radius `1200.0`.

The `spectate_pos` field is `Option<(f32, f32, f32)>` representing `(x, y, zoom)`. It is initialized to `None` when a ClientHandle is created, and is only written during snapshot building (step 15) via `clients.iter_mut()`.

### Reconnection: Cell Merging

On reconnect, all of the player's cells are merged into one cell at center of mass with total mass. This simplifies state synchronization.
