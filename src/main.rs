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

const TICK_MS: u64 = 50;
const MAP_W: f32 = 5000.0;
const MAP_H: f32 = 5000.0;

const START_MASS: f32 = 10.0;
const MAX_CELLS: usize = 16;
const RADIUS_FACTOR: f32 = 5.0;
const BASE_SPEED: f32 = 6.6;
const SPEED_EXPONENT: f32 = -0.15;

const PELLET_COUNT: usize = 750;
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
const SPLIT_LAUNCH_SPEED: f32 = 16.0;  // initial speed of launched cell (units/tick)
const SPLIT_LAUNCH_TICKS: u32 = 12;    // ticks to decelerate launch to zero
const MERGE_DELAY_TICKS: u32 = 600;    // ticks before cells can merge (30s)
const CURSOR_DISTANCE: f32 = 200.0;    // virtual cursor distance from center of mass

const DECAY_THRESHOLD: f32 = 200.0;
const DECAY_RATE: f32 = 0.0002;

// --- Storm: shrinking safe zone, ported from forest-run ---
// Damage there is flat HP; here the analogue is mass, so the drain is a fraction
// of the cell's mass (with a floor) — a flat rate would delete a 10-mass cell
// instantly and mean nothing to a 5000-mass one.
const STORM_PERIOD_TICKS: u32 = 300;   // 15s at 20Hz between shrinks (forest-run's STORM_PERIOD)
const STORM_SHRINK_STEP: f32 = 400.0;  // radius removed per period
const STORM_MIN_RADIUS: f32 = 400.0;   // final safe zone
const STORM_CENTER_PULL: f32 = 0.6;    // each shrink pulls the centre this far toward map centre
const STORM_R_SPEED: f32 = 13.0;       // radius units/tick (forest-run's 260 px/s)
const STORM_C_SPEED: f32 = 11.0;       // centre units/tick (forest-run's 220 px/s)
const STORM_DRAIN_FRAC: f32 = 0.06;    // fraction of cell mass drained per second outside
const STORM_DRAIN_MIN: f32 = 2.0;      // mass/sec floor so small cells still feel it
const CELL_MIN_MASS: f32 = 1.0;        // cells drained below this are removed
const SPAWN_STORM_MARGIN: f32 = 120.0; // keep spawns this far inside the safe zone edge

// --- Classes & abilities (forest-run crossover) ---
// Forest-run's kits are built on HP, damage and crit, none of which exist here.
// The arena's only currency is mass, so an ability spends a slice of the caster's
// mass instead of dealing damage — every cast makes you smaller, which is already
// the game's core tradeoff. All abilities are server-authoritative and NOT locally
// predicted (like split/eject), so they resolve on the next snapshot.
const CLASS_WIZARD: u8 = 0; // Blink — teleport toward the cursor
const CLASS_TANK: u8 = 1;   // Bulwark — briefly cannot be eaten
const CLASS_GLASS: u8 = 2;  // Dash — large speed burst
const CLASS_CRYO: u8 = 3;   // Frost Nova — slow every nearby rival
const CLASS_RANGER: u8 = 4; // Recall — yank your own cells back together
const CLASS_COUNT: u8 = 5;

const ABILITY_COOLDOWN_TICKS: u16 = 160; // 8s
const ABILITY_MIN_MASS: f32 = 25.0;      // below this a cast would be suicide, so it's blocked

const BLINK_DISTANCE: f32 = 260.0;
const BULWARK_TICKS: u8 = 60;   // 3s uneatable
const DASH_TICKS: u8 = 40;      // 2s
const DASH_SPEED_MUL: f32 = 2.1;
const NOVA_RADIUS: f32 = 420.0;
const NOVA_SLOW_TICKS: u8 = 50; // 2.5s
const SLOW_SPEED_MUL: f32 = 0.45;
const RECALL_PULL: f32 = 55.0;  // units each cell is yanked toward centre of mass

// Cost is a fraction of total mass, priced against how much the ability swings a fight.
fn ability_cost_frac(class_id: u8) -> f32 {
    match class_id {
        CLASS_GLASS => 0.16,  // biggest burst of speed, steepest price
        CLASS_TANK => 0.13,   // outright immunity for 3s
        CLASS_CRYO => 0.10,
        CLASS_WIZARD => 0.09,
        _ => 0.07,            // Recall is pure utility — cheapest
    }
}

// Snapshot entity type tags
const ENTITY_END: u8 = 0;
const ENTITY_PLAYER_CELL: u8 = 1;  // 10 bytes: [u16 owner, u16 cell_id, i16 dx, i16 dy, u8 radius_q, u8 color]
const ENTITY_EJECTED: u8 = 4;      // 6 bytes: [i16 dx, i16 dy, u8 radius_q, u8 color]
const ENTITY_SELF_STATE: u8 = 7;   // 8 bytes: [u16 id, u32 last_input_seq, u16 cell_count]
const ENTITY_SELF_ABILITY: u8 = 8; // 6 bytes: [u8 class_id, u16 ability_cd, u8 dash, u8 slow, u8 invuln]

const SNAP_MTU_BUDGET: usize = 1150; // hard cap: leave room for QUIC/UDP overhead

const CLIENT_TIMEOUT_TICKS: u32 = 200;
const SPECTATE_TICKS: u32 = 100; // 5 seconds at 20 tick/s — dead player stays in world during spectate
const RECONNECT_GRACE_TICKS: u32 = 600;
const MAX_DGRAMS_PER_SEC: u32 = 60;
const MAX_INPUT_REDUNDANCY: usize = 10;

// Security limits
const MAX_ROOM_NAME_LEN: usize = 32;
const MAX_ROOMS: usize = 100;
const MAX_PLAYER_NAME_LEN: usize = 20;
const MAX_CHAT_MSG_LEN: usize = 200;
const MAX_STREAM_BUFFER: usize = 65536; // 64 KB leftover buffer cap
const STREAM_MSG_RATE_TICKS: u32 = 4;   // min ticks (200ms) between stream messages per client

// Bots. Overridable via the MIN_PLAYERS env var — 150 is right for production, but
// local testing (and anything that needs room to grow) wants a far smaller field.
fn min_players() -> usize {
    static V: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        std::env::var("MIN_PLAYERS").ok().and_then(|s| s.parse().ok()).unwrap_or(150)
    })
}

const BOT_NAMES: &[&str] = &[
    "Munch", "Blob", "NomNom", "Chomper", "Jelly",
    "Dot", "Splat", "Goober", "Nibble", "Morsel",
    "Snack", "Gulp", "Bloop", "Ooze", "Wiggles",
];

// Bot personality system
struct BotParams {
    flee_ratio: f32,
    flee_range: f32,
    chase_range: f32,
    chase_ratio: f32,
    chase_bots: bool,
    split_chance: f32,
    pellet_range: f32,
    wander_min: u32,
    wander_max: u32,
    eject_chance: f32,
    edge_bias: f32,
}

fn bot_params(personality: u8) -> BotParams {
    match personality {
        0 => BotParams { // Grazer — passive pellet farmer
            flee_ratio: 1.05, flee_range: 400.0,
            chase_range: 100.0, chase_ratio: 1.5, chase_bots: false,
            split_chance: 0.0, pellet_range: 350.0,
            wander_min: 80, wander_max: 140,
            eject_chance: 0.0, edge_bias: 0.0,
        },
        1 => BotParams { // Hunter — aggressive predator
            flee_ratio: 1.5, flee_range: 200.0,
            chase_range: 400.0, chase_ratio: 1.1, chase_bots: true,
            split_chance: 0.15, pellet_range: 150.0,
            wander_min: 15, wander_max: 40,
            eject_chance: 0.0, edge_bias: 0.0,
        },
        2 => BotParams { // Opportunist — balanced, context-sensitive
            flee_ratio: 1.2, flee_range: 300.0,
            chase_range: 250.0, chase_ratio: 1.3, chase_bots: true,
            split_chance: 0.08, pellet_range: 200.0,
            wander_min: 40, wander_max: 80,
            eject_chance: 0.02, edge_bias: 0.0,
        },
        _ => BotParams { // Coward — survival-focused, edge-hugger
            flee_ratio: 1.0, flee_range: 500.0,
            chase_range: 80.0, chase_ratio: 1.1, chase_bots: false,
            split_chance: 0.0, pellet_range: 250.0,
            wander_min: 100, wander_max: 200,
            eject_chance: 0.0, edge_bias: 0.6,
        },
    }
}

// Spatial grid
const GRID_SIZE: f32 = 200.0;

// --- Data structures ---

fn process_rss_kb() -> u32 {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/self/statm").ok()
            .and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok())
            .map(|pages| (pages * 4096 / 1024) as u32) // pages -> KB
            .unwrap_or(0)
    }
    #[cfg(not(target_os = "linux"))]
    { 0 }
}

fn mass_to_radius(mass: f32) -> f32 {
    mass.sqrt() * RADIUS_FACTOR
}

// Quantize position offset to i16 (1/4 game-unit precision, ±8191 range)
fn quantize_pos(offset: f32) -> i16 {
    (offset * 4.0).clamp(-32767.0, 32767.0) as i16
}

// Quantize radius to u8 (0-255 maps to 0-255 game units, clamped)
fn quantize_radius(r: f32) -> u8 {
    r.clamp(0.0, 255.0) as u8
}

fn speed_for_mass(mass: f32) -> f32 {
    BASE_SPEED * mass.powf(SPEED_EXPONENT)
}

static NEXT_CELL_ID: AtomicU64 = AtomicU64::new(0);

