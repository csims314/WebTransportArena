# 🌲 Forest Run

A cartoon-forest battle royale over WebTransport (HTTP/3 + QUIC). Drop into a 7000×7000 forest, pick one of 8 classes, and survive a shrinking storm. Rust server, vanilla JS client, no frameworks, no build step.

The game is a port of [forest-run](https://github.com/Acherchu/forest-run) onto server-authoritative networking. Upstream simulates everything in the browser and syncs peers through PlayroomKit, electing one peer as "authority" for bots and the storm. Here the server owns the whole simulation — so there is no authority election, no host migration, and no trusting a peer's combat results.

## Play

**Live:** https://34.10.23.32:8080 (accept the self-signed cert warning once)

**Local:**
```bash
cargo run
# open https://localhost:8080

# Recommended for development: reuse the cert across restarts so the browser
# security exception survives a rebuild, and cut the bot count down.
WT_CERT_DIR=.dev-cert MIN_PLAYERS=6 cargo run
```

## Controls

| Input | Action |
|-------|--------|
| **WASD** / arrow keys | Move |
| **Mouse** | Aim (independent of movement) |
| **Space** / left click | Basic attack |
| **Q** / **E** / **R** | Class abilities |
| **Touch** | Left half of the screen is a virtual stick; right half aims and attacks |

**Objective:** be the last one standing. The safe zone shrinks every 15 seconds and everything outside it takes damage, so the map is always pushing you toward a fight.

## Classes

Every class has a basic attack plus a three-ability kit on Q / E / R. Stats are forest-run's, verbatim.

| Class | HP | ATK | Q | E | R |
|---|---|---|---|---|---|
| 🧙 Wizard | 100 | 9 | Arcane Beam | Frost Nova | Heal Circle |
| 🛡️ Tank | 170 | 6 | Ground Slam | Guardian Dome | Rally |
| 💥 Glass Cannon | 60 | 14 | Blade Beam | Blink Strike | Meteor |
| 🏹 Ranger | 90 | 9 | Triple Shot | Roll | Arrow Volley |
| ❄️ Cryomancer | 85 | 9 | Ice Lance | Frost Nova | Ice Wall |
| ⚔️ Blademaster | 100 | 11 | Whirlwind | Lunge | Parry |
| 🤖 Engineer | 100 | 8 | Turret | Overshield | Airstrike |
| ☀️ Paladin | 145 | 8 | Hammer Smash | Divine Shield | Sanctuary |

Ranged classes fire projectiles; melee classes swing in a forward arc. Shields fully absorb a hit (but not storm damage), slows cut movement to 45%, and health regenerates after 5 seconds without taking damage.

Abilities are built from a small set of reusable primitives — projectile fans, novas, beams, dashes, heals, shields and whirls — rather than one bespoke implementation each. Adding a class is a table entry.

## The storm

- A circular safe zone shrinks every 15 seconds toward a **randomised focus point**, so no two cycles end in the same place.
- Outside it you lose 7 HP/sec.
- Once fully closed the zone holds briefly, then **reopens**. This is a persistent room with no match end, so a one-way collapse would leave the map permanently uninhabitable. Full cycle is about 2m15s.
- Bots caught outside abandon whatever they were chasing and run for the centre.
- The current edge is drawn solid and the incoming edge dashed, both in-world and on the minimap.

## Networking

This is the part upstream can't do, because every peer there simulates the whole world.

- **Authoritative server** at 20 Hz. Clients send input; the server owns all movement, combat and death.
- **Quantised binary snapshots** with a hard 1150-byte MTU budget. Positions are i16 offsets from the camera at ¼-unit precision; angles are one byte.
- **Interest management** — only entities within 1400 units are sent, sorted nearest-first so the MTU cap drops the least relevant first.
- **Client-side prediction with rollback reconciliation.** Your own movement is predicted locally in whole server ticks and replayed against each snapshot; corrections are absorbed as a decaying offset (100 ms halflife) rather than snapping.
- **Shared interpolation clock** — remote players are rendered at a single instant in server time (100 ms behind), not each chasing the latest snapshot at its own rate. Extrapolates up to 150 ms when snapshots dry up instead of freezing then jumping.
- **Input redundancy.** The last few inputs ride along in every datagram, and every action bit is edge-triggered and OR-ed across unapplied entries — one lost datagram can't swallow an attack or a cast.
- **Tagged entity format** (type + count + per-entity size) so unknown sections are skipped, making protocol additions backward-compatible.
- **Seeded scenery.** ~1900 trees, bushes, rocks and flowers are grown client-side from a single seed sent on join — 12 bytes instead of a payload, and every client draws an identical forest.
- **Reconnection** with a 30-second grace period; your character survives the drop.
- Server-side rate limits on datagrams and stream messages, room caps, and name/message length caps.

## HUD

Health bar, ability bar with cooldown sweeps, floating damage numbers (crits called out), kill feed, alive counter, storm countdown with an in-storm warning, and a minimap showing both storm rings and your position.

## Environment variables

| Env var | Default | Description |
|---|---|---|
| `WT_PORT` | `4433` | WebTransport (QUIC/UDP) port. Production uses 443 so mobile carriers don't block it. |
| `HTTP_PORT` | `8080` | HTTPS game page port |
| `WT_HOST` | `localhost` | Extra hostname in the cert SANs |
| `MIN_PLAYERS` | `50` | Players kept in a room, topped up with bots |
| `WT_CERT_DIR` | *(unset)* | Persist the self-signed cert here and reuse it across restarts. Without it the cert regenerates every start, which invalidates the browser's security exception. |

## Debug dashboard

At `/debug`: tick duration, entity counts, and bandwidth charts over the last 60 seconds, plus live stats for tick time, memory and uptime.

## Browser support

| Browser | Status |
|---------|--------|
| Chrome / Edge (desktop) | Supported |
| Chrome (Android 108+) | Supported |
| Safari 26.4+ (macOS / iOS / iPadOS) | Supported |
| Firefox | WebTransport works, but `serverCertificateHashes` is unsupported (needs a real cert) |

## Not yet ported

The 12 unlockable classes, the 10-boss ladder, achievements, the battle pass, the party system, and structure interiors with loot. These sit on top of the core loop; the class table and ability primitives are where the first two would go.
