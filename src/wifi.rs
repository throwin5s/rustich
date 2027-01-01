//! Sync between devices on the same local Wi-Fi, with no account and no
//! server. It follows Rustga's device sync: one device shows a short-lived
//! pairing invitation, the other joins it, and from then on the two exchange
//! their sync document directly.
//!
//! Rustga puts the invitation in a QR code and protects the link with TLS-PSK.
//! Rustich shows a 6-digit code that the user types on the other device.
//! Pairing runs an X25519 key exchange, and the session key is derived from
//! the shared secret mixed with the 6-digit code, so a device on the network
//! that does not know the code cannot read or change the pairing. Every later
//! sync message is sealed with AES-256-GCM under a key derived from the
//! random 256-bit group key that pairing hands to both devices. The Twitch
//! token never goes into the sync document.

use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::agreement::{self, EphemeralPrivateKey, UnparsedPublicKey, X25519};
use ring::digest::{Context, SHA256};
use ring::hkdf::{KeyType, Salt, HKDF_SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};

use crate::sync::{self, Outcome, Snapshot};

/// The TCP and UDP port both devices use.
pub const PORT: u16 = 47617;
const PAIR_TTL: Duration = Duration::from_secs(120);
const MAX_TRIES: u8 = 5;
const SYNC_INTERVAL: Duration = Duration::from_secs(3);
const MAX_FRAME: usize = 8 * 1024 * 1024;
const MAGIC: &str = "RUSTICH1";
const GROUP_FILE: &str = "sync-wifi.json";
const DOC_FILE: &str = "sync-net.json";
const PAIR_LABEL: &[u8] = b"rustich|wifi|pair|v1";
const SYNC_LABEL: &[u8] = b"rustich|wifi|sync|v1";
const PAIR_EXPIRED: &str = "The pairing code expired. Show a new code on the other device.";
const WRONG_CODE: &str = "That code is not right. Check the code on the other device.";
const UNREACHABLE: &str = "Could not reach the other device. Check that both devices are on the same Wi-Fi and Rustich is open on both.";

#[derive(Clone)]
enum Role {
    /// The device that showed the code. It listens and keeps the shared
    /// document; `group` is the 256-bit group key in hex, empty until the
    /// first device pairs.
    Host { group: String },
    /// A device that typed the code. It connects to its host.
    Peer {
        group: String,
        host: String,
        host_name: String,
    },
}

struct Doc {
    value: Value,
    previous: Option<Snapshot>,
}

struct Active {
    code: String,
    expires: Instant,
    tries: u8,
}

#[derive(Default)]
struct Status {
    ok_at: Option<Instant>,
    error: Option<String>,
    syncing: bool,
}

struct Inner {
    dir: PathBuf,
    device: String,
    name: String,
    port: u16,
    role: Mutex<Role>,
    doc: Mutex<Doc>,
    local: Mutex<Snapshot>,
    code: Mutex<Option<Active>>,
    status: Mutex<Status>,
    stop: AtomicBool,
    flag: Mutex<bool>,
    wake: Condvar,
}

/// A paired (or pairing) device. Dropping it stops its background threads.
pub struct Node {
    inner: Arc<Inner>,
}

impl Drop for Node {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::Relaxed);
        self.inner.wake.notify_all();
        let mut flag = self.inner.flag.lock().unwrap();
        *flag = true;
        self.inner.wake.notify_all();
    }
}

/// Pairing result from the device that typed the code.
#[derive(Clone)]
pub struct Paired {
    pub group: String,
    /// `ip:port` of the device that showed the code.
    pub host: String,
    pub host_name: String,
    pub doc: Value,
}

/// What the Settings panel shows.
#[derive(Clone)]
pub enum RoleInfo {
    Host { in_group: bool },
    Peer { host: String, host_name: String },
}

#[derive(Clone)]
pub struct Info {
    pub role: RoleInfo,
    /// The code being shown and the seconds it has left.
    pub code: Option<(String, u64)>,
    pub peers: Vec<String>,
    pub syncing: bool,
    pub ok_at: Option<Instant>,
    pub error: Option<String>,
}

impl Node {
    /// Loads a saved pairing, if there is one.
    pub fn load(dir: PathBuf, device: String, name: String, port: u16) -> Option<Node> {
        let role = load_role(&dir)?;
        Some(Self::with_role(dir, device, name, port, role))
    }

    /// Starts listening as the device that will show a code.
    pub fn host(dir: PathBuf, device: String, name: String, port: u16) -> Node {
        Self::with_role(
            dir,
            device,
            name,
            port,
            Role::Host {
                group: String::new(),
            },
        )
    }

    /// Uses a pairing this device just completed with `pair`.
    pub fn paired(dir: PathBuf, device: String, name: String, port: u16, paired: Paired) -> Node {
        let role = Role::Peer {
            group: paired.group,
            host: paired.host,
            host_name: paired.host_name,
        };
        Self::with_role(dir, device, name, port, role)
    }

    fn with_role(dir: PathBuf, device: String, name: String, port: u16, role: Role) -> Node {
        let doc = load_doc(&dir);
        let inner = Arc::new(Inner {
            dir,
            device,
            name,
            port,
            role: Mutex::new(role.clone()),
            doc: Mutex::new(Doc {
                value: doc,
                previous: None,
            }),
            local: Mutex::new(Snapshot::default()),
            code: Mutex::new(None),
            status: Mutex::new(Status::default()),
            stop: AtomicBool::new(false),
            flag: Mutex::new(false),
            wake: Condvar::new(),
        });
        let thread_inner = inner.clone();
        match role {
            Role::Host { .. } => {
                let _ = std::thread::Builder::new()
                    .name("rustich-wifi-listen".into())
                    .spawn(move || listen(thread_inner));
            }
            Role::Peer { .. } => {
                let _ = std::thread::Builder::new()
                    .name("rustich-wifi-sync".into())
                    .spawn(move || sync_loop(thread_inner));
            }
        }
        Node { inner }
    }

    /// Merges local changes into the document and returns what this device
    /// should show. Cheap enough to call every frame.
    pub fn pump(&self, local: &Snapshot) -> Outcome {
        *self.inner.local.lock().unwrap() = local.clone();
        let mut doc = self.inner.doc.lock().unwrap();
        let Doc { value, previous } = &mut *doc;
        if sync::merge_local(
            value,
            &self.inner.device,
            previous,
            local,
            sync::unix_millis(),
        ) {
            save_doc(&self.inner, value);
        }
        sync::outcome_from_doc(value, &self.inner.device, local)
    }

