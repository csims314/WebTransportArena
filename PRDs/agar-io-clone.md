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

---

## Overview

A multiplayer agar.io clone built on WebTransport (HTTP/3 + QUIC). Rust server, vanilla JS client, no frameworks. Players control circular cells on a 5000x5000 map, eat pellets and smaller players to grow, split, eject mass, and compete for the leaderboard. 20 AI bots fill each room.

This PRD documents the **complete current implementation** and serves as a blueprint to recreate the project from scratch.

---

## Project Structure

```
Cargo.toml          # Binary name: webtransport-chat
Cargo.lock          # Pinned dependency versions
src/main.rs         # Entire server: game loop, networking, room management (~1578 lines)
index.html          # Entire client: rendering, prediction, interpolation, input, UI (~1117 lines, inline JS)
Dockerfile          # Multi-stage build: rust:1.94-slim builder -> debian:bookworm-slim runtime
deploy.sh           # Production deploy script (Docker cross-compile + upload to GCE VM)
README.md           # User-facing readme
screenshot.png      # Gameplay screenshot for README
CLAUDE.md           # Dev instructions
PRDs/               # This document
.gitignore          # Ignores /target, *.key, /state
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

### Resolved Versions (Cargo.lock)

| Crate | Resolved Version |
|-------|-----------------|
| wtransport | 0.6.1 |
| tokio | 1.50.0 |
| axum | 0.8.8 |
| axum-server | 0.7.3 |
| rustls | 0.23.37 |
| sha2 | 0.10.9 |
| hex | 0.4.3 |

### Client Dependencies

None. Vanilla JS, no build step, no npm packages. All JS is inline in `index.html`.

---

## Complete HTML Structure and CSS

The entire client is a single `index.html` file with inline CSS and JS. This section documents the **exact** HTML structure and **complete** CSS block.

### HTML Document Structure

```html
<!DOCTYPE html>
<html>
<head>
  <title>Agar.io</title>
  <meta name="viewport" content="width=device-width, initial-scale=1.0, maximum-scale=1.0, user-scalable=no">
  <style>
    /* Full CSS block documented below */
  </style>
</head>
<body>
  <canvas id="canvas"></canvas>
  <div id="status"></div>

  <div id="lobby">
    <h1>Agar.io</h1>
    <p>Move with mouse | Space to split | W to eject mass</p>
    <input id="nameInput" placeholder="Your name" autocomplete="off" autofocus>
    <input id="roomInput" placeholder="Room (default)" value="default">
    <button id="joinBtn">Play</button>
    <p class="hint"><kbd>Space</kbd> split &middot; <kbd>W</kbd> eject mass &middot; mouse to move</p>
  </div>

  <div id="death">
    <h2>Game Over</h2>
    <p id="deathScore">Score: 0</p>
    <p class="sub" id="deathPeak">Peak: 0</p>
    <button id="playAgainBtn">Play Again</button>
  </div>

  <script>
    // All JS goes here -- documented in subsequent phases
  </script>
</body>
</html>
```

### HTML Elements and Their Roles

| Element | ID | Role |
|---|---|---|
| `<canvas>` | `canvas` | Full-viewport game rendering surface. Resized to `window.innerWidth x window.innerHeight` on load and resize. |
| `<div>` | `status` | Connection status bar at bottom-center. Hidden by default, shown during connecting/reconnecting/errors. |
| `<div>` | `lobby` | Full-screen lobby overlay. Contains name input, room input, Play button. Hidden when game starts. |
| `<div>` | `death` | Full-screen death overlay. Contains score, peak mass, Play Again button. Hidden by default, shown on death after spectate period. |
| `<input>` | `nameInput` | Player name text input. Autofocused. Enter key triggers Play. |
| `<input>` | `roomInput` | Room name text input. Default value "default". Enter key triggers Play. |
| `<button>` | `joinBtn` | "Play" button that starts the game. |
| `<p>` | `deathScore` | Displays final score on death screen. |
| `<p>` | `deathPeak` | Displays peak mass on death screen. Has class `sub` for smaller gray styling. |
| `<button>` | `playAgainBtn` | "Play Again" button on death screen. Resets state and reconnects. |

### Complete CSS Block

Every CSS rule must be included exactly as shown. Missing rules will cause layout issues.

```css
* { margin: 0; padding: 0; box-sizing: border-box; }
body { overflow: hidden; background: #111; font-family: sans-serif; }
canvas { position: absolute; inset: 0; }
#lobby {
  position: absolute; inset: 0; display: flex; flex-direction: column;
  align-items: center; justify-content: center; background: #f2fbf2; z-index: 10;
}
#lobby h1 { font-size: 48px; margin-bottom: 8px; color: #333; }
#lobby p { color: #666; margin-bottom: 24px; font-size: 14px; }
#lobby input {
  padding: 10px; font-size: 16px; width: 240px; margin-bottom: 10px;
  border: 1px solid #ccc; border-radius: 4px; text-align: center;
}
#lobby button {
  padding: 12px 40px; font-size: 18px; font-weight: bold; cursor: pointer;
  background: #4CAF50; color: white; border: none; border-radius: 4px;
  margin-top: 8px;
}
#lobby button:hover { background: #45a049; }
#lobby input:focus { outline: none; border-color: #4CAF50; }
#lobby .hint { color: #999; font-size: 12px; margin-top: 16px; }
#lobby .hint kbd {
  background: #eee; border: 1px solid #ccc; border-radius: 3px;
  padding: 1px 5px; font-family: monospace; font-size: 11px;
}
#death {
  position: absolute; inset: 0; display: none; flex-direction: column;
  align-items: center; justify-content: center;
  background: rgba(0,0,0,0.6); z-index: 10;
}
#death h2 { color: white; font-size: 40px; margin-bottom: 12px; }
#death p { color: white; font-size: 24px; margin-bottom: 8px; }
#death .sub { color: #aaa; font-size: 18px; }
#death button {
  padding: 12px 40px; font-size: 18px; font-weight: bold; cursor: pointer;
  background: #4CAF50; color: white; border: none; border-radius: 4px;
  margin-top: 20px;
}
#death button:hover { background: #45a049; }
#status {
  position: absolute; bottom: 10px; left: 50%; transform: translateX(-50%);
  color: #fff; font-size: 14px; background: rgba(0,0,0,0.6);
  padding: 6px 16px; border-radius: 4px; z-index: 20;
  display: none; text-align: center;
}
#status.error { color: #f66; }
```

### CSS Design Notes

- The universal reset (`* { margin: 0; ... }`) is critical -- without it, browser default margins shift the canvas.
- The lobby uses `inset: 0` (shorthand for top/right/bottom/left: 0) to cover the entire viewport.
- Death overlay uses `display: none` initially, switched to `display: flex` via JS when shown.
- Status bar uses `transform: translateX(-50%)` to horizontally center it while anchored at `left: 50%`.
- The `.error` class on status turns the text red (`#f66`) for error messages.
- Touch devices: `user-scalable=no` in the viewport meta prevents pinch-zoom interfering with the game.

---

## Client State Machine

The client transitions between these states. Understanding this flow is critical for correct implementation.

```
                    +----------+
                    |  LOBBY   |  (initial state)
                    +----+-----+
                         | user clicks Play / presses Enter
                         v
                    +----------+
               +--->| CONNECTING|  WebTransport handshake
               |    +----+-----+
               |         | transport.ready + !id: received
               |         v
               |    +----------+
               |    |  PLAYING |  alive=true, myCells.length > 0
               |    +----+-----+
               |         | all cells eaten (self_state.cellCount === 0)
               |         v
               |    +----------+
               |    | SPECTATING|  alive=false, watching killer's camera
               |    +----+-----+  (server sends killer's cam_x/cam_y/zoom)
               |         | SPECTATE_DURATION (3000ms) elapsed
               |         v
               |    +----------+
               |    |  DEATH   |  death overlay shown
               |    |  SCREEN  |
               |    +----+-----+
               |         | user clicks "Play Again"
               |         v
               |    +----------+
               |    |  RESET   |  clear state, close transport
               |    +----+-----+
               |         | main() reconnect loop restarts
               |         |
               +---------+
               |
               |    (connection lost at any point)
               |         v
               |    +----------+
               +----| RECONNECT|  retry with backoff (max 10 retries)
                    +----------+
```

### State Variables

| Variable | Type | Controls |
|---|---|---|
| `myId` | `number \| null` | Set on `!id:` receipt. `null` means not yet connected. |
| `alive` | `boolean` | `true` when player has cells, `false` when dead/spectating. |
| `deathTime` | `number` | `performance.now()` timestamp of death. 0 when alive. Used to time spectate duration. |
| `myCells` | `array` | Own predicted cells. Empty when dead. |
| `sessionToken` | `string \| null` | Set on `!id:` receipt. Cleared on "Play Again" (forces fresh connection). |
| `activeTransport` | `WebTransport \| null` | The current WebTransport connection. Closed on "Play Again". |

### State Transitions in Detail

**Lobby -> Connecting:**
```javascript
function startGame() {
  const room = document.getElementById("roomInput").value.trim() || "default";
  myName = document.getElementById("nameInput").value.trim() || "Player";
  document.getElementById("lobby").style.display = "none";
  alive = true;
  peakMass = 0;
  lastMass = 0;
  myCells = [];
  main(room);  // enters the connect + retry loop
}
```

**Playing -> Spectating:**
Detected in `onSnapshot()` when `snap.self_state.cellCount === 0`:
```javascript
if (snap.self_state.cellCount === 0) {
  if (alive) {
    alive = false;
    myCells = [];
    deathTime = performance.now();
  }
  // Camera follows killer (server sends killer's cam position)
}
```

**Spectating -> Death Screen:**
Timed in `onSnapshot()`:
```javascript
if (deathTime > 0 && now - deathTime > SPECTATE_DURATION) {
  showDeath();
  deathTime = 0; // only show once
}
```

**Death Screen -> Reset -> Connecting:**
```javascript
document.getElementById("playAgainBtn").addEventListener("click", () => {
  document.getElementById("death").style.display = "none";
  alive = true;
  peakMass = 0;
  lastMass = 0;
  myCells = [];
  inputBuffer.length = 0;
  lastProcessedTick = 0;
  sessionToken = null;       // force fresh connection (no reconnect)
  interpBuffer.length = 0;
  clockOffset = null;
  if (activeTransport) {
    activeTransport.close();  // triggers main() reconnect loop
    activeTransport = null;
  }
});
```

**Connection Lost -> Reconnecting:**
Handled by `main()`:
```javascript
async function main(roomName) {
  const MAX_RETRIES = 10;
  let retries = 0;
  while (retries < MAX_RETRIES) {
    try {
      await connect(roomName);
    } catch (e) {
      // ...
    } finally {
      if (clientTickHandle) { clearInterval(clientTickHandle); clientTickHandle = null; }
      dgWriter = null; streamWriter = null;
    }
    retries++;
    if (retries < MAX_RETRIES) {
      const delay = Math.min(1000 * retries, 5000);
      showStatus(`Reconnecting in ${Math.round(delay/1000)}s... (${retries}/${MAX_RETRIES})`, false);
      await new Promise(r => setTimeout(r, delay));
    }
  }
  showStatus("Disconnected -- could not reach server", true);
}
```

---

## Phase 1: Project Setup, HTTPS Server, WebTransport Connection

### Goal
Set up the Rust project, generate self-signed certs, serve the HTML page over HTTPS, and establish a WebTransport connection with bidirectional stream.

### Server

**Cargo.toml** as shown above.

**Certificate generation:**
- Use `wtransport::Identity::self_signed()` with SAN entries for the configured host plus `localhost`, `127.0.0.1`, `::1`
- Compute SHA-256 hash of the DER certificate: `hex::encode(Sha256::digest(der_bytes))`
- Write PEM cert and key to temp files (`$TMPDIR/wt-cert.pem`, `$TMPDIR/wt-key.pem`) for the HTTPS server
- Custom `base64_encode()` function for PEM encoding (no base64 crate dependency)

**Custom base64 encoder:**
```rust
fn base64_encode(data: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b = match chunk.len() {
            3 => [chunk[0], chunk[1], chunk[2]],
            2 => [chunk[0], chunk[1], 0],
            _ => [chunk[0], 0, 0],
        };
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(CHARS[(n >> 18 & 63) as usize] as char);
        out.push(CHARS[(n >> 12 & 63) as usize] as char);
        if chunk.len() > 1 { out.push(CHARS[(n >> 6 & 63) as usize] as char); } else { out.push('='); }
        if chunk.len() > 2 { out.push(CHARS[(n & 63) as usize] as char); } else { out.push('='); }
    }
    out
}
```

**PEM generation:**
- Certificate: wrap base64-encoded DER in `-----BEGIN CERTIFICATE-----` / `-----END CERTIFICATE-----`, 76-char line wrapping
- Private key: wrap base64-encoded secret DER in `-----BEGIN PRIVATE KEY-----` / `-----END PRIVATE KEY-----`, 76-char line wrapping

**HTTPS server (axum + axum-server):**
- Serve HTML at `/` via `axum::Router` with `axum::response::Html`
- HTML is embedded at compile time: `include_str!("../index.html")`
- Replace `__CERT_HASH__` placeholder with the hex SHA-256 hash
- Replace `__WT_PORT__` placeholder with the WebTransport port number
- Bind to `0.0.0.0:{HTTP_PORT}` with TLS using the PEM files

**WebTransport endpoint:**
- Use `wtransport::Endpoint::server()` with `ServerConfig::builder().with_bind_default(wt_port).with_identity(identity)`
- Accept loop: for each incoming session, spawn a tokio task for `handle_client()`

**Environment variables:**

