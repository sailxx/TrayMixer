#[path = "remote_dialogs.rs"]
mod dialogs;
#[path = "remote_identity.rs"]
mod identity;

pub use dialogs::{pair_dialog, settings_dialog};

use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, Write},
    mem::size_of,
    net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket},
    os::windows::io::{AsRawSocket, RawSocket},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use hmac::{Hmac, Mac};
use schannel::tls_stream::{Builder as TlsBuilder, TlsStream};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use socket2::{Domain, Protocol, Socket, Type};
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_BUFFER_OVERFLOW, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HANDLE, HWND,
            LPARAM, WAIT_OBJECT_0, WPARAM,
        },
        NetworkManagement::{IpHelper::*, Ndis::IfOperStatusUp},
        Networking::WinSock::*,
        System::{
            Registry::*,
            SystemInformation::{ComputerNameNetBIOS, GetComputerNameExW},
            Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects},
        },
        UI::WindowsAndMessaging::{PostMessageW, WM_APP},
    },
    core::{PCWSTR, PWSTR, w},
};

use identity::{IdentityData, Result, new_saved, random};

pub const REMOTE_EVENT: u32 = WM_APP + 28;
const PORT: u16 = 52715;
const DISCOVERY_REQUEST: &[u8] = b"TrayMixer/2 discover";
const CONFIG: PCWSTR = w!("Software\\TrayMixer");
const IDENTITY: PCWSTR = w!("AndroidRemoteIdentityV2");
const LEGACY_IDENTITY: PCWSTR = w!("AndroidRemoteIdentity");
const MAX_CLIENTS: usize = 8;
const MAX_LINE_UNITS: usize = 4095;
const PAIRING_UI_TIMEOUT: Duration = Duration::from_secs(58);

pub struct Remote {
    window: HWND,
    computer: String,
    server: Option<Server>,
    startup_error: Option<String>,
}

impl Remote {
    pub fn load(window: HWND) -> Self {
        let mut remote = Self {
            window,
            computer: computer_name(),
            server: None,
            startup_error: None,
        };
        if let Err(error) = remote.load_saved() {
            remote.startup_error = Some(error.to_string());
        }
        remote
    }

    fn load_saved(&mut self) -> Result<()> {
        if let Some(saved) = read_setting(IDENTITY)? {
            self.server = Some(self.start(&saved)?);
        } else if read_setting(LEGACY_IDENTITY)?.is_some() {
            // Legacy pairing secrets were shared with clients, so replace that identity.
            self.enable()?;
        }
        Ok(())
    }

    fn start(&self, saved: &[u8]) -> Result<Server> {
        let addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PORT);
        Server::start(self.window, self.computer.clone(), addr, || {
            IdentityData::from_saved(saved)
        })
    }

    fn enable(&mut self) -> Result<()> {
        let saved = match read_setting(IDENTITY)? {
            Some(saved) => saved,
            None => new_saved()?,
        };
        let server = self.start(&saved)?;
        erase_setting(LEGACY_IDENTITY)?;
        write_setting(&saved)?;
        self.server = Some(server);
        Ok(())
    }

    fn disable(&mut self) -> Result<()> {
        erase_setting(LEGACY_IDENTITY)?;
        erase_setting(IDENTITY)?;
        self.server = None;
        Ok(())
    }

    pub fn toggle(&mut self) {
        let result = if self.enabled() {
            self.disable()
        } else {
            self.enable()
        };
        self.startup_error = result.err().map(|error| error.to_string());
    }

    pub fn enabled(&self) -> bool {
        self.server.is_some()
    }

    pub fn startup_error(&self) -> Option<&str> {
        self.startup_error.as_deref()
    }

    pub fn address(&self) -> String {
        match first_local_address() {
            Some(ip) => format!("{}  ·  {ip}", self.computer),
            None => self.computer.clone(),
        }
    }

    pub fn next_event(&self) -> Option<RemoteEvent> {
        self.server.as_ref()?.events.try_recv().ok()
    }
}