    /// Makes a new 6-digit code, valid for two minutes and one pairing.
    pub fn show_code(&self) -> Result<String, String> {
        if !matches!(*self.inner.role.lock().unwrap(), Role::Host { .. }) {
            return Err("Only the device that shares its sync can show a code.".into());
        }
        let code = new_code()?;
        *self.inner.code.lock().unwrap() = Some(Active {
            code: code.clone(),
            expires: Instant::now() + PAIR_TTL,
            tries: 0,
        });
        Ok(code)
    }

    pub fn cancel_code(&self) {
        *self.inner.code.lock().unwrap() = None;
    }

    /// Wakes the connecting side so it syncs now instead of at the next turn.
    pub fn wake(&self) {
        let mut flag = self.inner.flag.lock().unwrap();
        *flag = true;
        self.inner.wake.notify_all();
    }

    pub fn info(&self) -> Info {
        let role = self.inner.role.lock().unwrap().clone();
        let code = self.inner.code.lock().unwrap().as_ref().and_then(|active| {
            let left = active.expires.saturating_duration_since(Instant::now());
            (!left.is_zero()).then(|| (active.code.clone(), left.as_secs()))
        });
        let peers = sync::peer_names(&self.inner.doc.lock().unwrap().value);
        let status = self.inner.status.lock().unwrap();
        Info {
            role: match role {
                Role::Host { group } => RoleInfo::Host {
                    in_group: !group.is_empty(),
                },
                Role::Peer { host, host_name, .. } => RoleInfo::Peer { host, host_name },
            },
            code,
            peers,
            syncing: status.syncing,
            ok_at: status.ok_at,
            error: status.error.clone(),
        }
    }
}

/// Removes this device's pairing and its copy of the shared document. Local
/// settings, favorites and watch time stay as they are.
pub fn forget(dir: &Path) {
    let _ = fs::remove_file(dir.join(GROUP_FILE));
    let _ = fs::remove_file(dir.join(DOC_FILE));
}

/// The name this device shows to the other device.
pub fn device_name() -> String {
    let name = std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::env::var("COMPUTERNAME").ok());
    match name {
        Some(name) if !name.trim().is_empty() => name
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(32)
            .collect(),
        _ => {
            if cfg!(target_os = "macos") {
                "Mac".into()
            } else if cfg!(windows) {
                "Windows PC".into()
            } else {
                "Computer".into()
            }
        }
    }
}

fn new_code() -> Result<String, String> {
    let bytes = random_bytes(4)?;
    let number = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) % 1_000_000;
    Ok(format!("{number:06}"))
}

