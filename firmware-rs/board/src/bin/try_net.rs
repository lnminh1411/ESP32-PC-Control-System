//! Try-out of the network part: joins Wi-Fi, runs the bot and reads one public HTTPS page and prints every action and request instead of doing it.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use embassy_executor::Spawner;
use embassy_futures::select::{Either3, Either4, select3, select4};
use embassy_time::{Duration, Instant, Ticker, Timer};
use esp_backtrace as _;
use esp_hal::{
    clock::CpuClock,
    psram::{Psram, PsramConfig, PsramMode, SpiRamFreq},
    ram,
    rng::{Rng, Trng},
    timer::timg::TimerGroup,
};
use http::{GatewayNews, MqttNews, Net};
use log::info;
use net::{
    Stats,
    bot::{Action, Bot, Saved},
    clock::Clock,
    gateway::IDS,
    http::Request,
    owntracks::{Now, RULES, Tracker},
    panel::{Night, PANELS, Pc, World},
};

#[allow(dead_code)]
#[path = "../http.rs"]
mod http;
#[allow(dead_code)]
#[path = "../io.rs"]
mod io;
#[allow(dead_code)]
#[path = "../wifi.rs"]
mod wifi;

esp_bootloader_esp_idf::esp_app_desc!();

struct NoPc;
impl Stats for NoPc {
    fn num(&self, _: &str) -> f64 {
        f64::NAN
    }
    fn text(&self, _: &str) -> &str {
        ""
    }
}

fn now_ms() -> u64 {
    Instant::now().as_millis()
}

fn moment(clock: &Clock) -> Now {
    let mut nonce = [0; 24];
    Rng::new().read(&mut nonce);
    Now { ms: now_ms(), unix_s: clock.unix_s(now_ms()), nonce }
}

fn world<'a>(clock: &Clock, ip: &'a str) -> World<'a> {
    let now_ms = now_ms();
    let night =
        Night { status: "off", low_status: "off", window: "", enabled: false, engaged: false, low_on: false, low_pc_only: false, power_quiet: false };
    World {
        now_ms,
        unix_ms: clock.unix_ms(now_ms),
        local: clock.local(now_ms),
        stats: &NoPc,
        stats_fresh: false,
        pc: Pc::Unknown,
        ip,
        rssi: wifi::rssi(),
        door_pressed: 0,
        night,
        presence_on: false,
        presence_status: "off",
        hibernate_on: None,
        led_on: false,
        led_max: 50,
        backlight: [0; PANELS],
        displays_off: true,
        displays_idle: false,
        faces: ["auto"; PANELS],
        internal_free: esp_alloc::HEAP.free_caps(esp_alloc::MemoryCapability::Internal.into()),
        psram_free: esp_alloc::HEAP.free_caps(esp_alloc::MemoryCapability::External.into()),
        reset_reason: "try-out",
        around: net::assistant::Around::default(),
    }
}

#[embassy_executor::task]
async fn https_check(net: Net) {
    let request = Request::get("discord.com", "/api/v10/gateway");
    for _ in 0..5 {
        Timer::after_secs(4).await;
        let started = Instant::now();
        let outcome = http::fetch(net, &request, 1024, Duration::from_secs(10)).await;
        let took = started.elapsed().as_millis();
        let internal = esp_alloc::HEAP.free_caps(esp_alloc::MemoryCapability::Internal.into()) / 1024;
        match outcome {
            Ok(reply) => info!("https: status {}, {took} ms with handshake, {internal} KB internal free", reply.status),
            Err(e) => info!("https: {e} after {took} ms, {internal} KB internal free"),
        }
    }
    for host in ["expired.badssl.com", "wrong.host.badssl.com", "self-signed.badssl.com", "untrusted-root.badssl.com"] {
        let outcome = http::fetch(net, &Request::get(host, "/"), 1024, Duration::from_secs(10)).await;
        info!("https: {host}: {}", outcome.map_or_else(|e| alloc::format!("refused, {e}"), |r| alloc::format!("ACCEPTED, status {}", r.status)));
    }
}

