//! Bugs the C++ firmware had, which must not come back.

use std::collections::HashMap;

use logic::{Action, Actions, Clock, Fix, Inputs, Light, Pc, PcState, Phone, Reply, Rules, Saved, Stats, Surroundings, Value, Weather};

const NOON: u32 = 1_767_268_800;

#[derive(Default)]
struct Flash(HashMap<String, Value>);

impl Flash {
    fn take(&mut self, out: &mut Actions) -> Vec<Action> {
        for action in out.iter() {
            if let Action::Save { space, key, value } = action {
                self.0.insert(format!("{space}/{key}"), value.clone());
            }
        }
        core::mem::take(out)
    }

    fn get(&self, space: &str, key: &str) -> Option<Value> {
        self.0.get(&format!("{space}/{key}")).cloned()
    }
}

macro_rules! read {
    ($name:ident, $kind:ident, $type:ty) => {
        fn $name(&mut self, space: &str, key: &str) -> Option<$type> {
            match self.get(space, key)? {
                Value::$kind(value) => Some(value),
                other => panic!("{space}/{key} is {other:?}"),
            }
        }
    };
}

impl Saved for Flash {
    read!(u8, U8, u8);
    read!(i8, I8, i8);
    read!(u32, U32, u32);
    read!(str, Str, String);
    read!(blob, Blob, Vec<u8>);
}

struct Sample(HashMap<&'static str, String>);

impl Stats for Sample {
    fn num(&self, key: &str) -> f64 {
        self.0.get(key).and_then(|v| v.parse().ok()).unwrap_or(f64::NAN)
    }

    fn text(&self, key: &str) -> &str {
        self.0.get(key).map_or("", |v| v)
    }
}

fn inputs(stats: &Sample, on: bool, ms: u64) -> Inputs<'_> {
    Inputs {
        clock: Clock { ms, unix: NOON + (ms / 1000) as u32, utc_offset_s: 0 },
        pc: Pc { stats, state: if on { PcState::On } else { PcState::Off }, fresh: on, samples: 1 },
        phone: Phone::default(),
        home: None,
        usb_suspended: !on,
        net_up: true,
        mac_known: true,
        random: 7,
    }
}

fn displays_on_line(actions: &[Action]) -> Option<String> {
    actions.iter().find_map(|a| match a {
        Action::PcLine(line) if line.ends_with("power all on\n") => Some(line.split(' ').nth(1).unwrap().into()),
        _ => None,
    })
}

#[test]
fn displays_come_back_after_a_night_that_ended_with_the_pc_off() {
    let _why = testwhy::why!(
        "2b81b5e: PC displays stayed off after a night the PC slept through; turning them on is owed in NVS and retried until the PC answers ok"
    );
    let (mut flash, mut out) = (Flash::default(), Actions::new());
    let mut stats = Sample(HashMap::from([("hw.ok", "1".into()), ("idle.ok", "1".into()), ("pc.idle_s", "0".into())]));
    let mut rules = Rules::load(&mut flash, 1);
    rules.start_night(true, &inputs(&stats, true, 1000), &mut out);
    rules.start_night(false, &inputs(&stats, false, 9000), &mut out);
    assert_eq!(displays_on_line(&flash.take(&mut out)), None, "sent to a PC that is off");

    let mut rules = Rules::load(&mut flash, 2);
    let mut poll = |stats: &Sample, ms, flash: &mut Flash| {
        rules.poll(&inputs(stats, true, ms), &mut out);
        displays_on_line(&flash.take(&mut out))
    };
    let first = poll(&stats, 2000, &mut flash).expect("not sent once the PC is back");
    stats.0.insert("monctl.reply", format!("{first} err not ready"));
    assert_eq!(poll(&stats, 4000, &mut flash), None);
    let second = poll(&stats, 33_000, &mut flash).expect("not sent again after an error");
    stats.0.insert("monctl.reply", format!("{second} ok"));
    assert_eq!(poll(&stats, 35_000, &mut flash), None);
    assert_eq!(flash.u8("night", "monon"), Some(0));
    assert_eq!(poll(&stats, 90_000, &mut flash), None, "sent again after ok");
}

#[test]
fn backlights_are_dark_while_the_pc_powers_on() {
    let _why = testwhy::why!("862278e: the PC's power-on sagged the 5 V rail and browned the board out; backlights go dark before the wake and stay so after it");
    let (stats, mut out) = (Sample(HashMap::new()), Actions::new());
    let mut rules = Rules::load(&mut Flash::default(), 1);
    let duty = |light: &Light, ms| light.panel_duty(0, ms);
    assert!(duty(&rules.light, 1000) > 0);
    rules.wake_pc(false, &inputs(&stats, false, 1000), &mut out).unwrap();
    let place = |wanted: fn(&Action) -> bool| out.iter().position(wanted).unwrap();
    assert!(place(|a| *a == Action::ApplyLight) < place(|a| matches!(a, Action::Wake { .. })));
    assert_eq!(duty(&rules.light, 4000), 0, "lit while the wake goes out");
    rules.wake_done(Some(true), None, 5000, &mut out).unwrap();
    let dark = settings::POWER_WAKE_DIM_MS as u64;
    assert_eq!(duty(&rules.light, 5000 + dark - 1), 0);
    assert!(duty(&rules.light, 5000 + dark) > 0);
}

fn lines(out: &mut Actions, end: &str) -> Vec<String> {
    let lines = core::mem::take(out).into_iter().filter_map(|a| if let Action::PcLine(line) = a { Some(line) } else { None });
    lines.filter(|line| line.contains(end)).collect()
}

