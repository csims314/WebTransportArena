# Agar.io Clone

A multiplayer agar.io built on WebTransport (HTTP/3 + QUIC), with a battle-royale storm and class abilities crossed over from [forest-run](https://github.com/Acherchu/forest-run). Rust server, vanilla JS client, no frameworks.

![Agar.io gameplay](screenshot.png)

## Play

**Live:** https://34.10.23.32:8080 (accept the self-signed cert warning)

**Local:**
```bash
cargo run
# open https://localhost:8080

# Recommended for development — reuse the cert across restarts (so the browser
# security exception survives a rebuild) and cut the bot count down to something
# you can actually survive long enough to test abilities against:
WT_CERT_DIR=.dev-cert MIN_PLAYERS=6 cargo run
```

Pick a name and a room on the lobby screen, then hit **Play**. The server listens on `:8080` (HTTPS game page) and `:4433` (WebTransport/QUIC over UDP). The cert is self-signed, so the browser will warn on the HTTPS page — accept it once; the WebTransport connection itself is pinned by SHA-256 hash and needs no warning.

## Features

**Gameplay**
- Eat pellets and smaller players to grow (you need to be 1.1x the target's radius and overlap it by 60%)
- Split into up to 16 cells to chase or escape (cells merge again after 30s)
- Eject mass to feed viruses or bait opponents (costs 16 mass, drops a 13-mass blob)
- 30 viruses on the map: touching one while larger than it pops your biggest cell into up to 8 fragments; feed a virus 7 ejected masses to spawn a new one
- Mass decays over time above 200 -- stay active or shrink
- 150 AI players per room with 4 personality types:
  - **Grazer** (35%) -- passive pellet farmer, avoids conflict
  - **Hunter** (15%) -- aggressive predator, chases players and splits to kill
  - **Opportunist** (35%) -- balanced and context-sensitive, occasional mass ejects
  - **Coward** (15%) -- survival-focused edge-hugger, rarely engages
- Bots spawn at varied sizes (mass 10--500) for a more natural-feeling lobby
- Safe spawn placement -- new players and bots are dropped at a position clear of existing cells (best of 20 candidate positions) so you never materialize inside a whale
- 5000x5000 map with multiple independent rooms
- Death spectating -- camera follows your killer for 5 seconds before the death screen appears
- Dynamic pellet scaling -- base 750 pellets plus 75 per connected human player, keeping food density healthy as the lobby fills
- Clumped pellet distribution -- 15% of pellets spawn in clusters around map hotspots for strategic high-value areas

**Battle Royale Storm** (ported from forest-run)
- A circular safe zone shrinks every 15 seconds, pulling toward a randomised focus point so no two cycles end in the same place
- Caught outside, your cells lose `max(6%/s of their mass, 2/s)` -- forest-run deals flat HP damage, but there's no HP here, so the drain scales with mass. A flat rate would delete a small cell instantly and mean nothing to a whale
- Drained to nothing, you die through the normal death path (no killer, kill feed says "lost to the storm")
- Once fully closed the zone holds briefly, then **reopens** -- this is a persistent room with no match end, so a one-way collapse would leave the map permanently uninhabitable. Full cycle is about 2m15s
- Bots caught outside abandon whatever they were chasing and run for the centre
- The edge, the incoming target ring, and a shrink countdown are drawn in-world, on the minimap, and in the HUD

**Classes & Abilities** (ported from forest-run)

Forest-run's kits are built on HP, damage and crit -- none of which exist in agar.io. Every ability instead spends a slice of your own mass, which is already the core tradeoff of the game. Shared 8s cooldown; casting below 25 mass is blocked.

| Class | Ability | Effect | Cost |
|-------|---------|--------|------|
| Wizard | Blink | Teleport 260 units toward the cursor (every cell moves together, so your blob keeps its shape) | 9% |
| Tank | Bulwark | Cannot be eaten for 3s | 13% |
| Glass Cannon | Dash | 2.1x speed for 2s | 16% |
| Cryomancer | Frost Nova | Slow every rival within 420 units for 2.5s | 10% |
| Ranger | Recall | Yank your split cells back toward each other | 7% |

- Cost is charged proportionally across all your cells, so splitting doesn't mean losing a whole one to a cast
- Enemy classes are shown as an emoji on their cells and in the leaderboard, so you can play around a Tank or a Cryomancer before they commit
- Bots get a random class and will burn Blink or Dash to escape the storm
- Your pick persists between matches via localStorage

**Networking**
- Authoritative server at 20 Hz tick rate
- Quantized snapshot protocol with hard MTU budget (1150 bytes) -- positions encoded as i16 offsets from camera center at 1/4 game-unit precision, radii as u8
- Threat-priority MTU culling -- visible cells are sorted with own cells first, then by threat level (radius^2 / distance), so when the datagram hits the MTU cap, low-threat distant cells are dropped first while nearby dangers always appear
- Tagged entity format: type tag + count + per-entity size, allowing graceful skip of unknown types
- Ejected mass staggered to every other tick to reduce datagram size; client hold buffer persists last received data so ejected mass renders at full 20Hz without flicker
- Leaderboard, server stats, and viruses sent via reliable stream instead of datagrams to stay within MTU budget
- Batched pellet events -- spawn and eat events are aggregated into single reliable stream messages (semicolon-delimited spawns, comma-delimited eats) to reduce per-event overhead
- Client-side prediction with server reconciliation (rollback unconfirmed inputs)
- Frame-rate-independent exponential smoothing for other players, with short-range extrapolation (up to 150ms) when snapshots run dry
- Reconciliation error decay -- corrections from server snapshots are absorbed as exponentially decaying offsets (100ms halflife) rather than snapping, producing smooth visual corrections even under packet loss
- Pixel-snapped camera -- camera translation is rounded to physical pixels to eliminate sub-pixel jitter on the background grid and static world elements
- Adaptive interpolation delay (50--200ms, adjusts to measured jitter)
- Input redundancy (last 3 inputs sent per packet to handle loss)
- Delta-encoded pellet updates over reliable stream
- Reconnection with 30-second grace period -- your mass survives the drop (surviving cells are merged into one on reconnect). The client also self-heals: 3 seconds without a snapshot triggers an automatic full reconnect
- Bandwidth monitoring -- cumulative bytes sent/received tracked via atomics, exposed on debug dashboard
- Spatial grids for collision detection -- separate grids for player cells, pellets, and ejected mass avoid O(n*m) brute-force checks
- Bot AI runs off the same spatial grids (no global scans), and bots more than 1500 units from every human go dormant on odd ticks, halving their simulation cost
- Server-side limits: datagram rate cap (60/s per client), stream message rate limit, room cap, and name/message length caps

**Client Smoothing Architecture**

The client runs a three-layer smoothing system designed for 60fps rendering on a 20Hz server tick:

1. **Own cells** -- predicted locally every frame using the last input direction, then reconciled against server snapshots. Reconciliation errors become decaying offsets (`errX`/`errY` per cell, 100ms halflife) so corrections blend in over several frames instead of causing visible jumps.
2. **Other players** -- frame-rate-independent exponential smoothing (60ms halflife) interpolates each cell's visual position toward the server target. Combined with an adaptive interpolation buffer (50--200ms delay based on measured jitter), this produces smooth motion even with packet loss.
3. **Camera** -- follows the mass-weighted centroid of own cells with frame-rate-independent smoothing, plus zoom smoothing. The final camera translation is pixel-snapped to eliminate shimmer on the grid.

All smoothing factors use the `1 - 0.5^(dt/halflife)` formula, making them frame-rate-independent.

**Hold Buffers** -- The server staggers ejected mass to every other tick to save datagram space. Without compensation, this would cause visible 10Hz flicker. The client uses a hold buffer pattern: when a snapshot includes ejected mass data, it is cached; on ticks that omit it, the cached data is rendered instead. This extends naturally to any future staggered entity type.

**UI/HUD**
- Leaderboard (top 10 by mass, shows your rank if outside top 10)
- Kill feed with timed fade-out
- Minimap with player position indicator
- Score display and peak score on death
- Network stats: FPS, RTT, packet loss %, interpolation delay
- Server performance: tick duration, peak tick time, budget %, cell/ejected counts, memory
- Player and bot counts shown separately in HUD (e.g. "3 players | 147 bots")
- Lobby screen with name and room selection
- Dark theme toggle (persists via localStorage), applies to lobby, game background, and grid
- Wobble/jelly cell physics for visual flair (layered sine waves, 30 boundary points per cell)
- On-screen Split / Ability / Eject buttons on touch devices
- Class ability badge with cooldown sweep and active-effect labels (Bulwark / Dash / Slowed)
- Class picker in the lobby, with the selected class and its ability cost described inline
- Storm HUD: shrink countdown, a pulsing warning while you're caught outside, and both current and incoming zone rings on the minimap

**Debug Dashboard**
- Available at `/debug` endpoint (clickable link in the in-game HUD)
- Tick duration chart (last 60 seconds at 20Hz resolution, 1200-sample ring buffer)
- Entity count chart (cells, ejected mass over time)
- Bandwidth chart (sent/received KB/s computed from cumulative byte counters)
- Spike detection with configurable threshold
- Live stats: average tick time, peak tick time, player count, memory usage, uptime, total bandwidth (sent/received)
- Auto-refreshes every second

## Controls

| Input | Action |
|-------|--------|
| **Mouse** | Move toward cursor |
| **Space** | Split |
| **W** | Eject mass (hold to repeat, server-rate-limited) |
| **Q** | Class ability |
| **Touch** | Drag to move (mobile) |
| **Split / Ability / Eject buttons** | On-screen buttons on touch devices |

**Objective:** grow as large as you can, and stay inside the storm. Eat pellets to grow slowly, eat smaller players to grow fast, and stay away from anything more than ~10% bigger than you. Splitting doubles your reach but halves each cell -- and you cannot merge back for 30 seconds. Your ability costs mass, so casting makes you smaller and easier to eat: the question is always whether the escape is worth the shrink.

## Browser Support

| Browser | Status |
|---------|--------|
| Chrome / Edge (desktop) | Supported |
| Chrome (Android 108+) | Supported |
| Safari 26.4+ (macOS / iOS / iPadOS) | Supported |
| Firefox | WebTransport works, but `serverCertificateHashes` unsupported (needs real certs) |

## Tech Stack

| Component | Technology |
|-----------|------------|
| Server | Rust, tokio, wtransport 0.6 |
| HTTPS | axum 0.8 + axum-server (TLS via rustls) |
| Transport | WebTransport over QUIC (datagrams + bidi streams) |
| Client | Vanilla JS, Canvas 2D, inline in single HTML file |
| Cert | Self-signed ECDSA, SHA-256 hash pinned via `serverCertificateHashes` |
| Deployment | Docker cross-compile (linux/amd64), GCE e2-micro |

## Architecture

```
Browser (vanilla JS, Canvas 2D)       Rust Server (authoritative, 20 Hz)
----------------------------------     -------------------------------------
Direction + actions       -datagram->  Apply inputs, move cells
  [i8 dir_x, i8 dir_y, u8 actions]    Eat logic (pellets, players, ejected)
  + seq number + snapshot ack          Split/merge/eject physics
  + redundant prior inputs             Virus interaction (pop + feed)
                                       Bot AI (4 personalities, 150 bots)
                                       Mass decay
                                       Dynamic pellet scaling (750 + 75/human)
                                       Build per-client viewport snapshot

Parse quantized snapshot  <-datagram-  Tagged entity format (MTU-budgeted):
  -> reconcile own cells (rollback)      [tag, count, size_per] per section
  -> error decay smoothing               Player cells: i16 offsets, u8 radius
  -> hold buffer for staggered entities  Ejected mass: staggered every 2nd tick
  -> smooth other players (60ms)         Threat-priority culling (own > large+near)
  -> render at 60fps (pixel-snapped)     Self-state: input ack + cell count

Pellet map (local)        <--stream--  Batched pellet spawn/eat events
Kill feed, names, events  <--stream--  Reliable delivery via bidi stream
Leaderboard (top 10)      <--stream--  Broadcast every 250ms (5 ticks)
Server stats              <--stream--  Broadcast every 500ms (10 ticks)
Virus positions           <--stream--  Broadcast every 1s (20 ticks)

Debug dashboard at /debug              Tick profiling ring buffer (1200 samples)
  tick duration charts                   entity counts, spike detection
  entity count graphs                    bandwidth monitoring (sent/recv KB/s)
  bandwidth charts (KB/s)                memory + player tracking
```

The server is a single Rust binary (`src/main.rs`, ~2250 lines) with the client (`index.html`, ~1370 lines) embedded at compile time via `include_str!`. No build step for the client. The tick loop extracts lightweight snapshot copies (SnapPlayer/SnapEjected structs) and releases the world mutex before building per-client datagrams, so input readers are not blocked during serialization. Spatial grids accelerate collision checks for player cells, pellets, and ejected mass. See `CLAUDE.md` for the full protocol specification and deployment details.

## Configuration

| Env var | Default | Description |
|---------|---------|-------------|
| `WT_PORT` | `4433` | WebTransport (QUIC/UDP) port. Injected into the client HTML at startup; production uses 443. |
| `HTTP_PORT` | `8080` | HTTPS server port |
| `WT_HOST` | `localhost` | Extra hostname added to the self-signed cert SAN (the cert always also covers `localhost`, `127.0.0.1`, `::1`) |

## Deployment

```bash
./deploy.sh    # builds via Docker, uploads binary, restarts server (~45s with warm cache)
```

The deploy script cross-compiles for linux/amd64 via Docker, extracts the binary from the image, uploads it to the GCE VM, keeps a rollback copy of the previous binary, restarts the server, and verifies it came up. Do not build on the VM directly (e2-micro takes 40+ minutes).

For local Docker testing:
```bash
docker build -t webtransport-arena .
docker run -p 8080:8080 -p 4433:4433/udp -e WT_PORT=4433 webtransport-arena
```

The image defaults to `WT_PORT=443` (production), so override it when you want the container to listen on 4433 -- the port is baked into the served HTML, so the container port and the published port must match.