| Env var | Default | Description |
|---------|---------|-------------|
| `WT_PORT` | `4433` | WebTransport (QUIC/UDP) port |
| `HTTP_PORT` | `8080` | HTTPS server port |
| `WT_HOST` | `localhost` | Hostname for self-signed cert SAN |

**Global ID counter:**
```rust
static NEXT_ID: AtomicU64 = AtomicU64::new(0);
```

**Crypto provider init (must be first line of main):**
```rust
rustls::crypto::ring::default_provider().install_default().expect("crypto provider");
```

### Client (Phase 1 portion)

**HTML structure and CSS:** Use the **exact** HTML structure and **complete** CSS block documented in the "Complete HTML Structure and CSS" section above. All elements must be present from Phase 1, even if some (like the death screen) are not used until later phases.

**Canvas setup:**
```javascript
const canvas = document.getElementById("canvas");
const ctx = canvas.getContext("2d");

function resize() {
  canvas.width = window.innerWidth;
  canvas.height = window.innerHeight;
}
window.addEventListener("resize", resize);
resize();
```

**Utility functions (define at top of script):**
```javascript
function lerp(a, b, t) { return a + (b - a) * t; }
function clamp(v, lo, hi) { return Math.max(lo, Math.min(hi, v)); }
function massToRadius(m) { return Math.sqrt(m) * RADIUS_FACTOR; }
function hexToBytes(hex) {
  const b = new Uint8Array(hex.length / 2);
  for (let i = 0; i < hex.length; i += 2) b[i/2] = parseInt(hex.substr(i,2),16);
  return b;
}
```

**Connection logic:**
```javascript
const certHashHex = "__CERT_HASH__";
const WT_PORT = __WT_PORT__;
```
- Convert hex cert hash to `Uint8Array` for `serverCertificateHashes`
- Create `WebTransport` with `{serverCertificateHashes: [{algorithm: "sha-256", value: hashBytes.buffer}]}`
- Await `transport.ready`
- Create bidirectional stream, send room join message

**Reconnection with backoff:**
- Max 10 retries
- Delay: `min(1000 * retries, 5000)` ms between attempts
- Show status message during reconnection

### Testing Phase 1
1. Run `cargo run`. The terminal should print: `Cert SHA-256: <64-char hex>`, `Open https://localhost:8080`, and `WebTransport on :4433`.
2. Open `https://localhost:8080` in Chrome. Accept the self-signed certificate warning ("Advanced" -> "Proceed").
3. The lobby screen should appear: light green background (`#f2fbf2`), "Agar.io" title, name input (autofocused), room input (default value "default"), and a green "Play" button.
4. Type a name and click "Play". The lobby should disappear. The browser console should show `WT connecting to: https://localhost:4433/` and then `Connected`.
5. The server terminal should print `Client 0 (<name>) joined room 'default'`.
6. The status bar at the bottom-center should briefly show "Connected" then disappear.

---

## Phase 2: Room System, Session Tokens, Basic Game Loop

### Goal
Implement the room system, player joining with session tokens, the 20Hz tick loop, and basic datagram exchange.

### Constants (all phases)

These are ALL the constants in `src/main.rs`. They must be defined exactly as shown.

```rust
const TICK_MS: u64 = 50;
const MAP_W: f32 = 5000.0;
const MAP_H: f32 = 5000.0;

const START_MASS: f32 = 10.0;
const MAX_CELLS: usize = 16;
const RADIUS_FACTOR: f32 = 5.0;
const BASE_SPEED: f32 = 4.4;
const SPEED_EXPONENT: f32 = -0.15;

const PELLET_COUNT: usize = 1000;
const PELLET_MASS: f32 = 1.0;
const PELLET_RADIUS: f32 = 5.0;

const VIRUS_COUNT: usize = 30;
const VIRUS_MASS: f32 = 100.0;

const EAT_RATIO: f32 = 1.1;
const EAT_OVERLAP: f32 = 0.6;

const MIN_MASS_EJECT: f32 = 35.0;
const EJECT_MASS_COST: f32 = 16.0;
const EJECT_PELLET_MASS: f32 = 13.0;
const EJECT_SPEED: f32 = 10.0;
const EJECT_DECEL_TICKS: u32 = 20;
const EJECT_COOLDOWN_TICKS: u8 = 5;

const MIN_MASS_SPLIT: f32 = 35.0;
const SPLIT_LAUNCH_SPEED: f32 = 16.0;
const SPLIT_LAUNCH_TICKS: u32 = 12;
const MERGE_DELAY_TICKS: u32 = 600;    // 30 seconds
const CURSOR_DISTANCE: f32 = 200.0;

const DECAY_THRESHOLD: f32 = 200.0;
const DECAY_RATE: f32 = 0.0002;

// Snapshot entity type tags
const ENTITY_END: u8 = 0;
const ENTITY_PLAYER_CELL: u8 = 1;   // 19 bytes per entity
const ENTITY_EJECTED: u8 = 4;       // 13 bytes per entity
const ENTITY_VIRUS: u8 = 5;         // 8 bytes per entity
const ENTITY_LEADERBOARD: u8 = 6;   // 6 bytes per entity
const ENTITY_SELF_STATE: u8 = 7;    // 8 bytes per entity
const ENTITY_SERVER_STATS: u8 = 8;  // 12 bytes per entity

const CLIENT_TIMEOUT_TICKS: u32 = 200;
const RECONNECT_GRACE_TICKS: u32 = 600;
const MAX_DGRAMS_PER_SEC: u32 = 60;
const MAX_INPUT_REDUNDANCY: usize = 10;

// Security limits
const MAX_ROOM_NAME_LEN: usize = 32;
const MAX_ROOMS: usize = 100;
const MAX_PLAYER_NAME_LEN: usize = 20;
const MAX_CHAT_MSG_LEN: usize = 200;
const MAX_STREAM_BUFFER: usize = 65536;
const STREAM_MSG_RATE_TICKS: u32 = 4;

// Bots
const MIN_PLAYERS: usize = 20;
const BOT_WANDER_TICKS: u32 = 60;
const BOT_PELLET_RANGE: f32 = 200.0;
const BOT_FLEE_RANGE: f32 = 300.0;
const BOT_CHASE_RANGE: f32 = 250.0;

const BOT_NAMES: &[&str] = &[
    "Munch", "Blob", "NomNom", "Chomper", "Jelly",
    "Dot", "Splat", "Goober", "Nibble", "Morsel",
    "Snack", "Gulp", "Bloop", "Ooze", "Wiggles",
];

// Spatial grid
const GRID_SIZE: f32 = 200.0;
```

### Client Constants

```javascript
const TICK_MS = 50;
const MAP_W = 5000, MAP_H = 5000;
const RADIUS_FACTOR = 5.0;
const GRID_SPACING = 40;
const INPUT_REDUNDANCY = 3;
const INTERP_DELAY_MIN = 50, INTERP_DELAY_MAX = 200;
const CURSOR_DISTANCE = 200;
const EXTRAP_MAX_MS = 150;
const CELL_SMOOTH = 0.25;
const SPECTATE_DURATION = 3000; // ms
const KILL_FEED_MAX = 5, KILL_FEED_DURATION = 4000;
const TOUCH_BTN_R = 40, TOUCH_BTN_MARGIN = 30;
```

### Client State Variables

All client state is declared at the top of the `<script>` block. These are the complete state variables used throughout the client.

```javascript
// --- State ---
let myId = null, myName = "", sessionToken = null;
let alive = true, peakMass = 0, lastMass = 0, deathTime = 0;
let camX = MAP_W / 2, camY = MAP_H / 2, zoom = 1.0;
let targetCamX = camX, targetCamY = camY, targetZoom = 1.0;
let targetDirX = 0, targetDirY = 0;
let actionFlags = 0, ejectHeld = false;
let inputSeq = 0, lastSnapTick = 0;
const recentInputs = []; // [{dirX, dirY, actions}]
let dgWriter = null, clientTickHandle = null;

// Pellet map (from reliable stream)
const pellets = new Map(); // id -> {x, y, color}

// Name cache
const nameCache = new Map(); // player_id -> name

// Interpolation buffer
const interpBuffer = [];
let smoothRtt = 0, lastSnapTime = 0, smoothInterval = TICK_MS, smoothJitter = 0;
let interpDelay = 100, clockOffset = null;
let lastProcessedTick = 0, packetCount = 0, lostPackets = 0;

// Leaderboard (from snapshot)
let leaderboard = []; // [{id, mass}]

// Server stats
let serverStats = {tickUs: 0, players: 0, budgetPct: 0, memKb: 0};

// Kill feed
const killFeed = []; // [{text, color, time}]

// Self-state from snapshot
let selfState = null; // {id, lastInputSeq, cellCount}

// Predicted own cells (with prev positions for inter-tick interpolation)
let myCells = []; // [{x, y, mass, radius, prevX, prevY, color}]
let tickTime = performance.now(); // time of last client tick (for lerp)
const inputBuffer = []; // [{seq, dirX, dirY, mask}]
const inputSendTimes = new Map();

// Smoothed visual state for OTHER players' cells
const cellVisuals = new Map(); // cellId -> {x, y, radius, color, owner, lastSeen, tx, ty, tr}

// Touch input state
let splitBtnPos = null, ejectBtnPos = null;

// Network
let streamWriter = null;
let activeTransport = null;
```

### Entity Type Tags (Must Match Server)

```javascript
const E_END = 0, E_CELL = 1, E_EJECTED = 4, E_VIRUS = 5, E_LEADER = 6, E_SELF = 7, E_STATS = 8;
```

### Data Structures

**Server:**

```rust
static NEXT_CELL_ID: AtomicU64 = AtomicU64::new(0);

struct Cell {
    id: u16,
    x: f32,
    y: f32,
    mass: f32,
    launch_dx: f32,     // direction of launch (split)
    launch_dy: f32,
    launch_ticks: u32,  // remaining launch ticks (decelerating)
    merge_timer: u32,   // ticks until this cell can merge with siblings
}

impl Cell {
    fn new(x: f32, y: f32, mass: f32) -> Self {
        let id = (NEXT_CELL_ID.fetch_add(1, Ordering::Relaxed) & 0xFFFF) as u16;
        Self { id, x, y, mass, launch_dx: 0.0, launch_dy: 0.0, launch_ticks: 0, merge_timer: 0 }
    }
    fn radius(&self) -> f32 { mass_to_radius(self.mass) }
}

struct Player {
    cells: Vec<Cell>,
    target_x: f32,        // normalized direction x (-1..1)
    target_y: f32,        // normalized direction y (-1..1)
    last_input_seq: u32,
    prev_actions: u8,
    name: String,
    color: u8,            // player_id % 12
    eject_cooldown: u8,
    is_bot: bool,
    wander_ticks: u32,
    wander_dx: f32,
    wander_dy: f32,
    ai_cooldown: u8,      // ticks until next AI re-evaluation
}
```

**Player methods:**
- `total_mass()`: sum of all cells' mass
- `center_of_mass()`: mass-weighted average position of all cells. Returns `(MAP_W/2, MAP_H/2)` if total mass < 0.01.
- `zoom()`: `(64.0 / total_mass).min(1.0).powf(0.4).clamp(0.05, 1.0)`
- `viewport_radius()`: `(1200.0 / zoom).max(600.0)` -- half-diagonal of viewport in game units

**Player spawning:**
- Random position: `x = PELLET_RADIUS + rand_f32() * (MAP_W - 2.0 * PELLET_RADIUS)`, same for y
- Single cell with `START_MASS` (10.0)

```rust
static NEXT_PELLET_ID: AtomicU64 = AtomicU64::new(0);

struct Pellet {
    id: u16,
    x: f32,
    y: f32,
    color: u8,    // 0..7
}

struct EjectedMass {
    x: f32,
    y: f32,
    mass: f32,
    vx: f32,
    vy: f32,
    boost_ticks: u32,
    color: u8,
}

struct Virus {
    x: f32,
    y: f32,
    fed_count: u8,
}

struct World {
    players: HashMap<u64, Player>,
    pellets: Vec<Pellet>,
    ejected: Vec<EjectedMass>,
    viruses: Vec<Virus>,
}
```

**World::new()** spawns `PELLET_COUNT` random pellets and `VIRUS_COUNT` random viruses.

**Pellet spawning:** `x = rand_f32() * MAP_W`, `y = rand_f32() * MAP_H`, `color = (rand_f32() * 8.0) as u8`

**Virus spawning:** `x = 100.0 + rand_f32() * (MAP_W - 200.0)`, `y = 100.0 + rand_f32() * (MAP_H - 200.0)`, `fed_count = 0`

**PRNG:** Thread-local xorshift. No external crate.
```rust
fn rand_f32() -> f32 {
    use std::cell::Cell;
    thread_local! {
        static STATE: Cell<u64> = Cell::new(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u64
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

**Helper functions:**
```rust
fn mass_to_radius(mass: f32) -> f32 { mass.sqrt() * RADIUS_FACTOR }
fn speed_for_mass(mass: f32) -> f32 { BASE_SPEED * mass.powf(SPEED_EXPONENT) }
```

**Session system:**
```rust
struct Session {
    id: u64,
    name: String,
    room_name: String,
    disconnected_tick: Option<u32>,
}
type Sessions = Arc<RwLock<HashMap<String, Session>>>;
```
- Token: `hex::encode(&Sha256::digest(format!("{id}:{nanos}").as_bytes())[..16])` (32 hex chars)

**Room system:**
```rust
struct ClientHandle {
    snap_tx: watch::Sender<Vec<u8>>,
    rewind_ticks: f32,
    last_active_tick: u32,
    dgram_count: u32,
    rate_window_tick: u32,
    killed_by: Option<u64>,
}