pub enum RemoteEvent {
    Pairing(PairingRequest),
    Command(CommandRequest),
}

pub struct PairingRequest {
    pub code: String,
    pub address: String,
    deadline: Instant,
    stream: TcpStream,
    server: Arc<Shared>,
    decision: Sender<bool>,
}

impl PairingRequest {
    pub fn alive(&self) -> bool {
        !self.server.stopping.load(Ordering::Acquire)
            && !self.remaining().is_zero()
            && socket_alive(&self.stream)
    }

    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    pub fn approve(self, accept: bool) {
        let _ = self.decision.send(accept && self.alive());
    }
}

pub struct CommandRequest {
    pub command: Value,
    computer: Arc<str>,
    decision: Sender<Value>,
}

impl CommandRequest {
    pub fn reply(self, answer: Value) {
        let _ = self.decision.send(answer);
    }

    pub fn fulfill(self, controls: &mut impl RemoteControls) {
        let reply = handle_command(&self.computer, &self.command, controls);
        self.reply(reply);
    }
}

pub enum VolumeAction {
    Read,
    Set(u8),
    ToggleMute,
}

pub struct RemoteAudio {
    pub value: u32,
    pub muted: bool,
}

pub struct RemoteDisplay {
    pub id: String,
    pub name: String,
    pub value: i32,
}

pub enum RemoteMediaAction {
    Previous,
    Next,
    Toggle,
    Play,
    Pause,
    Seek(i64),
}

pub struct RemoteMedia {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    pub duration: i64,
    pub position: i64,
    pub seek: bool,
    pub toggle: bool,
    pub previous: bool,
    pub next: bool,
}

pub trait RemoteControls {
    fn audio(&mut self, action: VolumeAction) -> Option<RemoteAudio>;
    fn set_brightness(&mut self, id: &str, value: u8) -> bool;
    fn displays(&mut self) -> Vec<RemoteDisplay>;
    fn media(&mut self, action: Option<RemoteMediaAction>) -> (Option<RemoteMedia>, bool);
}

fn handle_command(computer: &str, command: &Value, controls: &mut impl RemoteControls) -> Value {
    let action = command["action"].as_str().unwrap_or_default();
    let value = command["value"]
        .as_u64()
        .filter(|value| *value <= 100)
        .map(|value| value as u8);
    let fast = command["fast"].as_bool().unwrap_or_default();
    let mut error = None;
    if action == "brightness" {
        let id = command["id"].as_str().unwrap_or_default();
        if !value.is_some_and(|value| controls.set_brightness(id, value)) {
            error = Some("brightness");
        }
        if fast {
            return json!({ "error": error });
        }
    }

    let volume_action = match (action, value) {
        ("mute", _) => VolumeAction::ToggleMute,
        ("volume", Some(value)) => VolumeAction::Set(value),
        ("volume", None) => {
            error = Some("volume");
            VolumeAction::Read
        }
        _ => VolumeAction::Read,
    };
    let audio = controls.audio(volume_action);
    if matches!(action, "mute" | "volume") && audio.is_none() {
        error = Some("volume");
    }
    if fast && action == "volume" {
        return json!({ "error": error });
    }
    let audio = audio.map(|audio| json!({"value": audio.value, "muted": audio.muted}));

    let displays: Vec<_> = controls
        .displays()
        .into_iter()
        .map(|d| json!({"id": d.id, "name": d.name, "value": d.value}))
        .collect();
    let media_action = match action {
        "previous" => Some(RemoteMediaAction::Previous),
        "next" => Some(RemoteMediaAction::Next),
        "toggle" => Some(RemoteMediaAction::Toggle),
        "play" => Some(RemoteMediaAction::Play),
        "pause" => Some(RemoteMediaAction::Pause),
        "seek" => Some(RemoteMediaAction::Seek(
            command["position"].as_i64().unwrap_or(-1),
        )),
        _ => None,
    };
    let media_requested = media_action.is_some();
    let (media, media_ok) = controls.media(media_action);
    if media_requested && !media_ok {
        error = Some("media");
    }
    let media = media.map(|media| {
        json!({
            "title": limit_title(&media.title),
            "artist": limit_title(&media.artist),
            "playing": media.playing,
            "duration": media.duration,
            "position": media.position,
            "seek": media.seek,
            "toggle": media.toggle,
            "previous": media.previous,
            "next": media.next,
        })
    });
    json!({"pc": computer, "audio": audio, "displays": displays, "media": media, "error": error})
}

