// Forest-run simulation. Currently compiled alongside the agar simulation while the
// crossover is wired up; agar's mass model is what `tick_room()` still runs.
mod sim;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use axum::{response::Html, routing::get, Router};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, watch};
use wtransport::{Endpoint, Identity, ServerConfig};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(0);

// --- Bandwidth tracking ---
static BYTES_SENT: AtomicU64 = AtomicU64::new(0);
static BYTES_RECV: AtomicU64 = AtomicU64::new(0);

// --- Tick profiling ring buffer ---
const TICK_LOG_CAP: usize = 1200; // 60 seconds at 20Hz

struct TickSample {
    tick: u32,
    duration_us: u32,
    players: u16,
    cells: u16,
    ejected: u16,
    mem_kb: u32,
    wall_ms: u64, // milliseconds since server start
    bytes_sent: u64, // cumulative bytes sent at this tick
    bytes_recv: u64, // cumulative bytes received at this tick
}

struct TickLog {
    samples: Mutex<Vec<TickSample>>,
    start: std::time::Instant,
}

impl TickLog {
    fn new() -> Self {
        Self { samples: Mutex::new(Vec::with_capacity(TICK_LOG_CAP)), start: std::time::Instant::now() }
    }
    fn push(&self, tick: u32, duration_us: u32, players: u16, cells: u16, ejected: u16, mem_kb: u32) {
        let wall_ms = self.start.elapsed().as_millis() as u64;
        let bytes_sent = BYTES_SENT.load(Ordering::Relaxed);
        let bytes_recv = BYTES_RECV.load(Ordering::Relaxed);
        let mut buf = self.samples.lock().unwrap();
        if buf.len() >= TICK_LOG_CAP { let excess = buf.len() - TICK_LOG_CAP + 1; buf.drain(..excess); }
        buf.push(TickSample { tick, duration_us, players, cells, ejected, mem_kb, wall_ms, bytes_sent, bytes_recv });
    }
    fn to_json(&self) -> String {
        let buf = self.samples.lock().unwrap();
        let mut out = String::from("[");
        for (i, s) in buf.iter().enumerate() {
            if i > 0 { out.push(','); }
            out.push_str(&format!(
                "[{},{},{},{},{},{},{},{},{}]",
                s.tick, s.duration_us, s.players, s.cells, s.ejected, s.mem_kb, s.wall_ms,
                s.bytes_sent, s.bytes_recv
            ));
        }
        out.push(']');
        out
    }
}

static TICK_LOG: std::sync::OnceLock<TickLog> = std::sync::OnceLock::new();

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

// --- Constants ---


const TICK_MS: u64 = sim::TICK_MS;
const MAP_W: f32 = sim::WORLD_W;
const MAP_H: f32 = sim::WORLD_H;

// --- Storm (shrinking safe zone, ported from forest-run) ---
// Damage is flat HP per second here, exactly as upstream, because the forest-run
// simulation actually has HP. (The earlier agar build had to scale it by mass.)
const STORM_PERIOD_TICKS: u32 = 300;   // 15s at 20Hz between shrinks (forest-run's STORM_PERIOD)
const STORM_SHRINK_STEP: f32 = 560.0;  // radius removed per period
const STORM_MIN_RADIUS: f32 = 500.0;   // final safe zone
const STORM_CENTER_PULL: f32 = 0.6;    // each shrink pulls the centre this far toward the focus
const STORM_R_SPEED: f32 = 13.0;       // radius units/tick (forest-run's 260 px/s)
const STORM_C_SPEED: f32 = 11.0;       // centre units/tick (forest-run's 220 px/s)
const STORM_DPS: f32 = 7.0;            // forest-run's STORM_DPS
const SPAWN_STORM_MARGIN: f32 = 200.0; // keep spawns this far inside the safe zone edge

// --- Snapshot entity tags ---
const ENTITY_END: u8 = 0;
const ENTITY_ACTOR: u8 = 1;      // 10 bytes: [u16 id, i16 dx, i16 dy, u8 class, u8 hp_pct, u8 flags, u8 face]
const ENTITY_PROJECTILE: u8 = 2; // 6 bytes:  [i16 dx, i16 dy, u8 kind, u8 face]
const ENTITY_AREA: u8 = 3;       // 8 bytes:  [i16 dx, i16 dy, u16 radius, u8 kind, u8 life_pct]
const ENTITY_SELF: u8 = 7;       // 16 bytes: see build_snapshots()

// Actor flag bits, mirrored on the client
const AF_ALIVE: u8 = 1;
const AF_HURT: u8 = 2;
const AF_SHIELD: u8 = 4;
const AF_SLOW: u8 = 8;
const AF_WHIRL: u8 = 16;
const AF_SWING: u8 = 32;
const AF_BOT: u8 = 64;

const SNAP_MTU_BUDGET: usize = 1150; // hard cap: leave room for QUIC/UDP overhead
/// Only send entities within this radius of the camera. Upstream forest-run has no
/// interest management at all â€” it can't, because every peer simulates everything.
const VIEW_RADIUS: f32 = 1400.0;

const CLIENT_TIMEOUT_TICKS: u32 = 200;
const RESPAWN_TICKS: u32 = sim::RESPAWN_TICKS;
const RECONNECT_GRACE_TICKS: u32 = 600;
const MAX_DGRAMS_PER_SEC: u32 = 60;
const MAX_INPUT_REDUNDANCY: usize = 10;
/// Bytes per redundant input entry: [i8 dirX, i8 dirY, u8 aim, u8 actions]
const INPUT_ENTRY_BYTES: usize = 4;

// Security limits
const MAX_ROOM_NAME_LEN: usize = 32;
const MAX_ROOMS: usize = 100;
const MAX_PLAYER_NAME_LEN: usize = 20;
const MAX_CHAT_MSG_LEN: usize = 200;
const MAX_STREAM_BUFFER: usize = 65536; // 64 KB leftover buffer cap
const STREAM_MSG_RATE_TICKS: u32 = 4;   // min ticks (200ms) between stream messages per client

// Bots. Overridable via the MIN_PLAYERS env var â€” forest-run drops 50 into a match.
fn min_players() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        std::env::var("MIN_PLAYERS").ok().and_then(|s| s.parse().ok()).unwrap_or(50)
    })
}

const BOT_NAMES: &[&str] = &[
    "Warrior", "Demon", "Viper", "Storm", "Blade", "Knight", "Fury", "Wizard",
    "Tiger", "Shark", "Goblin", "Raptor", "Falcon", "Wolf", "Hunter", "Rogue",
    "Reaper", "Vandal", "Nomad", "Ranger", "Cinder", "Frost", "Talon", "Ember",
];

fn process_rss_kb() -> u32 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(s) = std::fs::read_to_string("/proc/self/statm") {
            if let Some(pages) = s.split_whitespace().nth(1) {
                if let Ok(p) = pages.parse::<u64>() {
                    return (p * 4) as u32; // 4 KB pages
                }
            }
        }
    }
    0
}

/// Positions are sent as i16 offsets from the camera at 1/4-unit precision.
fn quantize_pos(offset: f32) -> i16 {
    (offset * 4.0).clamp(-32768.0, 32767.0) as i16
}

/// Angle -> u8. 1.4 degrees of resolution, which is far finer than a character sprite
/// facing can show.
fn quantize_angle(a: f32) -> u8 {
    let mut t = a % std::f32::consts::TAU;
    if t < 0.0 {
        t += std::f32::consts::TAU;
    }
    ((t / std::f32::consts::TAU) * 255.0) as u8
}

// Shrinking safe zone. Current (cx, cy, r) chases the target (tcx, tcy, tr) at a capped
// rate, so the edge slides instead of teleporting on each shrink. Both are sent to
// clients, which reproduce the same easing locally between updates.
struct Storm {
    cx: f32,
    cy: f32,
    r: f32,
    tcx: f32,
    tcy: f32,
    tr: f32,
    timer: u32,
    // Where this cycle's final zone lands. Forest-run always converges on the map centre
    // because its P2P peers had to agree without a server; we're authoritative and
    // broadcast the centre, so each cycle can pick a fresh spot.
    focus_x: f32,
    focus_y: f32,
}

