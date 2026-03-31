# PRD: Agar.io Clone over WebTransport

## Overview

A faithful recreation of **agar.io** built on the existing WebTransport Arena infrastructure. This is a **full replacement** of the top-down shooter gameplay with agar.io mechanics, while preserving the entire underlying tech stack unchanged. Players control circular cells on a large 2D map, consume pellets and smaller players to grow, split, eject mass, and compete for the leaderboard.

The existing Rust/tokio server, WebTransport datagram protocol, binary snapshot format, room system, session/reconnect, axum HTTPS serving, Canvas 2D client, and deployment pipeline are all preserved — only the game logic and what gets drawn changes.

---

## Goals

1. **Faithful recreation** — Reproduce agar.io's core gameplay: eating, growing, splitting, ejecting, viruses, decay, and merging. Players who have played agar.io should feel immediately at home.
2. **Preserve existing stack** — The server architecture (tokio, wtransport, axum, watch/broadcast channels, room system, session/reconnect), client structure (single `index.html` with inline JS, Canvas 2D, `requestAnimationFrame`), binary protocol patterns, and deployment pipeline do not change. Only game logic and rendered entities change.
3. **Performance at scale** — Support 50+ concurrent players per room on a single server with the existing 20Hz tick loop architecture. Spatial partitioning keeps snapshot sizes manageable.
4. **No build step** — Client remains a single `index.html` with inline JS and Canvas 2D, served via `include_str!()`.

---

## Non-Goals

- Game modes (teams, experimental, battle royale) — single FFA mode only for v1
- Skins/cosmetics system
- Account system or persistent profiles — no score persistence for agar.io (ephemeral by nature)
- Mobile/touch input — deferred to Phase 7
- Anti-bot or anti-cheat beyond existing rate limiting
- Audio/sound effects

---

## Reference: Original Agar.io Mechanics

The following describes the behavior of the original agar.io that this project aims to faithfully reproduce. All numbers are reference values from the original game and should be tuned during implementation to feel right at our tick rate and map scale.

### Core Loop
A player starts as a small cell (mass ~10). They move with the mouse cursor (cell moves toward cursor position). They eat **pellets** (small static dots) scattered across the map to gain +1 mass each. If a player cell is sufficiently larger than another player's cell (>1.1x the target's radius), it can **consume** the smaller cell, absorbing its entire mass. The goal is to reach the top of the **leaderboard** (top 10 by total mass).

### Movement
- Cells move toward the mouse cursor position
- Speed decreases as mass increases: `speed = baseSpeed * (mass ^ -0.15)` (approximate power curve from original)
- Below ~50 mass, speed is roughly capped at a max; above ~1000 mass, cells move noticeably slower
- Movement is continuous (not WASD discrete); the server applies velocity toward the client's reported target direction each tick

### Splitting (Space)
- Pressing Space splits each of the player's cells into two equal halves
- The new cell launches forward in the direction of the cursor at high velocity (decelerating over ~15 ticks)
- Maximum 16 cells per player
- Split cells cannot merge back until a cooldown expires: `mergeTime = baseTime + (mass * massTimeFactor)` — larger cells take longer to re-merge
- Each cell is independently simulated (own position, velocity, collision)
- Splitting is a key offensive move: launch a half at a smaller player to consume them

### Ejecting Mass (W)
- Pressing W ejects a small mass pellet (~16 mass lost from the cell, pellet spawns with ~13 mass) in the direction of the cursor
- Ejected mass travels forward briefly then becomes static and consumable by anyone
- Used to: feed teammates (in team modes), feed viruses, reduce own size, bait
- Cannot eject below a minimum cell mass (~35)

### Viruses
- Green spiky circles scattered on the map (typically ~30 at any time)
- If a cell **larger** than the virus touches it, the cell **splits into many pieces** (up to the 16-cell cap), spraying fragments in random directions — this is punishing for large players
- Cells **smaller** than or equal to the virus pass through harmlessly (viruses act as hiding spots)
- Feeding a virus 7 ejected mass pellets causes it to **split**, launching a new virus in the feed direction — used offensively to pop large opponents
- Virus mass is ~100

### Mass Decay
- Cells above a threshold (~50 mass) lose mass over time at a rate proportional to their current mass: `decay = mass * decayRate` per tick
- This prevents indefinite snowballing and encourages active play
- Decay rate is approximately 0.2% per tick (at 20Hz, ~4% per second) — tunable

### Merging
- After splitting, a player's cells will eventually merge back together when:
  1. The merge cooldown has expired (time-based, scales with mass)
  2. The cells are overlapping
- Cells belonging to the same player collide with each other (push apart) until the merge timer expires, then they attract and absorb into one

### Pellets
- Small colored dots scattered across the map (~1000 at any time for a standard map)
- Each pellet gives +1 mass when consumed
- Server respawns pellets to maintain target count
- Random positions, random colors from a palette

### Map & Camera
- Map is a large bounded rectangle (e.g., 5000x5000 game units) with a visible grid background
- Camera is centered on the player's center of mass (average position of all their cells, weighted by mass)
- Camera **zoom scales with player size**: smaller players see a smaller area up close, larger players are zoomed out to see more of the map
- Map boundary is visible as a hard border; cells cannot move beyond it

### Leaderboard
- Shows top 10 players by total mass (sum of all their cells)
- Updated every tick (or every few ticks for performance)
- Displayed in the top-right corner of the screen