#[test]
fn a_line_the_pc_never_got_is_sent_again() {
    let _why = testwhy::why!(
        "Rust port 2026-12-29: a hibernate or displays line lost on USB counted as sent, so a woken PC stayed on while away; a lost line goes out again when the C++ would, a sent one never"
    );
    let mut stats = Sample(HashMap::from([
        ("hw.ok", "1".into()),
        ("idle.ok", "1".into()),
        ("pc.idle_s", "9000".into()),
        ("pc.hib", "1".into()),
        ("power.ack", "sleep 7".into()),
    ]));
    let (mut rules, mut out) = (Rules::load(&mut Flash::default(), 1), Actions::new());
    let mut poll = |rules: &mut Rules, stats: &Sample, on: bool, lat: f64, s: u64, end: &str| {
        let fix = Fix { lat, lon: 0.0, accuracy_m: 5, taken_unix: NOON + s as u32, replay: false, age_s: 0 };
        let phone = Phone { enabled: true, valid: true, fix: Some(fix) };
        rules.poll(&Inputs { phone, home: Some((0.0, 0.0)), ..inputs(stats, on, s * 1000) }, &mut out);
        lines(&mut out, end)
    };
    let told = |rules: &mut Rules, line: &[String], sent: bool, s: u64| rules.pc_line_told(&line[0], sent, s * 1000, &mut Actions::new());
    let none = Vec::<String>::new();

    let displays = "power all sleep";
    for number in 1..=3 {
        stats.0.insert("pc.present", format!("{number} no empty 90"));
        let sent = poll(&mut rules, &stats, true, 0.0, number * 10, displays);
        assert_eq!(sent.len(), usize::from(number == 2), "check {number}");
        if number == 2 {
            told(&mut rules, &sent, false, 20);
        }
    }
    let again = poll(&mut rules, &stats, true, 0.0, 50, displays);
    assert_eq!(again.len(), 1, "a lost displays line goes out again after 30 s");
    told(&mut rules, &again, true, 50);
    assert_eq!(poll(&mut rules, &stats, true, 0.0, 90, displays), none, "sent twice");

    const NIGHT: u64 = 11 * 3600;
    rules.start_night(true, &inputs(&stats, true, NIGHT * 1000), &mut Actions::new());
    let sleep = poll(&mut rules, &stats, true, 0.0, NIGHT + 1, "!power");
    assert_eq!(sleep, ["!power sleep 7\n"]);
    told(&mut rules, &sleep, true, NIGHT + 1);
    poll(&mut rules, &stats, false, 0.0, NIGHT + 10, "");
    for s in [20, 30] {
        poll(&mut rules, &stats, false, 1.0, NIGHT + s, "");
    }
    rules.wake_done(Some(true), None, (NIGHT + 30) * 1000, &mut Actions::new()).unwrap();
    let hibernate = poll(&mut rules, &stats, true, 1.0, NIGHT + 40, "!power");
    assert_eq!(hibernate, ["!power hibernate 7\n"]);
    told(&mut rules, &hibernate, false, NIGHT + 40);
    assert_eq!(poll(&mut rules, &stats, true, 1.0, NIGHT + 43, "!power"), none, "sooner than 5 s");
    let again = poll(&mut rules, &stats, true, 1.0, NIGHT + 45, "!power");
    assert_eq!(again, ["!power hibernate 7\n"], "a lost hibernate line goes out again after 5 s");
    told(&mut rules, &again, true, NIGHT + 45);
    for s in [50, 60, 120] {
        assert_eq!(poll(&mut rules, &stats, true, 1.0, NIGHT + s, "!power"), none, "hibernate sent twice");
    }
}

fn rain_everywhere() -> String {
    let times: Vec<String> = (0..10).map(|q| (NOON - 1800 + q * 900).to_string()).collect();
    let point = format!(r#"{{"minutely_15":{{"time":[{}],"precipitation":[{}]}}}}"#, times.join(","), ["0.5"; 10].join(","));
    format!("[{}]", vec![point; 17].join(","))
}

#[test]
fn open_meteo_alone_against_a_dry_radar_only_watches() {
    let _why = testwhy::why!(
        "b0fcf04: nine in ten rain warnings that only Open-Meteo saw were false; with the radar dry at the place it is a watch, never a post"
    );
    let mut flash = Flash::default();
    for (key, value) in [("home_lat", "12.0"), ("home_lon", "34.0")] {
        flash.0.insert(format!("wx/{key}"), Value::Str(value.into()));
    }
    let mut out = Actions::new();
    let mut weather = Weather::load(&mut flash, &mut out);
    let clock = Clock { ms: 60_000, unix: NOON, utc_offset_s: 0 };
    let s = Surroundings { clock, phone: Phone::default(), net_up: true, discord_up: true };
    let frames = format!(r#"{{"host":"https://tilecache.rainviewer.com","radar":{{"past":[{{"time":{},"path":"/v2/radar/a"}}]}}}}"#, NOON - 300);
    let rain = rain_everywhere();
    let mut tiles = 0;
    while let Some(request) = weather.next_request(&s, &mut out) {
        let body: &[u8] = if request.url.contains("past_minutely_15=2") {
            rain.as_bytes()
        } else if request.url.contains("weather-maps") {
            frames.as_bytes()
        } else if request.url.contains("/256/") {
            assert!(weather.home_rain().raining, "the forecast must warn before the radar has its say");
            tiles += 1;
            include_bytes!("no_echo.png")
        } else {
            b""
        };
        weather.answer(&Reply { status: if body.is_empty() { 500 } else { 200 }, body, error: "" }, &s, &mut out);
    }
    assert_eq!(tiles, 1);
    let alert = weather.home_rain();
    assert!(alert.watch && !alert.active && !alert.raining, "{alert:?}");
    assert!(!out.iter().any(|a| matches!(a, Action::Post { .. })));
}
