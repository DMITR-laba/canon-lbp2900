use crate::jobs::{JobQueueManager, PrintJobDto, PrintJobStatus};
use crate::raster::cm1g::{encode_cm1g_pages, is_cm1g_signature};
use crate::raster::UniversalDocumentRenderer;
use capt_core::{
    machine_name, BridgeConfig, BridgeConfigStore, BridgeRole, PairedClientRecord, PairedServerConfig,
    PageRangeHelper, PrintProfile, PrinterHealthState,
};
use chrono::{DateTime, Utc};
use rand::Rng;
use reqwest::multipart::{Form, Part};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;
use windows::core::PWSTR;
use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_INCLUDE_PREFIX,
    IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

const VIRTUAL_KEYWORDS: &[&str] = &[
    "vethernet",
    "hyper-v",
    "wsl",
    "virtualbox",
    "vmware",
    "vbox",
    "tap-windows",
    "wintun",
    "wireguard",
    "openvpn",
    "zerotier",
    "radmin",
    "hamachi",
    "loopback",
    "meta",
    "clash",
    "mihomo",
    "nekoray",
    "nekobox",
    "sing-box",
    "tun",
    "vpn",
];

#[derive(Debug, Clone)]
pub struct HostNetworkSnapshot {
    pub primary_mac: String,
    pub all_macs: Vec<String>,
    pub primary_ip: Option<Ipv4Addr>,
    pub tailscale_ip: Option<Ipv4Addr>,
    pub directed_broadcasts: Vec<Ipv4Addr>,
    pub local_ips: Vec<Ipv4Addr>,
}

pub fn is_tailscale_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (64..=127).contains(&o[1])
}

pub fn build_server_base_url(host_or_url: &str, port: u16) -> String {
    let trimmed = host_or_url.trim().trim_end_matches('/');
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}:{port}")
    }
}

fn pwstr_to_string(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { p.to_string().unwrap_or_default() }
}

pub fn format_mac(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 6 {
        return None;
    }
    let slice = &bytes[..6];
    if slice.iter().all(|&b| b == 0) {
        return None;
    }
    Some(format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5]
    ))
}

