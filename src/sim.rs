// Allowed while the module is written but not yet wired into `tick_room()`. Remove once
// main.rs drives this instead of the agar simulation.
#![allow(dead_code)]

// Forest-run style simulation, server-authoritative.
//
// Upstream forest-run runs its entire simulation in the browser and syncs peers through
// PlayroomKit, with one peer elected "authority" for bots and the storm. Everything here
// is instead owned by the server and shipped to clients as snapshots, so there is no
// authority election, no host migration, and no trusting a peer's combat results.
//
// Two deliberate structural departures from upstream:
//
// 1. **Continuous world instead of 7x7 "pages".** Forest-run splits the map into 49
//    screen-sized pages you step between at the edges, because it has no scrolling
//    camera and no interest management. A scrolling world plus viewport culling is
//    strictly better here and is most of what "better networking" buys.
// 2. **Abilities are data, not code.** Upstream has ~60 bespoke `run:()` closures. Every
//    one of them is really a combination of a few primitives, so they are expressed here
//    as `Effect` values. Adding the remaining classes is then a table entry, not a new
//    code path that has to be re-verified.

use std::collections::HashMap;

// --- World ---

pub const WORLD_W: f32 = 7000.0;
pub const WORLD_H: f32 = 7000.0;
pub const TICK_MS: u64 = 50;
pub const DT: f32 = TICK_MS as f32 / 1000.0;

pub const PLAYER_R: f32 = 30.0;
/// Forest-run's BOT_SPD, in px/sec. Players and bots move at the same speed there.
pub const MOVE_SPEED: f32 = 255.0;
pub const RESPAWN_TICKS: u32 = 60;

/// Seconds without taking damage before health regeneration kicks in.
pub const REGEN_DELAY: f32 = 5.0;
pub const REGEN_PER_SEC: f32 = 8.0;

pub const ATTACK_COOLDOWN: f32 = 0.42; // forest-run's abAtk.max
pub const MELEE_RANGE: f32 = 92.0;
pub const MELEE_ARC: f32 = 1.2; // radians, half-angle either side of facing

// --- Classes ---

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    Wizard,
    Tank,
    Glass,
    Ranger,
    Cryo,
    Blade,
    Engi,
    Paladin,
}

impl Class {
    pub fn from_id(id: u8) -> Class {
        match id {
            1 => Class::Tank,
            2 => Class::Glass,
            3 => Class::Ranger,
            4 => Class::Cryo,
            5 => Class::Blade,
            6 => Class::Engi,
            7 => Class::Paladin,
            _ => Class::Wizard,
        }
    }
    pub fn id(self) -> u8 {
        match self {
            Class::Wizard => 0,
            Class::Tank => 1,
            Class::Glass => 2,
            Class::Ranger => 3,
            Class::Cryo => 4,
            Class::Blade => 5,
            Class::Engi => 6,
            Class::Paladin => 7,
        }
    }
    pub const COUNT: u8 = 8;

    /// (max_hp, attack_damage, crit_chance, ranged)
    /// Values are forest-run's CLASSES table verbatim.
    pub fn stats(self) -> (f32, f32, f32, bool) {
        match self {
            Class::Wizard => (100.0, 9.0, 0.18, true),
            Class::Tank => (170.0, 6.0, 0.10, false),
            Class::Glass => (60.0, 14.0, 0.28, false),
            Class::Ranger => (90.0, 9.0, 0.20, true),
            Class::Cryo => (85.0, 9.0, 0.16, false),
            Class::Blade => (100.0, 11.0, 0.22, false),
            Class::Engi => (100.0, 8.0, 0.15, false),
            Class::Paladin => (145.0, 8.0, 0.12, false),
        }
    }

    pub fn max_hp(self) -> f32 {
        self.stats().0
    }
    pub fn atk(self) -> f32 {
        self.stats().1
    }
    pub fn crit(self) -> f32 {
        self.stats().2
    }
    pub fn ranged(self) -> bool {
        self.stats().3
    }