struct Cell {
    id: u16,
    x: f32,
    y: f32,
    mass: f32,
    // Launch state: when a cell is split off, it travels in a fixed direction
    // for launch_ticks, then moves normally. During launch, it ignores player input.
    launch_dx: f32,
    launch_dy: f32,
    launch_ticks: u32,
    // Merge: cells can only merge after this countdown reaches 0
    merge_timer: u32,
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
    target_x: f32,
    target_y: f32,
    last_input_seq: u32,
    prev_actions: u8,
    name: String,
    color: u8,
    eject_cooldown: u8,
    is_bot: bool,
    wander_ticks: u32,
    wander_dx: f32,
    wander_dy: f32,
    ai_cooldown: u8,  // ticks until next AI re-evaluation (holds direction between evals)
    personality: u8,   // 0=Grazer, 1=Hunter, 2=Opportunist, 3=Coward, 255=human
    // Class & ability state. Effect timers are tick counts, decremented once per tick.
    class_id: u8,
    ability_cd: u16,   // ticks until the ability is ready again
    dash_ticks: u8,    // Glass Cannon: speed burst remaining
    slow_ticks: u8,    // hit by a Cryomancer nova
    invuln_ticks: u8,  // Tank: cannot be eaten
    // Death/spectate: player stays in world during spectate so snapshots keep flowing
    death_tick: u32,                    // 0 = alive, >0 = tick when died
    spectate_target: Option<u64>,       // killer's player ID for camera
    spectate_cam: (f32, f32, f32),      // (x, y, zoom) last known spectate camera
}

impl Player {
    fn new(name: String, color: u8, spawn_x: f32, spawn_y: f32) -> Self {
        Self {
            cells: vec![Cell::new(spawn_x, spawn_y, START_MASS)],
            target_x: 0.0, target_y: 0.0,
            last_input_seq: 0, prev_actions: 0,
            name, color, eject_cooldown: 0,
            is_bot: false, wander_ticks: 0, wander_dx: 0.0, wander_dy: 0.0, ai_cooldown: 0, personality: 255,
            class_id: CLASS_WIZARD, ability_cd: 0, dash_ticks: 0, slow_ticks: 0, invuln_ticks: 0,
            death_tick: 0, spectate_target: None, spectate_cam: (MAP_W / 2.0, MAP_H / 2.0, 0.5),
        }
    }

    fn total_mass(&self) -> f32 {
        self.cells.iter().map(|c| c.mass).sum()
    }

    fn center_of_mass(&self) -> (f32, f32) {
        let total = self.total_mass();
        if total < 0.01 { return (MAP_W / 2.0, MAP_H / 2.0); }
        let cx: f32 = self.cells.iter().map(|c| c.x * c.mass).sum::<f32>() / total;
        let cy: f32 = self.cells.iter().map(|c| c.y * c.mass).sum::<f32>() / total;
        (cx, cy)
    }

    fn zoom(&self) -> f32 {
        (64.0 / self.total_mass()).min(1.0).powf(0.4).clamp(0.05, 1.0)
    }

    fn viewport_radius(&self) -> f32 {
        // Half-diagonal of the viewport in game units
        let z = self.zoom();
        // Assume ~1920x1080 screen, but be generous
        (1200.0 / z).max(600.0)
    }
}

static NEXT_PELLET_ID: AtomicU64 = AtomicU64::new(0);

struct Pellet {
    id: u16,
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
    boost_ticks: u32,
    color: u8,
}

struct Virus {
    x: f32,
    y: f32,
    fed_count: u8,
}

// Lightweight read-only copies for snapshot building outside the world lock
struct SnapCell {
    id: u16,
    x: f32,
    y: f32,
    radius: f32,
}

struct SnapPlayer {
    color: u8,
    last_input_seq: u32,
    cell_count: u16,
    death_tick: u32,
    spectate_target: Option<u64>,
    spectate_cam: (f32, f32, f32),
    cam_x: f32,
    cam_y: f32,
    zoom: f32,
    view_r: f32,
    cells: Vec<SnapCell>,
    class_id: u8,
    ability_cd: u16,
    dash_ticks: u8,
    slow_ticks: u8,
    invuln_ticks: u8,
}

struct SnapEjected {
    x: f32,
    y: f32,
    radius: f32,
    color: u8,
}


// Shrinking safe zone. Current (cx, cy, r) chases the target (tcx, tcy, tr) at a
// capped rate, so the edge slides instead of teleporting on each shrink. Both are
// sent to clients, which reproduce the same easing locally between updates.
struct Storm {
    cx: f32,
    cy: f32,
    r: f32,
    tcx: f32,
    tcy: f32,
    tr: f32,
    timer: u32,
    // Where this cycle's final zone will land. Forest-run always converges on the map
    // centre because its P2P peers had to agree without a server; we're authoritative
    // and broadcast the centre, so each cycle can pick a fresh spot instead.
    focus_x: f32,
    focus_y: f32,
}