pub fn parse_mac_bytes(mac: &str) -> Option<[u8; 6]> {
    let hex: String = mac.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() != 12 {
        return None;
    }
    let mut out = [0u8; 6];
    for i in 0..6 {
        out[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    if out == [0; 6] {
        return None;
    }
    Some(out)
}

fn is_link_local_or_bench(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    if o[0] == 169 && o[1] == 254 {
        return true;
    }
    if o[0] == 198 && (o[1] == 18 || o[1] == 19) {
        return true;
    }
    ip.is_loopback() || ip.is_unspecified()
}

pub fn get_host_network_snapshot() -> HostNetworkSnapshot {
    #[derive(Clone)]
    struct Cand {
        mac: String,
        ip: Ipv4Addr,
        broadcast: Ipv4Addr,
        has_gateway: bool,
        priority: i32,
    }

    let mut cands: Vec<Cand> = Vec::new();
    let mut all_macs_set: BTreeSet<String> = BTreeSet::new();
    let mut broadcasts_set: BTreeSet<Ipv4Addr> = BTreeSet::new();
    let mut local_ips_set: BTreeSet<Ipv4Addr> = BTreeSet::new();
    let mut tailscale_ip: Option<Ipv4Addr> = None;

    unsafe {
        let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_INCLUDE_PREFIX;
        let mut buf_len: u32 = 32_768;
        let mut buf: Vec<u8> = vec![0u8; buf_len as usize];
        let mut ret = GetAdaptersAddresses(
            AF_INET.0 as u32,
            flags,
            None,
            Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut buf_len,
        );
        if ret == ERROR_BUFFER_OVERFLOW.0 {
            buf.resize(buf_len as usize, 0);
            ret = GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut buf_len,
            );
        }
        if ret == NO_ERROR.0 && !buf.is_empty() {
            let mut ptr = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
            while !ptr.is_null() {
                let a = &*ptr;
                let if_type = a.IfType;
                let desc = format!(
                    "{} {}",
                    pwstr_to_string(a.Description),
                    pwstr_to_string(a.FriendlyName)
                )
                .to_ascii_lowercase();
                let is_virtual = VIRTUAL_KEYWORDS.iter().any(|k| desc.contains(k));
                let is_tailscale_if = desc.contains("tailscale");

                if a.OperStatus == IfOperStatusUp && if_type != 24 {
                    if if_type != 131 && !is_virtual {
                        let mac_len = (a.PhysicalAddressLength as usize).min(a.PhysicalAddress.len());
                        let mac = format_mac(&a.PhysicalAddress[..mac_len]);
                        if let Some(ref m) = mac {
                            all_macs_set.insert(m.clone());
                        }

                        let has_gateway = !a.FirstGatewayAddress.is_null();
                        let priority = match if_type {
                            6 => 2,  // Ethernet
                            71 => 1, // Wi-Fi
                            _ => 0,
                        };

                        let mut u = a.FirstUnicastAddress;
                        while !u.is_null() {
                            let ua = &*u;
                            let sa = ua.Address.lpSockaddr;
                            if !sa.is_null() && (*sa).sa_family == AF_INET {
                                let sin = &*(sa as *const SOCKADDR_IN);
                                let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.S_un.S_addr));
                                if !is_link_local_or_bench(ip) {
                                    local_ips_set.insert(ip);
                                    if is_tailscale_ipv4(ip) || is_tailscale_if {
                                        if is_tailscale_ipv4(ip) && tailscale_ip.is_none() {
                                            tailscale_ip = Some(ip);
                                        }
                                    } else {
                                        let prefix = ua.OnLinkPrefixLength.min(32);
                                        let mask: u32 = if prefix == 0 {
                                            0
                                        } else {
                                            !0u32 << (32 - prefix)
                                        };
                                        let ip_u32 = u32::from(ip);
                                        let bcast = Ipv4Addr::from(ip_u32 | !mask);
                                        broadcasts_set.insert(bcast);
                                        if let Some(ref m) = mac {
                                            cands.push(Cand {
                                                mac: m.clone(),
                                                ip,
                                                broadcast: bcast,
                                                has_gateway,
                                                priority,
                                            });
                                        }
                                    }
                                }
                            }
                            u = ua.Next;
                        }
                    } else if is_tailscale_if || if_type == 53 || if_type == 131 {
                        let mut u = a.FirstUnicastAddress;
                        while !u.is_null() {
                            let ua = &*u;
                            let sa = ua.Address.lpSockaddr;
                            if !sa.is_null() && (*sa).sa_family == AF_INET {
                                let sin = &*(sa as *const SOCKADDR_IN);
                                let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.S_un.S_addr));
                                if is_tailscale_ipv4(ip) {
                                    local_ips_set.insert(ip);
                                    if tailscale_ip.is_none() {
                                        tailscale_ip = Some(ip);
                                    }
                                }
                            }
                            u = ua.Next;
                        }
                    }
                }
                ptr = a.Next;
            }
        }
    }

    cands.sort_by(|x, y| {
        y.has_gateway
            .cmp(&x.has_gateway)
            .then_with(|| y.priority.cmp(&x.priority))
            .then_with(|| y.broadcast.cmp(&x.broadcast))
    });

    let primary = cands.first();
    HostNetworkSnapshot {
        primary_mac: primary.map(|c| c.mac.clone()).unwrap_or_default(),
        all_macs: all_macs_set.into_iter().collect(),
        primary_ip: primary.map(|c| c.ip),
        tailscale_ip,
        directed_broadcasts: broadcasts_set.into_iter().collect(),
        local_ips: local_ips_set.into_iter().collect(),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivePinInfo {
    pub pin: String,
    pub expires_at_utc: DateTime<Utc>,
    pub ttl_seconds: i64,
}

struct PinState {
    pin: Option<String>,
    expires_at: Option<DateTime<Utc>>,
    recent_pins: Vec<(String, DateTime<Utc>)>,
    failed_attempts: i32,
}

pub struct PairingManager {
    config_store: Arc<BridgeConfigStore>,
    pin_state: Mutex<PinState>,
}

impl PairingManager {
    pub fn new(config_store: Arc<BridgeConfigStore>) -> Arc<Self> {
        Arc::new(Self {
            config_store,
            pin_state: Mutex::new(PinState {
                pin: None,
                expires_at: None,
                recent_pins: Vec::new(),
                failed_attempts: 0,
            }),
        })
    }

    pub fn generate_pin(&self) -> ActivePinInfo {
        let num: u32 = rand::thread_rng().gen_range(100_000..1_000_000);
        let pin = format!("{num:06}");
        let now = Utc::now();
        let exp = now + chrono::Duration::seconds(900);
        let mut s = self.pin_state.lock().unwrap();
        s.recent_pins.retain(|(_, e)| *e > now);
        s.recent_pins.push((pin.clone(), exp));
        if s.recent_pins.len() > 3 {
            let drain_n = s.recent_pins.len() - 3;
            s.recent_pins.drain(0..drain_n);
        }
        s.pin = Some(pin.clone());
        s.expires_at = Some(exp);
        s.failed_attempts = 0;
        ActivePinInfo {
            pin,
            expires_at_utc: exp,
            ttl_seconds: 900,
        }
    }

    pub fn get_active_pin(&self) -> Option<ActivePinInfo> {
        let mut s = self.pin_state.lock().unwrap();
        let now = Utc::now();
        s.recent_pins.retain(|(_, e)| *e > now);
        let (Some(pin), Some(exp)) = (s.pin.clone(), s.expires_at) else {
            return None;
        };
        let ttl = (exp - now).num_seconds();
        if ttl <= 0 {
            s.pin = None;
            s.expires_at = None;
            return None;
        }
        Some(ActivePinInfo {
            pin,
            expires_at_utc: exp,
            ttl_seconds: ttl,
        })
    }

    pub fn try_pair(
        &self,
        pin: &str,
        client_id: Option<&str>,
        client_name: Option<&str>,
    ) -> Result<String, String> {
        let mut s = self.pin_state.lock().unwrap();
        let now = Utc::now();
        s.recent_pins.retain(|(_, e)| *e > now);
        if s.pin.is_none() && s.recent_pins.is_empty() {
            return Err("PIN не сгенерирован или истёк. Нажмите «Обновить QR и PIN» на сервере.".to_string());
        }
        let entered = pin.trim();
        let matched_recent = s.recent_pins.iter().any(|(p, e)| p == entered && *e > now);
        let matched_active = match (s.pin.as_deref(), s.expires_at) {
            (Some(active), Some(exp)) if exp > now => active == entered,
            _ => false,
        };
        if !matched_recent && !matched_active {
            s.failed_attempts += 1;
            if s.failed_attempts >= 5 {
                s.pin = None;
                s.expires_at = None;
                s.recent_pins.clear();
                return Err("Превышено число попыток ввода PIN. Сгенерируйте новый PIN.".to_string());
            }
            return Err("Неверный PIN-код.".to_string());
        }
        s.recent_pins.retain(|(p, _)| p != entered);
        if s.pin.as_deref() == Some(entered) {
            s.pin = None;
            s.expires_at = None;
        }
        s.failed_attempts = 0;
        drop(s);

        let mut token_bytes = [0u8; 32];
        rand::thread_rng().fill(&mut token_bytes);
        let raw_token: String = token_bytes.iter().map(|b| format!("{b:02x}")).collect();
        let hash = sha256_hex(&raw_token);

        let cid = client_id
            .filter(|x| !x.trim().is_empty())
            .map(|x| x.trim().to_string())
            .unwrap_or_else(|| format!("client-{}", Uuid::new_v4().simple()));
        let cname = client_name
            .filter(|x| !x.trim().is_empty())
            .map(|x| x.trim().to_string())
            .unwrap_or_else(|| cid.clone());

        self.config_store.update(|cfg| {
            cfg.server.paired_clients.retain(|c| c.client_id != cid);
            cfg.server.paired_clients.push(PairedClientRecord {
                client_id: cid,
                client_name: cname,
                token_hash: hash,
                paired_at_utc: Utc::now(),
            });
        });

        Ok(raw_token)
    }

    pub fn validate_bearer_token(&self, raw_token: &str) -> bool {
        if raw_token.trim().is_empty() {
            return false;
        }
        let hash = sha256_hex(raw_token.trim());
        let cfg = self.config_store.load();
        cfg.server
            .paired_clients
            .iter()
            .any(|c| c.token_hash.eq_ignore_ascii_case(&hash))
    }

    pub fn revoke_client(&self, client_id: &str) -> bool {
        let mut removed = false;
        self.config_store.update(|cfg| {
            let before = cfg.server.paired_clients.len();
            cfg.server.paired_clients.retain(|c| c.client_id != client_id);
            removed = cfg.server.paired_clients.len() != before;
        });
        removed
    }
}

pub fn sha256_hex(s: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(s.as_bytes());
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub struct WakeOnLanService;

impl WakeOnLanService {
    pub fn build_magic_packet(mac: [u8; 6]) -> [u8; 102] {
        let mut pkt = [0xFFu8; 102];
        for i in 0..16 {
            let off = 6 + i * 6;
            pkt[off..off + 6].copy_from_slice(&mac);
        }
        pkt
    }

    pub async fn send_wake_burst(
        macs: Vec<String>,
        extra_broadcasts: Vec<String>,
        burst_count: i32,
    ) {
        let count = burst_count.clamp(1, 10);
        let _ = tokio::task::spawn_blocking(move || {
            let parsed_macs: Vec<[u8; 6]> = macs.iter().filter_map(|m| parse_mac_bytes(m)).collect();
            if parsed_macs.is_empty() {
                return;
            }
            let net = get_host_network_snapshot();
            let mut targets: BTreeSet<Ipv4Addr> = BTreeSet::new();
            targets.insert(Ipv4Addr::BROADCAST);
            for b in net.directed_broadcasts {
                targets.insert(b);
            }
            for s in &extra_broadcasts {
                if let Ok(ip) = s.trim().parse::<Ipv4Addr>() {
                    targets.insert(ip);
                }
            }

            let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
                return;
            };
            let _ = sock.set_broadcast(true);
            for _ in 0..count {
                for mac in &parsed_macs {
                    let pkt = Self::build_magic_packet(*mac);
                    for ip in &targets {
                        for port in [9u16, 7u16] {
                            let _ = sock.send_to(&pkt, SocketAddr::new(IpAddr::V4(*ip), port));
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(80));
            }
        })
        .await;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryRequestPacket {
    pub magic: String,
    #[serde(default)]
    pub nonce: String,
    #[serde(default)]
    pub reply_port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryResponsePacket {
    pub magic: String,
    pub nonce: String,
    pub instance_id: String,
    pub host_name: String,
    pub http_port: u16,
    pub mac_address: String,
    pub all_macs: Vec<String>,
    pub printer_health: String,
    pub status_message: String,
    pub usb_connected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredServerInfo {
    pub instance_id: String,
    pub host_name: String,
    pub ip_address: String,
    pub port: u16,
    pub mac_address: String,
    pub all_macs: Vec<String>,
    pub broadcast_address: String,
    pub printer_health: String,
    pub status_message: String,
    pub usb_connected: bool,
}

pub fn spawn_udp_discovery_service(
    config_store: Arc<BridgeConfigStore>,
    queue: Arc<JobQueueManager>,
    discovery_port: u16,
    http_port: u16,
    shutdown: Arc<AtomicBool>,
) {
    tokio::spawn(async move {
        let sock = match tokio::net::UdpSocket::bind(("0.0.0.0", discovery_port)).await {
            Ok(s) => s,
            Err(_) => return,
        };
        let _ = sock.set_broadcast(true);
        let mut buf = [0u8; 4096];
        while !shutdown.load(Ordering::Relaxed) {
            let recv_res = tokio::time::timeout(
                std::time::Duration::from_millis(1000),
                sock.recv_from(&mut buf),
            )
            .await;
            let Ok(Ok((len, peer))) = recv_res else {
                continue;
            };
            let Ok(req) = serde_json::from_slice::<DiscoveryRequestPacket>(&buf[..len]) else {
                continue;
            };
            if req.magic != "CANON_LBP2900_DISCOVER" {
                continue;
            }
            let cfg = config_store.load();
            if cfg.role != BridgeRole::WifiServer {
                continue;
            }
            let net = get_host_network_snapshot();
            let host = if cfg.server.display_name.trim().is_empty() {
                machine_name()
            } else {
                cfg.server.display_name.clone()
            };
            let resp = DiscoveryResponsePacket {
                magic: "CANON_LBP2900_HERE".to_string(),
                nonce: req.nonce,
                instance_id: cfg.server.instance_id.clone(),
                host_name: host,
                http_port,
                mac_address: if cfg.server.primary_mac.trim().is_empty() {
                    net.primary_mac
                } else {
                    cfg.server.primary_mac
                },
                all_macs: if cfg.server.all_macs.is_empty() {
                    net.all_macs
                } else {
                    cfg.server.all_macs
                },
                printer_health: queue.current_health().to_string(),
                status_message: queue.status_message(),
                usb_connected: queue.is_usb_connected(),
            };
            if let Ok(bytes) = serde_json::to_vec(&resp) {
                let target_port = if req.reply_port > 0 { req.reply_port } else { peer.port() };
                let reply_addr = SocketAddr::new(peer.ip(), target_port);
                let _ = sock.send_to(&bytes, reply_addr).await;
            }
        }
    });
}

pub async fn discover_servers_udp(discovery_port: u16, timeout_ms: u64) -> Vec<DiscoveredServerInfo> {
    let sock = match tokio::net::UdpSocket::bind("0.0.0.0:0").await {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let _ = sock.set_broadcast(true);
    let reply_port = sock.local_addr().map(|a| a.port()).unwrap_or(0);
    let nonce = Uuid::new_v4().simple().to_string();
    let req = DiscoveryRequestPacket {
        magic: "CANON_LBP2900_DISCOVER".to_string(),
        nonce: nonce.clone(),
        reply_port,
    };
    let Ok(payload) = serde_json::to_vec(&req) else {
        return Vec::new();
    };

    let net = get_host_network_snapshot();
    let mut bcasts: BTreeSet<Ipv4Addr> = net.directed_broadcasts.into_iter().collect();
    bcasts.insert(Ipv4Addr::BROADCAST);
    for ip in bcasts {
        let _ = sock
            .send_to(&payload, SocketAddr::new(IpAddr::V4(ip), discovery_port))
            .await;
    }

    let mut found: HashMap<String, DiscoveredServerInfo> = HashMap::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    let mut buf = [0u8; 8192];

    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let rem = deadline - now;
        match tokio::time::timeout(rem, sock.recv_from(&mut buf)).await {
            Ok(Ok((len, peer))) => {
                if let Ok(resp) = serde_json::from_slice::<DiscoveryResponsePacket>(&buf[..len]) {
                    if resp.magic == "CANON_LBP2900_HERE" && resp.nonce == nonce {
                        let ip_str = peer.ip().to_string();
                        let bcast_str = match peer.ip() {
                            IpAddr::V4(v4) => {
                                let o = v4.octets();
                                format!("{}.{}.{}.255", o[0], o[1], o[2])
                            }
                            _ => "255.255.255.255".to_string(),
                        };
                        found.insert(
                            resp.instance_id.clone(),
                            DiscoveredServerInfo {
                                instance_id: resp.instance_id,
                                host_name: resp.host_name,
                                ip_address: ip_str,
                                port: resp.http_port,
                                mac_address: resp.mac_address,
                                all_macs: resp.all_macs,
                                broadcast_address: bcast_str,
                                printer_health: resp.printer_health,
                                status_message: resp.status_message,
                                usb_connected: resp.usb_connected,
                            },
                        );
                    }
                }
            }
            _ => break,
        }
    }

    found.into_values().collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpoolJobMetadata {
    pub spool_id: String,
    pub local_job_id: i32,
    pub job_name: String,
    pub file_name: Option<String>,
    pub content_type: Option<String>,
    pub media: Option<String>,
    pub copies: i32,
    pub page_ranges: Option<String>,
    pub source_host: Option<String>,
    pub profile: Option<PrintProfile>,
    pub created_at_utc: DateTime<Utc>,
}

pub struct OfflineSpoolStore {
    spool_dir: PathBuf,
    gate: AsyncMutex<()>,
}

impl OfflineSpoolStore {
    pub fn new(spool_dir: PathBuf) -> Arc<Self> {
        let _ = fs::create_dir_all(&spool_dir);
        Arc::new(Self {
            spool_dir,
            gate: AsyncMutex::new(()),
        })
    }

    fn bin_path(&self, id: &str) -> PathBuf {
        self.spool_dir.join(format!("{id}.bin"))
    }

    fn json_path(&self, id: &str) -> PathBuf {
        self.spool_dir.join(format!("{id}.json"))
    }

    fn load_all_sync(&self) -> Vec<SpoolJobMetadata> {
        let Ok(rd) = fs::read_dir(&self.spool_dir) else {
            return Vec::new();
        };
        let mut items = Vec::new();
        for ent in rd.flatten() {
            let p = ent.path();
            if p.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Ok(txt) = fs::read_to_string(&p) {
                    if let Ok(m) = serde_json::from_str::<SpoolJobMetadata>(&txt) {
                        items.push(m);
                    }
                }
            }
        }
        items.sort_by_key(|m| m.created_at_utc);
        items
    }

    fn delete_sync(&self, spool_id: &str) {
        let _ = fs::remove_file(self.bin_path(spool_id));
        let _ = fs::remove_file(self.json_path(spool_id));
    }

    pub async fn save(&self, meta: SpoolJobMetadata, payload: &[u8], max_jobs: usize) -> Result<(), String> {
        let _g = self.gate.lock().await;
        let _ = tokio::fs::create_dir_all(&self.spool_dir).await;
        let mut existing = self.load_all_sync();
        let limit = max_jobs.max(1);
        if existing.len() >= limit {
            let drop_n = existing.len() - limit + 1;
            for item in existing.drain(..drop_n) {
                self.delete_sync(&item.spool_id);
            }
        }
        let bin = self.bin_path(&meta.spool_id);
        let jsn = self.json_path(&meta.spool_id);
        let tmp = self.spool_dir.join(format!("{}.json.tmp", meta.spool_id));
        tokio::fs::write(&bin, payload)
            .await
            .map_err(|e| format!("Spool write bin failed: {e}"))?;
        let text = serde_json::to_string_pretty(&meta).map_err(|e| e.to_string())?;
        tokio::fs::write(&tmp, text)
            .await
            .map_err(|e| format!("Spool write json failed: {e}"))?;
        tokio::fs::rename(&tmp, &jsn)
            .await
            .map_err(|e| format!("Spool rename failed: {e}"))?;
        Ok(())
    }

    pub async fn list(&self) -> Vec<SpoolJobMetadata> {
        let _g = self.gate.lock().await;
        self.load_all_sync()
    }

    pub async fn read_payload(&self, spool_id: &str) -> Option<Vec<u8>> {
        tokio::fs::read(self.bin_path(spool_id)).await.ok()
    }

    pub async fn delete(&self, spool_id: &str) {
        let _g = self.gate.lock().await;
        self.delete_sync(spool_id);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemotePingResponse {
    pub ok: bool,
    pub instance_id: String,
    pub host_name: String,
    pub printer_health: String,
    pub status_message: String,
}

#[derive(Debug, Clone)]
pub struct RemoteStatusSnapshot {
    pub server_online: bool,
    pub remote_host_name: String,
    pub remote_ip: String,
    pub remote_health: PrinterHealthState,
    pub remote_status_message: String,
    pub remote_pages_printed_today: i32,
    pub buffered_count: i32,
    pub toner_remaining_percent: i32,
    pub toner_remaining_pages: i32,
    pub toner_physical_pages: i32,
    pub last_checked_utc: DateTime<Utc>,
}

impl Default for RemoteStatusSnapshot {
    fn default() -> Self {
        Self {
            server_online: false,
            remote_host_name: String::new(),
            remote_ip: String::new(),
            remote_health: PrinterHealthState::Disconnected,
            remote_status_message: "Ноутбук не привязан".to_string(),
            remote_pages_printed_today: 0,
            buffered_count: 0,
            toner_remaining_percent: 100,
            toner_remaining_pages: 2000,
            toner_physical_pages: 0,
            last_checked_utc: Utc::now(),
        }
    }
}

pub struct RemotePrintRelayService {
    config_store: Arc<BridgeConfigStore>,
    spool_store: Arc<OfflineSpoolStore>,
    queue: Arc<JobQueueManager>,
    http: reqwest::Client,
    latest_status: Mutex<RemoteStatusSnapshot>,
    local_to_remote: Mutex<HashMap<i32, i32>>,
    flush_lock: AsyncMutex<()>,
    shutdown: Arc<AtomicBool>,
}

impl RemotePrintRelayService {
    pub fn new(
        config_store: Arc<BridgeConfigStore>,
        spool_store: Arc<OfflineSpoolStore>,
        queue: Arc<JobQueueManager>,
        shutdown: Arc<AtomicBool>,
    ) -> Arc<Self> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .expect("reqwest client");
        let svc = Arc::new(Self {
            config_store,
            spool_store,
            queue,
            http,
            latest_status: Mutex::new(RemoteStatusSnapshot::default()),
            local_to_remote: Mutex::new(HashMap::new()),
            flush_lock: AsyncMutex::new(()),
            shutdown,
        });

        let bg = Arc::clone(&svc);
        tokio::spawn(async move {
            bg.background_loop().await;
        });

        svc
    }

    pub fn latest_status(&self) -> RemoteStatusSnapshot {
        self.latest_status.lock().unwrap().clone()
    }

    pub async fn enqueue_remote_print(
        self: &Arc<Self>,
        job_name: String,
        payload: Vec<u8>,
        file_name: Option<String>,
        content_type: Option<String>,
        media: Option<String>,
        copies: i32,
        page_ranges: Option<String>,
        profile_override: Option<PrintProfile>,
    ) -> PrintJobDto {
        let cfg = self.config_store.load();
        let host = machine_name();
        if cfg.client.paired_server.is_none() {
            let id = self.queue.create_pending_job(job_name, copies, page_ranges, Some(host), false, None);
            self.queue.update_job_state(
                id,
                PrintJobStatus::Error,
                "Wi-Fi клиент не привязан к ноутбуку. Выполните привязку во вкладке «Сеть и Wi-Fi».",
                None,
                None,
                None,
            );
            return self.queue.get_job(id).unwrap();
        }

        let spool_id = Uuid::new_v4().simple().to_string();
        let profile = profile_override.unwrap_or_else(|| self.queue.current_profile());
        let local_id = self.queue.create_pending_job(
            job_name.clone(),
            copies,
            page_ranges.clone(),
            Some(host.clone()),
            profile.manual_duplex,
            Some(spool_id.clone()),
        );
        let meta = SpoolJobMetadata {
            spool_id,
            local_job_id: local_id,
            job_name,
            file_name,
            content_type,
            media,
            copies: copies.clamp(1, 99),
            page_ranges,
            source_host: Some(host),
            profile: Some(profile),
            created_at_utc: Utc::now(),
        };
        let _ = self
            .spool_store
            .save(meta.clone(), &payload, cfg.client.offline_spool.max_buffered_jobs as usize)
            .await;
        self.queue.update_job_state(
            local_id,
            PrintJobStatus::Pending,
            "Подготовка отправки на ноутбук...",
            None,
            None,
            None,
        );

        let me = Arc::clone(self);
        tokio::spawn(async move {
            let _g = me.flush_lock.lock().await;
            me.try_deliver_single_internal(&meta, true).await;
        });

        self.queue.get_job(local_id).unwrap()
    }

    pub async fn flush_now(&self) -> i32 {
        let _g = self.flush_lock.lock().await;
        let list = self.spool_store.list().await;
        let mut delivered = 0;
        for item in list {
            if self.shutdown.load(Ordering::Relaxed) {
                break;
            }
            if self.try_deliver_single_internal(&item, false).await {
                delivered += 1;
            }
        }
        delivered
    }

    pub async fn test_wake_on_lan(&self) -> (bool, i64, String) {
        let cfg = self.config_store.load();
        let Some(mut server) = cfg.client.paired_server.clone() else {
            return (false, 0, "Ноутбук не привязан.".to_string());
        };
        let start = std::time::Instant::now();
        if self.ping_server(&server).await {
            return (
                true,
                start.elapsed().as_millis() as i64,
                format!("Ноутбук уже в сети ({}).", server.last_known_ip),
            );
        }
        let (macs, bcasts) = build_wol_targets(&server);
        WakeOnLanService::send_wake_burst(macs.clone(), bcasts.clone(), cfg.client.wol.packet_burst_count).await;
        let wait_secs = cfg.client.wol.wake_wait_seconds.max(1);
        if self
            .wait_for_server_wake(&cfg, &mut server, &macs, &bcasts, wait_secs, None)
            .await
        {
            let ms = start.elapsed().as_millis() as i64;
            return (true, ms, format!("Ноутбук проснулся за {:.1} с.", ms as f64 / 1000.0));
        }
        (
            false,
            start.elapsed().as_millis() as i64,
            format!("Ноутбук не ответил за {wait_secs} с. Проверьте, включён ли Wake-on-LAN в BIOS/адаптере, или подключите ноутбук к питанию."),
        )
    }

    pub async fn cancel_job(&self, local_job_id: i32) -> bool {
        if let Some(spool_id) = self.queue.get_job_spool_id(local_job_id) {
            self.spool_store.delete(&spool_id).await;
        }
        let cancelled = self.queue.cancel_job(local_job_id);
        let remote_id = self.local_to_remote.lock().unwrap().get(&local_job_id).copied();
        if let Some(rid) = remote_id {
            if let Some(server) = self.config_store.load().client.paired_server {
                let _ = self
                    .authed_post(&server, &format!("/api/jobs/{rid}/cancel"))
                    .send()
                    .await;
            }
        }
        cancelled
    }

    pub async fn continue_manual_duplex(&self) -> bool {
        let Some(server) = self.config_store.load().client.paired_server else {
            return false;
        };
        self.authed_post(&server, "/api/duplex/continue")
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
    }

    pub async fn reprint_job(&self, local_job_id: i32) -> bool {
        let Some(rid) = self.local_to_remote.lock().unwrap().get(&local_job_id).copied() else {
            return false;
        };
        let Some(server) = self.config_store.load().client.paired_server else {
            return false;
        };
        self.authed_post(&server, &format!("/api/jobs/{rid}/reprint"))
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
    }

    pub async fn reprint_last_page(&self, local_job_id: i32) -> bool {
        let Some(rid) = self.local_to_remote.lock().unwrap().get(&local_job_id).copied() else {
            return false;
        };
        let Some(server) = self.config_store.load().client.paired_server else {
            return false;
        };
        self.authed_post(&server, &format!("/api/jobs/{rid}/reprint-last-page"))
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
    }

    pub async fn reset_remote_toner(&self) -> bool {
        let Some(server) = self.config_store.load().client.paired_server else {
            return false;
        };
        self.authed_post(&server, "/api/toner/reset")
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
    }

    fn authed_post(&self, server: &PairedServerConfig, path: &str) -> reqwest::RequestBuilder {
        let base = build_server_base_url(&server.last_known_ip, server.port);
        let url = format!("{base}{path}");
        let mut req = self.http.post(url);
        if !server.auth_token.trim().is_empty() {
            req = req.bearer_auth(server.auth_token.trim());
        }
        req
    }

    fn authed_get(&self, server: &PairedServerConfig, path: &str) -> reqwest::RequestBuilder {
        let base = build_server_base_url(&server.last_known_ip, server.port);
        let url = format!("{base}{path}");
        let mut req = self.http.get(url);
        if !server.auth_token.trim().is_empty() {
            req = req.bearer_auth(server.auth_token.trim());
        }
        req
    }

    async fn background_loop(self: Arc<Self>) {
        while !self.shutdown.load(Ordering::Relaxed) {
            let cfg = self.config_store.load();
            let mut delay_ms = 5000u64;
            let should_relay = cfg.role == BridgeRole::WifiClient
                && cfg
                    .client
                    .paired_server
                    .as_ref()
                    .map(|s| !s.instance_id.eq_ignore_ascii_case(&cfg.server.instance_id))
                    .unwrap_or(false);

            if should_relay {
                self.refresh_status_and_sync_jobs(&cfg).await;
                let has_pending = !self.spool_store.list().await.is_empty();
                let st = self.latest_status();
                if has_pending && st.server_online {
                    let _ = self.flush_now().await;
                }
                if !self.local_to_remote.lock().unwrap().is_empty() {
                    delay_ms = 750;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        }
    }

    async fn refresh_status_and_sync_jobs(&self, cfg: &BridgeConfig) {
        let pending_count = self.spool_store.list().await.len() as i32;
        let Some(mut server) = cfg.client.paired_server.clone() else {
            *self.latest_status.lock().unwrap() = RemoteStatusSnapshot {
                buffered_count: pending_count,
                ..RemoteStatusSnapshot::default()
            };
            return;
        };

        let mut online = self.ping_server(&server).await;
        if !online {
            online = self.try_rediscover_server_ip(cfg, &mut server).await;
        }
        if !online {
            *self.latest_status.lock().unwrap() = RemoteStatusSnapshot {
                server_online: false,
                remote_host_name: server.host_name,
                remote_ip: server.last_known_ip,
                remote_health: PrinterHealthState::Disconnected,
                remote_status_message: "Ноутбук спит или не в сети".to_string(),
                buffered_count: pending_count,
                last_checked_utc: Utc::now(),
                ..RemoteStatusSnapshot::default()
            };
            return;
        }

        if let Ok(res) = self.authed_get(&server, "/api/status").send().await {
            if res.status().is_success() {
                if let Ok(val) = res.json::<serde_json::Value>().await {
                    let health_str = val.get("health").and_then(|v| v.as_str()).unwrap_or("Disconnected");
                    let health = parse_health(health_str);
                    *self.latest_status.lock().unwrap() = RemoteStatusSnapshot {
                        server_online: true,
                        remote_host_name: server.host_name.clone(),
                        remote_ip: server.last_known_ip.clone(),
                        remote_health: health,
                        remote_status_message: val.get("message").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        remote_pages_printed_today: val.get("pagesToday").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                        buffered_count: pending_count,
                        toner_remaining_percent: val.get("tonerRemainingPercent").and_then(|v| v.as_i64()).unwrap_or(100) as i32,
                        toner_remaining_pages: val.get("tonerRemainingPages").and_then(|v| v.as_i64()).unwrap_or(2000) as i32,
                        toner_physical_pages: val.get("tonerPhysicalPages").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                        last_checked_utc: Utc::now(),
                    };
                }
            }
        }

        let tracked: Vec<(i32, i32)> = self.local_to_remote.lock().unwrap().iter().map(|(&k, &v)| (k, v)).collect();
        if tracked.is_empty() {
            return;
        }
        if let Ok(res) = self.authed_get(&server, "/api/jobs").send().await {
            if res.status().is_success() {
                if let Ok(list) = res.json::<Vec<serde_json::Value>>().await {
                    let mut by_id: HashMap<i32, (PrintJobStatus, String, i32, i32, i32)> = HashMap::new();
                    for item in list {
                        if let Some(id) = item.get("id").and_then(|v| v.as_i64()) {
                            let st_str = item.get("status").and_then(|v| v.as_str()).unwrap_or("Pending");
                            let st = PrintJobStatus::from_str_lossy(st_str);
                            let msg = item.get("message").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            let pct = item.get("progressPercent").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                            let tp = item.get("totalPages").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                            let cp = item.get("currentPage").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                            by_id.insert(id as i32, (st, msg, pct, tp, cp));
                        }
                    }
                    for (local_id, remote_id) in tracked {
                        if let Some((st, msg, pct, tp, cp)) = by_id.get(&remote_id) {
                            self.queue
                                .update_job_state(local_id, *st, msg.clone(), Some(*pct), Some(*tp), Some(*cp));
                            if matches!(st, PrintJobStatus::Completed | PrintJobStatus::Cancelled | PrintJobStatus::Error) {
                                self.local_to_remote.lock().unwrap().remove(&local_id);
                            }
                        }
                    }
                }
            }
        }
    }

    async fn try_deliver_single_internal(&self, meta: &SpoolJobMetadata, allow_wol: bool) -> bool {
        let cfg = self.config_store.load();
        let Some(mut server) = cfg.client.paired_server.clone() else {
            return false;
        };
        let Some(payload) = self.spool_store.read_payload(&meta.spool_id).await else {
            return false;
        };

        let mut online = self.ping_server(&server).await;
        if !online {
            online = self.try_rediscover_server_ip(&cfg, &mut server).await;
        }
        if !online && allow_wol && cfg.client.wol.enabled {
            let (macs, bcasts) = build_wol_targets(&server);
            if !macs.is_empty() {
                self.queue.update_job_state(
                    meta.local_job_id,
                    PrintJobStatus::WakingServer,
                    "Пробуждение ноутбука по Wake-on-LAN...",
                    None,
                    None,
                    None,
                );
                WakeOnLanService::send_wake_burst(macs.clone(), bcasts.clone(), cfg.client.wol.packet_burst_count).await;
                let wait_secs = cfg.client.wol.wake_wait_seconds.max(1);
                online = self
                    .wait_for_server_wake(&cfg, &mut server, &macs, &bcasts, wait_secs, Some(meta.local_job_id))
                    .await;
            }
        }
        if !online {
            self.queue.update_job_state(
                meta.local_job_id,
                PrintJobStatus::BufferedOffline,
                "Ожидает ноутбук в сети (сохранено в буфер)",
                None,
                None,
                None,
            );
            return false;
        }

        self.queue.update_job_state(
            meta.local_job_id,
            PrintJobStatus::SendingToServer,
            format!("Передача документа на {}...", server.host_name),
            None,
            None,
            None,
        );

        let fallback_profile = self.queue.current_profile();
        let profile = meta.profile.as_ref().unwrap_or(&fallback_profile).clone();
        let mut wire_payload = payload.clone();
        if !is_cm1g_signature(&payload) {
            let mut p = profile.clone();
            if let Some(ref m) = meta.media {
                p.paper = capt_core::PaperFormat::from_ipp_media(Some(m));
            }
            if let Ok(ranges) = PageRangeHelper::try_parse(meta.page_ranges.as_deref()) {
                if let Ok(pages) = UniversalDocumentRenderer::render_async(
                    &payload,
                    &p,
                    meta.content_type.as_deref(),
                    meta.file_name.as_deref(),
                    &ranges,
                    1,
                )
                .await
                {
                    if let Ok(cm1g) = encode_cm1g_pages(&pages) {
                        wire_payload = cm1g;
                    }
                }
            }
        }

        let file_name = meta.file_name.clone().unwrap_or_else(|| "document.bin".to_string());
        let part = Part::bytes(wire_payload)
            .file_name(file_name)
            .mime_str("application/octet-stream")
            .unwrap();
        let meta_json = serde_json::json!({
            "jobName": meta.job_name,
            "fileName": meta.file_name,
            "contentType": meta.content_type,
            "media": meta.media,
            "copies": meta.copies,
            "pageRanges": meta.page_ranges,
            "sourceHost": meta.source_host,
            "profile": meta.profile,
        })
        .to_string();

        let form = Form::new().part("file", part).text("metadata", meta_json);
        let res = match self.authed_post(&server, "/api/remote/jobs").multipart(form).send().await {
            Ok(r) => r,
            Err(e) => {
                self.queue.update_job_state(
                    meta.local_job_id,
                    PrintJobStatus::BufferedOffline,
                    format!("Повтор позже ({e})"),
                    None,
                    None,
                    None,
                );
                return false;
            }
        };

        if !res.status().is_success() {
            let code = res.status();
            let txt = res.text().await.unwrap_or_default();
            self.queue.update_job_state(
                meta.local_job_id,
                PrintJobStatus::Error,
                format!("Ошибка сервера: {code} {txt}"),
                None,
                None,
                None,
            );
            self.spool_store.delete(&meta.spool_id).await;
            return false;
        }

        if let Ok(val) = res.json::<serde_json::Value>().await {
            if let Some(remote_id) = val.get("jobId").and_then(|v| v.as_i64()) {
                self.local_to_remote
                    .lock()
                    .unwrap()
                    .insert(meta.local_job_id, remote_id as i32);
                self.spool_store.delete(&meta.spool_id).await;
                self.queue.update_job_state(
                    meta.local_job_id,
                    PrintJobStatus::Printing,
                    format!("Отправлено на {} (задание #{})", server.host_name, remote_id),
                    None,
                    None,
                    None,
                );
                return true;
            }
        }
        false
    }

    async fn ping_server(&self, server: &PairedServerConfig) -> bool {
        if server.last_known_ip.trim().is_empty() {
            return false;
        }
        let base = build_server_base_url(&server.last_known_ip, server.port);
        let url = format!("{base}/api/wifi/ping");
        let Ok(res) = self
            .http
            .get(url)
            .timeout(std::time::Duration::from_millis(2500))
            .send()
            .await
        else {
            return false;
        };
        if !res.status().is_success() {
            return false;
        }
        let Ok(ping) = res.json::<RemotePingResponse>().await else {
            return false;
        };
        ping.ok
            && (server.instance_id.trim().is_empty()
                || ping.instance_id.eq_ignore_ascii_case(&server.instance_id))
    }

    async fn try_rediscover_server_ip(
        &self,
        cfg: &BridgeConfig,
        server: &mut PairedServerConfig,
    ) -> bool {
        let servers = discover_servers_udp(cfg.discovery_port, 900).await;
        if let Some(found) = servers
            .into_iter()
            .find(|s| s.instance_id.eq_ignore_ascii_case(&server.instance_id))
            .filter(|s| !s.ip_address.trim().is_empty())
        {
            server.last_known_ip = found.ip_address.clone();
            server.port = found.port;
            if !found.mac_address.trim().is_empty() {
                server.mac_address = found.mac_address.clone();
            }
            if !found.all_macs.is_empty() {
                server.alternate_macs = found.all_macs.clone();
            }
            self.config_store.update(|c| {
                if let Some(ref mut ps) = c.client.paired_server {
                    ps.last_known_ip = found.ip_address;
                    ps.port = found.port;
                    if !found.mac_address.trim().is_empty() {
                        ps.mac_address = found.mac_address;
                    }
                    if !found.all_macs.is_empty() {
                        ps.alternate_macs = found.all_macs;
                    }
                }
            });
            if self.ping_server(server).await {
                return true;
            }
        }

        // Universal HTTPS tunnel / remote URL fallback (CloudPub, Tuna, etc.)
        for cand in [server.remote_url.trim(), server.tailscale_address.trim()] {
            if !cand.is_empty() && !cand.eq_ignore_ascii_case(server.last_known_ip.trim()) {
                let candidate = cand.trim_end_matches('/').to_string();
                let prev_ip = server.last_known_ip.clone();
                server.last_known_ip = candidate.clone();
                if self.ping_server(server).await {
                    self.config_store.update(|c| {
                        if let Some(ref mut ps) = c.client.paired_server {
                            ps.last_known_ip = candidate;
                        }
                    });
                    return true;
                }
                server.last_known_ip = prev_ip;
            }
        }
        false
    }

    async fn wait_for_server_wake(
        &self,
        cfg: &BridgeConfig,
        server: &mut PairedServerConfig,
        macs: &[String],
        extra_broadcasts: &[String],
        wait_seconds: i32,
        local_job_id: Option<i32>,
    ) -> bool {
        for i in 0..wait_seconds {
            if let Some(jid) = local_job_id {
                if let Some(job) = self.queue.get_job(jid) {
                    if job.status == PrintJobStatus::Cancelled.to_string() {
                        return false;
                    }
                }
                self.queue.update_job_state(
                    jid,
                    PrintJobStatus::WakingServer,
                    format!("Пробуждение ноутбука ({}/{} с)...", i + 1, wait_seconds),
                    None,
                    None,
                    None,
                );
            }
            if i > 0 && i % 3 == 0 && !macs.is_empty() {
                WakeOnLanService::send_wake_burst(
                    macs.to_vec(),
                    extra_broadcasts.to_vec(),
                    cfg.client.wol.packet_burst_count,
                )
                .await;
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            if self.ping_server(server).await {
                return true;
            }
            if i % 4 == 3 && self.try_rediscover_server_ip(cfg, server).await {
                return true;
            }
        }
        false
    }
}

fn build_wol_targets(server: &PairedServerConfig) -> (Vec<String>, Vec<String>) {
    let mut macs = BTreeSet::new();
    if !server.mac_address.trim().is_empty() {
        macs.insert(server.mac_address.trim().to_string());
    }
    for m in &server.alternate_macs {
        if !m.trim().is_empty() {
            macs.insert(m.trim().to_string());
        }
    }
    let mut bcasts = Vec::new();
    if !server.broadcast_address.trim().is_empty() {
        bcasts.push(server.broadcast_address.trim().to_string());
    }
    (macs.into_iter().collect(), bcasts)
}

fn parse_health(s: &str) -> PrinterHealthState {
    match s.trim().to_ascii_lowercase().as_str() {
        "ready" => PrinterHealthState::Ready,
        "warmingup" => PrinterHealthState::WarmingUp,
        "printing" => PrinterHealthState::Printing,
        "nopaper" => PrinterHealthState::NoPaper,
        "coveropen" => PrinterHealthState::CoverOpen,
        "paperjam" => PrinterHealthState::PaperJam,
        "error" => PrinterHealthState::Error,
        _ => PrinterHealthState::Disconnected,
    }
}