struct Room {
    name: String,
    world: Mutex<World>,
    clients: Mutex<HashMap<u64, ClientHandle>>,
    event_tx: broadcast::Sender<(u64, String)>,
    tick_count: AtomicU32,
    last_tick_us: AtomicU32,
}
type Rooms = Arc<RwLock<HashMap<String, Arc<Room>>>>;
```

**Locking order:** ALWAYS lock `world` before `clients`. Never reversed.

**Room creation:**
- `get_or_create_room()`: check read lock first, then write lock if needed
- Limit: `MAX_ROOMS` (100)
- Room name: alphanumeric + `-` + `_`, capped at `MAX_ROOM_NAME_LEN` (32)

### Connection Flow

```
Browser                                     Server
  |                                           |
  |-- HTTPS GET / ---------------------------->| serves index.html (cert hash + WT port injected)
  |<- 200 OK (HTML + inline JS) --------------|
  |                                           |
  |-- WebTransport CONNECT -------------------->| QUIC endpoint
  |   serverCertificateHashes: [sha256]        |
  |<- transport.ready -------------------------|
  |                                           |
  |-- bidi stream open ----------------------->|
  |-- "!room:default:PlayerName\n" ----------->| get_or_create_room(), insert Player
  |<- "!id:42:token123abc\n" ------------------|   assign u64 ID + session token
  |<- "!pellets:id:x:y:color;id:x:y:color;...\n" | bulk pellet data
  |<- "!name:0:Bot1\n" (per existing player) --| name cache
  |<- broadcast "!name:42:PlayerName\n" --------| announce to all
  |                                           |
  |== datagrams (20 Hz, bidirectional) ========|
  |== reliable stream (events, chat) ==========|
```

**Reconnection flow:**
- Client sends `!reconnect:<token>\n` instead of `!room:...`
- Server looks up token in sessions, clears `disconnected_tick`
- Creates new `ClientHandle` (new watch channel)
- Merges all surviving cells into one at center of mass (preserves total mass)
- If player was removed during grace period, creates fresh player
- Replies with `!id:<old_id>:<token>\n`

### Tick Loop

Spawned as a tokio task:
```rust
let mut interval = tokio::time::interval(Duration::from_millis(TICK_MS));
loop {
    interval.tick().await;
    let rooms = tick_rooms.read().unwrap();
    for room in rooms.values() {
        let start = std::time::Instant::now();
        tick_room(room);
        let elapsed_us = start.elapsed().as_micros() as u32;
        // EWMA smooth: 90% old + 10% new
        let prev = room.last_tick_us.load(Ordering::Relaxed);
        let smoothed = if prev == 0 { elapsed_us } else { (prev * 9 + elapsed_us) / 10 };
        room.last_tick_us.store(smoothed, Ordering::Relaxed);
        reap_stale_clients(room, &tick_sessions);
    }
}
```

### Per-Client Tasks (4 concurrent)

```
Per connected client:
  +-- dgram_reader  -- receive input datagrams, update World
  +-- dgram_writer  -- watch rx.changed() -> send latest snapshot datagram
  +-- event_forwarder -- broadcast rx -> write to bidi stream (spawned task)
  +-- main task     -- bidi stream read loop (chat + initial join + disconnect cleanup)
```

### Stale Client Reaping

`reap_stale_clients()` runs after each tick:
1. Find clients whose `last_active_tick` is more than `CLIENT_TIMEOUT_TICKS` (200) old
2. Remove their `ClientHandle`
3. Set `disconnected_tick` on their session (starts grace period)
4. After `RECONNECT_GRACE_TICKS` (600 = 30s), remove the player from the world entirely

### Testing Phase 2
1. Run `cargo run` and open `https://localhost:8080`. Click "Play".
2. Open the browser console (F12). You should see `!id:<number>:<token>` printed from stream parsing (add a `console.log` if needed to verify).
3. The server terminal should show the tick loop running (no errors). The `!pellets:` message should be received by the client (1000 pellets in the bulk load).
4. Open a second browser tab to the same URL and join. The server should log a second client joining.
5. Close one tab. The server should log a timeout after 10 seconds, then full removal after 30 seconds.
6. Verify the status bar shows "Connected" briefly after joining.

---

## Phase 3: Single-Cell Movement, Pellets, Eating

### Goal
Implement the core movement model, pellet consumption, and the binary snapshot/input protocol.

### Movement Model (Server)

Each player's cells move independently toward a target point:

1. Compute center of mass `(cx, cy)` of all the player's cells
2. Normalize `(target_x, target_y)` direction vector
3. Target point = `(cx + ndx * CURSOR_DISTANCE, cy + ndy * CURSOR_DISTANCE)`
4. For each cell:
   - If cell is launching (split boost): travel in fixed direction at decelerating speed (handled in Phase 4)
   - Otherwise: move toward target point
   - `dx = target_px - cell.x`, `dy = target_py - cell.y`, `dist = sqrt(dx*dx + dy*dy)`
   - If `dist > 1.0`:
     - `max_speed = speed_for_mass(cell.mass)` = `BASE_SPEED * mass.powf(SPEED_EXPONENT)` = `4.4 * mass^(-0.15)`
     - `speed = max_speed * min(dist / CURSOR_DISTANCE, 1.0)` (proportional to distance, capped at max)
     - `cell.x += (dx / dist) * speed`
     - `cell.y += (dy / dist) * speed`
   - Clamp to map bounds: `cell.x = cell.x.clamp(radius, MAP_W - radius)`

**Client prediction must match this exactly:**
```javascript
function moveCellsToTarget(cells, dirX, dirY) {
  if (cells.length === 0) return;
  let totalMass = 0, cx = 0, cy = 0;
  for (const c of cells) { cx += c.x * c.mass; cy += c.y * c.mass; totalMass += c.mass; }
  if (totalMass < 0.01) return;
  cx /= totalMass; cy /= totalMass;
  const dlen = Math.sqrt(dirX * dirX + dirY * dirY);
  if (dlen < 0.01) return;
  const ndx = dirX / dlen, ndy = dirY / dlen;
  const tx = cx + ndx * CURSOR_DISTANCE, ty = cy + ndy * CURSOR_DISTANCE;
  for (const c of cells) {
    const dx = tx - c.x, dy = ty - c.y;
    const dist = Math.sqrt(dx * dx + dy * dy);
    if (dist > 1) {
      const maxSpd = 4.4 * Math.pow(c.mass, -0.15);
      const spd = maxSpd * Math.min(dist / CURSOR_DISTANCE, 1.0);
      c.x = clamp(c.x + (dx / dist) * spd, c.radius, MAP_W - c.radius);
      c.y = clamp(c.y + (dy / dist) * spd, c.radius, MAP_H - c.radius);
    }
  }
}
```

### Input Protocol (Client -> Server, Datagrams)

```
[u32 latest_seq]           // 4 bytes, monotonically increasing
[u8 count]                 // 1 byte, number of redundant inputs (1..INPUT_REDUNDANCY)
[u32 last_snap_ack]        // 4 bytes, tick of last received snapshot
Per input (3 bytes each, count entries, newest last):
  [i8 dir_x]              // signed byte -127..127 (targetDirX * 127)
  [i8 dir_y]              // signed byte -127..127 (targetDirY * 127)
  [u8 actions]             // bit 0: split (edge-triggered), bit 1: eject (level-triggered)
```

Total: `9 + count * 3` bytes. With `INPUT_REDUNDANCY = 3`: max 18 bytes.

**Client packing:**
```javascript
const actions = (actionFlags & 1) | (ejectHeld ? 2 : 0);
actionFlags &= ~1; // clear edge-triggered split after packing

const dirX = Math.round(clamp(targetDirX * 127, -127, 127));
const dirY = Math.round(clamp(targetDirY * 127, -127, 127));

recentInputs.push({dirX, dirY, actions});
while (recentInputs.length > INPUT_REDUNDANCY) recentInputs.shift();
const count = recentInputs.length;

const data = new Uint8Array(9 + count * 3);
const view = new DataView(data.buffer);
view.setUint32(0, inputSeq, true);
data[4] = count;
view.setUint32(5, lastSnapTick, true);
for (let i = 0; i < count; i++) {
  const inp = recentInputs[i];
  data[9 + i * 3] = inp.dirX & 0xFF;
  data[9 + i * 3 + 1] = inp.dirY & 0xFF;
  data[9 + i * 3 + 2] = inp.actions;
}
```

**Server parsing (dgram_reader):**
- Parse `latest_seq` (u32 LE), `count` (u8, capped at `MAX_INPUT_REDUNDANCY=10`), `last_snap_ack` (u32 LE)
- Use the LAST input in the redundancy buffer (index `count-1`): `dir_x = dgram[last_idx] as i8`, etc.
- Denormalize: `player.target_x = dir_x as f32 / 127.0`
- Set `player.prev_actions = actions`, `player.last_input_seq = latest_seq`
- Rate limiting: per-client `dgram_count` counter, reset every 20 ticks (1s). Drop if > `MAX_DGRAMS_PER_SEC` (60).
- RTT estimation: `rewind_ticks = rewind_ticks * 0.85 + raw * 0.15` where `raw = current_tick - last_snap_ack` (capped at 20.0)

### Snapshot Protocol (Server -> Client, Datagrams)

**Header (16 bytes):**
```
[u32 tick]       // server tick counter
[f32 cam_x]      // server-computed camera X for this client
[f32 cam_y]      // server-computed camera Y
[f32 zoom]       // server-computed zoom level
```

**Entity blocks (repeated):**
```
[u8 entity_type]     // type tag
[u16 count]          // number of entities in this block
[u8 per_entity_size] // bytes per entity
... count * per_entity_size bytes of entity data ...
```

**Entity type 1 -- Player cells (19 bytes each):**
```
[u16 owner_id]   // player ID truncated to u16
[u16 cell_id]    // unique cell ID
[f32 x]
[f32 y]
[f32 radius]     // mass_to_radius(cell.mass)
[u8 color]       // player color index
```

**Entity type 4 -- Ejected mass (13 bytes each):**
```
[f32 x]
[f32 y]
[f32 radius]     // mass_to_radius(mass)
[u8 color]       // matches ejecting player's color
```

**Entity type 5 -- Viruses (8 bytes each):**
```
[f32 x]
[f32 y]
```

**Entity type 6 -- Leaderboard (6 bytes each):**
```
[u16 player_id]
[f32 total_mass]
```

**Entity type 7 -- Self-state (8 bytes, exactly 1 entry):**
```
[u16 player_id]
[u32 last_input_seq]
[u16 cell_count]     // 0 means player is dead
```

**Entity type 8 -- Server stats (12 bytes, exactly 1 entry):**
```
[u32 tick_us]        // smoothed tick duration in microseconds
[u16 player_count]
[u16 budget_bps]     // tick budget usage in basis points (0.01%)
[u32 mem_kb]         // process RSS in KB (Linux only, 0 on other platforms)
```
Budget calculation: `((tick_us as u64 * 10000) / 50000).min(65535) as u16`

**End marker:** `[u8 0]`

**Pellets are NOT in datagrams.** They use the reliable bidi stream (see Pellet Protocol below).

**Visibility filtering:**
- Camera position = player's center of mass (or killer's if dead/spectating)
- `viewport_radius = (1200.0 / zoom).max(600.0)`
- Only include entities within `viewport_radius` of camera
- **Occlusion culling for ejected mass:** skip ejected mass that is behind the client's own large cells (radius > 30). An entity at `(x,y)` with radius `r` is occluded if any own cell at `(cx,cy)` with radius `cr` satisfies: `dx*dx + dy*dy < (cr - r)^2` AND `cr > r * 2.0`

### Pellet Protocol (Reliable Bidi Stream)

Pellets are delta-encoded on the reliable stream, NOT in datagrams:

**On join (bulk load):**
```
!pellets:id:x:y:color;id:x:y:color;...\n
```
- `id` = u16, `x` and `y` = truncated to integer (`.0`), `color` = 0..7
- Client stores in `Map<id, {x, y, color}>`

**Runtime events (broadcast via event channel):**
```
!pellet:spawn:id:x:y:color\n    -- new pellet appeared (respawned)
!pellet:eat:id\n                 -- pellet was consumed
```
- `x`, `y` sent as integers (cast to `i32`)

### Pellet Consumption (Server)

In `tick_room()`:
```rust
for player in players.values_mut() {
    for cell in &mut player.cells {
        let r = cell.radius();
        for pellet in pellets.iter() {
            let dx = cell.x - pellet.x;
            let dy = cell.y - pellet.y;
            if dx * dx + dy * dy < (r + PELLET_RADIUS) * (r + PELLET_RADIUS) {
                cell.mass += PELLET_MASS;
                eaten_pellet_ids.push(pellet.id);
            }
        }
    }
}
```
- Broadcast `!pellet:eat:{id}` for each eaten pellet
- Respawn pellets to maintain `PELLET_COUNT`: broadcast `!pellet:spawn:{id}:{x}:{y}:{color}`

### Client-Side Prediction

**Input buffer:**
```javascript
const inputBuffer = []; // [{seq, dirX, dirY, mask}]
```

**On each client tick (20Hz):**
1. Save previous display position for inter-tick lerp: `c.prevX = lerp(c.prevX, c.x, t0)`
2. Call `moveCellsToTarget(myCells, targetDirX, targetDirY)`
3. Push to `inputBuffer`

**On snapshot receipt (reconciliation):**
1. Extract own cells from snapshot (where `owner === myId`)
2. Rebuild `myCells` from server state (x, y, mass, radius from snapshot)
3. Discard confirmed inputs: `while (inputBuffer[0].seq <= confirmed) inputBuffer.shift()`
4. Replay unconfirmed inputs: `for (inp of inputBuffer) moveCellsToTarget(myCells, inp.dirX, inp.dirY)`
5. Preserve old display positions as `prevX/prevY` for smooth lerp transition

