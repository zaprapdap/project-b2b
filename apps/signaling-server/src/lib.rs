// SPDX-License-Identifier: GPL-3.0-or-later
//! Self-hostable, account-free RFC 6455 WebSocket signaling server for B2B Connect.
//!
//! Security & Reliability Features:
//! - Ephemeral in-memory room registry with configurable TTL expiration & room-code collision retry
//! - Strict session/peer binding verification (`C5`) preventing SDP/ICE relay spoofing
//! - CSPRNG room codes (`XXXX-XXXX`) and 256-bit per-participant bearer tokens
//! - Bounded per-IP token-bucket rate limiting (with `B2B_TRUSTED_PROXIES` right-to-left XFF)
//! - RAII concurrent connection cap (`max_connections`), idle timeout, and zero mutex holds across TCP writes
//! - Monotonic connection IDs preventing stale disconnects from clobbering freshly reconnected peers
//! - `/healthz` JSON health endpoint and `/metrics` Prometheus exposition endpoint

use b2b_network_engine::{mint_coturn_credentials, random_bytes, random_hex};
use b2b_session_manager::ws::{
    compute_ws_accept_key, write_ws_frame, WsFrame, WsReader, MAX_HTTP_HEADER_BYTES, OP_CLOSE,
    OP_PONG, OP_TEXT,
};
use b2b_session_protocol::{
    format_room_code_from_random_bytes, normalize_and_validate_room_code, validate_dj_name,
    IceServerConfig, ParticipantInfo, SignalingMessage,
};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_RATE_LIMIT_ENTRIES: usize = 16_384;
const RATE_LIMIT_STALE_SECS: u64 = 300;

#[derive(Debug, Clone)]
pub struct SignalingServerConfig {
    pub bind_addr: SocketAddr,
    pub public_invite_base: String,
    pub session_ttl_secs: u64,
    pub max_active_rooms: usize,
    pub max_connections: usize,
    pub idle_timeout_secs: u64,
    pub rate_limit_burst: f64,
    pub rate_limit_per_sec: f64,
    pub trusted_proxies: Vec<String>,
    pub stun_urls: Vec<String>,
    pub turn_urls: Vec<String>,
    pub coturn_auth_secret: Option<String>,
    pub turn_credential_ttl_secs: u64,
}

impl Default for SignalingServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: "127.0.0.1:8787".parse().unwrap(),
            public_invite_base: "b2bconnect://join".into(),
            session_ttl_secs: 6 * 3600,
            max_active_rooms: 1024,
            max_connections: 512,
            idle_timeout_secs: 300,
            rate_limit_burst: 30.0,
            rate_limit_per_sec: 10.0,
            trusted_proxies: Vec::new(),
            stun_urls: vec!["stun:stun.l.google.com:19302".into()],
            turn_urls: Vec::new(),
            coturn_auth_secret: None,
            turn_credential_ttl_secs: 7200,
        }
    }
}

#[derive(Debug, Clone)]
enum ProxyMatcher {
    Exact(IpAddr),
    Ipv4Cidr { network: u32, mask: u32 },
}

impl ProxyMatcher {
    fn parse(spec: &str) -> Option<Self> {
        let s = spec.trim();
        if s.is_empty() {
            return None;
        }
        if let Some((ip_str, bits_str)) = s.split_once('/') {
            let ip: Ipv4Addr = ip_str.parse().ok()?;
            let bits: u32 = bits_str.parse().ok()?;
            if bits > 32 {
                return None;
            }
            let mask = if bits == 0 {
                0
            } else {
                !0u32 << (32 - bits)
            };
            Some(Self::Ipv4Cidr {
                network: u32::from(ip) & mask,
                mask,
            })
        } else {
            Some(Self::Exact(s.parse().ok()?))
        }
    }

    fn matches(&self, ip: IpAddr) -> bool {
        match (self, ip) {
            (Self::Exact(a), b) => *a == b,
            (Self::Ipv4Cidr { network, mask }, IpAddr::V4(v4)) => {
                (u32::from(v4) & *mask) == *network
            }
            _ => false,
        }
    }
}

fn is_trusted_proxy(ip: IpAddr, matchers: &[ProxyMatcher]) -> bool {
    matchers.iter().any(|m| m.matches(ip))
}

fn resolve_client_ip(
    peer_ip: IpAddr,
    req_headers: &str,
    trusted_proxies: &[ProxyMatcher],
) -> IpAddr {
    if trusted_proxies.is_empty() || !is_trusted_proxy(peer_ip, trusted_proxies) {
        return peer_ip;
    }
    let xff = req_headers.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        if k.trim().eq_ignore_ascii_case("x-forwarded-for") {
            Some(v.trim())
        } else {
            None
        }
    });
    let Some(xff_val) = xff else {
        return peer_ip;
    };
    // Walk right-to-left skipping trusted proxies; take rightmost untrusted client IP
    let mut candidate = peer_ip;
    for part in xff_val.split(',').rev() {
        if let Ok(ip) = part.trim().parse::<IpAddr>() {
            candidate = ip;
            if !is_trusted_proxy(ip, trusted_proxies) {
                return ip;
            }
        }
    }
    candidate
}

