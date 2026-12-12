//! PPPP/CS2 LAN session, sync UDP + threads (no tokio).
//! Port of aqara_p2p/session.py state machine:
//! LAN-search broadcast :32108 -> adopt dynamic peer -> mirror f1 41 ->
//! f1 43 + f1 44/f1 e0 -> f1 e0 ready -> DRW IOCTLs, keepalive f1 30/e0.

use super::framing::{self, *};
use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("timeout: {0}")]
    Timeout(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("frame: {0}")]
    Frame(#[from] framing::FrameError),
}

pub enum Incoming {
    Drw { channel: u8, seq: u16, payload: Vec<u8> },
    Control { typ: u8 },
    Undecryptable,
}

pub struct Session {
    key: String,
    did_blob: [u8; 20],
    camera_ip: String,
    socket: UdpSocket,
    peer: Option<SocketAddr>,
    lumi_id: u32,
    drw_seq: HashMap<u8, u16>,
    alive: Arc<AtomicBool>,
}

fn subnet_broadcast_24(ip: &str) -> String {
    let parts: Vec<&str> = ip.split('.').collect();
    if parts.len() == 4 {
        format!("{}.{}.{}.255", parts[0], parts[1], parts[2])
    } else {
        "255.255.255.255".into()
    }
}

impl Session {
    pub fn new(key: String, did_blob: [u8; 20], camera_ip: String) -> Result<Self, SessionError> {
        let socket = UdpSocket::bind("0.0.0.0:0")?;
        set_recv_buffer(&socket, 4 * 1024 * 1024);
        socket.set_broadcast(true)?;
        socket.set_read_timeout(Some(Duration::from_millis(300)))?;
        Ok(Self {
            key,
            did_blob,
            camera_ip,
            socket,
            peer: None,
            lumi_id: 1,
            drw_seq: HashMap::new(),
            alive: Arc::new(AtomicBool::new(false)),
        })
    }

    fn send(&self, wire: &[u8], addr: SocketAddr) {
        let _ = self.socket.send_to(wire, addr);
    }

    fn recv_slice(&self) -> Option<(Vec<u8>, SocketAddr)> {
        let mut buf = [0u8; 65536];
        match self.socket.recv_from(&mut buf) {
            Ok((n, addr)) => Some((buf[..n].to_vec(), addr)),
            Err(_) => None,
        }
    }

    pub fn connect(&mut self, timeout: Duration) -> Result<(), SessionError> {
        let deadline = Instant::now() + timeout;
        self.peer = Some(self.discover_peer(deadline)?);
        self.handshake(deadline)?;
        self.start_keepalive();
        Ok(())
    }

    fn discover_peer(&self, deadline: Instant) -> Result<SocketAddr, SessionError> {
        let lan_search = build_control(&self.key, CTRL_LAN_SEARCH, &[]);
        let legacy = build_control(&self.key, CTRL_SEARCH, &self.did_blob);
        let targets: Vec<SocketAddr> = [
            format!("{}:{}", subnet_broadcast_24(&self.camera_ip), LAN_SEARCH_PORT),
            format!("255.255.255.255:{LAN_SEARCH_PORT}"),
            format!("{}:{}", self.camera_ip, LAN_SEARCH_PORT),
        ]
        .iter()
        .filter_map(|s| s.parse().ok())
        .collect();
        let mut next_send = Instant::now();
        loop {
            if Instant::now() >= deadline {
                return Err(SessionError::Timeout("no camera reply to LAN-search".into()));
            }
            if Instant::now() >= next_send {
                for t in &targets {
                    self.send(&lan_search, *t);
                }
                for port in 28151..28158u16 {
                    if let Ok(addr) = format!("{}:{port}", self.camera_ip).parse() {
                        self.send(&legacy, addr);
                    }
                }
                next_send = Instant::now() + Duration::from_millis(300);
            }
            if let Some((wire, addr)) = self.recv_slice() {
                if addr.ip().to_string() != self.camera_ip {
                    continue;
                }
                if parse_control(&self.key, &wire).is_ok() {
                    return Ok(addr);
                }
            }
        }
    }

