//! Everything the board says over sockets: HTTPS, Discord's websocket, MQTT, network time, wake packets and its web server.

use crate::wifi;
use alloc::{
    boxed::Box,
    collections::VecDeque,
    ffi::CString,
    format,
    string::{String, ToString},
    vec,
    vec::Vec,
};
use core::fmt;
use embassy_futures::select::{Either, Either3, select, select3};
use embassy_net::{
    IpAddress, Stack,
    dns::DnsQueryType,
    tcp::TcpSocket,
    udp::{PacketMetadata, UdpSocket},
};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel, signal::Signal};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embedded_io_async::{ErrorKind, Read, Write};
use esp_hal::rng::{Rng, Trng};
use log::info;
use mbedtls_rs::{Certificate, ClientSessionConfig, Session, SessionConfig, SessionError, Tls, TlsReference};
use net::{
    clock,
    gateway::{self, Frame},
    http::{Method, Reader, Reply, Request},
    mqtt::{self, Broker, Outage, Publish},
    web::{self, Guard, Route},
    wol, ws,
};

const WAIT: Duration = Duration::from_secs(10);
const RX: usize = 8 * 1024;
const TX: usize = 4 * 1024;
const SEND_PIECE: usize = 32 * 1024;
const BIG_TX: usize = 32 * 1024;
const SERVER_TX: usize = 8 * 1024;
const PIECE: usize = 2 * 1024;
const REST_MAX: usize = 8 * 1024;
const REST_IDLE: Duration = Duration::from_secs(60);
/// An answer with a web search carries the pages it found.
const CLAUDE_MAX: usize = 512 * 1024;
const CLAUDE_WAIT: Duration = Duration::from_secs(75);
const REDIRECTS: usize = 3;
const WAKE_LIFE: Duration = Duration::from_secs(5);
const MQTT_RETRY: Duration = Duration::from_secs(10);
const UNSENT_MAX: usize = 4;
const UPLOAD_STALL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy)]
pub enum Error {
    Name,
    Connect,
    Tls(SessionError),
    Link(ErrorKind),
    Timeout,
    Closed,
    Reply,
    Refused(u8),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Name => f.write_str("name not found"),
            Error::Connect => f.write_str("no connection"),
            Error::Tls(e) => write!(f, "TLS: {e}"),
            Error::Link(kind) => write!(f, "connection lost ({kind:?})"),
            Error::Timeout => f.write_str("timeout"),
            Error::Closed => f.write_str("closed by the server"),
            Error::Reply => f.write_str("reply not understood"),
            Error::Refused(code) => write!(f, "the broker refused the login (code {code})"),
        }
    }
}

type Pipe<T, const N: usize> = Channel<CriticalSectionRawMutex, T, N>;

pub static REST_JOBS: Pipe<Request, 1> = Channel::new();
pub static REST_REPLIES: Pipe<Result<Reply, Error>, 1> = Channel::new();

pub enum GatewayNews {
    Open,
    Text(String),
    Closed,
}
pub static GATEWAY_NEWS: Pipe<GatewayNews, 8> = Channel::new();
pub static GATEWAY_FRAMES: Pipe<Frame, 4> = Channel::new();
pub static GATEWAY_AGAIN: Signal<CriticalSectionRawMutex, ()> = Signal::new();
static ONLINE_AGAIN: Signal<CriticalSectionRawMutex, ()> = Signal::new();

pub fn note_online() {
    ONLINE_AGAIN.signal(());
}

pub struct Errand {
    pub request: Request,
    pub max_body: usize,
    pub wait: Duration,
}
pub static ERRANDS: Pipe<Errand, 1> = Channel::new();
pub static ERRAND_REPLIES: Pipe<Result<Reply, Error>, 1> = Channel::new();
pub static CLAUDE_JOBS: Pipe<Request, 1> = Channel::new();
pub static CLAUDE_REPLIES: Pipe<Result<Reply, Error>, 1> = Channel::new();