    /// The class's Q / E / R kit, mirroring forest-run's KITS table.
    pub fn kit(self) -> [Ability; 3] {
        let atk = self.atk();
        match self {
            Class::Wizard => [
                Ability::new("Arcane Beam", 1.6, Effect::Beam { range: 480.0, dmg: atk + 15.0 }),
                Ability::new("Frost Nova", 2.6, Effect::Nova { radius: 190.0, dmg: atk + 9.0, slow: 2.0 }),
                Ability::new("Heal Circle", 9.0, Effect::HealArea { radius: 130.0, per_sec: 16.0, dur: 4.0 }),
            ],
            Class::Tank => [
                Ability::new("Ground Slam", 2.4, Effect::Nova { radius: 210.0, dmg: atk + 12.0, slow: 0.0 }),
                Ability::new("Guardian Dome", 7.0, Effect::Shield { dur: 3.5 }),
                Ability::new("Rally", 8.0, Effect::HealSelf { frac: 0.42 }),
            ],
            Class::Glass => [
                Ability::new("Blade Beam", 1.5, Effect::Beam { range: 560.0, dmg: atk + 12.0 }),
                Ability::new("Blink Strike", 2.2, Effect::Dash { dist: 260.0, dmg: atk }),
                Ability::new("Meteor", 3.6, Effect::Nova { radius: 150.0, dmg: atk + 24.0, slow: 0.0 }),
            ],
            Class::Ranger => [
                Ability::new("Triple Shot", 1.4, Effect::Projectile { speed: 520.0, dmg: atk + 6.0, count: 3, spread: 0.26, slow: 0.0 }),
                Ability::new("Roll", 2.2, Effect::Dash { dist: 220.0, dmg: 0.0 }),
                Ability::new("Arrow Volley", 7.0, Effect::Nova { radius: 95.0, dmg: atk, slow: 0.0 }),
            ],
            Class::Cryo => [
                Ability::new("Ice Lance", 1.3, Effect::Projectile { speed: 560.0, dmg: atk + 8.0, count: 1, spread: 0.0, slow: 1.6 }),
                Ability::new("Frost Nova", 3.0, Effect::Nova { radius: 175.0, dmg: atk + 6.0, slow: 2.2 }),
                Ability::new("Ice Wall", 6.0, Effect::Nova { radius: 120.0, dmg: 0.0, slow: 3.0 }),
            ],
            Class::Blade => [
                Ability::new("Whirlwind", 10.0, Effect::Whirl { radius: 105.0, dmg: atk + 3.0, dur: 3.0 }),
                Ability::new("Lunge", 1.6, Effect::Dash { dist: 180.0, dmg: atk + 6.0 }),
                Ability::new("Parry", 5.0, Effect::Shield { dur: 1.2 }),
            ],
            Class::Engi => [
                Ability::new("Turret", 7.0, Effect::Projectile { speed: 470.0, dmg: atk + 4.0, count: 4, spread: 0.5, slow: 0.0 }),
                Ability::new("Overshield", 7.0, Effect::Shield { dur: 3.5 }),
                Ability::new("Airstrike", 5.0, Effect::Nova { radius: 170.0, dmg: atk + 10.0, slow: 0.0 }),
            ],
            Class::Paladin => [
                Ability::new("Hammer Smash", 2.0, Effect::Nova { radius: 130.0, dmg: atk + 8.0, slow: 0.0 }),
                Ability::new("Divine Shield", 11.0, Effect::Shield { dur: 1.5 }),
                Ability::new("Sanctuary", 9.0, Effect::HealArea { radius: 130.0, per_sec: 16.0, dur: 4.0 }),
            ],
        }
    }
}

/// The primitives every ability in the game is built from. Upstream writes each ability
/// as its own closure; expressing them as data means one tested implementation per
/// primitive instead of one per ability.
#[derive(Clone, Copy, Debug)]
pub enum Effect {
    /// Fires `count` projectiles in a fan of `spread` radians.
    Projectile { speed: f32, dmg: f32, count: u8, spread: f32, slow: f32 },
    /// Instant damage to everything within `radius` of the caster.
    Nova { radius: f32, dmg: f32, slow: f32 },
    /// Instant damage along a line from the caster in the facing direction.
    Beam { range: f32, dmg: f32 },
    /// Teleport/lunge forward, optionally damaging whatever is passed through.
    Dash { dist: f32, dmg: f32 },
    HealSelf { frac: f32 },
    HealArea { radius: f32, per_sec: f32, dur: f32 },
    Shield { dur: f32 },
    /// Orbiting blades that tick damage around the caster for `dur`.
    Whirl { radius: f32, dmg: f32, dur: f32 },
}