struct TokenBucket {
    tokens: f64,
    last_refill: Instant,
}

struct PeerSlot {
    info: ParticipantInfo,
    token: String,
    conn_id: u64,
    writer: Option<Arc<Mutex<TcpStream>>>,
}

struct Room {
    room_code: String,
    host_peer_id: String,
    max_participants: usize,
    expires_at_unix: u64,
    peers: HashMap<String, PeerSlot>,
}

struct ServerState {
    config: SignalingServerConfig,
    trusted_proxy_matchers: Vec<ProxyMatcher>,
    rooms_by_code: HashMap<String, String>, // room_code -> session_id
    rooms: HashMap<String, Room>,           // session_id -> Room
    rate_limits: HashMap<IpAddr, TokenBucket>,
    total_sessions_created: AtomicU64,
    total_rate_limited: AtomicU64,
    total_messages_relayed: AtomicU64,
}

impl ServerState {
    fn new(config: SignalingServerConfig) -> Self {
        let trusted_proxy_matchers = config
            .trusted_proxies
            .iter()
            .filter_map(|s| ProxyMatcher::parse(s))
            .collect();
        Self {
            config,
            trusted_proxy_matchers,
            rooms_by_code: HashMap::new(),
            rooms: HashMap::new(),
            rate_limits: HashMap::new(),
            total_sessions_created: AtomicU64::new(0),
            total_rate_limited: AtomicU64::new(0),
            total_messages_relayed: AtomicU64::new(0),
        }
    }

    fn now_unix() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    fn allow_request(&mut self, ip: IpAddr) -> bool {
        let now = Instant::now();
        // Bound & prune rate_limits table to prevent memory exhaustion under IP flood
        if self.rate_limits.len() >= 4096 {
            self.rate_limits
                .retain(|_, b| now.duration_since(b.last_refill).as_secs() < RATE_LIMIT_STALE_SECS);
        }
        if self.rate_limits.len() >= MAX_RATE_LIMIT_ENTRIES && !self.rate_limits.contains_key(&ip) {
            if let Some(oldest_ip) = self
                .rate_limits
                .iter()
                .min_by_key(|(_, b)| b.last_refill)
                .map(|(k, _)| *k)
            {
                self.rate_limits.remove(&oldest_ip);
            }
        }

        let burst = self.config.rate_limit_burst;
        let rate = self.config.rate_limit_per_sec;
        let bucket = self.rate_limits.entry(ip).or_insert(TokenBucket {
            tokens: burst,
            last_refill: now,
        });
        let elapsed = now.duration_since(bucket.last_refill).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * rate).min(burst);
        bucket.last_refill = now;
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            true
        } else {
            self.total_rate_limited.fetch_add(1, Ordering::Relaxed);
            false
        }
    }

    fn reap_expired_rooms(&mut self) {
        let now = Self::now_unix();
        let expired: Vec<(String, String)> = self
            .rooms
            .iter()
            .filter(|(_, r)| r.expires_at_unix <= now)
            .map(|(id, r)| (id.clone(), r.room_code.clone()))
            .collect();
        for (sid, code) in expired {
            self.rooms.remove(&sid);
            self.rooms_by_code.remove(&code);
        }
    }

    fn build_ice_servers(&self, session_id: &str) -> Vec<IceServerConfig> {
        let mut servers = Vec::new();
        if !self.config.stun_urls.is_empty() {
            servers.push(IceServerConfig {
                urls: self.config.stun_urls.clone(),
                username: None,
                credential: None,
                expires_at_unix: None,
            });
        }
        if !self.config.turn_urls.is_empty() {
            if let Some(ref secret) = self.config.coturn_auth_secret {
                if let Ok(creds) = mint_coturn_credentials(
                    secret,
                    session_id,
                    self.config.turn_credential_ttl_secs,
                ) {
                    servers.push(IceServerConfig {
                        urls: self.config.turn_urls.clone(),
                        username: Some(creds.username),
                        credential: Some(creds.credential),
                        expires_at_unix: Some(creds.expires_at_unix),
                    });
                }
            }
        }
        servers
    }
}

fn lock_state(state: &Mutex<ServerState>) -> MutexGuard<'_, ServerState> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