pub struct WakeCall {
    pub id: u32,
    pub mac: wol::Mac,
    pub asked: Instant,
}
pub static WAKES: Pipe<WakeCall, 1> = Channel::new();
pub static WOKEN: Pipe<(u32, Result<(), Error>), 2> = Channel::new();

pub enum MqttNews {
    Open,
    Message { topic: String, payload: Vec<u8> },
    Closed,
}
pub static MQTT_NEWS: Pipe<MqttNews, 4> = Channel::new();
pub static MQTT_OUT: Pipe<Publish, 4> = Channel::new();

pub struct NetworkTime {
    pub unix_ms: i64,
    pub at_ms: u64,
}
pub static TIME: Signal<CriticalSectionRawMutex, NetworkTime> = Signal::new();

pub static LAYOUTS: Pipe<String, 1> = Channel::new();
pub static LAYOUT_ANSWERS: Pipe<Result<(), String>, 1> = Channel::new();

#[derive(Clone, Copy)]
pub struct Net {
    pub stack: Stack<'static>,
    tls: TlsReference<'static>,
    roots: &'static Certificate<'static>,
}

fn root_certificates() -> Result<Certificate<'static>, SessionError> {
    let in_flash: Vec<&'static [u8]> = webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().map(|root| &root[..]).collect();
    Certificate::new_no_copy_chain(&in_flash)
}

impl Net {
    pub fn new(stack: Stack<'static>, random: Trng) -> Result<Self, Error> {
        let tls: &'static Tls<'static> = Box::leak(Box::new(Tls::new(Box::leak(Box::new(random))).map_err(|_| Error::Connect)?));
        let roots = Box::leak(Box::new(root_certificates().map_err(Error::Tls)?));
        Ok(Self { stack, tls: tls.reference(), roots })
    }

    async fn connect<'b>(&self, host: &str, port: u16, buffers: &'b mut Buffers) -> Result<TcpSocket<'b>, Error> {
        let found = in_time(self.stack.dns_query(host, DnsQueryType::A)).await?.map_err(|_| Error::Name)?;
        let address = *found.first().ok_or(Error::Name)?;
        let mut socket = TcpSocket::new(self.stack, &mut buffers.rx, &mut buffers.tx);
        socket.set_keep_alive(Some(Duration::from_secs(5)));
        socket.set_timeout(Some(Duration::from_secs(20)));
        in_time(socket.connect((address, port))).await?.map_err(|_| Error::Connect)?;
        Ok(socket)
    }

    async fn secure<'b>(&self, host: &str, port: u16, buffers: &'b mut Buffers) -> Result<Session<'b, TcpSocket<'b>>, Error> {
        let name = CString::new(host).map_err(|_| Error::Name)?;
        let socket = self.connect(host, port, buffers).await?;
        let config = SessionConfig::Client(ClientSessionConfig { ca_chain: Some(self.roots.clone()), ..ClientSessionConfig::new() });
        let mut session = Session::new(self.tls, socket, &config).map_err(Error::Tls)?;
        session.set_server_name(&name).map_err(Error::Tls)?;
        in_time(session.connect()).await?.map_err(Error::Tls)?;
        Ok(session)
    }
}

struct Buffers {
    rx: Vec<u8>,
    tx: Vec<u8>,
}

impl Buffers {
    fn new() -> Self {
        Self { rx: vec![0; RX], tx: vec![0; TX] }
    }
}

async fn in_time<F: Future>(work: F) -> Result<F::Output, Error> {
    with_timeout(WAIT, work).await.map_err(|_| Error::Timeout)
}

fn lost(e: impl embedded_io_async::Error) -> Error {
    Error::Link(e.kind())
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    Rng::new().read(&mut bytes);
    bytes
}

async fn send(io: &mut impl Write, data: &[u8]) -> Result<(), Error> {
    in_time(async {
        io.write_all(data).await.map_err(lost)?;
        io.flush().await.map_err(lost)
    })
    .await?
}

