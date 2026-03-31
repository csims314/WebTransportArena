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

## Controls

- **Mouse** — Move toward cursor
- **Space** — Split
- **W** — Eject mass
- **Touch** — Supported on mobile (on-screen buttons for split/eject)

## Features

- Eat pellets and smaller players to grow
- Split into multiple cells to chase or escape
- Eject mass to feed viruses or bait opponents
- Viruses explode large players into fragments
- Mass decays over time — stay active or shrink
- 20 AI bots per room fill empty servers
- Leaderboard, kill feed, minimap, score display
- Server performance HUD (tick load, memory, player count)
- Reconnection with grace period
- Mobile touch support (iOS Safari 26.4+, Chrome Android)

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

## Tech Stack

| Component | Technology |
|-----------|------------|
| Server | Rust, tokio, wtransport 0.6 |
| HTTPS | axum + axum-server (TLS) |
| Transport | WebTransport over QUIC (datagrams + bidi streams) |
| Client | Vanilla JS, Canvas 2D, inline in single HTML file |
| Cert | Self-signed ECDSA, SHA-256 hash pinned via `serverCertificateHashes` |
| Deployment | Docker cross-compile (linux/amd64), GCE e2-micro |

## Browser Support

| Browser | Status |
|---------|--------|
| Chrome / Edge (desktop) | Supported |
| Chrome (Android 108+) | Supported |
| Safari 26.4+ (macOS / iOS / iPadOS) | Supported |
| Firefox | WebTransport works, but `serverCertificateHashes` unsupported (needs real certs) |

## Configuration

| Env var | Default | Description |
|---------|---------|-------------|
| `WT_PORT` | `4433` | WebTransport (QUIC/UDP) port. Production uses 443. |
| `HTTP_PORT` | `8080` | HTTPS server port |
| `WT_HOST` | `localhost` | Hostname for self-signed cert SAN |

## Deployment

```bash
./deploy.sh    # builds via Docker, uploads binary, restarts server (~2.5 min)
```

See `CLAUDE.md` for full deployment docs.