#[derive(Clone, Copy, Debug)]
pub struct Ability {
    pub name: &'static str,
    pub cooldown: f32,
    pub effect: Effect,
}

impl Ability {
    pub const fn new(name: &'static str, cooldown: f32, effect: Effect) -> Ability {
        Ability { name, cooldown, effect }
    }
}

// --- Entities ---

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Team {
    Player,
    Bot,
}

pub struct Actor {
    pub id: u64,
    pub name: String,
    pub class: Class,
    pub team: Team,

    pub x: f32,
    pub y: f32,
    /// Facing angle in radians; drives melee arc, beams, dashes and projectile aim.
    pub face: f32,

    pub hp: f32,
    pub max_hp: f32,
    pub alive: bool,
    pub death_tick: u32,
    /// Class change requested while alive. Switching restores full HP, so it is applied
    /// on the next respawn rather than handing out a free heal mid-fight.
    pub pending_class: Option<Class>,

    // Input state
    pub move_x: f32,
    pub move_y: f32,
    pub last_input_seq: u32,
    /// Edge-triggered action bits consumed once per tick (see ACTION_*).
    pub pending_actions: u8,

    // Timers, all in seconds
    pub attack_cd: f32,
    pub ability_cd: [f32; 3],
    pub hurt_flash: f32,
    pub since_damage: f32,
    pub slow_t: f32,
    pub shield_t: f32,
    pub whirl_t: f32,
    pub whirl_dmg: f32,
    pub whirl_radius: f32,
    pub whirl_tick: f32,
    /// Swing animation timer, purely cosmetic but server-driven so it can't desync.
    pub swing_t: f32,

    // Bot AI
    pub ai_target: Option<u64>,
    pub ai_repath: f32,
    pub wander_x: f32,
    pub wander_y: f32,
}

impl Actor {
    pub fn new(id: u64, name: String, class: Class, team: Team, x: f32, y: f32) -> Actor {
        let max_hp = class.max_hp();
        Actor {
            id,
            name,
            class,
            team,
            x,
            y,
            face: 0.0,
            hp: max_hp,
            max_hp,
            alive: true,
            death_tick: 0,
            pending_class: None,
            move_x: 0.0,
            move_y: 0.0,
            last_input_seq: 0,
            pending_actions: 0,
            attack_cd: 0.0,
            ability_cd: [0.0; 3],
            hurt_flash: 0.0,
            since_damage: 0.0,
            slow_t: 0.0,
            shield_t: 0.0,
            whirl_t: 0.0,
            whirl_dmg: 0.0,
            whirl_radius: 0.0,
            whirl_tick: 0.0,
            swing_t: 0.0,
            ai_target: None,
            ai_repath: 0.0,
            wander_x: 0.0,
            wander_y: 0.0,
        }
    }

    pub fn speed(&self) -> f32 {
        if self.slow_t > 0.0 {
            MOVE_SPEED * 0.45
        } else {
            MOVE_SPEED
        }
    }

    pub fn respawn(&mut self, x: f32, y: f32) {
        if let Some(c) = self.pending_class.take() {
            self.class = c;
            self.max_hp = c.max_hp();
        }
        self.x = x;
        self.y = y;
        self.hp = self.max_hp;
        self.alive = true;
        self.death_tick = 0;
        self.attack_cd = 0.0;
        self.ability_cd = [0.0; 3];
        self.slow_t = 0.0;
        self.shield_t = 0.0;
        self.whirl_t = 0.0;
        self.since_damage = 0.0;
    }

    pub fn set_class(&mut self, class: Class) {
        self.class = class;
        self.max_hp = class.max_hp();
        self.hp = self.max_hp;
        self.ability_cd = [0.0; 3];
    }
}

pub struct Projectile {
    pub owner: u64,
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub dmg: f32,
    pub life: f32,
    pub slow: f32,
    /// Which visual the client should draw (matches the class's projectile icon).
    pub kind: u8,
}

/// Short-lived visual + gameplay areas (nova blasts, heal circles, meteor impacts).
pub struct Area {
    pub owner: u64,
    pub x: f32,
    pub y: f32,
    pub radius: f32,
    pub life: f32,
    pub max_life: f32,
    pub heal_per_sec: f32,
    pub kind: u8,
}

// Area kinds, mirrored on the client for rendering
pub const AREA_NOVA: u8 = 0;
pub const AREA_HEAL: u8 = 1;
pub const AREA_BEAM: u8 = 2;