### Minimap
- Small overview of the entire map in the bottom-right corner
- Shows the player's position as a dot
- Does NOT show other players (in FFA mode)

---

## Architecture

### What Changes from WebTransport Arena

| Component | Arena (current) | Agar.io (new) |
|---|---|---|
| Movement model | WASD bitmask, fixed speed | Mouse-direction vector, mass-dependent speed |
| Player entity | Single circle, fixed radius | Multi-cell organism, variable radius per cell |
| Projectiles | Bullets with TTL | Ejected mass pellets (consumable, short travel then static) |
| World entities | Players + projectiles | Players (multi-cell) + pellets + viruses + ejected mass |
| Map size | 600x300 (fits canvas) | 5000x5000 (viewport is a small window) |
| Camera | Fixed, shows entire map | Follows player, zoom scales with mass |
| Snapshot filtering | Visibility radius (fixed) | Viewport-based (dynamic, scales with zoom) |
| Input format | 9 bytes (seq + bitmask + ack) | Variable (seq + direction vector + actions + ack) |
| Collision model | Circle-circle (bullet/player) | Circle-circle with size comparison (eat if >1.1x radius) |
| Game mode | Deathmatch (kill/respawn) | Survival (eat to grow, no respawn — rejoin as new cell) |
| Kill feed | `* Player A eliminated Player B` | `* PlayerA ate PlayerB` |
| File structure | Single `main.rs` (~730 lines) | Allow splitting into modules (`world.rs`, `protocol.rs`, etc.) if `main.rs` exceeds ~1000 lines. Update CLAUDE.md. |
| Persistence | Kills/deaths saved to JSON | No persistence — agar.io is ephemeral |
| Lag compensation | History rewind for projectile hits | None — server-authoritative only for eat checks |

This is a **full replacement** of the shooter. The existing shooter code in `main.rs` and `index.html` is replaced entirely.

### What Stays the Same

- WebTransport over QUIC (datagrams for snapshots + input, bidi stream for reliable messages)
- Rust server, tokio async runtime, wtransport crate
- axum + axum-server for HTTPS with self-signed cert + hash injection
- Room system (`Rooms` map, `get_or_create_room()`)
- Session tokens + reconnection with grace period
- `watch` channels for per-client snapshot delivery (always-latest semantics)
- `broadcast` channels for reliable events (chat, kill feed, leaderboard)
- 20Hz server tick loop (`tick_room()`)
- Tagged binary entity snapshot format (extended with new entity types)
- Client: single `index.html`, inline JS, Canvas 2D, `requestAnimationFrame` render loop
- Client: interpolation buffer for rendering other entities
- Dockerfile, GCP deployment pipeline

---

## Server Design (`src/main.rs`)

### Constants

```
// Map
const MAP_W: f32 = 5000.0;
const MAP_H: f32 = 5000.0;

// Tick
const TICK_MS: u64 = 50;        // 20 Hz (unchanged)

// Player
const START_MASS: f32 = 10.0;
const MIN_MASS_SPLIT: f32 = 35.0;
const MIN_MASS_EJECT: f32 = 35.0;
const MAX_CELLS: usize = 16;
const EAT_OVERLAP: f32 = 0.6;    // attacker must overlap 60% of target to eat
const EAT_RATIO: f32 = 1.1;      // must be 1.1x target's radius to eat

// Movement
const BASE_SPEED: f32 = 2.2;     // base units per tick at mass=1
const SPEED_EXPONENT: f32 = -0.15; // speed = base * mass^exp

// Splitting
const SPLIT_BOOST: f32 = 12.0;          // initial launch speed (units/tick)
const SPLIT_DECEL_TICKS: u32 = 15;      // ticks to decelerate to normal speed
const MERGE_BASE_TICKS: u32 = 600;      // 30 seconds base merge time
const MERGE_MASS_FACTOR: f32 = 0.02;    // extra ticks per unit mass

// Ejecting
const EJECT_MASS_COST: f32 = 16.0;      // mass lost from cell
const EJECT_PELLET_MASS: f32 = 13.0;    // mass of ejected pellet
const EJECT_SPEED: f32 = 10.0;          // initial speed (units/tick)
const EJECT_DECEL_TICKS: u32 = 20;      // ticks until pellet stops

// Decay
const DECAY_THRESHOLD: f32 = 50.0;      // below this mass, no decay
const DECAY_RATE: f32 = 0.002;          // fraction of mass lost per tick

// Viruses
const VIRUS_MASS: f32 = 100.0;
const VIRUS_RADIUS: f32 = 40.0;         // derived from mass but fixed for simplicity
const VIRUS_COUNT: usize = 30;          // target count on map
const VIRUS_FEED_COUNT: u8 = 7;         // ejected pellets to split a virus
const VIRUS_SPLIT_PIECES: usize = 10;   // cell fragments when virus pops you

// Pellets
const PELLET_COUNT: usize = 1000;       // target count on map
const PELLET_MASS: f32 = 1.0;

// Visibility
const BASE_VIEW_W: f32 = 600.0;         // viewport width at mass=10
const BASE_VIEW_H: f32 = 600.0;         // viewport height at mass=10
const VIEW_SCALE_FACTOR: f32 = 0.25;    // how much zoom scales with mass
```

### Data Structures