impl Storm {
    fn new() -> Self {
        let (cx, cy) = (MAP_W / 2.0, MAP_H / 2.0);
        // Start large enough to cover the whole map — no storm anywhere at t=0.
        let r = (cx * cx + cy * cy).sqrt();
        // Keep the focus off the very edge so the final zone is never half off-map.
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
                // Converge on this cycle's focus point. Clients never compute this —
                // they're told the centre — so there's nothing to keep in sync.
                self.tcx += (self.focus_x - self.tcx) * STORM_CENTER_PULL;
                self.tcy += (self.focus_y - self.tcy) * STORM_CENTER_PULL;
                shrank = true;
            } else {
                // Fully closed. Forest-run ends the match here, but this arena is a
                // persistent room with no match lifecycle — so the zone reopens after
                // one period at minimum instead of leaving the map permanently
                // uninhabitable outside a 400-unit circle.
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
    players: HashMap<u64, Player>,
    pellets: Vec<Pellet>,
    ejected: Vec<EjectedMass>,
    viruses: Vec<Virus>,
    storm: Storm,
}

impl World {
    fn new() -> Self {
        let mut w = Self {
            players: HashMap::new(),
            pellets: Vec::new(),
            ejected: Vec::new(),
            viruses: Vec::new(),
            storm: Storm::new(),
        };
        // Spawn initial pellets
        for _ in 0..PELLET_COUNT {
            w.pellets.push(random_pellet());
        }
        // Spawn initial viruses
        for _ in 0..VIRUS_COUNT {
            w.viruses.push(random_virus());
        }
        w
    }
}

fn rand_f32() -> f32 {
    // Simple fast PRNG using thread-local state — good enough for pellet spawning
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

// Find a spawn position at least `min_dist` away from all existing player cells, and
// always INSIDE the storm's safe zone. Sampling the whole map would be an instant death
// sentence once the zone has shrunk, since most of the map is lethal by then.
// Tries up to 20 random positions, falls back to best-of-tries if none is clear.
fn safe_spawn_pos(players: &HashMap<u64, Player>, storm: &Storm, min_dist: f32) -> (f32, f32) {
    let margin = 50.0;
    let min_dist_sq = min_dist * min_dist;
    let usable_r = (storm.r - SPAWN_STORM_MARGIN).max(0.0);
    // Uniform over the safe disc (sqrt keeps it from clustering at the centre),
    // clamped into the map.
    let sample = || {
        if usable_r <= 1.0 {
            return (
                storm.cx.clamp(margin, MAP_W - margin),
                storm.cy.clamp(margin, MAP_H - margin),
            );
        }
        let a = rand_f32() * std::f32::consts::TAU;
        let rr = usable_r * rand_f32().sqrt();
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
        for p in players.values() {
            for c in &p.cells {
                let dx = x - c.x;
                let dy = y - c.y;
                closest = closest.min(dx * dx + dy * dy);
            }
        }
        if closest > min_dist_sq {
            return (x, y); // found a clear spot
        }
        if closest > best_min_d {
            best_min_d = closest;
            best_pos = (x, y);
        }
    }
    best_pos // best of 20 tries
}

fn random_pellet() -> Pellet {
    let id = (NEXT_PELLET_ID.fetch_add(1, Ordering::Relaxed) & 0xFFFF) as u16;
    // Clumped distribution: 15% chance to cluster around a random hotspot, 85% uniform
    let (x, y) = if rand_f32() < 0.15 {
        // Pick a cluster center (quantized to ~20 hotspots), then scatter within radius 400
        let cx = (rand_f32() * 5.0).floor() * (MAP_W / 5.0) + MAP_W / 10.0;
        let cy = (rand_f32() * 4.0).floor() * (MAP_H / 4.0) + MAP_H / 8.0;
        let angle = rand_f32() * std::f32::consts::TAU;
        let dist = rand_f32().sqrt() * 400.0; // sqrt for uniform area distribution within circle
        ((cx + angle.cos() * dist).clamp(0.0, MAP_W),
         (cy + angle.sin() * dist).clamp(0.0, MAP_H))
    } else {
        (rand_f32() * MAP_W, rand_f32() * MAP_H)
    };
    Pellet { id, x, y, color: (rand_f32() * 8.0) as u8 }
}

fn random_virus() -> Virus {
    Virus {
        x: 100.0 + rand_f32() * (MAP_W - 200.0),
        y: 100.0 + rand_f32() * (MAP_H - 200.0),
        fed_count: 0,
    }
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

struct SpatialGrid {
    cells: HashMap<(i32, i32), Vec<(u64, usize)>>, // (player_id, cell_index)
}

impl SpatialGrid {
    fn new() -> Self { Self { cells: HashMap::new() } }

    fn key(x: f32, y: f32) -> (i32, i32) {
        ((x / GRID_SIZE) as i32, (y / GRID_SIZE) as i32)
    }

    fn insert(&mut self, x: f32, y: f32, player_id: u64, cell_idx: usize) {
        self.cells.entry(Self::key(x, y)).or_default().push((player_id, cell_idx));
    }

    // Zero-allocation: calls f for each nearby entry instead of collecting into a Vec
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
}

// Spatial grid for pellet/ejected queries (avoids O(cells * all) brute force)
struct PelletGrid {
    cells: HashMap<(i32, i32), Vec<usize>>, // entity index
}

impl PelletGrid {
    fn new() -> Self { Self { cells: HashMap::new() } }

    fn insert(&mut self, x: f32, y: f32, idx: usize) {
        self.cells.entry(SpatialGrid::key(x, y)).or_default().push(idx);
    }

    fn for_nearby(&self, x: f32, y: f32, mut f: impl FnMut(usize)) {
        let (gx, gy) = SpatialGrid::key(x, y);
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(v) = self.cells.get(&(gx + dx, gy + dy)) {
                    for &idx in v { f(idx); }
                }
            }
        }
    }
}

// --- Room management ---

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
                let name = world.players.get(&id).map(|p| p.name.as_str()).unwrap_or("?");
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
            if world.players.remove(id).is_some() {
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

fn tick_room(room: &Room) {
    let tick = room.tick_count.fetch_add(1, Ordering::Relaxed);
    let mut world = room.world.lock().unwrap();
    if world.players.is_empty() { return; }

    // Collect human positions for dormant bot check (bots >1500 units from any human run at half tick rate)
    let human_positions: Vec<(f32, f32)> = world.players.values()
        .filter(|p| !p.is_bot && p.death_tick == 0)
        .map(|p| p.center_of_mass())
        .collect();
    let is_dormant = |p: &Player| -> bool {
        if !p.is_bot || tick % 2 == 0 { return false; } // only dormant on odd ticks
        let (bx, by) = p.center_of_mass();
        human_positions.iter().all(|&(hx, hy)| {
            let dx = bx - hx;
            let dy = by - hy;
            dx * dx + dy * dy > 1500.0 * 1500.0
        })
    };

    // 1. Process inputs + move cells
    let player_ids: Vec<u64> = world.players.keys().copied().collect();
    let mut new_ejected: Vec<EjectedMass> = Vec::new();
    let mut new_cells: Vec<(u64, Cell)> = Vec::new(); // (player_id, new_cell) for splits
    let mut nova_casts: Vec<(u64, f32, f32)> = Vec::new(); // (caster_id, x, y) for Frost Nova

    for &pid in &player_ids {
        let player = match world.players.get_mut(&pid) {
            Some(p) => p,
            None => continue,
        };

        // Dormant bots skip movement on odd ticks
        if is_dormant(player) { continue; }

        // Decrement eject cooldown
        player.eject_cooldown = player.eject_cooldown.saturating_sub(1);

        // Ability cooldown + active effect timers
        player.ability_cd = player.ability_cd.saturating_sub(1);
        player.dash_ticks = player.dash_ticks.saturating_sub(1);
        player.slow_ticks = player.slow_ticks.saturating_sub(1);
        player.invuln_ticks = player.invuln_ticks.saturating_sub(1);

        // Dash and Frost Nova both scale movement. Multiplicative, so a dashing
        // player who gets frozen ends up somewhere sensible in between.
        let mut speed_mul = 1.0;
        if player.dash_ticks > 0 { speed_mul *= DASH_SPEED_MUL; }
        if player.slow_ticks > 0 { speed_mul *= SLOW_SPEED_MUL; }

        let tx = player.target_x;
        let ty = player.target_y;
        let actions = player.prev_actions;

        // Compute target point: center of mass + direction * CURSOR_DISTANCE
        let (cx, cy) = player.center_of_mass();
        let dir_len = (tx * tx + ty * ty).sqrt();
        let (ndx, ndy) = if dir_len > 0.01 { (tx / dir_len, ty / dir_len) } else { (0.0, 0.0) };
        let target_px = cx + ndx * CURSOR_DISTANCE;
        let target_py = cy + ndy * CURSOR_DISTANCE;

        // Move each cell independently toward target point
        for cell in &mut player.cells {
            if cell.launch_ticks > 0 {
                // Launching: travel in fixed direction, decelerating
                let frac = cell.launch_ticks as f32 / SPLIT_LAUNCH_TICKS as f32;
                cell.x += cell.launch_dx * SPLIT_LAUNCH_SPEED * frac;
                cell.y += cell.launch_dy * SPLIT_LAUNCH_SPEED * frac;
                cell.launch_ticks -= 1;
            } else if ndx != 0.0 || ndy != 0.0 {
                let dx = target_px - cell.x;
                let dy = target_py - cell.y;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist > 1.0 {
                    let max_speed = speed_for_mass(cell.mass) * speed_mul;
                    let speed = max_speed * (dist / CURSOR_DISTANCE).min(1.0);
                    cell.x += (dx / dist) * speed;
                    cell.y += (dy / dist) * speed;
                }
            }
            let r = cell.radius();
            cell.x = cell.x.clamp(r, MAP_W - r);
            cell.y = cell.y.clamp(r, MAP_H - r);
            cell.merge_timer = cell.merge_timer.saturating_sub(1);
        }

        // Split (edge-triggered: bit 0)
        if actions & 1 != 0 {
            let mut splits = Vec::new();
            let mut indices: Vec<usize> = (0..player.cells.len()).collect();
            indices.sort_by(|&a, &b| player.cells[b].mass.partial_cmp(&player.cells[a].mass).unwrap());
            let current_count = player.cells.len();
            let mut added = 0;
            let len = (tx * tx + ty * ty).sqrt().max(0.01);
            let dir_x = tx / len;
            let dir_y = ty / len;
            for &idx in &indices {
                if current_count + added >= MAX_CELLS { break; }
                if player.cells[idx].mass < MIN_MASS_SPLIT { continue; }
                splits.push((idx, dir_x, dir_y));
                added += 1;
            }
            for (idx, dx, dy) in splits {
                let half = player.cells[idx].mass / 2.0;
                player.cells[idx].mass = half;
                let mut new_cell = Cell::new(player.cells[idx].x, player.cells[idx].y, half);
                new_cell.launch_dx = dx;
                new_cell.launch_dy = dy;
                new_cell.launch_ticks = SPLIT_LAUNCH_TICKS;
                new_cell.merge_timer = MERGE_DELAY_TICKS;
                new_cells.push((pid, new_cell));
            }
        }

        // Eject mass (level-triggered: bit 1, server rate-limits)
        if actions & 2 != 0 && player.eject_cooldown == 0 {
            // Find largest cell with enough mass
            if let Some(idx) = player.cells.iter().enumerate()
                .filter(|(_, c)| c.mass >= MIN_MASS_EJECT)
                .max_by(|(_, a), (_, b)| a.mass.partial_cmp(&b.mass).unwrap())
                .map(|(i, _)| i)
            {
                let cell = &mut player.cells[idx];
                cell.mass -= EJECT_MASS_COST;
                let len = (tx * tx + ty * ty).sqrt().max(0.01);
                let dx = tx / len;
                let dy = ty / len;
                let r = cell.radius();
                new_ejected.push(EjectedMass {
                    x: cell.x + dx * (r + 5.0),
                    y: cell.y + dy * (r + 5.0),
                    mass: EJECT_PELLET_MASS,
                    vx: dx * EJECT_SPEED,
                    vy: dy * EJECT_SPEED,
                    boost_ticks: EJECT_DECEL_TICKS,
                    color: player.color,
                });
                player.eject_cooldown = EJECT_COOLDOWN_TICKS;
            }
        }

        // Ability (edge-triggered: bit 2). Every class pays a slice of total mass;
        // Frost Nova is the only one that touches other players, so it's queued and
        // applied after this loop rather than fighting the borrow here.
        if actions & 4 != 0 && player.ability_cd == 0 && !player.cells.is_empty() {
            let total = player.total_mass();
            if total >= ABILITY_MIN_MASS {
                let class_id = player.class_id;
                let (px, py) = player.center_of_mass();
                let len = (tx * tx + ty * ty).sqrt();
                let (adx, ady) = if len > 0.01 { (tx / len, ty / len) } else { (0.0, 0.0) };
                let mut cast = true;

                match class_id {
                    CLASS_WIZARD => {
                        // Blink: shift every cell by the same offset so the blob keeps
                        // its shape instead of collapsing to a point.
                        if adx == 0.0 && ady == 0.0 {
                            cast = false;
                        } else {
                            for cell in &mut player.cells {
                                let r = cell.radius();
                                cell.x = (cell.x + adx * BLINK_DISTANCE).clamp(r, MAP_W - r);
                                cell.y = (cell.y + ady * BLINK_DISTANCE).clamp(r, MAP_H - r);
                            }
                        }
                    }
                    CLASS_TANK => player.invuln_ticks = BULWARK_TICKS,
                    CLASS_GLASS => player.dash_ticks = DASH_TICKS,
                    CLASS_CRYO => nova_casts.push((pid, px, py)),
                    CLASS_RANGER => {
                        // Recall: pull scattered cells back toward centre of mass. Only
                        // worth casting when actually split up.
                        if player.cells.len() < 2 {
                            cast = false;
                        } else {
                            for cell in &mut player.cells {
                                let dx = px - cell.x;
                                let dy = py - cell.y;
                                let d = (dx * dx + dy * dy).sqrt();
                                if d > 1.0 {
                                    let step = RECALL_PULL.min(d);
                                    let r = cell.radius();
                                    cell.x = (cell.x + dx / d * step).clamp(r, MAP_W - r);
                                    cell.y = (cell.y + dy / d * step).clamp(r, MAP_H - r);
                                }
                            }
                        }
                    }
                    _ => cast = false,
                }

                if cast {
                    // Charge the cost proportionally so a split player doesn't lose one
                    // whole cell, and never below the floor that keeps a cell alive.
                    let frac = ability_cost_frac(class_id);
                    for cell in &mut player.cells {
                        cell.mass = (cell.mass * (1.0 - frac)).max(CELL_MIN_MASS + 0.5);
                    }
                    player.ability_cd = ABILITY_COOLDOWN_TICKS;
                }
            }
        }

        // Clear the edge-triggered flags (split = bit 0, ability = bit 2) so each
        // fires once per tick. The datagram reader deliberately preserves unconsumed
        // ones, so this is the only place they get cleared; it also stops bots (whose
        // AI runs every 5 ticks) from cascading splits.
        player.prev_actions &= !5u8;
    }

    // Frost Nova: slow every rival with a cell inside the blast. Applied here because
    // it reaches across players, which the per-player loop above can't borrow.
    for &(caster_id, nx, ny) in &nova_casts {
        for (&pid, player) in world.players.iter_mut() {
            if pid == caster_id || player.death_tick > 0 { continue; }
            let caught = player.cells.iter().any(|c| {
                let dx = c.x - nx;
                let dy = c.y - ny;
                dx * dx + dy * dy <= NOVA_RADIUS * NOVA_RADIUS
            });
            if caught { player.slow_ticks = NOVA_SLOW_TICKS; }
        }
    }
    if !nova_casts.is_empty() {
        for &(caster_id, nx, ny) in &nova_casts {
            let _ = room.event_tx.send((u64::MAX, format!("!nova:{caster_id}:{}:{}", nx as i32, ny as i32)));
        }
    }

    // Add new cells from splits
    for (pid, cell) in new_cells {
        if let Some(player) = world.players.get_mut(&pid) {
            if player.cells.len() < MAX_CELLS {
                player.cells.push(cell);
            }
        }
    }
    world.ejected.extend(new_ejected);

    // 1b. Push apart same-player cells that can't merge yet (skip cells in launch)
    for player in world.players.values_mut() {
        if player.cells.len() < 2 { continue; }
        let n = player.cells.len();
        for i in 0..n {
            for j in (i + 1)..n {
                // Don't push cells that are still launching
                if player.cells[i].launch_ticks > 0 || player.cells[j].launch_ticks > 0 { continue; }
                // Don't push cells that can merge (timer expired)
                if player.cells[i].merge_timer == 0 && player.cells[j].merge_timer == 0 { continue; }
                let dx = player.cells[j].x - player.cells[i].x;
                let dy = player.cells[j].y - player.cells[i].y;
                let dist = (dx * dx + dy * dy).sqrt();
                let ri = player.cells[i].radius();
                let rj = player.cells[j].radius();
                let min_dist = ri + rj;
                if dist < min_dist {
                    let overlap = min_dist - dist;
                    let push = overlap * 0.4;
                    if dist < 0.01 {
                        // Coincident — push apart along deterministic axis
                        let angle = (player.cells[i].id.wrapping_mul(7) as f32) * 0.01;
                        let (nx, ny) = (angle.cos(), angle.sin());
                        player.cells[i].x -= nx * push;
                        player.cells[i].y -= ny * push;
                        player.cells[j].x += nx * push;
                        player.cells[j].y += ny * push;
                    } else {
                        let nx = dx / dist;
                        let ny = dy / dist;
                        player.cells[i].x -= nx * push;
                        player.cells[i].y -= ny * push;
                        player.cells[j].x += nx * push;
                        player.cells[j].y += ny * push;
                    }
                }
            }
        }
        // Re-clamp after pushing
        for cell in &mut player.cells {
            let r = cell.radius();
            cell.x = cell.x.clamp(r, MAP_W - r);
            cell.y = cell.y.clamp(r, MAP_H - r);
        }
    }

    // 2. Merge same-player cells (only when both timers expired and overlapping)
    for player in world.players.values_mut() {
        if player.cells.len() < 2 { continue; }
        let n = player.cells.len();
        for i in 0..n {
            for j in (i + 1)..n {
                if player.cells[i].mass < 0.1 || player.cells[j].mass < 0.1 { continue; }
                if player.cells[i].merge_timer > 0 || player.cells[j].merge_timer > 0 { continue; }
                let dx = player.cells[j].x - player.cells[i].x;
                let dy = player.cells[j].y - player.cells[i].y;
                let dist_sq = dx * dx + dy * dy;
                let ri = player.cells[i].radius();
                let rj = player.cells[j].radius();
                if dist_sq < (ri + rj) * (ri + rj) {
                    player.cells[i].mass += player.cells[j].mass;
                    player.cells[j].mass = 0.0;
                }
            }
        }
        player.cells.retain(|c| c.mass > 0.1);
    }

    // 3. Build spatial grid for player cells
    let mut grid = SpatialGrid::new();
    for (&pid, player) in &world.players {
        for (ci, cell) in player.cells.iter().enumerate() {
            grid.insert(cell.x, cell.y, pid, ci);
        }
    }

    // 4. Player eating player (cross-player cell collision)
    let mut eat_events: Vec<(u64, usize, u64, usize)> = Vec::new(); // (eater_pid, eater_ci, victim_pid, victim_ci)
    for (&pid, player) in &world.players {
        for (ci, cell) in player.cells.iter().enumerate() {
            let r = cell.radius();
            grid.for_nearby(cell.x, cell.y, |&(other_pid, other_ci)| {
                if other_pid == pid { return; }
                if let Some(other_player) = world.players.get(&other_pid) {
                    if other_ci >= other_player.cells.len() { return; }
                    // Tank's Bulwark: uneatable while it lasts
                    if other_player.invuln_ticks > 0 { return; }
                    let other_cell = &other_player.cells[other_ci];
                    let or = other_cell.radius();
                    if r <= or * EAT_RATIO { return; }
                    let dx = cell.x - other_cell.x;
                    let dy = cell.y - other_cell.y;
                    let dist = (dx * dx + dy * dy).sqrt();
                    if dist < r - or * EAT_OVERLAP {
                        eat_events.push((pid, ci, other_pid, other_ci));
                    }
                }
            });
        }
    }

    // Capture killer positions BEFORE cells are removed (needed for spectate camera in chain-eat scenarios)
    let killer_positions: HashMap<u64, (f32, f32, f32)> = {
        let mut map = HashMap::new();
        for &(eater_pid, _, _, _) in &eat_events {
            if !map.contains_key(&eater_pid) {
                if let Some(p) = world.players.get(&eater_pid) {
                    let (cx, cy) = p.center_of_mass();
                    map.insert(eater_pid, (cx, cy, p.zoom()));
                }
            }
        }
        map
    };

    // Apply eat events
    let mut killed_cells: HashMap<u64, Vec<usize>> = HashMap::new();
    let mut kill_feed: Vec<(String, String)> = Vec::new();
    for (eater_pid, eater_ci, victim_pid, victim_ci) in &eat_events {
        if killed_cells.get(victim_pid).map_or(false, |v| v.contains(victim_ci)) { continue; }
        if let (Some(eater), Some(victim)) = (
            world.players.get(eater_pid),
            world.players.get(victim_pid),
        ) {
            if *eater_ci < eater.cells.len() && *victim_ci < victim.cells.len() {
                let victim_mass = victim.cells[*victim_ci].mass;
                killed_cells.entry(*victim_pid).or_default().push(*victim_ci);
                // We'll apply mass transfer after
                if let Some(e) = world.players.get_mut(eater_pid) {
                    if *eater_ci < e.cells.len() {
                        e.cells[*eater_ci].mass += victim_mass;
                    }
                }
            }
        }
    }
    // Remove eaten cells, build kill feed
    for (victim_pid, mut indices) in killed_cells {
        // Pre-lookup eater name before mutable borrow
        let eater_name = eat_events.iter()
            .find(|(_, _, vp, _)| *vp == victim_pid)
            .and_then(|(ep, _, _, _)| world.players.get(ep).map(|p| p.name.clone()));

        if let Some(player) = world.players.get_mut(&victim_pid) {
            indices.sort_unstable();
            indices.dedup();
            for &i in indices.iter().rev() {
                if i < player.cells.len() {
                    player.cells.swap_remove(i);
                }
            }
            if player.cells.is_empty() {
                if let Some(ename) = eater_name {
                    kill_feed.push((ename, player.name.clone()));
                }
            }
        }
    }
    // --- Storm: shrink the safe zone, then drain anything caught outside it ---
    // Runs after eating so cells are at their final positions for this tick, and
    // before the death sweep below so a player drained to nothing dies this tick
    // (with no killer, which the sweep already handles).
    let (storm_event, storm_deaths) = {
        let World { players, storm, .. } = &mut *world;
        let (shrank, reopened) = storm.step();
        let drain_frac = STORM_DRAIN_FRAC * TICK_MS as f32 / 1000.0;
        let drain_min = STORM_DRAIN_MIN * TICK_MS as f32 / 1000.0;
        let mut deaths: Vec<u64> = Vec::new();
        for (&pid, player) in players.iter_mut() {
            if player.death_tick > 0 || player.cells.is_empty() { continue; }
            let mut caught = false;
            for cell in &mut player.cells {
                if !storm.contains(cell.x, cell.y) {
                    cell.mass -= (cell.mass * drain_frac).max(drain_min);
                    caught = true;
                }
            }
            if caught {
                player.cells.retain(|c| c.mass > CELL_MIN_MASS);
                if player.cells.is_empty() { deaths.push(pid); }
            }
        }
        // Storm state is small and changes smoothly — 2Hz is plenty, the client eases between.
        if tick % 10 == 7 {
            let _ = room.event_tx.send((u64::MAX, format!(
                "!storm:{}:{}:{}:{}:{}:{}:{}",
                storm.cx as i32, storm.cy as i32, storm.r as i32,
                storm.tcx as i32, storm.tcy as i32, storm.tr as i32,
                storm.timer
            )));
        }
        (if reopened { 2u8 } else if shrank { 1u8 } else { 0u8 }, deaths)
    };
    match storm_event {
        1 => { let _ = room.event_tx.send((u64::MAX, "!event:storm".to_string())); }
        2 => { let _ = room.event_tx.send((u64::MAX, "!event:storm_reset".to_string())); }
        _ => {}
    }
    for pid in &storm_deaths {
        if let Some(p) = world.players.get(pid) {
            let _ = room.event_tx.send((u64::MAX, format!("!event:storm_kill:{}", p.name)));
        }
    }

    // Mark newly dead players (cells eaten or drained by the storm) — they stay in
    // world.players during spectate
    let newly_dead: Vec<u64> = world.players.iter()
        .filter(|(_, p)| p.cells.is_empty() && p.death_tick == 0)
        .map(|(&id, _)| id)
        .collect();
    for (ename, vname) in &kill_feed {
        let _ = room.event_tx.send((u64::MAX, format!("!event:eat:{ename}:{vname}")));
    }
    // Send death notification on the reliable stream + mark player as dead
    // First pass: collect killer camera positions (use pre-captured positions from before cell removal)
    let death_info: Vec<(u64, Option<u64>, (f32, f32, f32))> = newly_dead.iter().map(|&vid| {
        let killer_id = eat_events.iter()
            .find(|(_, _, vp, _)| *vp == vid)
            .map(|(ep, _, _, _)| *ep);
        let cam = killer_id
            .and_then(|kid| killer_positions.get(&kid))
            .copied()
            .unwrap_or((MAP_W / 2.0, MAP_H / 2.0, 0.5));
        (vid, killer_id, cam)
    }).collect();
    // Second pass: apply death state (mutable borrow)
    for (victim_id, killer_id, cam) in &death_info {
        let _ = room.event_tx.send((u64::MAX, format!("!dead:{victim_id}")));
        if let Some(player) = world.players.get_mut(victim_id) {
            player.death_tick = tick;
            player.spectate_target = *killer_id;
            player.spectate_cam = *cam;
        }
    }
    // Update spectate camera for all dead players (follow killer in real-time)
    let dead_spectators: Vec<(u64, Option<u64>)> = world.players.iter()
        .filter(|(_, p)| p.death_tick > 0)
        .map(|(&id, p)| (id, p.spectate_target))
        .collect();
    for (dead_id, target) in dead_spectators {
        if let Some(killer_id) = target {
            if let Some(killer) = world.players.get(&killer_id) {
                let (cx, cy) = killer.center_of_mass();
                let z = killer.zoom();
                if let Some(dead_player) = world.players.get_mut(&dead_id) {
                    dead_player.spectate_cam = (cx, cy, z);
                }
            }
        }
    }
    // Remove players who have been dead for the full spectate duration
    let expired: Vec<u64> = world.players.iter()
        .filter(|(_, p)| p.death_tick > 0 && tick.saturating_sub(p.death_tick) > SPECTATE_TICKS)
        .map(|(&id, _)| id)
        .collect();
    for &id in &expired {
        world.players.remove(&id);
    }

    // 5. Pellet consumption (spatial-indexed for O(cells * nearby) instead of O(cells * all_pellets))
    {
    let World { players, pellets, ejected, viruses, storm } = &mut *world;
    let mut pellet_grid = PelletGrid::new();
    for (pi, pellet) in pellets.iter().enumerate() {
        pellet_grid.insert(pellet.x, pellet.y, pi);
    }
    let mut eaten_pellet_ids: Vec<u16> = Vec::new();
    for player in players.values_mut() {
        for cell in &mut player.cells {
            let r = cell.radius();
            let r_sq = (r + PELLET_RADIUS) * (r + PELLET_RADIUS);
            pellet_grid.for_nearby(cell.x, cell.y, |pi| {
                if pi >= pellets.len() { return; }
                let pellet = &pellets[pi];
                let dx = cell.x - pellet.x;
                let dy = cell.y - pellet.y;
                if dx * dx + dy * dy < r_sq {
                    cell.mass += PELLET_MASS;
                    eaten_pellet_ids.push(pellet.id);
                }
            });
        }
    }
    eaten_pellet_ids.sort_unstable();
    eaten_pellet_ids.dedup();
    if !eaten_pellet_ids.is_empty() {
        let mut msg = String::from("!pellet:eat:");
        for (i, &id) in eaten_pellet_ids.iter().enumerate() {
            if i > 0 { msg.push(','); }
            msg.push_str(&id.to_string());
        }
        let _ = room.event_tx.send((u64::MAX, msg));
    }
    pellets.retain(|p| !eaten_pellet_ids.contains(&p.id));

    // 6. Ejected mass consumption (spatial-indexed)
    let mut ejected_grid = PelletGrid::new(); // reuse PelletGrid type for ejected mass
    for (ei, ej) in ejected.iter().enumerate() {
        if ej.boost_ticks == 0 { // only index stationary ejected mass
            ejected_grid.insert(ej.x, ej.y, ei);
        }
    }
    let mut eaten_ejected: Vec<usize> = Vec::new();
    for player in players.values_mut() {
        for cell in &mut player.cells {
            let r = cell.radius();
            ejected_grid.for_nearby(cell.x, cell.y, |ei| {
                if ei >= ejected.len() { return; }
                let ej = &ejected[ei];
                let er = mass_to_radius(ej.mass);
                let dx = cell.x - ej.x;
                let dy = cell.y - ej.y;
                if dx * dx + dy * dy < (r + er) * (r + er) && r > er * EAT_RATIO {
                    cell.mass += ej.mass;
                    eaten_ejected.push(ei);
                }
            });
        }
    }
    eaten_ejected.sort_unstable();
    eaten_ejected.dedup();
    for i in eaten_ejected.into_iter().rev() {
        ejected.swap_remove(i);
    }

    // 7. Virus interaction (still using destructured fields)
    let virus_r = mass_to_radius(VIRUS_MASS);
    let mut virus_fed_spawns: Vec<(f32, f32, f32, f32)> = Vec::new(); // (src_x, src_y, dx, dy)
    let mut popped_viruses: Vec<usize> = Vec::new();

    // Check ejected mass feeding viruses
    let mut eaten_ej_by_virus: Vec<usize> = Vec::new();
    for (ei, ej) in ejected.iter().enumerate() {
        if ej.boost_ticks == 0 { continue; }
        for (_vi, virus) in viruses.iter_mut().enumerate() {
            let dx = ej.x - virus.x;
            let dy = ej.y - virus.y;
            if dx * dx + dy * dy < (virus_r + mass_to_radius(ej.mass)).powi(2) {
                virus.fed_count += 1;
                eaten_ej_by_virus.push(ei);
                if virus.fed_count >= 7 {
                    virus.fed_count = 0;
                    let len = (ej.vx * ej.vx + ej.vy * ej.vy).sqrt().max(0.01);
                    virus_fed_spawns.push((virus.x, virus.y, ej.vx / len, ej.vy / len));
                }
                break;
            }
        }
    }
    eaten_ej_by_virus.sort_unstable();
    eaten_ej_by_virus.dedup();
    for i in eaten_ej_by_virus.into_iter().rev() {
        ejected.swap_remove(i);
    }

    // Spawn new viruses from fed viruses
    for (sx, sy, dx, dy) in &virus_fed_spawns {
        viruses.push(Virus {
            x: (sx + dx * 100.0).clamp(50.0, MAP_W - 50.0),
            y: (sy + dy * 100.0).clamp(50.0, MAP_H - 50.0),
            fed_count: 0,
        });
    }

    // Check large players touching viruses (pop)
    let mut pop_events: Vec<(u64, usize)> = Vec::new();
    for (&pid, player) in players.iter() {
        for cell in &player.cells {
            let r = cell.radius();
            if r <= virus_r { continue; }
            for (vi, virus) in viruses.iter().enumerate() {
                if popped_viruses.contains(&vi) { continue; }
                let dx = cell.x - virus.x;
                let dy = cell.y - virus.y;
                if dx * dx + dy * dy < (r + virus_r) * (r + virus_r) {
                    pop_events.push((pid, vi));
                    popped_viruses.push(vi);
                    break;
                }
            }
        }
    }
    // Apply virus pops
    for (pid, _vi) in &pop_events {
        if let Some(player) = players.get_mut(pid) {
            if let Some(idx) = player.cells.iter().enumerate()
                .max_by(|(_, a), (_, b)| a.mass.partial_cmp(&b.mass).unwrap())
                .map(|(i, _)| i)
            {
                let cell_mass = player.cells[idx].mass;
                let current_count = player.cells.len();
                let max_new = MAX_CELLS.saturating_sub(current_count);
                let fragment_count = max_new.min(8);
                if fragment_count > 0 {
                    let frag_mass = cell_mass / (fragment_count + 1) as f32;
                    player.cells[idx].mass = frag_mass;
                    let cx = player.cells[idx].x;
                    let cy = player.cells[idx].y;
                    for i in 0..fragment_count {
                        let angle = (i as f32 / fragment_count as f32) * std::f32::consts::TAU;
                        let mut frag = Cell::new(cx, cy, frag_mass);
                        frag.launch_dx = angle.cos();
                        frag.launch_dy = angle.sin();
                        frag.launch_ticks = SPLIT_LAUNCH_TICKS;
                        frag.merge_timer = MERGE_DELAY_TICKS;
                        player.cells.push(frag);
                    }
                }
            }
        }
    }
    popped_viruses.sort_unstable();
    popped_viruses.dedup();
    for i in popped_viruses.into_iter().rev() {
        if i < viruses.len() {
            viruses.swap_remove(i);
        }
    }

    // 8. Move ejected mass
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

    // 9. Mass decay (every 5 ticks, rate scaled by 5 to compensate)
    if tick % 5 == 0 {
        for player in players.values_mut() {
            for cell in &mut player.cells {
                if cell.mass > DECAY_THRESHOLD {
                    cell.mass -= cell.mass * DECAY_RATE * 5.0;
                }
            }
        }
    }

    // 10. Respawn pellets (every 5 ticks, offset from decay, scaled to player count)
    let human_count = players.values().filter(|p| !p.is_bot && p.death_tick == 0).count();
    let target_pellets = PELLET_COUNT + 75 * human_count;
    if tick % 5 == 2 && pellets.len() < target_pellets {
        let mut msg = String::from("!pellet:spawn:");
        let mut first = true;
        while pellets.len() < target_pellets {
            let p = random_pellet();
            if !first { msg.push(';'); }
            msg.push_str(&format!("{}:{}:{}:{}", p.id, p.x as i32, p.y as i32, p.color));
            pellets.push(p);
            first = false;
        }
        let _ = room.event_tx.send((u64::MAX, msg));
    }

    // 11. Respawn viruses (every 10 ticks)
    if tick % 10 == 4 {
        while viruses.len() < VIRUS_COUNT {
            viruses.push(random_virus());
        }
    }

    // 12. Bot lifecycle — maintain MIN_PLAYERS in the room
    let alive_players = players.values().filter(|p| p.death_tick == 0).count();
    let bot_count = players.values().filter(|p| p.is_bot && p.death_tick == 0).count();
    let total = alive_players;

    // Spawn bots if needed
    while total + (players.len() - total) < min_players() && players.len() < min_players() {
        let bot_id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let name_idx = bot_id as usize % BOT_NAMES.len();
        let color = (bot_id % 12) as u8;
        let (sx, sy) = safe_spawn_pos(players, storm, 150.0);
        let mut bot = Player::new(BOT_NAMES[name_idx].to_string(), color, sx, sy);
        bot.is_bot = true;
        let roll = rand_f32();
        bot.personality = if roll < 0.35 { 0 } else if roll < 0.50 { 1 } else if roll < 0.85 { 2 } else { 3 };
        // Random initial wander direction
        let angle = rand_f32() * std::f32::consts::TAU;
        bot.wander_dx = angle.cos();
        bot.wander_dy = angle.sin();
        let p = bot_params(bot.personality);
        bot.wander_ticks = p.wander_min + (rand_f32() * (p.wander_max - p.wander_min) as f32) as u32;
        // Randomize bot starting mass (even distribution 10..500)
        bot.cells[0].mass = START_MASS + rand_f32() * 490.0;
        bot.class_id = (rand_f32() * CLASS_COUNT as f32) as u8 % CLASS_COUNT;
        let _ = room.event_tx.send((u64::MAX, format!("!name:{bot_id}:{}", BOT_NAMES[name_idx])));
        players.insert(bot_id, bot);
    }

    // Remove excess bots when humans join (keep at least MIN_PLAYERS total)
    if total > min_players() && bot_count > 0 {
        // Find smallest bot to remove
        let remove_id = players.iter()
            .filter(|(_, p)| p.is_bot && p.death_tick == 0)
            .min_by(|(_, a), (_, b)| a.total_mass().partial_cmp(&b.total_mass()).unwrap())
            .map(|(&id, _)| id);
        if let Some(id) = remove_id {
            if let Some(bot) = players.get(&id) {
                let name = bot.name.clone();
                let _ = room.event_tx.send((u64::MAX, format!("!event:leave:{name}")));
            }
            players.remove(&id);
        }
    }

    // 13. Bot AI — compute inputs using spatial grid queries (not global scans)
    let bot_ids: Vec<u64> = players.iter()
        .filter(|(_, p)| p.is_bot && p.death_tick == 0)
        .map(|(&id, _)| id)
        .collect();

    for &bot_id in &bot_ids {
        // Extract bot state immutably first, then do spatial queries, then write back
        let (bx, by, br, personality, wander_ticks, total_mass) = {
            let bot = match players.get(&bot_id) { Some(p) => p, None => continue };
            if bot.ai_cooldown > 1 {
                // Just decrement cooldown without full AI eval
                if let Some(b) = players.get_mut(&bot_id) { b.ai_cooldown -= 1; }
                continue;
            }
            let (cx, cy) = bot.center_of_mass();
            let br = bot.cells.iter().map(|c| c.radius()).fold(0.0f32, f32::max);
            (cx, cy, br, bot.personality, bot.wander_ticks, bot.total_mass())
        };
        // Cooldown reached 0 or 1 — evaluate AI
        let params = bot_params(personality);

        let mut action = 0u8;
        let mut target_x = 0.0f32;
        let mut target_y = 0.0f32;
        let mut new_cooldown = 5u8;
        let mut decided = false;

        // Priority 1: Flee from larger nearby cells (spatial query)
        let mut flee_dx = 0.0f32;
        let mut flee_dy = 0.0f32;
        let mut flee = false;
        grid.for_nearby(bx, by, |&(pid, ci)| {
            if pid == bot_id { return; }
            if let Some(other) = players.get(&pid) {
                if ci >= other.cells.len() { return; }
                let c = &other.cells[ci];
                let cr = c.radius();
                let dx = c.x - bx;
                let dy = c.y - by;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist < params.flee_range && cr > br * params.flee_ratio {
                    flee_dx -= dx / dist.max(1.0);
                    flee_dy -= dy / dist.max(1.0);
                    flee = true;
                }
            }
        });
        if flee {
            let len = (flee_dx * flee_dx + flee_dy * flee_dy).sqrt().max(0.01);
            target_x = flee_dx / len;
            target_y = flee_dy / len;
            decided = true;
        }

        // Priority 2: Chase smaller nearby cells (spatial query)
        if !decided {
            let mut best_dist = params.chase_range;
            let mut chase_target = None;
            grid.for_nearby(bx, by, |&(pid, ci)| {
                if pid == bot_id { return; }
                if let Some(other) = players.get(&pid) {
                    if ci >= other.cells.len() { return; }
                    let c = &other.cells[ci];
                    let cr = c.radius();
                    if other.is_bot && !params.chase_bots { return; }
                    let dx = c.x - bx;
                    let dy = c.y - by;
                    let dist = (dx * dx + dy * dy).sqrt();
                    if dist < best_dist && br > cr * params.chase_ratio {
                        best_dist = dist;
                        chase_target = Some((dx, dy, dist));
                    }
                }
            });
            if let Some((dx, dy, dist)) = chase_target {
                target_x = dx / dist.max(0.01);
                target_y = dy / dist.max(0.01);
                if dist < SPLIT_LAUNCH_SPEED * SPLIT_LAUNCH_TICKS as f32 * 2.0 && rand_f32() < params.split_chance {
                    action |= 1;
                }
                if personality == 1 { new_cooldown = 10; }
                decided = true;
            }
        }

        // Random eject (Opportunist)
        if !decided && params.eject_chance > 0.0 && total_mass > 200.0 && rand_f32() < params.eject_chance {
            action |= 2;
        }

        // Priority 3: Seek nearest pellet (spatial query)
        if !decided {
            let mut best_pellet_dist = params.pellet_range;
            let mut pellet_target = None;
            pellet_grid.for_nearby(bx, by, |pi| {
                if pi >= pellets.len() { return; }
                let p = &pellets[pi];
                let dx = p.x - bx;
                let dy = p.y - by;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist < best_pellet_dist {
                    best_pellet_dist = dist;
                    pellet_target = Some((dx, dy, dist));
                }
            });
            if let Some((dx, dy, dist)) = pellet_target {
                target_x = dx / dist.max(0.01);
                target_y = dy / dist.max(0.01);
                decided = true;
            }
        }

        // Write back AI results to the bot
        if let Some(bot) = players.get_mut(&bot_id) {
            bot.ai_cooldown = new_cooldown;
            bot.wander_ticks = wander_ticks.saturating_sub(5);

            if decided {
                bot.target_x = target_x;
                bot.target_y = target_y;
                bot.prev_actions = action;
            } else {
                // Priority 4: Wander
                if bot.wander_ticks == 0 {
                    let angle = rand_f32() * std::f32::consts::TAU;
                    let mut wx = angle.cos();
                    let mut wy = angle.sin();
                    if params.edge_bias > 0.0 {
                        let edge_dx = if bx < MAP_W / 2.0 { -1.0 } else { 1.0 };
                        let edge_dy = if by < MAP_H / 2.0 { -1.0 } else { 1.0 };
                        wx = wx * (1.0 - params.edge_bias) + edge_dx * params.edge_bias;
                        wy = wy * (1.0 - params.edge_bias) + edge_dy * params.edge_bias;
                        let len = (wx * wx + wy * wy).sqrt().max(0.01);
                        wx /= len;
                        wy /= len;
                    }
                    bot.wander_dx = wx;
                    bot.wander_dy = wy;
                    bot.wander_ticks = params.wander_min + (rand_f32() * (params.wander_max - params.wander_min) as f32) as u32;
                }
                if (personality == 1 || personality == 2) && rand_f32() < 0.01 {
                    action |= 1;
                }
                bot.target_x = bot.wander_dx;
                bot.target_y = bot.wander_dy;
                bot.prev_actions = action;
            }
        }
    }

    // 13b. Storm overrides bot AI — survival beats food. A bot caught outside the
    // safe zone abandons whatever it was chasing and heads for the centre, and will
    // burn its ability to get back in. Otherwise it casts opportunistically: the AI
    // isn't smart enough to time abilities well, so this is deliberately simple
    // rather than pretending otherwise.
    for bot in players.values_mut() {
        if !bot.is_bot || bot.death_tick > 0 || bot.cells.is_empty() { continue; }
        let (bx, by) = bot.center_of_mass();
        let outside = !storm.contains(bx, by);
        if outside {
            let dx = storm.cx - bx;
            let dy = storm.cy - by;
            let len = (dx * dx + dy * dy).sqrt().max(0.01);
            bot.target_x = dx / len;
            bot.target_y = dy / len;
        }
        if bot.ability_cd == 0 && bot.total_mass() >= ABILITY_MIN_MASS {
            // Escaping the storm is worth a cast every time; otherwise ~1% per tick.
            let escaping = outside
                && (bot.class_id == CLASS_WIZARD || bot.class_id == CLASS_GLASS);
            if escaping || rand_f32() < 0.01 {
                bot.prev_actions |= 4;
            }
        }
    }

    // 14. Build leaderboard + broadcast via reliable stream (every 5 ticks)
    if tick % 5 == 3 {
        let mut l: Vec<(u64, f32)> = players.iter()
            .map(|(&id, p)| (id, p.total_mass()))
            .collect();
        l.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
        l.truncate(10);
        let mut msg = String::from("!leaders:");
        for (id, mass) in &l {
            msg.push_str(&format!("{}:{};", *id as u16, *mass as u32));
        }
        let _ = room.event_tx.send((u64::MAX, msg));
    }

    // Broadcast server stats via reliable stream (every 10 ticks)
    if tick % 10 == 0 {
        let tick_us = room.last_tick_us.load(Ordering::Relaxed);
        let peak_us = room.peak_tick_us.swap(0, Ordering::Relaxed);
        let budget_bps = ((tick_us as u64 * 10000) / 50000).min(65535) as u16;
        let total_cells: u16 = players.values().map(|p| p.cells.len() as u16).sum();
        let ejected_count = ejected.len() as u16;
        let client_count = {
            let clients = room.clients.lock().unwrap();
            clients.iter().filter(|(cid, _)| players.get(cid).map_or(false, |p| !p.is_bot)).count() as u16
        };
        let bot_count = players.values().filter(|p| p.is_bot && p.death_tick == 0).count() as u16;
        let _ = room.event_tx.send((u64::MAX, format!(
            "!stats:{}:{}:{}:{}:{}:{}:{}:{}:{}",
            tick_us, players.len(), budget_bps, process_rss_kb(), peak_us,
            total_cells, ejected_count, client_count, bot_count
        )));
    }

    // Broadcast every player's class (every 40 ticks = 2s). Class changes rarely, so
    // the reliable stream is far cheaper than a byte on every cell in every snapshot —
    // and this self-heals for clients that joined mid-match.
    if tick % 40 == 11 {
        let mut msg = String::from("!pclasses:");
        for (&pid, p) in players.iter() {
            if p.death_tick > 0 { continue; }
            msg.push_str(&format!("{}:{};", pid as u16, p.class_id));
        }
        let _ = room.event_tx.send((u64::MAX, msg));
    }

    // Broadcast viruses via reliable stream (every 20 ticks = 1s)
    if tick % 20 == 5 {
        let mut msg = String::from("!viruses:");
        for v in viruses.iter() {
            msg.push_str(&format!("{}:{};", v.x as i32, v.y as i32));
        }
        let _ = room.event_tx.send((u64::MAX, msg));
    }
    } // end destructured borrow scope

    // Extract lightweight snapshot data, then release the world lock so datagram readers can apply inputs
    let include_ejected = tick % 2 == 0;
    let snap_players: HashMap<u64, SnapPlayer> = world.players.iter().map(|(&id, p)| {
        let (cx, cy) = p.center_of_mass();
        (id, SnapPlayer {
            color: p.color, last_input_seq: p.last_input_seq,
            cell_count: p.cells.len() as u16, death_tick: p.death_tick,
            spectate_target: p.spectate_target, spectate_cam: p.spectate_cam,
            cam_x: cx, cam_y: cy, zoom: p.zoom(), view_r: p.viewport_radius(),
            cells: p.cells.iter().map(|c| SnapCell {
                id: c.id, x: c.x, y: c.y, radius: c.radius(),
            }).collect(),
            class_id: p.class_id, ability_cd: p.ability_cd,
            dash_ticks: p.dash_ticks, slow_ticks: p.slow_ticks, invuln_ticks: p.invuln_ticks,
        })
    }).collect();
    let snap_ejected: Vec<SnapEjected> = if include_ejected {
        world.ejected.iter().map(|ej| SnapEjected {
            x: ej.x, y: ej.y, radius: mass_to_radius(ej.mass), color: ej.color,
        }).collect()
    } else { Vec::new() };
    drop(world); // <-- world mutex released here

    // 15. Build per-client datagram snapshots — quantized positions, priority-culled to MTU budget
    let mut clients = room.clients.lock().unwrap();
    let mut snap_buf: Vec<u8> = Vec::with_capacity(SNAP_MTU_BUDGET);

    for (&client_id, handle) in clients.iter_mut() {
        // Determine camera position from extracted snapshot data
        let (cam_x, cam_y, zoom, view_r) = if let Some(sp) = snap_players.get(&client_id) {
            if sp.death_tick > 0 {
                if let Some(target_id) = sp.spectate_target {
                    if let Some(killer) = snap_players.get(&target_id) {
                        let z = killer.zoom.max(0.3);
                        (killer.cam_x, killer.cam_y, z, (1200.0 / z).max(600.0).min(800.0))
                    } else {
                        let (sx, sy, sz) = sp.spectate_cam;
                        (sx, sy, sz, 800.0)
                    }
                } else {
                    let (sx, sy, sz) = sp.spectate_cam;
                    (sx, sy, sz, 800.0)
                }
            } else {
                (sp.cam_x, sp.cam_y, sp.zoom, sp.view_r)
            }
        } else {
            (MAP_W / 2.0, MAP_H / 2.0, 0.5, 1200.0)
        };
        let view_r_sq = view_r * view_r;

        // Collect and sort visible cells by priority: own cells first, then by threat level (radius/distance)
        let mut visible_cells: Vec<(u16, u16, f32, f32, f32, u8, f32)> = Vec::new(); // + dist_sq
        for (&pid, sp) in snap_players.iter() {
            for cell in &sp.cells {
                let dx = cell.x - cam_x;
                let dy = cell.y - cam_y;
                let dist_sq = dx * dx + dy * dy;
                if dist_sq < view_r_sq {
                    visible_cells.push((pid as u16, cell.id, cell.x, cell.y, cell.radius, sp.color, dist_sq));
                }
            }
        }
        let client_id_u16 = client_id as u16;
        visible_cells.sort_by(|a, b| {
            let a_own = a.0 == client_id_u16;
            let b_own = b.0 == client_id_u16;
            if a_own != b_own { return b_own.cmp(&a_own); }
            // Sort by threat level: radius/distance (descending). Large nearby cells first.
            // Compare a_r^2 * b_d vs b_r^2 * a_d to avoid sqrt.
            let a_threat = (a.4 * a.4) as f64 * b.6 as f64;
            let b_threat = (b.4 * b.4) as f64 * a.6 as f64;
            b_threat.partial_cmp(&a_threat).unwrap()
        });

        // Collect visible ejected mass (sorted by distance, only on even ticks)
        let mut visible_ejected: Vec<(f32, f32, f32, u8, f32)> = Vec::new();
        if include_ejected {
            for ej in &snap_ejected {
                let dx = ej.x - cam_x;
                let dy = ej.y - cam_y;
                let dist_sq = dx * dx + dy * dy;
                if dist_sq < view_r_sq {
                    visible_ejected.push((ej.x, ej.y, ej.radius, ej.color, dist_sq));
                }
            }
            visible_ejected.sort_by(|a, b| a.4.partial_cmp(&b.4).unwrap());
        }

        // Build snapshot with hard MTU budget
        snap_buf.clear();

        // Header: [u32 tick] [f32 cam_x] [f32 cam_y] [f32 zoom]  (16 bytes)
        snap_buf.extend_from_slice(&tick.to_le_bytes());
        snap_buf.extend_from_slice(&cam_x.to_le_bytes());
        snap_buf.extend_from_slice(&cam_y.to_le_bytes());
        snap_buf.extend_from_slice(&zoom.to_le_bytes());

        // Self-state: type 7, 8 bytes (always included — critical for reconciliation)
        snap_buf.push(ENTITY_SELF_STATE);
        snap_buf.extend_from_slice(&1u16.to_le_bytes());
        snap_buf.push(8);
        snap_buf.extend_from_slice(&(client_id as u16).to_le_bytes());
        let (input_seq, cell_count) = if let Some(sp) = snap_players.get(&client_id) {
            (sp.last_input_seq, sp.cell_count)
        } else {
            (0u32, 0u16)
        };
        snap_buf.extend_from_slice(&input_seq.to_le_bytes());
        snap_buf.extend_from_slice(&cell_count.to_le_bytes());

        // Self-ability: type 8, 6 bytes. Small and always included — the cooldown
        // readout and effect indicators would look broken if they were culled.
        snap_buf.push(ENTITY_SELF_ABILITY);
        snap_buf.extend_from_slice(&1u16.to_le_bytes());
        snap_buf.push(6);
        if let Some(sp) = snap_players.get(&client_id) {
            snap_buf.push(sp.class_id);
            snap_buf.extend_from_slice(&sp.ability_cd.to_le_bytes());
            snap_buf.push(sp.dash_ticks);
            snap_buf.push(sp.slow_ticks);
            snap_buf.push(sp.invuln_ticks);
        } else {
            snap_buf.extend_from_slice(&[0u8; 6]);
        }

        // Player cells: quantized, 10 bytes each, priority-culled
        // Reserve space for section header (4 bytes) + END (1 byte)
        let cell_section_start = snap_buf.len();
        snap_buf.push(ENTITY_PLAYER_CELL);
        snap_buf.extend_from_slice(&0u16.to_le_bytes()); // placeholder count
        snap_buf.push(10); // bytes per entity
        let mut cell_count_written: u16 = 0;
        for (owner, cell_id, x, y, radius, color, _) in &visible_cells {
            if snap_buf.len() + 10 + 1 > SNAP_MTU_BUDGET { break; } // +1 for END tag
            snap_buf.extend_from_slice(&owner.to_le_bytes());
            snap_buf.extend_from_slice(&cell_id.to_le_bytes());
            snap_buf.extend_from_slice(&quantize_pos(x - cam_x).to_le_bytes());
            snap_buf.extend_from_slice(&quantize_pos(y - cam_y).to_le_bytes());
            snap_buf.push(quantize_radius(*radius));
            snap_buf.push(*color);
            cell_count_written += 1;
        }
        // Patch cell count
        snap_buf[cell_section_start + 1..cell_section_start + 3]
            .copy_from_slice(&cell_count_written.to_le_bytes());

        // Ejected mass: quantized, 6 bytes each, priority-culled (even ticks only)
        // Always send the section header on even ticks (even if count=0) so the client
        // can distinguish "server omitted this section (odd tick)" from "nothing visible".
        if include_ejected {
            let ej_section_start = snap_buf.len();
            snap_buf.push(ENTITY_EJECTED);
            snap_buf.extend_from_slice(&0u16.to_le_bytes()); // placeholder
            snap_buf.push(6);
            let mut ej_count: u16 = 0;
            for (x, y, radius, color, _) in &visible_ejected {
                if snap_buf.len() + 6 + 1 > SNAP_MTU_BUDGET { break; }
                snap_buf.extend_from_slice(&quantize_pos(x - cam_x).to_le_bytes());
                snap_buf.extend_from_slice(&quantize_pos(y - cam_y).to_le_bytes());
                snap_buf.push(quantize_radius(*radius));
                snap_buf.push(*color);
                ej_count += 1;
            }
            snap_buf[ej_section_start + 1..ej_section_start + 3]
                .copy_from_slice(&ej_count.to_le_bytes());
        }

        snap_buf.push(ENTITY_END);
        let _ = handle.snap_tx.send(snap_buf.clone());
    }
}

// --- Server ---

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
  eCtx.fillStyle = "#4f4"; eCtx.fillText("— Cells", pad+gw-120, 22);
  eCtx.fillStyle = "#f80"; eCtx.fillText("— Ejected", pad+gw-50, 22);

  // Bandwidth chart — compute KB/s rate from cumulative byte counters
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
  bCtx.fillStyle = "#4af"; bCtx.fillText("— Sent", bpad+bgw-120, 22);
  bCtx.fillStyle = "#fa0"; bCtx.fillText("— Received", bpad+bgw-50, 22);

  // Spikes list
  const recentSpikes = spikes.slice(-50).reverse();
  document.getElementById("spikes").innerHTML = recentSpikes.length
    ? recentSpikes.map(d => `<div class="spike">Tick ${d[0]} — <b>${(d[1]/1000).toFixed(3)}ms</b> | ${d[2]}p ${d[3]}c ${d[4]}ej | +${(d[6]/1000).toFixed(1)}s</div>`).join("")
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
                        let players = world.players.len() as u16;
                        let cells: u16 = world.players.values().map(|p| p.cells.len() as u16).sum();
                        let ejected = world.ejected.len() as u16;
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
    println!("WebTransport on :{wt_port} (agar.io, 20 tick/s, map {MAP_W}x{MAP_H})");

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
            // Reconnection: merge all cells into one
            {
                let mut world = room.world.lock().unwrap();
                if let Some(player) = world.players.get_mut(&old_id) {
                    if player.cells.len() > 1 {
                        let (cx, cy) = player.center_of_mass();
                        let total_mass = player.total_mass();
                        player.cells.clear();
                        player.cells.push(Cell::new(cx, cy, total_mass));
                    }
                } else {
                    let color = (old_id % 12) as u8;
                    let (sx, sy) = safe_spawn_pos(&world.players, &world.storm, 200.0);
                    world.players.insert(old_id, Player::new(name.clone(), color, sx, sy));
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
        let color = (id % 12) as u8;
        let my_generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        {
            let mut world = room.world.lock().unwrap();
            let (sx, sy) = safe_spawn_pos(&world.players, &world.storm, 200.0);
            world.players.insert(id, Player::new(player_name.clone(), color, sx, sy));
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

    // Send initial pellet data
    let pellet_data = {
        let world = room.world.lock().unwrap();
        let mut s = String::from("!pellets:");
        for p in &world.pellets {
            s.push_str(&format!("{}:{:.0}:{:.0}:{};", p.id, p.x, p.y, p.color));
        }
        s.push('\n');
        s
    };
    BYTES_SENT.fetch_add(pellet_data.len() as u64, Ordering::Relaxed);
    send.write_all(pellet_data.as_bytes()).await?;

    // Send name announcements for all current players
    let name_msgs = {
        let world = room.world.lock().unwrap();
        world.players.iter()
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

    // Datagram reader: [u32 latest_seq, u8 count, u32 last_snap_ack, (i8 dir_x, i8 dir_y, u8 actions) × count]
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
                    // Direction and the level-triggered eject bit are state, so the
                    // newest entry wins. The edge-triggered bits (split = 0, ability = 2)
                    // must be OR-ed across all unapplied entries, otherwise a single lost
                    // datagram silently drops the action even though the client
                    // retransmitted it in the next packet.
                    if count > 0 && dgram.len() >= 9 + count * 3 {
                        let mut world = room_r.world.lock().unwrap();
                        if let Some(player) = world.players.get_mut(&id) {
                            // Entry i carries seq = latest_seq - (count-1) + i
                            let first_seq = latest_seq.saturating_sub(count as u32 - 1);
                            let mut edge_bits = 0u8; // split (bit 0) | ability (bit 2)
                            let mut newest: Option<(i8, i8, u8)> = None;
                            for i in 0..count {
                                if first_seq + i as u32 <= player.last_input_seq { continue; }
                                let off = 9 + i * 3;
                                let actions = dgram[off + 2];
                                edge_bits |= actions & 5;
                                newest = Some((dgram[off] as i8, dgram[off + 1] as i8, actions));
                            }
                            if let Some((dir_x, dir_y, actions)) = newest {
                                player.target_x = dir_x as f32 / 127.0;
                                player.target_y = dir_y as f32 / 127.0;
                                // Preserve edge-triggered bits that arrived but haven't
                                // been consumed by a tick yet — two datagrams can land
                                // between ticks.
                                player.prev_actions =
                                    (player.prev_actions & 5) | edge_bits | (actions & 2);
                                // Guard against reordered datagrams regressing the seq the
                                // client reconciles against.
                                if latest_seq > player.last_input_seq {
                                    player.last_input_seq = latest_seq;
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
                        let (sx, sy) = safe_spawn_pos(&world.players, &world.storm, 200.0);
                        if let Some(player) = world.players.get_mut(&id) {
                            if player.death_tick > 0 {
                                player.cells = vec![Cell::new(sx, sy, START_MASS)];
                                player.death_tick = 0;
                                player.spectate_target = None;
                                player.last_input_seq = 0;
                                println!("Client {id} ({chat_name}) respawned");
                            }
                        } else {
                            let color = (id % 12) as u8;
                            world.players.insert(id, Player::new(chat_name.clone(), color, sx, sy));
                            println!("Client {id} ({chat_name}) respawned (re-inserted)");
                        }
                        continue;
                    }
                    // Class selection — sent on join and whenever the picker changes.
                    // Takes effect immediately; the ability cooldown is reset so you
                    // can't bank a charge by switching class.
                    if let Some(rest) = msg.strip_prefix("!class:") {
                        if let Ok(c) = rest.trim().parse::<u8>() {
                            if c < CLASS_COUNT {
                                let mut world = room.world.lock().unwrap();
                                if let Some(player) = world.players.get_mut(&id) {
                                    if player.class_id != c {
                                        player.class_id = c;
                                        player.ability_cd = ABILITY_COOLDOWN_TICKS;
                                        player.dash_ticks = 0;
                                        player.invuln_ticks = 0;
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
