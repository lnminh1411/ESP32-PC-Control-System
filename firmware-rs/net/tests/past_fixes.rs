//! Faults the C++ firmware once had, kept fixed.

use net::{
    Stats,
    assistant::{Around, Assistant},
    bot::{Bot, Saved},
    clock::Clock,
    gateway::{Ids, Retry},
    http::{Method, Reply},
    mqtt::{Broker, Outage, Reader, broker},
    owntracks::{Now, RULES, Rules, Tracker},
    panel::{Night, PANELS, Pc, World},
};

const START_S: i64 = 1_790_000_000;

fn at(ms: u64) -> Now {
    Now { ms, unix_s: Some(START_S + ms as i64 / 1000), nonce: [7; 24] }
}

fn fix(lat: f64, taken_s: i64) -> Vec<u8> {
    format!(r#"{{"_type":"location","lat":{lat},"lon":0,"tst":{taken_s},"acc":10}}"#).into_bytes()
}

#[test]
fn a_burst_of_saved_fixes_counts_only_by_its_newest() {
    let _why = testwhy::why!("77022c6: fixes a phone had saved while offline switched the displays off; they settle first and never mean away");
    let mut phone = Tracker::new(Rules { secret: "", ..RULES });
    phone.message("owntracks/a/b", &fix(3.0, START_S - 900), at(1000));
    phone.poll(Some((0.0, 0.0)), at(1500));
    assert!(phone.position(at(1500)).is_none(), "a fix counted inside the burst");
    phone.message("owntracks/a/b", &fix(0.0, START_S - 600), at(2000));
    phone.poll(Some((0.0, 0.0)), at(60_000));
    let position = phone.position(at(60_000)).expect("settled");
    assert_eq!(position.lat, 0.0);
    assert!(position.replay, "a ten minute old fix is a replay");
}

#[test]
fn an_unsealed_position_is_ignored_once_a_key_is_set() {
    let _why = testwhy::why!("b3da995: anyone who could publish on the topic could move the phone; with a key only sealed messages count");
    let mut phone = Tracker::new(Rules { secret: "test-key", ..RULES });
    phone.message("owntracks/a/b", &fix(1.0, START_S), at(1000));
    phone.poll(None, at(60_000));
    assert!(phone.position(at(60_000)).is_none());
}

#[test]
fn a_bare_broker_name_means_tls() {
    let _why = testwhy::why!("a7d15ad: a broker address without a scheme did not connect; it is TLS on port 8883");
    assert_eq!(broker("broker.test"), Some(Broker { host: "broker.test", port: 8883, tls: true }));
}

#[test]
fn the_gateway_is_tried_again_within_half_a_minute() {
    let _why = testwhy::why!("Rust port 2026-12-29: no Discord for up to 5 min after an outage; the wait between tries stops growing at 30 s");
    let mut retry = Retry::default();
    let waits: Vec<_> = (0..12).map(|_| retry.wait_ms(None, 0).expect("an outage never ends the tries")).collect();
    assert!(waits.iter().all(|ms| (5000..=30_000).contains(ms)), "{waits:?}");
    assert_eq!(retry.wait_ms(Some(4004), 0), None, "a refused token stops the tries");
}

#[test]
fn a_refused_broker_login_is_logged_once_for_each_outage() {
    let _why = testwhy::why!(
        "Rust port 2026-12-29: a refused MQTT login was logged every 10 s, and errors after a good connection never; a refusal is a failure, a good login ends it"
    );
    let mut outage = Outage::default();
    let mut logged = |code: u8| {
        let mut packets = Reader::default();
        packets.feed(&[0x20, 2, 0, code]);
        let refused = outage.hear(&packets.event().expect("a login answer"));
        assert_eq!(refused, if code == 0 { Ok(()) } else { Err(code) });
        outage.is_news()
    };
    assert_eq!([5, 5, 5].map(&mut logged), [true, false, false]);
    assert_eq!([0, 5, 5].map(&mut logged), [true, false, false], "a good login must arm the log again");
}

struct NoStats;
impl Stats for NoStats {
    fn num(&self, _: &str) -> f64 {
        f64::NAN
    }
    fn text(&self, _: &str) -> &str {
        ""
    }
}

fn world(now_ms: u64) -> World<'static> {
    let night =
        Night { status: "", low_status: "", window: "", enabled: false, engaged: false, low_on: false, low_pc_only: false, power_quiet: false };
    World {
        now_ms,
        unix_ms: None,
        local: Clock::default().local(now_ms),
        stats: &NoStats,
        stats_fresh: false,
        pc: Pc::On,
        ip: "10.0.0.2",
        rssi: 0,
        door_pressed: 0,
        night,
        presence_on: false,
        presence_status: "",
        hibernate_on: None,
        led_on: false,
        led_max: 50,
        backlight: [0; PANELS],
        displays_off: false,
        displays_idle: false,
        faces: ["auto"; PANELS],
        internal_free: 0,
        psram_free: 0,
        reset_reason: "",
        around: Around::default(),
    }
}

const IDS: Ids =
    Ids { token: "t", app: "1", guild: "2", owner: "42", pc: "", weather: "", checkins: "", checkins_token: "", log: "", control: "7", bridge: ["", ""], act: "", act_key: "" };

#[test]
fn a_confirm_button_on_the_standing_panel_is_not_wiped() {
    let _why = testwhy::why!("f366c8b: the standing panel's refresh removed a confirm button before it could be pressed; the refresh waits for it");
    let mut bot = Bot::new(IDS, Saved { control_channel: "7".into(), control_message: "99".into(), tune_alerted: false, assistant: Assistant::default() });
    let reply = Reply { status: 200, body: b"{}".to_vec(), cut: false, reusable: true, location: None };
    let run = |bot: &mut Bot, from_ms: u64, to_ms: u64| {
        let mut edits = 0;
        for now in (from_ms..to_ms).step_by(100) {
            bot.poll(&world(now));
            while let Some(request) = bot.next_request(now) {
                edits += usize::from(request.method == Method::Patch && request.path.ends_with("/channels/7/messages/99"));
                bot.request_done(Ok(&reply), &world(now));
            }
        }
        edits
    };
    bot.gateway_text(r#"{"op":0,"s":1,"t":"READY","d":{"user":{"id":"9","username":"b"}}}"#, 0, &world(0));
    assert_eq!(run(&mut bot, 0, 1000), 1);
    let click = r#"{"op":0,"s":2,"t":"INTERACTION_CREATE","d":{"id":"5","token":"x","type":3,"member":{"user":{"id":"42"}},"message":{"id":"99"},"data":{"custom_id":"shutdown"}}}"#;
    bot.gateway_text(click, 0, &world(1000));
    assert_eq!(run(&mut bot, 1000, 60_000), 0, "refreshed over the question");
    assert_eq!(run(&mut bot, 60_000, 70_000), 1, "the unanswered question must go away");
}