async fn end<'b>(mut session: Session<'b, TcpSocket<'b>>) {
    let _ = with_timeout(Duration::from_secs(1), session.close()).await;
}

async fn exchange(io: &mut (impl Read + Write), request: &Request, max_body: usize, wait: Duration) -> Result<Reply, Error> {
    let mut message = request.head();
    message.push_str(&request.body);
    for piece in message.as_bytes().chunks(SEND_PIECE) {
        send(io, piece).await?;
    }
    drop(message);
    let mut reader = Reader::new(max_body);
    let mut piece = vec![0; PIECE];
    loop {
        let n = with_timeout(wait, io.read(&mut piece)).await.map_err(|_| Error::Timeout)?.map_err(lost)?;
        if n == 0 {
            return reader.closed().ok_or(Error::Closed);
        }
        if reader.feed(&piece[..n]).map_err(|_| Error::Reply)? {
            wifi::note_traffic();
            return Ok(reader.finish());
        }
    }
}

pub async fn fetch(net: Net, request: &Request, max_body: usize, wait: Duration) -> Result<Reply, Error> {
    let tx = if request.body.len() > SEND_PIECE { BIG_TX } else { TX };
    let mut buffers = Buffers { tx: vec![0; tx], ..Buffers::new() };
    let mut moved: Option<Request> = None;
    for _ in 0..=REDIRECTS {
        let request = moved.as_ref().unwrap_or(request);
        let mut session = net.secure(&request.host, 443, &mut buffers).await?;
        let reply = exchange(&mut session, request, max_body, wait).await;
        end(session).await;
        let reply = reply?;
        let next = reply.location.as_deref().filter(|_| request.method == Method::Get && matches!(reply.status, 301 | 302 | 303 | 307 | 308));
        let next = match next {
            Some(path) if path.starts_with('/') && !path.starts_with("//") => Some(Request::get(&request.host, path)),
            Some(url) => Request::from_url(url),
            None => None,
        };
        match next {
            Some(next) => moved = Some(next),
            None => return Ok(reply),
        }
    }
    Err(Error::Reply)
}

#[embassy_executor::task]
pub async fn rest(net: Net) -> ! {
    let mut buffers = Buffers::new();
    let mut again: Option<Request> = None;
    loop {
        let mut retried = again.is_some();
        let mut request = match again.take() {
            Some(request) => request,
            None => REST_JOBS.receive().await,
        };
        let mut session = match net.secure(&request.host, 443, &mut buffers).await {
            Ok(session) => session,
            Err(_) if !retried => {
                again = Some(request);
                continue;
            }
            Err(e) => {
                REST_REPLIES.send(Err(e)).await;
                continue;
            }
        };
        loop {
            let outcome = exchange(&mut session, &request, REST_MAX, WAIT).await;
            let failed = outcome.as_ref().map_or(true, Reply::is_proxy_failure);
            if failed && !retried {
                again = Some(request);
                break;
            }
            let reusable = outcome.as_ref().is_ok_and(|r| r.reusable);
            REST_REPLIES.send(outcome).await;
            if !reusable {
                break;
            }
            let Ok(next) = with_timeout(REST_IDLE, REST_JOBS.receive()).await else { break };
            (request, retried) = (next, false);
        }
        end(session).await;
    }
}

#[embassy_executor::task]
pub async fn errands(net: Net) -> ! {
    loop {
        let Errand { request, max_body, wait } = ERRANDS.receive().await;
        ERRAND_REPLIES.send(fetch(net, &request, max_body, wait).await).await;
    }
}

#[embassy_executor::task]
pub async fn claude(net: Net) -> ! {
    loop {
        let request = CLAUDE_JOBS.receive().await;
        CLAUDE_REPLIES.send(fetch(net, &request, CLAUDE_MAX, CLAUDE_WAIT).await).await;
    }
}

