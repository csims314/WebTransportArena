use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use axum::{response::Html, routing::get, Router};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, watch};
use wtransport::{Endpoint, Identity, ServerConfig};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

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

const TICK_MS: u64 = 50;
const SPEED: f32 = 10.0;
const BULLET_SPEED: f32 = 15.0;
const BULLET_TTL: u8 = 30;
const BULLET_RADIUS: f32 = 3.0;
const PLAYER_RADIUS: f32 = 8.0;
const W: f32 = 600.0;
const H: f32 = 300.0;
const RESPAWN_TICKS: u8 = 40;
const HISTORY_LEN: usize = 20; // 1 second of history for lag compensation
const VISIBILITY_RADIUS: f32 = 1000.0; // covers full map; reduce for larger maps

// --- Data structures ---

struct Player {
    x: f32, y: f32,
    input: u8, prev_input: u8,
    fx: f32, fy: f32,
    alive: bool, respawn: u8,
    last_input_seq: u32,
    input_queue: VecDeque<(u32, u8)>, // buffered inputs from redundant packets
}

impl Player {
    fn new() -> Self {
        Self { x: W / 2.0, y: H / 2.0, input: 0, prev_input: 0,
               fx: 1.0, fy: 0.0, alive: true, respawn: 0, last_input_seq: 0,
               input_queue: VecDeque::new() }
    }
}

struct Projectile { x: f32, y: f32, dx: f32, dy: f32, owner: u64, ttl: u8 }

struct World {
    players: HashMap<u64, Player>,
    projectiles: Vec<Projectile>,
    history: VecDeque<HashMap<u64, (f32, f32)>>, // position history for lag comp
}

impl World {
    fn new() -> Self {
        Self { players: HashMap::new(), projectiles: Vec::new(), history: VecDeque::new() }
    }
}

struct ClientHandle {
    snap_tx: watch::Sender<Vec<u8>>,
    rewind_ticks: f32, // EWMA-smoothed estimate of client view delay in ticks
}

struct Room {
    world: Mutex<World>,
    clients: Mutex<HashMap<u64, ClientHandle>>,
    chat_tx: broadcast::Sender<(u64, String)>,
    tick_count: AtomicU32,
}

impl Room {
    fn new() -> Self {
        let (chat_tx, _) = broadcast::channel(256);
        Self {
            world: Mutex::new(World::new()),
            clients: Mutex::new(HashMap::new()),
            chat_tx, tick_count: AtomicU32::new(0),
        }
    }
}

type Rooms = Arc<RwLock<HashMap<String, Arc<Room>>>>;

fn get_or_create_room(rooms: &Rooms, name: &str) -> Arc<Room> {
    if let Some(room) = rooms.read().unwrap().get(name) { return Arc::clone(room); }
    rooms.write().unwrap().entry(name.to_string())
        .or_insert_with(|| Arc::new(Room::new())).clone()
}

// --- Simulation ---