### Testing Phase 3
1. Join the game. Your cell should appear at a random position on the 5000x5000 map. It starts at mass 10 (radius = sqrt(10) * 5 = ~15.8 pixels in game units).
2. Move your mouse away from the center of the screen. Your cell should move toward the cursor direction. Movement speed should be approximately 4.4 * 10^(-0.15) = ~3.1 units per tick at starting mass.
3. Move into a colored pellet dot. The pellet should disappear from both the canvas and the minimap. Your cell radius should visibly increase (by 1 mass = ~0.15px radius increase per pellet at starting size, more visible when small).
4. The "Score:" text at bottom-center should increment as you eat pellets.
5. After eating a pellet, a new pellet should spawn elsewhere on the map within the same tick (the total always stays at 1000).
6. Open a second tab and join. Both cells should be visible to each other. The other player's cell should move smoothly (exponential smoothing, not jittery).

---

## Phase 4: Multi-Cell: Splitting, Merging, Push-Apart

### Goal
Implement cell splitting, merge timers, same-player push-apart physics, and merge logic.

### Splitting (Edge-Triggered, Bit 0)

When `actions & 1 != 0`:
1. Collect splittable cell indices (mass >= `MIN_MASS_SPLIT` = 35.0)
2. Sort by mass descending (largest cells split first)
3. For each, if `current_count + added < MAX_CELLS` (16):
   - Halve the original cell's mass
   - Create new cell at same position with half mass
   - Set `new_cell.launch_dx = dir_x`, `new_cell.launch_dy = dir_y` (normalized target direction)
   - Set `new_cell.launch_ticks = SPLIT_LAUNCH_TICKS` (12)
   - Set `new_cell.merge_timer = MERGE_DELAY_TICKS` (600 = 30s)
4. Add all new cells to the player

**After processing:** Clear edge-triggered split flag: `player.prev_actions &= !1u8`
This prevents cascading splits for bots whose AI only runs every 5 ticks.

### Launch Mechanics

During movement, if `cell.launch_ticks > 0`:
```rust
let frac = cell.launch_ticks as f32 / SPLIT_LAUNCH_TICKS as f32;
cell.x += cell.launch_dx * SPLIT_LAUNCH_SPEED * frac;
cell.y += cell.launch_dy * SPLIT_LAUNCH_SPEED * frac;
cell.launch_ticks -= 1;
```
- Speed decelerates linearly from `SPLIT_LAUNCH_SPEED` (16.0) to 0 over 12 ticks
- Cell ignores normal movement input during launch
- Clamped to map bounds after launch step

### Push-Apart (Same-Player Cells)

After movement, for each pair of same-player cells:
- **Skip** if either cell is still launching (`launch_ticks > 0`)
- **Skip** if both cells' merge timers are expired (both == 0) -- they will merge instead
- If overlapping (`dist < ri + rj`):
  - `overlap = (ri + rj) - dist`
  - `push = overlap * 0.4`
  - If coincident (`dist < 0.01`): use deterministic axis based on cell ID: `angle = (cell_i.id.wrapping_mul(7) as f32) * 0.01`, push along `(cos(angle), sin(angle))`
  - Otherwise: push along `(dx/dist, dy/dist)` -- each cell moves `push` units in opposite directions
- Re-clamp all cells to map bounds after all push operations

### Merging

After push-apart, for each pair of same-player cells:
- Skip if either has mass < 0.1 (already merged)
- Skip if either has `merge_timer > 0`
- If overlapping (`dist_sq < (ri + rj)^2`):
  - Absorb: `cell_i.mass += cell_j.mass`, `cell_j.mass = 0.0`
- After all merges: `player.cells.retain(|c| c.mass > 0.1)`

**Merge timer decrement:** Each cell's `merge_timer` is decremented by 1 each tick (during movement step).

### Testing Phase 4
1. Eat pellets until your mass is at least 35 (score shows 35+). Press Space. You should see your cell split into two halves. The new half should launch forward in the direction of your cursor, decelerating over ~0.6 seconds (12 ticks).
2. After the launch, both cells should move independently toward your cursor. They should maintain visible separation (push-apart physics prevents them from overlapping while merge timer is active).
3. Try pressing Space again while both cells are above mass 35. You should get 4 cells (each original splits again). Continue splitting -- you can have up to 16 cells maximum.
4. With a cell below mass 35, pressing Space should do nothing (no split occurs).
5. Wait 30 seconds with split cells while keeping them close together. When the merge timer expires and cells overlap, they should merge back into one cell. The merged cell should have the combined mass of both cells.
6. During the launch phase, the launched cell should ignore your cursor direction and travel in a straight line. After launch completes, it should resume following your cursor.

---

## Phase 5: Ejecting Mass, Viruses

### Goal
Implement mass ejection, ejected mass consumption, virus popping, and virus feeding.

### Ejecting Mass (Level-Triggered, Bit 1)

When `actions & 2 != 0` AND `player.eject_cooldown == 0`:
1. Find largest cell with mass >= `MIN_MASS_EJECT` (35.0)
2. Deduct `EJECT_MASS_COST` (16.0) from cell
3. Spawn `EjectedMass`:
   - Position: cell center + direction * (cell_radius + 5.0)
   - Mass: `EJECT_PELLET_MASS` (13.0)
   - Velocity: direction * `EJECT_SPEED` (10.0)
   - `boost_ticks`: `EJECT_DECEL_TICKS` (20)
   - Color: player's color index
4. Set `player.eject_cooldown = EJECT_COOLDOWN_TICKS` (5)

Cooldown decremented once per tick: `player.eject_cooldown = player.eject_cooldown.saturating_sub(1)`

### Ejected Mass Movement

```rust
for ej in ejected.iter_mut() {
    if ej.boost_ticks > 0 {
        let frac = ej.boost_ticks as f32 / EJECT_DECEL_TICKS as f32;
        ej.x += ej.vx * frac;
        ej.y += ej.vy * frac;
        ej.boost_ticks -= 1;
        ej.x = ej.x.clamp(0.0, MAP_W);
        ej.y = ej.y.clamp(0.0, MAP_H);
    }
}
```
Once `boost_ticks == 0`, ejected mass is static and consumable.

### Ejected Mass Consumption

For each player cell, check all ejected mass:
- Skip if `ej.boost_ticks > 0` (still moving)
- If cell radius > ejected radius * `EAT_RATIO` (1.1) AND distance < `(r + er)`:
  - Absorb mass, remove ejected

### Virus Interaction

**Virus feeding (ejected mass -> virus):**
- Only check ejected mass with `boost_ticks > 0` (still moving)
- If distance between ejected and virus < `(virus_r + ejected_r)`:
  - Increment `virus.fed_count`
  - Remove the ejected mass
  - If `fed_count >= 7`:
    - Reset `fed_count = 0`
    - Spawn new virus in the direction the ejected mass was traveling
    - New virus position: `(virus.x + dir.x * 100.0, virus.y + dir.y * 100.0)`, clamped to `(50.0 .. MAP_W-50.0)`

**Virus popping (large cell -> virus):**
- For each player cell with `radius > virus_radius`:
  - If cell overlaps virus (`dist_sq < (r + virus_r)^2`):
    - Pop: find the player's largest cell
    - `fragment_count = min(MAX_CELLS - current_count, 8)`
    - `frag_mass = largest_cell.mass / (fragment_count + 1)`
    - Set largest cell's mass to `frag_mass`
    - Create `fragment_count` new cells at same position
    - Each fragment gets evenly-spaced angle: `angle = (i / fragment_count) * TAU`
    - `launch_dx = cos(angle)`, `launch_dy = sin(angle)`
    - `launch_ticks = SPLIT_LAUNCH_TICKS`, `merge_timer = MERGE_DELAY_TICKS`
    - Remove the virus

**Virus radius:** `mass_to_radius(VIRUS_MASS)` = `sqrt(100) * 5.0` = 50.0

**Virus respawning:** `while viruses.len() < VIRUS_COUNT { viruses.push(random_virus()); }`

### Testing Phase 5
1. Eat pellets until your mass is at least 35. Press and hold W. A colored blob (13 mass, matching your cell color) should eject in the direction of your cursor. Your score should drop by 16 (the cost is 16, the blob is 13 -- 3 mass is lost).
2. The ejected blob should decelerate and stop after ~1 second (20 ticks). It should render at 80% opacity.
3. Release W and re-hold it. Ejection has a cooldown of 5 ticks (250ms) between each blob. You should see blobs fire at ~4 per second, not every tick.
4. Grow larger (mass > ~57, radius > ~37.8 which exceeds ejected blob radius * 1.1). Move over a stopped ejected blob -- your cell should absorb it and grow.
5. Find a green spiky virus (they look like green circles with 20 spikes). Eject 7 blobs into it from the same direction. After the 7th blob, a new virus should spawn in the direction you were ejecting.
6. Grow until your cell radius exceeds the virus radius (~50 game units, mass ~100). Move your cell into a virus. Your largest cell should explode into up to 9 fragments (1 original + up to 8 new), all launched outward in evenly-spaced angles. All fragments get 30-second merge timers.

---

## Phase 6: Player Eating, Kill Events, Death

### Goal
Implement cross-player eating, death handling, kill feed, death screen with spectating.

### Spatial Grid

```rust
struct SpatialGrid {
    cells: HashMap<(i32, i32), Vec<(u64, usize)>>, // (player_id, cell_index)
}
```
- `GRID_SIZE = 200.0` (25x25 grid on 5000x5000 map)
- `key(x, y)`: `((x / GRID_SIZE) as i32, (y / GRID_SIZE) as i32)`
- `nearby(x, y)`: returns all entries in the 3x3 neighborhood around the key

Built fresh each tick from all player cells.

### Player Eating Logic

For each player cell, check `grid.nearby()`:
- Skip same-player cells
- If `attacker_radius > victim_radius * EAT_RATIO` (1.1):
  - If `distance < attacker_radius - victim_radius * EAT_OVERLAP` (0.6):
    - Record eat event: `(eater_pid, eater_ci, victim_pid, victim_ci)`

**Applying eat events:**
1. Deduplicate (a cell can only be eaten once)
2. Transfer mass: `eater_cell.mass += victim_cell.mass`
3. Mark eaten cells for removal
4. If victim player has no cells left: collect kill feed entry

**Kill feed broadcast:** `!event:eat:{eater_name}:{victim_name}`

**Spectating after death:**
- Set `client.killed_by = Some(killer_id)` on the victim's `ClientHandle`
- Server continues building snapshots for dead clients using the killer's camera position
- Client shows game over screen after `SPECTATE_DURATION` (3000ms)

**Dead player removal:**
- Remove from `world.players`
- Client detects death via `self_state.cellCount === 0`

**Leave events:** `!event:leave:{name}` (when grace period expires)

### Reliable Stream Message Format (Complete)

**Server -> Client:**
```
!id:<player_id>:<session_token>\n
!pellets:id:x:y:color;id:x:y:color;...\n
!pellet:spawn:<id>:<x>:<y>:<color>\n
!pellet:eat:<id>\n
!name:<player_id>:<name>\n
!event:eat:<eater_name>:<victim_name>\n
!event:leave:<player_name>\n
!error:room_full\n
!error:server_full\n
!error:invalid_token\n
<player_name>: <chat message>\n
```

**Client -> Server:**
```
!room:<room_name>:<player_name>\n
!reconnect:<token>\n
<chat message>\n
```

