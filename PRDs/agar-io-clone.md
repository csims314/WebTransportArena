# PRD: Agar.io Clone over WebTransport

## Implementation Instructions

**Read this before starting.** These rules govern how you implement this PRD:

1. **One server file, one client file.** The entire server is `src/main.rs`. The entire client is `index.html` (inline JS, no build step). Do not create additional source files unless `main.rs` exceeds ~1000 lines.
2. **No client frameworks.** Vanilla JS only. Canvas 2D for rendering. No React, no bundler.
3. **Binary protocols only for game state.** Datagrams use hand-packed little-endian binary with quantized positions (i16 camera-relative, u8 radius). The reliable stream uses UTF-8 text lines for chat, events, leaderboard, server stats, viruses, and setup commands.
4. **Constants must stay in sync.** Any constant duplicated between server and client (movement speed, map size, radius factor, tick interval) must match exactly.
5. **`index.html` is embedded at compile time** via `include_str!("../index.html")` with two placeholders replaced at runtime: `__CERT_HASH__` and `__WT_PORT__`.

---

## 1. Project Structure

```
project/
  Cargo.toml           # binary name: webtransport-chat
  Cargo.lock
  src/main.rs          # entire server (~2249 lines)
  index.html           # entire client (inline JS, ~1369 lines)
  Dockerfile           # multi-stage: rust:1.94-slim -> debian:bookworm-slim
  deploy.sh            # production deploy to GCE VM
  .gitignore           # /target, *.key
```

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

No serde, no base64 crate. Binary encoding is manual. A custom `base64_encode()` function handles PEM encoding.

---

## 2. Game Design

An agar.io clone: players control circular cells on a 5000x5000 map. Eat pellets to grow. Eat smaller players. Split to attack. Eject mass. Viruses split large cells.

### Core Mechanics

- **Movement**: Mouse-directed. Each cell moves toward a target point computed as `center_of_mass + normalized_direction * CURSOR_DISTANCE`. Speed decreases with mass: `BASE_SPEED * mass^SPEED_EXPONENT`. Movement is throttled by `min(distance_to_target / CURSOR_DISTANCE, 1.0)` so cells slow down when near the target point.
- **Eating pellets**: Player cell overlapping a pellet (sum of radii) absorbs `PELLET_MASS`.
- **Eating players**: Cell A eats cell B if A's radius > B's radius * `EAT_RATIO` (1.1) and the center of B is within A's radius minus B's radius * `EAT_OVERLAP` (0.6). Cross-player only.
- **Splitting** (Space, edge-triggered): Each cell >= `MIN_MASS_SPLIT` (35) divides in half. The new cell launches in the cursor direction at `SPLIT_LAUNCH_SPEED` (16 px/tick) for `SPLIT_LAUNCH_TICKS` (12). A merge timer of `MERGE_DELAY_TICKS` (600 = 30s) prevents immediate recombination. Max 16 cells per player. Cells are split in order of descending mass.
- **Ejecting mass** (W, level-triggered with cooldown): Largest cell with mass >= `MIN_MASS_EJECT` (35) loses `EJECT_MASS_COST` (16). A blob of mass `EJECT_PELLET_MASS` (13) launches in the cursor direction at `EJECT_SPEED` (10) decelerating over `EJECT_DECEL_TICKS` (20). Cooldown: `EJECT_COOLDOWN_TICKS` (5). Ejected mass spawns offset from the cell edge by `radius + 5` units.
- **Merging**: Same-player cells with expired merge timers that overlap (distance < sum of radii) merge. The smaller cell's mass transfers to the larger.
- **Cell push-apart**: Same-player cells that cannot merge yet push each other apart to prevent stacking. Overlap * 0.4 push magnitude. Cells in launch phase are skipped. Coincident cells pushed along a deterministic axis derived from `cell.id.wrapping_mul(7) * 0.01`.
- **Viruses**: Green spiked circles with mass 100. Cells larger than a virus that touch it explode into up to 8 fragments. Feeding a virus 7 ejected masses causes it to split (spawn a new virus in the direction of the last mass, offset 100 units). New virus position clamped to 50..MAP-50.
- **Mass decay**: Every 5 ticks (offset `tick % 5 == 0`), cells above `DECAY_THRESHOLD` (200) mass lose `mass * DECAY_RATE * 5.0` (DECAY_RATE=0.0002). The *5.0 compensates for running every 5th tick.
- **Radius formula**: `sqrt(mass) * RADIUS_FACTOR` (RADIUS_FACTOR=5.0).
- **Speed formula**: `BASE_SPEED * mass^SPEED_EXPONENT` (BASE_SPEED=6.6, SPEED_EXPONENT=-0.15).

### Pellet Distribution

Pellets use a clumped distribution. 15% of pellets cluster around one of ~20 hotspots on the map, 85% are uniformly random:

```rust
fn random_pellet() -> Pellet {
    let (x, y) = if rand_f32() < 0.15 {
        // Pick a cluster center (quantized to ~20 hotspots), scatter within radius 400
        let cx = (rand_f32() * 5.0).floor() * (MAP_W / 5.0) + MAP_W / 10.0;
        let cy = (rand_f32() * 4.0).floor() * (MAP_H / 4.0) + MAP_H / 8.0;
        let angle = rand_f32() * TAU;
        let dist = rand_f32().sqrt() * 400.0; // sqrt for uniform area distribution within circle
        ((cx + angle.cos() * dist).clamp(0.0, MAP_W),
         (cy + angle.sin() * dist).clamp(0.0, MAP_H))
    } else {
        (rand_f32() * MAP_W, rand_f32() * MAP_H)
    };
    Pellet { id, x, y, color: (rand_f32() * 8.0) as u8 }
}
```

### Dynamic Pellet Count

Pellet count scales with the number of connected human players:
```
target_pellets = PELLET_COUNT + 75 * human_count
```
where `PELLET_COUNT` = 750 (base) and `human_count` is alive, non-bot players. Pellet respawning occurs every 5 ticks (offset `tick % 5 == 2`).

### Safe Spawn Positioning

Both human joins/respawns and bot spawns pick a position with `safe_spawn_pos(players, min_dist)` rather than a plain random point. This avoids spawning a 10-mass cell inside a large player.

```rust
fn safe_spawn_pos(players: &HashMap<u64, Player>, min_dist: f32) -> (f32, f32) {
    let margin = 50.0;
    let min_dist_sq = min_dist * min_dist;
    // seed best_pos with one random candidate, best_min_d = 0
    for _ in 0..20 {
        let x = margin + rand_f32() * (MAP_W - 2.0 * margin);
        let y = margin + rand_f32() * (MAP_H - 2.0 * margin);
        // closest = min squared distance to ANY cell of ANY player
        if closest > min_dist_sq { return (x, y); }   // clear spot, take it
        if closest > best_min_d { best_min_d = closest; best_pos = (x, y); }
    }
    best_pos // best of 20 tries — never fails, just degrades
}
```

- 50-unit margin from map edges on every candidate.
- Distance is measured against **every cell of every player** (humans and bots), squared-distance only (no sqrt).
- `min_dist` used by call site:
  - Human join: `200.0`
  - Human respawn (`!respawn`): `200.0`
  - Reconnect re-insert (player was purged during grace period): `200.0`
  - Bot spawn: `150.0`

### Death and Spectating