fn tick_room(room: &Room) {
    let tick = room.tick_count.fetch_add(1, Ordering::Relaxed);
    let mut world = room.world.lock().unwrap();
    if world.players.is_empty() { return; }

    let World { players, projectiles, history } = &mut *world;
    let hit_dist_sq = (PLAYER_RADIUS + BULLET_RADIUS).powi(2);
    let mut new_projs = Vec::new();

    // 1. Process inputs (dequeue from redundancy buffer first)
    for (&id, p) in players.iter_mut() {
        if let Some((seq, mask)) = p.input_queue.pop_front() {
            p.input = mask;
            p.last_input_seq = seq;
        }
        if !p.alive {
            p.respawn = p.respawn.saturating_sub(1);
            if p.respawn == 0 { p.alive = true; p.x = W / 2.0; p.y = H / 2.0; }
            p.prev_input = p.input;
            continue;
        }
        let (mut dx, mut dy) = (0.0f32, 0.0f32);
        if p.input & 1 != 0 { dy -= 1.0; }
        if p.input & 2 != 0 { dx -= 1.0; }
        if p.input & 4 != 0 { dy += 1.0; }
        if p.input & 8 != 0 { dx += 1.0; }
        if dx != 0.0 || dy != 0.0 {
            let len = (dx * dx + dy * dy).sqrt();
            dx /= len; dy /= len;
            p.fx = dx; p.fy = dy;
            p.x = (p.x + dx * SPEED).clamp(PLAYER_RADIUS, W - PLAYER_RADIUS);
            p.y = (p.y + dy * SPEED).clamp(PLAYER_RADIUS, H - PLAYER_RADIUS);
        }
        if (p.input & 16 != 0) && (p.prev_input & 16 == 0) {
            new_projs.push(Projectile {
                x: p.x + p.fx * (PLAYER_RADIUS + BULLET_RADIUS + 1.0),
                y: p.y + p.fy * (PLAYER_RADIUS + BULLET_RADIUS + 1.0),
                dx: p.fx * BULLET_SPEED, dy: p.fy * BULLET_SPEED,
                owner: id, ttl: BULLET_TTL,
            });
        }
        p.prev_input = p.input;
    }

    // 2. Lag compensation — check new projectiles against interpolated historical positions
    let clients = room.clients.lock().unwrap();
    let mut lag_hits: Vec<(u64, u64)> = Vec::new(); // (attacker, victim)
    let mut hit_proj_owners = Vec::new();
    for proj in &new_projs {
        let rewind = clients.get(&proj.owner).map(|c| c.rewind_ticks).unwrap_or(0.0);
        if rewind < 0.5 { continue; }
        // Interpolate between two history entries for sub-tick accuracy
        let target = (history.len() as f32 - 1.0 - rewind).max(0.0);
        let idx_a = (target.floor() as usize).min(history.len().saturating_sub(1));
        let idx_b = (idx_a + 1).min(history.len().saturating_sub(1));
        let frac = target - target.floor();
        if let (Some(hist_a), Some(hist_b)) = (history.get(idx_a), history.get(idx_b)) {
            for (&pid, &(ax, ay)) in hist_a {
                if pid == proj.owner { continue; }
                if !players.get(&pid).map_or(false, |p| p.alive) { continue; }
                let (bx, by) = hist_b.get(&pid).copied().unwrap_or((ax, ay));
                let hx = ax + (bx - ax) * frac;
                let hy = ay + (by - ay) * frac;
                let (ddx, ddy) = (proj.x - hx, proj.y - hy);
                if ddx * ddx + ddy * ddy < hit_dist_sq {
                    lag_hits.push((proj.owner, pid));
                    hit_proj_owners.push(proj.owner);
                    break;
                }
            }
        }
    }
    drop(clients);

    for &(attacker, victim) in &lag_hits {
        if let Some(p) = players.get_mut(&victim) {
            if p.alive {
                p.alive = false; p.respawn = RESPAWN_TICKS;
                let _ = room.chat_tx.send((u64::MAX,
                    format!("* Player {attacker} eliminated Player {victim}")));
            }
        }
    }
    // Remove projectiles that scored lag comp hits, add the rest
    new_projs.retain(|proj| !hit_proj_owners.contains(&proj.owner));
    projectiles.extend(new_projs);

    // 3. Move projectiles
    for proj in projectiles.iter_mut() {
        proj.x += proj.dx; proj.y += proj.dy;
        proj.ttl = proj.ttl.saturating_sub(1);
    }

    // 4. Normal collisions
    let mut dead = Vec::new();
    for (i, proj) in projectiles.iter().enumerate() {
        if proj.ttl == 0 || proj.x < 0.0 || proj.x > W || proj.y < 0.0 || proj.y > H {
            dead.push(i); continue;
        }
        for (&pid, player) in players.iter_mut() {
            if pid != proj.owner && player.alive {
                let (ddx, ddy) = (proj.x - player.x, proj.y - player.y);
                if ddx * ddx + ddy * ddy < hit_dist_sq {
                    player.alive = false; player.respawn = RESPAWN_TICKS;
                    dead.push(i);
                    let _ = room.chat_tx.send((u64::MAX,
                        format!("* Player {} eliminated Player {pid}", proj.owner)));
                    break;
                }
            }
        }
    }
    dead.sort_unstable(); dead.dedup();
    for i in dead.into_iter().rev() { projectiles.swap_remove(i); }

    // 5. Push position history (for lag compensation)
    let positions: HashMap<u64, (f32, f32)> = players.iter()
        .map(|(&id, p)| (id, (p.x, p.y))).collect();
    history.push_back(positions);
    while history.len() > HISTORY_LEN { history.pop_front(); }

    // 6. Build per-client snapshots with interest management and send via watch channels
    //    Snapshot: [u32 tick] [u16 player_count] [per player 23B: u16 id, f32 x/y/fx/fy, u8 flags, u32 last_input_seq]
    //              [u16 proj_count] [per proj 10B: u16 owner, f32 x/y]
    let clients = room.clients.lock().unwrap();
    let vis_sq = VISIBILITY_RADIUS * VISIBILITY_RADIUS;

    for (&client_id, handle) in clients.iter() {
        let (cx, cy) = players.get(&client_id).map(|p| (p.x, p.y)).unwrap_or((W / 2.0, H / 2.0));

        // Filter players by visibility
        let visible: Vec<_> = players.iter()
            .filter(|(&pid, p)| pid == client_id || {
                let (dx, dy) = (p.x - cx, p.y - cy);
                dx * dx + dy * dy < vis_sq
            }).collect();

        let visible_projs: Vec<_> = projectiles.iter()
            .filter(|proj| {
                let (dx, dy) = (proj.x - cx, proj.y - cy);
                dx * dx + dy * dy < vis_sq
            }).collect();

        let mut snap = Vec::with_capacity(6 + visible.len() * 23 + visible_projs.len() * 10);
        snap.extend_from_slice(&tick.to_le_bytes());
        snap.extend_from_slice(&(visible.len() as u16).to_le_bytes());
        for (&pid, p) in &visible {
            snap.extend_from_slice(&(pid as u16).to_le_bytes());
            snap.extend_from_slice(&p.x.to_le_bytes());
            snap.extend_from_slice(&p.y.to_le_bytes());
            snap.extend_from_slice(&p.fx.to_le_bytes());
            snap.extend_from_slice(&p.fy.to_le_bytes());
            snap.push(if p.alive { 1 } else { 0 });
            snap.extend_from_slice(&p.last_input_seq.to_le_bytes());
        }
        snap.extend_from_slice(&(visible_projs.len() as u16).to_le_bytes());
        for proj in &visible_projs {
            snap.extend_from_slice(&(proj.owner as u16).to_le_bytes());
            snap.extend_from_slice(&proj.x.to_le_bytes());
            snap.extend_from_slice(&proj.y.to_le_bytes());
        }
        let _ = handle.snap_tx.send(snap);
    }
}