impl Storm {
    fn new() -> Self {
        let (cx, cy) = (MAP_W / 2.0, MAP_H / 2.0);
        // Start large enough to cover the whole map â€” no storm anywhere at t=0.
        let r = (cx * cx + cy * cy).sqrt();
        let margin = STORM_MIN_RADIUS * 1.5;
        let focus_x = margin + rand_f32() * (MAP_W - margin * 2.0);
        let focus_y = margin + rand_f32() * (MAP_H - margin * 2.0);
        Self { cx, cy, r, tcx: cx, tcy: cy, tr: r, timer: STORM_PERIOD_TICKS, focus_x, focus_y }
    }

    fn contains(&self, x: f32, y: f32) -> bool {
        let dx = x - self.cx;
        let dy = y - self.cy;
        dx * dx + dy * dy <= self.r * self.r
    }

    // Advance the shrink timer, then ease current toward target.
    // Returns (announced_a_shrink, reopened).
    fn step(&mut self) -> (bool, bool) {
        let mut shrank = false;
        let mut reopened = false;
        self.timer = self.timer.saturating_sub(1);
        if self.timer == 0 {
            self.timer = STORM_PERIOD_TICKS;
            if self.tr > STORM_MIN_RADIUS + 1.0 {
                self.tr = (self.tr - STORM_SHRINK_STEP).max(STORM_MIN_RADIUS);
                self.tcx += (self.focus_x - self.tcx) * STORM_CENTER_PULL;
                self.tcy += (self.focus_y - self.tcy) * STORM_CENTER_PULL;
                shrank = true;
            } else {
                // Fully closed. Forest-run ends the match here; this is a persistent room
                // with no match lifecycle, so the zone reopens instead of leaving the map
                // permanently uninhabitable.
                *self = Storm::new();
                reopened = true;
            }
        }
        let dr = self.tr - self.r;
        self.r += dr.signum() * dr.abs().min(STORM_R_SPEED);
        let dx = self.tcx - self.cx;
        self.cx += dx.signum() * dx.abs().min(STORM_C_SPEED);
        let dy = self.tcy - self.cy;
        self.cy += dy.signum() * dy.abs().min(STORM_C_SPEED);
        (shrank, reopened)
    }
}

struct World {
    sim: sim::Sim,
    storm: Storm,
}

impl World {
    fn new() -> Self {
        let seed = (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(12345))
            | 1;
        Self { sim: sim::Sim::new(seed), storm: Storm::new() }
    }
}

// xorshift PRNG â€” no external dependency, and nothing here needs to be reproducible.
fn rand_f32() -> f32 {
    use std::cell::Cell as StdCell;
    thread_local! {
        static SEED: StdCell<u32> = StdCell::new(0x9E3779B9);
    }
    SEED.with(|s| {
        let mut x = s.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        s.set(x);
        (x as u32 as f32) / (u32::MAX as f32)
    })
}

// Find a spawn position clear of other actors and always INSIDE the safe zone. Sampling
// the whole map would be an instant death sentence once the zone has shrunk.
fn safe_spawn_pos(actors: &HashMap<u64, sim::Actor>, storm: &Storm, min_dist: f32) -> (f32, f32) {
    let margin = 60.0;
    let min_dist_sq = min_dist * min_dist;
    let usable_r = (storm.r - SPAWN_STORM_MARGIN).max(0.0);
    let sample = || {
        if usable_r <= 1.0 {
            return (
                storm.cx.clamp(margin, MAP_W - margin),
                storm.cy.clamp(margin, MAP_H - margin),
            );
        }
        let a = rand_f32() * std::f32::consts::TAU;
        let rr = usable_r * rand_f32().sqrt(); // uniform over the disc
        (
            (storm.cx + a.cos() * rr).clamp(margin, MAP_W - margin),
            (storm.cy + a.sin() * rr).clamp(margin, MAP_H - margin),
        )
    };
    let mut best_pos = sample();
    let mut best_min_d = 0.0f32;
    for _ in 0..20 {
        let (x, y) = sample();
        let mut closest = f32::MAX;
        for a in actors.values() {
            if !a.alive {
                continue;
            }
            let dx = x - a.x;
            let dy = y - a.y;
            closest = closest.min(dx * dx + dy * dy);
        }
        if closest > min_dist_sq {
            return (x, y);
        }
        if closest > best_min_d {
            best_min_d = closest;
            best_pos = (x, y);
        }
    }
    best_pos
}

struct Session {
    id: u64,
    name: String,
    room_name: String,
    disconnected_tick: Option<u32>,
}

type Sessions = Arc<RwLock<HashMap<String, Session>>>;

struct ClientHandle {
    snap_tx: watch::Sender<Vec<u8>>,
    rewind_ticks: f32,
    last_active_tick: u32,
    dgram_count: u32,
    rate_window_tick: u32,
    generation: u64, // unique per-connection, prevents stale cleanup from removing new handles
}

struct Room {
    #[allow(dead_code)]
    name: String,
    world: Mutex<World>,
    clients: Mutex<HashMap<u64, ClientHandle>>,
    event_tx: broadcast::Sender<(u64, String)>,
    tick_count: AtomicU32,
    last_tick_us: AtomicU32, // smoothed tick duration in microseconds
    peak_tick_us: AtomicU32, // peak tick duration (reset every stats send)
}

impl Room {
    fn new(name: &str) -> Self {
        let (event_tx, _) = broadcast::channel(256);
        Self {
            name: name.to_string(),
            world: Mutex::new(World::new()),
            clients: Mutex::new(HashMap::new()),
            event_tx,
            tick_count: AtomicU32::new(0),
            last_tick_us: AtomicU32::new(0),
            peak_tick_us: AtomicU32::new(0),
        }
    }
}

type Rooms = Arc<RwLock<HashMap<String, Arc<Room>>>>;

// --- Spatial grid for collision detection ---

fn reap_stale_clients(room: &Room, sessions: &Sessions) {
    let tick = room.tick_count.load(Ordering::Relaxed);

    let stale: Vec<u64> = {
        let clients = room.clients.lock().unwrap();
        clients.iter()
            .filter(|(_, c)| tick.saturating_sub(c.last_active_tick) > CLIENT_TIMEOUT_TICKS)
            .map(|(&id, _)| id)
            .collect()
    };
    if !stale.is_empty() {
        let world = room.world.lock().unwrap();
        let mut clients = room.clients.lock().unwrap();
        for &id in &stale {
            if clients.get(&id).map_or(false, |c| tick.saturating_sub(c.last_active_tick) > CLIENT_TIMEOUT_TICKS) {
                let name = world.sim.actors.get(&id).map(|p| p.name.as_str()).unwrap_or("?");
                println!("Client {id} ({name}) timed out (grace period started)");
                clients.remove(&id);
                let mut sess = sessions.write().unwrap();
                for s in sess.values_mut() {
                    if s.id == id && s.disconnected_tick.is_none() {
                        s.disconnected_tick = Some(tick);
                    }
                }
            }
        }
    }

    let expired: Vec<(u64, String)> = {
        let sess = sessions.read().unwrap();
        sess.values()
            .filter(|s| s.disconnected_tick
                .map_or(false, |dt| tick.saturating_sub(dt) > RECONNECT_GRACE_TICKS))
            .map(|s| (s.id, s.name.clone()))
            .collect()
    };
    if !expired.is_empty() {
        let mut world = room.world.lock().unwrap();
        let mut sess = sessions.write().unwrap();
        for (id, name) in &expired {
            if world.sim.actors.remove(id).is_some() {
                let _ = room.event_tx.send((u64::MAX, format!("!event:leave:{name}")));
                println!("Client {id} ({name}) grace period expired, removed");
            }
            sess.retain(|_, s| s.id != *id);
        }
    }
}