fn limit_title(text: &str) -> &str {
    let mut length = 0;
    for (offset, ch) in text.char_indices() {
        length += ch.len_utf16();
        if length > 512 {
            return &text[..offset];
        }
    }
    text
}

struct Server {
    events: Receiver<RemoteEvent>,
    shared: Arc<Shared>,
    stopped_event: Arc<Event>,
    reactor: Option<JoinHandle<()>>,
    #[cfg(test)]
    address: SocketAddr,
}

impl Server {
    fn start(
        window: HWND,
        computer: String,
        addr: SocketAddrV4,
        identity: impl FnOnce() -> Result<IdentityData>,
    ) -> Result<Self> {
        let listener = exclusive_socket(Type::STREAM, Protocol::TCP, addr)?;
        listener.listen(MAX_CLIENTS as i32)?;
        let listener: TcpListener = listener.into();
        let address = listener.local_addr()?;
        let udp_address = SocketAddrV4::new(*addr.ip(), address.port());
        let discovery: UdpSocket =
            exclusive_socket(Type::DGRAM, Protocol::UDP, udp_address)?.into();
        let listener_event = SocketEvent::new(&listener, FD_ACCEPT)?;
        let discovery_event = SocketEvent::new(&discovery, FD_READ)?;
        let stopped_event = Arc::new(Event::new()?);
        let (sender, events) = mpsc::channel();
        let shared = Arc::new(Shared {
            window: window.0 as usize,
            computer: Arc::from(computer),
            identity: identity()?,
            sender,
            clients: Mutex::new(HashMap::with_capacity(MAX_CLIENTS)),
            pairing: Mutex::new(PairingState {
                pending: false,
                last: None,
            }),
            stopping: AtomicBool::new(false),
        });
        let worker_shared = Arc::clone(&shared);
        let worker_stop = Arc::clone(&stopped_event);
        let reactor = thread::Builder::new()
            .name("traymixer-remote".into())
            .spawn(move || {
                let events = [
                    worker_stop.handle(),
                    listener_event.handle(),
                    discovery_event.handle(),
                ];
                let announce = format!("TrayMixer/2 {}", worker_shared.computer);
                loop {
                    let ready = unsafe { WaitForMultipleObjects(&events, false, INFINITE) }.0;
                    match ready.wrapping_sub(WAIT_OBJECT_0.0) {
                        1 => {
                            if let Err(error) = listener_event
                                .reset(&listener)
                                .and_then(|_| accept_pending(&worker_shared, &listener))
                            {
                                debug_error(&error);
                                break;
                            }
                        }
                        2 => {
                            if let Err(error) = discovery_event
                                .reset(&discovery)
                                .and_then(|_| discover_pending(&discovery, &announce))
                            {
                                debug_error(&error);
                                break;
                            }
                        }
                        _ => break,
                    }
                }
            })?;
        Ok(Self {
            events,
            shared,
            stopped_event,
            reactor: Some(reactor),
            #[cfg(test)]
            address,
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::Release);
        let _ = unsafe { SetEvent(self.stopped_event.handle()) };
        if let Some(reactor) = self.reactor.take() {
            let _ = reactor.join();
        }
        for stream in lock(&self.shared.clients).values() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

struct Shared {
    window: usize,
    computer: Arc<str>,
    identity: IdentityData,
    sender: Sender<RemoteEvent>,
    clients: Mutex<HashMap<RawSocket, TcpStream>>,
    pairing: Mutex<PairingState>,
    stopping: AtomicBool,
}

impl Shared {
    fn submit(&self, event: RemoteEvent) -> Result<()> {
        if self.stopping.load(Ordering::Acquire) {
            return Err("Remote is disabled".into());
        }
        self.sender.send(event).map_err(|_| "Remote is disabled")?;
        if self.window != 0 {
            unsafe {
                PostMessageW(
                    Some(HWND(self.window as _)),
                    REMOTE_EVENT,
                    WPARAM(0),
                    LPARAM(0),
                )?;
            }
        }
        Ok(())
    }
}

struct PairingState {
    pending: bool,
    last: Option<Instant>,
}

struct PairingSlot<'a>(&'a Mutex<PairingState>);

impl Drop for PairingSlot<'_> {
    fn drop(&mut self) {
        lock(self.0).pending = false;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

struct Event(usize);

impl Event {
    fn new() -> io::Result<Self> {
        let handle =
            unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(io::Error::other)?;
        Ok(Self(handle.0 as usize))
    }

    fn handle(&self) -> HANDLE {
        HANDLE(self.0 as _)
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.handle()) };
    }
}

struct SocketEvent(Event);

impl SocketEvent {
    fn new(socket: &impl AsRawSocket, mask: u32) -> io::Result<Self> {
        let event = Self(Event::new()?);
        let result = unsafe {
            WSAEventSelect(
                raw_socket(socket),
                Some(WSAEVENT(event.0.0 as isize)),
                mask as i32,
            )
        };
        socket_result(result)?;
        Ok(event)
    }