**Event channel:** `broadcast::Sender<(u64, String)>` with capacity 256.
- `sender_id = u64::MAX` for system messages (pellets, kills, names, leaves)
- `sender_id = player_id` for chat
- Event forwarder skips messages where `sender_id == own_id` (don't echo back)

### Client Kill Feed

```javascript
const killFeed = []; // [{text, color, time}]
const KILL_FEED_MAX = 5, KILL_FEED_DURATION = 4000;
```

- `!event:eat:` -> `"{eater} ate {victim}"`, yellow if involves local player, white otherwise
- `!event:leave:` -> `"{name} left"` in gray
- Rendered top-left, semi-transparent background per entry
- Fade out over last 1000ms of duration

### Play Again Flow

On "Play Again" click:
1. Reset all client state (peakMass, myCells, inputBuffer, interpBuffer, clockOffset)
2. Clear `sessionToken`
3. Close active WebTransport connection
4. The `main()` reconnect loop restarts with a fresh connection

### Testing Phase 6
1. Open two browser tabs and join the same room. Grow one cell significantly larger than the other (at least 1.1x the victim's radius).
2. Move the larger cell to overlap the smaller one (the attacker must overlap past 60% of the victim's radius: `distance < attacker_radius - victim_radius * 0.6`). The smaller cell should be consumed.
3. The victim's score should be added to the attacker's mass. The attacker's cell should visibly grow.
4. In the top-left corner of both screens, a kill feed entry should appear: "{attacker_name} ate {victim_name}". On the victim's screen, the text should be yellow if the victim is the local player.
5. On the victim's screen: the camera should follow the killer's perspective for 3 seconds (spectating). During this time, the victim sees the game world from the killer's viewpoint.
6. After 3 seconds, the death screen overlay should appear with dark semi-transparent background, "Game Over" title, final score, peak mass, and a green "Play Again" button.
7. Click "Play Again". The death overlay should disappear, and after a brief reconnection, a new cell should spawn at a random position with starting mass.
8. Verify that after "Play Again", the old session token is cleared (fresh connection, not reconnect).

---

## Phase 7: Bot AI

### Goal
Implement server-side AI bots to fill rooms to `MIN_PLAYERS` (20).

### Bot Lifecycle

In `tick_room()`, after all physics:

**Spawn bots:**
```rust
while total + (players.len() - total) < MIN_PLAYERS && players.len() < MIN_PLAYERS {
    let bot_id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let name_idx = bot_id as usize % BOT_NAMES.len();
    let color = (bot_id % 12) as u8;
    let mut bot = Player::new(BOT_NAMES[name_idx].to_string(), color);
    bot.is_bot = true;
    bot.wander_dx = angle.cos();   // random initial direction
    bot.wander_dy = angle.sin();
    bot.wander_ticks = (rand_f32() * BOT_WANDER_TICKS as f32) as u32 + 20;
    // Broadcast name
    room.event_tx.send((u64::MAX, format!("!name:{bot_id}:{}", BOT_NAMES[name_idx])));
    players.insert(bot_id, bot);
}
```

**Remove excess bots:** When total players > `MIN_PLAYERS` and bots exist, remove the smallest bot:
```rust
if total > MIN_PLAYERS && bot_count > 0 {
    let remove_id = players.iter()
        .filter(|(_, p)| p.is_bot)
        .min_by(|(_, a), (_, b)| a.total_mass().partial_cmp(&b.total_mass()).unwrap())
        .map(|(&id, _)| id);
    // remove + broadcast !event:leave
}
```

**Key:** Bots do NOT have `ClientHandle`s. No snapshots are built for them. They exist only in the `World`.

### Bot AI (Per Tick)

**AI cooldown:** Bot only re-evaluates every 5 ticks (250ms):
```rust
bot.ai_cooldown = bot.ai_cooldown.saturating_sub(1);
if bot.ai_cooldown > 0 { continue; }
bot.ai_cooldown = 5;
```
Between evaluations, the bot continues moving in the last-set direction.

**Pre-compute:**
- `other_cells`: all cells from all players `(pid, x, y, radius, is_bot)`
- `pellet_positions`: all pellet `(x, y)` positions
- `(bx, by)` = bot's center of mass
- `br` = bot's largest cell radius

**Priority 1: Flee** from larger nearby cells
```rust
for &(pid, cx, cy, cr, _) in &other_cells {
    if pid == bot_id { continue; }
    let dist = distance(bx, by, cx, cy);
    if dist < BOT_FLEE_RANGE && cr > br * 1.2 {
        flee_dx -= dx / dist.max(1.0);  // accumulate flee vector
        flee_dy -= dy / dist.max(1.0);
        flee = true;
    }
}
// Normalize and set as direction
```

**Priority 2: Chase** smaller player cells (non-bot targets only)
```rust
for &(pid, cx, cy, cr, is_bot_target) in &other_cells {
    if pid == bot_id || is_bot_target { continue; }  // skip self and other bots
    if dist < best_dist && br > cr * EAT_RATIO {
        best_dist = dist;
        chase_target = Some((dx, dy, dist));
    }
}
```
- If chasing and within `SPLIT_LAUNCH_SPEED * SPLIT_LAUNCH_TICKS * 2.0` distance: 5% chance to split (`rand_f32() < 0.05`, set `action |= 1`)

**Priority 3: Seek** nearest pellet within `BOT_PELLET_RANGE` (200.0)

**Priority 4: Wander** -- random direction, hold for `wander_ticks`:
```rust
if bot.wander_ticks == 0 {
    let angle = rand_f32() * TAU;
    bot.wander_dx = angle.cos();
    bot.wander_dy = angle.sin();
    bot.wander_ticks = (rand_f32() * BOT_WANDER_TICKS as f32) as u32 + 20;
}
bot.target_x = bot.wander_dx;
bot.target_y = bot.wander_dy;
```

`wander_ticks` decremented by 5 each AI evaluation (not 1).

**Edge-triggered action clearing:**
After setting `bot.prev_actions = action`, the split flag is cleared by the same `player.prev_actions &= !1u8` that runs for all players after input processing.

### Bot Names (15 names, cycled by bot_id)

```
"Munch", "Blob", "NomNom", "Chomper", "Jelly",
"Dot", "Splat", "Goober", "Nibble", "Morsel",
"Snack", "Gulp", "Bloop", "Ooze", "Wiggles"
```

### Testing Phase 7
1. Start the server and join a room. You should see 19 bots already present (MIN_PLAYERS = 20, you are player 20). Their names cycle through the 15 bot names: "Munch", "Blob", "NomNom", etc. They appear on the leaderboard.
2. Watch the bots for 10-20 seconds. They should be moving purposefully -- seeking nearby pellets, not standing still. Their movement should change direction every ~3 seconds (60 wander ticks, AI re-evaluates every 5 ticks).
3. Grow larger than a bot. The bot should flee from you when you get within 300 game units (BOT_FLEE_RANGE). Its direction should be away from you.
4. Grow a small cell near a larger bot. The bot should chase your smaller cell when within 250 game units (BOT_CHASE_RANGE), but only chase human players (bots don't chase other bots).
5. Watch a bot that is chasing a smaller player. There is a 5% chance per AI evaluation that the bot will split while chasing if within split-launch range.
6. Open a second browser tab and join. The total should now be 21 -- the server should remove the smallest bot, bringing total back to 20. Verify the kill feed shows "{bot_name} left".

---

## Phase 8: Client Polish (Interpolation, Prediction, HUD, Touch, Camera)

### Goal
Implement all client rendering, interpolation, camera system, HUD elements, touch input, and visual polish.

### Color Palettes

```javascript
const CELL_COLORS = [
  "#ff1a1a","#33ff33","#3333ff","#ffff33",
  "#ff33ff","#33ffff","#ff8800","#ff3388",
  "#88ff33","#3388ff","#ff5533","#8833ff"
];  // 12 colors, assigned by player color index

const PELLET_COLORS = [
  "#ff0000","#ff7700","#ffff00","#00ff00",
  "#00ffff","#0077ff","#ff00ff","#ff0077"
];  // 8 colors
```

### Complete Drawing Functions Reference

This section documents every drawing function in the client. Implement them exactly as shown.

**Helper: `darkenColor(hex, factor)`**
Darkens a hex color by a multiplication factor (0.7 = 70% brightness). Used for cell outlines.
```javascript
function darkenColor(hex, factor) {
  const r = parseInt(hex.slice(1,3), 16);
  const g = parseInt(hex.slice(3,5), 16);
  const b = parseInt(hex.slice(5,7), 16);
  return `rgb(${(r*factor)|0},${(g*factor)|0},${(b*factor)|0})`;
}
```

**Helper: `massToRadius(m)`**
```javascript
function massToRadius(m) { return Math.sqrt(m) * RADIUS_FACTOR; }
```

**`drawGrid()`** -- Screen-space grid (not using canvas transform). Uses manual coordinate conversion for sharp pixel-aligned lines.
```javascript
function drawGrid() {
  ctx.strokeStyle = "#c8c8c8";
  ctx.lineWidth = 1;
  ctx.beginPath();
  const left = camX - canvas.width / 2 / zoom;
  const right = camX + canvas.width / 2 / zoom;
  const top_ = camY - canvas.height / 2 / zoom;
  const bottom = camY + canvas.height / 2 / zoom;
  const startX = Math.floor(left / GRID_SPACING) * GRID_SPACING;
  const startY = Math.floor(top_ / GRID_SPACING) * GRID_SPACING;
  for (let x = startX; x <= right; x += GRID_SPACING) {
    const sx = ((x - camX) * zoom + canvas.width / 2) | 0;
    ctx.moveTo(sx + 0.5, 0);
    ctx.lineTo(sx + 0.5, canvas.height);
  }
  for (let y = startY; y <= bottom; y += GRID_SPACING) {
    const sy = ((y - camY) * zoom + canvas.height / 2) | 0;
    ctx.moveTo(0, sy + 0.5);
    ctx.lineTo(canvas.width, sy + 0.5);
  }
  ctx.stroke();
}
```
Key details: `| 0` truncates to integer for pixel-sharp lines. `+ 0.5` centers on the pixel (canvas lines straddle pixel boundaries).

**`drawMapBorder()`** -- Uses its own canvas transform (save/restore) separate from the main world transform.
```javascript
function drawMapBorder() {
  ctx.save();
  ctx.translate(canvas.width / 2, canvas.height / 2);
  ctx.scale(zoom, zoom);
  ctx.translate(-camX, -camY);
  ctx.strokeStyle = "#333333";
  ctx.lineWidth = 8;
  ctx.strokeRect(0, 0, MAP_W, MAP_H);
  ctx.restore();
}
```

**`drawPellets()`** -- Rendered in screen space (manual transform, NOT using canvas transform). This is a performance optimization since there are 1000 pellets.
```javascript
function drawPellets() {
  for (const [, p] of pellets) {
    const sx = (p.x - camX) * zoom + canvas.width / 2;
    const sy = (p.y - camY) * zoom + canvas.height / 2;
    const sr = 5 * zoom;
    if (sr < 0.5) continue;  // too small to see
    if (sx + sr < 0 || sx - sr > canvas.width || sy + sr < 0 || sy - sr > canvas.height) continue;  // off-screen
    ctx.beginPath();
    ctx.arc(sx, sy, Math.max(sr, 1), 0, Math.PI * 2);
    ctx.fillStyle = PELLET_COLORS[p.color % PELLET_COLORS.length];
    ctx.fill();
  }
}
```
Key details: Pellets have a fixed screen radius of `5 * zoom` (not based on mass). The off-screen culling check is essential for performance.

**`drawCell(x, y, radius, colorIdx, name, showName)`** -- Renders a player cell with fill, darkened outline, and optional name.
```javascript
function drawCell(x, y, radius, colorIdx, name, showName) {
  const color = CELL_COLORS[colorIdx % CELL_COLORS.length];
  ctx.beginPath();
  ctx.arc(x, y, radius, 0, Math.PI * 2);
  ctx.fillStyle = color;
  ctx.fill();
  ctx.strokeStyle = darkenColor(color, 0.7);
  ctx.lineWidth = Math.max(3, radius * 0.06);
  ctx.stroke();
  if (showName && name) {
    const screenRadius = radius * zoom;
    if (screenRadius > 20) {
      const fontSize = Math.max(12, radius * 0.4);
      ctx.font = `bold ${fontSize}px sans-serif`;
      ctx.textAlign = "center";
      ctx.textBaseline = "middle";
      ctx.lineWidth = 3;
      ctx.strokeStyle = "#000";
      ctx.strokeText(name, x, y);
      ctx.fillStyle = "#fff";
      ctx.fillText(name, x, y);
    }
  }
}
```
Key details: Outline lineWidth scales with radius (0.06x), minimum 3px. Name text uses black stroke + white fill for readability. Name only shows if `screenRadius > 20`.

**`drawVirus(x, y)`** -- Spiky green polygon with 20 spikes, semi-transparent.
```javascript
function drawVirus(x, y) {
  const SPIKES = 20;
  const baseR = massToRadius(100);  // sqrt(100) * 5 = 50 game units
  ctx.globalAlpha = 0.6;
  ctx.fillStyle = "#33ff33";
  ctx.strokeStyle = "#20cc20";
  ctx.lineWidth = 3;
  ctx.beginPath();
  for (let i = 0; i <= SPIKES * 2; i++) {
    const angle = (i / (SPIKES * 2)) * Math.PI * 2;
    const r = (i % 2 === 0) ? baseR * 1.15 : baseR * 0.85;
    const px = x + Math.cos(angle) * r;
    const py = y + Math.sin(angle) * r;
    if (i === 0) ctx.moveTo(px, py); else ctx.lineTo(px, py);
  }
  ctx.closePath();
  ctx.fill();
  ctx.stroke();
  ctx.globalAlpha = 1.0;
}
```
Key details: 40 vertices (20 spikes * 2), alternating between outer (1.15x) and inner (0.85x) radius. `globalAlpha` must be restored to 1.0 after drawing.

**`drawLeaderboard()`** -- Top-right corner scoreboard.
```javascript
function drawLeaderboard() {
  const x = canvas.width - 210, y = 10, w = 200;
  const rowH = 22, headerH = 30;
  const inTop10 = leaderboard.some(e => e.id === myId);
  let myRank = -1;
  let displayList = [...leaderboard];
  if (!inTop10 && myId !== null && alive && lastMass > 0) {
    myRank = leaderboard.filter(e => e.mass > lastMass).length + 1;
    if (displayList.length >= 10) {
      displayList[9] = {id: myId, mass: lastMass, rank: myRank};
    } else {
      displayList.push({id: myId, mass: lastMass, rank: myRank});
    }
  }
  const h = headerH + displayList.length * rowH + 8;
  ctx.fillStyle = "rgba(0,0,0,0.4)";
  ctx.beginPath();
  ctx.roundRect(x, y, w, h, 4);
  ctx.fill();
  ctx.fillStyle = "#fff";
  ctx.font = "bold 14px sans-serif";
  ctx.textAlign = "center";
  ctx.fillText("Leaderboard", x + w / 2, y + 20);
  ctx.font = "13px sans-serif";
  ctx.textAlign = "left";
  for (let i = 0; i < displayList.length; i++) {
    const entry = displayList[i];
    const ey = y + headerH + i * rowH;
    const rank = entry.rank || (i + 1);
    const isSelf = entry.id === myId;
    if (isSelf) {
      ctx.fillStyle = "rgba(255,255,255,0.2)";
      ctx.fillRect(x + 4, ey, w - 8, rowH);
    }
    ctx.fillStyle = isSelf ? "#ffff44" : "#fff";
    const name = nameCache.get(entry.id) || `Player ${entry.id}`;
    ctx.fillText(`${rank}. ${name}`, x + 12, ey + 16);
  }
}
```
Key details: If the local player is not in the top 10, their computed rank replaces the 10th entry. Own entry has a white semi-transparent row highlight and yellow text.

**`drawMinimap()`** -- Bottom-right minimap.
```javascript
function drawMinimap() {
  const size = 150;
  const mx = canvas.width - size - 10;
  const my = canvas.height - size - 10;
  const scale = size / Math.max(MAP_W, MAP_H);
  ctx.fillStyle = "rgba(0,0,0,0.3)";
  ctx.fillRect(mx, my, size, size);
  ctx.strokeStyle = "rgba(255,255,255,0.4)";
  ctx.lineWidth = 1;
  ctx.strokeRect(mx, my, size, size);
  ctx.strokeStyle = "#fff";
  ctx.strokeRect(mx, my, MAP_W * scale, MAP_H * scale);
  if (myCells.length > 0) {
    let totalMass = 0, cx = 0, cy = 0;
    for (const c of myCells) { cx += c.x * c.mass; cy += c.y * c.mass; totalMass += c.mass; }
    cx /= totalMass; cy /= totalMass;
    const dotSize = clamp(totalMass / 100, 3, 10);
    ctx.beginPath();
    ctx.arc(mx + cx * scale, my + cy * scale, dotSize, 0, Math.PI * 2);
    ctx.fillStyle = myCells[0] ? CELL_COLORS[myCells[0].color % CELL_COLORS.length] : "#fff";
    ctx.fill();
  }
}
```

**`drawKillFeed()`** -- Top-left kill event log.
```javascript
function drawKillFeed() {
  const now = performance.now();
  while (killFeed.length > 0 && now - killFeed[0].time > KILL_FEED_DURATION) killFeed.shift();
  if (killFeed.length === 0) return;
  const x = 10, startY = 10, rowH = 24;
  ctx.font = "13px sans-serif";
  ctx.textAlign = "left";
  for (let i = 0; i < killFeed.length; i++) {
    const entry = killFeed[i];
    const age = now - entry.time;
    const alpha = age > KILL_FEED_DURATION - 1000 ? (KILL_FEED_DURATION - age) / 1000 : 1;
    const y = startY + i * rowH;
    const w = ctx.measureText(entry.text).width + 16;
    ctx.globalAlpha = alpha * 0.5;
    ctx.fillStyle = "#000";
    ctx.beginPath();
    ctx.roundRect(x, y, w, 20, 3);
    ctx.fill();
    ctx.globalAlpha = alpha;
    ctx.fillStyle = entry.color;
    ctx.fillText(entry.text, x + 8, y + 15);
  }
  ctx.globalAlpha = 1.0;
}
```
Key details: Each entry fades out over the last 1000ms of its 4000ms lifetime. Background alpha is 50% of text alpha.

**`drawScore()`** -- Bottom-center score display.
```javascript
function drawScore() {
  const text = `Score: ${lastMass}`;
  ctx.font = "bold 20px sans-serif";
  ctx.textAlign = "center";
  ctx.lineWidth = 3;
  ctx.strokeStyle = "#000";
  ctx.strokeText(text, canvas.width / 2, canvas.height - 20);
  ctx.fillStyle = "#fff";
  ctx.fillText(text, canvas.width / 2, canvas.height - 20);
}
```

**`drawHUD()`** -- Bottom-left network stats panel.
```javascript
function drawHUD() {
  const loss = packetCount > 0 ? (lostPackets / (packetCount + lostPackets) * 100) : 0;
  const x = 10, y = canvas.height - 100;
  ctx.fillStyle = "rgba(0,0,0,0.4)";
  ctx.beginPath();
  ctx.roundRect(x, y, 160, 88, 4);
  ctx.fill();
  ctx.font = "11px monospace"; ctx.textAlign = "left";
  ctx.fillStyle = "#0f0";
  ctx.fillText(`RTT: ${Math.round(smoothRtt)}ms`, x + 8, y + 16);
  ctx.fillText(`Loss: ${loss.toFixed(1)}%`, x + 8, y + 30);
  ctx.fillText(`Interp: ${Math.round(interpDelay)}ms`, x + 8, y + 44);
  const bp = serverStats.budgetPct;
  ctx.fillStyle = bp > 80 ? "#f44" : bp > 50 ? "#ff0" : "#0f0";
  ctx.fillText(`Srv: ${bp.toFixed(1)}% ${serverStats.tickUs}us`, x + 8, y + 60);
  ctx.fillStyle = "#0f0";
  const memStr = serverStats.memKb > 1024 ? `${(serverStats.memKb / 1024).toFixed(1)}MB` : `${serverStats.memKb}KB`;
  ctx.fillText(`${serverStats.players}p | ${memStr}`, x + 8, y + 74);
}
```

**`drawTouchButtons()`** -- Mobile touch buttons (only on touch devices).
```javascript
function drawTouchButtons() {
  if (!isTouchDevice) return;
  updateTouchBtnPositions();
  ctx.globalAlpha = 0.3;
  ctx.beginPath();
  ctx.arc(splitBtnPos.x, splitBtnPos.y, TOUCH_BTN_R, 0, Math.PI * 2);
  ctx.fillStyle = "#fff";
  ctx.fill();
  ctx.strokeStyle = "#aaa";
  ctx.lineWidth = 2;
  ctx.stroke();
  ctx.beginPath();
  ctx.arc(ejectBtnPos.x, ejectBtnPos.y, TOUCH_BTN_R, 0, Math.PI * 2);
  ctx.fillStyle = ejectHeld ? "#8f8" : "#fff";
  ctx.fill();
  ctx.strokeStyle = "#aaa";
  ctx.lineWidth = 2;
  ctx.stroke();
  ctx.globalAlpha = 0.7;
  ctx.fillStyle = "#333";
  ctx.font = "bold 14px sans-serif";
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillText("Split", splitBtnPos.x, splitBtnPos.y);
  ctx.fillText("Eject", ejectBtnPos.x, ejectBtnPos.y);
  ctx.globalAlpha = 1.0;
}
```
Key details: Buttons render at 30% opacity, labels at 70%. Eject button turns green (`#8f8`) when held.

### Main Render Function Order

The `render()` function is called via `requestAnimationFrame`. The drawing order is critical for correct layering (back to front).

```javascript
function render() {
  const now = performance.now();

  // 1. Smooth camera toward server targets
  camX += (targetCamX - camX) * 0.1;
  camY += (targetCamY - camY) * 0.1;
  zoom += (targetZoom - zoom) * 0.05;

  // 2. Clear canvas with background color
  ctx.fillStyle = "#f2fbf2";
  ctx.fillRect(0, 0, canvas.width, canvas.height);

  // 3. Grid (screen space, not transformed)
  drawGrid();

  // 4. Map border (uses its own save/restore transform)
  drawMapBorder();

  // 5. Pellets (screen space, manually transformed for performance)
  drawPellets();

  // 6. Apply world transform for remaining entities
  ctx.save();
  ctx.translate(canvas.width / 2, canvas.height / 2);
  ctx.scale(zoom, zoom);
  ctx.translate(-camX, -camY);

  // 7. Ejected mass (from latest snapshot, globalAlpha = 0.8)
  // 8. Viruses (from latest snapshot)
  // 9. Other players' cells (exponential smoothing, sorted by radius ascending)
  // 10. Other players' names (separate pass, only if screenRadius > 20)
  // 11. Own cells (predicted, inter-tick lerped, sorted by radius ascending)
  // 12. Own names (separate pass)

  ctx.restore();

  // 13. HUD elements (screen space)
  drawKillFeed();
  drawLeaderboard();
  drawMinimap();
  drawScore();
  drawHUD();
  drawTouchButtons();

  requestAnimationFrame(render);
}
requestAnimationFrame(render);  // initial call
```

**Why names are drawn in a separate pass:** Names must render on top of all cells. If you draw name+cell together, a cell drawn later could overlap and cover a name drawn earlier.

**Why other cells are sorted by radius ascending:** Smaller cells draw first (behind), larger cells draw on top. This matches the game's visual hierarchy where larger cells are dominant.

### Render Loop Detail: World-Transform Section (Steps 7-12)

This is the exact code for the world-transformed section of the render loop, between `ctx.save()` and `ctx.restore()`:

```javascript
// 7. Ejected mass (latest snapshot only -- they move too fast to interpolate)
const latest = interpBuffer.length > 0 ? interpBuffer[interpBuffer.length - 1] : null;
if (latest) {
  for (const ej of latest.ejected) {
    ctx.globalAlpha = 0.8;
    ctx.beginPath();
    ctx.arc(ej.x, ej.y, ej.radius, 0, Math.PI * 2);
    ctx.fillStyle = CELL_COLORS[ej.color % CELL_COLORS.length];
    ctx.fill();
    ctx.globalAlpha = 1.0;
  }
  // 8. Viruses
  for (const v of latest.viruses) {
    drawVirus(v.x, v.y);
  }
}

// 9+10. Other players' cells with exponential smoothing
const otherCells = [];
for (const [cellId, vis] of cellVisuals) {
  if (vis.tx !== undefined) {
    vis.x += (vis.tx - vis.x) * CELL_SMOOTH;
    vis.y += (vis.ty - vis.y) * CELL_SMOOTH;
    vis.radius += (vis.tr - vis.radius) * CELL_SMOOTH;
  }
  otherCells.push(vis);
}
otherCells.sort((a, b) => a.radius - b.radius);
// Draw circles first
for (const c of otherCells) {
  drawCell(c.x, c.y, c.radius, c.color, null, false);
}
// Then names on top
for (const c of otherCells) {
  const name = nameCache.get(c.owner) || `${c.owner}`;
  const screenR = c.radius * zoom;
  if (screenR > 20 && name) {
    const fontSize = Math.max(12, c.radius * 0.4);
    ctx.font = `bold ${fontSize}px sans-serif`;
    ctx.textAlign = "center"; ctx.textBaseline = "middle";
    ctx.lineWidth = 3; ctx.strokeStyle = "#000";
    ctx.strokeText(name, c.x, c.y);
    ctx.fillStyle = "#fff";
    ctx.fillText(name, c.x, c.y);
  }
}

// 11+12. Own cells with prediction and inter-tick lerp
if (alive && myCells.length > 0) {
  const t = clamp((now - tickTime) / TICK_MS, 0, 1);
  const sorted = [...myCells].sort((a, b) => a.radius - b.radius);
  // Draw circles
  for (const c of sorted) {
    const dx = lerp(c.prevX ?? c.x, c.x, t);
    const dy = lerp(c.prevY ?? c.y, c.y, t);
    drawCell(dx, dy, c.radius, c.color, null, false);
  }
  // Draw names on top
  for (const c of sorted) {
    const dx = lerp(c.prevX ?? c.x, c.x, t);
    const dy = lerp(c.prevY ?? c.y, c.y, t);
    const screenR = c.radius * zoom;
    if (screenR > 20) {
      const fontSize = Math.max(12, c.radius * 0.4);
      ctx.font = `bold ${fontSize}px sans-serif`;
      ctx.textAlign = "center"; ctx.textBaseline = "middle";
      ctx.lineWidth = 3; ctx.strokeStyle = "#000";
      ctx.strokeText(myName, dx, dy);
      ctx.fillStyle = "#fff";
      ctx.fillText(myName, dx, dy);
    }
  }
}
```

Note: Own cells draw `myName` for their name text, while other cells use `nameCache.get(c.owner)`.

### Camera System

**Server computes camera per-client:** center of mass, zoom, viewport radius.

**Client smoothing:**
```javascript
camX += (targetCamX - camX) * 0.1;
camY += (targetCamY - camY) * 0.1;
zoom += (targetZoom - zoom) * 0.05;
```

**World transform for rendering:**
```javascript
ctx.save();
ctx.translate(canvas.width / 2, canvas.height / 2);
ctx.scale(zoom, zoom);
ctx.translate(-camX, -camY);
// ... draw world entities ...
ctx.restore();
```

### Other Players: Exponential Smoothing

Instead of snapshot-matching interpolation, each cell is independently smoothed:

```javascript
const cellVisuals = new Map(); // cellId -> {x, y, radius, color, owner, lastSeen, tx, ty, tr}
const CELL_SMOOTH = 0.25;
```

**On snapshot:**
- For each cell where `owner !== myId`:
  - If new cell (not in `cellVisuals`): snap to position immediately
  - If existing: update target position `tx, ty, tr`
- Remove cells not seen for 500ms

**In render loop:**
```javascript
vis.x += (vis.tx - vis.x) * CELL_SMOOTH;
vis.y += (vis.ty - vis.y) * CELL_SMOOTH;
vis.radius += (vis.tr - vis.radius) * CELL_SMOOTH;
```

### Own Cells: Prediction with Inter-Tick Lerp

```javascript
// In render:
const t = clamp((now - tickTime) / TICK_MS, 0, 1);
const dx = lerp(c.prevX ?? c.x, c.x, t);
const dy = lerp(c.prevY ?? c.y, c.y, t);
```

`prevX/prevY` are saved at the start of each client tick, BEFORE applying movement. This provides smooth sub-tick interpolation between prediction steps.

### Interpolation Buffer (for timing)

```javascript
const interpBuffer = [];  // capped at 30 entries
```

**Clock sync:**
```javascript
const measuredOffset = now - smoothRtt / 2 - snap.tick * TICK_MS;
clockOffset = clockOffset === null ? measuredOffset : clockOffset * 0.98 + measuredOffset * 0.02;
const serverTime = clockOffset + snap.tick * TICK_MS;
interpBuffer.push({time: serverTime, ...snap});
```

**Adaptive interpolation delay:**
```javascript
smoothInterval = smoothInterval * 0.9 + interval * 0.1;
smoothJitter = smoothJitter * 0.9 + jitter * 0.1;
interpDelay = clamp(smoothInterval + 2 * smoothJitter, INTERP_DELAY_MIN, INTERP_DELAY_MAX);
```

**getInterpState(now):** finds two snapshots bracketing `renderTime = now - interpDelay`, computes lerp `t`. Falls back to extrapolation (capped at `EXTRAP_MAX_MS = 150`) if no future snapshot available.

### RTT Measurement

```javascript
const sendTime = inputSendTimes.get(snap.self_state.lastInputSeq);
if (sendTime) smoothRtt = smoothRtt * 0.9 + (now - sendTime) * 0.1;
```

### Rendering Order (back to front)

1. Background fill: `#f2fbf2`
2. Grid lines (screen space, not transformed)
3. Map border (own transform)
4. Pellets (screen space, manually transformed for performance)
5. **World transform applied** (`ctx.save/translate/scale/translate`)
6. Ejected mass (from latest snapshot, `globalAlpha = 0.8`)
7. Viruses (spiky circles, `globalAlpha = 0.6`)
8. Other players' cells (sorted by radius ascending, smoothed positions)
9. Other players' names (separate pass, only if `screenRadius > 20`)
10. Own cells (predicted, lerped, sorted by radius ascending)
11. Own names (separate pass)
12. **`ctx.restore()`**
13. Kill feed (top-left)
14. Leaderboard (top-right)
15. Minimap (bottom-right)
16. Score (bottom-center)
17. HUD/stats (bottom-left)
18. Touch buttons (if touch device)

### Cell Rendering

```javascript
function drawCell(x, y, radius, colorIdx, name, showName) {
  const color = CELL_COLORS[colorIdx % CELL_COLORS.length];
  ctx.beginPath();
  ctx.arc(x, y, radius, 0, Math.PI * 2);
  ctx.fillStyle = color;
  ctx.fill();
  // Outline: darkened color (RGB * 0.7)
  ctx.strokeStyle = darkenColor(color, 0.7);
  ctx.lineWidth = Math.max(3, radius * 0.06);
  ctx.stroke();
  // Name text (only if screen radius > 20px)
  if (showName && name) {
    const fontSize = Math.max(12, radius * 0.4);
    ctx.font = `bold ${fontSize}px sans-serif`;
    ctx.textAlign = "center"; ctx.textBaseline = "middle";
    ctx.lineWidth = 3; ctx.strokeStyle = "#000";
    ctx.strokeText(name, x, y);
    ctx.fillStyle = "#fff";
    ctx.fillText(name, x, y);
  }
}
```

### Virus Rendering

```javascript
function drawVirus(x, y) {
  const SPIKES = 20;
  const baseR = massToRadius(100); // ~50 game units
  ctx.globalAlpha = 0.6;
  ctx.fillStyle = "#33ff33";
  ctx.strokeStyle = "#20cc20";
  ctx.lineWidth = 3;
  ctx.beginPath();
  for (let i = 0; i <= SPIKES * 2; i++) {
    const angle = (i / (SPIKES * 2)) * Math.PI * 2;
    const r = (i % 2 === 0) ? baseR * 1.15 : baseR * 0.85;
    const px = x + Math.cos(angle) * r;
    const py = y + Math.sin(angle) * r;
    if (i === 0) ctx.moveTo(px, py); else ctx.lineTo(px, py);
  }
  ctx.closePath(); ctx.fill(); ctx.stroke();
  ctx.globalAlpha = 1.0;
}
```

### Pellet Rendering

Rendered in screen space (manually transformed, not using canvas transform):
```javascript
function drawPellets() {
  for (const [, p] of pellets) {
    const sx = (p.x - camX) * zoom + canvas.width / 2;
    const sy = (p.y - camY) * zoom + canvas.height / 2;
    const sr = 5 * zoom;
    if (sr < 0.5) continue; // too small
    if (sx + sr < 0 || sx - sr > canvas.width || sy + sr < 0 || sy - sr > canvas.height) continue; // off screen
    ctx.beginPath();
    ctx.arc(sx, sy, Math.max(sr, 1), 0, Math.PI * 2);
    ctx.fillStyle = PELLET_COLORS[p.color % PELLET_COLORS.length];
    ctx.fill();
  }
}
```

### Grid Rendering

Screen-space grid with `GRID_SPACING = 40` game units:
- Color: `#c8c8c8`, lineWidth 1
- Compute visible range in game coords from camera + zoom
- Use integer pixel coordinates (`| 0` trick) for sharp lines

### Map Border

Own transform, `strokeStyle = "#333333"`, `lineWidth = 8`, `strokeRect(0, 0, MAP_W, MAP_H)`.

### Leaderboard

- Top-right corner, 200px wide
- Background: `rgba(0,0,0,0.4)`, rounded corners (4px)
- Title: "Leaderboard" in bold 14px white, centered
- Entries: 13px, left-aligned, rank number prefix
- If player not in top 10: compute rank from mass comparison, replace 10th entry
- Own entry highlighted with `rgba(255,255,255,0.2)` row + yellow text

### Minimap

- Bottom-right, 150x150px
- Background: `rgba(0,0,0,0.3)`
- Own position: colored dot, size `clamp(totalMass / 100, 3, 10)`
- No other players shown

### Score Display

Bottom-center: "Score: {lastMass}" in bold 20px white with black stroke outline.

### HUD / Server Stats

Bottom-left, 160x88px:
- RTT, Loss%, Interp delay
- Server tick budget (color-coded: green < 50%, yellow < 80%, red >= 80%)
- Player count + memory usage

### Touch Input

Detected via `'ontouchstart' in window`.

**Touch buttons:**
- Split button: bottom-left corner, radius 40px, labeled "Split"
- Eject button: bottom-right corner, radius 40px, labeled "Eject"
- Hit test with +10px tolerance

**Touch movement:**
- `touchmove`: first non-button touch sets direction (same as mouse, but with 30px deadzone)
- `touchstart` on split button: `actionFlags |= 1`
- `touchstart` on eject button: `ejectHeld = true`
- `touchend`: release eject if eject button no longer held

All touch events: `e.preventDefault()` with `{ passive: false }`.

### Lobby Screen

- Title: "Agar.io" (h1)
- Subtitle: "Move with mouse | Space to split | W to eject mass"
- Name input (placeholder "Your name", autofocus)
- Room input (placeholder "Room (default)", value "default")
- Play button
- Hint text with keyboard shortcuts
- Enter key in either input triggers Play

### Death Screen

- Overlay: `rgba(0,0,0,0.6)`
- "Game Over" (h2, 40px)
- "Score: {lastMass}" (p, 24px)
- "Peak: {peakMass}" (p.sub, 18px gray)
- "Play Again" button

**`showDeath()` function:**
```javascript
function showDeath() {
  document.getElementById("deathScore").textContent = `Score: ${lastMass}`;
  document.getElementById("deathPeak").textContent = `Peak: ${Math.round(peakMass)}`;
  document.getElementById("death").style.display = "flex";
}
```

### Status Bar Functions

```javascript
const statusEl = document.getElementById("status");
function showStatus(msg, isError) {
  statusEl.textContent = msg;
  statusEl.className = isError ? "error" : "";
  statusEl.style.display = "block";
}
function hideStatus() { statusEl.style.display = "none"; }
```

The status bar is hidden on the first successful snapshot receipt (`hideStatus()` called in `onSnapshot()`).

### Name Cache

```javascript
const nameCache = new Map(); // player_id -> name
```
- Populated from `!name:` messages on reliable stream
- Used for leaderboard display and cell name rendering

### Client `connect()` Function -- Reliable Stream Message Parsing

The `connect()` function establishes the WebTransport connection and reads the reliable bidirectional stream. This is the complete stream message parser:

```javascript
async function connect(roomName) {
  if (typeof WebTransport === "undefined") {
    showStatus("WebTransport not supported in this browser", true);
    throw new Error("WebTransport not supported");
  }
  showStatus("Connecting...");
  const wtHost = location.hostname;
  const wtUrl = `https://${wtHost}:${WT_PORT}/`;
  const hashBytes = hexToBytes(certHashHex);
  const wtOpts = {
    serverCertificateHashes: [{algorithm: "sha-256", value: hashBytes.buffer}]
  };
  const transport = new WebTransport(wtUrl, wtOpts);
  transport.closed.then(info => {
    console.log("Transport closed:", JSON.stringify(info));
  }).catch(err => {
    console.error("Transport closed with error:", err);
  });
  await transport.ready;
  activeTransport = transport;
  showStatus("Connected");

  readDatagrams(transport);
  dgWriter = transport.datagrams.writable.getWriter();
  startClientTick();

  const stream = await transport.createBidirectionalStream();
  const writer = stream.writable.getWriter();
  const reader = stream.readable.getReader();
  streamWriter = writer;

  if (sessionToken) {
    await writer.write(new TextEncoder().encode("!reconnect:" + sessionToken + "\n"));
  } else {
    await writer.write(new TextEncoder().encode("!room:" + roomName + ":" + myName + "\n"));
  }

  const decoder = new TextDecoder();
  let buffer = "";
  while (true) {
    const {value, done} = await reader.read();
    if (done) break;
    buffer += decoder.decode(value, {stream: true});
    const lines = buffer.split("\n"); buffer = lines.pop();
    for (const line of lines) {
      if (line.startsWith("!id:")) {
        const parts = line.slice(4).split(":");
        myId = parseInt(parts[0], 10);
        sessionToken = parts[1] || null;
        nameCache.set(myId, myName);
      } else if (line.startsWith("!pellets:")) {
        const data = line.slice(9);
        const entries = data.split(";").filter(s => s.length > 0);
        for (const e of entries) {
          const [id, x, y, color] = e.split(":");
          pellets.set(parseInt(id), {x: parseFloat(x), y: parseFloat(y), color: parseInt(color)});
        }
      } else if (line.startsWith("!pellet:spawn:")) {
        const parts = line.slice(14).split(":");
        pellets.set(parseInt(parts[0]), {x: parseFloat(parts[1]), y: parseFloat(parts[2]), color: parseInt(parts[3])});
      } else if (line.startsWith("!pellet:eat:")) {
        pellets.delete(parseInt(line.slice(12)));
      } else if (line.startsWith("!name:")) {
        const parts = line.slice(6).split(":");
        nameCache.set(parseInt(parts[0]), parts.slice(1).join(":"));
      } else if (line.startsWith("!event:eat:")) {
        const parts = line.slice(11).split(":");
        const eater = parts[0], victim = parts[1];
        const isMe = eater === myName || victim === myName;
        killFeed.push({text: `${eater} ate ${victim}`, color: isMe ? "#ffff44" : "#fff", time: performance.now()});
        while (killFeed.length > KILL_FEED_MAX) killFeed.shift();
      } else if (line.startsWith("!event:leave:")) {
        const name = line.slice(13);
        killFeed.push({text: `${name} left`, color: "#888", time: performance.now()});
        while (killFeed.length > KILL_FEED_MAX) killFeed.shift();
      } else if (line.startsWith("!error:")) {
        sessionToken = null;  // clear token on server error
      }
    }
  }
}
```

**Datagram reader function:**
```javascript
async function readDatagrams(transport) {
  const reader = transport.datagrams.readable.getReader();
  try {
    while (true) {
      const {value, done} = await reader.read();
      if (done) break;
      onSnapshot(value);
    }
  } catch (e) { /* closed */ }
}
```

### Testing Phase 8
1. **Camera:** Move around. The camera should follow your cell's center of mass smoothly (0.1 blend factor per frame, not instant). Eat pellets to grow -- as your mass increases, the camera should zoom out gradually (0.05 blend factor). The zoom formula is `(64/mass).min(1.0).powf(0.4)`, clamped 0.05 to 1.0.
2. **Grid:** A light gray grid (`#c8c8c8`) with 40-pixel spacing should be visible behind everything. The grid lines should be pixel-sharp (integer coordinates).
3. **Map border:** A dark gray (`#333333`) rectangle with lineWidth 8 should mark the 5000x5000 map boundary. It should be visible as you approach the edge.
4. **Pellets:** Small colored dots should render across the map. When zoomed out far, tiny pellets (screen radius < 0.5px) should not render (optimization). Pellets off-screen should not render.
5. **Other players:** Other players' cells should move smoothly with exponential smoothing (CELL_SMOOTH = 0.25). No teleporting or jitter. Names should appear on cells when screen radius exceeds 20px.
6. **Own cells:** Your own cells should feel instantly responsive (client-side prediction). Between server ticks, movement should be interpolated (sub-tick lerp) for smooth 60fps rendering.
7. **Viruses:** Green spiky shapes with 20 alternating spikes (inner radius = baseR * 0.85, outer = baseR * 1.15) at 60% opacity.
8. **Leaderboard:** Top-right corner, 200px wide, dark semi-transparent background with rounded corners. Shows top 10 players by mass with rank numbers. If you are not in top 10, your entry replaces the 10th slot with your computed rank, highlighted in yellow.
9. **Minimap:** Bottom-right, 150x150px dark box. Shows map boundary in white and your position as a colored dot. Dot size scales with mass: `clamp(totalMass/100, 3, 10)`.
10. **Score:** Bottom-center, "Score: N" in bold 20px white with black stroke outline.
11. **HUD:** Bottom-left, 160x88px panel showing RTT (ms), Loss (%), Interpolation delay (ms), server tick budget (color-coded: green < 50%, yellow < 80%, red > 80%), player count, and memory usage.
12. **Touch:** On a touch device (iOS/Android), two semi-transparent circular buttons should appear: "Split" at bottom-left and "Eject" at bottom-right, each 40px radius. Touch-drag anywhere else for movement direction (30px deadzone).
13. **Kill feed:** Top-left corner. Kill events show as rounded-rectangle entries that fade out over the last 1 second of their 4-second duration. Yellow text if the local player is involved, white otherwise. Leave events shown in gray.

---

## Phase 9: Security, Rate Limiting, Reconnection

### Goal
Implement all security measures, rate limiting, input sanitization, and reconnection logic.

### Rate Limiting

**Datagram rate:**
```rust
// Per-client, in dgram_reader:
if current_tick.saturating_sub(client.rate_window_tick) >= 20 {
    client.dgram_count = 0;
    client.rate_window_tick = current_tick;
}
client.dgram_count += 1;
if client.dgram_count > MAX_DGRAMS_PER_SEC { continue; } // drop excess
```

**Stream message rate:**
```rust
let current_tick = room.tick_count.load(Ordering::Relaxed);
if current_tick.saturating_sub(last_chat_tick) < STREAM_MSG_RATE_TICKS { continue; }
last_chat_tick = current_tick;
```

### Input Sanitization

- **Room name:** Filter to alphanumeric + `-` + `_`, cap at `MAX_ROOM_NAME_LEN` (32). Default to "default" if empty.
- **Player name:** Strip `:`, `;`, `\n`, `\r`. Cap at `MAX_PLAYER_NAME_LEN` (20). Default to `"Player {id}"` if empty.
- **Chat messages:** Cap at `MAX_CHAT_MSG_LEN` (200) chars. Skip empty or `!`-prefixed messages.
- **Stream buffer:** Cap leftover at `MAX_STREAM_BUFFER` (65536). Clear if exceeded.
- **Input redundancy:** Cap at `MAX_INPUT_REDUNDANCY` (10).
- **Room count:** Reject new rooms if `>= MAX_ROOMS` (100). Reply with `!error:server_full\n`.

### Client Timeout

- `CLIENT_TIMEOUT_TICKS = 200` (10 seconds of no datagrams)
- Triggers disconnect + grace period start
- `RECONNECT_GRACE_TICKS = 600` (30 seconds)
- After grace period: player removed from world, session removed

### Session Token Reconnection

**On connect:**
```
!room:default:PlayerName\n   -> new session
!reconnect:token123\n        -> resume session
```

**Token generation:**
```rust
let token = hex::encode(&Sha256::digest(
    format!("{id}:{nanos}").as_bytes()
)[..16]);  // 32 hex chars
```

**Reconnection behavior:**
1. Look up token in sessions map
2. Clear `disconnected_tick` (cancel grace period)
3. Create new `ClientHandle` with fresh watch channel
4. Merge surviving cells into single cell at center of mass (total mass preserved)
5. If player was removed, create fresh player with `START_MASS`
6. Reply with `!id:{old_id}:{token}\n`
7. Send fresh pellet bulk data + name announcements

**Client reconnection:**
- Stores `sessionToken` from `!id:` reply
- On reconnection: sends `!reconnect:{token}\n`
- On "Play Again" after death: clears `sessionToken`, starts fresh

### Process Memory Reporting

```rust
fn process_rss_kb() -> u32 {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/self/statm").ok()
            .and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok())
            .map(|pages| (pages * 4096 / 1024) as u32)
            .unwrap_or(0)
    }
    #[cfg(not(target_os = "linux"))]
    { 0 }
}
```

### Testing Phase 9
1. **Rate limiting:** Open the browser console and send datagrams faster than 60/sec (modify the tick interval temporarily). The server should silently drop excess datagrams beyond 60 per second. No CPU spike.
2. **Name sanitization:** Enter a name with colons, semicolons, and newlines. They should be stripped. Enter a 50-character name -- it should be truncated to 20 characters.
3. **Room name sanitization:** Enter a room name with special characters. Only alphanumeric, `-`, and `_` should survive. Max 32 characters.
4. **Reconnection within grace period:** Join the game, eat some pellets to grow, split into multiple cells. Close the browser tab. Reopen within 30 seconds with the same session. Your cells should be preserved, merged into a single cell at the center of mass with total mass intact.
5. **Reconnection after grace period:** Join the game, grow, close the tab. Wait 35 seconds. Reopen -- you should get a fresh player at starting mass (old player was removed).
6. **Server stats HUD:** The bottom-left panel should show real-time server tick duration in microseconds, tick budget percentage (color-coded), player count, and memory usage (Linux only, 0 on macOS).
7. **Stream buffer cap:** If the client sends a huge message (> 64KB), the server should clear the buffer and continue rather than crashing.

---

## Phase 10: Deployment (Docker, GCP, Deploy Script)

### Goal
Set up the complete deployment pipeline: Dockerfile, deploy script, GCP infrastructure.

### Dockerfile

```dockerfile
FROM rust:1.94-slim AS builder
WORKDIR /app
# Layer 1: cache dependency compilation
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo "fn main(){}" > src/main.rs && cargo build --release && rm -rf src
# Layer 2: build actual source (~2s with cached deps)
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

**Key detail:** The two-layer build caches dependency compilation. Only source changes trigger a rebuild (~2s).

### deploy.sh

```bash
#!/bin/bash
set -e

PROJECT="webtransport-arena"
ZONE="us-central1-a"
VM="webtransport-arena"
REMOTE_BIN="/home/ubuntu/WebTransportArena/target/release/webtransport-chat"

# Step 1: Docker build (cross-compile for linux/amd64)
docker build --platform linux/amd64 -t webtransport-arena-amd64 .

# Step 2: Extract binary from Docker image
docker rm -f tmp 2>/dev/null || true
docker create --platform linux/amd64 --name tmp webtransport-arena-amd64 >/dev/null
docker cp tmp:/usr/local/bin/webtransport-chat ./webtransport-chat
docker rm tmp >/dev/null
file ./webtransport-chat | grep -q x86-64 || { echo "ERROR: wrong arch"; exit 1; }

# Step 3: Upload binary to VM
gcloud compute scp ./webtransport-chat ${VM}:/tmp/webtransport-chat \
  --zone=${ZONE} --project=${PROJECT}

# Step 4: Kill old process, swap binary, restart
gcloud compute ssh ${VM} --zone=${ZONE} --project=${PROJECT} --command="
  if [ -f /tmp/wt-server.pid ]; then
    sudo kill \$(cat /tmp/wt-server.pid) 2>/dev/null
    sleep 2
  fi
  sudo rm -f ${REMOTE_BIN} /tmp/wt-cert.pem /tmp/wt-key.pem
  sudo cp /tmp/webtransport-chat ${REMOTE_BIN}
  sudo chmod +x ${REMOTE_BIN}
  cd /home/ubuntu/WebTransportArena
  sudo WT_PORT=443 nohup ./target/release/webtransport-chat > /tmp/wt-server.log 2>&1 &
  echo \$! > /tmp/wt-server.pid
  sleep 3
  cat /tmp/wt-server.log
"

rm -f ./webtransport-chat
```

### GCP Infrastructure

**VM:** `webtransport-arena`, `e2-micro`, `us-central1-a`, project `webtransport-arena`
**External IP:** `34.10.23.32`

**Firewall rules:**
- TCP 8080 (HTTPS game page)
- UDP 443 (QUIC/WebTransport -- uses 443 so mobile carriers don't block)

**Server binary location:** `/home/ubuntu/WebTransportArena/target/release/webtransport-chat`
**PID file:** `/tmp/wt-server.pid`
**Log file:** `/tmp/wt-server.log`

**Production environment:** `WT_PORT=443` (UDP), `HTTP_PORT=8080` (default)

**Important:**
- NEVER `cargo build` on the VM (e2-micro takes 40+ minutes)
- ALWAYS use `deploy.sh` (Docker cross-compile, ~45s with warm cache)
- Old PEM cert files must be removed before restart (deploy.sh handles this)
- Do NOT use `pkill -f webtransport` over SSH -- the pattern matches the SSH command itself

**Viewing logs:**
```bash
gcloud compute ssh webtransport-arena --zone=us-central1-a --command="tail -f /tmp/wt-server.log"
```

### .gitignore

```
/target
*.key
/state
```

### Browser Support

| Browser | Status |
|---------|--------|
| Chrome / Edge (desktop) | Supported |
| Chrome (Android 108+) | Supported |
| Safari 26.4+ (macOS / iOS / iPadOS) | Supported |
| Firefox | WebTransport works but `serverCertificateHashes` unsupported (needs real certs) |

### Testing Phase 10
1. **Docker local build:** Run `docker build -t webtransport-arena .`. It should complete without errors. Verify the two-layer caching works: change `index.html`, rebuild -- only the second `cargo build --release` should run (~2s, not full dependency compilation).
2. **Docker local run:** Run `docker run -p 8080:8080 -p 4433:4433/udp webtransport-arena`. Open `https://localhost:8080` -- the game should work identically to `cargo run`.
3. **Deploy script:** Run `./deploy.sh` (requires Docker Desktop running and gcloud authenticated). It should: build the Docker image, extract the binary, verify it is x86-64, upload to the VM, kill the old process, start the new one, and show the first few lines of the server log.
4. **Production:** Open `https://34.10.23.32:8080` (accept cert warning). The game should load. WebTransport should connect on port 443 (UDP). Verify by checking the browser console for `WT connecting to: https://34.10.23.32:443/`.
5. **Verify `touch` trick:** Remove the `touch src/main.rs` line from the Dockerfile, change `index.html`, rebuild. Cargo should NOT detect the change (it sees the old timestamp from the cached layer). Restore the `touch` line.

---

## Complete Tick Loop Order

The `tick_room()` function processes in this exact order:

1. **Process inputs + move cells** -- apply direction, handle launch boost, normal movement, clamp to bounds, decrement merge_timer
2. **Split** (edge-triggered) -- halve mass, create launched cells
3. **Eject mass** (level-triggered, cooldown gated) -- spawn ejected mass entities
4. **Clear edge-triggered flags** -- `prev_actions &= !1u8`
5. **Add new cells from splits** -- push to player cell vectors
6. **Add new ejected mass** -- extend ejected vector
7. **Push-apart** same-player cells (skip launching, skip mergeable)
8. **Merge** same-player cells (both timers expired + overlapping)
9. **Build spatial grid** for player cells
10. **Player eating player** -- cross-player cell collision via spatial grid
11. **Apply eat events** -- transfer mass, remove cells, kill feed, set killed_by
12. **Remove dead players** (no cells left)
13. **Pellet consumption** -- player cells eat nearby pellets
14. **Ejected mass consumption** -- player cells eat static ejected mass
15. **Virus interaction: feeding** -- moving ejected mass feeds viruses (7 = spawn new)
16. **Virus interaction: popping** -- large cells touching viruses explode
17. **Move ejected mass** -- decelerate, advance
18. **Mass decay** -- cells > `DECAY_THRESHOLD` lose `mass * DECAY_RATE` per tick
19. **Respawn pellets** to `PELLET_COUNT`
20. **Respawn viruses** to `VIRUS_COUNT`
21. **Bot lifecycle** -- spawn/remove bots to maintain `MIN_PLAYERS`
22. **Bot AI** -- compute inputs for each bot
23. **Build leaderboard** -- top 10 by total mass
24. **Build per-client snapshots** -- visibility-filtered binary blobs via watch channels

---

## Mass Decay Details

```rust
for player in players.values_mut() {
    for cell in &mut player.cells {
        if cell.mass > DECAY_THRESHOLD {   // 200.0
            cell.mass -= cell.mass * DECAY_RATE;  // 0.0002
        }
    }
}
```

At mass 200: loses 0.04 mass/tick = 0.8/sec
At mass 1000: loses 0.2 mass/tick = 4.0/sec
At mass 5000: loses 1.0 mass/tick = 20.0/sec

---

## Bandwidth Estimation

**Typical snapshot per client:** 30 visible cells, 5 ejected, 3 viruses, 10 leaderboard, 1 self-state, 1 server-stats:

| Section | Bytes |
|---|---|
| Header (tick + cam + zoom) | 16 |
| Player cells: 4 + 30*19 | 574 |
| Ejected: 4 + 5*13 | 69 |
| Viruses: 4 + 3*8 | 28 |
| Leaderboard: 4 + 10*6 | 64 |
| Self-state: 4 + 8 | 12 |
| Server stats: 4 + 12 | 16 |
| End marker | 1 |
| **Total** | **~780 bytes** |

At 20Hz: ~15.6 KB/s per client. Under QUIC datagram MTU (~1200 bytes).

**Client input:** 9 + 9 = 18 bytes at 20Hz = 360 bytes/s.

**Pellet stream:** ~12 KB burst on join, then ~1 KB/s incremental.

---

## Testing Strategy

No automated tests. Manual validation:

1. **Solo play** -- join, move, eat pellets, grow, camera zoom, leaderboard
2. **Two-player eating** -- two tabs, grow one larger, eat smaller
3. **Splitting** -- split cells, verify merge timer (30s), verify per-cell movement
4. **Ejecting** -- eject mass, verify mass loss, verify ejected blob behavior
5. **Virus interaction** -- grow large + touch virus (explode), feed virus 7x (spawn new)
6. **Mass decay** -- grow above 200, observe gradual shrinkage
7. **Reconnection** -- disconnect + reconnect within 30s, verify cells preserved
8. **Scale test** -- 10+ tabs, verify performance
9. **Touch input** -- iOS Safari or Chrome Android, verify split/eject buttons + touch movement
10. **Bot behavior** -- observe flee/chase/seek/wander patterns
11. **Death flow** -- get eaten, spectate 3s, death screen, play again