#[esp_hal::main]
async fn main(spawner: Spawner) {
    let p = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
    esp_log::init_usb!(p);
    let config = PsramConfig { mode: PsramMode::OctalSpi, ram_frequency: SpiRamFreq::Freq40m, ecc: true, ..Default::default() };
    let psram = Psram::new(p.PSRAM, config);
    esp_alloc::psram_allocator!(&psram);
    esp_alloc::heap_allocator!(#[ram(reclaimed)] size: esp_bootloader_esp_idf::RECLAIMED_MEMORY_SIZE);
    esp_alloc::heap_allocator!(size: 36 * 1024);
    esp_rtos::start(TimerGroup::new(p.TIMG0).timer0);

    let Some(radio) = wifi::start(p.WIFI) else { return };
    spawner.spawn(wifi::run(radio.runner).unwrap());
    spawner.spawn(wifi::keep_joined(radio.controller, radio.stack).unwrap());
    let before = esp_alloc::HEAP.free();
    let net = Net::new(radio.stack, Trng::try_new().unwrap()).unwrap();
    info!("root certificates take {} KB", (before - esp_alloc::HEAP.free()) / 1024);
    spawner.spawn(http::network_time(net).unwrap());
    spawner.spawn(http::rest(net).unwrap());
    spawner.spawn(http::discord_gateway(net).unwrap());
    spawner.spawn(http::phone_location(net).unwrap());
    spawner.spawn(http::web_server(net).unwrap());
    spawner.spawn(http::local_name(net).unwrap());
    spawner.spawn(https_check(net).unwrap());

    let mut clock = Clock::new(None);
    let mut bot = Box::new(Bot::new(IDS, Saved::default()));
    let mut phone = Tracker::new(RULES);
    let mut tick = Ticker::every(Duration::from_millis(50));
    loop {
        let news = select4(
            select3(http::GATEWAY_NEWS.receive(), http::REST_REPLIES.receive(), http::MQTT_NEWS.receive()),
            http::TIME.wait(),
            http::LAYOUTS.receive(),
            tick.next(),
        )
        .await;
        let ip = wifi::ip().map_or(Default::default(), |ip| alloc::string::ToString::to_string(&core::net::Ipv4Addr::from(ip)));
        let world = world(&clock, &ip);
        match news {
            Either4::First(Either3::First(GatewayNews::Text(text))) => {
                if bot.gateway_text(&text, Rng::new().random(), &world) {
                    wifi::note_traffic();
                }
            }
            Either4::First(Either3::First(GatewayNews::Closed)) => bot.gateway_closed(),
            Either4::First(Either3::First(GatewayNews::Open)) => {}
            Either4::First(Either3::Second(Ok(reply))) => bot.request_done(Ok(&reply), &world),
            Either4::First(Either3::Second(Err(e))) => bot.request_done(Err(&alloc::string::ToString::to_string(&e)), &world),
            Either4::First(Either3::Third(MqttNews::Open)) => phone.set_connected(true),
            Either4::First(Either3::Third(MqttNews::Closed)) => phone.set_connected(false),
            Either4::First(Either3::Third(MqttNews::Message { topic, payload })) => {
                let out = phone.message(&topic, &payload, moment(&clock));
                info!("phone: {} log lines, position kept back", out.log.len());
            }
            Either4::Second(time) => clock.set_from_network(time.unix_ms, time.at_ms),
            Either4::Third(_) => http::LAYOUT_ANSWERS.send(Err("try-out: layouts are not applied".into())).await,
            Either4::Fourth(()) => {}
        }
        bot.poll(&world);
        while let Some(action) = bot.next_action() {
            match action {
                Action::Run { id, command } => {
                    info!("would run: {}", command.line());
                    bot.answer(id, Some("try-out: not run"), &world);
                }
                Action::Ask { id, line, .. } => {
                    info!("would ask the PC: {line}");
                    bot.answer(id, Some("err try-out"), &world);
                }
                Action::Log(line) | Action::LogToConsole(line) => info!("{line}"),
                Action::Push(push) => info!("would push \"{}\"", push.title),
                Action::Probe => bot.assistant.probed(None, world.now_ms),
                Action::SaveControlPanel { .. } | Action::SaveTuneAlerted(_) | Action::SaveAssistant(_) | Action::SaveFile { .. } | Action::ShowLine(_) => {}
            }
        }
        if let Some(request) = bot.next_request(world.now_ms) {
            info!("would send: {:?} to {}, {} bytes", request.method, request.host, request.body.len());
            bot.request_done(Err("try-out: not sent"), &world);
        }
        while !http::GATEWAY_FRAMES.is_full()
            && let Some(frame) = bot.next_frame()
        {
            http::GATEWAY_FRAMES.send(frame).await;
        }
    }
}