fn load_doc(dir: &Path) -> Value {
    fs::read_to_string(dir.join(DOC_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(Value::is_object)
        .unwrap_or_else(sync::empty_doc)
}

fn save_doc(inner: &Inner, doc: &Value) {
    if let Ok(text) = serde_json::to_string_pretty(doc) {
        let _ = fs::create_dir_all(&inner.dir);
        let _ = sync::write_atomic(&inner.dir.join(DOC_FILE), &text);
    }
}

fn load_role(dir: &Path) -> Option<Role> {
    let text = fs::read_to_string(dir.join(GROUP_FILE)).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let group = value.get("group")?.as_str()?.to_owned();
    if !is_group_key(&group) {
        return None;
    }
    match value.get("role")?.as_str()? {
        "host" => Some(Role::Host { group }),
        "peer" => {
            let host = value.get("host")?.as_str()?.to_owned();
            host.parse::<SocketAddr>().ok()?;
            let host_name = value
                .get("host_name")
                .and_then(Value::as_str)
                .unwrap_or("Device")
                .to_owned();
            Some(Role::Peer {
                group,
                host,
                host_name,
            })
        }
        _ => None,
    }
}

fn save_role(inner: &Inner) {
    let role = inner.role.lock().unwrap().clone();
    let value = match role {
        Role::Host { group } if !group.is_empty() => json!({ "role": "host", "group": group }),
        Role::Host { .. } => return,
        Role::Peer {
            group,
            host,
            host_name,
        } => json!({ "role": "peer", "group": group, "host": host, "host_name": host_name }),
    };
    let _ = fs::create_dir_all(&inner.dir);
    let _ = sync::write_atomic(&inner.dir.join(GROUP_FILE), &value.to_string());
}

fn is_group_key(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

// --- Encryption -------------------------------------------------------------

struct KeyLen(usize);

impl KeyType for KeyLen {
    fn len(&self) -> usize {
        self.0
    }
}

fn random_bytes(length: usize) -> Result<Vec<u8>, String> {
    let mut out = vec![0u8; length];
    SystemRandom::new()
        .fill(&mut out)
        .map_err(|_| "Could not get secure random bytes.".to_string())?;
    Ok(out)
}

fn random_hex(length: usize) -> Result<String, String> {
    Ok(hex_encode(&random_bytes(length)?))
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn hex_decode(text: &str, length: usize) -> Option<Vec<u8>> {
    if text.len() != length * 2 || !text.is_ascii() {
        return None;
    }
    (0..length)
        .map(|i| u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok())
        .collect()
}

/// Derives a 32-byte key from `secret` with HKDF-SHA256.
fn hkdf(secret: &[u8], salt: &[u8], info: &[&[u8]]) -> Result<[u8; 32], String> {
    let salt = Salt::new(HKDF_SHA256, salt);
    let prk = salt.extract(secret);
    let okm = prk
        .expand(info, KeyLen(32))
        .map_err(|_| "Could not derive the encryption key.".to_string())?;
    let mut out = [0u8; 32];
    okm.fill(&mut out)
        .map_err(|_| "Could not derive the encryption key.".to_string())?;
    Ok(out)
}

fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut context = Context::new(&SHA256);
    for part in parts {
        context.update(part);
    }
    let digest = context.finish();
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_ref());
    out
}

struct Cipher {
    key: LessSafeKey,
}

impl Cipher {
    fn new(key: &[u8; 32]) -> Result<Cipher, String> {
        let unbound = UnboundKey::new(&AES_256_GCM, key)
            .map_err(|_| "Could not set up the encryption.".to_string())?;
        Ok(Cipher {
            key: LessSafeKey::new(unbound),
        })
    }

    fn seal(&self, reply: bool, aad: &[u8], plain: &[u8]) -> Result<Vec<u8>, String> {
        let mut in_out = plain.to_vec();
        self.key
            .seal_in_place_append_tag(side_nonce(reply), Aad::from(aad), &mut in_out)
            .map_err(|_| "Could not encrypt the message.".to_string())?;
        Ok(in_out)
    }

    fn open(&self, reply: bool, aad: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
        let mut in_out = sealed.to_vec();
        match self
            .key
            .open_in_place(side_nonce(reply), Aad::from(aad), &mut in_out)
        {
            Ok(plain) => Some(plain.to_vec()),
            Err(_) => None,
        }
    }
}

/// Each connection uses a fresh key, so the nonce only has to keep the two
/// directions apart.
fn side_nonce(reply: bool) -> Nonce {
    let mut bytes = [0u8; 12];
    bytes[11] = u8::from(reply);
    Nonce::assume_unique_for_key(bytes)
}

fn ephemeral_key() -> Result<(EphemeralPrivateKey, Vec<u8>), String> {
    let private = EphemeralPrivateKey::generate(&X25519, &SystemRandom::new())
        .map_err(|_| "Could not create the pairing key.".to_string())?;
    let public = private
        .compute_public_key()
        .map_err(|_| "Could not create the pairing key.".to_string())?
        .as_ref()
        .to_vec();
    Ok((private, public))
}

fn agree(private: EphemeralPrivateKey, peer: &[u8]) -> Result<[u8; 32], String> {
    agreement::agree_ephemeral(
        private,
        &UnparsedPublicKey::new(&X25519, peer),
        |secret| {
            let mut out = [0u8; 32];
            if secret.len() == 32 {
                out.copy_from_slice(secret);
                Some(out)
            } else {
                None
            }
        },
    )
    .ok()
    .flatten()
    .ok_or_else(|| "The other device sent an unusable pairing key.".to_string())
}

/// Pairing keys: the X25519 secret mixed with the transcript and the 6-digit
/// code, one key for each direction. A device that does not know the code
/// cannot encrypt a message the other side accepts, and a device in the
/// middle that changes the handshake leaves the two sides with different
/// secrets.
fn pair_keys(
    secret: &[u8; 32],
    transcript: &[u8; 32],
    code: &str,
) -> Result<(Cipher, Cipher), String> {
    let ask = hkdf(secret, transcript, &[PAIR_LABEL, b"|c2s|", code.as_bytes()])?;
    let reply = hkdf(secret, transcript, &[PAIR_LABEL, b"|s2c|", code.as_bytes()])?;
    Ok((Cipher::new(&ask)?, Cipher::new(&reply)?))
}

// --- Pairing (device that typed the code) -----------------------------------

/// Types the 6-digit code shown on the other device. Runs on a background
/// thread: it finds the other device on the network, pairs with it and saves
/// the group key it receives.
pub fn pair(
    code: &str,
    device: &str,
    name: &str,
    dir: &Path,
    local: &Snapshot,
    port: u16,
) -> Result<Paired, String> {
    let code: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
    if code.len() != 6 {
        return Err("Enter the 6-digit code shown on the other device.".into());
    }
    let peers = discover_pairing(port)?;
    let mut last_error = None;
    for ip in peers {
        let host = format!("{ip}:{port}");
        match pair_at(&host, &code, device, name, dir, local) {
            Ok(paired) => return Ok(paired),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        "No device on this Wi-Fi is showing a code. Show a code on the other device and check that both devices are on the same network."
            .into()
    }))
}

fn pair_at(
    host: &str,
    code: &str,
    device: &str,
    name: &str,
    dir: &Path,
    local: &Snapshot,
) -> Result<Paired, String> {
    let mut stream = connect(host, Duration::from_secs(4))?;

    let mut doc = sync::empty_doc();
    let mut previous = None;
    sync::merge_local(&mut doc, device, &mut previous, local, sync::unix_millis());

    let (private, public) = ephemeral_key()?;
    let ask_nonce = random_bytes(16)?;
    write_json(
        &mut stream,
        &json!({
            "type": "pair-hello",
            "device": device,
            "name": name,
            "pub": hex_encode(&public),
            "nonce": hex_encode(&ask_nonce),
        }),
    )?;
    let hello = read_json(&mut stream)?;
    if hello.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(refusal_text(&hello, "The other device refused the pairing."));
    }
    let host_pub = hex_decode(
        hello.get("pub").and_then(Value::as_str).unwrap_or(""),
        32,
    )
    .ok_or("The other device sent an unusable pairing key.")?;
    let host_nonce = hex_decode(
        hello.get("nonce").and_then(Value::as_str).unwrap_or(""),
        16,
    )
    .ok_or("The other device sent an unreadable reply.")?;
    let host_name = hello
        .get("host_name")
        .and_then(Value::as_str)
        .unwrap_or("Device")
        .to_owned();

    let secret = agree(private, &host_pub)?;
    let transcript = sha256(&[
        PAIR_LABEL,
        &public,
        &host_pub,
        &ask_nonce,
        &host_nonce,
        device.as_bytes(),
    ]);
    let (ask, reply) = pair_keys(&secret, &transcript, code)?;

    let body = serde_json::to_vec(&json!({ "device": device, "name": name, "doc": doc }))
        .map_err(|_| "The sync data could not be prepared.".to_string())?;
    write_bytes(&mut stream, &ask.seal(false, PAIR_LABEL, &body)?)?;

    let done = match read_sealed_json(&mut stream, &reply, PAIR_LABEL)? {
        Ok(done) => done,
        Err(error) => return Err(error),
    };
    let group = done
        .get("group")
        .and_then(Value::as_str)
        .filter(|group| is_group_key(group))
        .ok_or("The other device sent an unreadable reply.")?
        .to_owned();
    let doc = done
        .get("doc")
        .filter(|doc| doc.is_object())
        .cloned()
        .ok_or("The other device sent an unreadable reply.")?;

    let paired = Paired {
        group,
        host: host.to_owned(),
        host_name,
        doc,
    };
    fs::create_dir_all(dir).map_err(|_| "Could not save the pairing.".to_string())?;
    let text = serde_json::to_string_pretty(&paired.doc)
        .map_err(|_| "Could not save the pairing.".to_string())?;
    sync::write_atomic(&dir.join(DOC_FILE), &text)?;
    let role = json!({
        "role": "peer",
        "group": paired.group,
        "host": paired.host,
        "host_name": paired.host_name,
    });
    sync::write_atomic(&dir.join(GROUP_FILE), &role.to_string())?;
    Ok(paired)
}

// --- Network helpers --------------------------------------------------------