    fn handle(&self) -> HANDLE {
        self.0.handle()
    }

    fn reset(&self, socket: &impl AsRawSocket) -> io::Result<()> {
        let mut network = WSANETWORKEVENTS::default();
        socket_result(unsafe {
            WSAEnumNetworkEvents(
                raw_socket(socket),
                WSAEVENT(self.0.0 as isize),
                &mut network,
            )
        })
    }
}

fn exclusive_socket(kind: Type, protocol: Protocol, addr: SocketAddrV4) -> io::Result<Socket> {
    let socket = Socket::new(Domain::IPV4, kind, Some(protocol))?;
    socket_result(unsafe {
        setsockopt(
            raw_socket(&socket),
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            Some(&1_i32.to_ne_bytes()),
        )
    })?;
    socket.bind(&SocketAddr::V4(addr).into())?;
    Ok(socket)
}

fn raw_socket(socket: &impl AsRawSocket) -> SOCKET {
    SOCKET(socket.as_raw_socket() as usize)
}

fn socket_result(result: i32) -> io::Result<()> {
    if result == SOCKET_ERROR {
        Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }.0))
    } else {
        Ok(())
    }
}

fn accept_pending(shared: &Arc<Shared>, listener: &TcpListener) -> io::Result<()> {
    // Bound a single batch so shutdown and discovery can run during a burst.
    for _ in 0..MAX_CLIENTS {
        let (stream, peer) = match listener.accept() {
            Ok(client) => client,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => continue,
            Err(error) => return Err(error),
        };
        let SocketAddr::V4(peer) = peer else { continue };
        if !is_local(*peer.ip()) || shared.stopping.load(Ordering::Acquire) {
            continue;
        }
        let mut clients = lock(&shared.clients);
        if clients.len() >= MAX_CLIENTS {
            continue;
        }
        // Winsock copies the listener's event selection to accepted sockets.
        if socket_result(unsafe { WSAEventSelect(raw_socket(&stream), None, 0) }).is_err()
            || stream.set_nonblocking(false).is_err()
        {
            continue;
        }
        let Ok(backstop) = stream.try_clone() else {
            continue;
        };
        let id = backstop.as_raw_socket();
        clients.insert(id, backstop);
        let shared = Arc::clone(shared);
        if thread::Builder::new()
            .name("traymixer-remote-client".into())
            .spawn(move || {
                if let Err(error) = serve(&shared, stream, *peer.ip()) {
                    debug_error(&*error);
                }
                lock(&shared.clients).remove(&id);
            })
            .is_err()
        {
            clients.remove(&id);
        }
    }
    Ok(())
}

