// SPDX-License-Identifier: GPL-3.0-or-later
//! Self-hostable, account-free RFC 6455 WebSocket signaling server for B2B Connect.
//!
//! Features:
//! - Ephemeral in-memory room registry with configurable TTL expiration
//! - CSPRNG room codes (`XXXX-XXXX`) and 256-bit per-participant bearer tokens
//! - Per-IP token-bucket rate limiting and strict 64 KiB payload caps
//! - Time-limited `coturn` REST HMAC-SHA1 credential minting
//! - `/healthz` JSON health endpoint and `/metrics` Prometheus exposition endpoint

use b2b_network_engine::{mint_coturn_credentials, random_bytes, random_hex};
use b2b_session_manager::ws::{
    compute_ws_accept_key, read_ws_frame, write_ws_frame, WsFrame, OP_CLOSE, OP_PONG, OP_TEXT,
};
use b2b_session_protocol::{
    format_room_code_from_random_bytes, normalize_and_validate_room_code, validate_dj_name,
    IceServerConfig, ParticipantInfo, SignalingMessage,
};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct SignalingServerConfig {
    pub bind_addr: SocketAddr,
    pub public_invite_base: String,
    pub session_ttl_secs: u64,
    pub max_active_rooms: usize,
    pub rate_limit_burst: f64,
    pub rate_limit_per_sec: f64,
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
            rate_limit_burst: 30.0,
            rate_limit_per_sec: 10.0,
            stun_urls: vec!["stun:stun.l.google.com:19302".into()],
            turn_urls: Vec::new(),
            coturn_auth_secret: None,
            turn_credential_ttl_secs: 7200,
        }
    }
}

struct TokenBucket {
    tokens: f64,
    last_refill: Instant,
}

struct PeerSlot {
    info: ParticipantInfo,
    token: String,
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
    rooms_by_code: HashMap<String, String>, // room_code -> session_id
    rooms: HashMap<String, Room>,           // session_id -> Room
    rate_limits: HashMap<IpAddr, TokenBucket>,
    total_sessions_created: AtomicU64,
    total_rate_limited: AtomicU64,
    total_messages_relayed: AtomicU64,
}

impl ServerState {
    fn new(config: SignalingServerConfig) -> Self {
        Self {
            config,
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
                let creds = mint_coturn_credentials(
                    secret,
                    session_id,
                    self.config.turn_credential_ttl_secs,
                );
                servers.push(IceServerConfig {
                    urls: self.config.turn_urls.clone(),
                    username: Some(creds.username),
                    credential: Some(creds.credential),
                    expires_at_unix: Some(creds.expires_at_unix),
                });
            }
        }
        servers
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
        let state = Arc::new(Mutex::new(ServerState::new(config)));

