# Agar.io Clone

A faithful multiplayer recreation of [agar.io](https://agar.io) built on WebTransport (HTTP/3 + QUIC). Rust server, vanilla JS client, no frameworks.

![Agar.io gameplay](screenshot.png)

## Play

**Live:** https://34.10.23.32:8080 (accept the self-signed cert warning)

**Local:**
```bash
cargo run
# open https://localhost:8080
```

## Features

**Gameplay**
- Eat pellets and smaller players to grow
- Split into up to 16 cells to chase or escape (cells merge after 30s)
- Eject mass to feed viruses or bait opponents
- Viruses explode large players into fragments; feed a virus 7 ejected masses to spawn a new one
- Mass decays over time above 200 -- stay active or shrink
- 20 AI bots per room fill empty servers (flee, chase, seek pellets, wander)
- Random spawn positions across the 5000x5000 map
- Death spectating -- briefly follow your killer's camera before the death screen

**Networking**
- Authoritative server at 20 Hz tick rate
- Client-side prediction with server reconciliation (rollback unconfirmed inputs)
- Frame-rate-independent exponential smoothing for other players
- Adaptive interpolation delay (adjusts to jitter)
- Input redundancy (last 3 inputs sent per packet to handle loss)
- Delta-encoded pellet updates over reliable stream
- Reconnection with 30-second grace period (preserves your cells)

**UI/HUD**
- Leaderboard (top 10, shows your rank if outside top 10)
- Kill feed with timed fade-out
- Minimap with player position indicator
- Score display and peak score on death
- Network stats: RTT, packet loss %, interpolation delay
- Server performance: tick load %, tick duration, memory, player count
- Lobby screen with name and room selection
- Wobble/jelly cell physics for visual flair

## Controls

| Input | Action |
|-------|--------|
| **Mouse** | Move toward cursor |
| **Space** | Split |
| **W** | Eject mass |
| **Touch** | Drag to move (mobile) |
| **Split / Eject buttons** | On-screen buttons on touch devices |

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
| HTTPS | axum + axum-server (TLS) |
| Transport | WebTransport over QUIC (datagrams + bidi streams) |
| Client | Vanilla JS, Canvas 2D, inline in single HTML file |
| Cert | Self-signed ECDSA, SHA-256 hash pinned via `serverCertificateHashes` |
| Deployment | Docker cross-compile (linux/amd64), GCE e2-micro |

## Architecture

```
Browser (vanilla JS, Canvas 2D)       Rust Server (authoritative, 20 Hz)
──────────────────────────────        ─────────────────────────────────────
Mouse direction + actions  ─datagram→  Apply inputs, move cells
  [i8 dir_x, i8 dir_y, u8 actions]    Eat logic (pellets, players, ejected)
  + seq number + snapshot ack          Split/merge/eject physics
                                       Virus interaction (pop + feed)
                                       Bot AI (flee/chase/seek/wander)
                                       Mass decay
                                       Build per-client viewport snapshot

Parse binary snapshot     ←─datagram─  Tagged entity format:
  → reconcile own cells (rollback)       cells, ejected, viruses,
  → interpolate other players            leaderboard, self-state,
  → render at 60fps                      server stats

Pellet map (local)        ←──stream──  Delta-encoded pellet spawn/eat
Kill feed, names, events  ←──stream──  Reliable delivery via bidi stream
```

The server is a single Rust binary (`src/main.rs`) with the client (`index.html`) embedded at compile time via `include_str!`. No build step for the client. See `CLAUDE.md` for the full protocol specification and deployment details.

## Configuration

| Env var | Default | Description |
|---------|---------|-------------|
| `WT_PORT` | `4433` | WebTransport (QUIC/UDP) port. Production uses 443. |
| `HTTP_PORT` | `8080` | HTTPS server port |
| `WT_HOST` | `localhost` | Hostname for self-signed cert SAN |

## Deployment

```bash
./deploy.sh    # builds via Docker, uploads binary, restarts server (~45s with warm cache)
```

The deploy script cross-compiles for linux/amd64 via Docker, uploads the binary to the GCE VM, and restarts the server. Do not build on the VM directly (e2-micro takes 40+ minutes).

For local Docker testing:
```bash
docker build -t webtransport-arena .
docker run -p 8080:8080 -p 4433:4433/udp webtransport-arena
```