// Action bits on the input datagram
pub const ACTION_ATTACK: u8 = 1;
pub const ACTION_Q: u8 = 2;
pub const ACTION_E: u8 = 4;
pub const ACTION_R: u8 = 8;

/// Damage/kill notification for the kill feed and floating combat text.
pub struct CombatEvent {
    pub victim: u64,
    pub attacker: u64,
    pub amount: f32,
    pub crit: bool,
    pub fatal: bool,
    pub x: f32,
    pub y: f32,
}

// --- Deterministic-ish PRNG (server-only, no sync requirement) ---

pub struct Rng(u32);

impl Rng {
    pub fn new(seed: u32) -> Rng {
        Rng(if seed == 0 { 0x9E3779B9 } else { seed })
    }
    pub fn next_f32(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        (x as f32) / (u32::MAX as f32)
    }
    pub fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + self.next_f32() * (hi - lo)
    }
    pub fn angle(&mut self) -> f32 {
        self.next_f32() * std::f32::consts::TAU
    }
}

// --- Scenery ---

/// Trees, rocks and buildings. Purely decorative and generated once from a fixed seed,
/// so the server can ship the seed instead of thousands of positions and every client
/// draws an identical forest.
pub struct Scenery {
    pub seed: u32,
}

// --- World ---

pub struct Sim {
    pub actors: HashMap<u64, Actor>,
    pub projectiles: Vec<Projectile>,
    pub areas: Vec<Area>,
    pub events: Vec<CombatEvent>,
    pub rng: Rng,
    pub scenery_seed: u32,
    /// Current tick, so `damage()` can stamp a death the moment it happens rather than
    /// deferring to a sweep (see the duplicate-kill note there).
    pub tick: u32,
}

impl Sim {
    pub fn new(seed: u32) -> Sim {
        Sim {
            actors: HashMap::new(),
            projectiles: Vec::new(),
            areas: Vec::new(),
            events: Vec::new(),
            rng: Rng::new(seed),
            scenery_seed: seed,
            tick: 0,
        }
    }

    /// Advance one fixed tick. `storm_contains` reports whether a point is inside the
    /// safe zone; storm ownership stays with the caller so this module has no opinion
    /// about how the zone shrinks.
    pub fn step<F: Fn(f32, f32) -> bool>(&mut self, tick: u32, storm_contains: F, storm_dps: f32) {
        self.events.clear();
        self.tick = tick;

        self.tick_timers();
        self.tick_movement();
        self.tick_actions();
        self.tick_projectiles();
        self.tick_areas();
        self.tick_whirls();
        self.tick_storm(&storm_contains, storm_dps);
        self.tick_deaths(tick);
    }

    fn tick_timers(&mut self) {
        for a in self.actors.values_mut() {
            let dec = |t: &mut f32| *t = (*t - DT).max(0.0);
            dec(&mut a.attack_cd);
            for i in 0..3 {
                dec(&mut a.ability_cd[i]);
            }
            dec(&mut a.hurt_flash);
            dec(&mut a.slow_t);
            dec(&mut a.shield_t);
            dec(&mut a.swing_t);
            dec(&mut a.ai_repath);

            if !a.alive {
                continue;
            }
            a.since_damage += DT;
            if a.since_damage >= REGEN_DELAY && a.hp < a.max_hp {
                a.hp = (a.hp + REGEN_PER_SEC * DT).min(a.max_hp);
            }
        }
    }

    fn tick_movement(&mut self) {
        for a in self.actors.values_mut() {
            if !a.alive {
                continue;
            }
            let len = (a.move_x * a.move_x + a.move_y * a.move_y).sqrt();
            if len > 0.01 {
                let sp = a.speed() * DT;
                a.x += a.move_x / len * sp;
                a.y += a.move_y / len * sp;
                a.x = a.x.clamp(PLAYER_R, WORLD_W - PLAYER_R);
                a.y = a.y.clamp(PLAYER_R, WORLD_H - PLAYER_R);
            }
        }
    }