fn get_or_create_room(rooms: &Rooms, name: &str) -> Option<Arc<Room>> {
    let name = &name[..name.len().min(MAX_ROOM_NAME_LEN)];
    if let Some(room) = rooms.read().unwrap().get(name) { return Some(Arc::clone(room)); }
    let mut w = rooms.write().unwrap();
    if w.len() >= MAX_ROOMS && !w.contains_key(name) { return None; }
    Some(w.entry(name.to_string())
        .or_insert_with(|| Arc::new(Room::new(name))).clone())
}

// --- Simulation ---


// --- Simulation tick ---

fn tick_room(room: &Room) {
    let tick = room.tick_count.fetch_add(1, Ordering::Relaxed);
    let mut world = room.world.lock().unwrap();
    if world.sim.actors.is_empty() {
        return;
    }

    // 1. Storm
    let (shrank, reopened) = world.storm.step();
    if shrank {
        let _ = room.event_tx.send((u64::MAX, "!event:storm".to_string()));
    }
    if reopened {
        let _ = room.event_tx.send((u64::MAX, "!event:storm_reset".to_string()));
    }
    if tick % 10 == 7 {
        let s = &world.storm;
        let _ = room.event_tx.send((
            u64::MAX,
            format!(
                "!storm:{}:{}:{}:{}:{}:{}:{}",
                s.cx as i32, s.cy as i32, s.r as i32,
                s.tcx as i32, s.tcy as i32, s.tr as i32, s.timer
            ),
        ));
    }

    // 2. Bot AI, then the simulation itself. The storm predicate is passed in so the
    // sim module stays independent of how the zone shrinks.
    let (scx, scy) = (world.storm.cx, world.storm.cy);
    let storm_snapshot = Storm {
        cx: world.storm.cx, cy: world.storm.cy, r: world.storm.r,
        tcx: world.storm.tcx, tcy: world.storm.tcy, tr: world.storm.tr,
        timer: world.storm.timer, focus_x: world.storm.focus_x, focus_y: world.storm.focus_y,
    };
    let contains = move |x: f32, y: f32| storm_snapshot.contains(x, y);
    world.sim.step_bots(&contains, scx, scy);
    world.sim.step(tick, &contains, STORM_DPS);

    // 3. Combat events -> kill feed + floating damage numbers on the reliable stream.
    let events: Vec<(u64, u64, f32, bool, bool, f32, f32)> = world
        .sim
        .events
        .iter()
        .map(|e| (e.victim, e.attacker, e.amount, e.crit, e.fatal, e.x, e.y))
        .collect();
    for (victim, attacker, amount, crit, fatal, x, y) in events {
        // Damage numbers are frequent, so they ride a compact message.
        let _ = room.event_tx.send((
            u64::MAX,
            format!(
                "!dmg:{}:{}:{}:{}:{}",
                victim as u16, amount.round() as i32,
                if crit { 1 } else { 0 }, x as i32, y as i32
            ),
        ));
        if fatal {
            let vname = world.sim.actors.get(&victim).map(|a| a.name.clone()).unwrap_or_default();
            if attacker == u64::MAX {
                let _ = room.event_tx.send((u64::MAX, format!("!event:storm_kill:{vname}")));
            } else {
                let aname = world.sim.actors.get(&attacker).map(|a| a.name.clone()).unwrap_or_default();
                let _ = room.event_tx.send((u64::MAX, format!("!event:kill:{aname}:{vname}")));
            }
            let _ = room.event_tx.send((u64::MAX, format!("!dead:{victim}")));
        }
    }

    // 4. Respawn bots after their timer; humans respawn on request.
    let due: Vec<u64> = world
        .sim
        .actors
        .values()
        .filter(|a| !a.alive && a.team == sim::Team::Bot && tick.saturating_sub(a.death_tick) > RESPAWN_TICKS)
        .map(|a| a.id)
        .collect();
    for id in due {
        let (sx, sy) = safe_spawn_pos(&world.sim.actors, &world.storm, 260.0);
        if let Some(a) = world.sim.actors.get_mut(&id) {
            a.respawn(sx, sy);
        }
    }

    // 5. Bot population
    let alive_bots = world
        .sim
        .actors
        .values()
        .filter(|a| a.team == sim::Team::Bot)
        .count();
    let humans = world
        .sim
        .actors
        .values()
        .filter(|a| a.team == sim::Team::Player)
        .count();
    let want = min_players().saturating_sub(humans);
    if alive_bots < want {
        for _ in alive_bots..want {
            let bot_id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let name = BOT_NAMES[bot_id as usize % BOT_NAMES.len()].to_string();
            let class = sim::Class::from_id((rand_f32() * sim::Class::COUNT as f32) as u8 % sim::Class::COUNT);
            let (sx, sy) = safe_spawn_pos(&world.sim.actors, &world.storm, 260.0);
            let bot = sim::Actor::new(bot_id, name.clone(), class, sim::Team::Bot, sx, sy);
            let _ = room.event_tx.send((u64::MAX, format!("!name:{bot_id}:{name}")));
            world.sim.actors.insert(bot_id, bot);
        }
    } else if alive_bots > want {
        let extra: Vec<u64> = world
            .sim
            .actors
            .values()
            .filter(|a| a.team == sim::Team::Bot)
            .take(alive_bots - want)
            .map(|a| a.id)
            .collect();
        for id in extra {
            world.sim.actors.remove(&id);
        }
    }

    // 6. Leaderboard: forest-run ranks by who is still standing, so alive-first then HP.
    if tick % 10 == 3 {
        let mut l: Vec<(u64, bool, f32)> = world
            .sim
            .actors
            .values()
            .map(|a| (a.id, a.alive, a.hp))
            .collect();
        l.sort_by(|a, b| b.1.cmp(&a.1).then(b.2.partial_cmp(&a.2).unwrap()));
        l.truncate(10);
        let mut msg = String::from("!leaders:");
        for (id, alive, hp) in &l {
            msg.push_str(&format!("{}:{}:{};", *id as u16, if *alive { 1 } else { 0 }, *hp as u32));
        }
        let _ = room.event_tx.send((u64::MAX, msg));
        let _ = room.event_tx.send((u64::MAX, format!("!alive:{}", world.sim.alive_count())));
    }

    // 7. Server stats for the debug dashboard
    if tick % 20 == 0 {
        let tick_us = room.last_tick_us.load(Ordering::Relaxed);
        let peak_us = room.peak_tick_us.load(Ordering::Relaxed);
        let budget_bps = (tick_us * 100) / (TICK_MS as u32 * 1000);
        let client_count = room.clients.lock().unwrap().len() as u16;
        let bots = world.sim.actors.values().filter(|a| a.team == sim::Team::Bot).count() as u16;
        let _ = room.event_tx.send((
            u64::MAX,
            format!(
                "!stats:{}:{}:{}:{}:{}:{}:{}:{}:{}",
                tick_us, world.sim.actors.len(), budget_bps, process_rss_kb(), peak_us,
                world.sim.projectiles.len(), world.sim.areas.len(), client_count, bots
            ),
        ));
    }

    build_snapshots(room, &world, tick);
}