#[embassy_executor::task]
pub async fn wake_calls(net: Net) -> ! {
    loop {
        let WakeCall { id, mac, asked } = WAKES.receive().await;
        let sent = if asked.elapsed() < WAKE_LIFE { wake(net, &mac).await } else { Err(Error::Timeout) };
        WOKEN.send((id, sent)).await;
    }
}

async fn open_websocket(io: &mut (impl Read + Write), frames: &mut ws::Reader) -> Result<(), Error> {
    let opening = ws::open(gateway::HOST, gateway::PATH, random());
    send(io, opening.request.as_bytes()).await?;
    let mut head = Vec::new();
    let mut piece = vec![0; PIECE];
    loop {
        let n = in_time(io.read(&mut piece)).await?.map_err(lost)?;
        if n == 0 || head.len() > RX {
            return Err(Error::Closed);
        }
        head.extend_from_slice(&piece[..n]);
        if let Some(at) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            frames.feed(&head[at + 4..]);
            let accepted = core::str::from_utf8(&head[..at]).is_ok_and(|head| opening.accepted(head));
            return if accepted { Ok(()) } else { Err(Error::Reply) };
        }
    }
}

async fn talk_to_gateway(io: &mut (impl Read + Write)) -> Result<Option<u16>, Error> {
    let mut frames = ws::Reader::default();
    open_websocket(io, &mut frames).await?;
    while GATEWAY_FRAMES.try_receive().is_ok() {}
    info!("discord: gateway connected");
    GATEWAY_NEWS.send(GatewayNews::Open).await;
    let mut piece = vec![0; PIECE];
    loop {
        while let Some(event) = frames.event() {
            match event {
                ws::Event::Text(text) => GATEWAY_NEWS.send(GatewayNews::Text(text)).await,
                ws::Event::Ping(payload) => send(io, &ws::pong(&payload, random())).await?,
                ws::Event::Close(code) => {
                    info!("discord: gateway closed the session (code {code:?}){}", gateway::close_reason(code));
                    return Ok(code);
                }
                ws::Event::TooBig(bytes) => info!("discord: gateway message exceeds buffer ({bytes} B), dropped"),
                ws::Event::Broken => return Err(Error::Reply),
            }
        }
        match select(io.read(&mut piece), GATEWAY_FRAMES.receive()).await {
            Either::First(read) => match read.map_err(lost)? {
                0 => return Err(Error::Closed),
                n => frames.feed(&piece[..n]),
            },
            Either::Second(Frame::Text(text)) => send(io, &ws::text(&text, random())).await?,
            Either::Second(Frame::Close) => return send(io, &ws::close(random())).await.map(|()| None),
        }
    }
}

#[embassy_executor::task]
pub async fn discord_gateway(net: Net) -> ! {
    let mut buffers = Buffers::new();
    let mut retry = gateway::Retry::default();
    loop {
        wifi::online().await;
        GATEWAY_AGAIN.reset();
        ONLINE_AGAIN.reset();
        let started = Instant::now();
        let outcome = match net.secure(gateway::HOST, 443, &mut buffers).await {
            Ok(mut session) => {
                let outcome = talk_to_gateway(&mut session).await;
                end(session).await;
                outcome
            }
            Err(e) => Err(e),
        };
        let close = outcome.unwrap_or_else(|e| {
            info!("discord: gateway error: {e}");
            None
        });
        GATEWAY_NEWS.send(GatewayNews::Closed).await;
        match retry.wait_ms(close, started.elapsed().as_millis()) {
            Some(ms) => {
                if let Either3::Third(()) = select3(Timer::after_millis(ms), GATEWAY_AGAIN.wait(), ONLINE_AGAIN.wait()).await {
                    retry = gateway::Retry::default();
                }
            }
            None => {
                info!("discord: stopped until a restart or the console command discord{}", gateway::close_reason(close));
                GATEWAY_AGAIN.wait().await;
            }
        }
    }
}

#[derive(Default)]
struct Unsent {
    waiting: VecDeque<(u16, Publish)>,
    last_id: u16,
}

impl Unsent {
    fn next_id(&mut self) -> u16 {
        self.last_id = self.last_id % u16::MAX + 1;
        self.last_id
    }
}