struct ActiveConnGuard(Arc<AtomicUsize>);

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct SignalingServerHandle {
    local_addr: SocketAddr,
    stop_flag: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SignalingServerHandle {
    pub fn start(config: SignalingServerConfig) -> Result<Self, std::io::Error> {
        let listener = TcpListener::bind(config.bind_addr)?;
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let max_conns = config.max_connections.max(1);
        let idle_timeout = Duration::from_secs(config.idle_timeout_secs.max(10));
        let state = Arc::new(Mutex::new(ServerState::new(config)));
        let active_conns = Arc::new(AtomicUsize::new(0));
        let next_conn_id = Arc::new(AtomicU64::new(1));

        let thread = thread::Builder::new()
            .name("b2b-signaling-accept".into())
            .spawn(move || {
                while !stop_clone.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, peer_addr)) => {
                            let prev = active_conns.fetch_add(1, Ordering::AcqRel);
                            if prev >= max_conns {
                                active_conns.fetch_sub(1, Ordering::AcqRel);
                                let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                                let _ = stream.write_all(
                                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                                continue;
                            }
                            let guard = ActiveConnGuard(Arc::clone(&active_conns));
                            let conn_id = next_conn_id.fetch_add(1, Ordering::Relaxed);
                            let st = Arc::clone(&state);
                            let stop_c = Arc::clone(&stop_clone);
                            let spawn_res = thread::Builder::new()
                                .name("b2b-signaling-conn".into())
                                .spawn(move || {
                                    let _conn_guard = guard;
                                    handle_connection(
                                        stream,
                                        peer_addr,
                                        conn_id,
                                        idle_timeout,
                                        st,
                                        stop_c,
                                    );
                                });
                            if spawn_res.is_err() {
                                // `guard` was moved into closure; if spawn failed it drops here
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            })?;

        Ok(Self {
            local_addr,
            stop_flag,
            thread: Some(thread),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn ws_url(&self) -> String {
        format!("ws://{}/ws", self.local_addr)
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for SignalingServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn send_msg_to_writer(writer: &Arc<Mutex<TcpStream>>, msg: &SignalingMessage) {
    let text = msg.to_json_string();
    let mut s = writer.lock().unwrap_or_else(|e| e.into_inner());
    let _ = write_ws_frame(&mut *s, OP_TEXT, text.as_bytes(), false);
}

fn handle_connection(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    conn_id: u64,
    idle_timeout: Duration,
    state: Arc<Mutex<ServerState>>,
    stop_flag: Arc<AtomicBool>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    // Read HTTP request header strictly up to \r\n\r\n
    let mut header_buf = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    while header_buf.len() < MAX_HTTP_HEADER_BYTES {
        match stream.read_exact(&mut byte) {
            Ok(()) => {
                header_buf.push(byte[0]);
                if header_buf.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => return,
        }
    }
    if !header_buf.ends_with(b"\r\n\r\n") {
        let _ = stream.write_all(
            b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return;
    }
    let Ok(req) = String::from_utf8(header_buf) else {
        return;
    };
    let first_line = req.lines().next().unwrap_or("");
    let path = first_line.split_whitespace().nth(1).unwrap_or("/");

    // HTTP observability endpoints (/healthz, /metrics)
    if path == "/healthz" {
        let (rooms, peers) = {
            let st = lock_state(&state);
            let r = st.rooms.len();
            let p: usize = st.rooms.values().map(|rm| rm.peers.len()).sum();
            (r, p)
        };
        let body = format!(
            "{{\"status\":\"ok\",\"active_rooms\":{},\"connected_peers\":{}}}",
            rooms, peers
        );
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(resp.as_bytes());
        return;
    }
    if path == "/metrics" {
        let body = {
            let st = lock_state(&state);
            let rooms = st.rooms.len();
            let peers: usize = st.rooms.values().map(|rm| rm.peers.len()).sum();
            format!(
                "# HELP b2b_active_rooms Active ephemeral B2B rooms\n# TYPE b2b_active_rooms gauge\nb2b_active_rooms {}\n# HELP b2b_connected_peers Connected DJ peers\n# TYPE b2b_connected_peers gauge\nb2b_connected_peers {}\n# HELP b2b_sessions_created_total Total sessions created\n# TYPE b2b_sessions_created_total counter\nb2b_sessions_created_total {}\n# HELP b2b_messages_relayed_total Total signaling messages relayed\n# TYPE b2b_messages_relayed_total counter\nb2b_messages_relayed_total {}\n# HELP b2b_rate_limited_total Total rate-limited requests\n# TYPE b2b_rate_limited_total counter\nb2b_rate_limited_total {}\n",
                rooms,
                peers,
                st.total_sessions_created.load(Ordering::Relaxed),
                st.total_messages_relayed.load(Ordering::Relaxed),
                st.total_rate_limited.load(Ordering::Relaxed)
            )
        };
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain; version=0.0.4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(resp.as_bytes());
        return;
    }

    // Resolve real client IP (honoring B2B_TRUSTED_PROXIES) & rate-limit WebSocket upgrades
    let (client_ip, upgrade_allowed) = {
        let mut st = lock_state(&state);
        let cip = resolve_client_ip(peer_addr.ip(), &req, &st.trusted_proxy_matchers);
        let ok = st.allow_request(cip);
        (cip, ok)
    };
    if !upgrade_allowed {
        let _ = stream.write_all(
            b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return;
    }

    // RFC 6455 WebSocket upgrade
    let ws_key = req.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        if k.trim().eq_ignore_ascii_case("sec-websocket-key") {
            Some(v.trim().to_string())
        } else {
            None
        }
    });
    let Some(client_key) = ws_key else {
        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
        return;
    };
    let accept = compute_ws_accept_key(&client_key);
    let upgrade = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        accept
    );
    if stream.write_all(upgrade.as_bytes()).is_err() {
        return;
    }

    let Ok(write_stream) = stream.try_clone() else {
        return;
    };
    let writer = Arc::new(Mutex::new(write_stream));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));

    let mut reader = WsReader::new();
    let mut bound_session: Option<(String, String)> = None; // (session_id, peer_id)
    let mut last_activity = Instant::now();

    while !stop_flag.load(Ordering::Relaxed) {
        if last_activity.elapsed() >= idle_timeout {
            break;
        }
        match reader.try_read_frame(&mut stream, true) {
            Ok(None) => continue,
            Ok(Some(WsFrame::Text(txt))) => {
                last_activity = Instant::now();
                let allowed = {
                    let mut st = lock_state(&state);
                    st.allow_request(client_ip)
                };
                if !allowed {
                    send_msg_to_writer(
                        &writer,
                        &SignalingMessage::Error {
                            code: "rate_limited".into(),
                            message: "Too many signaling requests; please slow down.".into(),
                        },
                    );
                    continue;
                }

                let msg = match SignalingMessage::from_json_str(&txt) {
                    Ok(m) => m,
                    Err(e) => {
                        send_msg_to_writer(
                            &writer,
                            &SignalingMessage::Error {
                                code: "invalid_message".into(),
                                message: e.to_string(),
                            },
                        );
                        continue;
                    }
                };

                process_client_message(msg, conn_id, &state, &writer, &mut bound_session);
            }
            Ok(Some(WsFrame::Ping(data))) => {
                last_activity = Instant::now();
                let allowed = {
                    let mut st = lock_state(&state);
                    st.allow_request(client_ip)
                };
                if allowed {
                    let mut s = writer.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = write_ws_frame(&mut *s, OP_PONG, &data, false);
                }
            }
            Ok(Some(WsFrame::Pong(_))) => {
                last_activity = Instant::now();
            }
            Ok(Some(WsFrame::Close)) => break,
            Err(_) => break,
        }
    }

    // Cleanup peer disconnect ONLY if this connection is still the active writer (conn_id check!)
    if let Some((sid, pid)) = bound_session {
        let mut notify: Vec<Arc<Mutex<TcpStream>>> = Vec::new();
        let mut should_notify = false;
        {
            let mut st = lock_state(&state);
            if let Some(room) = st.rooms.get_mut(&sid) {
                if let Some(slot) = room.peers.get_mut(&pid) {
                    if slot.conn_id == conn_id {
                        slot.info.connected = false;
                        slot.writer = None;
                        should_notify = true;
                    }
                }
                if should_notify {
                    for (other_id, other) in &room.peers {
                        if other_id != &pid {
                            if let Some(ref w) = other.writer {
                                notify.push(Arc::clone(w));
                            }
                        }
                    }
                }
            }
        }
        if should_notify {
            let left = SignalingMessage::PeerLeft {
                peer_id: pid,
                reason: "disconnected".into(),
            };
            for w in notify {
                send_msg_to_writer(&w, &left);
            }
        }
    }
    {
        let mut s = writer.lock().unwrap_or_else(|e| e.into_inner());
        let _ = write_ws_frame(&mut *s, OP_CLOSE, &[], false);
    }
}

fn process_client_message(
    msg: SignalingMessage,
    conn_id: u64,
    state: &Arc<Mutex<ServerState>>,
    writer: &Arc<Mutex<TcpStream>>,
    bound_session: &mut Option<(String, String)>,
) {
    match msg {
        SignalingMessage::Ping { ts_ms } => {
            send_msg_to_writer(writer, &SignalingMessage::Pong { ts_ms });
        }
        SignalingMessage::CreateSession {
            dj_name,
            max_participants,
            ..
        } => {
            if bound_session.is_some() {
                send_msg_to_writer(
                    writer,
                    &SignalingMessage::Error {
                        code: "already_in_session".into(),
                        message: "Connection is already bound to a session".into(),
                    },
                );
                return;
            }
            let Ok(clean_name) = validate_dj_name(&dj_name) else {
                send_msg_to_writer(
                    writer,
                    &SignalingMessage::Error {
                        code: "invalid_dj_name".into(),
                        message: "Invalid DJ display name".into(),
                    },
                );
                return;
            };

            let reply: Result<(String, String, SignalingMessage), SignalingMessage> = {
                let mut st = lock_state(state);
                st.reap_expired_rooms();
                if st.rooms.len() >= st.config.max_active_rooms {
                    Err(SignalingMessage::Error {
                        code: "capacity_exceeded".into(),
                        message: "Server room capacity reached".into(),
                    })
                } else {
                    let mut generated: Option<(String, String, String, String)> = None;
                    for _ in 0..16 {
                        let Ok(session_id) = random_hex(16) else { break };
                        let Ok(peer_id) = random_hex(8) else { break };
                        let Ok(peer_token) = random_hex(32) else { break };
                        let mut code_bytes = [0u8; 8];
                        if random_bytes(&mut code_bytes).is_err() {
                            break;
                        }
                        let room_code = format_room_code_from_random_bytes(&code_bytes);
                        if !st.rooms_by_code.contains_key(&room_code)
                            && !st.rooms.contains_key(&session_id)
                        {
                            generated = Some((session_id, peer_id, peer_token, room_code));
                            break;
                        }
                    }
                    match generated {
                        None => Err(SignalingMessage::Error {
                            code: "internal_error".into(),
                            message: "Failed to allocate unique room code".into(),
                        }),
                        Some((session_id, peer_id, peer_token, room_code)) => {
                            let expires_at_unix =
                                ServerState::now_unix() + st.config.session_ttl_secs;
                            let invite_url =
                                format!("{}/{}", st.config.public_invite_base, room_code);
                            let ice_servers = st.build_ice_servers(&session_id);

                            let mut peers = HashMap::new();
                            peers.insert(
                                peer_id.clone(),
                                PeerSlot {
                                    info: ParticipantInfo {
                                        peer_id: peer_id.clone(),
                                        dj_name: clean_name,
                                        is_host: true,
                                        connected: true,
                                    },
                                    token: peer_token.clone(),
                                    conn_id,
                                    writer: Some(Arc::clone(writer)),
                                },
                            );
                            st.rooms_by_code
                                .insert(room_code.clone(), session_id.clone());
                            st.rooms.insert(
                                session_id.clone(),
                                Room {
                                    room_code: room_code.clone(),
                                    host_peer_id: peer_id.clone(),
                                    max_participants: max_participants.clamp(2, 8) as usize,
                                    expires_at_unix,
                                    peers,
                                },
                            );
                            st.total_sessions_created.fetch_add(1, Ordering::Relaxed);
                            Ok((
                                session_id.clone(),
                                peer_id.clone(),
                                SignalingMessage::SessionCreated {
                                    session_id,
                                    room_code,
                                    invite_url,
                                    peer_id,
                                    peer_token,
                                    expires_at_unix,
                                    ice_servers,
                                },
                            ))
                        }
                    }
                }
            };

            match reply {
                Ok((sid, pid, created_msg)) => {
                    *bound_session = Some((sid, pid));
                    send_msg_to_writer(writer, &created_msg);
                }
                Err(err_msg) => send_msg_to_writer(writer, &err_msg),
            }
        }
        SignalingMessage::JoinSession { room_code, dj_name } => {
            if bound_session.is_some() {
                send_msg_to_writer(
                    writer,
                    &SignalingMessage::Error {
                        code: "already_in_session".into(),
                        message: "Connection is already bound to a session".into(),
                    },
                );
                return;
            }
            let Ok(norm_code) = normalize_and_validate_room_code(&room_code) else {
                send_msg_to_writer(
                    writer,
                    &SignalingMessage::Error {
                        code: "invalid_room_code".into(),
                        message: "Room code format is invalid".into(),
                    },
                );
                return;
            };
            let Ok(clean_name) = validate_dj_name(&dj_name) else {
                send_msg_to_writer(
                    writer,
                    &SignalingMessage::Error {
                        code: "invalid_dj_name".into(),
                        message: "Invalid DJ display name".into(),
                    },
                );
                return;
            };

            let outcome: Result<
                (
                    String,
                    String,
                    SignalingMessage,
                    SignalingMessage,
                    Vec<Arc<Mutex<TcpStream>>>,
                ),
                SignalingMessage,
            > = {
                let mut st = lock_state(state);
                st.reap_expired_rooms();
                if let Some(session_id) = st.rooms_by_code.get(&norm_code).cloned() {
                    let ice_servers = st.build_ice_servers(&session_id);
                    if let Some(room) = st.rooms.get_mut(&session_id) {
                        if room.peers.len() >= room.max_participants {
                            Err(SignalingMessage::Error {
                                code: "room_full".into(),
                                message: "Session already has maximum participants".into(),
                            })
                        } else if let (Ok(peer_id), Ok(peer_token)) =
                            (random_hex(8), random_hex(32))
                        {
                            let new_info = ParticipantInfo {
                                peer_id: peer_id.clone(),
                                dj_name: clean_name,
                                is_host: false,
                                connected: true,
                            };
                            let existing_writers: Vec<Arc<Mutex<TcpStream>>> = room
                                .peers
                                .values()
                                .filter_map(|p| p.writer.as_ref().map(Arc::clone))
                                .collect();
                            room.peers.insert(
                                peer_id.clone(),
                                PeerSlot {
                                    info: new_info.clone(),
                                    token: peer_token.clone(),
                                    conn_id,
                                    writer: Some(Arc::clone(writer)),
                                },
                            );
                            let participants: Vec<ParticipantInfo> =
                                room.peers.values().map(|p| p.info.clone()).collect();
                            let host_peer_id = room.host_peer_id.clone();
                            let expires_at_unix = room.expires_at_unix;
                            Ok((
                                session_id.clone(),
                                peer_id.clone(),
                                SignalingMessage::SessionJoined {
                                    session_id,
                                    room_code: norm_code,
                                    peer_id,
                                    peer_token,
                                    host_peer_id,
                                    participants,
                                    expires_at_unix,
                                    ice_servers,
                                },
                                SignalingMessage::PeerJoined {
                                    participant: new_info,
                                },
                                existing_writers,
                            ))
                        } else {
                            Err(SignalingMessage::Error {
                                code: "internal_error".into(),
                                message: "RNG failure".into(),
                            })
                        }
                    } else {
                        Err(SignalingMessage::Error {
                            code: "room_not_found".into(),
                            message: "Session not found or has expired".into(),
                        })
                    }
                } else {
                    Err(SignalingMessage::Error {
                        code: "room_not_found".into(),
                        message: "Session not found or has expired".into(),
                    })
                }
            };

            match outcome {
                Ok((sid, pid, joined_msg, notice, existing_writers)) => {
                    *bound_session = Some((sid, pid));
                    send_msg_to_writer(writer, &joined_msg);
                    for w in existing_writers {
                        send_msg_to_writer(&w, &notice);
                    }
                }
                Err(err_msg) => send_msg_to_writer(writer, &err_msg),
            }
        }
        SignalingMessage::ReconnectSession {
            session_id,
            peer_id,
            peer_token,
        } => {
            if bound_session.is_some() {
                send_msg_to_writer(
                    writer,
                    &SignalingMessage::Error {
                        code: "already_in_session".into(),
                        message: "Connection is already bound to a session".into(),
                    },
                );
                return;
            }
            let outcome: Result<(String, String, SignalingMessage), SignalingMessage> = {
                let mut st = lock_state(state);
                st.reap_expired_rooms();
                let ice_servers = st.build_ice_servers(&session_id);
                if let Some(room) = st.rooms.get_mut(&session_id) {
                    if let Some(slot) = room.peers.get_mut(&peer_id) {
                        if !b2b_network_engine::crypto::constant_time_eq(
                            slot.token.as_bytes(),
                            peer_token.as_bytes(),
                        ) {
                            Err(SignalingMessage::Error {
                                code: "unauthorized".into(),
                                message: "Invalid peer reconnect token".into(),
                            })
                        } else {
                            slot.info.connected = true;
                            slot.conn_id = conn_id;
                            slot.writer = Some(Arc::clone(writer));
                            let room_code = room.room_code.clone();
                            let host_peer_id = room.host_peer_id.clone();
                            let expires_at_unix = room.expires_at_unix;
                            let participants: Vec<ParticipantInfo> =
                                room.peers.values().map(|p| p.info.clone()).collect();
                            Ok((
                                session_id.clone(),
                                peer_id.clone(),
                                SignalingMessage::SessionJoined {
                                    session_id,
                                    room_code,
                                    peer_id,
                                    peer_token,
                                    host_peer_id,
                                    participants,
                                    expires_at_unix,
                                    ice_servers,
                                },
                            ))
                        }
                    } else {
                        Err(SignalingMessage::Error {
                            code: "unauthorized".into(),
                            message: "Unknown participant".into(),
                        })
                    }
                } else {
                    Err(SignalingMessage::Error {
                        code: "room_not_found".into(),
                        message: "Session expired or terminated".into(),
                    })
                }
            };

            match outcome {
                Ok((sid, pid, joined_msg)) => {
                    *bound_session = Some((sid, pid));
                    send_msg_to_writer(writer, &joined_msg);
                }
                Err(err_msg) => send_msg_to_writer(writer, &err_msg),
            }
        }
        SignalingMessage::SdpOffer {
            ref session_id,
            ref from_peer,
            ref to_peer,
            ..
        }
        | SignalingMessage::SdpAnswer {
            ref session_id,
            ref from_peer,
            ref to_peer,
            ..
        }
        | SignalingMessage::IceCandidate {
            ref session_id,
            ref from_peer,
            ref to_peer,
            ..
        } => {
            // C5: Strict relay authorization — sender MUST be bound to (session_id, from_peer) and != to_peer
            let authorized = match bound_session {
                Some((ref bound_sid, ref bound_pid)) => {
                    bound_sid == session_id && bound_pid == from_peer && from_peer != to_peer
                }
                None => false,
            };
            if !authorized {
                send_msg_to_writer(
                    writer,
                    &SignalingMessage::Error {
                        code: "unauthorized".into(),
                        message: "Relay rejected: sender is not authenticated for this session/peer"
                            .into(),
                    },
                );
                return;
            }

            let target_writer = {
                let st = lock_state(state);
                let tw = st
                    .rooms
                    .get(session_id)
                    .and_then(|r| {
                        if !r.peers.contains_key(from_peer) {
                            return None;
                        }
                        r.peers.get(to_peer)
                    })
                    .and_then(|p| p.writer.as_ref().map(Arc::clone));
                if tw.is_some() {
                    st.total_messages_relayed.fetch_add(1, Ordering::Relaxed);
                }
                tw
            };
            if let Some(tw) = target_writer {
                send_msg_to_writer(&tw, &msg);
            } else {
                send_msg_to_writer(
                    writer,
                    &SignalingMessage::Error {
                        code: "peer_unavailable".into(),
                        message: "Target peer is not connected".into(),
                    },
                );
            }
        }
        SignalingMessage::TerminateSession {
            session_id,
            peer_id,
            peer_token,
        } => {
            let outcome: Result<Vec<Arc<Mutex<TcpStream>>>, SignalingMessage> = {
                let mut st = lock_state(state);
                let authorized = st
                    .rooms
                    .get(&session_id)
                    .and_then(|r| {
                        if r.host_peer_id != peer_id {
                            return None;
                        }
                        r.peers.get(&peer_id).map(|p| {
                            b2b_network_engine::crypto::constant_time_eq(
                                p.token.as_bytes(),
                                peer_token.as_bytes(),
                            )
                        })
                    })
                    .unwrap_or(false);
                if !authorized {
                    Err(SignalingMessage::Error {
                        code: "unauthorized".into(),
                        message: "Only the session host can terminate the session".into(),
                    })
                } else {
                    let mut notify = Vec::new();
                    if let Some(room) = st.rooms.remove(&session_id) {
                        st.rooms_by_code.remove(&room.room_code);
                        for p in room.peers.values() {
                            if let Some(ref w) = p.writer {
                                notify.push(Arc::clone(w));
                            }
                        }
                    }
                    Ok(notify)
                }
            };
            match outcome {
                Ok(notify) => {
                    let term = SignalingMessage::SessionTerminated {
                        session_id,
                        reason: "terminated_by_host".into(),
                    };
                    for w in notify {
                        send_msg_to_writer(&w, &term);
                    }
                }
                Err(err_msg) => send_msg_to_writer(writer, &err_msg),
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use b2b_session_manager::SignalingClient;

    #[test]
    fn signaling_server_creates_joins_relays_sdp_and_serves_healthz() {
        let mut cfg = SignalingServerConfig::default();
        cfg.bind_addr = "127.0.0.1:0".parse().unwrap();
        cfg.turn_urls = vec!["turn:turn.example.org:3478".into()];
        cfg.coturn_auth_secret = Some("test-coturn-secret".into());

        let mut server = SignalingServerHandle::start(cfg).unwrap();
        let url = server.ws_url();

        // Verify /healthz endpoint
        let mut http = TcpStream::connect(server.local_addr()).unwrap();
        http.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut resp = String::new();
        http.read_to_string(&mut resp).unwrap();
        assert!(resp.contains("200 OK") && resp.contains("\"status\":\"ok\""));

        // DJ 1 creates session
        let mut dj1 = SignalingClient::connect(&url).unwrap();
        let s1 = dj1.create_session("DJ Stockholm").unwrap();
        assert_eq!(s1.room_code.len(), 9); // XXXX-XXXX
        assert_eq!(s1.ice_servers.len(), 2); // STUN + TURN with ephemeral HMAC creds
        assert!(s1.ice_servers[1].credential.is_some());

        // DJ 2 joins via invite URL
        let mut dj2 = SignalingClient::connect(&url).unwrap();
        let s2 = dj2.join_session(&s1.invite_url, "DJ Berlin").unwrap();
        assert_eq!(s2.session_id, s1.session_id);
        assert_eq!(s2.participants.len(), 2);

        // DJ 1 receives PeerJoined notification
        let joined_ev = dj1.recv().unwrap();
        assert!(matches!(joined_ev, SignalingMessage::PeerJoined { .. }));

        // Relay SDP Offer DJ 1 -> DJ 2
        dj1.send(&SignalingMessage::SdpOffer {
            session_id: s1.session_id.clone(),
            from_peer: s1.local_peer_id.clone(),
            to_peer: s2.local_peer_id.clone(),
            sdp: "v=0\r\n".into(),
            ice_restart: false,
        })
        .unwrap();
        let relayed = dj2.recv().unwrap();
        assert!(matches!(relayed, SignalingMessage::SdpOffer { .. }));

        dj1.close();
        dj2.close();
        server.stop();
    }

    #[test]
    fn signaling_rejects_unauthenticated_and_spoofed_sdp_relay_c5() {
        let mut cfg = SignalingServerConfig::default();
        cfg.bind_addr = "127.0.0.1:0".parse().unwrap();
        let mut server = SignalingServerHandle::start(cfg).unwrap();
        let url = server.ws_url();

        let mut dj1 = SignalingClient::connect(&url).unwrap();
        let s1 = dj1.create_session("DJ Host").unwrap();
        let mut dj2 = SignalingClient::connect(&url).unwrap();
        let s2 = dj2.join_session(&s1.room_code, "DJ Guest").unwrap();
        let _ = dj1.recv().unwrap(); // PeerJoined

        // Unauthenticated third client tries to inject forged SDP Offer into active room!
        let mut attacker = SignalingClient::connect(&url).unwrap();
        attacker
            .send(&SignalingMessage::SdpOffer {
                session_id: s1.session_id.clone(),
                from_peer: s1.local_peer_id.clone(),
                to_peer: s2.local_peer_id.clone(),
                sdp: "v=0\r\na=fingerprint:sha-256 EVIL\r\n".into(),
                ice_restart: false,
            })
            .unwrap();
        let err = attacker.recv().unwrap();
        assert!(
            matches!(err, SignalingMessage::Error { ref code, .. } if code == "unauthorized"),
            "expected unauthorized error for spoofed relay, got {:?}",
            err
        );

        // DJ 2 tries to spoof from_peer == DJ 1 -> MUST be rejected!
        dj2.send(&SignalingMessage::SdpAnswer {
            session_id: s2.session_id.clone(),
            from_peer: s1.local_peer_id.clone(),
            to_peer: s1.local_peer_id.clone(),
            sdp: "v=0\r\n".into(),
        })
        .unwrap();
        let err2 = dj2.recv().unwrap();
        assert!(
            matches!(err2, SignalingMessage::Error { ref code, .. } if code == "unauthorized"),
            "expected unauthorized error for spoofed from_peer, got {:?}",
            err2
        );

        // Verify DJ 2 did NOT receive attacker's forged SDP Offer
        dj2.set_read_timeout(Some(Duration::from_millis(120)))
            .unwrap();
        assert_eq!(dj2.recv_poll().unwrap(), None);

        attacker.close();
        dj1.close();
        dj2.close();
        server.stop();
    }

    #[test]
    fn signaling_reconnect_race_does_not_clobber_new_writer_and_trusted_proxy_xff_works() {
        // Test right-to-left trusted proxy XFF extraction
        let matchers: Vec<ProxyMatcher> = ["127.0.0.1", "172.16.0.0/12"]
            .iter()
            .filter_map(|s| ProxyMatcher::parse(s))
            .collect();
        let headers = "GET /ws HTTP/1.1\r\nX-Forwarded-For: 1.2.3.4, 203.0.113.9, 172.18.0.2\r\n\r\n";
        let resolved = resolve_client_ip("127.0.0.1".parse().unwrap(), headers, &matchers);
        assert_eq!(resolved, "203.0.113.9".parse::<IpAddr>().unwrap());
        // Untrusted peer MUST ignore spoofed XFF
        let untrusted =
            resolve_client_ip("198.51.100.7".parse().unwrap(), headers, &matchers);
        assert_eq!(untrusted, "198.51.100.7".parse::<IpAddr>().unwrap());

        // Test reconnect race: peer reconnects on a new socket BEFORE old socket closes
        let mut cfg = SignalingServerConfig::default();
        cfg.bind_addr = "127.0.0.1:0".parse().unwrap();
        let mut server = SignalingServerHandle::start(cfg).unwrap();
        let url = server.ws_url();

        let mut dj1_old = SignalingClient::connect(&url).unwrap();
        let s1 = dj1_old.create_session("DJ Host").unwrap();
        let mut dj2 = SignalingClient::connect(&url).unwrap();
        let s2 = dj2.join_session(&s1.room_code, "DJ Guest").unwrap();
        let _ = dj1_old.recv().unwrap();

        // DJ 1 reconnects on new socket BEFORE closing dj1_old
        let mut dj1_new = SignalingClient::connect(&url).unwrap();
        dj1_new
            .send(&SignalingMessage::ReconnectSession {
                session_id: s1.session_id.clone(),
                peer_id: s1.local_peer_id.clone(),
                peer_token: s1.local_peer_token.clone(),
            })
            .unwrap();
        assert!(matches!(
            dj1_new.recv().unwrap(),
            SignalingMessage::SessionJoined { .. }
        ));

        // Now close stale dj1_old socket and give server time to clean it up
        dj1_old.close();
        drop(dj1_old);
        thread::sleep(Duration::from_millis(80));

        // DJ 2 relays SDP Answer -> MUST still reach dj1_new (old disconnect did NOT clobber writer!)
        dj2.send(&SignalingMessage::SdpAnswer {
            session_id: s2.session_id.clone(),
            from_peer: s2.local_peer_id.clone(),
            to_peer: s1.local_peer_id.clone(),
            sdp: "v=0\r\n".into(),
        })
        .unwrap();
        assert!(matches!(
            dj1_new.recv().unwrap(),
            SignalingMessage::SdpAnswer { .. }
        ));

        dj1_new.close();
        dj2.close();
        server.stop();
    }
}