/// Per-client binary snapshot, viewport-culled and capped to the MTU budget.
fn build_snapshots(room: &Room, world: &World, tick: u32) {
    let mut clients = room.clients.lock().unwrap();
    let mut buf: Vec<u8> = Vec::with_capacity(SNAP_MTU_BUDGET);

    for (&client_id, handle) in clients.iter_mut() {
        let me = world.sim.actors.get(&client_id);
        let (cam_x, cam_y) = match me {
            Some(a) => (a.x, a.y),
            None => (MAP_W / 2.0, MAP_H / 2.0),
        };

        buf.clear();
        buf.extend_from_slice(&tick.to_le_bytes());
        buf.extend_from_slice(&cam_x.to_le_bytes());
        buf.extend_from_slice(&cam_y.to_le_bytes());

        // Self-state first â€” reconciliation and the HUD both depend on it, so it is
        // never culled.
        buf.push(ENTITY_SELF);
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.push(16);
        buf.extend_from_slice(&(client_id as u16).to_le_bytes());
        match me {
            Some(a) => {
                let kit = a.class.kit();
                let cd = |i: usize| -> u8 {
                    if kit[i].cooldown <= 0.0 {
                        0
                    } else {
                        ((a.ability_cd[i] / kit[i].cooldown).clamp(0.0, 1.0) * 255.0) as u8
                    }
                };
                buf.extend_from_slice(&a.last_input_seq.to_le_bytes());
                buf.extend_from_slice(&(a.hp.max(0.0) as u16).to_le_bytes());
                buf.extend_from_slice(&(a.max_hp as u16).to_le_bytes());
                buf.push(a.class.id());
                buf.push(cd(0));
                buf.push(cd(1));
                buf.push(cd(2));
                buf.push(((a.attack_cd / sim::ATTACK_COOLDOWN).clamp(0.0, 1.0) * 255.0) as u8);
                let mut f = 0u8;
                if a.alive { f |= AF_ALIVE; }
                if a.shield_t > 0.0 { f |= AF_SHIELD; }
                if a.slow_t > 0.0 { f |= AF_SLOW; }
                if a.whirl_t > 0.0 { f |= AF_WHIRL; }
                buf.push(f);
            }
            None => buf.extend_from_slice(&[0u8; 14]),
        }

        // Actors, nearest first so the MTU cap drops the least relevant.
        let mut visible: Vec<(&sim::Actor, f32)> = world
            .sim
            .actors
            .values()
            .filter_map(|a| {
                let dx = a.x - cam_x;
                let dy = a.y - cam_y;
                let d2 = dx * dx + dy * dy;
                if d2 <= VIEW_RADIUS * VIEW_RADIUS { Some((a, d2)) } else { None }
            })
            .collect();
        visible.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());

        let start = buf.len();
        buf.push(ENTITY_ACTOR);
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.push(10);
        let mut count: u16 = 0;
        for (a, _) in &visible {
            if buf.len() + 10 > SNAP_MTU_BUDGET - 64 {
                break;
            }
            buf.extend_from_slice(&(a.id as u16).to_le_bytes());
            buf.extend_from_slice(&quantize_pos(a.x - cam_x).to_le_bytes());
            buf.extend_from_slice(&quantize_pos(a.y - cam_y).to_le_bytes());
            buf.push(a.class.id());
            buf.push(((a.hp.max(0.0) / a.max_hp).clamp(0.0, 1.0) * 255.0) as u8);
            let mut f = 0u8;
            if a.alive { f |= AF_ALIVE; }
            if a.hurt_flash > 0.0 { f |= AF_HURT; }
            if a.shield_t > 0.0 { f |= AF_SHIELD; }
            if a.slow_t > 0.0 { f |= AF_SLOW; }
            if a.whirl_t > 0.0 { f |= AF_WHIRL; }
            if a.swing_t > 0.0 { f |= AF_SWING; }
            if a.team == sim::Team::Bot { f |= AF_BOT; }
            buf.push(f);
            buf.push(quantize_angle(a.face));
            count += 1;
        }
        buf[start + 1..start + 3].copy_from_slice(&count.to_le_bytes());

        // Projectiles
        let pstart = buf.len();
        buf.push(ENTITY_PROJECTILE);
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.push(6);
        let mut pcount: u16 = 0;
        for p in world.sim.projectiles.iter() {
            let dx = p.x - cam_x;
            let dy = p.y - cam_y;
            if dx * dx + dy * dy > VIEW_RADIUS * VIEW_RADIUS {
                continue;
            }
            if buf.len() + 6 > SNAP_MTU_BUDGET - 32 {
                break;
            }
            buf.extend_from_slice(&quantize_pos(dx).to_le_bytes());
            buf.extend_from_slice(&quantize_pos(dy).to_le_bytes());
            buf.push(p.kind);
            buf.push(quantize_angle(p.vy.atan2(p.vx)));
            pcount += 1;
        }
        buf[pstart + 1..pstart + 3].copy_from_slice(&pcount.to_le_bytes());

        // Areas (nova blasts, heal circles, beams)
        let astart = buf.len();
        buf.push(ENTITY_AREA);
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.push(8);
        let mut acount: u16 = 0;
        for a in world.sim.areas.iter() {
            let dx = a.x - cam_x;
            let dy = a.y - cam_y;
            let reach = VIEW_RADIUS + a.radius;
            if dx * dx + dy * dy > reach * reach {
                continue;
            }
            if buf.len() + 8 > SNAP_MTU_BUDGET - 8 {
                break;
            }
            buf.extend_from_slice(&quantize_pos(dx).to_le_bytes());
            buf.extend_from_slice(&quantize_pos(dy).to_le_bytes());
            buf.extend_from_slice(&(a.radius as u16).to_le_bytes());
            buf.push(a.kind);
            buf.push(((a.life / a.max_life).clamp(0.0, 1.0) * 255.0) as u8);
            acount += 1;
        }
        buf[astart + 1..astart + 3].copy_from_slice(&acount.to_le_bytes());

        buf.push(ENTITY_END);
        BYTES_SENT.fetch_add(buf.len() as u64, Ordering::Relaxed);
        let _ = handle.snap_tx.send(buf.clone());
    }
}