When all of a player's cells are eaten:
1. Player is marked dead (`death_tick` set to current tick) but stays in `world.players`.
2. Server captures killer's camera position BEFORE cell removal (important for chain-eat scenarios).
3. Server sends `!dead:<player_id>` on the reliable stream (via broadcast).
4. Dead player's camera follows the killer's view (`spectate_cam` updated each tick from killer's center_of_mass/zoom).
5. After `SPECTATE_TICKS` (100 = 5s), the player entry is fully removed from the world.
6. Client shows the death screen after `SPECTATE_DURATION` (5000ms) on its own timer.
7. "Play Again" sends `!respawn\n` on the reliable stream. The server picks `safe_spawn_pos(&world.players, 200.0)`, then either:
   - the player entry still exists and `death_tick > 0` — reset `cells` to a single `START_MASS` cell at the spawn point, clear `death_tick` and `spectate_target`, and zero `last_input_seq`; or
   - the entry was already removed (spectate window elapsed) — insert a fresh `Player` under the same ID.

   A `!respawn` from a player whose entry exists and is still alive (`death_tick == 0`) is ignored, so it cannot be used to teleport.

### Bots

The room maintains at least `MIN_PLAYERS` (150) entities. Bots fill empty slots.

**Bot names**: "Munch", "Blob", "NomNom", "Chomper", "Jelly", "Dot", "Splat", "Goober", "Nibble", "Morsel", "Snack", "Gulp", "Bloop", "Ooze", "Wiggles"

Name is chosen deterministically: `BOT_NAMES[bot_id % BOT_NAMES.len()]`. Bots draw IDs from the same `NEXT_ID` counter as human players, so bot and human IDs interleave. Color is `(bot_id % 12) as u8`, same as humans.

**Starting mass**: Random 10..500 (`START_MASS + rand_f32() * 490.0`).

**Spawn location**: `safe_spawn_pos(players, 150.0)` — see Safe Spawn Positioning above.

**Personality system** (4 types, randomly assigned with weights 35%/15%/35%/15%):

| Personality | flee_ratio | flee_range | chase_range | chase_ratio | chase_bots | split_chance | pellet_range | wander_min | wander_max | eject_chance | edge_bias |
|---|---|---|---|---|---|---|---|---|---|---|---|
| 0: Grazer | 1.05 | 400 | 100 | 1.5 | false | 0.0 | 350 | 80 | 140 | 0.0 | 0.0 |
| 1: Hunter | 1.5 | 200 | 400 | 1.1 | true | 0.15 | 150 | 15 | 40 | 0.0 | 0.0 |
| 2: Opportunist | 1.2 | 300 | 250 | 1.3 | true | 0.08 | 200 | 40 | 80 | 0.02 | 0.0 |
| 3: Coward | 1.0 | 500 | 80 | 1.1 | false | 0.0 | 250 | 100 | 200 | 0.0 | 0.6 |

Personality roll: `if roll < 0.35 { 0 } else if roll < 0.50 { 1 } else if roll < 0.85 { 2 } else { 3 }`

**AI evaluation**: Every 5 ticks (`ai_cooldown`). Hunters hold direction for 10 ticks when chasing. Priority order:
1. **Flee** from nearby cells larger than self by `flee_ratio`, within `flee_range`. Direction is sum of inverse vectors away from threats.
2. **Chase** smaller nearby cells within `chase_range` where self is larger by `chase_ratio`. May split if close enough (distance < SPLIT_LAUNCH_SPEED * SPLIT_LAUNCH_TICKS * 2.0, based on `split_chance`).
3. **Random eject** (Opportunist only, when mass > 200).
4. **Seek nearest pellet** within `pellet_range`.
5. **Wander** in a random direction. Cowards bias toward edges. Hunters and Opportunists spontaneously split 1% of ticks while wandering.

All AI proximity queries go through the spatial grids (`grid.for_nearby` for cells, `pellet_grid.for_nearby` for pellets), never a global scan — this is what makes 150 bots affordable. The grids used are the ones already built earlier in the same tick.

**Bot cleanup**: When total alive players exceeds MIN_PLAYERS, the smallest bot is removed (by total_mass). Its departure is announced as `!event:leave:<name>`.

**Bot name broadcast**: When a bot spawns, `!name:<bot_id>:<bot_name>` is sent via the event broadcast.

**Dormant distant bots**: To keep the tick cheap with 150 bots, bots far from every human run their movement at half rate.

```rust
// Collected once per tick, before the movement loop
let human_positions: Vec<(f32, f32)> = players.values()
    .filter(|p| !p.is_bot && p.death_tick == 0)
    .map(|p| p.center_of_mass())
    .collect();

let is_dormant = |p: &Player| -> bool {
    if !p.is_bot || tick % 2 == 0 { return false; }   // only ever dormant on ODD ticks
    let (bx, by) = p.center_of_mass();
    human_positions.iter().all(|&(hx, hy)| {
        let dx = bx - hx; let dy = by - hy;
        dx * dx + dy * dy > 1500.0 * 1500.0
    })
};
```

- Threshold: 1500 game units from **every** alive human.
- Dormant bots `continue` past the whole input/movement/split/eject block for that tick — so they move at 10 Hz instead of 20 Hz.
- Dormancy affects **movement only**. Bot AI (step 13), eating, merging, and snapshot inclusion are unaffected.
- Note the empty-iterator case: with no humans in the room, `.all()` on an empty list is `true`, so **all** bots are dormant on odd ticks. This is the desired behavior (nobody is watching).

---

## 3. Server Architecture (main.rs)

### Global State

```rust
static NEXT_ID: AtomicU64         // monotonic player ID counter
static NEXT_GENERATION: AtomicU64 // monotonic connection generation
static NEXT_CELL_ID: AtomicU64    // monotonic cell ID (wraps to u16 via & 0xFFFF)
static NEXT_PELLET_ID: AtomicU64  // monotonic pellet ID (wraps to u16 via & 0xFFFF)
static BYTES_SENT: AtomicU64      // cumulative bytes sent (all connections)
static BYTES_RECV: AtomicU64      // cumulative bytes received (all connections)
static TICK_LOG: OnceLock<TickLog> // ring buffer for /debug dashboard
```

### Bandwidth Tracking

Two global `AtomicU64` counters (`BYTES_SENT`, `BYTES_RECV`) track cumulative bytes across all connections. Incremented on every datagram send/receive, stream write/read. Values are sampled per tick into the TickLog for the bandwidth chart on the debug dashboard.

### Data Structures

```rust
struct Cell {
    id: u16,                // unique per-cell, wraps at u16::MAX
    x: f32, y: f32,
    mass: f32,
    launch_dx: f32, launch_dy: f32, launch_ticks: u32,  // split launch state
    merge_timer: u32,       // ticks until this cell can merge
}

struct Player {
    cells: Vec<Cell>,
    target_x: f32, target_y: f32,   // normalized direction from input
    last_input_seq: u32,
    prev_actions: u8,                // bitmask from last input
    name: String,
    color: u8,                       // index 0..11
    eject_cooldown: u8,
    is_bot: bool,
    wander_ticks: u32, wander_dx: f32, wander_dy: f32,
    ai_cooldown: u8,
    personality: u8,                 // 0-3 for bots, 255 for humans
    death_tick: u32,                 // 0 = alive, >0 = tick when died
    spectate_target: Option<u64>,    // killer's player ID
    spectate_cam: (f32, f32, f32),   // (x, y, zoom) for dead player's camera
}

struct Pellet { id: u16, x: f32, y: f32, color: u8 }

struct EjectedMass {
    x: f32, y: f32, mass: f32,
    vx: f32, vy: f32,
    boost_ticks: u32,   // decelerating ticks remaining
    color: u8,
}

struct Virus { x: f32, y: f32, fed_count: u8 }

struct World {
    players: HashMap<u64, Player>,
    pellets: Vec<Pellet>,
    ejected: Vec<EjectedMass>,
    viruses: Vec<Virus>,
}

struct Session {
    id: u64,
    name: String,
    room_name: String,
    disconnected_tick: Option<u32>,
}

struct ClientHandle {
    snap_tx: watch::Sender<Vec<u8>>,
    rewind_ticks: f32,         // smoothed RTT estimate (in ticks)
    last_active_tick: u32,
    dgram_count: u32,          // for rate limiting
    rate_window_tick: u32,
    generation: u64,           // prevents stale cleanup
}

struct Room {
    name: String,
    world: Mutex<World>,
    clients: Mutex<HashMap<u64, ClientHandle>>,
    event_tx: broadcast::Sender<(u64, String)>,
    tick_count: AtomicU32,
    last_tick_us: AtomicU32,   // smoothed tick duration
    peak_tick_us: AtomicU32,   // peak (reset per stats send)
}

type Rooms = Arc<RwLock<HashMap<String, Arc<Room>>>>;
type Sessions = Arc<RwLock<HashMap<String, Session>>>;
```

### Snapshot Extraction Structs (SnapPlayer / SnapEjected)

To minimize the time the world mutex is held, snapshot data is extracted into lightweight read-only copies before building per-client datagrams. This lets datagram reader tasks apply new inputs while snapshots are being serialized.

```rust
struct SnapCell {
    id: u16,
    x: f32, y: f32,
    radius: f32,
}

struct SnapPlayer {
    color: u8,
    last_input_seq: u32,
    cell_count: u16,
    death_tick: u32,
    spectate_target: Option<u64>,
    spectate_cam: (f32, f32, f32),
    cam_x: f32, cam_y: f32,      // center of mass
    zoom: f32,
    view_r: f32,                  // viewport radius
    cells: Vec<SnapCell>,
}

struct SnapEjected {
    x: f32, y: f32,
    radius: f32,
    color: u8,
}
```

The extraction happens at the end of `tick_room()` after all game logic is complete. All player data (including pre-computed center_of_mass, zoom, and viewport_radius) and ejected mass data (with radius pre-computed from mass via `mass_to_radius()`) are copied into these structs. Then `drop(world)` releases the mutex. The subsequent per-client snapshot building loop operates only on these extracted copies and the clients mutex.

### Tick Profiling (Debug Dashboard)

```rust
struct TickSample {
    tick: u32,
    duration_us: u32,
    players: u16,
    cells: u16,
    ejected: u16,
    mem_kb: u32,
    wall_ms: u64,       // milliseconds since server start
    bytes_sent: u64,     // cumulative bytes sent at this tick
    bytes_recv: u64,     // cumulative bytes received at this tick
}

struct TickLog {
    samples: Mutex<Vec<TickSample>>,
    start: std::time::Instant,
}
```

Ring buffer capacity: `TICK_LOG_CAP` = 1200 (60 seconds at 20Hz). When full, drains excess from the front. The `to_json()` method serializes as a JSON array of arrays: `[[tick, duration_us, players, cells, ejected, mem_kb, wall_ms, bytes_sent, bytes_recv], ...]`.

### Spatial Grids

Three spatial hash grids, all with cell size `GRID_SIZE` = 200:

- **`SpatialGrid`**: indexes `(player_id, cell_index)` for player-vs-player collision. 3x3 neighborhood query.
- **`PelletGrid`**: indexes pellet indices for pellet consumption. Same 3x3 neighborhood query. Reuses `SpatialGrid::key()`.
- **Ejected mass grid**: Uses `PelletGrid` type (same structure) for ejected mass consumption. Only indexes stationary ejected mass (`boost_ticks == 0`). Rebuilt from scratch each tick.

Key function: `fn key(x: f32, y: f32) -> (i32, i32)` = `((x / GRID_SIZE) as i32, (y / GRID_SIZE) as i32)`

All grids are rebuilt from scratch each tick (not persistent).

**Zero-allocation queries**: `for_nearby()` takes a closure and invokes it per neighboring entry rather than collecting into a `Vec`. This matters because it is called once per cell per tick for collisions *and* twice per bot per AI evaluation — a returning-Vec version allocates tens of thousands of times per second at 150 bots.

```rust
fn for_nearby(&self, x: f32, y: f32, mut f: impl FnMut(&(u64, usize))) {
    let (gx, gy) = Self::key(x, y);
    for dx in -1..=1 {
        for dy in -1..=1 {
            if let Some(v) = self.cells.get(&(gx + dx, gy + dy)) {
                for item in v { f(item); }
            }
        }
    }
}
```

Because the closure borrows `players` immutably, bot AI must read bot state out first, run its queries, then write results back in a separate `get_mut` — see step 13.

### Position Quantization Functions

```rust
// Quantize position offset to i16 (1/4 game-unit precision, +/-8191 range)
fn quantize_pos(offset: f32) -> i16 {
    (offset * 4.0).clamp(-32767.0, 32767.0) as i16
}

// Quantize radius to u8 (0-255 maps to 0-255 game units, clamped)
fn quantize_radius(r: f32) -> u8 {
    r.clamp(0.0, 255.0) as u8
}
```

On the client, positions are decoded as: `cam_x + dx_i16 / 4.0`. Radius is used directly as the u8 value (integer game units).

### Tick Loop (20 Hz)

The tick loop runs in a dedicated `tokio::spawn` task. It sleeps for `TICK_MS/2` (25ms), computes elapsed time, and catches up to `max_catch_up=3` ticks. Each tick calls `tick_room()` for every room. After each tick, measures duration and logs to TickLog.

**`tick_room()` steps in exact order:**

**Early return**: `tick_room()` increments `tick_count` (via `fetch_add`, so the counter still advances), locks the world, and returns immediately if `world.players.is_empty()`. A room with no players does nothing — including spawning bots. Bots only appear once at least one player has joined.

0. **Collect human positions and build the `is_dormant` closure** (see Dormant distant bots above). This must happen before the movement loop.

1. **Process inputs + move cells**: Skip dormant bots entirely. For each remaining player, compute target point from center_of_mass + direction * CURSOR_DISTANCE. Move each cell toward target with mass-dependent speed. Launching cells ignore input and decelerate (`speed = SPLIT_LAUNCH_SPEED * launch_ticks / SPLIT_LAUNCH_TICKS`). Clamp to map bounds. Decrement merge_timer. Process edge-triggered split (actions bit 0): sort cells descending by mass, split each eligible cell up to MAX_CELLS. Process level-triggered eject (actions bit 1, with cooldown): find largest cell with enough mass. Clear split flag after processing (`prev_actions &= !1u8`).

2. **Add new cells from splits** to their players. Extend world.ejected with new ejected mass.

3. **Push apart same-player cells**: For each pair of same-player cells where at least one has merge_timer > 0 and neither is launching, push apart if overlapping. Overlap * 0.4 push factor. Coincident cells use deterministic axis from `cell.id.wrapping_mul(7) * 0.01`. Re-clamp to bounds.

4. **Merge same-player cells**: Both timers must be 0, both masses > 0.1, and distance_sq < (sum of radii)^2. Larger absorbs smaller (set to mass 0.0). Retain cells with mass > 0.1.

5. **Build spatial grid** for player cells.

6. **Player eating player**: Using spatial grid, find cross-player cell pairs where eater radius > victim radius * EAT_RATIO and distance < eater_radius - victim_radius * EAT_OVERLAP. Capture killer positions BEFORE removing cells. Transfer mass. Remove eaten cells. Mark players with no cells as dead (set death_tick, spectate_target, spectate_cam from pre-captured killer positions). Send kill events (`!event:eat:`) and death events (`!dead:`) on broadcast. Update spectate cameras for all dead players each tick. Remove players dead longer than SPECTATE_TICKS.

   *Steps 7 through 18 run inside a block that destructures the world once — `let World { players, pellets, ejected, viruses } = &mut *world;` — so those four collections can be borrowed mutably at the same time. The `grid` from step 5 outlives this scope and stays available to step 15.*

7. **Pellet consumption**: Build PelletGrid. Check player cells against nearby pellets. Eat if distance_sq < (cell_radius + PELLET_RADIUS)^2. Collect all eaten pellet IDs, sort and dedup, then broadcast as a single batched message `!pellet:eat:<id>,<id>,<id>,...`. Remove eaten pellets.

8. **Ejected mass consumption**: Build a spatial grid for stationary ejected mass (boost_ticks == 0, reusing PelletGrid type). Player cells eat stationary ejected mass if cell radius > ejected radius * EAT_RATIO and distance_sq < (sum of radii)^2.

9. **Virus interaction**: Moving ejected mass (boost_ticks > 0) feeds viruses on contact. After 7 feedings, virus spawns a new virus in the ejected mass direction (offset 100 units, clamped 50..MAP-50). Player cells larger than virus radius that touch a virus explode: largest cell splits into up to 8 fragments (min(MAX_CELLS - current, 8)). Fragments launch radially with `SPLIT_LAUNCH_TICKS` and `MERGE_DELAY_TICKS`. Each fragment gets mass = `original_mass / (fragment_count + 1)`. Consumed viruses are removed.

10. **Move ejected mass**: Decelerating motion: `x += vx * (boost_ticks / EJECT_DECEL_TICKS)`. Decrement boost_ticks. Clamp to map bounds.

11. **Mass decay** (every 5 ticks, offset `tick % 5 == 0`): Cells above DECAY_THRESHOLD lose `mass * DECAY_RATE * 5.0`.

12. **Respawn pellets** (every 5 ticks, offset `tick % 5 == 2`): Compute target as `PELLET_COUNT + 75 * human_count`. Spawn pellets in a while loop until `pellets.len() >= target`. All spawned pellets are batched into a single broadcast message: `!pellet:spawn:id:x:y:color;id:x:y:color;...` (positions as `i32`).

13. **Respawn viruses** (every 10 ticks, offset `tick % 10 == 4`): Refill to VIRUS_COUNT (30).

14. **Bot lifecycle**: Spawn bots while `players.len() < MIN_PLAYERS` (150). Each new bot gets a `safe_spawn_pos(players, 150.0)` position, a random personality, a random initial wander direction and wander timer, and randomized starting mass. Remove excess bots (smallest by total_mass, one per tick) when humans push the alive count over MIN_PLAYERS.

15. **Bot AI**: Compute target direction and actions for each alive bot using the spatial grids built in step 5 and step 7 (see Bot section above). State is read out of `players` immutably, queries run, then results are written back with a separate `get_mut` — the `for_nearby` closures hold an immutable borrow of `players`. Bots with `ai_cooldown > 1` just decrement and skip evaluation.

16. **Build leaderboard** (every 5 ticks, offset `tick % 5 == 3`): Top 10 by total mass. Sent via reliable broadcast as `!leaders:<id_u16>:<mass_u32>;...`.

17. **Broadcast server stats** (every 10 ticks, offset `tick % 10 == 0`): `!stats:<tick_us>:<player_count>:<budget_bps>:<mem_kb>:<peak_us>:<total_cells>:<ejected_count>:<client_count>:<bot_count>`. Budget BPS = `(tick_us * 10000 / 50000).min(65535)`. Client count = non-bot clients only. Bot count = alive bots only.

18. **Broadcast viruses** (every 20 ticks = 1s, offset `tick % 20 == 5`): `!viruses:<x as i32>:<y as i32>;...`.

19. **Extract snapshot data (SnapPlayer/SnapEjected), release world mutex**: After all game logic completes, the server copies all player and ejected mass data into lightweight `SnapPlayer` and `SnapEjected` structs. Player center_of_mass, zoom, and viewport_radius are pre-computed. Ejected mass radius is pre-computed from mass. The `include_ejected` flag (`tick % 2 == 0`) controls whether ejected data is extracted (staggered). After extraction, `drop(world)` releases the world mutex, allowing datagram reader tasks to apply new player inputs concurrently while snapshots are being serialized.

20. **Build per-client datagram snapshots**: Using only the extracted SnapPlayer/SnapEjected data and the clients mutex. Quantized positions with hard MTU budget and threat-priority culling. See section 5.3 for full binary format.

### Connection Handling (`handle_client()`)

1. Accept WebTransport connection, accept bidirectional stream.
2. Read first line (with 4096-byte read buffer, MAX_STREAM_BUFFER cap on leftover). If `!reconnect:<token>`, look up session and restore. Otherwise parse `!room:<name>:<player_name>`.
3. Sanitize names (strip `:`, `;`, `\n`, `\r`; cap lengths).
4. Create or get room. Insert player into world at `safe_spawn_pos(&world.players, 200.0)` with color `(id % 12)`. Create ClientHandle with watch channel and a fresh generation.
5. Generate session token: `hex(SHA256("{id}:{nanos}")[..16])`.
6. Send `!id:<id>:<token>\n`.
7. Send bulk pellet data: `!pellets:id:x:y:color;id:x:y:color;...\n` (positions as `{:.0}` for integer formatting).
8. Send all current player names: `!name:<id>:<name>\n` per player.
9. Broadcast own name to room via event_tx.
10. Subscribe to snap_tx watch channel.
11. Spawn event forwarder task (relays broadcast events to bidi stream, except own messages where `sid == id`).
12. Spawn datagram reader task.
13. Spawn datagram writer task.
14. Run chat read loop on main task (handles `!respawn`, chat messages, rate limiting).
15. On disconnect, mark session with `disconnected_tick` only if generation matches. Abort reader/writer tasks.

### Reconnection

- Client sends `!reconnect:<token>\n` as first stream message.
- Server looks up session by token. If found and grace period not expired, restores player ID and room.
- If the player entry still exists, its cells are merged into a single cell at the center of mass carrying the total mass. If the entry was already purged, a fresh `Player` is inserted at `safe_spawn_pos(&world.players, 200.0)`.
- `session.disconnected_tick` is cleared back to `None`.
- A fresh ClientHandle and generation are created.
- The reply is `!id:<old_id>:<same_token>\n` — the token is reused, not regenerated.
- Grace period: `RECONNECT_GRACE_TICKS` (600 = 30s) after disconnect, player is removed from world.
- Unknown token: server replies `!error:invalid_token\n` and closes. The client clears `sessionToken` on any `!error:` and falls back to a fresh `!room:` join on the next attempt.

### Client Timeout

`reap_stale_clients()` runs after each tick. Clients whose `last_active_tick` is older than `CLIENT_TIMEOUT_TICKS` (200 = 10s) are removed from the clients map. Sessions for those clients get `disconnected_tick` set. Sessions whose grace period exceeds `RECONNECT_GRACE_TICKS` are fully purged (player removed from world, session removed, `!event:leave:` broadcast).

### Rate Limiting

- **Datagrams**: Max `MAX_DGRAMS_PER_SEC` (60) per 20-tick window. Excess silently dropped.
- **Stream messages**: Min `STREAM_MSG_RATE_TICKS` (4 = 200ms) between chat messages.
- **Room limits**: `MAX_ROOMS` (100), `MAX_ROOM_NAME_LEN` (32), `MAX_PLAYER_NAME_LEN` (20), `MAX_CHAT_MSG_LEN` (200), `MAX_STREAM_BUFFER` (65536).
- **Input redundancy**: Max `MAX_INPUT_REDUNDANCY` (10) inputs per datagram.

### PRNG

Custom xorshift64 PRNG using thread-local state, seeded from system time nanos. Used for pellet positions, virus positions, bot randomness. No external crate.

```rust
fn rand_f32() -> f32 {
    thread_local! { static STATE: Cell<u64> = Cell::new(system_nanos); }
    STATE.with(|s| {
        let mut x = s.get();
        x ^= x << 13; x ^= x >> 7; x ^= x << 17;
        s.set(x);
        (x as u32 as f32) / (u32::MAX as f32)
    })
}
```

### Process Memory Tracking

```rust
fn process_rss_kb() -> u32 {
    // Linux only: read /proc/self/statm, page count * 4096 / 1024
    // Non-Linux: returns 0
}
```

### Custom base64 Encoder

No external base64 crate. Manual 3-byte-to-4-char encoding with standard alphabet and `=` padding. Used only for PEM file generation.

### HTTPS Server

- `axum-server` with `tls-rustls` feature.
- Same self-signed cert as QUIC endpoint.
- Cert/key written to `$TMPDIR/wt-cert.pem` and `$TMPDIR/wt-key.pem` as PEM files.
- Routes:
  - `/` serves index.html (with `__CERT_HASH__` and `__WT_PORT__` replaced)
  - `/debug` serves debug dashboard HTML (embedded as `const DEBUG_HTML: &str` in main.rs)
  - `/debug/data` serves tick log JSON (Content-Type: application/json)
- `rustls::crypto::ring::default_provider().install_default()` called first in main.

### Locking Order

Always lock `world` before `clients`. Never reversed. This prevents deadlock. The snapshot extraction pattern (copying data from world into SnapPlayer/SnapEjected, then dropping the world lock before locking clients for snapshot building) further reduces contention.

### Concurrency Model

Per connected client (4 concurrent tasks):
- **dgram_reader** (spawned): Receive input datagrams, update World, rate-limit.
- **dgram_writer** (spawned): Watch channel rx.changed() -> send latest snapshot datagram.
- **event_forwarder** (spawned): Broadcast rx -> write to bidi stream write half. Filters `sid != id`.
- **main task**: Bidi stream read loop (chat, respawn, disconnect cleanup).

---

## 4. All Server Constants

```rust
const TICK_MS: u64 = 50;                    // 20 Hz tick rate
const MAP_W: f32 = 5000.0;
const MAP_H: f32 = 5000.0;

const START_MASS: f32 = 10.0;
const MAX_CELLS: usize = 16;                // max cells per player
const RADIUS_FACTOR: f32 = 5.0;             // radius = sqrt(mass) * this
const BASE_SPEED: f32 = 6.6;                // base movement speed
const SPEED_EXPONENT: f32 = -0.15;          // speed = BASE_SPEED * mass^this

const PELLET_COUNT: usize = 750;            // base pellet count (+ 75 per human player)
const PELLET_MASS: f32 = 1.0;
const PELLET_RADIUS: f32 = 5.0;

const VIRUS_COUNT: usize = 30;
const VIRUS_MASS: f32 = 100.0;              // radius = sqrt(100)*5 = 50

const EAT_RATIO: f32 = 1.1;                // eater must be 1.1x victim radius
const EAT_OVERLAP: f32 = 0.6;              // dist < eater_r - victim_r * 0.6

const MIN_MASS_EJECT: f32 = 35.0;
const EJECT_MASS_COST: f32 = 16.0;          // mass removed from cell
const EJECT_PELLET_MASS: f32 = 13.0;        // mass of ejected blob
const EJECT_SPEED: f32 = 10.0;
const EJECT_DECEL_TICKS: u32 = 20;
const EJECT_COOLDOWN_TICKS: u8 = 5;

const MIN_MASS_SPLIT: f32 = 35.0;
const SPLIT_LAUNCH_SPEED: f32 = 16.0;
const SPLIT_LAUNCH_TICKS: u32 = 12;
const MERGE_DELAY_TICKS: u32 = 600;         // 30 seconds
const CURSOR_DISTANCE: f32 = 200.0;

const DECAY_THRESHOLD: f32 = 200.0;
const DECAY_RATE: f32 = 0.0002;

const GRID_SIZE: f32 = 200.0;               // spatial hash grid cell size

// Snapshot entity type tags
const ENTITY_END: u8 = 0;
const ENTITY_PLAYER_CELL: u8 = 1;           // 10 bytes: [u16 owner, u16 cell_id, i16 dx, i16 dy, u8 radius_q, u8 color]
const ENTITY_EJECTED: u8 = 4;               // 6 bytes: [i16 dx, i16 dy, u8 radius_q, u8 color]
const ENTITY_SELF_STATE: u8 = 7;            // 8 bytes: [u16 id, u32 last_input_seq, u16 cell_count]

const SNAP_MTU_BUDGET: usize = 1150;        // hard cap: leave room for QUIC/UDP overhead

const CLIENT_TIMEOUT_TICKS: u32 = 200;      // 10 seconds
const SPECTATE_TICKS: u32 = 100;             // 5 seconds dead player stays in world
const RECONNECT_GRACE_TICKS: u32 = 600;     // 30 seconds
const MAX_DGRAMS_PER_SEC: u32 = 60;
const MAX_INPUT_REDUNDANCY: usize = 10;

const MAX_ROOM_NAME_LEN: usize = 32;
const MAX_ROOMS: usize = 100;
const MAX_PLAYER_NAME_LEN: usize = 20;
const MAX_CHAT_MSG_LEN: usize = 200;
const MAX_STREAM_BUFFER: usize = 65536;
const STREAM_MSG_RATE_TICKS: u32 = 4;       // 200ms between chat messages

// Bot target count. NOT a const — read once from the MIN_PLAYERS env var:
//   fn min_players() -> usize { static V: OnceLock<usize>; ...unwrap_or(150) }

const TICK_LOG_CAP: usize = 1200;           // 60 seconds of samples

// --- Storm (forest-run crossover) ---
const STORM_PERIOD_TICKS: u32 = 300;        // 15s between shrinks
const STORM_SHRINK_STEP: f32 = 400.0;       // radius removed per period
const STORM_MIN_RADIUS: f32 = 400.0;        // final zone size
const STORM_CENTER_PULL: f32 = 0.6;         // fraction of the way toward the focus per shrink
const STORM_R_SPEED: f32 = 13.0;            // radius units/tick (forest-run's 260 px/s)
const STORM_C_SPEED: f32 = 11.0;            // centre units/tick (forest-run's 220 px/s)
const STORM_DRAIN_FRAC: f32 = 0.06;         // fraction of cell mass drained per second outside
const STORM_DRAIN_MIN: f32 = 2.0;           // mass/sec floor so small cells still feel it
const CELL_MIN_MASS: f32 = 1.0;             // cells drained below this are removed

// --- Classes & abilities (forest-run crossover) ---
const CLASS_WIZARD: u8 = 0;
const CLASS_TANK: u8 = 1;
const CLASS_GLASS: u8 = 2;
const CLASS_CRYO: u8 = 3;
const CLASS_RANGER: u8 = 4;
const CLASS_COUNT: u8 = 5;

const ABILITY_COOLDOWN_TICKS: u16 = 160;    // 8s, shared by every class
const ABILITY_MIN_MASS: f32 = 25.0;         // casting below this is blocked
const BLINK_DISTANCE: f32 = 260.0;
const BULWARK_TICKS: u8 = 60;               // 3s uneatable
const DASH_TICKS: u8 = 40;                  // 2s
const DASH_SPEED_MUL: f32 = 2.1;
const NOVA_RADIUS: f32 = 420.0;
const NOVA_SLOW_TICKS: u8 = 50;             // 2.5s
const SLOW_SPEED_MUL: f32 = 0.45;
const RECALL_PULL: f32 = 55.0;

// Priced against how much each ability swings a fight
fn ability_cost_frac(class_id: u8) -> f32 {
    match class_id {
        CLASS_GLASS => 0.16, CLASS_TANK => 0.13, CLASS_CRYO => 0.10,
        CLASS_WIZARD => 0.09, _ => 0.07,
    }
}
```

**Important**: Entity types 2, 3, 5, 6 are NOT used. Leaderboard (was 6) and viruses (was 5) have been moved to the reliable bidirectional stream as text messages. This dramatically reduces datagram size. **Type 8 is now `ENTITY_SELF_ABILITY`** (6 bytes, always included).

---

## 5. Network Protocol

### 5.1 Connection Setup

```
Browser                                     Server
  |                                           |
  |-- HTTPS GET / (port 8080) ------------->  | axum serves index.html
  |<-- 200 OK (HTML with cert hash + port) -  |   __CERT_HASH__ -> SHA-256 hex
  |                                           |   __WT_PORT__ -> port number
  |                                           |
  |-- WebTransport CONNECT (port 4433) ---->  | wtransport QUIC endpoint
  |   serverCertificateHashes: [sha256]       |
  |<-- transport.ready -------------------    |
  |                                           |
  |-- bidi stream open ------------------->   |
  |-- "!room:default:MyName\n" ----------->   | get_or_create_room(), insert Player
  |<-- "!id:0:abcdef123456\n" -----------     | assign ID + session token
  |<-- "!pellets:0:123:456:3;1:789:..." --    | bulk pellet data
  |<-- "!name:0:MyName\n" ----------------    | name announcements for all players
```

### 5.2 Client -> Server Datagrams (unreliable, 20 Hz)

**Format**: Variable length, minimum 9 bytes.

```
[u32 latest_seq]        // monotonic input sequence number
[u8  count]             // number of inputs in redundancy buffer (1..INPUT_REDUNDANCY)
[u32 last_snap_ack]     // tick of last received snapshot (for RTT estimation)
per input x count (3 bytes each):
  [i8 dir_x]           // normalized direction X (-127..127, divide by 127.0 on server)
  [i8 dir_y]           // normalized direction Y (-127..127)
  [u8 actions]          // bitmask: bit 0 = split (edge-triggered), bit 1 = eject (level)
```

Total size: `9 + count * 3` bytes. The server uses only the **last** input in the redundancy buffer (index `count-1`). The redundancy is for packet loss recovery (client sends last N inputs each datagram).

### 5.3 Server -> Client Datagrams (unreliable, per tick) -- QUANTIZED FORMAT

**Binary snapshot format** (little-endian throughout, hard-capped at `SNAP_MTU_BUDGET` = 1150 bytes):

```
HEADER (16 bytes):
  [u32 tick]
  [f32 cam_x]           // server-computed camera X for this client
  [f32 cam_y]           // server-computed camera Y
  [f32 zoom]            // server-computed zoom level

ENTITY BLOCKS (repeated until ENTITY_END):
  [u8  entity_type]     // type tag
  [u16 count]           // number of entities in this block
  [u8  per_entity_size] // bytes per entity (for forward-compatibility skip)

  then `count` entities of `per_entity_size` bytes each

TERMINATOR:
  [u8 0]                // ENTITY_END
```

**Entity block types:**

Type 7 - SELF_STATE (8 bytes, always exactly 1 entry, always included first):
```
  [u16 player_id]       // this client's ID (u64 truncated to u16)
  [u32 last_input_seq]  // last confirmed input sequence
  [u16 cell_count]      // 0 = dead
```

Type 1 - PLAYER_CELL (10 bytes each, quantized):
```
  [u16 owner_id]        // player ID (u64 truncated to u16)
  [u16 cell_id]         // unique cell ID
  [i16 dx]              // quantized X offset from camera: (x - cam_x) * 4
  [i16 dy]              // quantized Y offset from camera: (y - cam_y) * 4
  [u8  radius]          // quantized radius (integer game units, 0-255)
  [u8  color]           // color index 0..11
```

Type 4 - EJECTED (6 bytes each, quantized, only on even ticks):
```
  [i16 dx]              // quantized X offset from camera: (x - cam_x) * 4
  [i16 dy]              // quantized Y offset from camera: (y - cam_y) * 4
  [u8  radius]          // quantized radius
  [u8  color]           // color index
```

**Quantization details:**
- Position offsets: `(world_pos - camera_center) * 4.0`, clamped to i16 range (-32767..32767). This gives 0.25 game-unit precision with a range of +/-8191.75 units from camera center.
- Radius: `radius.clamp(0.0, 255.0) as u8`. Integer game units, sufficient for cells up to 255 units radius (mass ~2601).
- Client decodes: `world_x = cam_x + dx_i16 / 4.0`, `world_y = cam_y + dy_i16 / 4.0`, `radius = u8 value directly`.
- Client recovers mass from radius: `mass = radius^2 / (RADIUS_FACTOR^2)` = `radius^2 / 25.0`.

**MTU budget enforcement:**
- `SNAP_MTU_BUDGET` = 1150 bytes. Before writing each entity, the server checks `snap_buf.len() + entity_size + 1 > SNAP_MTU_BUDGET` (the +1 is for the END tag). If exceeded, remaining entities are silently dropped.
- This prevents QUIC datagram fragmentation and keeps packets within typical MTU limits.

**Threat-priority culling:**
- Player cells are sorted into a priority list: own cells always come first, then all other cells are ranked by **threat level** (radius/distance ratio, descending). The sorting uses `radius^2 * other_dist_sq` vs `other_radius^2 * dist_sq` to avoid sqrt:
  ```rust
  // Own cells first
  if a_own != b_own { return b_own.cmp(&a_own); }
  // Sort by threat level: radius/distance (descending). Large nearby cells first.
  let a_threat = (a.radius * a.radius) as f64 * b.dist_sq as f64;
  let b_threat = (b.radius * b.radius) as f64 * a.dist_sq as f64;
  b_threat.partial_cmp(&a_threat).unwrap()
  ```
- This ensures that when the MTU budget is exhausted, the cells most relevant to gameplay (own cells, then large nearby threats) are prioritized over small distant cells.
- Ejected mass is sorted by ascending distance from camera.
- When the MTU budget is exhausted, far-away or low-threat entities are the first to be dropped.

**Ejected mass staggering (server side):**
- Ejected mass is only included in snapshots on even ticks (`tick % 2 == 0`). This halves the bandwidth for ejected mass.
- The SnapEjected extraction is skipped entirely on odd ticks (empty Vec), so no unnecessary copying occurs.
- On even ticks, the ejected section header is always written (even if count=0) so the client can distinguish "server omitted this section" (odd tick, no header) from "nothing visible" (even tick, count=0).

**What is NOT in datagram snapshots (moved to reliable stream):**
- Viruses (sent via `!viruses:` every 20 ticks)
- Leaderboard (sent via `!leaders:` every 5 ticks)
- Server stats (sent via `!stats:` every 10 ticks)
- Pellets (sent via `!pellets:` on join, `!pellet:spawn:` and `!pellet:eat:` incrementally)

### 5.4 Reliable Bidirectional Stream

All messages are UTF-8 text lines terminated by `\n`.

**Client -> Server:**
- `!room:<room_name>:<player_name>\n` -- join room (first message)
- `!reconnect:<token>\n` -- reconnect with session token (first message, alternative)
- `!respawn\n` -- respawn after death
- `<text>\n` -- chat message (anything not starting with `!`)

**Server -> Client:**
- `!id:<id>:<token>\n` -- assigned player ID and session token
- `!pellets:<id>:<x>:<y>:<color>;...\n` -- bulk pellet data on join
- `!pellet:spawn:<id>:<x>:<y>:<color>;...\n` -- batched new pellets spawned (semicolon-separated entries)
- `!pellet:eat:<id>,<id>,<id>,...\n` -- batched pellet consumption (comma-separated IDs)
- `!name:<id>:<name>\n` -- player name announcement
- `!event:eat:<eater_name>:<victim_name>\n` -- kill event
- `!event:leave:<name>\n` -- player left
- `!dead:<player_id>\n` -- player died (reliable death notification)
- `!leaders:<id_u16>:<mass_u32>;...\n` -- top 10 leaderboard (every 5 ticks)
- `!stats:<tick_us>:<player_count>:<budget_bps>:<mem_kb>:<peak_us>:<cells>:<ejected>:<clients>:<bots>\n` -- server stats (every 10 ticks, 9 fields)
- `!viruses:<x_i32>:<y_i32>;...\n` -- all virus positions (every 20 ticks = 1s)
- `!error:room_full\n` -- room creation denied
- `!error:server_full\n` -- server at capacity
- `!error:invalid_token\n` -- reconnect token not found
- `<name>: <text>\n` -- chat message from another player

**Event forwarder filtering**: Each client's forwarder only relays messages where `sender_id != self_id`. Kill events, system messages, leaderboard, stats, and virus updates use sender_id = `u64::MAX`.

**Batched pellet events**: Pellet spawn and eat events are batched into single messages per tick:
- Spawn: `!pellet:spawn:id:x:y:color;id:x:y:color;...` (semicolon-separated entries)
- Eat: `!pellet:eat:id,id,id,...` (comma-separated IDs)

### 5.5 Snapshot Viewport Filtering

For each client, the server computes a viewport from the extracted SnapPlayer data:
- **Alive**: camera = center_of_mass (pre-computed in SnapPlayer.cam_x/cam_y), zoom = `(64.0 / total_mass).min(1.0).powf(0.4).clamp(0.05, 1.0)` (pre-computed in SnapPlayer.zoom), viewport_radius = `(1200.0 / zoom).max(600.0)` (pre-computed in SnapPlayer.view_r).
- **Dead spectating**: camera follows killer. If killer exists in snap_players, zoom = `killer.zoom.max(0.3)`, viewport radius = `(1200.0 / zoom).max(600.0).min(800.0)`. If killer gone, uses last known spectate_cam with viewport 800.
- **No player found**: defaults to map center, zoom 0.5, viewport 1200.

Only entities within viewport_radius_squared of the camera center are included.

---

## 6. Client Architecture (index.html)

### 6.1 HTML Structure

```html
<canvas id="canvas">               <!-- full-viewport game canvas -->
<div id="status">                   <!-- connection status bar (bottom center) -->
<div id="lobby">                    <!-- lobby screen: name input, room input, Play button -->
  <div class="theme-toggle">       <!-- dark mode toggle (top right of lobby) -->
  <h1>Agar.io</h1>
  <p>Move with mouse | Space to split | W to eject mass</p>
  <input id="nameInput">
  <input id="roomInput" value="default">
  <button id="joinBtn">Play</button>
</div>
<div id="death">                    <!-- death screen overlay: score, peak, Play Again -->
</div>
```

### 6.2 CSS

- Full-viewport canvas, `position: absolute; inset: 0`.
- Dark mode via `body.dark` class, toggling lobby background (#1a1a2e), input styling (#2a2a3e), grid color.
- Lobby centered flexbox with green (#4CAF50) button.
- Death screen semi-transparent black overlay (`rgba(0,0,0,0.6)`).
- Status bar at bottom center with error state (red text via `.error` class).
- Theme preference persisted in `localStorage("darkMode")`.

### 6.3 Client Constants

```javascript
const TICK_MS = 50;
const MAP_W = 5000, MAP_H = 5000;
const RADIUS_FACTOR = 5.0;
const GRID_SPACING = 40;           // visual grid line spacing
const INPUT_REDUNDANCY = 3;        // inputs per datagram
const INTERP_DELAY_MIN = 50, INTERP_DELAY_MAX = 200;
const CURSOR_DISTANCE = 200;
const EXTRAP_MAX_MS = 150;         // max extrapolation beyond last snapshot

const CELL_COLORS = [              // 12 colors for player cells
  "#ff1a1a","#33ff33","#3333ff","#ffff33",
  "#ff33ff","#33ffff","#ff8800","#ff3388",
  "#88ff33","#3388ff","#ff5533","#8833ff"
];
const PELLET_COLORS = [            // 8 colors for pellets
  "#ff0000","#ff7700","#ffff00","#00ff00",
  "#00ffff","#0077ff","#ff00ff","#ff0077"
];

// Entity type tags (must match server)
const E_END = 0, E_CELL = 1, E_EJECTED = 4, E_SELF = 7;

const WOBBLE_POINTS = 30;          // boundary points for jelly effect
const WOBBLE_AMP = 0.06;           // max displacement as fraction of radius
const WOBBLE_MIN_SCREEN_R = 12;    // fall back to arc() below this
const SMOOTH_HALFLIFE_MS = 60;     // frame-rate-independent smoothing halflife

const SPECTATE_DURATION = 5000;    // ms to spectate before death screen
const KILL_FEED_MAX = 5;
const KILL_FEED_DURATION = 4000;   // ms

const TOUCH_BTN_R = 40, TOUCH_BTN_MARGIN = 30;  // touch button size/position
```

### 6.4 State Variables

```javascript
let myId = null, myName = "", sessionToken = null, currentRoom = "default";
let mainGeneration = 0, connectTime = 0;
let alive = true, peakMass = 0, lastMass = 0, deathTime = 0;
let camX, camY, zoom = 1.0;                    // current camera
let targetCamX, targetCamY, targetZoom = 1.0;   // camera targets (from server)
let targetDirX = 0, targetDirY = 0;             // mouse direction (normalized)
let actionFlags = 0, ejectHeld = false;
let inputSeq = 0, lastSnapTick = 0;

const pellets = new Map();          // id -> {x, y, color} (from reliable stream)
const nameCache = new Map();        // player_id -> name
const interpBuffer = [];            // snapshot ring buffer (cap 30)
let smoothRtt = 0, smoothInterval = TICK_MS, smoothJitter = 0;
let interpDelay = 100, clockOffset = null;
let lastProcessedTick = 0, packetCount = 0, lostPackets = 0;
let leaderboard = [];               // [{id, mass}] (from reliable stream)
let serverStats = {tickUs:0, players:0, budgetPct:0, memKb:0, peakUs:0, cells:0, ejected:0, clients:0, bots:0};
let reliableViruses = [];           // [{x, y}] (from reliable stream, every ~1s)

// Hold buffers for staggered data
let heldEjected = [];               // [{x, y, radius, color}] -- persists across ticks

const killFeed = [];                 // [{text, color, time}]
let selfState = null;                // {id, lastInputSeq, cellCount}
let myCells = [];                    // predicted own cells [{x, y, errX, errY, mass, radius, color, cellId}]
const inputBuffer = [];              // [{seq, dirX, dirY, mask}]
const inputSendTimes = new Map();    // seq -> performance.now()

const cellVisuals = new Map();       // cellId -> {x, y, radius, color, owner, tx, ty, tr, lastSeen}
const wobblePhases = new Map();      // cellId -> Float32Array(WOBBLE_POINTS * 3)
const recentInputs = [];             // [{dirX, dirY, actions}] for input redundancy

let dgWriter = null, clientTickHandle = null;
let streamWriter = null, activeTransport = null;
```

### 6.5 Hold Buffers for Staggered Data

The server sends ejected mass only on even ticks to halve bandwidth. Without a hold buffer, the client would render ejected mass for one tick and then see it vanish on odd ticks, causing flicker.

**`heldEjected`** persists the last received ejected mass array across ticks that omit it. In `onSnapshot()`:
```javascript
// snap.ejected is null when section absent (odd tick), [] when present but empty
if (snap.ejected !== null) heldEjected = snap.ejected;
```

The render loop always draws from `heldEjected` rather than the raw snapshot's ejected array. This means ejected mass stays visible until the next even-tick snapshot arrives with updated data.

The hold buffer is cleared on `resetGameState()` (new game) and on "Play Again" (via the full `heldEjected = []` reset).

The client parser distinguishes between "section absent" (odd tick, no ejected header at all -> `null`) and "section present but empty" (even tick, count=0 -> `[]`). Only non-null values update the hold buffer.

### 6.6 Input System

**Mouse**: `mousemove` on canvas. Convert screen offset from center to game-world units (divide by zoom). Normalize to unit vector with 5px deadzone.

**Keyboard**:
- Space: sets `actionFlags |= 1` (edge-triggered, cleared after each send)
- W: sets `ejectHeld = true` on keydown, false on keyup (level-triggered)
- Both skip when `e.target.tagName === "INPUT"` (lobby fields).

**Touch** (detected via `'ontouchstart' in window`):
- Split button: bottom-left circle (radius 40px). Touch fires `actionFlags |= 1`.
- Eject button: bottom-right circle. Touch sets `ejectHeld = true`, release unsets.
- Movement: first non-button touch, screen offset from center to direction. 30px deadzone (larger than mouse).
- All touch events call `preventDefault()` with `{ passive: false }`.
- Hit detection includes +10px tolerance: `dx*dx + dy*dy < (TOUCH_BTN_R + 10)^2`.

**Input sending** (20 Hz setInterval):
1. Increment `inputSeq`.
2. Compute actions: `(actionFlags & 1) | (ejectHeld ? 2 : 0)`. Clear split flag.
3. Quantize direction to i8: `Math.round(clamp(targetDir * 127, -127, 127))`.
4. Push to `recentInputs` (capped at INPUT_REDUNDANCY=3).
5. Build datagram: `[u32 seq, u8 count, u32 lastSnapTick, (i8 dirX, i8 dirY, u8 actions) x count]`.
6. Write to datagram writer.
7. Push to inputBuffer and inputSendTimes for reconciliation.
8. Cap inputBuffer at 200, prune old inputSendTimes.

### 6.7 Snapshot Processing

**`parseSnapshot(raw)`**: Reads the tagged entity block format with quantized positions. Returns `{tick, camX, camY, zoom, cells[], ejected, self_state}`.

Decoding for each entity type:
- Cells: `x = camX + dx_i16 / 4`, `y = camY + dy_i16 / 4`, radius = u8 directly
- Ejected: same decoding as cells but no owner/cellId. Returns `null` when section absent (odd tick), `[]` when present but empty.
- Self-state: `{id, lastInputSeq, cellCount}`
- Unknown types: skip `count * perEntity` bytes (forward compatibility)

**`onSnapshot(raw)`**:
1. Parse snapshot.
2. Skip if tick <= lastProcessedTick (stale).
3. **Update hold buffers**: If `snap.ejected !== null`, update `heldEjected = snap.ejected`. This persists ejected mass across odd ticks when the server omits it.
4. Update cellVisuals for other players' cells (set target positions tx/ty/tr for exponential smoothing; new cells snap immediately).
5. Remove cells not seen for 500ms (delete from cellVisuals and wobblePhases).
6. Track packet loss from tick gaps.
7. Update camera targets from server snapshot header.
8. **Self-state reconciliation** (if selfState present and myId known):
   - If server cells exist for our player: set alive=true, save old predicted positions, rebuild myCells from server state (recover mass as `radius^2 / RADIUS_FACTOR^2`), replay unconfirmed inputs (those with seq > lastInputSeq), compute reconciliation error (old predicted - new reconciled) as decaying offset.
   - If cellCount == 0: player is dead. Set alive=false, clean up wobblePhases for own cells, clear myCells, set deathTime.
9. RTT: EWMA `smoothRtt = smoothRtt * 0.9 + (now - sendTime) * 0.1`.
10. **Adaptive interpolation delay**: Track snapshot interval jitter. `interpDelay = clamp(smoothInterval + 2*smoothJitter, INTERP_DELAY_MIN, INTERP_DELAY_MAX)`.
11. **Clock sync**: `clockOffset = EWMA(now - rtt/2 - tick*TICK_MS)` with 0.98/0.02 weighting.
12. Push to interpBuffer (capped at 30) with server-time timestamp.

### 6.8 Interpolation

**`getInterpState(now)`**: Finds two bracketing snapshots around `now - interpDelay` in the interpBuffer.
- If found: returns `{a, b, t}` where t is the lerp factor.
- If render time is ahead of all snapshots: extrapolate up to `EXTRAP_MAX_MS / dt`.
- If only one snapshot: return it as both a and b with t=1.

### 6.9 Client-Side Prediction

**`moveCellsToTarget(cells, dirX, dirY, scale)`**: Mirrors server movement logic exactly.
- Compute center of mass.
- Target = center + normalized_direction * CURSOR_DISTANCE.
- Per cell: move toward target at `6.6 * mass^-0.15 * min(dist/CURSOR_DISTANCE, 1.0) * scale`.
- Clamp to map bounds (using cell radius).
- `scale` parameter enables fractional-tick prediction for frame-rate independence.

Called in the render loop with `scale = dt / TICK_MS`.

**Error decay**: After reconciliation, the difference between old predicted position and new reconciled position is stored as `errX/errY`. This decays with halflife 100ms: `err *= pow(0.5, dt/100)`. Snaps to zero below 0.01. Display position = predicted + decaying error.

### 6.10 Rendering Pipeline

**`render()`** via requestAnimationFrame:

1. Compute dt, frame-rate-independent smoothing factors:
   - cellAlpha: halflife 60ms (for other players' visual smoothing): `1 - pow(0.5, dt / SMOOTH_HALFLIFE_MS)`
   - camAlpha: halflife 40ms: `1 - pow(0.5, dt / 40)`
   - zoomAlpha: halflife 80ms: `1 - pow(0.5, dt / 80)`

2. If alive: run frame-rate-independent prediction (`moveCellsToTarget` with dt/TICK_MS scale), decay reconciliation errors, update targetCamX/Y from predicted center of mass.

3. Smooth camera toward target using camAlpha/zoomAlpha.

4. Clear canvas (dark: #1a1a2e, light: #f2fbf2).

5. **Draw grid** (screen space): Vertical and horizontal lines at GRID_SPACING intervals. Color: dark=#2a2a40, light=#c8c8c8. Only lines within viewport.

6. **Draw map border**: 8px stroke rectangle at (0,0)-(MAP_W,MAP_H). Color: dark=#555, light=#333.

7. **Draw pellets** (screen space, manually transformed): Skip if screen radius < 0.5 or off-screen. Fixed radius 5, colors from PELLET_COLORS array.

8. **Apply world transform**: translate to center, scale by zoom, translate to camera. Uses `Math.round(camX * zoom) / zoom` for pixel-snapping.

9. **Draw ejected mass from hold buffer** (`heldEjected`): Since the server staggers ejected mass (only sent on even ticks), the client always draws from `heldEjected` which persists the last received ejected data. 0.8 alpha. Colored circles using CELL_COLORS.

10. **Draw viruses** from `reliableViruses` (updated ~1s via reliable stream): 20-spike star shape, base radius = sqrt(100)*5 = 50, alternating inner/outer (0.85x/1.15x). Green (#33ff33) fill, #20cc20 stroke, 0.6 alpha.

11. **Draw other players' cells** (from cellVisuals with exponential smoothing):
    - Apply smoothing: `vis.x += (vis.tx - vis.x) * cellAlpha` etc.
    - Sort by radius (small first, painted bottom to top).
    - Draw cell body (wobble if screen radius > 12, otherwise simple circle).
    - Draw name text (separate pass, only if screen radius > 20). Font size = max(12, radius*0.4). White fill with black stroke outline. Name from nameCache.

12. **Draw own cells** (predicted + error offset):
    - Sort by radius.
    - Draw cell body with wobble.
    - Draw own name text (using myName).

13. Restore canvas transform.

14. **HUD** (screen space):
    - Kill feed (top left, fades after 4s, max 5 entries)
    - Leaderboard (top right, 200px wide, shows top 10 + self if not in top 10 with computed rank)
    - Minimap (bottom right, 150x150px, own position dot with mass-scaled size)
    - Score (bottom center, bold 20px)
    - Debug HUD (bottom left, 190x146px): FPS, RTT, loss%, interp delay, tick duration + budget%, peak tick, cells + ejected count, `N players | M bots | mem`, player ID, clickable "[Debug Dashboard]" link
    - Touch buttons (if touch device)

15. **Spectate timer**: If dead and `now - deathTime > SPECTATE_DURATION`, show death screen.

16. **Snapshot timeout**: If alive, connected, and no snapshots for 3s, force full reconnect (tears down transport, resets state, calls main() again). Skipped when dead.

### 6.11 HUD Player/Bot Breakdown

The HUD displays a combined player and bot count from the server stats reliable stream:
```javascript
ctx.fillText(`${serverStats.clients} players | ${serverStats.bots} bots | ${memStr}`, x + 8, y + 90);
```
`serverStats.clients` is the count of non-bot connected clients. `serverStats.bots` is the count of alive bots. Both come from the `!stats:` message (9th field is bot count, parsed as `parseInt(p[8]) || 0` for backward compatibility).

### 6.12 Wobble/Jelly Effect

Each cell gets a persistent set of wobble phases (per cellId, stored in `wobblePhases` Map). Each of WOBBLE_POINTS (30) boundary points has 3 parameters stored in a Float32Array(90):
- `phases[i*3]`: phase offset (random 0..2pi)
- `phases[i*3+1]`: frequency (1.5..3.5 Hz)
- `phases[i*3+2]`: relative amplitude (0.4..1.0)

Boundary displacement: `amp * relativeAmp * sin(time * freq + phase)` where `amp = radius * WOBBLE_AMP`.

Points connected by quadratic bezier curves through midpoints (smooth closed curve). The curve starts at the midpoint between the last and first boundary points.

Falls back to `ctx.arc()` when screen radius < WOBBLE_MIN_SCREEN_R (12px).

Pre-allocated Float32Array scratch buffers (`_wobblePx`, `_wobblePy`) of WOBBLE_POINTS length to avoid per-frame GC.

### 6.13 Cell Rendering

`drawCell(x, y, radius, colorIdx, name, showName, cellId, time)`:
1. Fill color from CELL_COLORS[colorIdx % 12].
2. If cellId and screenR > 12: wobble path. Else: simple arc.
3. Fill + stroke (darkened 0.7x via `darkenColor()`, lineWidth = max(3, radius*0.06)).
4. If showName and name and screenRadius > 20: bold text, max(12, radius*0.4)px. Black stroke outline (lineWidth 3) + white fill.

### 6.14 Connection Logic

**`connect(roomName)`**:
1. Check WebTransport API availability.
2. Create WebTransport to `https://<hostname>:<WT_PORT>/` with `serverCertificateHashes`.
3. Register `transport.closed` handler for logging.
4. Wait for `transport.ready`.
5. Set `activeTransport`, `connectTime`.
6. Start datagram reader (`readDatagrams(transport)`).
7. Get datagram writer from `transport.datagrams.writable.getWriter()`.
8. Start 20Hz input tick.
9. Create bidirectional stream.
10. Send `!reconnect:<token>\n` if sessionToken exists, else `!room:<room>:<name>\n`.
11. Read stream lines in a loop, processing protocol messages (see 5.4 for full list).

**`readDatagrams(transport)`**: Persistent read loop. If reader exits, releases lock, pauses 100ms, and restarts. Exits when `activeTransport !== transport`.

**`main(roomName)`**: Retry loop with exponential backoff. Max 10 retries. Delay: `min(1000 * retries, 5000)`. On WebTransport not supported: show error and stop. Generation tracking prevents stale retry loops from interfering with new connections.

**`resetGameState()`**: Full state reset on new game. Clears all Maps (pellets, nameCache, cellVisuals, wobblePhases, inputSendTimes), arrays (interpBuffer, inputBuffer, killFeed, recentInputs), counters, camera state, leaderboard, reliableViruses, heldEjected, serverStats (including bots field).

**Play Again**: Sends `!respawn\n` on stream writer. Resets local prediction state but keeps connection alive. Clears myCells, selfState, inputBuffer, interpBuffer, cellVisuals, wobblePhases, inputSendTimes, killFeed, recentInputs, resets inputSeq.

### 6.15 Reliable Stream Message Handling

Client processes these messages from the reliable bidi stream:

| Prefix | Action |
|---|---|
| `!id:` | Parse `<id>:<token>`, set myId and sessionToken, cache own name |
| `!pellets:` | Bulk load: split by `;`, parse `id:x:y:color`, populate pellets Map |
| `!pellet:spawn:` | Batched: split by `;`, parse `id:x:y:color` per entry, add to pellets Map |
| `!pellet:eat:` | Batched: split by `,`, parse each id, delete from pellets Map |
| `!name:` | Parse `id:name`, update nameCache Map |
| `!event:eat:` | Parse `eater:victim`, add to killFeed (yellow if involves self) |
| `!event:leave:` | Parse name, add grey "{name} left" to killFeed |
| `!leaders:` | Parse `id:mass;...`, update leaderboard array |
| `!stats:` | Parse 9 colon-separated values, update serverStats object. Budget = value / 100. Bots = `parseInt(p[8]) \|\| 0` |
| `!viruses:` | Parse `x:y;...`, replace reliableViruses array |
| `!dead:` | Parse player_id, if matches myId and alive: set alive=false, clear myCells, set deathTime |
| `!error:` | Clear sessionToken |

### 6.16 Click Handler

Clicking on the "[Debug Dashboard]" text in the HUD (coordinates checked: x=10..200, y within HUD text area offset 108-126) opens `/debug` in a new tab.

---

## 6.17 Forest-Run Crossover: Storm and Abilities

`forest-run/` is a vendored reference copy (not built, not served). Two of its systems are
ported into the arena. The central translation problem: forest-run is built on **HP,
damage and crit**, none of which exist in agar.io. The arena's only currency is **mass**,
so every ported mechanic is re-expressed in mass.

### Storm (shrinking safe zone)

```rust
struct Storm {
    cx: f32, cy: f32, r: f32,        // current, eased
    tcx: f32, tcy: f32, tr: f32,     // target
    timer: u32,                       // ticks to next shrink
    focus_x: f32, focus_y: f32,       // where this cycle converges
}
```

`Storm::new()`: centre = map centre, `r = hypot(MAP_W/2, MAP_H/2)` (covers the whole map,
so there is no storm at t=0), `timer = STORM_PERIOD_TICKS`, and a random focus point at
least `STORM_MIN_RADIUS * 1.5` from each edge.

`Storm::step() -> (shrank, reopened)`, once per tick:
1. `timer = timer.saturating_sub(1)`.
2. When it hits 0, reset it to `STORM_PERIOD_TICKS`, then:
   - if `tr > STORM_MIN_RADIUS + 1.0`: `tr = (tr - STORM_SHRINK_STEP).max(STORM_MIN_RADIUS)`,
     and move the target centre a fraction `STORM_CENTER_PULL` toward `(focus_x, focus_y)`.
     Return `shrank = true`.
   - else: `*self = Storm::new()`, return `reopened = true`.
3. Ease current toward target, capped at `STORM_R_SPEED` (radius) and `STORM_C_SPEED`
   (centre) per tick, so the edge slides rather than teleporting.

**Why it reopens** (divergence from upstream): forest-run ends the match when the storm
finishes closing. This arena is a persistent room with no match lifecycle, so a one-way
collapse leaves a 5000x5000 map permanently uninhabitable outside a 400-unit circle, and
starves every bot below the ability mass threshold. Holding one period at minimum and then
resetting gives a repeating ~2m15s cycle.

**Why the focus is randomised** (divergence from upstream): forest-run always converges on
the map centre because its P2P peers had to agree on the final zone without a server. This
build is authoritative and broadcasts the centre, so there is nothing to keep in sync.

**Damage.** Placed in `tick_room()` after eating (so positions are final) and *before* the
`cells.is_empty()` death sweep, so a drained player dies the same tick through the existing
path with no killer:

```rust
let drain_frac = STORM_DRAIN_FRAC * TICK_MS as f32 / 1000.0;
let drain_min  = STORM_DRAIN_MIN  * TICK_MS as f32 / 1000.0;
for each alive player, for each cell outside the circle:
    cell.mass -= (cell.mass * drain_frac).max(drain_min);
then player.cells.retain(|c| c.mass > CELL_MIN_MASS);
if now empty -> emit "!event:storm_kill:{name}"
```

A flat HP-style rate is wrong here: it would delete a 10-mass cell instantly and be
irrelevant to a 5000-mass one. Proportional-with-a-floor scales across the whole range.

**Bots** (section 13b of the tick): any bot whose centre of mass is outside the zone
overrides its AI target with a unit vector toward `(storm.cx, storm.cy)`.

**Broadcast**: `!storm:cx:cy:r:tcx:tcy:tr:timer` every 10 ticks. Both current *and* target
are sent so the client can run the identical easing locally between updates instead of
visibly stepping at 2 Hz.

### Classes and abilities

Five classes, one ability each, one shared cooldown. `Player` gains:

```rust
class_id: u8, ability_cd: u16,
dash_ticks: u8, slow_ticks: u8, invuln_ticks: u8,
```

All four timers decrement at the top of the per-player movement loop.

| id | Class | Ability | Implementation | Cost |
|----|-------|---------|----------------|------|
| 0 | Wizard | Blink | Add `dir * BLINK_DISTANCE` to **every** cell (same offset, so the blob keeps its shape); clamp to map. No-op if no direction. | 9% |
| 1 | Tank | Bulwark | `invuln_ticks = BULWARK_TICKS`; the eat check returns early if the victim has `invuln_ticks > 0` | 13% |
| 2 | Glass Cannon | Dash | `dash_ticks = DASH_TICKS`; multiplies `speed_for_mass()` by `DASH_SPEED_MUL` | 16% |
| 3 | Cryomancer | Frost Nova | Queued as `(caster, x, y)`, applied after the player loop: every other player with a cell within `NOVA_RADIUS` gets `slow_ticks = NOVA_SLOW_TICKS`. Broadcasts `!nova:` | 10% |
| 4 | Ranger | Recall | Move each cell up to `RECALL_PULL` toward centre of mass. No-op with fewer than 2 cells. | 7% |

Speed multipliers are **multiplicative**, so a dashing player who gets frozen lands
somewhere sensible in between.

Gating and cost, applied in the movement loop after eject:

```rust
if actions & 4 != 0 && ability_cd == 0 && !cells.is_empty() && total_mass >= ABILITY_MIN_MASS {
    ...run the class effect; some set cast = false (no direction, not split)...
    if cast {
        let frac = ability_cost_frac(class_id);
        for cell in &mut cells { cell.mass = (cell.mass * (1.0 - frac)).max(CELL_MIN_MASS + 0.5); }
        ability_cd = ABILITY_COOLDOWN_TICKS;
    }
}
```

Charging proportionally across all cells means a split player doesn't lose one whole cell
to a cast.

**Frost Nova must be queued**, not applied inline — it is the only ability that reaches
across players, and the enclosing loop already holds a mutable borrow of one player.

**Input.** Ability is action **bit 2** (value 4), edge-triggered exactly like split. The
datagram reader OR-s `actions & 5` across every unapplied redundant entry and preserves
unconsumed bits via `prev_actions = (prev_actions & 5) | edge_bits | (actions & 2)`;
`tick_room()` clears them with `prev_actions &= !5u8`. Without this, one lost datagram
silently swallows a cast even though the client retransmitted it.

**Not locally predicted.** Like split and eject, abilities resolve on the next snapshot.
Blink creates no new entity but does move you, so predicting it would mean mispredicting a
teleport; the client instead lets the snapshot correct it through the normal reconciliation
path.

**Class selection** is `!class:N` on the reliable stream, sent on join and on every change.
Changing class resets `ability_cd` to full so a charge can't be banked by switching.

**Client state delivery**, two channels:
- Your own: snapshot entity type 8 `ENTITY_SELF_ABILITY`, 6 bytes
  `[u8 class_id, u16 ability_cd, u8 dash, u8 slow, u8 invuln]`, always included (a culled
  cooldown readout would look broken). Safe to add because the parser reads a per-entity
  size and skips unknown types.
- Everyone's class: `!pclasses:id:c;id:c;...` on the reliable stream every 40 ticks. Far
  cheaper than a byte on every cell in every snapshot, and self-healing for late joiners.

### Three ordering/lifecycle traps this design creates

These are easy to get wrong and all three produce silent, confusing failures:

1. **`safe_spawn_pos()` must be storm-aware.** Signature is
   `(players, storm: &Storm, min_dist) -> (f32, f32)`. Sample uniformly inside the safe
   disc (`r = usable_r * sqrt(rand)`, angle uniform) with a `SPAWN_STORM_MARGIN` buffer,
   clamped to the map; fall back to the zone centre when the zone is tiny. Sampling the
   whole map means players spawn into the storm and are drained on arrival once the zone
   has shrunk — which looks like "the game kills me instantly for no reason".
2. **The reliable stream loop must drain `leftover` BEFORE `recv.read()`.** The handshake
   read pulls `!room:` plus whatever the client pipelined behind it (here `!class:`) in one
   chunk. If the main loop reads first, that second message sits unprocessed until more
   bytes happen to arrive — so the class silently never applies on join.
3. **`!respawn` can rebuild the player.** If a dead player was already evicted from the
   world, the respawn branch does `players.insert(id, Player::new(...))`, resetting
   `class_id` to the default. The client must re-send `!class:` alongside `!respawn`.

**Bots** get `class_id = rand % CLASS_COUNT` at spawn. They cast when escaping the storm
(Wizard/Glass only) or at ~1%/tick otherwise — deliberately simple rather than pretending
the AI can time abilities well.

### Client rendering

- **Storm**: drawn in world space last, so it tints everything it has swallowed. A screen-
  sized rect with the circle punched out via `fill("evenodd")`, plus a solid current edge
  and a dashed target ring. Skipped entirely when the zone still covers the view.
- **Storm HUD**: shrink countdown, and a pulsing "IN THE STORM" warning when your first
  cell is outside.
- **Minimap**: current zone solid, incoming zone dashed, both clipped to the minimap rect.
- **Ability badge**: class emoji, cooldown sweep filling bottom-up, seconds remaining, and
  stacked active-effect labels. Positioned at `x = 210` to clear the debug panel
  (`x = 10`, 190 wide), which draws *after* it and would otherwise bury it.
- **Frost Nova**: expanding ring over 600 ms, `NOVA_RADIUS * t`, fading out.
- **Enemy class**: emoji prefixed to names on cells and in the leaderboard.
- **Touch**: an ability button above the split button; the badge doubles as its face.

---

## 7. Environment Variables

| Env var    | Default     | Description |
|---|---|---|
| `WT_PORT`  | `4433`      | WebTransport (QUIC/UDP) port |
| `HTTP_PORT`| `8080`      | HTTPS server port |
| `WT_HOST`  | `localhost` | Hostname for SAN (cert always includes localhost, 127.0.0.1, ::1) |
| `MIN_PLAYERS` | `150`    | Bots maintained per room. Read once via `OnceLock`. Set low for local testing. |
| `WT_CERT_DIR` | *(unset)* | If set, persist the self-signed cert to `<dir>/dev-cert.pem` + `dev-key.pem` and reuse it on subsequent starts via `Identity::load_pemfiles()`. Without it the cert regenerates every start, invalidating the browser's security exception. Falls back to generating (and saving) if the files are absent or unreadable. |

---

## 8. Dockerfile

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

Key details:
- Two-layer build for cache efficiency. Layer 1 only rebuilds when Cargo.toml/lock change.
- `touch src/main.rs` forces recompilation of source in layer 2.
- Production uses port 443 for QUIC (avoids mobile carrier blocking).

---

## 9. deploy.sh

Production deployment script — `#!/bin/bash` with `set -e`. This is the **only** supported way to deploy. Never `cargo build` on the VM (e2-micro takes 40+ minutes).

Variables at the top:

```bash
PROJECT="webtransport-arena"
ZONE="us-central1-a"
VM="webtransport-arena"
REMOTE_BIN="/home/ubuntu/WebTransportArena/target/release/webtransport-chat"
```

Each of the 4 steps is timed individually and a total is printed at the end.

**1/4 Docker build**: `docker build --platform linux/amd64 -t webtransport-arena-amd64 .` — cross-compiles for the x86_64 VM. Output is filtered to the last 3 lines matching `DONE|naming|error|Error`.

**2/4 Extract binary**: `docker rm -f tmp` (ignoring failure), `docker create --platform linux/amd64 --name tmp`, `docker cp tmp:/usr/local/bin/webtransport-chat ./webtransport-chat`, `docker rm tmp`. Then a hard architecture guard: `file ./webtransport-chat | grep -q x86-64 || { echo "ERROR: wrong arch"; exit 1; }`.

**3/4 Upload**: `gcloud compute scp ./webtransport-chat ${VM}:/tmp/webtransport-chat --zone --project`.

**4/4 Swap + restart**: one `gcloud compute ssh --command="..."` running a `set -e` script on the VM. The details here are all load-bearing — each guards against a failure mode that has actually occurred:

```sh
set -e

# Stop the running server. The pid file can be stale (or written by a
# different user), so fall back to matching the process name. Match on the
# NAME only -- never 'pkill -f webtransport', which also matches this SSH
# command and would kill the session. Kernel truncates comm to 15 chars.
if [ -f /tmp/wt-server.pid ]; then
  sudo kill $(cat /tmp/wt-server.pid) 2>/dev/null || true
fi
sudo pkill '^webtransport-ch' 2>/dev/null || true
for i in $(seq 1 15); do
  pgrep '^webtransport-ch' >/dev/null 2>&1 || break
  sleep 1
done
sudo pkill -9 '^webtransport-ch' 2>/dev/null || true
sleep 1
if pgrep '^webtransport-ch' >/dev/null 2>&1; then
  echo 'ERROR: could not stop the running server'; exit 1
fi

# Keep the outgoing binary so a failed rollout can be rolled back. The old
# process holds a deleted inode once we rm, so this is the only copy.
sudo cp ${REMOTE_BIN} /home/ubuntu/wt-server-previous 2>/dev/null || true
sudo rm -f ${REMOTE_BIN} /tmp/wt-cert.pem /tmp/wt-key.pem
sudo cp /tmp/webtransport-chat ${REMOTE_BIN}
sudo chmod +x ${REMOTE_BIN}

# Stale /tmp files may be owned by a different user from an earlier deploy,
# so clear them as root. The redirect must also run under sudo -- otherwise
# the calling shell performs it as the SSH user and fails on a root-owned log.
sudo rm -f /tmp/wt-server.log /tmp/wt-server.pid
cd /home/ubuntu/WebTransportArena
sudo sh -c 'WT_PORT=443 nohup ./target/release/webtransport-chat > /tmp/wt-server.log 2>&1 & echo $! > /tmp/wt-server.pid'
sleep 3

# Verify it actually came up; the old script reported success unconditionally.
NEWPID=$(cat /tmp/wt-server.pid 2>/dev/null)
if [ -n "$NEWPID" ] && sudo kill -0 "$NEWPID" 2>/dev/null; then
  echo "server running (pid $NEWPID)"
  sudo tail -5 /tmp/wt-server.log
else
  echo 'ERROR: server failed to start'
  sudo cat /tmp/wt-server.log 2>/dev/null
  exit 1
fi
```

(Inside the actual `--command="..."` double-quoted string, every `$` and inner `"` is backslash-escaped so the VM's shell expands them, not the local one.)

Finally: `rm -f ./webtransport-chat` locally, then print `=== Deployed in ${TOTAL}s ===`.

**Why each shutdown detail matters:**

| Detail | Reason |
|---|---|
| PID file first, then name match | The PID file can be stale or owned by a different user from an earlier deploy, so it cannot be the only mechanism. |
| `pkill '^webtransport-ch'` — name only, never `pkill -f` | `-f` matches the full command line, which includes the `gcloud compute ssh --command` string itself. Using `-f` kills the deploying SSH session mid-deploy. The `^webtransport-ch` anchor matches the kernel's 15-char truncated `comm`. |
| 15x1s wait loop, then `pkill -9`, then a `pgrep` check that `exit 1`s | Give the process a chance to release the UDP socket before escalating; refuse to install a new binary while the old one still holds the port. |
| `sudo cp ${REMOTE_BIN} /home/ubuntu/wt-server-previous` before `rm` | Once the binary is removed the running process holds the only copy via a deleted inode. Saving it first is what makes rollback possible. |
| `sudo sh -c '... > /tmp/wt-server.log ...'` | The redirect must be performed by root. Doing `sudo cmd > /tmp/wt-server.log` instead makes the *calling* shell open the file as the SSH user, which fails when the log is owned by root from a previous deploy. The `echo $! > /tmp/wt-server.pid` is inside the same `sh -c` for the same reason. |
| `rm -f /tmp/wt-cert.pem /tmp/wt-key.pem` | The server rewrites these on startup; if they are owned by a previous run's user the write fails and startup aborts. |
| `kill -0 "$NEWPID"` verification, dumping the log and `exit 1` on failure | The previous version of this script printed success unconditionally, so a server that crashed on startup looked like a clean deploy. |

GCP project: `webtransport-arena`, zone: `us-central1-a`, VM: `webtransport-arena`.

---

## 10. Production Infrastructure

- **VM**: GCE `webtransport-arena`, zone `us-central1-a`, project `webtransport-arena`, IP `34.10.23.32`.
- **Firewall**: TCP 8080 (HTTPS), UDP 443 (QUIC).
- **Binary path**: `/home/ubuntu/WebTransportArena/target/release/webtransport-chat`
- **Previous binary (rollback copy)**: `/home/ubuntu/wt-server-previous`, written by `deploy.sh` immediately before the swap
- **PID file**: `/tmp/wt-server.pid` (written by root inside `sudo sh -c`)
- **Logs**: `/tmp/wt-server.log` (root-owned; read with `sudo tail`)
- **Temp certs**: `/tmp/wt-cert.pem`, `/tmp/wt-key.pem` — regenerated on every startup, removed by `deploy.sh` before restart
- **Never build on VM** (e2-micro takes 40+ minutes).
- **Never `pkill -f webtransport`** over SSH — `-f` matches the SSH command's own command line and kills the session. Match the process name only: `pkill '^webtransport-ch'`.
- **Rollback**: `sudo cp /home/ubuntu/wt-server-previous ${REMOTE_BIN}` then restart the same way `deploy.sh` does.

Viewing logs:

```bash
gcloud compute ssh webtransport-arena --zone=us-central1-a --command="sudo tail -f /tmp/wt-server.log"
```

---

## 11. Debug Dashboard

The `/debug` page is a self-contained HTML page served as a `const DEBUG_HTML: &str` literal in main.rs. It provides:

**Stats bar**: Average tick duration (last 100 ticks), peak tick (last 600 ticks), player count, cell count, ejected count, memory usage, spike count above threshold, uptime, bandwidth totals (sent/received/combined), average bandwidth rate.

**Charts** (HTML5 Canvas, 1100px wide):
1. **Tick Duration** (ms): Line chart with configurable spike threshold (default 5ms) and 50ms budget line. Spike dots highlighted in red.
2. **Entity Counts**: Dual line chart -- green for cells, orange for ejected mass.
3. **Bandwidth** (KB/s): Dual line chart -- blue for sent, orange for received. Computed as rate from cumulative byte counters: `(delta_bytes / 1024) / (delta_ms / 1000)`.

**Spike list**: Recent ticks above the spike threshold, showing tick number, duration, player/cell/ejected counts, and time offset.

**Controls**: Auto-refresh toggle (1s interval), spike threshold input.

Data source: `/debug/data` returns the TickLog as a JSON array. Each sample: `[tick, duration_us, players, cells, ejected, mem_kb, wall_ms, bytes_sent, bytes_recv]`.

The `drawChart()` helper draws generic line charts with grid lines, threshold lines (dashed), and value labels. Bandwidth chart has its own rendering due to needing rate computation from cumulative values.

---

## 12. Browser Compatibility

- Chrome/Edge (desktop + Android): full support
- Safari 26.4+ (macOS/iOS/iPadOS): supported
- Firefox: WebTransport works but `serverCertificateHashes` unsupported (can't use self-signed certs)

---

## 13. Key Implementation Details and Gotchas

1. **Player IDs are u64 internally but truncated to u16 in snapshots** -- limits to 65535 unique IDs per snapshot cycle.

2. **Cell IDs are also u16** from a global AtomicU64 counter (`NEXT_CELL_ID`), masked with `& 0xFFFF`.

3. **Pellet IDs are u16** similarly (`NEXT_PELLET_ID`, masked with `& 0xFFFF`). Pellets are synced via the reliable stream (bulk on join, incremental spawn/eat events).

4. **Pellets are NOT in datagram snapshots** -- they come only through the reliable stream. The server sends `!pellets:` bulk on join, then batched `!pellet:spawn:` and `!pellet:eat:` incremental events via the broadcast channel.

5. **Viruses, leaderboard, and server stats are NOT in datagram snapshots** -- they are sent as text messages on the reliable bidirectional stream at different intervals (viruses every 1s, leaderboard every 250ms, stats every 500ms).

6. **Ejected mass and player cells ARE in datagram snapshots** -- visibility-filtered and threat-priority-culled per client, with quantized positions.

7. **Camera is server-authoritative** -- the snapshot header contains cam_x, cam_y, zoom as f32 values. The client smoothly interpolates toward these targets but also overrides with local prediction when alive.

8. **Watch channels for snapshot delivery** -- `tokio::sync::watch` gives always-latest semantics. If the writer outpaces the reader, stale snapshots are silently dropped.

9. **Split is edge-triggered on the server** -- the `prev_actions` bit 0 is cleared after processing each tick (`player.prev_actions &= !1u8`). This prevents bots with infrequent AI evaluation from cascading splits.

10. **Eject is level-triggered** -- as long as bit 1 is set and cooldown is 0, eject fires. Cooldown resets to EJECT_COOLDOWN_TICKS (5).

11. **Spawn positions are collision-aware, not plain random**: every join, respawn, reconnect-reinsert, and bot spawn calls `safe_spawn_pos(&world.players, min_dist)`, which tries up to 20 random points (50-unit map margin) and returns the first one further than `min_dist` from every existing player cell, falling back to the best of the 20. `min_dist` is 200 for humans, 150 for bots. It never fails — with a crowded map it just returns the least-bad candidate.

12. **Player color**: `(id % 12) as u8`. Deterministic from player ID.

13. **Player name sanitization**: Strip `:`, `;`, `\n`, `\r`. Cap at MAX_PLAYER_NAME_LEN (20). Default to "Player {id}" if empty.

14. **Room name sanitization**: Keep only alphanumeric, `-`, `_`. Cap at MAX_ROOM_NAME_LEN (32). Default to "default" if empty.

15. **Temp PEM files** written to `std::env::temp_dir()` -- `wt-cert.pem` and `wt-key.pem`. Must be cleaned up before restart (deploy.sh handles this).

16. **The reusable snapshot buffer** (`snap_buf`) is allocated once per tick loop iteration with capacity SNAP_MTU_BUDGET and `.clear()`'d for each client, avoiding per-client allocation.

17. **Virus pop fragments**: Up to `min(MAX_CELLS - current_count, 8)` fragments. Each gets mass = `original_mass / (fragment_count + 1)`. Fragments launch radially at even angle intervals (`i / fragment_count * TAU`).

18. **Virus feeding threshold**: 7 ejected masses to trigger virus split. Counter resets to 0 after split. New virus spawns in the direction of the last ejected mass that triggered it.

19. **The event broadcast channel** has capacity 256. It carries chat messages (with sender player ID), system events (with sender ID u64::MAX), leaderboard, stats, virus positions, pellet events, name announcements, and death notifications. The event forwarder filters out messages where sender_id matches the client's own ID.

20. **Generation tracking** prevents a stale disconnect handler from removing a reconnected client's handle. Each connection gets a unique generation from NEXT_GENERATION. On disconnect, the handle is only removed if its generation matches.

21. **RTT estimation on server**: Smoothed via EWMA: `rewind_ticks = rewind_ticks * 0.85 + raw * 0.15` where raw = `current_tick - last_snap_ack` clamped to 20. This is stored in ClientHandle but not currently used for lag compensation (the agar.io mechanics don't use projectile-style lag comp).

22. **Tick catch-up**: The tick loop can process up to 3 ticks per wake-up to catch up from jitter, preventing accumulating drift. It sleeps for TICK_MS/2 (25ms) and checks how many ticks are due. Uses `last_tick += tick_duration * ticks_due` to prevent drift accumulation.

23. **Tick profiling**: Each tick's duration is measured and stored as smoothed EWMA (90/10 weighting: `(prev * 9 + elapsed) / 10`) in `last_tick_us`. Peak is tracked via `fetch_max` and reset to 0 each stats send. Both are included in reliable stats messages.

24. **The `/debug` dashboard** is a self-contained HTML page with inline JS that fetches `/debug/data` every 1s and renders tick duration charts, entity count charts, bandwidth charts, and spike detection. It is served as a const string embedded in the Rust binary.

25. **Client snapshot timeout**: If alive and no snapshot received for 3s, the client forces a full reconnect (tears down transport, resets state, calls main() again). This is skipped when dead (the reliable `!dead:` message handles death, and the connection stays open for respawn).

26. **Adaptive interpolation**: The client tracks snapshot arrival interval and jitter. interpDelay = `clamp(smoothInterval + 2*smoothJitter, 50, 200)`. This adapts to network conditions.

27. **Clock sync**: EWMA with 0.98/0.02 weighting resists RTT jitter. Formula: `offset = now - rtt/2 - tick*TICK_MS`. Server time for interpolation = `offset + tick * TICK_MS`.

28. **Color darkening helper**: `darkenColor(hex, factor)` parses hex color and multiplies each channel by factor. Used for cell stroke color (0.7x darker than fill).

29. **Bandwidth tracking**: Global `AtomicU64` counters for bytes sent and received, incremented on every IO operation. Sampled per tick into TickLog. The debug dashboard computes instantaneous KB/s rates from consecutive cumulative values.

30. **Ejected mass staggering and hold buffers**: Server only includes ejected mass in snapshots on even ticks (`tick % 2 == 0`). The client maintains `heldEjected` -- a hold buffer that persists the last received ejected mass data across ticks that omit it. This prevents visual flicker (ejected mass appearing/disappearing every other frame). The hold buffer is updated only when the snapshot's ejected section is present (`snap.ejected !== null`), so odd-tick snapshots (which lack the section entirely) leave the previous ejected data intact. Even-tick snapshots with count=0 correctly clear the hold buffer.

31. **Quantized snapshot format**: Player cells use 10 bytes (was 19 with f32 positions), ejected mass uses 6 bytes (was 13). Positions are camera-relative i16 at 1/4 unit precision. Radius is u8 integer. This roughly halves datagram size, critical for staying within the 1150-byte MTU budget.

32. **Threat-priority culling**: When building snapshots, own cells are always included first, then other cells are sorted by threat level (radius/distance ratio, descending) using a cross-multiplication trick to avoid sqrt: `a_radius^2 * b_dist_sq` vs `b_radius^2 * a_dist_sq`. This prioritizes large nearby threats over small distant cells. When the MTU budget is exhausted mid-entity-block, remaining low-priority entities are dropped.

33. **The debug dashboard click handler** in the HUD checks click coordinates against the "[Debug Dashboard]" text area and opens `/debug` in a new tab.

34. **Killer camera capture order**: Killer positions are captured into a HashMap BEFORE cells are removed from eaten players. This is critical for chain-eat scenarios where the eater might also be eaten in the same tick -- the pre-capture ensures dead players get a valid spectate camera.

35. **The leaderboard display** on the client shows the player's own rank even if they're not in the top 10, by computing rank from the filtered leaderboard and replacing the 10th entry.

36. **World mutex early release via SnapPlayer/SnapEjected extraction**: After all game logic in `tick_room()` completes, all data needed for snapshot building is copied into lightweight `SnapPlayer` and `SnapEjected` structs. The world mutex is then explicitly dropped before the per-client snapshot building loop begins. This allows datagram reader tasks (which need the world mutex to apply player inputs) to proceed concurrently with snapshot serialization. The snapshot building loop only needs the clients mutex. Pre-computed fields in SnapPlayer include center_of_mass (cam_x/cam_y), zoom, and viewport_radius. Pre-computed fields in SnapEjected include radius (from mass via `mass_to_radius()`).

37. **Dynamic pellet count**: The target pellet count is `PELLET_COUNT (750) + 75 * human_count`. Human count is alive non-bot players. This means more food is available when more human players are active.

38. **Clumped pellet distribution**: 15% of pellets cluster around ~20 grid-aligned hotspots (5x4 grid), scattered within radius 400 using sqrt distribution for uniform area coverage. 85% are uniformly random across the map.

39. **Batched pellet events**: Pellet eat and spawn events are collected within a tick and sent as single batched messages rather than individual messages per pellet. Eat: comma-separated IDs (`!pellet:eat:1,5,23`). Spawn: semicolon-separated entries (`!pellet:spawn:100:1234:567:3;101:890:123:5`).

40. **Ejected mass spatial grid**: Stationary ejected mass (boost_ticks == 0) is indexed in a spatial grid (reusing PelletGrid type) for O(cells * nearby) consumption checks instead of O(cells * all_ejected).

41. **Bot count in stats**: The `!stats:` message includes a 9th field for alive bot count, allowing the client HUD to display player and bot counts separately. The client parses this with `parseInt(p[8]) || 0` for backward compatibility.

42. **150 bots**: `MIN_PLAYERS` is 150, heavily populating the world. The spawn condition in the source is written as `while total + (players.len() - total) < MIN_PLAYERS && players.len() < MIN_PLAYERS`, whose left operand algebraically reduces to `players.len()` — both halves are the same condition. Keep the effective behavior: fill until `players.len() == MIN_PLAYERS`. Note the count is over **all** player entries including those in the spectate window, not just alive ones.

43. **Dormant distant bots**: bots more than 1500 units from every alive human skip the movement block on odd ticks (`tick % 2 != 0`), halving their effective movement rate. This is the single biggest reason 150 bots fit in the 50ms budget. Their AI, eating, and snapshot visibility are unaffected — only movement is throttled. With zero humans in the room every bot is dormant on odd ticks, since `.all()` over an empty list is `true`.

44. **Bot AI uses spatial queries, never global scans**: flee, chase, and pellet-seek all go through `for_nearby` on the grids built earlier in the tick. A global scan per bot would be O(bots x cells) and blow the tick budget at this bot count.

45. **`for_nearby` is callback-based, not Vec-returning**: it invokes an `FnMut` per neighbor instead of collecting. This keeps the hot collision and AI paths allocation-free. The consequence is a borrow-checker constraint: the closure holds `&players`, so bot AI must read state out, run queries, and write back through a separate `get_mut` in a later statement.

46. **An empty room ticks but simulates nothing**: `tick_room()` still increments `tick_count` and then returns early when `world.players.is_empty()`. Bots are therefore not spawned into a room nobody has joined — the first human join is what starts bot population.

47. **Bots share the human ID space**: bot IDs come from the same `NEXT_ID` counter, so IDs interleave and nothing in the protocol distinguishes a bot from a human. The client only learns the split from the `!stats:` message's separate client/bot counts.