    /// Consume edge-triggered action bits: basic attack and the three abilities.
    fn tick_actions(&mut self) {
        let ids: Vec<u64> = self.actors.keys().copied().collect();
        for id in ids {
            let (actions, alive) = match self.actors.get(&id) {
                Some(a) => (a.pending_actions, a.alive),
                None => continue,
            };
            if !alive || actions == 0 {
                if let Some(a) = self.actors.get_mut(&id) {
                    a.pending_actions = 0;
                }
                continue;
            }

            if actions & ACTION_ATTACK != 0 {
                self.try_basic_attack(id);
            }
            for (slot, bit) in [(0usize, ACTION_Q), (1, ACTION_E), (2, ACTION_R)] {
                if actions & bit != 0 {
                    self.try_ability(id, slot);
                }
            }
            if let Some(a) = self.actors.get_mut(&id) {
                a.pending_actions = 0;
            }
        }
    }

    fn try_basic_attack(&mut self, id: u64) {
        let (class, face, x, y, ready) = match self.actors.get(&id) {
            Some(a) => (a.class, a.face, a.x, a.y, a.attack_cd <= 0.0),
            None => return,
        };
        if !ready {
            return;
        }
        if let Some(a) = self.actors.get_mut(&id) {
            a.attack_cd = ATTACK_COOLDOWN;
            a.swing_t = 0.22;
        }
        let dmg = class.atk();
        if class.ranged() {
            self.spawn_projectile(id, x, y, face, 480.0, dmg, 0.0, class.id());
        } else {
            // Melee: everything inside a forward arc
            let victims = self.actors_in_arc(id, x, y, face, MELEE_RANGE, MELEE_ARC);
            for v in victims {
                self.damage(v, id, dmg, class.crit());
            }
        }
    }

    fn try_ability(&mut self, id: u64, slot: usize) {
        let (class, face, x, y, ready) = match self.actors.get(&id) {
            Some(a) => (a.class, a.face, a.x, a.y, a.ability_cd[slot] <= 0.0),
            None => return,
        };
        if !ready {
            return;
        }
        let ability = class.kit()[slot];
        if let Some(a) = self.actors.get_mut(&id) {
            a.ability_cd[slot] = ability.cooldown;
            a.swing_t = 0.22;
        }
        self.apply_effect(id, class, x, y, face, ability.effect);
    }

    fn apply_effect(&mut self, id: u64, class: Class, x: f32, y: f32, face: f32, effect: Effect) {
        match effect {
            Effect::Projectile { speed, dmg, count, spread, slow } => {
                for i in 0..count {
                    let off = if count > 1 {
                        (i as f32 / (count - 1) as f32 - 0.5) * spread * 2.0
                    } else {
                        0.0
                    };
                    self.spawn_projectile(id, x, y, face + off, speed, dmg, slow, class.id());
                }
            }
            Effect::Nova { radius, dmg, slow } => {
                self.areas.push(Area {
                    owner: id,
                    x,
                    y,
                    radius,
                    life: 0.45,
                    max_life: 0.45,
                    heal_per_sec: 0.0,
                    kind: AREA_NOVA,
                });
                let victims = self.actors_in_radius(id, x, y, radius);
                for v in victims {
                    if dmg > 0.0 {
                        self.damage(v, id, dmg, class.crit());
                    }
                    if slow > 0.0 {
                        if let Some(t) = self.actors.get_mut(&v) {
                            t.slow_t = t.slow_t.max(slow);
                        }
                    }
                }
            }
            Effect::Beam { range, dmg } => {
                self.areas.push(Area {
                    owner: id,
                    x: x + face.cos() * range * 0.5,
                    y: y + face.sin() * range * 0.5,
                    radius: range * 0.5,
                    life: 0.3,
                    max_life: 0.3,
                    heal_per_sec: 0.0,
                    kind: AREA_BEAM,
                });
                let victims = self.actors_in_arc(id, x, y, face, range, 0.22);
                for v in victims {
                    self.damage(v, id, dmg, class.crit());
                }
            }
            Effect::Dash { dist, dmg } => {
                let (nx, ny) = (x + face.cos() * dist, y + face.sin() * dist);
                if dmg > 0.0 {
                    // Everything along the dash corridor takes the hit
                    let victims = self.actors_in_arc(id, x, y, face, dist, 0.35);
                    for v in victims {
                        self.damage(v, id, dmg, class.crit());
                    }
                }
                if let Some(a) = self.actors.get_mut(&id) {
                    a.x = nx.clamp(PLAYER_R, WORLD_W - PLAYER_R);
                    a.y = ny.clamp(PLAYER_R, WORLD_H - PLAYER_R);
                }
            }
            Effect::HealSelf { frac } => {
                if let Some(a) = self.actors.get_mut(&id) {
                    a.hp = (a.hp + a.max_hp * frac).min(a.max_hp);
                }
            }
            Effect::HealArea { radius, per_sec, dur } => {
                self.areas.push(Area {
                    owner: id,
                    x,
                    y,
                    radius,
                    life: dur,
                    max_life: dur,
                    heal_per_sec: per_sec,
                    kind: AREA_HEAL,
                });
            }
            Effect::Shield { dur } => {
                if let Some(a) = self.actors.get_mut(&id) {
                    a.shield_t = a.shield_t.max(dur);
                }
            }
            Effect::Whirl { radius, dmg, dur } => {
                if let Some(a) = self.actors.get_mut(&id) {
                    a.whirl_t = dur;
                    a.whirl_dmg = dmg;
                    a.whirl_radius = radius;
                    a.whirl_tick = 0.0;
                }
            }
        }
    }