const DEBUG_HTML: &str = r##"<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>Server Debug</title>
<style>
body{background:#111;color:#eee;font:13px monospace;margin:16px}
canvas{display:block;margin:8px 0;background:#1a1a1a;border:1px solid #333;border-radius:4px}
h2{margin:16px 0 4px;font-size:14px;color:#aaa}
.spike{color:#f44;padding:2px 4px}
.stat{display:inline-block;min-width:180px;margin:4px 8px;padding:6px 10px;background:#222;border-radius:4px}
.stat b{color:#0f0}
#controls{margin:8px 0}
#controls label{margin-right:16px}
</style></head><body>
<h1>Server Performance Dashboard</h1>
<div id="stats"></div>
<div id="controls">
  <label><input type="checkbox" id="autoRefresh" checked> Auto-refresh (1s)</label>
  <label>Spike threshold: <input type="number" id="spikeMs" value="5" min="1" max="50" style="width:50px">ms</label>
</div>
<h2>Tick Duration (ms)</h2>
<canvas id="tickChart" width="1100" height="200"></canvas>
<h2>Entity Counts</h2>
<canvas id="entityChart" width="1100" height="150"></canvas>
<h2>Bandwidth (KB/s)</h2>
<canvas id="bwChart" width="1100" height="150"></canvas>
<h2>Recent Spikes</h2>
<div id="spikes" style="max-height:300px;overflow-y:auto"></div>
<script>
const tickCanvas = document.getElementById("tickChart");
const entityCanvas = document.getElementById("entityChart");
const bwCanvas = document.getElementById("bwChart");
const tCtx = tickCanvas.getContext("2d");
const eCtx = entityCanvas.getContext("2d");
const bCtx = bwCanvas.getContext("2d");
let data = [];

async function fetchData() {
  try {
    const r = await fetch("/debug/data");
    data = await r.json();
    render();
  } catch(e) { console.error(e); }
}

function render() {
  if (!data.length) return;
  const spikeMs = parseFloat(document.getElementById("spikeMs").value) || 5;
  // data format: [tick, duration_us, players, cells, ejected, mem_kb, wall_ms, bytes_sent, bytes_recv]
  const n = data.length;
  const last = data[n-1];
  const avgUs = data.slice(-100).reduce((s,d) => s + d[1], 0) / Math.min(n, 100);
  const maxUs = data.slice(-600).reduce((m,d) => Math.max(m, d[1]), 0);
  const spikes = data.filter(d => d[1] > spikeMs * 1000);

  // Bandwidth totals
  const totalSent = last[7] || 0, totalRecv = last[8] || 0, totalBw = totalSent + totalRecv;
  const uptimeSec = (last[6] || 1) / 1000;
  function fmtBytes(b) {
    if (b >= 1073741824) return (b/1073741824).toFixed(2) + " GB";
    if (b >= 1048576) return (b/1048576).toFixed(1) + " MB";
    if (b >= 1024) return (b/1024).toFixed(1) + " KB";
    return b + " B";
  }

  // Stats bar
  document.getElementById("stats").innerHTML = [
    `<span class="stat">Avg tick: <b>${(avgUs/1000).toFixed(3)}ms</b></span>`,
    `<span class="stat">Peak (30s): <b>${(maxUs/1000).toFixed(3)}ms</b></span>`,
    `<span class="stat">Players: <b>${last[2]}</b></span>`,
    `<span class="stat">Cells: <b>${last[3]}</b></span>`,
    `<span class="stat">Ejected: <b>${last[4]}</b></span>`,
    `<span class="stat">Memory: <b>${last[5] > 1024 ? (last[5]/1024).toFixed(1)+"MB" : last[5]+"KB"}</b></span>`,
    `<span class="stat">Spikes >${spikeMs}ms: <b class="${spikes.length?"spike":""}">${spikes.length}</b></span>`,
    `<span class="stat">Uptime: <b>${(last[6]/1000).toFixed(0)}s</b></span>`,
    `<span class="stat">BW total: <b>${fmtBytes(totalBw)}</b> (${fmtBytes(totalSent)} out / ${fmtBytes(totalRecv)} in)</span>`,
    `<span class="stat">BW avg: <b>${fmtBytes(totalBw/uptimeSec)}/s</b></span>`,
  ].join("");

  // Tick duration chart
  drawChart(tCtx, tickCanvas, data, 1, d => d[1]/1000, "ms", [
    {v: spikeMs, color:"#f44", label:`${spikeMs}ms`},
    {v: 50, color:"#f44", label:"50ms budget"},
  ]);

  // Entity chart
  const ew = entityCanvas.width, eh = entityCanvas.height;
  eCtx.clearRect(0, 0, ew, eh);
  const pad = 40, gw = ew - pad*2, gh = eh - 30;
  const maxE = data.reduce((m,d) => Math.max(m, d[3], d[4]), 10);
  eCtx.strokeStyle = "#333"; eCtx.lineWidth = 1;
  for (let y = 0; y <= 4; y++) {
    const yy = 10 + gh - (y/4)*gh;
    eCtx.beginPath(); eCtx.moveTo(pad, yy); eCtx.lineTo(pad+gw, yy); eCtx.stroke();
    eCtx.fillStyle = "#666"; eCtx.textAlign = "right"; eCtx.font = "10px monospace";
    eCtx.fillText(Math.round(maxE*y/4), pad-4, yy+3);
  }
  const step = Math.max(1, Math.floor(n / gw));
  // Cells line
  eCtx.strokeStyle = "#4f4"; eCtx.lineWidth = 1.5; eCtx.beginPath();
  for (let i = 0; i < n; i += step) {
    const x = pad + (i/n)*gw, y = 10 + gh - (data[i][3]/maxE)*gh;
    i === 0 ? eCtx.moveTo(x, y) : eCtx.lineTo(x, y);
  }
  eCtx.stroke();
  // Ejected line
  eCtx.strokeStyle = "#f80"; eCtx.beginPath();
  for (let i = 0; i < n; i += step) {
    const x = pad + (i/n)*gw, y = 10 + gh - (data[i][4]/maxE)*gh;
    i === 0 ? eCtx.moveTo(x, y) : eCtx.lineTo(x, y);
  }
  eCtx.stroke();
  // Legend
  eCtx.font = "11px monospace"; eCtx.textAlign = "left";
  eCtx.fillStyle = "#4f4"; eCtx.fillText("â€” Cells", pad+gw-120, 22);
  eCtx.fillStyle = "#f80"; eCtx.fillText("â€” Ejected", pad+gw-50, 22);

  // Bandwidth chart â€” compute KB/s rate from cumulative byte counters
  const bw = bwCanvas.width, bh = bwCanvas.height;
  bCtx.clearRect(0, 0, bw, bh);
  const bpad = 40, bgw = bw - bpad*2, bgh = bh - 30;
  // Compute per-sample rates (KB/s) from cumulative values
  const sentRate = [], recvRate = [];
  for (let i = 1; i < n; i++) {
    const dtMs = data[i][6] - data[i-1][6];
    if (dtMs <= 0) { sentRate.push(0); recvRate.push(0); continue; }
    sentRate.push(((data[i][7] - data[i-1][7]) / 1024) / (dtMs / 1000));
    recvRate.push(((data[i][8] - data[i-1][8]) / 1024) / (dtMs / 1000));
  }
  if (sentRate.length === 0) { sentRate.push(0); recvRate.push(0); }
  const maxBw = Math.max(10, ...sentRate, ...recvRate);
  // Grid
  bCtx.strokeStyle = "#333"; bCtx.lineWidth = 1;
  for (let y = 0; y <= 4; y++) {
    const yy = 10 + bgh - (y/4)*bgh;
    bCtx.beginPath(); bCtx.moveTo(bpad, yy); bCtx.lineTo(bpad+bgw, yy); bCtx.stroke();
    bCtx.fillStyle = "#666"; bCtx.textAlign = "right"; bCtx.font = "10px monospace";
    bCtx.fillText((maxBw*y/4).toFixed(1)+"KB/s", bpad-4, yy+3);
  }
  const bstep = Math.max(1, Math.floor(sentRate.length / bgw));
  // Sent line (out)
  bCtx.strokeStyle = "#4af"; bCtx.lineWidth = 1.5; bCtx.beginPath();
  for (let i = 0; i < sentRate.length; i += bstep) {
    const x = bpad + (i/sentRate.length)*bgw, y = 10 + bgh - (sentRate[i]/maxBw)*bgh;
    i === 0 ? bCtx.moveTo(x, y) : bCtx.lineTo(x, y);
  }
  bCtx.stroke();
  // Recv line (in)
  bCtx.strokeStyle = "#fa0"; bCtx.beginPath();
  for (let i = 0; i < recvRate.length; i += bstep) {
    const x = bpad + (i/recvRate.length)*bgw, y = 10 + bgh - (recvRate[i]/maxBw)*bgh;
    i === 0 ? bCtx.moveTo(x, y) : bCtx.lineTo(x, y);
  }
  bCtx.stroke();
  // Legend
  bCtx.font = "11px monospace"; bCtx.textAlign = "left";
  bCtx.fillStyle = "#4af"; bCtx.fillText("â€” Sent", bpad+bgw-120, 22);
  bCtx.fillStyle = "#fa0"; bCtx.fillText("â€” Received", bpad+bgw-50, 22);

  // Spikes list
  const recentSpikes = spikes.slice(-50).reverse();
  document.getElementById("spikes").innerHTML = recentSpikes.length
    ? recentSpikes.map(d => `<div class="spike">Tick ${d[0]} â€” <b>${(d[1]/1000).toFixed(3)}ms</b> | ${d[2]}p ${d[3]}c ${d[4]}ej | +${(d[6]/1000).toFixed(1)}s</div>`).join("")
    : "<div style='color:#666'>No spikes above threshold</div>";
}

function drawChart(ctx, canvas, data, colIdx, valFn, unit, thresholds) {
  const w = canvas.width, h = canvas.height, n = data.length;
  const pad = 40, gw = w - pad*2, gh = h - 30;
  ctx.clearRect(0, 0, w, h);
  const vals = data.map(valFn);
  const maxV = Math.max(thresholds.reduce((m,t) => Math.max(m, t.v*1.2), 0), ...vals) || 1;
  // Grid
  ctx.strokeStyle = "#333"; ctx.lineWidth = 1;
  for (let y = 0; y <= 4; y++) {
    const yy = 10 + gh - (y/4)*gh;
    ctx.beginPath(); ctx.moveTo(pad, yy); ctx.lineTo(pad+gw, yy); ctx.stroke();
    ctx.fillStyle = "#666"; ctx.textAlign = "right"; ctx.font = "10px monospace";
    ctx.fillText((maxV*y/4).toFixed(1)+unit, pad-4, yy+3);
  }
  // Thresholds
  for (const t of thresholds) {
    const yy = 10 + gh - (t.v/maxV)*gh;
    ctx.strokeStyle = t.color; ctx.setLineDash([4,4]); ctx.beginPath();
    ctx.moveTo(pad, yy); ctx.lineTo(pad+gw, yy); ctx.stroke(); ctx.setLineDash([]);
    ctx.fillStyle = t.color; ctx.textAlign = "left"; ctx.font = "10px monospace";
    ctx.fillText(t.label, pad+gw+4, yy+3);
  }
  // Data
  const step = Math.max(1, Math.floor(n / gw));
  ctx.lineWidth = 1.5;
  ctx.beginPath();
  for (let i = 0; i < n; i += step) {
    const x = pad + (i/n)*gw;
    const y = 10 + gh - (vals[i]/maxV)*gh;
    const isSpiked = vals[i] > (thresholds[0]?.v || Infinity);
    if (i === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
  }
  ctx.strokeStyle = "#0f0"; ctx.stroke();
  // Spike dots
  const spikeV = thresholds[0]?.v || Infinity;
  ctx.fillStyle = "#f44";
  for (let i = 0; i < n; i += step) {
    if (vals[i] > spikeV) {
      const x = pad + (i/n)*gw, y = 10 + gh - (vals[i]/maxV)*gh;
      ctx.beginPath(); ctx.arc(x, y, 2, 0, Math.PI*2); ctx.fill();
    }
  }
}

fetchData();
setInterval(() => { if (document.getElementById("autoRefresh").checked) fetchData(); }, 1000);
</script></body></html>"##;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    rustls::crypto::ring::default_provider().install_default().expect("crypto provider");

    let wt_port: u16 = std::env::var("WT_PORT").ok().and_then(|s| s.parse().ok()).unwrap_or(4433);
    let http_port: u16 = std::env::var("HTTP_PORT").ok().and_then(|s| s.parse().ok()).unwrap_or(8080);

    let host = std::env::var("WT_HOST").unwrap_or_else(|_| "localhost".to_string());
    // Optional stable cert for local dev. The cert is normally regenerated on every
    // start, which invalidates the browser's security exception and forces you to
    // click through the warning after every rebuild. With WT_CERT_DIR set, it's
    // persisted and reused instead. Unset (production) keeps the original behaviour.
    let cert_dir = std::env::var("WT_CERT_DIR").ok().map(std::path::PathBuf::from);
    let mut persist_cert = false;
    let identity = match &cert_dir {
        Some(dir) => {
            let cert_path = dir.join("dev-cert.pem");
            let key_path = dir.join("dev-key.pem");
            match Identity::load_pemfiles(&cert_path, &key_path).await {
                Ok(id) => {
                    println!("Reusing dev cert from {}", dir.display());
                    id
                }
                Err(_) => {
                    persist_cert = true;
                    Identity::self_signed([&host, "localhost", "127.0.0.1", "::1"])?
                }
            }
        }
        None => Identity::self_signed([&host, "localhost", "127.0.0.1", "::1"])?,
    };
    let der_bytes = identity.certificate_chain().as_slice()[0].der();
    let cert_hash = hex::encode(Sha256::digest(der_bytes));
    println!("Cert DER length: {} bytes", der_bytes.len());
    println!("Cert SHA-256: {cert_hash}");

    let rooms: Rooms = Arc::new(RwLock::new(HashMap::new()));
    let sessions: Sessions = Arc::new(RwLock::new(HashMap::new()));

    let tick_rooms = Arc::clone(&rooms);
    let tick_sessions = Arc::clone(&sessions);
    tokio::spawn(async move {
        let tick_duration = Duration::from_millis(TICK_MS);
        let max_catch_up: u32 = 3; // cap catch-up to prevent death spiral
        let mut last_tick = std::time::Instant::now();
        loop {
            tokio::time::sleep(Duration::from_millis(TICK_MS / 2)).await;
            let now = std::time::Instant::now();
            let elapsed = now.duration_since(last_tick);
            let ticks_due = (elapsed.as_millis() as u32 / TICK_MS as u32).min(max_catch_up);
            if ticks_due == 0 { continue; }
            last_tick += tick_duration * ticks_due;
            let rooms = tick_rooms.read().unwrap();
            for _ in 0..ticks_due {
                for room in rooms.values() {
                    let start = std::time::Instant::now();
                    tick_room(room);
                    let elapsed_us = start.elapsed().as_micros() as u32;
                    let prev = room.last_tick_us.load(Ordering::Relaxed);
                    let smoothed = if prev == 0 { elapsed_us } else { (prev * 9 + elapsed_us) / 10 };
                    room.last_tick_us.store(smoothed, Ordering::Relaxed);
                    room.peak_tick_us.fetch_max(elapsed_us, Ordering::Relaxed);
                    // Log tick sample for /debug dashboard
                    if let Some(log) = TICK_LOG.get() {
                        let world = room.world.lock().unwrap();
                        let players = world.sim.actors.len() as u16;
                        // Chart series kept: "cells" now counts projectiles, "ejected"
                        // counts active areas — the two entity kinds worth watching.
                        let cells = world.sim.projectiles.len() as u16;
                        let ejected = world.sim.areas.len() as u16;
                        let mem_kb = process_rss_kb();
                        let tick = room.tick_count.load(Ordering::Relaxed);
                        drop(world);
                        log.push(tick, elapsed_us, players, cells, ejected, mem_kb);
                    }
                    reap_stale_clients(room, &tick_sessions);
                }
            }
        }
    });

    // Save cert/key to temp files for HTTPS server
    let cert_pem = {
        let mut pem = String::new();
        for cert in identity.certificate_chain().as_slice() {
            use std::fmt::Write;
            let der = cert.der();
            let b64 = base64_encode(der);
            writeln!(pem, "-----BEGIN CERTIFICATE-----").unwrap();
            for chunk in b64.as_bytes().chunks(76) {
                pem.push_str(std::str::from_utf8(chunk).unwrap());
                pem.push('\n');
            }
            writeln!(pem, "-----END CERTIFICATE-----").unwrap();
        }
        pem
    };
    let key_pem = {
        let der = identity.private_key().secret_der();
        let b64 = base64_encode(der);
        let mut pem = String::from("-----BEGIN PRIVATE KEY-----\n");
        for chunk in b64.as_bytes().chunks(76) {
            pem.push_str(std::str::from_utf8(chunk).unwrap());
            pem.push('\n');
        }
        pem.push_str("-----END PRIVATE KEY-----\n");
        pem
    };

    // First run with WT_CERT_DIR: save the freshly generated cert so the next start
    // reuses it (and the browser exception keeps working).
    if persist_cert {
        if let Some(dir) = &cert_dir {
            std::fs::create_dir_all(dir)?;
            std::fs::write(dir.join("dev-cert.pem"), &cert_pem)?;
            std::fs::write(dir.join("dev-key.pem"), &key_pem)?;
            println!("Saved dev cert to {} (reused on next start)", dir.display());
        }
    }

    let cert_file = std::env::temp_dir().join("wt-cert.pem");
    let key_file = std::env::temp_dir().join("wt-key.pem");
    std::fs::write(&cert_file, &cert_pem)?;
    std::fs::write(&key_file, &key_pem)?;

    let html = include_str!("../index.html")
        .replace("__CERT_HASH__", &cert_hash)
        .replace("__WT_PORT__", &wt_port.to_string());
    TICK_LOG.get_or_init(TickLog::new);
    let app = Router::new()
        .route("/", get(move || async move { Html(html) }))
        .route("/debug", get(|| async { Html(DEBUG_HTML) }))
        .route("/debug/data", get(|| async {
            let json = TICK_LOG.get().map(|l| l.to_json()).unwrap_or_else(|| "[]".to_string());
            ([(axum::http::header::CONTENT_TYPE, "application/json")], json)
        }));

    let tls_config = axum_server::tls_rustls::RustlsConfig::from_pem_file(&cert_file, &key_file).await?;
    let https_addr: std::net::SocketAddr = format!("0.0.0.0:{http_port}").parse()?;
    tokio::spawn(async move {
        println!("Open https://localhost:{http_port}");
        axum_server::bind_rustls(https_addr, tls_config)
            .serve(app.into_make_service())
            .await.unwrap();
    });

    let config = ServerConfig::builder()
        .with_bind_default(wt_port)
        .with_identity(identity)
        .build();
    let server = Endpoint::server(config)?;
    println!("WebTransport on :{wt_port} (forest-run, 20 tick/s, map {MAP_W}x{MAP_H})");

    loop {
        let incoming = server.accept().await;
        let rooms = Arc::clone(&rooms);
        let sessions = Arc::clone(&sessions);
        tokio::spawn(async move {
            if let Err(e) = handle_client(incoming, rooms, sessions).await {
                eprintln!("Client error: {e}");
            }
        });
    }
}

async fn handle_client(
    incoming: wtransport::endpoint::IncomingSession,
    rooms: Rooms,
    sessions: Sessions,
) -> Result<(), Box<dyn std::error::Error>> {
    let request = incoming.await?;
    let connection = Arc::new(request.accept().await?);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);

    let (mut send, mut recv) = connection.accept_bi().await?;

    // Read first line (room join or reconnect), with buffer cap
    let mut buf = vec![0u8; 4096];
    let mut leftover = String::new();
    let room_name = loop {
        match recv.read(&mut buf).await? {
            Some(n) => {
                BYTES_RECV.fetch_add(n as u64, Ordering::Relaxed);
                leftover.push_str(&String::from_utf8_lossy(&buf[..n]));
                if leftover.len() > MAX_STREAM_BUFFER { return Ok(()); } // reject oversized
                if let Some(pos) = leftover.find('\n') {
                    let line = leftover[..pos].to_string();
                    leftover = leftover[pos + 1..].to_string();
                    break line;
                }
            }
            None => return Ok(()),
        }
    };

    let (id, room, player_name, reply, my_generation) = if let Some(old_token) = room_name.strip_prefix("!reconnect:") {
        let result = {
            let mut sess = sessions.write().unwrap();
            if let Some(session) = sess.get_mut(old_token) {
                let old_id = session.id;
                session.disconnected_tick = None;
                Some((old_id, session.name.clone(), session.room_name.clone(), old_token.to_string()))
            } else { None }
        };
        if let Some((old_id, name, rname, tok)) = result {
            let room = match get_or_create_room(&rooms, &rname) {
                Some(r) => r,
                None => { send.write_all(b"!error:room_full\n").await?; return Ok(()); }
            };
            let my_generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
            {
                let (snap_watch_tx, _) = watch::channel(Vec::<u8>::new());
                let tick_now = room.tick_count.load(Ordering::Relaxed);
                room.clients.lock().unwrap().insert(old_id, ClientHandle {
                    snap_tx: snap_watch_tx, rewind_ticks: 0.0,
                    last_active_tick: tick_now, dgram_count: 0, rate_window_tick: tick_now,
                    generation: my_generation,
                });
            }
            // Reconnection: the actor survives the drop with its HP intact. If the grace
            // period already reaped it, rebuild it at a safe spawn.
            {
                let mut world = room.world.lock().unwrap();
                if !world.sim.actors.contains_key(&old_id) {
                    let (sx, sy) = safe_spawn_pos(&world.sim.actors, &world.storm, 260.0);
                    let actor = sim::Actor::new(
                        old_id, name.clone(), sim::Class::Wizard, sim::Team::Player, sx, sy,
                    );
                    world.sim.actors.insert(old_id, actor);
                }
            }
            println!("Client {old_id} ({name}) reconnected to room '{rname}'");
            (old_id, room, name, format!("!id:{old_id}:{tok}\n"), my_generation)
        } else {
            send.write_all(b"!error:invalid_token\n").await?;
            return Ok(());
        }
    } else {
        let join_data = room_name.strip_prefix("!room:").unwrap_or("default");
        let (rname, pname) = match join_data.split_once(':') {
            Some((r, n)) => (r, n.trim()),
            None => (join_data, ""),
        };
        // Sanitize player name: cap length, strip protocol delimiters
        let player_name: String = if pname.is_empty() {
            format!("Player {id}")
        } else {
            pname.chars()
                .filter(|&c| c != ':' && c != ';' && c != '\n' && c != '\r')
                .take(MAX_PLAYER_NAME_LEN)
                .collect()
        };
        let rname: String = rname.chars()
            .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
            .take(MAX_ROOM_NAME_LEN)
            .collect();
        let rname = if rname.is_empty() { "default".to_string() } else { rname };
        let room = match get_or_create_room(&rooms, &rname) {
            Some(r) => r,
            None => { send.write_all(b"!error:server_full\n").await?; return Ok(()); }
        };
        let token = hex::encode(&Sha256::digest(
            format!("{id}:{}", std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()).as_bytes()
        )[..16]);
        sessions.write().unwrap().insert(token.clone(), Session {
            id, name: player_name.clone(), room_name: rname.to_string(),
            disconnected_tick: None,
        });
        println!("Client {id} ({player_name}) joined room '{rname}'");
        let my_generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        {
            let mut world = room.world.lock().unwrap();
            let (sx, sy) = safe_spawn_pos(&world.sim.actors, &world.storm, 260.0);
            // Defaults to Wizard; the client sends !class: immediately after joining.
            let actor = sim::Actor::new(
                id, player_name.clone(), sim::Class::Wizard, sim::Team::Player, sx, sy,
            );
            world.sim.actors.insert(id, actor);
        }
        {
            let tick_now = room.tick_count.load(Ordering::Relaxed);
            let (snap_watch_tx, _) = watch::channel(Vec::<u8>::new());
            room.clients.lock().unwrap().insert(id, ClientHandle {
                snap_tx: snap_watch_tx, rewind_ticks: 0.0,
                last_active_tick: tick_now, dgram_count: 0, rate_window_tick: tick_now,
                generation: my_generation,
            });
        }
        (id, room, player_name, format!("!id:{id}:{token}\n"), my_generation)
    };

    BYTES_SENT.fetch_add(reply.len() as u64, Ordering::Relaxed);
    send.write_all(reply.as_bytes()).await?;

    // Scenery seed. The forest is generated deterministically on the client from this
    // one number, so thousands of trees and rocks cost 12 bytes instead of a payload —
    // and every client draws an identical forest.
    let scenery = {
        let world = room.world.lock().unwrap();
        format!("!scenery:{}:{}:{}\n", world.sim.scenery_seed, MAP_W as i32, MAP_H as i32)
    };
    BYTES_SENT.fetch_add(scenery.len() as u64, Ordering::Relaxed);
    send.write_all(scenery.as_bytes()).await?;

    // Send name announcements for all current actors
    let name_msgs = {
        let world = room.world.lock().unwrap();
        world.sim.actors.iter()
            .map(|(&pid, p)| format!("!name:{pid}:{}\n", p.name))
            .collect::<Vec<_>>()
    };
    for msg in &name_msgs {
        BYTES_SENT.fetch_add(msg.len() as u64, Ordering::Relaxed);
        send.write_all(msg.as_bytes()).await?;
    }
    // Broadcast our name to others
    let _ = room.event_tx.send((u64::MAX, format!("!name:{id}:{player_name}")));

    let snap_watch_rx = room.clients.lock().unwrap().get(&id).unwrap().snap_tx.subscribe();

    // Event forwarder (chat, pellet events, kill feed, name announcements)
    let mut event_rx = room.event_tx.subscribe();
    tokio::spawn(async move {
        loop {
            match event_rx.recv().await {
                Ok((sid, msg)) if sid != id => {
                    let bytes = format!("{msg}\n");
                    BYTES_SENT.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                    if send.write_all(bytes.as_bytes()).await.is_err() { break; }
                }
                Err(broadcast::error::RecvError::Closed) => break,
                _ => {}
            }
        }
    });

    // Datagram reader: [u32 latest_seq, u8 count, u32 last_snap_ack, (i8 dir_x, i8 dir_y, u8 actions) Ã— count]
    let conn_r = Arc::clone(&connection);
    let room_r = Arc::clone(&room);
    let dgram_reader = tokio::spawn(async move {
        loop {
            match conn_r.receive_datagram().await {
                Ok(dgram) => {
                    BYTES_RECV.fetch_add(dgram.len() as u64, Ordering::Relaxed);
                    if dgram.len() < 9 { continue; }
                    let latest_seq = u32::from_le_bytes([dgram[0], dgram[1], dgram[2], dgram[3]]);
                    let count = (dgram[4] as usize).min(MAX_INPUT_REDUNDANCY);
                    let last_snap = u32::from_le_bytes([dgram[5], dgram[6], dgram[7], dgram[8]]);

                    // Rate limiting
                    {
                        let mut clients = room_r.clients.lock().unwrap();
                        if let Some(client) = clients.get_mut(&id) {
                            let current_tick = room_r.tick_count.load(Ordering::Relaxed);
                            if current_tick.saturating_sub(client.rate_window_tick) >= 20 {
                                client.dgram_count = 0;
                                client.rate_window_tick = current_tick;
                            }
                            client.dgram_count += 1;
                            if client.dgram_count > MAX_DGRAMS_PER_SEC { continue; }
                            let raw = (current_tick.saturating_sub(last_snap) as f32).min(20.0);
                            client.rewind_ticks = client.rewind_ticks * 0.85 + raw * 0.15;
                            client.last_active_tick = current_tick;
                        }
                    }

                    // Apply every input in the redundancy buffer we haven't seen yet.
                    // Move direction and aim are state, so the newest entry wins. Every
                    // action bit here is EDGE-triggered (attack, Q, E, R), so they must be
                    // OR-ed across all unapplied entries — otherwise one lost datagram
                    // silently swallows an attack or a cast the client did retransmit.
                    if count > 0 && dgram.len() >= 9 + count * INPUT_ENTRY_BYTES {
                        let mut world = room_r.world.lock().unwrap();
                        if let Some(actor) = world.sim.actors.get_mut(&id) {
                            // Entry i carries seq = latest_seq - (count-1) + i
                            let first_seq = latest_seq.saturating_sub(count as u32 - 1);
                            let mut edge_bits = 0u8;
                            let mut newest: Option<(i8, i8, u8)> = None;
                            for i in 0..count {
                                if first_seq + i as u32 <= actor.last_input_seq { continue; }
                                let off = 9 + i * INPUT_ENTRY_BYTES;
                                edge_bits |= dgram[off + 3];
                                newest = Some((dgram[off] as i8, dgram[off + 1] as i8, dgram[off + 2]));
                            }
                            if let Some((dir_x, dir_y, aim)) = newest {
                                actor.move_x = dir_x as f32 / 127.0;
                                actor.move_y = dir_y as f32 / 127.0;
                                actor.face = (aim as f32 / 255.0) * std::f32::consts::TAU;
                                // Preserve bits that arrived but haven't been consumed by
                                // a tick yet — two datagrams can land between ticks.
                                actor.pending_actions |= edge_bits;
                                // Guard against reordered datagrams regressing the seq the
                                // client reconciles against.
                                if latest_seq > actor.last_input_seq {
                                    actor.last_input_seq = latest_seq;
                                }
                            }
                        }
                    }
                }
                Err(_) => break,
            }
        }
    });

    // Datagram writer
    let conn_w = Arc::clone(&connection);
    let dgram_writer = tokio::spawn(async move {
        let mut rx = snap_watch_rx;
        loop {
            if rx.changed().await.is_err() { break; }
            let data = rx.borrow_and_update().clone();
            if !data.is_empty() {
                BYTES_SENT.fetch_add(data.len() as u64, Ordering::Relaxed);
                let _ = conn_w.send_datagram(&data);
            }
        }
    });

    // Chat read loop (with buffer cap and rate limiting)
    let chat_tx = room.event_tx.clone();
    let chat_name = player_name.clone();
    let mut last_chat_tick: u32 = 0;
    loop {
        // Drain complete lines BEFORE blocking on more bytes. The handshake read can
        // pull `!room:` and whatever followed it (e.g. `!class:`) in one chunk; reading
        // first would leave that second message stuck in `leftover` until the client
        // happened to send something else.
        {
                while let Some(pos) = leftover.find('\n') {
                    let msg = leftover[..pos].to_string();
                    leftover = leftover[pos + 1..].to_string();
                    if msg.is_empty() { continue; }
                    // Handle respawn request
                    if msg == "!respawn" {
                        let mut world = room.world.lock().unwrap();
                        let (sx, sy) = safe_spawn_pos(&world.sim.actors, &world.storm, 260.0);
                        if let Some(actor) = world.sim.actors.get_mut(&id) {
                            if !actor.alive {
                                actor.respawn(sx, sy);
                                actor.last_input_seq = 0;
                                println!("Client {id} ({chat_name}) respawned");
                            }
                        } else {
                            let actor = sim::Actor::new(
                                id, chat_name.clone(), sim::Class::Wizard, sim::Team::Player, sx, sy,
                            );
                            world.sim.actors.insert(id, actor);
                            println!("Client {id} ({chat_name}) respawned (re-inserted)");
                        }
                        continue;
                    }
                    // Class selection — sent on join and whenever the picker changes.
                    // Switching restores you to that class's full HP, so it is only
                    // allowed while dead; otherwise it would be a free heal mid-fight.
                    if let Some(rest) = msg.strip_prefix("!class:") {
                        if let Ok(c) = rest.trim().parse::<u8>() {
                            if c < sim::Class::COUNT {
                                let mut world = room.world.lock().unwrap();
                                if let Some(actor) = world.sim.actors.get_mut(&id) {
                                    let want = sim::Class::from_id(c);
                                    if actor.class != want && !actor.alive {
                                        actor.set_class(want);
                                    } else if actor.class != want {
                                        // Queue it for the next respawn instead of
                                        // rejecting outright.
                                        actor.pending_class = Some(want);
                                    }
                                }
                            }
                        }
                        continue;
                    }
                    if msg.starts_with('!') { continue; }
                    // Rate limit chat messages
                    let current_tick = room.tick_count.load(Ordering::Relaxed);
                    if current_tick.saturating_sub(last_chat_tick) < STREAM_MSG_RATE_TICKS { continue; }
                    last_chat_tick = current_tick;
                    // Cap message length
                    let msg: String = msg.chars().take(MAX_CHAT_MSG_LEN).collect();
                    let _ = chat_tx.send((id, format!("{chat_name}: {msg}")));
                }
        }
        match recv.read(&mut buf).await? {
            Some(n) => {
                BYTES_RECV.fetch_add(n as u64, Ordering::Relaxed);
                leftover.push_str(&String::from_utf8_lossy(&buf[..n]));
                // Cap leftover buffer to prevent memory exhaustion
                if leftover.len() > MAX_STREAM_BUFFER {
                    leftover.clear();
                }
            }
            None => break,
        }
    }

    // Only remove our ClientHandle if it hasn't been replaced by a reconnection
    let did_remove = {
        let mut clients = room.clients.lock().unwrap();
        if clients.get(&id).map_or(false, |h| h.generation == my_generation) {
            clients.remove(&id);
            true
        } else {
            false
        }
    };
    if did_remove {
        let tick = room.tick_count.load(Ordering::Relaxed);
        let mut sess = sessions.write().unwrap();
        for s in sess.values_mut() {
            if s.id == id { s.disconnected_tick = Some(tick); }
        }
    }
    dgram_reader.abort();
    dgram_writer.abort();
    println!("Client {id} ({player_name}) disconnected (grace period active)");
    Ok(())
}