// --- Server ---

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    rustls::crypto::ring::default_provider().install_default().expect("crypto provider");

    let wt_port: u16 = std::env::var("WT_PORT").ok().and_then(|s| s.parse().ok()).unwrap_or(4433);
    let http_port: u16 = std::env::var("HTTP_PORT").ok().and_then(|s| s.parse().ok()).unwrap_or(8080);

    let host = std::env::var("WT_HOST").unwrap_or_else(|_| "localhost".to_string());
    let identity = Identity::self_signed([&host, "localhost", "127.0.0.1", "::1"])?;
    let cert_hash = hex::encode(Sha256::digest(identity.certificate_chain().as_slice()[0].der()));

    let rooms: Rooms = Arc::new(RwLock::new(HashMap::new()));

    let tick_rooms = Arc::clone(&rooms);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(TICK_MS));
        loop {
            interval.tick().await;
            let rooms = tick_rooms.read().unwrap();
            for room in rooms.values() { tick_room(room); }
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

    let cert_file = std::env::temp_dir().join("wt-cert.pem");
    let key_file = std::env::temp_dir().join("wt-key.pem");
    std::fs::write(&cert_file, &cert_pem)?;
    std::fs::write(&key_file, &key_pem)?;

    let html = include_str!("../index.html").replace("__CERT_HASH__", &cert_hash);
    let app = Router::new().route("/", get(move || async move { Html(html) }));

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
    println!("WebTransport on :{wt_port} (20 tick/s)");

    loop {
        let incoming = server.accept().await;
        let rooms = Arc::clone(&rooms);
        tokio::spawn(async move {
            if let Err(e) = handle_client(incoming, rooms).await {
                eprintln!("Client error: {e}");
            }
        });
    }
}