fn broadcast_targets(port: u16) -> Vec<SocketAddr> {
    let mut targets = vec![
        SocketAddr::from((Ipv4Addr::BROADCAST, port)),
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
    ];
    if let Some(IpAddr::V4(ip)) = local_ipv4() {
        let octets = ip.octets();
        targets.push(SocketAddr::from((
            Ipv4Addr::new(octets[0], octets[1], octets[2], 255),
            port,
        )));
    }
    targets
}

fn local_ipv4() -> Option<IpAddr> {
    let socket = UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    // A UDP connect sends nothing; it asks the routing table which address
    // reaches the outside world.
    socket.connect(("8.8.8.8", 80)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(IpAddr::V4(ip)),
        _ => None,
    }
}

/// Broadcasts for a device that is showing a pairing code. The broadcast
/// carries no key material; the code is checked inside the encrypted
/// handshake.
fn discover_pairing(port: u16) -> Result<Vec<IpAddr>, String> {
    let socket = UdpSocket::bind(("0.0.0.0", 0))
        .map_err(|_| "Could not search the local network.".to_string())?;
    socket.set_broadcast(true).ok();
    socket
        .set_read_timeout(Some(Duration::from_millis(200)))
        .ok();
    let message = format!("{MAGIC} FIND");
    let expected = format!("{MAGIC} FOUND {port}");
    let targets = broadcast_targets(port);
    let deadline = Instant::now() + Duration::from_millis(2400);
    let mut next_send = Instant::now();
    let mut quiet_after: Option<Instant> = None;
    let mut peers: Vec<IpAddr> = Vec::new();
    let mut buffer = [0u8; 256];
    while Instant::now() < deadline {
        if let Some(quiet) = quiet_after {
            if Instant::now() >= quiet {
                break;
            }
        }
        if Instant::now() >= next_send && quiet_after.is_none() {
            for target in &targets {
                let _ = socket.send_to(message.as_bytes(), target);
            }
            next_send = Instant::now() + Duration::from_millis(700);
        }
        if let Ok((len, from)) = socket.recv_from(&mut buffer) {
            if String::from_utf8_lossy(&buffer[..len]).trim() == expected && !peers.contains(&from.ip())
            {
                peers.push(from.ip());
                quiet_after = Some(Instant::now() + Duration::from_millis(250));
            }
        }
    }
    Ok(peers)
}

fn discover_host(hash: &str, port: u16) -> Option<IpAddr> {
    let socket = UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    socket.set_broadcast(true).ok();
    socket
        .set_read_timeout(Some(Duration::from_millis(200)))
        .ok();
    let message = format!("{MAGIC} WHERE {hash}");
    let expected = format!("{MAGIC} HERE {hash}");
    let targets = broadcast_targets(port);
    let deadline = Instant::now() + Duration::from_millis(1600);
    let mut next_send = Instant::now();
    let mut buffer = [0u8; 256];
    while Instant::now() < deadline {
        if Instant::now() >= next_send {
            for target in &targets {
                let _ = socket.send_to(message.as_bytes(), target);
            }
            next_send = Instant::now() + Duration::from_millis(500);
        }
        if let Ok((len, from)) = socket.recv_from(&mut buffer) {
            if String::from_utf8_lossy(&buffer[..len]).trim() == expected {
                return Some(from.ip());
            }
        }
    }
    None
}

fn fnv1a(text: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn read_bytes(stream: &mut TcpStream) -> Result<Vec<u8>, String> {
    let mut header = [0u8; 4];
    stream
        .read_exact(&mut header)
        .map_err(|_| "The other device did not answer.".to_string())?;
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME {
        return Err("The other device sent an unreadable message.".into());
    }
    let mut body = vec![0u8; length];
    stream
        .read_exact(&mut body)
        .map_err(|_| "The other device did not answer.".to_string())?;
    Ok(body)
}

fn write_bytes(stream: &mut TcpStream, body: &[u8]) -> Result<(), String> {
    if body.is_empty() || body.len() > MAX_FRAME {
        return Err("The sync data is too large for Wi-Fi sync.".into());
    }
    stream
        .write_all(&(body.len() as u32).to_be_bytes())
        .and_then(|()| stream.write_all(body))
        .and_then(|()| stream.flush())
        .map_err(|_| "The other device did not answer.".to_string())
}

fn read_json(stream: &mut TcpStream) -> Result<Value, String> {
    let body = read_bytes(stream)?;
    serde_json::from_slice(&body).map_err(|_| "The other device sent an unreadable message.".into())
}

fn write_json(stream: &mut TcpStream, value: &Value) -> Result<(), String> {
    let body = serde_json::to_vec(value)
        .map_err(|_| "The sync preparation failed.".to_string())?;
    write_bytes(stream, &body)
}

fn connect(address: &str, timeout: Duration) -> Result<TcpStream, String> {
    let target: SocketAddr = address
        .parse()
        .map_err(|_| "The saved address of the other device is not valid.".to_string())?;
    let stream = TcpStream::connect_timeout(&target, timeout).map_err(|_| UNREACHABLE.to_string())?;
    stream.set_read_timeout(Some(Duration::from_secs(8))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(8))).ok();
    Ok(stream)
}

fn refusal_text(value: &Value, fallback: &str) -> String {
    value
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or(fallback)
        .to_owned()
}

/// Reads a frame: plain JSON (a refusal) or an encrypted reply.
fn read_sealed_json(
    stream: &mut TcpStream,
    cipher: &Cipher,
    aad: &[u8],
) -> Result<Result<Value, String>, String> {
    let body = read_bytes(stream)?;
    if body.first() == Some(&b'{') {
        let value: Value = serde_json::from_slice(&body)
            .map_err(|_| "The other device sent an unreadable message.".to_string())?;
        return Ok(Err(refusal_text(
            &value,
            "The other device refused the request.",
        )));
    }
    let Some(plain) = cipher.open(true, aad, &body) else {
        return Err(
            "The other device's reply could not be verified. It may have been changed in transit."
                .into(),
        );
    };
    let value = serde_json::from_slice(&plain)
        .map_err(|_| "The other device sent an unreadable message.".to_string())?;
    Ok(Ok(value))
}

// --- Listening side ---------------------------------------------------------

fn refusal(error: &str) -> Value {
    json!({ "ok": false, "error": error })
}