    fn handshake(&self, deadline: Instant) -> Result<(), SessionError> {
        let peer = self.peer.unwrap();
        let hello = build_control(&self.key, CTRL_SEARCH, &self.did_blob);
        let ack = build_control(&self.key, CTRL_KEEPALIVE, &[]);
        let (mut got_reply, mut got_confirm, mut cam_ready) = (false, false, false);
        let mut next_hello = Instant::now();
        loop {
            if Instant::now() >= deadline {
                return Err(SessionError::Timeout(format!(
                    "session never ready (reply={got_reply}, confirm={got_confirm})"
                )));
            }
            if Instant::now() >= next_hello {
                self.send(&hello, peer);
                next_hello = Instant::now() + Duration::from_millis(300);
            }
            if let Some((wire, _)) = self.recv_slice() {
                if let Ok((typ, payload)) = parse_control(&self.key, &wire) {
                    match typ {
                        CTRL_SEARCH => {
                            if payload == self.did_blob {
                                self.send(&hello, peer);
                            } else {
                                self.send(&ack, peer);
                            }
                        }
                        CTRL_REPLY => got_reply = true,
                        CTRL_CONFIRM | CTRL_CONFIRM_ALT => got_confirm = true,
                        CTRL_READY => cam_ready = true,
                        _ => {}
                    }
                }
            }
            if got_reply && (got_confirm || cam_ready) {
                self.send(&build_control(&self.key, CTRL_READY, &[]), peer);
                if cam_ready {
                    return Ok(());
                }
                // await f1 e0 reply
                loop {
                    if Instant::now() >= deadline {
                        return Err(SessionError::Timeout("no f1 e0 reply".into()));
                    }
                    if let Some((wire, _)) = self.recv_slice() {
                        if let Ok((CTRL_READY, _)) = parse_control(&self.key, &wire) {
                            return Ok(());
                        }
                    }
                }
            }
        }
    }

