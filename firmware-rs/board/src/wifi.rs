//! Wi-Fi station: joins the strongest access point with the configured name and keeps the link alive.

use core::sync::atomic::{AtomicI32, AtomicU32, Ordering::Relaxed};
use embassy_futures::select::{Either4, select4};
use embassy_net::{DhcpConfig, Runner, Stack, StackResources};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel};
use embassy_time::{Duration, Instant, TimeoutError, Timer, with_timeout};
use esp_hal::{peripherals::WIFI, rng::Rng};
use esp_radio::wifi::{
    AuthenticationMethodConfig, Config, ConnectionError, ControllerConfig, DisconnectReason, Interface, PowerSaveMode, WifiController,
    WifiError,
    scan::ScanConfig,
    sta::{ScanMethod, StationConfig},
};
use log::info;
use net::join::Watch;
use static_cell::StaticCell;

const SOCKETS: usize = 12;
const STUCK: Duration = Duration::from_secs(60);
const LOOK_EVERY: Duration = Duration::from_secs(5);
const ONLINE_LOOK_EVERY: Duration = Duration::from_millis(250);
const TX_DBM: core::ops::RangeInclusive<u8> = 2..=20;

pub enum Order {
    Info,
    Scan,
    TxPower(u8),
}

pub static ORDERS: Channel<CriticalSectionRawMutex, Order, 2> = Channel::new();

static IP: AtomicU32 = AtomicU32::new(0);
static RSSI: AtomicI32 = AtomicI32::new(0);
static TRAFFIC_S: AtomicU32 = AtomicU32::new(0);

pub fn ip() -> Option<[u8; 4]> {
    Some(IP.load(Relaxed)).filter(|ip| *ip != 0).map(u32::to_be_bytes)
}

pub async fn online() {
    while ip().is_none() {
        Timer::after(ONLINE_LOOK_EVERY).await;
    }
}

pub fn rssi() -> i32 {
    RSSI.load(Relaxed)
}

pub fn note_traffic() {
    TRAFFIC_S.store(Instant::now().as_secs() as u32, Relaxed);
}

fn now() -> u64 {
    Instant::now().as_millis()
}

fn start_driver(radio: WIFI<'static>) -> Result<WifiController<'static>, WifiError> {
    let auth = AuthenticationMethodConfig::Wpa2Personal(settings::WIFI_PASS.try_into().map_err(|_| WifiError::InvalidArguments)?);
    let station = StationConfig::default()
        .with_ssid(settings::WIFI_SSID.try_into().map_err(|_| WifiError::InvalidArguments)?)
        .with_authentication(auth)
        .with_scan_method(ScanMethod::AllChannels);
    let config = ControllerConfig::default().with_static_rx_buf_num(6).with_rx_ba_win(6).with_initial_config(Config::Station(station));
    let mut controller = WifiController::new(radio, config)?;
    controller.set_power_saving(match settings::NET_WIFI_PS {
        "WIFI_PS_MIN_MODEM" => PowerSaveMode::Minimum,
        "WIFI_PS_MAX_MODEM" => PowerSaveMode::Maximum,
        _ => PowerSaveMode::None,
    })?;
    controller.set_max_tx_power(settings::NET_WIFI_TX_DBM as i8 * 4)?;
    Ok(controller)
}

pub struct Radio {
    pub stack: Stack<'static>,
    pub runner: Runner<'static, Interface>,
    pub controller: WifiController<'static>,
}

pub fn start(radio: WIFI<'static>) -> Option<Radio> {
    if settings::WIFI_SSID == "your-wifi" || settings::WIFI_PASS == "your-wifi-password" {
        info!("wifi: off -- fill in WIFI_SSID / WIFI_PASS in settings.h");
        return None;
    }
    let interface = Interface::station();
    let controller = start_driver(radio).inspect_err(|e| info!("wifi: start failed ({e:?})")).ok()?;
    let mut dhcp = DhcpConfig::default();
    dhcp.hostname = settings::NET_HOSTNAME.try_into().ok();
    static RESOURCES: StaticCell<StackResources<SOCKETS>> = StaticCell::new();
    let rng = Rng::new();
    let seed = (rng.random() as u64) << 32 | rng.random() as u64;
    let (stack, runner) = embassy_net::new(interface, embassy_net::Config::dhcpv4(dhcp), RESOURCES.init(StackResources::new()), seed);
    info!("wifi: joining {}", settings::WIFI_SSID);
    Some(Radio { stack, runner, controller })
}

#[embassy_executor::task]
pub async fn run(mut runner: Runner<'static, Interface>) -> ! {
    runner.run().await
}

fn why(reason: DisconnectReason) -> &'static str {
    match reason {
        DisconnectReason::NoAccessPointFound => ", network not seen",
        DisconnectReason::AuthenticationFailed | DisconnectReason::FourWayHandshakeTimeout | DisconnectReason::HandshakeTimeout => {
            ", wrong password or security mode"
        }
        DisconnectReason::NoAccessPointFoundWithCompatibleSecurity | DisconnectReason::NoAccessPointFoundInAuthmodeThreshold => {
            ", security mode not supported"
        }
        DisconnectReason::AssociationFailed => ", router refused",
        _ => "",
    }
}