        let thread = thread::Builder::new()
            .name("b2b-signaling-accept".into())
            .spawn(move || {
                while !stop_clone.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, peer_addr)) => {
                            let st = Arc::clone(&state);
                            let stop_c = Arc::clone(&stop_clone);
                            let _ = thread::Builder::new()
                                .name("b2b-signaling-conn".into())
                                .spawn(move || {
                                    handle_connection(stream, peer_addr, st, stop_c);
                                });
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
    if let Ok(mut s) = writer.lock() {
        let _ = write_ws_frame(&mut *s, OP_TEXT, text.as_bytes(), false);
    }
}

fn handle_connection(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    state: Arc<Mutex<ServerState>>,
    stop_flag: Arc<AtomicBool>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    // Read HTTP request header
    let mut header_buf = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    while header_buf.len() < 8192 {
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
    let Ok(req) = String::from_utf8(header_buf) else {
        return;
    };
    let first_line = req.lines().next().unwrap_or("");
    let path = first_line.split_whitespace().nth(1).unwrap_or("/");

    // HTTP observability endpoints (/healthz, /metrics)
    if path == "/healthz" {
        let (rooms, peers) = if let Ok(st) = state.lock() {
            let r = st.rooms.len();
            let p: usize = st.rooms.values().map(|rm| rm.peers.len()).sum();
            (r, p)
        } else {
            (0, 0)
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
        let body = if let Ok(st) = state.lock() {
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
        } else {
            String::new()
        };
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain; version=0.0.4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(resp.as_bytes());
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

    let mut bound_session: Option<(String, String)> = None; // (session_id, peer_id)

    while !stop_flag.load(Ordering::Relaxed) {
        match read_ws_frame(&mut stream, true) {
            Ok(WsFrame::Text(txt)) => {
                let allowed = state
                    .lock()
                    .map(|mut st| st.allow_request(peer_addr.ip()))
                    .unwrap_or(false);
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

                process_client_message(msg, &state, &writer, &mut bound_session);
            }
            Ok(WsFrame::Ping(data)) => {
                if let Ok(mut s) = writer.lock() {
                    let _ = write_ws_frame(&mut *s, OP_PONG, &data, false);
                }
            }
            Ok(WsFrame::Pong(_)) => {}
            Ok(WsFrame::Close) => break,
            Err(e) if e.0.contains("timed out") || e.0.contains("WouldBlock") || e.0.contains("Resource temporarily unavailable") => {
                continue;
            }
            Err(_) => break,
        }
    }

    // Cleanup peer disconnect while keeping room alive briefly for reconnect
    if let Some((sid, pid)) = bound_session {
        let mut notify: Vec<Arc<Mutex<TcpStream>>> = Vec::new();
        if let Ok(mut st) = state.lock() {
            if let Some(room) = st.rooms.get_mut(&sid) {
                if let Some(slot) = room.peers.get_mut(&pid) {
                    slot.info.connected = false;
                    slot.writer = None;
                }
                for (other_id, other) in &room.peers {
                    if other_id != &pid {
                        if let Some(ref w) = other.writer {
                            notify.push(Arc::clone(w));
                        }
                    }
                }
            }
        }
        let left = SignalingMessage::PeerLeft {
            peer_id: pid,
            reason: "disconnected".into(),
        };
        for w in notify {
            send_msg_to_writer(&w, &left);
        }
    }
    if let Ok(mut s) = writer.lock() {
        let _ = write_ws_frame(&mut *s, OP_CLOSE, &[], false);
    };
}

fn process_client_message(
    msg: SignalingMessage,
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
            let mut st = state.lock().unwrap();
            st.reap_expired_rooms();
            if st.rooms.len() >= st.config.max_active_rooms {
                send_msg_to_writer(
                    writer,
                    &SignalingMessage::Error {
                        code: "capacity_exceeded".into(),
                        message: "Server room capacity reached".into(),
                    },
                );
                return;
            }
            let Ok(session_id) = random_hex(16) else { return };
            let Ok(peer_id) = random_hex(8) else { return };
            let Ok(peer_token) = random_hex(32) else { return };
            let mut code_bytes = [0u8; 8];
            if random_bytes(&mut code_bytes).is_err() {
                return;
            }
            let room_code = format_room_code_from_random_bytes(&code_bytes);
            let expires_at_unix = ServerState::now_unix() + st.config.session_ttl_secs;
            let invite_url = format!("{}/{}", st.config.public_invite_base, room_code);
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
                    writer: Some(Arc::clone(writer)),
                },
            );
            st.rooms_by_code.insert(room_code.clone(), session_id.clone());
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
            drop(st);

            *bound_session = Some((session_id.clone(), peer_id.clone()));
            send_msg_to_writer(
                writer,
                &SignalingMessage::SessionCreated {
                    session_id,
                    room_code,
                    invite_url,
                    peer_id,
                    peer_token,
                    expires_at_unix,
                    ice_servers,
                },
            );
        }
        SignalingMessage::JoinSession { room_code, dj_name } => {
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

            let mut st = state.lock().unwrap();
            st.reap_expired_rooms();
            let Some(session_id) = st.rooms_by_code.get(&norm_code).cloned() else {
                send_msg_to_writer(
                    writer,
                    &SignalingMessage::Error {
                        code: "room_not_found".into(),
                        message: "Session not found or has expired".into(),
                    },
                );
                return;
            };
            let ice_servers = st.build_ice_servers(&session_id);
            let Some(room) = st.rooms.get_mut(&session_id) else {
                return;
            };
            if room.peers.len() >= room.max_participants {
                send_msg_to_writer(
                    writer,
                    &SignalingMessage::Error {
                        code: "room_full".into(),
                        message: "Session already has maximum participants".into(),
                    },
                );
                return;
            }
            let Ok(peer_id) = random_hex(8) else { return };
            let Ok(peer_token) = random_hex(32) else { return };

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
                    writer: Some(Arc::clone(writer)),
                },
            );
            let participants: Vec<ParticipantInfo> =
                room.peers.values().map(|p| p.info.clone()).collect();
            let host_peer_id = room.host_peer_id.clone();
            let expires_at_unix = room.expires_at_unix;
            drop(st);