    fn spawn_projectile(&mut self, owner: u64, x: f32, y: f32, angle: f32, speed: f32, dmg: f32, slow: f32, kind: u8) {
        self.projectiles.push(Projectile {
            owner,
            x: x + angle.cos() * PLAYER_R,
            y: y + angle.sin() * PLAYER_R,
            vx: angle.cos() * speed,
            vy: angle.sin() * speed,
            dmg,
            life: 1.6,
            slow,
            kind,
        });
    }

    fn tick_projectiles(&mut self) {
        let mut hits: Vec<(usize, u64)> = Vec::new();
        for p in self.projectiles.iter_mut() {
            p.x += p.vx * DT;
            p.y += p.vy * DT;
            p.life -= DT;
            if p.x < 0.0 || p.y < 0.0 || p.x > WORLD_W || p.y > WORLD_H {
                p.life = 0.0;
            }
        }
        for (i, p) in self.projectiles.iter().enumerate() {
            if p.life <= 0.0 {
                continue;
            }
            for a in self.actors.values() {
                if !a.alive || a.id == p.owner {
                    continue;
                }
                let dx = a.x - p.x;
                let dy = a.y - p.y;
                if dx * dx + dy * dy < PLAYER_R * PLAYER_R {
                    hits.push((i, a.id));
                    break;
                }
            }
        }
        for (i, victim) in hits {
            let (owner, dmg, slow) = {
                let p = &self.projectiles[i];
                (p.owner, p.dmg, p.slow)
            };
            let crit = self
                .actors
                .get(&owner)
                .map(|a| a.class.crit())
                .unwrap_or(0.0);
            self.damage(victim, owner, dmg, crit);
            if slow > 0.0 {
                if let Some(t) = self.actors.get_mut(&victim) {
                    t.slow_t = t.slow_t.max(slow);
                }
            }
            self.projectiles[i].life = 0.0;
        }
        self.projectiles.retain(|p| p.life > 0.0);
    }

    fn tick_areas(&mut self) {
        // Heal zones tick their owner and allies standing inside
        let heals: Vec<(f32, f32, f32, f32)> = self
            .areas
            .iter()
            .filter(|a| a.heal_per_sec > 0.0)
            .map(|a| (a.x, a.y, a.radius, a.heal_per_sec))
            .collect();
        for (hx, hy, hr, hps) in heals {
            for a in self.actors.values_mut() {
                if !a.alive {
                    continue;
                }
                let dx = a.x - hx;
                let dy = a.y - hy;
                if dx * dx + dy * dy <= hr * hr {
                    a.hp = (a.hp + hps * DT).min(a.max_hp);
                }
            }
        }
        for a in self.areas.iter_mut() {
            a.life -= DT;
        }
        self.areas.retain(|a| a.life > 0.0);
    }

    fn tick_whirls(&mut self) {
        let spinning: Vec<(u64, f32, f32, f32, f32)> = self
            .actors
            .values()
            .filter(|a| a.alive && a.whirl_t > 0.0)
            .map(|a| (a.id, a.x, a.y, a.whirl_radius, a.whirl_dmg))
            .collect();
        for (id, x, y, radius, dmg) in spinning {
            let ready = {
                let a = self.actors.get_mut(&id).unwrap();
                a.whirl_t -= DT;
                a.whirl_tick -= DT;
                if a.whirl_tick <= 0.0 {
                    a.whirl_tick = 0.35; // damage ticks a few times per second
                    true
                } else {
                    false
                }
            };
            if !ready {
                continue;
            }
            let crit = self.actors.get(&id).map(|a| a.class.crit()).unwrap_or(0.0);
            let victims = self.actors_in_radius(id, x, y, radius);
            for v in victims {
                self.damage(v, id, dmg, crit);
            }
        }
    }