async fn listen_to_broker(io: &mut (impl Read + Write), client: &str, unsent: &mut Unsent, outage: &mut Outage) -> Result<(), Error> {
    let mut packets = mqtt::Reader::default();
    let mut piece = vec![0; PIECE];
    let ping_every = Duration::from_secs(mqtt::KEEP_ALIVE_S as u64 / 2);
    let mut answered = true;
    let mut ping_at = Instant::now() + WAIT;
    let mut open = false;
    send(io, &mqtt::connect(client, settings::MQTT_USER, settings::MQTT_PASS)).await?;
    loop {
        while let Some(event) = packets.event() {
            outage.hear(&event).map_err(Error::Refused)?;
            match event {
                mqtt::Event::Connected => {
                    let topic = net::owntracks::topic();
                    let id = unsent.next_id();
                    send(io, &mqtt::subscribe(id, topic)).await?;
                    for (id, message) in &unsent.waiting {
                        send(io, &mqtt::publish_retained(*id, message, true)).await?;
                    }
                    info!("owntracks: subscribed to {topic}");
                    MQTT_NEWS.send(MqttNews::Open).await;
                    open = true;
                    ping_at = Instant::now() + ping_every;
                }
                mqtt::Event::Message { topic, payload, acknowledge } => {
                    if let Some(id) = acknowledge {
                        send(io, &mqtt::acknowledge(id)).await?;
                    }
                    MQTT_NEWS.send(MqttNews::Message { topic, payload }).await;
                }
                mqtt::Event::Acknowledged(id) => unsent.waiting.retain(|m| m.0 != id),
                mqtt::Event::Pong => answered = true,
                mqtt::Event::Refused(_) | mqtt::Event::Broken => return Err(Error::Reply),
            }
        }
        match select3(io.read(&mut piece), MQTT_OUT.receive(), Timer::at(ping_at)).await {
            Either3::First(read) => match read.map_err(lost)? {
                0 => return Err(Error::Closed),
                n => packets.feed(&piece[..n]),
            },
            Either3::Second(message) => {
                let id = unsent.next_id();
                if open {
                    send(io, &mqtt::publish_retained(id, &message, false)).await?;
                }
                if unsent.waiting.len() >= UNSENT_MAX {
                    unsent.waiting.pop_front();
                }
                unsent.waiting.push_back((id, message));
            }
            Either3::Third(()) if !open || !answered => return Err(Error::Timeout),
            Either3::Third(()) => {
                answered = false;
                ping_at = Instant::now() + ping_every;
                send(io, &mqtt::PING).await?;
            }
        }
    }
}

#[embassy_executor::task]
pub async fn phone_location(net: Net) {
    let Some(Broker { host, port, tls }) = mqtt::broker(settings::MQTT_URI) else { return };
    let address = net.stack.hardware_address();
    let [.., a, b, c] = address.as_bytes() else { return };
    let client = format!("ESP32_{a:02x}{b:02X}{c:02X}");
    let mut buffers = Buffers::new();
    let mut unsent = Unsent::default();
    let mut outage = Outage::default();
    loop {
        let outcome = if tls {
            match net.secure(host, port, &mut buffers).await {
                Ok(mut session) => {
                    let outcome = listen_to_broker(&mut session, &client, &mut unsent, &mut outage).await;
                    end(session).await;
                    outcome
                }
                Err(e) => Err(e),
            }
        } else {
            match net.connect(host, port, &mut buffers).await {
                Ok(mut socket) => listen_to_broker(&mut socket, &client, &mut unsent, &mut outage).await,
                Err(e) => Err(e),
            }
        };
        if let Err(e) = outcome
            && outage.is_news()
        {
            info!("owntracks: MQTT error: {e}");
        }
        MQTT_NEWS.send(MqttNews::Closed).await;
        Timer::after(MQTT_RETRY).await;
    }
}