fn discover_pending(discovery: &UdpSocket, announce: &str) -> io::Result<()> {
    // One extra byte distinguishes an exact request from a truncated longer datagram.
    let mut bytes = [0; DISCOVERY_REQUEST.len() + 1];
    for _ in 0..MAX_CLIENTS {
        match discovery.recv_from(&mut bytes) {
            Ok((size, SocketAddr::V4(peer)))
                if is_local(*peer.ip()) && &bytes[..size] == DISCOVERY_REQUEST =>
            {
                let _ = discovery.send_to(announce.as_bytes(), peer);
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) if matches!(error.raw_os_error(), Some(code) if code == WSAECONNRESET.0 || code == WSAEMSGSIZE.0) =>
                {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn is_local(address: Ipv4Addr) -> bool {
    address.is_loopback() || address.is_private() || address.is_link_local()
}

fn socket_alive(stream: &TcpStream) -> bool {
    let raw = raw_socket(stream);
    let mut poll = WSAPOLLFD {
        fd: raw,
        events: POLLRDNORM,
        revents: WSAPOLL_EVENT_FLAGS(0),
    };
    let result = unsafe { WSAPoll(&mut poll, 1, 0) };
    if result == 0 {
        return true;
    }
    if result < 0 || (poll.revents & (POLLERR | POLLHUP | POLLNVAL)).0 != 0 {
        return false;
    }
    let mut available = 0;
    unsafe { ioctlsocket(raw, FIONREAD, &mut available) == 0 && available != 0 }
}

type Channel = BufReader<TlsStream<TcpStream>>;

fn serve(shared: &Arc<Shared>, stream: TcpStream, peer: Ipv4Addr) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    stream.set_nodelay(true)?;
    let secure = TlsBuilder::new().accept(shared.identity.credentials.clone(), stream)?;
    let mut io = BufReader::with_capacity(1024, secure);
    let Some(login) = read_line(&mut io)? else {
        return Ok(());
    };
    if login == "pair" {
        return pair(shared, &mut io, peer);
    }
    let supplied = decode(&login)?;
    if !valid_credential(&shared.identity.token, &supplied) {
        return send_json(&mut io, &json!({"error": "pairing"}));
    }
    send_json(&mut io, &json!({"ok": true}))?;

    while !shared.stopping.load(Ordering::Acquire) {
        let Some(line) = read_line(&mut io)? else {
            break;
        };
        let command = read_json(&line, 12)?;
        let (decision, reply) = mpsc::channel();
        shared.submit(RemoteEvent::Command(CommandRequest {
            command,
            computer: Arc::clone(&shared.computer),
            decision,
        }))?;
        let answer = reply.recv_timeout(Duration::from_secs(8))?;
        send_json(&mut io, &answer)?;
    }
    Ok(())
}

fn pair(shared: &Arc<Shared>, io: &mut Channel, peer: Ipv4Addr) -> Result<()> {
    let server_nonce: [u8; 32] = random()?;
    send_json(
        io,
        &json!({"commitment": BASE64.encode(Sha256::digest(server_nonce))}),
    )?;
    let Some(line) = read_line(io)? else {
        return Ok(());
    };
    let request = read_json(&line, 8)?;
    let phone_nonce = decode(request["nonce"].as_str().unwrap_or_default())?;
    let phone_nonce: [u8; 32] = phone_nonce
        .try_into()
        .map_err(|_| "Invalid phone pairing nonce")?;
    let Some(_pairing) = claim_pairing(&shared.pairing) else {
        return send_json(io, &json!({"error": "busy"}));
    };
    let code = pairing_code(&shared.identity.pin, &server_nonce, &phone_nonce);
    send_json(
        io,
        &json!({"nonce": BASE64.encode(server_nonce), "pc": &*shared.computer}),
    )?;
    let (decision, accepted) = mpsc::channel();
    let peer_socket = io.get_ref().get_ref();
    shared.submit(RemoteEvent::Pairing(PairingRequest {
        code,
        address: peer.to_string(),
        deadline: Instant::now() + PAIRING_UI_TIMEOUT,
        stream: peer_socket.try_clone()?,
        server: Arc::clone(shared),
        decision,
    }))?;
    if !accepted
        .recv_timeout(Duration::from_secs(62))
        .unwrap_or(false)
        || shared.stopping.load(Ordering::Acquire)
        || !socket_alive(peer_socket)
    {
        return send_json(io, &json!({"error": "denied"}));
    }
    let token = credential(&shared.identity.token, &random()?);
    send_json(io, &json!({"token": BASE64.encode(token)}))
}

fn claim_pairing(pairing: &Mutex<PairingState>) -> Option<PairingSlot<'_>> {
    let mut state = lock(pairing);
    let now = Instant::now();
    if state.pending
        || state
            .last
            .is_some_and(|last| now - last < Duration::from_secs(3))
    {
        return None;
    }
    state.pending = true;
    state.last = Some(now);
    Some(PairingSlot(pairing))
}

fn pairing_code(pin: &[u8; 32], server_nonce: &[u8; 32], phone_nonce: &[u8; 32]) -> String {
    let mut hash = Sha256::new();
    hash.update(pin);
    hash.update(server_nonce);
    hash.update(phone_nonce);
    let digest = hash.finalize();
    let number = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    format!("{:06}", number % 1_000_000)
}

fn credential(key: &[u8; 32], id: &[u8; 16]) -> [u8; 48] {
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(key) else {
        unreachable!("HMAC-SHA-256 accepts a 32-byte key");
    };
    mac.update(id);
    let mut credential = [0; 48];
    credential[..16].copy_from_slice(id);
    credential[16..].copy_from_slice(&mac.finalize().into_bytes());
    credential
}

fn valid_credential(key: &[u8; 32], token: &[u8]) -> bool {
    if token.len() != 48 {
        return false;
    }
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(key) else {
        return false;
    };
    mac.update(&token[..16]);
    mac.verify_slice(&token[16..]).is_ok()
}

fn decode(value: &str) -> std::result::Result<Vec<u8>, base64::DecodeError> {
    if value.bytes().any(|byte| byte.is_ascii_whitespace()) {
        let compact: Vec<_> = value
            .bytes()
            .filter(|byte| !byte.is_ascii_whitespace())
            .collect();
        BASE64.decode(compact)
    } else {
        BASE64.decode(value)
    }
}

fn read_line(reader: &mut impl BufRead) -> Result<Option<String>> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(None);
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let length = newline.unwrap_or(available.len());
        if line.len() + length > MAX_LINE_UNITS * 3 {
            return Err("Remote request too long".into());
        }
        line.extend_from_slice(&available[..length]);
        reader.consume(length + usize::from(newline.is_some()));
        if newline.is_some() {
            let line = String::from_utf8(line)?;
            if line.encode_utf16().count() > MAX_LINE_UNITS {
                return Err("Remote request too long".into());
            }
            return Ok(Some(line));
        }
    }
}