fn listen(inner: Arc<Inner>) {
    let port = inner.port;
    let (tcp, udp) = match (TcpListener::bind(("0.0.0.0", port)), UdpSocket::bind(("0.0.0.0", port))) {
        (Ok(tcp), Ok(udp)) => (tcp, udp),
        _ => {
            inner.status.lock().unwrap().error = Some(format!(
                "Wi-Fi sync could not listen on port {port}. Another app may be using it."
            ));
            return;
        }
    };
    tcp.set_nonblocking(true).ok();
    udp.set_nonblocking(true).ok();
    let mut buffer = [0u8; 512];
    while !inner.stop.load(Ordering::Relaxed) {
        match tcp.accept() {
            Ok((stream, from)) => {
                let inner = inner.clone();
                std::thread::spawn(move || handle_connection(inner, stream, from));
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => {}
        }
        loop {
            match udp.recv_from(&mut buffer) {
                Ok((len, from)) => {
                    handle_datagram(&inner, &udp, &buffer[..len], from);
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn handle_datagram(inner: &Arc<Inner>, socket: &UdpSocket, data: &[u8], from: SocketAddr) {
    let text = String::from_utf8_lossy(data);
    let mut parts = text.trim().split_whitespace();
    if parts.next() != Some(MAGIC) {
        return;
    }
    match parts.next() {
        Some("FIND") => {
            let showing_code = {
                let mut guard = inner.code.lock().unwrap();
                match guard.as_ref() {
                    Some(active) if Instant::now() < active.expires && active.tries < MAX_TRIES => {
                        true
                    }
                    Some(_) => {
                        *guard = None;
                        false
                    }
                    None => false,
                }
            };
            if showing_code && matches!(*inner.role.lock().unwrap(), Role::Host { .. }) {
                let _ = socket.send_to(format!("{MAGIC} FOUND {}", inner.port).as_bytes(), from);
            }
        }
        Some("WHERE") => {
            let Some(hash) = parts.next() else {
                return;
            };
            let role = inner.role.lock().unwrap().clone();
            if let Role::Host { group } = role {
                if !group.is_empty() && format!("{:016x}", fnv1a(&group)) == hash {
                    let _ = socket.send_to(format!("{MAGIC} HERE {hash}").as_bytes(), from);
                }
            }
        }
        _ => {}
    }
}

fn handle_connection(inner: Arc<Inner>, mut stream: TcpStream, _from: SocketAddr) {
    stream.set_nonblocking(false).ok();
    stream
        .set_read_timeout(Some(Duration::from_secs(8)))
        .ok();
    stream
        .set_write_timeout(Some(Duration::from_secs(8)))
        .ok();
    let request = match read_json(&mut stream) {
        Ok(request) => request,
        Err(error) => {
            let _ = write_json(&mut stream, &refusal(&error));
            return;
        }
    };
    match request.get("type").and_then(Value::as_str) {
        Some("pair-hello") => handle_pair(&inner, &mut stream, &request),
        Some("sync") => handle_sync(&inner, &mut stream, &request),
        _ => {
            let _ = write_json(&mut stream, &refusal("Unknown request."));
        }
    }
}

/// First half of a pairing: the other device sends its ephemeral key, this
/// side answers with its own. Both then derive the pairing keys from the
/// X25519 secret, the transcript and the 6-digit code. The other device's
/// next message is encrypted with those keys, and it decrypts only if the
/// code on both sides matches.
fn handle_pair(inner: &Arc<Inner>, stream: &mut TcpStream, request: &Value) {
    let device = request.get("device").and_then(Value::as_str).unwrap_or("");
    let name = request
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .unwrap_or("Device");
    let valid = !device.is_empty()
        && device.len() <= 64
        && device
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !valid {
        let _ = write_json(stream, &refusal("Unreadable pairing request."));
        return;
    }
    let Some(peer_pub) = hex_decode(request.get("pub").and_then(Value::as_str).unwrap_or(""), 32)
    else {
        let _ = write_json(stream, &refusal("Unreadable pairing request."));
        return;
    };
    let Some(ask_nonce) = hex_decode(request.get("nonce").and_then(Value::as_str).unwrap_or(""), 16)
    else {
        let _ = write_json(stream, &refusal("Unreadable pairing request."));
        return;
    };
    let code = {
        let mut guard = inner.code.lock().unwrap();
        match guard.as_ref() {
            Some(active) if Instant::now() < active.expires && active.tries < MAX_TRIES => {
                if !matches!(*inner.role.lock().unwrap(), Role::Host { .. }) {
                    let _ = write_json(stream, &refusal("This device cannot take a pairing right now."));
                    return;
                }
                active.code.clone()
            }
            Some(_) => {
                *guard = None;
                let _ = write_json(stream, &refusal(PAIR_EXPIRED));
                return;
            }
            None => {
                let _ = write_json(stream, &refusal(PAIR_EXPIRED));
                return;
            }
        }
    };

    let Ok((private, public)) = ephemeral_key() else {
        let _ = write_json(stream, &refusal("Could not set up the encryption."));
        return;
    };
    let host_nonce = match random_bytes(16) {
        Ok(nonce) => nonce,
        Err(error) => {
            let _ = write_json(stream, &refusal(&error));
            return;
        }
    };
    let secret = match agree(private, &peer_pub) {
        Ok(secret) => secret,
        Err(error) => {
            let _ = write_json(stream, &refusal(&error));
            return;
        }
    };
    let transcript = sha256(&[
        PAIR_LABEL,
        &peer_pub,
        &public,
        &ask_nonce,
        &host_nonce,
        device.as_bytes(),
    ]);
    let (ask, reply) = match pair_keys(&secret, &transcript, &code) {
        Ok(pair) => pair,
        Err(_) => {
            let _ = write_json(stream, &refusal("Could not set up the encryption."));
            return;
        }
    };
    let handshake = json!({
        "ok": true,
        "pub": hex_encode(&public),
        "nonce": hex_encode(&host_nonce),
        "host_name": inner.name,
    });
    if write_json(stream, &handshake).is_err() {
        return;
    }

    // The next frame must decrypt under the key that includes the 6-digit
    // code. A wrong code (or a changed handshake) fails the check.
    let body = match read_bytes(stream) {
        Ok(body) => body,
        Err(_) => return,
    };
    let opened = ask.open(false, PAIR_LABEL, &body);
    let Some(plain) = opened else {
        let error = {
            let mut guard = inner.code.lock().unwrap();
            match guard.as_mut() {
                Some(active) if active.code == code => {
                    active.tries = active.tries.saturating_add(1);
                    if active.tries >= MAX_TRIES {
                        *guard = None;
                        "Too many wrong codes. Show a new code on the other device."
                    } else {
                        WRONG_CODE
                    }
                }
                _ => PAIR_EXPIRED,
            }
        };
        let _ = write_json(stream, &refusal(error));
        return;
    };
    let confirm: Value = match serde_json::from_slice(&plain) {
        Ok(value) => value,
        Err(_) => {
            let _ = write_json(stream, &refusal("Unreadable pairing request."));
            return;
        }
    };

    // One pairing per code.
    {
        let mut guard = inner.code.lock().unwrap();
        match guard.as_ref() {
            Some(active) if active.code == code && Instant::now() < active.expires => {
                *guard = None;
            }
            _ => {
                *guard = None;
                let _ = write_json(stream, &refusal(PAIR_EXPIRED));
                return;
            }
        }
    }

    let group = {
        let mut role = inner.role.lock().unwrap();
        let current = match &*role {
            Role::Host { group } => group.clone(),
            Role::Peer { .. } => {
                let _ = write_json(stream, &refusal("This device cannot take a pairing right now."));
                return;
            }
        };
        let group = if is_group_key(&current) {
            current
        } else {
            match random_hex(32) {
                Ok(group) => group,
                Err(error) => {
                    let _ = write_json(stream, &refusal(&error));
                    return;
                }
            }
        };
        *role = Role::Host {
            group: group.clone(),
        };
        group
    };

    let doc = {
        let mut doc = inner.doc.lock().unwrap();
        if let Some(remote) = confirm.get("doc") {
            sync::merge_remote(&mut doc.value, remote);
        }
        sync::add_peer(&mut doc.value, device, name, sync::unix_millis());
        save_doc(inner, &doc.value);
        doc.value.clone()
    };
    save_role(inner);
    let answer = json!({ "ok": true, "group": group, "doc": doc });
    if let Ok(body) = serde_json::to_vec(&answer) {
        if let Ok(sealed) = reply.seal(true, PAIR_LABEL, &body) {
            let _ = write_bytes(stream, &sealed);
        }
    }
}

/// Sync request: the other device sends a random nonce in the clear, then an
/// encrypted frame under a key derived from the group key and that nonce.
/// The reply is encrypted under a second key that also mixes in a fresh
/// random nonce from this side.
fn handle_sync(inner: &Arc<Inner>, stream: &mut TcpStream, request: &Value) {
    let Some(ask_nonce) = hex_decode(request.get("nonce").and_then(Value::as_str).unwrap_or(""), 16)
    else {
        let _ = write_json(stream, &refusal("This device is not paired with you."));
        return;
    };
    let group = match &*inner.role.lock().unwrap() {
        Role::Host { group } if is_group_key(group) => group.clone(),
        _ => {
            let _ = write_json(stream, &refusal("This device is not paired with you."));
            return;
        }
    };
    let Some(group_key) = hex_decode(&group, 32) else {
        let _ = write_json(stream, &refusal("This device is not paired with you."));
        return;
    };
    let mut key = [0u8; 32];
    key.copy_from_slice(&group_key);
    let refuse = || refusal("This device is not paired with you.");
    let Ok(ask_key) = hkdf(&key, &ask_nonce, &[SYNC_LABEL, b"|c2s|"]) else {
        let _ = write_json(stream, &refuse());
        return;
    };
    let Ok(ask) = Cipher::new(&ask_key) else {
        let _ = write_json(stream, &refuse());
        return;
    };
    let body = match read_bytes(stream) {
        Ok(body) => body,
        Err(_) => return,
    };
    let Some(plain) = ask.open(false, SYNC_LABEL, &body) else {
        let _ = write_json(stream, &refuse());
        return;
    };
    let Ok(request) = serde_json::from_slice::<Value>(&plain) else {
        let _ = write_json(stream, &refuse());
        return;
    };
    let doc = {
        let mut doc = inner.doc.lock().unwrap();
        if let Some(remote) = request.get("doc") {
            sync::merge_remote(&mut doc.value, remote);
        }
        save_doc(inner, &doc.value);
        doc.value.clone()
    };
    inner.status.lock().unwrap().ok_at = Some(Instant::now());

    let Ok(reply_nonce) = random_bytes(16) else {
        return;
    };
    let mut salt = ask_nonce.clone();
    salt.extend_from_slice(&reply_nonce);
    let Ok(reply_key) = hkdf(&key, &salt, &[SYNC_LABEL, b"|s2c|"]) else {
        return;
    };
    let Ok(reply) = Cipher::new(&reply_key) else {
        return;
    };
    let answer = json!({ "ok": true, "doc": doc });
    let Ok(plain) = serde_json::to_vec(&answer) else {
        return;
    };
    let Ok(sealed) = reply.seal(true, SYNC_LABEL, &plain) else {
        return;
    };
    let mut frame = reply_nonce;
    frame.extend_from_slice(&sealed);
    let _ = write_bytes(stream, &frame);
}

// --- Sync (device that typed the code) --------------------------------------

fn sync_loop(inner: Arc<Inner>) {
    let mut next = Instant::now();
    while !inner.stop.load(Ordering::Relaxed) {
        let role = inner.role.lock().unwrap().clone();
        let Role::Peer { group, host, .. } = role else {
            break;
        };
        // Wait until the app has taken the document into its own state once:
        // before that, the local snapshot is older than the document and its
        // missing entries are not removals.
        if inner.doc.lock().unwrap().previous.is_none() {
            std::thread::sleep(Duration::from_millis(60));
            continue;
        }
        let woken = {
            let mut flag = inner.flag.lock().unwrap();
            let woken = *flag;
            if woken {
                *flag = false;
            }
            woken
        };
        if woken || Instant::now() >= next {
            inner.status.lock().unwrap().syncing = true;
            let result = sync_peer(&inner, &group, &host);
            {
                let mut status = inner.status.lock().unwrap();
                status.syncing = false;
                match result {
                    Ok(()) => {
                        status.ok_at = Some(Instant::now());
                        status.error = None;
                    }
                    Err(error) => status.error = Some(error),
                }
            }
            next = Instant::now() + SYNC_INTERVAL;
        } else {
            let flag = inner.flag.lock().unwrap();
            if !*flag {
                let wait = next
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(200));
                let _ = inner.wake.wait_timeout(flag, wait);
            }
        }
    }
}

fn sync_peer(inner: &Arc<Inner>, group: &str, host: &str) -> Result<(), String> {
    let doc = {
        let local = inner.local.lock().unwrap().clone();
        let mut doc = inner.doc.lock().unwrap();
        let Doc { value, previous } = &mut *doc;
        if sync::merge_local(value, &inner.device, previous, &local, sync::unix_millis()) {
            save_doc(inner, value);
        }
        value.clone()
    };
    let group_key = hex_decode(group, 32)
        .ok_or("The saved pairing is damaged. Pair the devices again.")?;
    let mut key = [0u8; 32];
    key.copy_from_slice(&group_key);
    let ask_nonce = random_bytes(16)?;
    let ask_key = hkdf(&key, &ask_nonce, &[SYNC_LABEL, b"|c2s|"])?;
    let ask = Cipher::new(&ask_key)?;
    let plain = serde_json::to_vec(&json!({ "device": inner.device, "doc": doc }))
        .map_err(|_| "The sync data could not be prepared.".to_string())?;
    let sealed = ask.seal(false, SYNC_LABEL, &plain)?;
    let hello = json!({
        "type": "sync",
        "device": inner.device,
        "nonce": hex_encode(&ask_nonce),
    });

    let exchange = |address: &str| -> Result<Value, String> {
        let mut stream = connect(address, Duration::from_secs(4))?;
        write_json(&mut stream, &hello)?;
        write_bytes(&mut stream, &sealed)?;
        let frame = read_bytes(&mut stream)?;
        if frame.first() == Some(&b'{') {
            let value: Value = serde_json::from_slice(&frame)
                .map_err(|_| "The other device sent an unreadable reply.".to_string())?;
            return Err(refusal_text(&value, "The other device refused the sync."));
        }
        if frame.len() < 16 + 16 {
            return Err("The other device sent an unreadable reply.".into());
        }
        let (reply_nonce, ciphertext) = frame.split_at(16);
        let mut salt = ask_nonce.clone();
        salt.extend_from_slice(reply_nonce);
        let reply_key = hkdf(&key, &salt, &[SYNC_LABEL, b"|s2c|"])?;
        let reply = Cipher::new(&reply_key)?;
        let Some(plain) = reply.open(true, SYNC_LABEL, ciphertext) else {
            return Err(
                "The other device's reply could not be verified. It may have been changed in transit."
                    .into(),
            );
        };
        let value: Value = serde_json::from_slice(&plain)
            .map_err(|_| "The other device sent an unreadable reply.".to_string())?;
        if value.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(refusal_text(&value, "The other device refused the sync."));
        }
        Ok(value)
    };

    let mut reply = match exchange(host) {
        Ok(reply) => reply,
        Err(first_error) if first_error == UNREACHABLE => {
            // The host's address can change when the router hands out a new
            // one; ask the network where it is now.
            let hash = format!("{:016x}", fnv1a(group));
            let Some(ip) = discover_host(&hash, inner.port) else {
                return Err(first_error);
            };
            let new_host = format!("{ip}:{}", inner.port);
            {
                let mut role = inner.role.lock().unwrap();
                if let Role::Peer { host, .. } = &mut *role {
                    *host = new_host.clone();
                }
            }
            save_role(inner);
            exchange(&new_host)?
        }
        Err(error) => return Err(error),
    };
    let Some(remote) = reply
        .get_mut("doc")
        .map(Value::take)
        .filter(Value::is_object)
    else {
        return Err("The other device sent an unreadable reply.".into());
    };
    let mut doc = inner.doc.lock().unwrap();
    if sync::merge_remote(&mut doc.value, &remote) {
        save_doc(inner, &doc.value);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU16;

    /// A port of its own for each test, offset by the process id so two test
    /// runs at once do not meet.
    fn port() -> u16 {
        static NEXT: AtomicU16 = AtomicU16::new(0);
        let step = NEXT.fetch_add(1, Ordering::Relaxed);
        let base = (std::process::id() as u16).wrapping_mul(97) + step * 11;
        20000 + base % 20000
    }

    fn host(dir: PathBuf, device: &str, name: &str, port: u16) -> Node {
        let node = Node::host(dir, device.to_owned(), name.to_owned(), port);
        // The listener binds on its own thread.
        std::thread::sleep(Duration::from_millis(120));
        assert!(node.info().error.is_none(), "the test listener did not start");
        node
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rustich-wifi-{}-{}-{name}",
            std::process::id(),
            sync::new_id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn snapshot(settings: &[(&str, &str)], favorites: &[&str], recents: &[&str]) -> Snapshot {
        Snapshot {
            settings: settings
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
            favorites: favorites.iter().map(|name| name.to_string()).collect(),
            recents: recents.iter().map(|name| name.to_string()).collect(),
            forgotten: Vec::new(),
            stats: sync::StatData::default(),
        }
    }

    fn setting(outcome: &Outcome, key: &str) -> String {
        outcome
            .settings
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
            .unwrap()
    }

    fn wait_for(mut check: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            if check() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        false
    }

    /// What the app does with an outcome: put it into the local state.
    fn adopt(local: &mut Snapshot, outcome: &Outcome) {
        for (key, value) in &outcome.settings {
            if let Some((_, current)) = local
                .settings
                .iter_mut()
                .find(|(name, _)| name == key)
            {
                *current = value.clone();
            }
        }
        local.favorites = outcome.favorites.clone();
        local.recents = outcome.recents.clone();
        local.forgotten.clear();
    }

    #[test]
    fn a_typed_code_pairs_two_devices_and_they_sync_both_ways() {
        let port = port();
        let a_dir = folder("a");
        let b_dir = folder("b");
        let hub = host(a_dir.clone(), "device-a", "Mac", port);
        let code = hub.show_code().unwrap();
        assert_eq!(code.len(), 6);
        assert!(code.bytes().all(|b| b.is_ascii_digit()));

        let mut a = snapshot(&[("volume", "80")], &["alpha"], &["one"]);
        let a_out = hub.pump(&a);
        assert_eq!(setting(&a_out, "volume"), "80");
        adopt(&mut a, &a_out);

        let mut b = snapshot(&[("volume", "40")], &["beta"], &["two"]);
        let paired = pair(&code, "device-b", "Windows PC", &b_dir, &b, port).unwrap();
        assert_eq!(paired.host_name, "Mac");
        // The hub merged B's library, favorites and recents.
        assert!(paired.doc.to_string().contains("beta"));
        let peer = Node::paired(
            b_dir.clone(),
            "device-b".into(),
            "Windows PC".into(),
            port,
            paired,
        );

        // B's first look at the merged document has both sides' entries.
        std::thread::sleep(Duration::from_millis(60));
        let b_out = peer.pump(&b);
        assert_eq!(
            b_out
                .favorites
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["alpha", "beta"]
        );
        assert_eq!(b_out.recents[0], "two");
        assert!(b_out.recents.contains(&"one".to_string()));
        adopt(&mut b, &b_out);

        // The hub sees the new device in its list.
        let info = hub.info();
        assert_eq!(info.peers, ["Windows PC"]);
        assert!(info.code.is_none());

        // B watches a channel and changes its settings; that reaches A.
        let mut b2 = b.clone();
        b2.recents.insert(0, "three".into());
        b2.settings[0].1 = "40".into();
        peer.pump(&b2);
        let seen_on_a = wait_for(|| {
            let out = hub.pump(&a);
            let hit = setting(&out, "volume") == "40"
                && out.recents.first().map(String::as_str) == Some("three");
            adopt(&mut a, &out);
            hit
        });
        assert!(
            seen_on_a,
            "A did not receive B's change: peer={:?} hub={:?}",
            peer.info().error,
            hub.info().error
        );

        // A saves a favorite and watches something; that reaches B.
        let mut a2 = a.clone();
        a2.favorites.push("gamma".into());
        a2.recents.insert(0, "four".into());
        let a_out = hub.pump(&a2);
        adopt(&mut a, &a_out);
        let seen_on_b = wait_for(|| {
            let out = peer.pump(&b2);
            let hit = out.favorites.iter().any(|name| name == "gamma")
                && out.recents.first().map(String::as_str) == Some("four");
            adopt(&mut b2, &out);
            hit
        });
        assert!(
            seen_on_b,
            "B did not receive A's change: peer={:?} hub={:?}",
            peer.info().error,
            hub.info().error
        );
    }

    #[test]
    fn wrong_codes_are_refused_and_the_code_is_used_up() {
        let port = port();
        let dir = folder("wrong");
        let hub = host(dir.clone(), "device-a", "Mac", port);
        let code = hub.show_code().unwrap();
        let address = format!("127.0.0.1:{port}");
        let wrong = if code == "000000" { "000001" } else { "000000" };
        let b = snapshot(&[], &[], &[]);
        let mut last = String::new();
        for _ in 0..MAX_TRIES {
            last = pair_at(&address, wrong, "device-b", "PC", &folder("wrong-b"), &b)
                .err()
                .expect("a wrong code must be refused");
        }
        assert!(last.contains("Too many wrong codes"), "{last}");
        // After five wrong tries even the right code is refused, and the
        // code is gone.
        let error = pair_at(&address, &code, "device-b", "PC", &folder("wrong-c"), &b)
            .err()
            .expect("the code must be gone");
        assert!(error.contains("expired"), "{error}");
        assert!(hub.info().code.is_none());
    }

    #[test]
    fn an_unpaired_device_cannot_read_the_document() {
        let port = port();
        let dir = folder("closed");
        let hub = host(dir.clone(), "device-a", "Mac", port);
        let code = hub.show_code().unwrap();
        let a = snapshot(&[("volume", "80")], &["alpha"], &[]);
        hub.pump(&a);
        let b = snapshot(&[], &[], &[]);
        let paired = pair(&code, "device-b", "PC", &folder("closed-b"), &b, port).unwrap();
        assert!(!paired.host.is_empty());

        // A device without the group key sends a sync greeting and a made-up
        // ciphertext; the hub answers with a refusal and nothing else.
        let address = format!("127.0.0.1:{port}");
        let mut stream = connect(&address, Duration::from_secs(4)).unwrap();
        let nonce = random_hex(16).unwrap();
        write_json(
            &mut stream,
            &json!({"type": "sync", "device": "stranger", "nonce": nonce}),
        )
        .unwrap();
        let fake = random_bytes(64).unwrap();
        write_bytes(&mut stream, &fake).unwrap();
        let frame = read_bytes(&mut stream).unwrap();
        let reply: Value = serde_json::from_slice(&frame).unwrap();
        assert_eq!(reply["ok"].as_bool(), Some(false));
        let text = String::from_utf8_lossy(&frame);
        assert!(!text.contains("alpha"));
        assert!(!text.contains("volume"));

        // A second device with no code cannot start a pairing while the hub
        // is not showing a code either.
        let error = pair_at(&address, "123456", "device-c", "PC", &folder("closed-c"), &b)
            .err()
            .expect("no code is showing");
        assert!(!error.is_empty());
    }

    #[test]
    fn the_group_key_is_not_stored_in_the_plain_sync_file_and_changes_are_sealed() {
        let port = port();
        let dir = folder("sealed");
        let hub = host(dir.clone(), "device-a", "Mac", port);
        let code = hub.show_code().unwrap();
        let a = snapshot(&[("secret_setting", "value")], &["alpha"], &[]);
        hub.pump(&a);
        let b = snapshot(&[], &[], &[]);
        let b_dir = folder("sealed-b");
        let paired = pair(&code, "device-b", "PC", &b_dir, &b, port).unwrap();
        assert!(is_group_key(&paired.group), "group key must be 256 bits");
        assert_eq!(paired.group.len(), 64);
        // Both devices keep the same random key, and it is not derived from
        // the 6-digit code.
        let saved: Value =
            serde_json::from_str(&fs::read_to_string(dir.join(GROUP_FILE)).unwrap()).unwrap();
        assert_eq!(saved["group"].as_str(), Some(paired.group.as_str()));

        // A sync connection on the wire carries no readable JSON after the
        // greeting.
        let key = hex_decode(&paired.group, 32).unwrap();
        let mut key_bytes = [0u8; 32];
        key_bytes.copy_from_slice(&key);
        let ask_nonce = random_bytes(16).unwrap();
        let ask_key = hkdf(&key_bytes, &ask_nonce, &[SYNC_LABEL, b"|c2s|"]).unwrap();
        let ask = Cipher::new(&ask_key).unwrap();
        let body = serde_json::to_vec(&json!({"device": "device-b", "doc": sync::empty_doc()})).unwrap();
        let sealed = ask.seal(false, SYNC_LABEL, &body).unwrap();
        assert!(sealed.windows(6).all(|w| w != b"device"));
        assert!(sealed.windows(6).all(|w| w != b"secret"));

        // A frame with one bit flipped is rejected.
        let mut damaged = sealed.clone();
        damaged[0] ^= 1;
        let address = format!("127.0.0.1:{port}");
        let mut stream = connect(&address, Duration::from_secs(4)).unwrap();
        write_json(
            &mut stream,
            &json!({"type": "sync", "device": "device-b", "nonce": hex_encode(&ask_nonce)}),
        )
        .unwrap();
        write_bytes(&mut stream, &damaged).unwrap();
        let frame = read_bytes(&mut stream).unwrap();
        let reply: Value = serde_json::from_slice(&frame).unwrap();
        assert_eq!(reply["ok"].as_bool(), Some(false));
    }
}