struct Datagrams {
    rx_meta: [PacketMetadata; 2],
    tx_meta: [PacketMetadata; 4],
    rx: Vec<u8>,
    tx: Vec<u8>,
}

impl Datagrams {
    fn new() -> Self {
        Self { rx_meta: [PacketMetadata::EMPTY; 2], tx_meta: [PacketMetadata::EMPTY; 4], rx: vec![0; 1536], tx: vec![0; 1024] }
    }

    fn open(&mut self, stack: Stack<'static>, port: u16) -> Result<UdpSocket<'_>, Error> {
        let mut socket = UdpSocket::new(stack, &mut self.rx_meta, &mut self.rx, &mut self.tx_meta, &mut self.tx);
        socket.bind(port).map_err(|_| Error::Connect)?;
        Ok(socket)
    }
}

async fn ask_time(net: Net) -> Result<NetworkTime, Error> {
    let found = in_time(net.stack.dns_query(settings::NET_NTP_SERVER, DnsQueryType::A)).await?.map_err(|_| Error::Name)?;
    let server = *found.first().ok_or(Error::Name)?;
    let mut buffers = Datagrams::new();
    let socket = buffers.open(net.stack, 0)?;
    let (nonce, asked) = (random(), Instant::now());
    in_time(socket.send_to(&clock::ntp_request(nonce), (server, 123))).await?.map_err(|_| Error::Connect)?;
    let mut packet = [0; 96];
    in_time(async {
        loop {
            let Ok((n, from)) = socket.recv_from(&mut packet).await else { continue };
            let answer = clock::ntp_answer(&packet[..n], nonce, asked.elapsed().as_millis());
            if let Some(unix_ms) = answer.filter(|_| from.endpoint.addr == server) {
                return NetworkTime { unix_ms, at_ms: Instant::now().as_millis() };
            }
        }
    })
    .await
}

#[embassy_executor::task]
pub async fn network_time(net: Net) -> ! {
    let mut told = false;
    loop {
        wifi::online().await;
        match ask_time(net).await {
            Ok(time) => {
                TIME.signal(time);
                if !core::mem::replace(&mut told, true) {
                    info!("time: SNTP synced");
                }
                Timer::after_millis(clock::NTP_EVERY_MS).await;
            }
            Err(_) => Timer::after_secs(15).await,
        }
    }
}

pub async fn wake(net: Net, mac: &wol::Mac) -> Result<(), Error> {
    let own = net.stack.config_v4().ok_or(Error::Connect)?.address;
    let mut buffers = Datagrams::new();
    let mut socket = buffers.open(net.stack, 0)?;
    let packet = wol::packet(mac);
    let targets = wol::targets(own.address().octets(), own.prefix_len());
    for burst in 0..settings::WOL_BURSTS {
        if burst > 0 {
            Timer::after_millis(settings::WOL_BURST_GAP_MS as u64).await;
        }
        for (address, port) in &targets {
            let _ = in_time(socket.send_to(&packet, (IpAddress::Ipv4((*address).into()), *port))).await?;
        }
    }
    in_time(socket.flush()).await?;
    info!("wol: magic packet sent to {}", wol::show_mac(mac));
    Ok(())
}

async fn receive(socket: &mut TcpSocket<'_>, body: &mut Vec<u8>, length: usize, keep: bool) -> Result<(), Error> {
    let mut piece = vec![0; PIECE];
    let mut had = body.len().min(length);
    while had < length {
        let most = PIECE.min(length - had);
        let n = with_timeout(UPLOAD_STALL, socket.read(&mut piece[..most])).await.map_err(|_| Error::Timeout)?.map_err(lost)?;
        if n == 0 {
            return Err(Error::Closed);
        }
        had += n;
        if keep {
            body.extend_from_slice(&piece[..n]);
        }
    }
    body.truncate(length);
    Ok(())
}

async fn serve(socket: &mut TcpSocket<'_>, guard: &mut Guard) -> Result<(), Error> {
    let mut body = Vec::new();
    let mut piece = vec![0; PIECE];
    let head = loop {
        let n = in_time(socket.read(&mut piece)).await?.map_err(lost)?;
        if n == 0 || body.len() > RX {
            return Err(Error::Closed);
        }
        body.extend_from_slice(&piece[..n]);
        if let Some(at) = body.windows(4).position(|w| w == b"\r\n\r\n") {
            break String::from_utf8_lossy(&body.drain(..at + 4).collect::<Vec<_>>()).into_owned();
        }
    };
    let started = Instant::now();
    let (status, text): (&str, String) = match guard.route(&head, settings::OTA_PASS, started.as_millis()) {
        Route::Hello => {
            let ip = wifi::ip().map_or("no IP".into(), |ip| core::net::Ipv4Addr::from(ip).to_string());
            ("200 OK", format!("ESP32 PC Control online ({ip}, uptime {} s)\n", started.as_secs()))
        }
        Route::Layout { length } => {
            receive(socket, &mut body, length, true).await?;
            match String::from_utf8(body) {
                Ok(layout) => {
                    LAYOUTS.send(layout).await;
                    match LAYOUT_ANSWERS.receive().await {
                        Ok(()) => ("200 OK", "OK".into()),
                        Err(why) => ("400 Bad Request", why),
                    }
                }
                Err(_) => ("400 Bad Request", "Not UTF-8".into()),
            }
        }
        Route::BenchReceive { length } => {
            receive(socket, &mut body, length, false).await?;
            ("200 OK", format!("{length} B in {} ms\n", started.elapsed().as_millis()))
        }
        Route::BenchSend { kb } => {
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", kb * 1024);
            send(socket, head.as_bytes()).await?;
            piece.fill(0);
            for _ in 0..kb * 1024 / PIECE {
                in_time(socket.write_all(&piece)).await?.map_err(lost)?;
            }
            info!("bench wifi: sent {kb} KB in {} ms", started.elapsed().as_millis());
            return in_time(socket.flush()).await?.map_err(lost);
        }
        Route::Refuse { status, text, log } => {
            if let Some(line) = log {
                info!("{line}");
            }
            (status, text.into())
        }
    };
    send(socket, web::answer(status, &text).as_bytes()).await
}

#[embassy_executor::task]
pub async fn web_server(net: Net) {
    if settings::OTA_PASS.is_empty() {
        info!("http: off (no OTA_PASS)");
        return;
    }
    let mut buffers = Buffers { tx: vec![0; SERVER_TX], ..Buffers::new() };
    let mut guard = Guard::default();
    loop {
        let mut socket = TcpSocket::new(net.stack, &mut buffers.rx, &mut buffers.tx);
        socket.set_timeout(Some(UPLOAD_STALL));
        if socket.accept(80).await.is_err() {
            Timer::after_secs(1).await;
            continue;
        }
        let _ = serve(&mut socket, &mut guard).await;
        socket.close();
        let _ = with_timeout(Duration::from_secs(1), socket.flush()).await;
    }
}

#[embassy_executor::task]
pub async fn local_name(net: Net) {
    const GROUP: core::net::Ipv4Addr = core::net::Ipv4Addr::new(224, 0, 0, 251);
    const PORT: u16 = 5353;
    let _ = net.stack.join_multicast_group(GROUP);
    let mut buffers = Datagrams::new();
    let Ok(socket) = buffers.open(net.stack, PORT) else { return };
    let mut query = [0; 512];
    loop {
        let Ok((n, from)) = socket.recv_from(&mut query).await else { continue };
        let Some(ip) = wifi::ip() else { continue };
        let Some(mut answer) = web::name_answer(&query[..n], settings::NET_HOSTNAME, ip) else { continue };
        let _ = in_time(socket.send_to(&answer, (GROUP, PORT))).await;
        if from.endpoint.port != PORT {
            answer[..2].copy_from_slice(&query[..2]);
            let _ = in_time(socket.send_to(&answer, from.endpoint)).await;
        }
    }
}