```rust
struct Cell {
    x: f32,
    y: f32,
    mass: f32,
    // Derived: radius = sqrt(mass) * RADIUS_FACTOR
    vx: f32,                    // current velocity x (for split/eject boost)
    vy: f32,                    // current velocity y
    boost_ticks: u32,           // remaining deceleration ticks after split
    merge_cooldown: u32,        // ticks until this cell can merge with siblings
}

struct Player {
    cells: Vec<Cell>,           // 1..=MAX_CELLS
    target_x: f32,              // mouse aim direction (unit vector x, relative to center of mass)
    target_y: f32,              // mouse aim direction (unit vector y)
    last_input_seq: u32,
    name: String,
    color: u8,                  // index into color palette
    eject_cooldown: u8,         // ticks until next eject allowed (server-side repeat)
}

struct Pellet {
    x: f32,
    y: f32,
    color: u8,
}

struct EjectedMass {
    x: f32,
    y: f32,
    mass: f32,
    vx: f32,
    vy: f32,
    boost_ticks: u32,           // ticks of remaining movement
}

struct Virus {
    x: f32,
    y: f32,
    fed_count: u8,              // ejected pellets absorbed
}

struct World {
    players: HashMap<u64, Player>,
    pellets: Vec<Pellet>,
    ejected: Vec<EjectedMass>,
    viruses: Vec<Virus>,
}
```

### Tick Loop (`tick_room()`)

Each tick (50ms) processes the room in this order:

1. **Process inputs** — For each player, apply their most recent `(target_x, target_y)` direction. Handle split (edge-triggered) and eject (level-triggered, server fires one eject every 5 ticks / ~4 per second while bit is set, using per-player `eject_cooldown` counter).

2. **Move cells** — For each player's cells:
   - Compute speed from mass: `speed = BASE_SPEED * mass.powf(SPEED_EXPONENT)`
   - If cell has `boost_ticks > 0` (post-split/eject boost), apply decelerating velocity and decrement
   - Otherwise, move toward `(target_x, target_y)` at computed speed
   - Clamp to map boundaries

3. **Cell-cell physics** (same-player) — Push apart overlapping cells owned by the same player (unless merge cooldown has expired, in which case merge them). Decrement `merge_cooldown`.

4. **Eating logic** (player vs player) — For each pair of cells belonging to different players:
   - If cell A's radius > cell B's radius * `EAT_RATIO`, and A overlaps B by `EAT_OVERLAP`:
     - A absorbs B's mass
     - B is removed
     - If player B has no cells left: send death event, remove player from world

5. **Pellet consumption** — For each player cell, check nearby pellets (spatial hash). If cell overlaps pellet, absorb +1 mass, remove pellet.

6. **Ejected mass consumption** — Same as pellets but for static ejected mass blobs.

7. **Virus interaction** —
   - Player cell larger than virus touching it: cell explodes into fragments (up to MAX_CELLS total)
   - Ejected mass hitting virus: increment `fed_count`. At 7, virus splits (spawn new virus in direction of feed).

8. **Move ejected mass** — Decelerate and advance ejected mass with `boost_ticks > 0`. Once stopped, becomes static (consumable).

9. **Mass decay** — For each cell with mass > `DECAY_THRESHOLD`: `cell.mass -= cell.mass * DECAY_RATE`

10. **Respawn pellets** — If pellet count < `PELLET_COUNT`, spawn new pellets at random positions.

11. **Respawn viruses** — If virus count < `VIRUS_COUNT`, spawn new viruses at random positions (not overlapping players).

12. **Build leaderboard** — Sort players by total mass, take top 10. Broadcast via reliable channel if changed.

13. **Build per-client snapshots** — For each connected client, compute viewport based on their center-of-mass and zoom level. Include only entities within viewport (plus margin). Encode in tagged binary format.

### Spatial Partitioning

The map is 5000x5000 — iterating all entity pairs is too expensive at scale. Use a **grid-based spatial hash**:

```rust
const GRID_SIZE: f32 = 200.0; // 25x25 grid cells
struct SpatialGrid {
    cells: HashMap<(i32, i32), Vec<EntityRef>>,
}
```

Insert all entities each tick. Query neighbors for collision checks. This reduces eating/collision from O(n^2) to O(n * k) where k is the average entities per grid cell.

### Snapshot Format (Binary, Tagged Entities)

Extends the existing tagged entity format:

```
Header:       [u32 tick] [f32 cam_x] [f32 cam_y] [f32 zoom]

Entity type 1 — Player cells:
  [u8 type=1] [u16 count] [u8 per_entity=17]
  Per cell:   [u16 owner_id] [f32 x] [f32 y] [f32 radius] [u8 color]

Entity type 4 — Ejected mass:
  [u8 type=4] [u16 count] [u8 per_entity=12]
  Per blob:    [f32 x] [f32 y] [f32 radius]

Entity type 5 — Viruses:
  [u8 type=5] [u16 count] [u8 per_entity=8]
  Per virus:   [f32 x] [f32 y]

Entity type 6 — Leaderboard:
  [u8 type=6] [u16 count] [u8 per_entity=6]
  Per entry:   [u16 player_id] [f32 total_mass]
  // Client resolves id→name from cache

Entity type 7 — Self-state (only included for the receiving client, exactly 1):
  [u8 type=7] [u16 count=1] [u8 per_entity=8]
  [u16 player_id] [u32 last_input_seq] [u16 cell_count]

[u8 0 = end]
```