async fn leave(controller: &mut WifiController<'static>) {
    let _ = with_timeout(LOOK_EVERY, controller.disconnect_async()).await;
}

async fn join(controller: &mut WifiController<'static>, stack: Stack<'static>, watch: &mut Watch) -> bool {
    match with_timeout(STUCK, controller.connect_async()).await {
        Ok(Ok(_)) if with_timeout(STUCK, stack.wait_config_up()).await.is_ok() => return true,
        Ok(Ok(_)) => info!("wifi: joined, but no address from the router, rejoining"),
        Ok(Err(ConnectionError::Failed(told))) => {
            if watch.refusal_is_news(told.reason as u8, now()) {
                info!("wifi: can't join {} ({:?}{}), retrying", settings::WIFI_SSID, told.reason, why(told.reason));
            }
            return false;
        }
        Ok(Err(e)) => {
            info!("wifi: connect failed ({e:?})");
            Timer::after_secs(1).await;
        }
        Err(TimeoutError) => info!("wifi: no answer from the driver, connecting again"),
    }
    leave(controller).await;
    false
}

fn look(controller: &WifiController<'static>) {
    if let Ok(rssi) = controller.rssi() {
        RSSI.store(rssi, Relaxed);
    }
}

async fn stay(controller: &mut WifiController<'static>, stack: Stack<'static>, watch: &mut Watch) {
    loop {
        match select4(controller.wait_for_disconnect_async(), stack.wait_config_down(), ORDERS.receive(), Timer::after(LOOK_EVERY)).await {
            Either4::First(told) => {
                info!("wifi: disconnected ({:?}), retrying", told.map(|t| t.reason).ok());
                return;
            }
            Either4::Second(()) => {
                info!("wifi: lost the IP address, rejoining");
                return leave(controller).await;
            }
            Either4::Third(Order::Scan) => {
                leave(controller).await;
                return scan(controller).await;
            }
            Either4::Third(order) => obey(controller, order).await,
            Either4::Fourth(()) => {
                look(controller);
                watch.traffic(TRAFFIC_S.load(Relaxed) as u64 * 1000);
                if watch.is_silent(now()) {
                    info!("wifi: no answers from the network for 5 min, rejoining");
                    return leave(controller).await;
                }
            }
        }
    }
}

async fn obey(controller: &mut WifiController<'static>, order: Order) {
    match order {
        Order::Scan => scan(controller).await,
        Order::Info => match controller.ap_info() {
            Ok(at) => {
                let ip = ip().map(core::net::Ipv4Addr::from);
                info!("wifi: {} ch {} rssi {} dBm | IP {ip:?}", at.ssid.as_str(), at.channel, at.signal_strength);
            }
            Err(_) => info!("wifi: not associated"),
        },
        Order::TxPower(dbm) if TX_DBM.contains(&dbm) => match controller.set_max_tx_power(dbm as i8 * 4) {
            Ok(()) => info!("wifi: tx cap set, now {dbm} dBm (until restart)"),
            Err(e) => info!("wifi: tx cap not set ({e:?})"),
        },
        Order::TxPower(_) => info!("wifi: tx usage wifi tx <2-20>"),
    }
}

async fn scan(controller: &mut WifiController<'static>) {
    match controller.scan_async(&ScanConfig::default().with_show_hidden(true)).await {
        Ok(mut heard) => {
            heard.sort_by_key(|ap| -ap.signal_strength);
            info!("wifi: {} networks heard (strongest first)", heard.len());
            for ap in heard.iter().take(30) {
                let name = if ap.ssid.is_empty() { "(hidden)" } else { ap.ssid.as_str() };
                info!("  {name:<32} ch {:2} {:4} dBm {:?}", ap.channel, ap.signal_strength, ap.auth_method);
            }
        }
        Err(e) => info!("wifi: scan failed ({e:?})"),
    }
}

#[embassy_executor::task]
pub async fn keep_joined(mut controller: WifiController<'static>, stack: Stack<'static>) -> ! {
    let mut watch = Watch::new(now());
    loop {
        while let Ok(order) = ORDERS.try_receive() {
            obey(&mut controller, order).await;
        }
        if join(&mut controller, stack, &mut watch).await {
            if let Some(config) = stack.config_v4() {
                look(&controller);
                IP.store(u32::from_be_bytes(config.address.address().octets()), Relaxed);
                info!("wifi: connected to {}, {}, {} dBm", settings::WIFI_SSID, config.address.address(), rssi());
                crate::http::note_online();
            }
            watch.joined(now());
            stay(&mut controller, stack, &mut watch).await;
            IP.store(0, Relaxed);
            RSSI.store(0, Relaxed);
            watch.left(now());
        } else if watch.driver_needs_restart(now()) {
            info!("wifi: down for 10 min, restarting the Wi-Fi driver");
            drop(controller);
            controller = loop {
                // SAFETY: the only other holder of the radio, the controller, was just dropped.
                match start_driver(unsafe { WIFI::steal() }) {
                    Ok(controller) => break controller,
                    Err(e) => info!("wifi: start failed ({e:?})"),
                }
                Timer::after_secs(10).await;
            };
        }
    }
}