async fn handle_client(
    incoming: wtransport::endpoint::IncomingSession,
    rooms: Rooms,
) -> Result<(), Box<dyn std::error::Error>> {
    let request = incoming.await?;
    let connection = Arc::new(request.accept().await?);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);

    let (mut send, mut recv) = connection.accept_bi().await?;

    // Read room name
    let mut buf = vec![0u8; 4096];
    let mut leftover = String::new();
    let room_name = loop {
        match recv.read(&mut buf).await? {
            Some(n) => {
                leftover.push_str(&String::from_utf8_lossy(&buf[..n]));
                if let Some(pos) = leftover.find('\n') {
                    let line = leftover[..pos].to_string();
                    leftover = leftover[pos + 1..].to_string();
                    break line;
                }
            }
            None => return Ok(()),
        }
    };
    let room_name = room_name.strip_prefix("!room:").unwrap_or("default");
    let room = get_or_create_room(&rooms, room_name);

    println!("Client {id} joined room '{room_name}'");
    room.world.lock().unwrap().players.insert(id, Player::new());

    // Register client with per-client snapshot channel (watch = always latest, #10 snapshot prioritization)
    let (snap_watch_tx, snap_watch_rx) = watch::channel(Vec::<u8>::new());
    room.clients.lock().unwrap().insert(id, ClientHandle { snap_tx: snap_watch_tx, rewind_ticks: 0.0 });

    send.write_all(format!("!id:{id}\n").as_bytes()).await?;

    // Chat forward
    let mut chat_rx = room.chat_tx.subscribe();
    tokio::spawn(async move {
        loop {
            match chat_rx.recv().await {
                Ok((sid, msg)) if sid != id => {
                    if send.write_all(format!("{msg}\n").as_bytes()).await.is_err() { break; }
                }
                Err(broadcast::error::RecvError::Closed) => break,
                _ => {}
            }
        }
    });

    // Datagram reader: [u32 latest_seq, u8 count, u32 last_snap_ack, u8 mask × count]
    let conn_r = Arc::clone(&connection);
    let room_r = Arc::clone(&room);
    let dgram_reader = tokio::spawn(async move {
        loop {
            match conn_r.receive_datagram().await {
                Ok(dgram) => {
                    if dgram.len() >= 9 {
                        let latest_seq = u32::from_le_bytes([dgram[0], dgram[1], dgram[2], dgram[3]]);
                        let count = dgram[4] as u32;
                        let last_snap = u32::from_le_bytes([dgram[5], dgram[6], dgram[7], dgram[8]]);

                        // Queue redundant inputs (reject already-seen sequences)
                        if dgram.len() >= 9 + count as usize {
                            let mut world = room_r.world.lock().unwrap();
                            if let Some(p) = world.players.get_mut(&id) {
                                let base = p.input_queue.back().map(|(s, _)| *s)
                                    .unwrap_or(p.last_input_seq);
                                for i in 0..count {
                                    let seq = latest_seq - count + 1 + i;
                                    let mask = dgram[9 + i as usize];
                                    if seq > base {
                                        p.input_queue.push_back((seq, mask));
                                    }
                                }
                                while p.input_queue.len() > 10 { p.input_queue.pop_front(); }
                            }
                        }
                        // Update rewind estimate for lag compensation (EWMA-smoothed)
                        {
                            let mut clients = room_r.clients.lock().unwrap();
                            if let Some(client) = clients.get_mut(&id) {
                                let current_tick = room_r.tick_count.load(Ordering::Relaxed);
                                let raw = (current_tick.saturating_sub(last_snap) as f32).min(HISTORY_LEN as f32);
                                client.rewind_ticks = client.rewind_ticks * 0.85 + raw * 0.15;
                            }
                        }
                    }
                }
                Err(_) => break,
            }
        }
    });

    // Datagram writer: per-client snapshots via watch channel (#10 prioritization: always latest)
    let conn_w = Arc::clone(&connection);
    let dgram_writer = tokio::spawn(async move {
        let mut rx = snap_watch_rx;
        loop {
            if rx.changed().await.is_err() { break; }
            let data = rx.borrow_and_update().clone();
            if !data.is_empty() {
                let _ = conn_w.send_datagram(&data);
            }
        }
    });

    // Chat read loop
    let chat_tx = room.chat_tx.clone();
    loop {
        match recv.read(&mut buf).await? {
            Some(n) => {
                leftover.push_str(&String::from_utf8_lossy(&buf[..n]));
                while let Some(pos) = leftover.find('\n') {
                    let msg = leftover[..pos].to_string();
                    leftover = leftover[pos + 1..].to_string();
                    if !msg.is_empty() {
                        let _ = chat_tx.send((id, format!("Player {id}: {msg}")));
                    }
                }
            }
            None => break,
        }
    }

    room.world.lock().unwrap().players.remove(&id);
    room.clients.lock().unwrap().remove(&id);
    dgram_reader.abort();
    dgram_writer.abort();
    println!("Client {id} disconnected");
    Ok(())
}