Unknown entity types are safely skipped by the client (existing behavior). This forward-compatibility is preserved.

**Pellets are NOT in datagrams.** They are managed entirely via the reliable bidi stream (see Protocol Details). This keeps snapshots well under the ~1200-byte QUIC datagram MTU.

### Pellet Protocol (Reliable Stream)

Pellets are delta-encoded on the reliable bidi stream. Each pellet has a `u16` ID assigned by the server.

- **On join:** Server sends initial bulk pellet data for the full map: `!pellets:<binary or compact encoding>\n`
- **Runtime events:**
  - `!pellet:spawn:<id>:<x>:<y>:<color>\n` — new pellet appeared
  - `!pellet:eat:<id>\n` — pellet was consumed
- **Client:** maintains a local `Map<id, {x, y, color}>` and renders pellets from it, not from snapshots

### Input Format (Client -> Server, Datagrams)

```
[u32 seq] [u8 count] [u32 last_snap_ack]    // 9-byte header (same structure as current)
Per input (5 bytes each, newest first):
  [i8 dir_x] [i8 dir_y] [u8 actions]
```

- `dir_x`, `dir_y`: signed bytes (-127 to 127), normalized direction toward cursor. Value 0,0 = no movement.
- `actions` bitmask:
  - Bit 0: Split (edge-triggered — client sets on press, clears after send)
  - Bit 1: Eject mass (level-triggered — held high while W is pressed; server rate-limits to ~4/sec)

Total per packet: 9 + (count * 3) bytes. With redundancy of 3: 9 + 9 = 18 bytes. Comparable to current 9-byte packets.

The direction is relative to the player's center of mass, normalized. The server denormalizes using `(dir_x / 127.0, dir_y / 127.0)` to get a unit-ish vector.

---

## Client Design (`index.html`)

### Rendering

**Camera system:**
```javascript
// Center of mass of all player cells (mass-weighted average)
function getCenterOfMass(cells) {
    let totalMass = 0, cx = 0, cy = 0;
    for (const c of cells) {
        cx += c.x * c.mass;
        cy += c.y * c.mass;
        totalMass += c.mass;
    }
    return { x: cx / totalMass, y: cy / totalMass };
}

// Zoom level based on total mass
function getZoom(totalMass) {
    return Math.pow(Math.min(64 / totalMass, 1), 0.4);  // zoom out as mass grows
}

// Transform game coords to canvas coords
function gameToCanvas(gx, gy) {
    return {
        x: (gx - camX) * zoom + canvas.width / 2,
        y: (gy - camY) * zoom + canvas.height / 2,
    };
}
```

### Visual Design Specification

All rendering uses the existing Canvas 2D + `requestAnimationFrame` approach from the current `index.html`. No new rendering libraries or frameworks.

#### Canvas & Background
- Full-viewport canvas: CSS `position: absolute; inset: 0`, resize listener sets `canvas.width/height = window.innerWidth/Height`
- Background color: `#f2fbf2` (faint green-white, petri dish aesthetic)
- Hide cursor over canvas: `cursor: none` CSS

#### Grid
- Color: `#c8c8c8` (light gray), spacing: 40 game units, line width: 1 CSS pixel (constant, does not scale with zoom)
- Only draw lines visible in current viewport (offset from camera position)
- Use integer pixel coordinates (`| 0` trick) to avoid sub-pixel anti-aliasing blur

#### Map Border
- Color: `#333333`, width: 8 game units
- Sharp corners, visible when camera is near map edge

#### Cell Rendering
- Filled circle via `ctx.arc()` + `ctx.fill()`
- Outline/stroke: fill color darkened (each RGB channel * 0.7), stroke width `max(3, radius * 0.06)` game units
- Color palette (12 colors, assigned by `player_id % 12`):
  ```
  #ff1a1a, #33ff33, #3333ff, #ffff33,
  #ff33ff, #33ffff, #ff8800, #ff3388,
  #88ff33, #3388ff, #ff5533, #8833ff
  ```
- **Name text:** bold sans-serif, size `max(12, radius * 0.4)` in game units (scaled by zoom). Rendered via `ctx.strokeText()` (black `#000000`, lineWidth 3) then `ctx.fillText()` (white `#ffffff`) on top for readability on any cell color. Centered on cell. **Hidden when screen-pixel radius < 20px** (too small to read).
- **Mass text** (own cells only): smaller font (`radius * 0.3`), same stroke+fill technique, positioned below name. Off by default, toggleable.
- Own cells: rendered from predicted state (client-side prediction)
- Other cells: rendered from interpolation buffer (same approach as current, interpolating position and radius)

#### Pellet Rendering
- Filled circle, 5 game-unit radius, no outline/stroke
- 8-color palette (randomly assigned on spawn):
  ```
  #ff0000, #ff7700, #ffff00, #00ff00,
  #00ffff, #0077ff, #ff00ff, #ff0077
  ```
- Static, no animation. Removed instantly from local map when `!pellet:eat` received.
- Rendered from client's local pellet map (updated via reliable stream), **not** from datagram snapshots.

#### Ejected Mass Rendering
- Filled circle, radius from mass formula (same `sqrt(mass) * RADIUS_FACTOR` as cells, ~18 game units for 13 mass)
- Color: matches the ejecting player's cell color (transmitted as `u8 color` in snapshot)
- Slight transparency: `globalAlpha = 0.8`
- No outline