fn read_json(line: &str, max_depth: usize) -> Result<Value> {
    fn fits(value: &Value, depth: usize) -> bool {
        match value {
            Value::Array(values) => depth != 0 && values.iter().all(|value| fits(value, depth - 1)),
            Value::Object(values) => {
                depth != 0 && values.values().all(|value| fits(value, depth - 1))
            }
            _ => true,
        }
    }
    let command = serde_json::from_str::<Value>(line)?;
    if !command.is_object() || !fits(&command, max_depth) {
        return Err("Invalid remote command".into());
    }
    Ok(command)
}

fn send_json(channel: &mut Channel, value: &Value) -> Result<()> {
    let stream = channel.get_mut();
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    stream.write_all(&line)?;
    stream.flush()?;
    Ok(())
}

fn debug_error(error: &dyn std::error::Error) {
    #[cfg(debug_assertions)]
    eprintln!("TrayMixer remote: {error}");
    #[cfg(not(debug_assertions))]
    let _ = error;
}

fn read_setting(name: PCWSTR) -> Result<Option<Vec<u8>>> {
    let mut size = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            CONFIG,
            name,
            RRF_RT_REG_BINARY,
            None,
            None,
            Some(&mut size),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    status.ok()?;
    if size == 0 || size > 1_048_576 {
        return Err("Invalid remote identity size".into());
    }
    let mut result = vec![0; size as usize];
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            CONFIG,
            name,
            RRF_RT_REG_BINARY,
            None,
            Some(result.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .ok()?;
    }
    result.truncate(size as usize);
    Ok(Some(result))
}