            *bound_session = Some((session_id.clone(), peer_id.clone()));
            send_msg_to_writer(
                writer,
                &SignalingMessage::SessionJoined {
                    session_id,
                    room_code: norm_code,
                    peer_id,
                    peer_token,
                    host_peer_id,
                    participants,
                    expires_at_unix,
                    ice_servers,
                },
            );
            let joined_notice = SignalingMessage::PeerJoined {
                participant: new_info,
            };
            for w in existing_writers {
                send_msg_to_writer(&w, &joined_notice);
            }
        }
        SignalingMessage::ReconnectSession {
            session_id,
            peer_id,
            peer_token,
        } => {
            let mut st = state.lock().unwrap();
            st.reap_expired_rooms();
            let ice_servers = st.build_ice_servers(&session_id);
            let Some(room) = st.rooms.get_mut(&session_id) else {
                send_msg_to_writer(
                    writer,
                    &SignalingMessage::Error {
                        code: "room_not_found".into(),
                        message: "Session expired or terminated".into(),
                    },
                );
                return;
            };
            let Some(slot) = room.peers.get_mut(&peer_id) else {
                send_msg_to_writer(
                    writer,
                    &SignalingMessage::Error {
                        code: "unauthorized".into(),
                        message: "Unknown participant".into(),
                    },
                );
                return;
            };
            if !b2b_network_engine::crypto::constant_time_eq(
                slot.token.as_bytes(),
                peer_token.as_bytes(),
            ) {
                send_msg_to_writer(
                    writer,
                    &SignalingMessage::Error {
                        code: "unauthorized".into(),
                        message: "Invalid peer reconnect token".into(),
                    },
                );
                return;
            }
            slot.info.connected = true;
            slot.writer = Some(Arc::clone(writer));
            let room_code = room.room_code.clone();
            let host_peer_id = room.host_peer_id.clone();
            let expires_at_unix = room.expires_at_unix;
            let participants: Vec<ParticipantInfo> =
                room.peers.values().map(|p| p.info.clone()).collect();
            drop(st);

            *bound_session = Some((session_id.clone(), peer_id.clone()));
            send_msg_to_writer(
                writer,
                &SignalingMessage::SessionJoined {
                    session_id,
                    room_code,
                    peer_id,
                    peer_token,
                    host_peer_id,
                    participants,
                    expires_at_unix,
                    ice_servers,
                },
            );
        }
        SignalingMessage::SdpOffer {
            ref session_id,
            ref to_peer,
            ..
        }
        | SignalingMessage::SdpAnswer {
            ref session_id,
            ref to_peer,
            ..
        }
        | SignalingMessage::IceCandidate {
            ref session_id,
            ref to_peer,
            ..
        } => {
            let target_writer = {
                let st = state.lock().unwrap();
                st.total_messages_relayed.fetch_add(1, Ordering::Relaxed);
                st.rooms
                    .get(session_id)
                    .and_then(|r| r.peers.get(to_peer))
                    .and_then(|p| p.writer.as_ref().map(Arc::clone))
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
            let mut notify = Vec::new();
            {
                let mut st = state.lock().unwrap();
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
                    send_msg_to_writer(
                        writer,
                        &SignalingMessage::Error {
                            code: "unauthorized".into(),
                            message: "Only the session host can terminate the session".into(),
                        },
                    );
                    return;
                }
                if let Some(room) = st.rooms.remove(&session_id) {
                    st.rooms_by_code.remove(&room.room_code);
                    for p in room.peers.values() {
                        if let Some(ref w) = p.writer {
                            notify.push(Arc::clone(w));
                        }
                    }
                }
            }
            let term = SignalingMessage::SessionTerminated {
                session_id,
                reason: "terminated_by_host".into(),
            };
            for w in notify {
                send_msg_to_writer(&w, &term);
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

        // DJ 1 receives PeerJoined
        let pj = dj1.recv().unwrap();
        assert!(matches!(pj, SignalingMessage::PeerJoined { .. }));

        // DJ 1 relays SDP Offer to DJ 2
        dj1.send(&SignalingMessage::SdpOffer {
            session_id: s1.session_id.clone(),
            from_peer: s1.local_peer_id.clone(),
            to_peer: s2.local_peer_id.clone(),
            sdp: "v=0\r\na=ice-ufrag:test\r\n".into(),
            ice_restart: false,
        })
        .unwrap();
        let offer = dj2.recv().unwrap();
        assert!(matches!(offer, SignalingMessage::SdpOffer { .. }));

        server.stop();
    }
}
