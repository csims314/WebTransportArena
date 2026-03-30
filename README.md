# WebTransport Arena

Multiplayer top-down shooter over WebTransport (HTTP/3 + QUIC) in Rust. Implements professional game networking patterns in ~1000 lines.

![WebTransport Arena gameplay](screenshot.png)

## Run

```bash
cargo run
```

Open http://localhost:8080 in Chrome/Edge. Enter a room name and click Join.

## Controls

- **WASD / Arrow Keys** — Move
- **Space** — Shoot (fires in movement direction)
- **Enter** — Focus chat input

## Networking Architecture

```
Browser (vanilla JS)              Rust Server (authoritative)
────────────────────              ─────────────────────────────
Input bitmask (1B) ──datagram──→  Store input + sequence number
  + sequence number (4B)          Estimate client RTT from ack
  + snapshot ack (4B)
                                  20 Hz tick loop per room:
                                    apply inputs (normalized movement)
                                    spawn projectiles (edge-detect shoot)
                                    lag compensation (rewind hit detection)
                                    move projectiles + collision detection
                                    push position history
                                    build per-client snapshot (visibility filter)
                                    send via watch channel (latest-only)

Parse binary snapshot ←─datagram─ Per-client filtered snapshot
  → reconcile self (rollback)
  → buffer for interpolation
  → track RTT + packet loss
```

## Networking Features

| Feature | Description |
|---------|-------------|
| **Server-authoritative game loop** | Server owns all state; clients send inputs, not positions |
| **Client-side prediction** | Local movement applied immediately for zero-latency feel |
| **Server reconciliation (rollback)** | On snapshot, replay unconfirmed inputs from server state |
| **Entity interpolation buffer** | Others rendered 100ms behind with lerp between snapshots |
| **Jitter buffer** | Interpolation buffer absorbs network timing variance |
| **Lag compensation** | New projectiles checked against historical positions (rewound by client RTT) |
| **Interest management** | Per-client snapshots filtered by visibility radius |
| **Connection quality HUD** | RTT, packet loss %, buffer depth displayed in-game |
| **Binary protocol** | Compact LE binary snapshots (23B/player, 10B/projectile) |
| **Snapshot prioritization** | Watch channels ensure clients always get the latest state |
| **Rooms** | Independent game instances with separate state and simulation |

## Binary Snapshot Format

```
Header:    [u32 tick]
Players:   [u16 count] [per: u16 id, f32 x, f32 y, f32 fx, f32 fy, u8 flags, u32 last_input_seq] = 23B each
Projectiles: [u16 count] [per: u16 owner, f32 x, f32 y] = 10B each
```

## Configuration

| Env var | Default | Description |
|---------|---------|-------------|
| `WT_PORT` | 4433 | WebTransport (QUIC) port |
| `HTTP_PORT` | 8080 | HTTP server port |

## Deployment

Self-signed certificates are generated automatically for local development. For production:

1. Obtain TLS certificates (e.g., Let's Encrypt)
2. Ensure UDP port is open (QUIC requires UDP, many cloud providers block it by default)
3. Remove `serverCertificateHashes` from the client — real certs don't need hash pinning
4. Consider AWS Lightsail, DigitalOcean, or GCE (ensure UDP port 4433 is open in the firewall)

## Future Optimizations

- **Delta compression** — Only send changed entities since last acknowledged snapshot
- **Adaptive tick rate** — Lower tick rate for idle rooms to save CPU
- **Unidirectional streams** — Separate game events from chat to avoid head-of-line blocking
- **Predictive projectiles** — Client-side projectile spawning for instant visual feedback