#### Virus Rendering
- Spiky circle with 20 points alternating between inner radius (85% of base) and outer radius (115% of base)
- Fill: `#33ff33` (bright green) at `globalAlpha = 0.6` (semi-transparent)
- Stroke: `#20cc20` (darker green), lineWidth 3
- Algorithm:
  ```javascript
  function drawVirus(ctx, x, y, radius) {
      const SPIKES = 20;
      ctx.beginPath();
      for (let i = 0; i <= SPIKES * 2; i++) {
          const angle = (i / (SPIKES * 2)) * Math.PI * 2;
          const r = (i % 2 === 0) ? radius * 1.15 : radius * 0.85;
          const px = x + Math.cos(angle) * r;
          const py = y + Math.sin(angle) * r;
          if (i === 0) ctx.moveTo(px, py); else ctx.lineTo(px, py);
      }
      ctx.closePath(); ctx.fill(); ctx.stroke();
  }
  ```

#### Camera & Zoom
- Smooth lerp toward target each frame: position factor `0.1`, zoom factor `0.05`
- Zoom formula: `pow(min(64 / totalMass, 1), 0.4)`, clamped to min `0.05`, max `1.0`
- All world rendering uses a single camera transform:
  ```javascript
  ctx.save();
  ctx.translate(canvas.width / 2, canvas.height / 2);
  ctx.scale(zoom, zoom);
  ctx.translate(-camX, -camY);
  // ... draw all world entities ...
  ctx.restore();
  ```

#### Leaderboard Overlay (screen space, not camera-transformed)
- Position: top-right corner, 10px padding from edges
- Width: 200px, dynamic height, background: `rgba(0,0,0,0.4)`, border-radius: 4px
- Title: "Leaderboard" in bold 14px white, centered
- Entries: 13px white, left-aligned with rank number (e.g., `1. PlayerName`)
- Local player's entry highlighted with `rgba(255,255,255,0.2)` background row
- 8px internal padding