    fn tick_storm<F: Fn(f32, f32) -> bool>(&mut self, storm_contains: &F, dps: f32) {
        let outside: Vec<u64> = self
            .actors
            .values()
            .filter(|a| a.alive && !storm_contains(a.x, a.y))
            .map(|a| a.id)
            .collect();
        for id in outside {
            self.damage(id, u64::MAX, dps * DT, 0.0);
        }
    }

    /// Safety net only — `damage()` performs the death transition itself so a single
    /// death can't be reported more than once. This catches HP reaching zero by any
    /// other route.
    fn tick_deaths(&mut self, tick: u32) {
        for a in self.actors.values_mut() {
            if a.alive && a.hp <= 0.0 {
                a.alive = false;
                a.hp = 0.0;
                a.death_tick = tick;
                a.whirl_t = 0.0;
            }
        }
    }

    /// Apply damage, honouring shields, and record an event for the client.
    /// `attacker == u64::MAX` means environmental (the storm), which no shield stops.
    pub fn damage(&mut self, victim: u64, attacker: u64, amount: f32, crit_chance: f32) {
        let crit = crit_chance > 0.0 && self.rng.next_f32() < crit_chance;
        let amount = if crit { amount * 1.75 } else { amount };
        let now = self.tick;
        let (x, y, fatal) = {
            let a = match self.actors.get_mut(&victim) {
                Some(a) => a,
                None => return,
            };
            if !a.alive {
                return;
            }
            if a.shield_t > 0.0 && attacker != u64::MAX {
                return; // fully absorbed, as upstream's Divine Shield / Parry do
            }
            a.hp -= amount;
            a.hurt_flash = 0.2;
            a.since_damage = 0.0;
            // Kill HERE rather than in an end-of-tick sweep. Several sources can land in
            // one tick (a whirl tick plus a projectile, say); if `alive` stayed true
            // until the sweep, each would see hp <= 0 and report its own kill, and the
            // feed would show the same elimination two or three times.
            let fatal = a.hp <= 0.0;
            if fatal {
                a.hp = 0.0;
                a.alive = false;
                a.death_tick = now;
                a.whirl_t = 0.0;
            }
            (a.x, a.y, fatal)
        };
        self.events.push(CombatEvent {
            victim,
            attacker,
            amount,
            crit,
            fatal,
            x,
            y,
        });
    }

    fn actors_in_radius(&self, exclude: u64, x: f32, y: f32, radius: f32) -> Vec<u64> {
        self.actors
            .values()
            .filter(|a| a.alive && a.id != exclude)
            .filter(|a| {
                let dx = a.x - x;
                let dy = a.y - y;
                dx * dx + dy * dy <= (radius + PLAYER_R) * (radius + PLAYER_R)
            })
            .map(|a| a.id)
            .collect()
    }

    fn actors_in_arc(&self, exclude: u64, x: f32, y: f32, face: f32, range: f32, half_arc: f32) -> Vec<u64> {
        self.actors
            .values()
            .filter(|a| a.alive && a.id != exclude)
            .filter(|a| {
                let dx = a.x - x;
                let dy = a.y - y;
                let d2 = dx * dx + dy * dy;
                if d2 > (range + PLAYER_R) * (range + PLAYER_R) {
                    return false;
                }
                let ang = dy.atan2(dx);
                let mut diff = (ang - face).abs() % std::f32::consts::TAU;
                if diff > std::f32::consts::PI {
                    diff = std::f32::consts::TAU - diff;
                }
                diff <= half_arc
            })
            .map(|a| a.id)
            .collect()
    }

    pub fn alive_count(&self) -> usize {
        self.actors.values().filter(|a| a.alive).count()
    }