    fn start_keepalive(&self) {
        self.alive.store(true, Ordering::SeqCst);
        let (socket, key, peer, alive) = (
            self.socket.try_clone().unwrap(),
            self.key.clone(),
            self.peer.unwrap(),
            self.alive.clone(),
        );
        std::thread::spawn(move || {
            let ka = build_control(&key, CTRL_KEEPALIVE, &[]);
            let alive_pkt = build_control(&key, CTRL_READY, &[]);
            let mut tick = 0u64;
            while alive.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_secs(1));
                tick += 1;
                let _ = socket.send_to(&ka, peer);
                if tick % 2 == 0 {
                    let _ = socket.send_to(&alive_pkt, peer);
                }
            }
        });
    }

    pub fn send_ioctl(&mut self, iotype: u32, body: Option<&serde_json::Value>, channel: u8) -> Result<u32, SessionError> {
        let peer = self.peer.ok_or_else(|| SessionError::Timeout("send before connect".into()))?;
        let id = self.lumi_id;
        self.lumi_id += 1;
        let seq = *self.drw_seq.get(&channel).unwrap_or(&0);
        self.drw_seq.insert(channel, seq.wrapping_add(1));
        let bytes = super::ioctl::build(iotype, body, id);
        let wire = build_ioctl_packet(&self.key, seq, channel, &bytes)?;
        self.send(&wire, peer);
        Ok(id)
    }

    /// Send a pre-built IOCTL (AUTH) on channel 0.
    pub fn send_raw_ioctl(&mut self, ioctl_bytes: &[u8], channel: u8) -> Result<(), SessionError> {
        let peer = self.peer.ok_or_else(|| SessionError::Timeout("send before connect".into()))?;
        let seq = *self.drw_seq.get(&channel).unwrap_or(&0);
        self.drw_seq.insert(channel, seq.wrapping_add(1));
        self.lumi_id += 1;
        let wire = build_ioctl_packet(&self.key, seq, channel, ioctl_bytes)?;
        self.send(&wire, peer);
        Ok(())
    }

    pub fn process_incoming(&self, wire: &[u8]) -> Incoming {
        process_incoming(&self.key, self.peer, &self.socket, wire)
    }

    pub fn recv(&self) -> Option<Incoming> {
        self.recv_slice().map(|(wire, _)| self.process_incoming(&wire))
    }

    /// Dedicated receiver thread (M-044): socket reads + DRW ACKs run
    /// independently of H.264 decoding. Previously one thread received
    /// AND decoded 1080p; while it was busy decoding, the Windows UDP
    /// receive buffer overflowed in bursts and datagrams were lost —
    /// the root of the frame-loss cascade. Mirrors the Python build,
    /// where asyncio queues datagrams independently of decoding.
    pub fn spawn_receiver(&self) -> std::sync::mpsc::Receiver<Incoming> {
        // Bounded (M-055): if decoding ever stalls, datagrams are
        // dropped (reorder gap flush + keyframe request recover)
        // instead of queueing without limit in RAM.
        let (tx, rx) = std::sync::mpsc::sync_channel(8192);
        let socket = self.socket.try_clone().expect("clone UDP socket");
        let key = self.key.clone();
        let peer = self.peer;
        let alive = self.alive.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 65536];
            while alive.load(Ordering::SeqCst) {
                match socket.recv_from(&mut buf) {
                    Ok((n, _)) => {
                        let incoming = process_incoming(&key, peer, &socket, &buf[..n]);
                        match tx.try_send(incoming) {
                            Ok(()) => {}
                            // Full: drop, stay live and bounded.
                            Err(std::sync::mpsc::TrySendError::Full(_)) => {}
                            Err(std::sync::mpsc::TrySendError::Disconnected(_)) => break,
                        }
                    }
                    Err(_) => continue, // read timeout tick
                }
            }
        });
        rx
    }

    pub fn close(&self) {
        self.alive.store(false, Ordering::SeqCst);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

fn process_incoming(key: &str, peer: Option<SocketAddr>, socket: &UdpSocket, wire: &[u8]) -> Incoming {
    let inner = super::cs2::decrypt(key, wire);
    if inner.len() >= 2 && inner[0] == MAGIC && inner[1] == DRW_INNER_TYPE {
        return match unwrap_ioctl(&inner) {
            Ok((channel, seq, payload)) => {
                if let Some(peer) = peer {
                    let _ = socket.send_to(&build_drw_ack(key, channel, &[seq]), peer);
                }
                Incoming::Drw { channel, seq, payload: payload.to_vec() }
            }
            Err(_) => Incoming::Undecryptable,
        };
    }
    if inner.len() >= 2 && inner[0] == MAGIC {
        if inner[1] == CTRL_READY {
            if let Some(peer) = peer {
                let _ = socket.send_to(&build_control(key, CTRL_ALIVE_ACK, &[]), peer);
            }
        }
        return Incoming::Control { typ: inner[1] };
    }
    Incoming::Undecryptable
}

/// Enlarge the UDP receive buffer (Windows default is tiny and drops
/// burst datagrams while the app decodes). Best effort.
#[cfg(windows)]
fn set_recv_buffer(socket: &UdpSocket, bytes: i32) {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{setsockopt, SOL_SOCKET, SO_RCVBUF};
    unsafe {
        setsockopt(
            socket.as_raw_socket() as usize,
            SOL_SOCKET,
            SO_RCVBUF,
            &bytes as *const i32 as *const u8,
            std::mem::size_of::<i32>() as i32,
        );
    }
}

#[cfg(not(windows))]
fn set_recv_buffer(_socket: &UdpSocket, _bytes: i32) {}