#### Minimap (screen space)
- Position: bottom-right corner, 10px padding
- Size: 150x150 CSS pixels
- Background: `rgba(0,0,0,0.3)`, border: 1px `rgba(255,255,255,0.4)`
- Map boundary drawn as white rectangle outline within minimap
- Own position: colored dot (player's color), size proportional to total mass (min 3px, max 10px)
- No other players shown (FFA mode)

#### Score Display (screen space)
- Position: bottom-center
- Text: "Score: {totalMass}" in bold 20px white with black stroke outline (same technique as cell names)

#### Death Screen
- Semi-transparent overlay: `rgba(0,0,0,0.6)` covering entire canvas
- Centered content:
  - "Game Over" — bold 40px white
  - "Score: {finalMass}" — 24px white
  - [Play Again] button — `#4CAF50` background, white text, rounded corners

#### Lobby
- Centered container, name input + room input + Play button
- Minimal styling consistent with current `index.html` lobby approach

#### Rendering Order (back to front)
1. Background fill (`#f2fbf2`)
2. Grid lines
3. Map border (if visible in viewport)
4. Pellets (from reliable-stream local map)
5. Ejected mass
6. Viruses
7. Other players' cells (interpolated, sorted by mass ascending — smaller on top)
8. Own cells (predicted, sorted by mass ascending)
9. All name/mass labels (drawn after all circles so text is never occluded)
10. HUD overlays: leaderboard, minimap, score (screen space, not camera-transformed)

#### Rendering Performance Notes
- Skip pellets whose screen-pixel size < 1px (too far / zoomed out)
- Batch pellets by color to minimize `fillStyle` changes
- Use integer coordinates for grid lines to avoid sub-pixel blur
- Only render name text on cells with screen radius > 20px
- Single `ctx.save()/restore()` for the world transform, not per entity

### Input Handling

Mouse-only movement (faithful to original agar.io):

```javascript
canvas.addEventListener("mousemove", (e) => {
    const rect = canvas.getBoundingClientRect();
    const mx = e.clientX - rect.left;
    const my = e.clientY - rect.top;
    // Direction from canvas center to cursor, in game-world units
    const dx = (mx - canvas.width / 2) / zoom;
    const dy = (my - canvas.height / 2) / zoom;
    const len = Math.sqrt(dx * dx + dy * dy);
    if (len > 1) {
        targetDirX = dx / len;
        targetDirY = dy / len;
    }
});

document.addEventListener("keydown", (e) => {
    if (e.key === " ") actionFlags |= 1;        // split (edge-triggered, cleared after send)
});
document.addEventListener("keydown", (e) => {
    if (e.key.toLowerCase() === "w") ejectHeld = true;
});
document.addEventListener("keyup", (e) => {
    if (e.key.toLowerCase() === "w") ejectHeld = false;
});
// In 20Hz input sender: actions bit 1 = ejectHeld (level-triggered, server rate-limits)
```

The 20Hz input sender packs `(dir_x, dir_y, actions)` into the datagram. Split bit is edge-triggered (set on press, cleared after send). Eject bit is level-triggered (held high while W is pressed; server rate-limits to ~4/sec).

### Client-Side Prediction

Predict own cells' movement locally each tick:
- Apply movement direction at mass-dependent speed
- Apply split boost deceleration
- Clamp to map bounds

On snapshot receipt, reconcile: discard confirmed inputs, replay remaining from server-confirmed cell positions. Same approach as current `reconcile()` but applied per-cell.

For eating predictions: the client does NOT predict eating (too complex with server authority). Eating is only reflected when the server snapshot confirms it.

### Interpolation

Same interpolation buffer approach as current project:
- Other players' cells: interpolate position and radius between two buffered snapshots
- Adaptive interpolation delay based on jitter (current `INTERP_DELAY_MIN/MAX` system)
- Extrapolation for brief gaps (current `EXTRAP_MAX_MS`)

### Lobby / UI Flow

```
1. Lobby screen:
   - Title: "Agar.io" (or project name)
   - Name input field
   - Room input field (default: "default")
   - Color picker (optional — or server-assigned)
   - [Play] button

2. Game screen:
   - Full-viewport canvas (resize to fill window)
   - Leaderboard overlay (top-right)
   - Minimap (bottom-right)
   - Score display (below canvas or overlay)
   - Chat (optional — collapsible, same as current)

3. Death screen (overlay on canvas):
   - "You were eaten!" or "Game over"
   - Final score / peak mass
   - [Play Again] button → rejoins same room as new cell
```

---

## Protocol Details

### Connection Flow

```
Browser                                     Server
  |                                           |
  |-- HTTPS GET / ---------------------------->| serves index.html
  |<- 200 OK (HTML + cert hash) --------------|
  |                                           |
  |-- WebTransport CONNECT -------------------->| QUIC endpoint
  |<- transport.ready -------------------------|
  |                                           |
  |-- bidi stream open ----------------------->|
  |-- "!room:default:PlayerName\n" ----------->| create/join room
  |                                           | spawn player with mass=10
  |<- "!id:42:token123\n" --------------------|
  |<- "!pellets:FULL_PELLET_DATA\n" ----------| initial pellet state
  |<- "!leaders:id1,name1,mass1;...\n" -------| initial leaderboard
  |                                           |
  |== datagrams (20 Hz, bidirectional) ========|
  |== reliable stream (events, chat) ==========|
```

### Reliable Stream Messages (bidi)

**Server -> Client:**
```
!id:<player_id>:<session_token>\n
!pellet:spawn:<id>:<x>:<y>:<color>\n
!pellet:eat:<id>\n
!virus:spawn:<id>:<x>:<y>\n
!virus:remove:<id>\n
!leaders:<id1>,<name1>,<mass1>;<id2>,...\n
!event:eat:<eater_name>:<eaten_name>\n
!event:leave:<player_name>\n
!name:<player_id>:<name>\n                    // name announcement for id->name cache
<player_name>: <chat message>\n               // chat (same as current)
```

**Client -> Server:**
```
!room:<room_name>:<player_name>\n             // join
!reconnect:<token>\n                          // reconnect
<chat message>\n                              // chat
```

### Datagram Format

**Client -> Server (input):**
```
[u32 latest_seq]
[u8 count]               // redundant input count (1-3)
[u32 last_snap_ack]       // for RTT estimation
Per input (3 bytes each):
  [i8 dir_x]             // -127..127 normalized direction
  [i8 dir_y]
  [u8 actions]            // bit 0: split, bit 1: eject
```
Total: 9 + 3*count bytes (max 18 bytes)

**Server -> Client (snapshot datagram):**
```
[u32 tick]
[f32 cam_x] [f32 cam_y] [f32 zoom]           // server-computed camera for this client
[u8 type=1] [u16 count] [u8 size=17]         // player cells
  per cell: [u16 owner] [f32 x] [f32 y] [f32 radius] [u8 color]
[u8 type=4] [u16 count] [u8 size=12]         // ejected mass
  per blob: [f32 x] [f32 y] [f32 radius]
[u8 type=5] [u16 count] [u8 size=8]          // viruses
  per virus: [f32 x] [f32 y]
[u8 type=6] [u16 count] [u8 size=6]          // leaderboard
  per entry: [u16 id] [f32 mass]
[u8 type=7] [u16 count=1] [u8 size=8]        // self-state (this client only)
  [u16 player_id] [u32 last_input_seq] [u16 cell_count]
[u8 0]                                        // end marker
```

All little-endian. Pellets are NOT in datagrams — they are managed via the reliable bidi stream (see Pellet Protocol).

---

## Detailed Mechanics Specification

### Radius and Mass

```
radius = sqrt(mass) * RADIUS_FACTOR
```
Where `RADIUS_FACTOR` is tuned so that mass=10 gives a visually appropriate starting size (~15-20 game units radius). In the original agar.io, the relationship is approximately:
- Mass 10 -> radius ~16
- Mass 100 -> radius ~50
- Mass 1000 -> radius ~158
- Mass 10000 -> radius ~500

Suggested: `RADIUS_FACTOR = 5.0` (mass 10 -> radius ~15.8)

### Eating Rules

Cell A can eat cell B if:
1. A and B belong to different players
2. `radius_A > radius_B * EAT_RATIO` (A is meaningfully larger)
3. The distance between centers is less than `radius_A - radius_B * EAT_OVERLAP` (A has substantially engulfed B)

When eaten:
- A gains B's mass
- B is destroyed
- If B was the last cell of its player, that player is eliminated

### Splitting

When a player presses Space:
- For each of their cells (processed largest-first) that has mass >= `MIN_MASS_SPLIT`:
  - If player already has `MAX_CELLS` cells, stop
  - Split cell into two cells, each with half the original mass
  - New cell launches in the direction of the cursor at `SPLIT_BOOST` speed
  - New cell gets `merge_cooldown = MERGE_BASE_TICKS + (mass * MERGE_MASS_FACTOR) as u32`
  - Original cell stays in place (or gets a slight recoil)
- All eligible cells split simultaneously in one tick

### Ejecting Mass

Ejecting is **level-triggered with server-side rate limiting** (matching original agar.io hold-to-feed behavior):
- Client holds the eject bit high while W is pressed
- Server checks the eject bit each tick; if set and `eject_cooldown == 0`:
  - For each of the player's cells (largest-first) that has mass >= `MIN_MASS_EJECT`:
    - Cell loses `EJECT_MASS_COST` mass
    - Spawn an `EjectedMass` entity at the cell's edge in the cursor direction
    - Ejected mass has `EJECT_PELLET_MASS` and moves at `EJECT_SPEED` for `EJECT_DECEL_TICKS`
  - Set `eject_cooldown = 5` (fires ~4 per second at 20Hz)

### Virus Mechanics

**Popping large players:**
- When a player cell with radius > virus radius touches a virus:
  - The cell explodes into multiple pieces (spray pattern)
  - Total mass is conserved
  - Number of fragments: `min(cell_mass / fragment_min_mass, MAX_CELLS - current_cell_count)`
  - Fragments spray outward from the virus position in roughly even angular distribution
  - Each fragment gets a boost velocity (decelerating)
  - Each fragment gets a merge cooldown

**Feeding viruses:**
- When an ejected mass blob touches a virus: `virus.fed_count += 1`
- When `fed_count >= VIRUS_FEED_COUNT`:
  - Virus resets `fed_count = 0`
  - A new virus spawns, launching in the direction the mass came from
  - New virus decelerates and stops

**Small cells and viruses:**
- Cells with radius <= virus radius pass through viruses without interaction
- This makes viruses "safe zones" for small players

### Player Death and Respawn

- When a player's last cell is eaten, they are eliminated
- The client shows a death screen with score
- Clicking "Play Again" sends a new `!room:` join message -> spawns a fresh cell with `START_MASS`
- No respawn timer — immediate rejoin

### Reconnection (Multi-Cell)

- During the grace period after disconnect: all cells stay alive in the world (other players can still eat them)
- On reconnect: all surviving cells merge into a single cell at the center-of-mass position, with mass = sum of remaining cells' mass
- If all cells were eaten during grace period: player reconnects as a fresh cell with `START_MASS`

---

## Implementation Plan

### Phase 1: Core World & Rendering
**Server:**
- New data structures: `Cell`, multi-cell `Player`, `Pellet`, `Virus`, `EjectedMass`
- New world with 5000x5000 map
- Pellet spawning (fill to `PELLET_COUNT`)
- Virus spawning (fill to `VIRUS_COUNT`)
- Basic movement: mouse-direction input, mass-dependent speed
- Snapshot builder with new entity types

**Client:**
- Camera system (pan + zoom based on player mass)
- Grid background rendering
- Cell rendering (circles with names, scaled)
- Pellet rendering
- Virus rendering (green spiky circles)
- Mouse input -> direction vector
- New snapshot parser for extended entity types
- Leaderboard overlay
- Minimap

### Phase 2: Eating & Growth
**Server:**
- Spatial hash grid for collision detection
- Pellet eating (cell overlaps pellet -> +1 mass)
- Player eating (size comparison + overlap check)
- Death handling (remove player, broadcast event)
- Pellet respawning

**Client:**
- Smooth radius growth animation (interpolate radius changes)
- Death screen overlay
- Play Again flow
- Kill feed messages

### Phase 3: Splitting & Merging
**Server:**
- Split action processing (halve mass, launch new cell)
- Split boost velocity + deceleration
- Merge cooldown tracking per cell
- Same-player cell collision (push apart before merge timer, attract after)
- Merge logic (cells combine when overlapping + cooldown expired)

**Client:**
- Split input (Space key)
- Predict split locally (launch animation)
- Multi-cell rendering for own player
- Center-of-mass camera for multi-cell player

### Phase 4: Ejecting Mass & Virus Interaction
**Server:**
- Eject action processing (spawn `EjectedMass`, deduct from cell)
- Ejected mass movement + deceleration
- Ejected mass consumption (any cell can eat static ejected mass)
- Virus popping (large cell + virus -> explosion into fragments)
- Virus feeding (7 ejected mass -> virus splits)
- Virus respawning

**Client:**
- Eject input (W key, repeating)
- Ejected mass rendering
- Virus pop animation (optional visual flair)

### Phase 5: Polish & Optimization
**Server:**
- Mass decay (cells > threshold lose mass over time)
- Snapshot size optimization (skip entities behind player's own large cells)
- Tune all constants for game feel

**Client:**
- Connection quality HUD (RTT, loss %)
- Mobile-friendly viewport meta tag (even if no touch input yet)
- Polish lobby screen

### Phase 6: Kill Feed Overlay

**Client only** — server already sends `!event:eat:<eater>:<victim>` and `!event:leave:<name>` events. Client parses them but currently discards them.

- Kill feed message queue (max 5 visible, auto-fade after 4 seconds)
- Render in top-left corner with semi-transparent background per entry
- Format: "[eater] ate [victim]" with player colors from the color palette
- Display `!event:leave` as "[player] left" in gray/italic
- Highlight entries involving the local player (yellow or bright text)
- Messages slide down as new ones arrive; oldest fade out (opacity transition)

### Phase 7: Mobile / Touch Support

**Client only** — no server or protocol changes. Input protocol is direction vector + action bitmask, identical whether from mouse+keyboard or touch.

- Touch-based movement: finger position relative to screen center sets direction (same `(dx, dy) / len` math as `mousemove`, applied to `touchmove` event)
- On-screen action buttons (fixed position, bottom corners):
  - Left side: "Split" button (large, semi-transparent circle) — fires split action on `touchstart`
  - Right side: "Eject" button — held = continuous eject (level-triggered, same as holding W)
- Buttons rendered as semi-transparent circular overlays on the canvas (not DOM elements — avoids layout conflicts)
- Touch deadzone: ignore movement when finger is within 30px of screen center (prevents jitter when finger is stationary)
- Multi-touch: one finger controls movement direction, second finger taps split/eject buttons
- Prevent default on all touch events over the canvas (no scroll, no zoom, no text selection)
- Responsive canvas already handles resize; no additional layout changes needed
- Lobby inputs and Play button already work with tap (native form elements)
- Death screen Play Again button already tappable

### Phase 8: AI Bot Players

**Server only** — bots are regular `Player` entries in the world. The client sees them as normal players in snapshots, leaderboard, and kill feed. No client changes required.

**Lifecycle:**
- Target: maintain at least 5 players per room (fill with bots when humans < 5)
- Managed in `tick_room()`:
  - Each tick: if `players.len() < MIN_PLAYERS`, spawn a bot
  - When a human joins and total exceeds `MIN_PLAYERS`, remove the smallest bot
  - Bots have `is_bot: bool` flag on `Player` struct
  - Bots do NOT have a `ClientHandle` — no snapshot is built for them
  - Bot names drawn from a preset list (e.g., "Munch", "Blob", "NomNom", "Chomper", "Jelly", "Dot", "Splat", "Goober", "Nibble", "Morsel")

**AI (runs each tick per bot):**
1. **Flee**: if any player cell within 300 units has radius > 1.2x bot's largest cell → steer directly away
2. **Chase**: if any player cell within 250 units has radius < bot's radius * 0.8 → steer toward it
3. **Seek pellets**: if any pellet within 200 units → steer toward nearest
4. **Wander**: pick a random direction, hold for 40-80 ticks, then pick a new one

Priority: flee > chase > seek pellets > wander

**Actions:**
- Split: if chasing a smaller player and within 3x split-launch distance, 5% chance per tick to split (edge-triggered)
- Eject: bots do not eject mass (keeps AI simple)

**Input application:**
- Each tick, bot AI writes directly to `player.target_x`, `player.target_y`, `player.prev_actions`
- No network protocol, no datagram parsing — pure server-side

**Constants:**
```
const MIN_PLAYERS: usize = 5;
const BOT_WANDER_TICKS: u32 = 60;
const BOT_PELLET_RANGE: f32 = 200.0;
const BOT_FLEE_RANGE: f32 = 300.0;
const BOT_CHASE_RANGE: f32 = 250.0;
```

---

## Bandwidth Estimation

**Per-client snapshot datagram (pellets excluded — on reliable stream):**

Typical gameplay: 30 visible player cells, 5 ejected, 3 viruses, 10 leaderboard entries, 1 self-state.

| Section | Bytes |
|---|---|
| Header (tick + cam + zoom) | 16 |
| Player cells: 4 + 30*17 | 514 |
| Ejected: 4 + 5*12 | 64 |
| Viruses: 4 + 3*8 | 28 |
| Leaderboard: 4 + 10*6 | 64 |
| Self-state: 4 + 8 | 12 |
| End marker | 1 |
| **Total** | **~699 bytes** |

At 20Hz: ~14 KB/s per client. Well under the ~1200-byte QUIC datagram MTU.

**Client -> Server input:** 18 bytes at 20Hz = 360 bytes/s. Negligible.

**Pellet reliable stream:** Burst on join (~1000 pellets * ~12 bytes = ~12 KB one-time), then incremental spawn/eat events (~50 bytes each, ~20/sec at peak gameplay = ~1 KB/s). QUIC handles reliable delivery.

---

## Testing Strategy

Following the existing project convention, there are no automated tests. Validation is manual:

1. **Solo play** — Join, move, eat pellets, grow, verify camera zoom, check leaderboard
2. **Two-player eating** — Two browser tabs, grow one larger, eat the smaller
3. **Splitting** — Split into multiple cells, verify merge timer, verify movement per-cell
4. **Ejecting** — Eject mass, verify pellet spawns, verify mass loss
5. **Virus interaction** — Grow large, touch virus, verify cell explosion. Feed virus 7 times, verify new virus spawns.
6. **Mass decay** — Grow to ~200 mass, observe gradual shrinkage
7. **Reconnection** — Disconnect and reconnect within grace period, verify cells preserved
8. **Scale test** — Open 10+ tabs, verify performance stays smooth
9. **Leaderboard** — Verify updates, correct ordering, highlights local player

---

## Open Questions

1. **Map size tuning** — 5000x5000 is standard agar.io but may feel empty with <10 players. Consider dynamic map sizing based on player count, or start with a smaller map (e.g., 3000x3000). Phase 8 bots will help fill the map regardless.