    /// Bot AI, mirroring forest-run's behaviour: spot a target within sight, hunt it for
    /// a while, keep range if ranged / close if melee, use abilities off cooldown, and
    /// wander otherwise. Runs on a repath timer rather than every tick so 50 bots stay
    /// cheap, and steers toward the safe zone when caught outside.
    pub fn step_bots<F: Fn(f32, f32) -> bool>(&mut self, storm_contains: &F, storm_cx: f32, storm_cy: f32) {
        let bot_ids: Vec<u64> = self
            .actors
            .values()
            .filter(|a| a.team == Team::Bot && a.alive)
            .map(|a| a.id)
            .collect();

        // Snapshot candidate targets once — bots pick from live actors, not each other's
        // half-updated state.
        let targets: Vec<(u64, f32, f32, Team)> = self
            .actors
            .values()
            .filter(|a| a.alive)
            .map(|a| (a.id, a.x, a.y, a.team))
            .collect();

        for id in bot_ids {
            let (bx, by, class, repath, outside) = {
                let b = &self.actors[&id];
                (b.x, b.y, b.class, b.ai_repath, !storm_contains(b.x, b.y))
            };

            // Survival first: the storm ignores how good your kit is.
            if outside {
                let dx = storm_cx - bx;
                let dy = storm_cy - by;
                let l = (dx * dx + dy * dy).sqrt().max(0.01);
                if let Some(b) = self.actors.get_mut(&id) {
                    b.move_x = dx / l;
                    b.move_y = dy / l;
                    b.face = dy.atan2(dx);
                    b.ai_target = None;
                }
                continue;
            }

            // Re-evaluate the target periodically, not every tick.
            if repath <= 0.0 {
                let mut best: Option<(u64, f32)> = None;
                for &(tid, tx, ty, team) in &targets {
                    if tid == id {
                        continue;
                    }
                    // Bots prefer real players, matching forest-run's aggro feel.
                    let d2 = (tx - bx) * (tx - bx) + (ty - by) * (ty - by);
                    let weight = if team == Team::Player { 0.5 } else { 1.0 };
                    let score = d2 * weight;
                    if d2 < BOT_SIGHT * BOT_SIGHT && best.map_or(true, |(_, s)| score < s) {
                        best = Some((tid, score));
                    }
                }
                if let Some(b) = self.actors.get_mut(&id) {
                    b.ai_target = best.map(|(t, _)| t);
                    b.ai_repath = 0.4;
                    if b.ai_target.is_none() {
                        // New wander heading
                        let a = self.rng.angle();
                        b.wander_x = a.cos();
                        b.wander_y = a.sin();
                    }
                }
            }

            let target = self.actors.get(&id).and_then(|b| b.ai_target);
            let tpos = target.and_then(|t| self.actors.get(&t)).filter(|t| t.alive).map(|t| (t.x, t.y));

            match tpos {
                Some((tx, ty)) => {
                    let dx = tx - bx;
                    let dy = ty - by;
                    let dist = (dx * dx + dy * dy).sqrt().max(0.01);
                    let face = dy.atan2(dx);
                    // Ranged bots hold a firing line; melee bots close the gap.
                    let preferred = if class.ranged() { 320.0 } else { MELEE_RANGE * 0.6 };
                    let (mx, my) = if dist > preferred + 40.0 {
                        (dx / dist, dy / dist)
                    } else if dist < preferred - 40.0 {
                        (-dx / dist, -dy / dist)
                    } else {
                        (0.0, 0.0)
                    };
                    let in_range = dist < if class.ranged() { 520.0 } else { MELEE_RANGE };
                    if let Some(b) = self.actors.get_mut(&id) {
                        b.move_x = mx;
                        b.move_y = my;
                        b.face = face;
                        if in_range {
                            b.pending_actions |= ACTION_ATTACK;
                            // Fire whichever ability is off cooldown, cheapest slot first
                            for (slot, bit) in [(0usize, ACTION_Q), (1, ACTION_E), (2, ACTION_R)] {
                                if b.ability_cd[slot] <= 0.0 {
                                    b.pending_actions |= bit;
                                    break;
                                }
                            }
                        }
                    }
                }
                None => {
                    let (wx, wy) = {
                        let b = &self.actors[&id];
                        (b.wander_x, b.wander_y)
                    };
                    if let Some(b) = self.actors.get_mut(&id) {
                        b.move_x = wx;
                        b.move_y = wy;
                        if wx != 0.0 || wy != 0.0 {
                            b.face = wy.atan2(wx);
                        }
                    }
                }
            }
        }
    }
}

/// How far a bot can spot a target in the open (forest-run's BOT_SIGHT).
pub const BOT_SIGHT: f32 = 640.0;