fn write_setting(identity: &[u8]) -> Result<()> {
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            CONFIG,
            IDENTITY,
            REG_BINARY.0,
            Some(identity.as_ptr().cast()),
            identity.len().try_into()?,
        )
        .ok()?;
    }
    Ok(())
}

fn erase_setting(name: PCWSTR) -> Result<()> {
    let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, CONFIG, name) };
    if status != ERROR_FILE_NOT_FOUND {
        status.ok()?;
    }
    Ok(())
}

fn computer_name() -> String {
    let mut name = [0; 256];
    let mut length = name.len() as u32;
    unsafe {
        GetComputerNameExW(
            ComputerNameNetBIOS,
            Some(PWSTR(name.as_mut_ptr())),
            &mut length,
        )
    }
    .map(|_| String::from_utf16_lossy(&name[..length as usize]))
    .unwrap_or_else(|_| "TrayMixer".to_owned())
}

fn first_local_address() -> Option<Ipv4Addr> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut bytes = 15 * 1024;
    for _ in 0..3 {
        // The adapter and address records require pointer alignment.
        let mut data = vec![0_usize; (bytes as usize).div_ceil(size_of::<usize>())];
        let root = data.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        let result =
            unsafe { GetAdaptersAddresses(AF_INET.0 as u32, flags, None, Some(root), &mut bytes) };
        if result == ERROR_BUFFER_OVERFLOW.0 {
            continue;
        }
        if result != ERROR_SUCCESS.0 {
            return None;
        }
        let mut ethernet = None;
        let mut current = root;
        while let Some(adapter) = unsafe { current.as_ref() } {
            current = adapter.Next;
            if adapter.OperStatus != IfOperStatusUp
                || !matches!(adapter.IfType, IF_TYPE_IEEE80211 | IF_TYPE_ETHERNET_CSMACD)
            {
                continue;
            }
            let mut next = adapter.FirstUnicastAddress;
            while let Some(address) = unsafe { next.as_ref() } {
                next = address.Next;
                let raw = address.Address;
                if raw.iSockaddrLength < size_of::<SOCKADDR_IN>() as i32 {
                    continue;
                }
                let Some(raw) = (unsafe { raw.lpSockaddr.cast::<SOCKADDR_IN>().as_ref() }) else {
                    continue;
                };
                if raw.sin_family != AF_INET {
                    continue;
                }
                let ip = unsafe { Ipv4Addr::from(raw.sin_addr.S_un.S_addr.to_ne_bytes()) };
                if !is_local(ip) || ip.is_loopback() {
                    continue;
                }
                if adapter.IfType == IF_TYPE_IEEE80211 {
                    return Some(ip);
                }
                ethernet.get_or_insert(ip);
            }
        }
        return ethernet;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(server: &Server, pin: [u8; 32]) -> Channel {
        use schannel::schannel_cred::{Direction, Protocol, SchannelCred};

        let stream = TcpStream::connect_timeout(&server.address, Duration::from_secs(3)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let credentials = SchannelCred::builder()
            .enabled_protocols(&[Protocol::Tls12])
            .acquire(Direction::Outbound)
            .unwrap();
        let tls = TlsBuilder::new()
            .domain("TrayMixer")
            .accept_invalid_hostnames(true)
            .verify_callback(|_| Ok(()))
            .connect(credentials, stream)
            .unwrap();
        let certificate = tls.peer_certificate().unwrap();
        let presented: [u8; 32] = Sha256::digest(certificate.to_der()).into();
        assert_eq!(pin, presented);
        BufReader::new(tls)
    }

    fn receive(io: &mut Channel) -> Value {
        let line = read_line(io).unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn send_line(io: &mut Channel, line: &str) {
        io.get_mut()
            .write_all(format!("{line}\n").as_bytes())
            .unwrap();
        io.get_mut().flush().unwrap();
    }

    fn server(identity: IdentityData) -> Server {
        Server::start(
            HWND::default(),
            "fixture-pc".into(),
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            || Ok(identity),
        )
        .unwrap()
    }

    #[test]
    fn discovery_pairing_and_saved_credentials() {
        let saved = new_saved().unwrap();
        let identity = IdentityData::from_saved(&saved).unwrap();
        let pin = identity.pin;
        let server = server(identity);

        let probe = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        probe
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        probe.send_to(DISCOVERY_REQUEST, server.address).unwrap();
        let mut reply = [0; 128];
        let (size, sender) = probe.recv_from(&mut reply).unwrap();
        assert_eq!(sender, server.address);
        assert_eq!(&reply[..size], b"TrayMixer/2 fixture-pc");

        let mut client = open(&server, pin);
        send_line(&mut client, "pair");
        let commitment = receive(&mut client);
        let phone = [73; 32];
        send_json(&mut client, &json!({"nonce": BASE64.encode(phone)})).unwrap();
        let announced = receive(&mut client);
        assert_eq!(announced["pc"], "fixture-pc");
        let nonce: [u8; 32] = decode(announced["nonce"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(
            commitment["commitment"],
            BASE64.encode(Sha256::digest(nonce))
        );

        let request = server.events.recv_timeout(Duration::from_secs(3)).unwrap();
        let RemoteEvent::Pairing(request) = request else {
            panic!("pairing event expected")
        };
        assert_eq!(request.code, pairing_code(&pin, &nonce, &phone));
        assert_eq!(request.address, "127.0.0.1");
        assert!(request.alive());
        request.approve(true);
        let granted = receive(&mut client);
        let token = granted["token"].as_str().unwrap();
        assert_eq!(decode(token).unwrap().len(), 48);
        drop(client);

        let mut client = open(&server, pin);
        send_line(&mut client, token);
        assert_eq!(receive(&mut client), json!({"ok": true}));
        send_json(
            &mut client,
            &json!({"action": "volume", "value": 55, "fast": true}),
        )
        .unwrap();
        let request = server.events.recv_timeout(Duration::from_secs(3)).unwrap();
        let RemoteEvent::Command(request) = request else {
            panic!("command event expected")
        };
        assert_eq!(request.command["value"], 55);
        request.reply(json!({"error": null}));
        assert_eq!(receive(&mut client), json!({"error": null}));
        drop(client);

        let mut revoked = decode(token).unwrap();
        revoked[16] ^= 1;
        let mut client = open(&server, pin);
        send_line(&mut client, &BASE64.encode(revoked));
        assert_eq!(receive(&mut client), json!({"error": "pairing"}));
        drop(client);
        drop(server);

        let restored = self::server(IdentityData::from_saved(&saved).unwrap());
        let mut client = open(&restored, pin);
        send_line(&mut client, token);
        assert_eq!(receive(&mut client), json!({"ok": true}));
    }

    #[test]
    fn line_and_json_limits_are_enforced() {
        let valid = format!("{}\n", "я".repeat(MAX_LINE_UNITS));
        assert_eq!(
            read_line(&mut valid.as_bytes())
                .unwrap()
                .unwrap()
                .chars()
                .count(),
            MAX_LINE_UNITS,
        );
        let invalid = format!("{}\n", "x".repeat(MAX_LINE_UNITS + 1));
        assert!(read_line(&mut invalid.as_bytes()).is_err());
        assert!(
            read_line(&mut b"unterminated".as_slice())
                .unwrap()
                .is_none()
        );
        assert!(read_json(r#"{"action":"status"}"#, 12).is_ok());
        assert!(read_json(r#"{"a":[{"b":true}]}"#, 2).is_err());
        assert!(read_json("[]", 8).is_err());
    }
}
