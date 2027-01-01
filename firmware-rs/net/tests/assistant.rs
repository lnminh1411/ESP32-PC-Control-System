//! What the assistant may do to the PC without a click, checked against a pretend Claude.

use net::{
    Stats,
    assistant::{Around, Assistant, Out},
    bot::Command,
    claude::Meter,
    clock::Local,
    http::Reply,
    panel::{Night, PANELS, Pc, World},
};
use serde_json::{Value, json};

const ALLOWED: &str = r#"{"s":1700000000,"a":true}"#;

#[derive(Clone)]
struct Desk {
    now: u64,
    idle_s: f64,
    playing: f64,
    shared: f64,
    empty: bool,
    runs: &'static str,
    fresh: bool,
    /// program and title in front, busy program
    front: (&'static str, &'static str),
    heavy: &'static str,
}

const LEFT_ALONE: Desk = Desk { now: 1000, idle_s: 7200.0, playing: 0.0, shared: 0.0, empty: true, runs: "", fresh: true, front: ("code.exe", "main.rs - Editor"), heavy: "" };

impl Stats for Desk {
    fn num(&self, key: &str) -> f64 {
        match key {
            "idle.ok" | "media.ok" => 1.0,
            "pc.idle_s" => self.idle_s,
            "pc.heavy" => f64::from(u8::from(!self.heavy.is_empty())),
            "media.playing" => self.playing,
            "media.share" => self.shared,
            "media.len_s" => 200.0,
            "media.pos_s" => (self.now / 1000 % 200) as f64,
            _ => f64::NAN,
        }
    }

    fn text(&self, key: &str) -> &str {
        match key {
            "media.title" => "Hidden Song",
            "media.list" => "Late | Night",
            "pc.win" => self.front.1,
            "pc.fg_exe" => self.front.0,
            "pc.heavy_by" => self.heavy,
            _ => "",
        }
    }
}

fn with<R>(desk: &Desk, act: impl FnOnce(&World) -> R) -> R {
    let night =
        Night { status: "", low_status: "", window: "", enabled: false, engaged: false, low_on: false, low_pc_only: false, power_quiet: false };
    act(&World {
        now_ms: desk.now,
        unix_ms: Some(1_798_804_800_000 + desk.now as i64),
        local: Some(Local { year: 2027, month: 1, day: 1, weekday: 5, yearday: 1, hour: 14, minute: 0, second: 0 }),
        stats: desk,
        stats_fresh: desk.fresh,
        pc: Pc::On,
        ip: "10.0.0.2",
        rssi: 0,
        door_pressed: 0,
        night,
        presence_on: true,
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
        around: Around { desk_empty: desk.empty, blocks_sleep: desk.runs, pc_since_ms: Some(1), ..Around::default() },
    })
}

/// Runs the assistant for `seconds`; every question gets `verdict`. Returns what was run, what was said, what was asked.
fn live(ai: &mut Assistant, desk: &mut Desk, seconds: u64, verdict: &Value, usb: bool) -> (Vec<Command>, Vec<String>, String) {
    let (mut ran, mut said, mut asked) = (Vec::new(), Vec::new(), String::new());
    for _ in 0..seconds {
        desk.now += 1000;
        with(desk, |world| {
            ai.poll(world);
            if let Some(request) = ai.next_request(&[], world) {
                asked += &request.body;
                let body = json!({"stop_reason": "end_turn", "content": [{"type": "text", "text": verdict.to_string()}], "usage": {}});
                let reply = Reply { status: 200, body: body.to_string().into_bytes(), cut: false, reusable: false, location: None };
                ai.answered(Ok(&reply), world);
            }
        });
        while let Some(out) = ai.next_out() {
            match out {
                Out::Run { command, .. } => ran.push(command),
                Out::Say(message) => said.push(message.headline),
                Out::Probe => ai.probed(Some(usb), desk.now),
                _ => {}
            }
        }
    }
    (ran, said, asked)
}

fn wants(deed: &str) -> Value {
    json!({"lines": [], "say": "tucking it in", "deed": deed, "deed_mode": "do", "why": "idle", "pc": "fine"})
}

#[test]
fn it_sleeps_the_pc_only_when_allowed_and_left_alone() {
    let _why = testwhy::why!("verified 2027-01-01: Claude may ask for sleep at any time; the board alone decides if the PC is really unused");
    let run = |saved: &str, desk: Desk| live(&mut Assistant::load("key", saved), &mut desk.clone(), 600, &wants("sleep"), true).0;
    assert_eq!(run(ALLOWED, LEFT_ALONE), [Command::Sleep]);
    assert_eq!(run("", LEFT_ALONE), [], "still in the watching week");
    assert_eq!(run(ALLOWED, Desk { idle_s: 20.0, ..LEFT_ALONE }), [], "in use");
    assert_eq!(run(ALLOWED, Desk { playing: 1.0, ..LEFT_ALONE }), [], "media plays");
    assert_eq!(run(ALLOWED, Desk { empty: false, ..LEFT_ALONE }), [], "nobody checked the desk");
    assert_eq!(run(ALLOWED, Desk { runs: "obs.exe busy", ..LEFT_ALONE }), [], "a job runs");
}

#[test]
fn claude_can_neither_restart_nor_reset() {
    let _why = testwhy::why!("verified 2027-01-01: a restart needs a click and a reset comes only from the board's own freeze check");
    for deed in ["restart", "reset"] {
        let (ran, ..) = live(&mut Assistant::load("key", ALLOWED), &mut LEFT_ALONE.clone(), 600, &wants(deed), true);
        assert_eq!(ran, [], "{deed}");
    }
}

#[test]
fn a_refused_action_is_not_announced() {
    let _why = testwhy::why!("2027-01-01: \"tucking the PC in\" was posted although the board had refused the sleep; the text now goes with the action");
    let mut desk = Desk { idle_s: 20.0, ..LEFT_ALONE };
    let (_, said, _) = live(&mut Assistant::load("key", ALLOWED), &mut desk, 600, &wants("sleep"), true);
    assert!(said.is_empty(), "{said:?}");
}

#[test]
fn a_reset_needs_a_dead_windows_not_a_dead_helper() {
    let _why = testwhy::why!("verified 2027-01-01: a stopped helper also silences the statistics, but then Windows still takes USB reports");
    for (usb, wanted) in [(true, Vec::new()), (false, Vec::from([Command::Reset]))] {
        let (mut ai, mut desk) = (Assistant::load("key", ALLOWED), LEFT_ALONE);
        live(&mut ai, &mut desk, 30, &wants("none"), usb);
        desk.fresh = false;
        assert_eq!(live(&mut ai, &mut desk, 1200, &wants("none"), usb).0, wanted, "takes USB reports: {usb}");
    }
}

#[test]
fn a_song_is_sent_only_when_the_helper_shares_it() {
    let _why = testwhy::why!("verified 2027-01-01: titles from private tabs and other players must not leave the board");
    for shared in [0.0, 1.0] {
        let mut desk = Desk { idle_s: 20.0, playing: 1.0, shared, ..LEFT_ALONE };
        let (.., asked) = live(&mut Assistant::load("key", ""), &mut desk, 600, &wants("none"), true);
        assert_eq!(asked.contains("Hidden Song"), shared == 1.0);
        assert!(!asked.contains("10.0.0.2"), "the board's address was sent");
    }
}

#[test]
fn spending_before_the_date_is_known_counts() {
    let _why = testwhy::why!("2027-01-01: the first question after a first boot was forgotten when the date arrived, outside the daily cap");
    let mut meter = Meter::new(0, 700);
    meter.new_day(2_027_001);
    assert_eq!(meter.spent_nano, 700);
    meter.new_day(2_027_002);
    assert_eq!(meter.spent_nano, 0);
}

#[test]
fn trends_keep_gaps_and_survive_a_restart() {
    let _why = testwhy::why!("verified 2027-01-01: hours with the PC off must read as off, not as idle, also after the board restarts");
    let hour = |h: i64| 460_000 * 3600 + h * 3600;
    let mut trend = net::trend::Trend::new(3600, 5);
    for (h, load) in [(0, 90.0), (1, 10.0), (1, 30.0), (4, 50.0)] {
        trend.add(hour(h), [load; net::trend::ROWS]);
    }
    assert_eq!(trend.row(0, hour(4)), "90 20 - - 50");
    let mut again = net::trend::Trend::new(3600, 5);
    again.load(&trend.save());
    assert_eq!(again.row(0, hour(5)), "20 - - 50 -");
}

#[test]
fn claude_is_told_to_keep_notes() {
    let _why = testwhy::why!("2027-01-01: notes.md stayed empty all day, the persona said \"usually none\"; a note is now demanded when none was written for 3 h");
    let (mut ai, mut desk) = (Assistant::load("key", ""), LEFT_ALONE);
    let mut verdict = wants("none");
    verdict["notes"] = json!([{"kind": "log", "text": "Long day."}]);
    let mut asks = |seconds, verdict: &Value| {
        let asked = live(&mut ai, &mut desk, seconds, verdict, true).2;
        asked.matches(r#"\"must_note\":true"#).count()
    };
    let silent = wants("none");
    assert_eq!(asks(9 * 60, &silent), 0, "nothing to look back on yet");
    assert!(asks(10 * 60, &silent) >= 1, "demanded");
    asks(10 * 60, &verdict);
    assert_eq!(asks(2 * 3600, &silent), 0, "it has just written one");
    assert!(asks(2 * 3600, &silent) >= 1, "again hours later");
}

#[test]
fn songs_and_windows_survive_a_restart() {
    let _why = testwhy::why!("verified 2027-01-01: play counts and window hours are kept in flash; a board restart during a song is not one more play");
    let (mut ai, mut desk) = (Assistant::load("key", ""), Desk { playing: 1.0, shared: 1.0, idle_s: 5.0, ..LEFT_ALONE });
    live(&mut ai, &mut desk, 390, &wants("none"), true);
    assert!(with(&desk, |w| ai.diary(true, w))[0].starts_with("Hidden Song -  () | 2x | "), "played twice in 390 s of a 200 s song");
    let mut files = [String::new(), String::new()];
    for _ in 0..900 {
        desk.now += 1000;
        with(&desk, |w| ai.poll(w));
        while let Some(out) = ai.next_out() {
            if let Out::SaveFile { name, text } = out {
                files[usize::from(name == net::assistant::WINDOWS_FILE)] = text;
            }
        }
    }
    assert!(files[0].ends_with(" | Late / Night\n"), "{}", files[0]);
    let count = |ai: &Assistant, desk: &Desk| with(desk, |w| ai.diary(true, w))[0].split(" | ").nth(1).map(str::to_string);
    let mut again = Assistant::load("key", "");
    again.load_files(&files[0], &files[1], String::new());
    let before = count(&again, &desk);
    live(&mut again, &mut desk, 15, &wants("none"), true);
    assert_eq!(count(&again, &desk), before);
    assert!(with(&desk, |w| again.diary(false, w)).iter().any(|l| l.contains("main.rs - Editor (")));
}

#[test]
fn notes_keep_the_owners_lines_and_the_newest_log() {
    let _why = testwhy::why!("verified 2027-01-01: over the limit only old log lines go; Claude can take back a fact but nothing the owner wrote");
    let mut book = net::notebook::Notebook::default();
    assert!(book.change("pc", "RAM 64 GB", "", 2000) && book.change("fact", "Sleeps late.", "", 2000));
    assert!(!book.change("fact", "Sleeps late.", "", 2000), "twice");
    assert!(!book.change("drop", "RAM 64 GB", "", 2000), "not Claude's line");
    for i in 0..200 {
        book.change("log", &format!("line {i}"), "2027-01-01 12:00", 2000);
    }
    let text = book.text();
    assert!(text.len() <= 2000 && text.ends_with("line 199\n") && !text.contains("line 0\n"), "{text}");
    assert!(text.contains("## PC\n- RAM 64 GB\n") && text.contains("- Sleeps late.\n\n## Log\n"), "{text}");
}

#[test]
fn small_talk_keeps_its_distance() {
    let _why = testwhy::why!("2027-01-01: every song change could start a message, ten of them stood in #checkins within an hour; now at least 15 min apart");
    let mut desk = Desk { idle_s: 5.0, playing: 1.0, shared: 1.0, ..LEFT_ALONE };
    let mut ai = Assistant::load("key", "");
    assert!(live(&mut ai, &mut desk, 14 * 60, &wants("none"), true).1.len() <= 1, "a routine look may still speak once");
    let said = live(&mut ai, &mut desk, 2 * 3600, &json!({"lines": [], "say": "", "deed": "none", "deed_mode": "none"}), true).2;
    assert!(said.matches(r#"\"ask\":[\"event\""#).count() == 0, "a song must not ask by itself");
}

#[test]
fn a_busy_program_comes_with_its_window_title() {
    let _why = testwhy::why!("2027-01-01: Claude said \"javaw let go\" while Minecraft was still open; it got only the .exe name and \"finished\" for a mere drop in CPU load");
    let mut ai = Assistant::load("key", "");
    let mut desk = Desk { idle_s: 5.0, front: ("javaw.exe", "Minecraft 1.21.1"), heavy: "javaw.exe 5.3", ..LEFT_ALONE };
    live(&mut ai, &mut desk, 11 * 60, &wants("none"), true);
    desk.front = ("brave.exe", ""); // private: no title
    desk.runs = "brave.exe 2.0 busy";
    desk.heavy = "";
    let asked = live(&mut ai, &mut desk, 5 * 60, &wants("none"), true).2;
    assert!(asked.contains("Minecraft 1.21.1") && asked.contains("used a lot of CPU for"), "{asked}");
    assert!(asked.contains("javaw.exe (last window") && !asked.contains("job finished"), "{asked}");
    assert!(asked.contains("brave.exe 2.0 busy"), "a window without a title adds nothing");
}

#[test]
fn bad_texts_never_reach_claude() {
    let _why = testwhy::why!("verified 2027-01-01: titles, songs and notes pass the content guard first; one bad title must not hide the good ones beside it");
    let list: Vec<&str> = include_str!("../src/guard_terms.txt").lines().collect();
    assert!(list.windows(2).all(|w| w[0] < w[1]), "the list is searched by halves: byte order, no doubles");
    let guard = net::guard::Guard::default();
    for bad in ["Some HENTAI site", "JHenTai", "myp0rnsite", "h3nt@i - Brave", "a blow-job", "rule 34", "Rule34 | x", "b00bs", "sexy schoolgirl", "a sexy 15 yo", "【18禁】 x"] {
        assert!(guard.is_unfit(bad), "{bad}");
    }
    for good in ["Killer Queen", "Highway to Hell", "Essex weather", "Minecraft 1.21.1", "RAM 717 MB, 55 C", "pawn.rs - Editor", "children of men", "Sussex 4455", "Phúc Lộc Thọ"] {
        assert!(!guard.is_unfit(good), "{good}");
    }
    let mut ai = Assistant::load("key", "");
    ai.load_files("", "", "## Facts\n- Likes hentai.\n- Sleeps late.\n".into());
    let mut desk = Desk { idle_s: 5.0, front: ("x.exe", "porn - Player"), ..LEFT_ALONE };
    live(&mut ai, &mut desk, 60, &wants("none"), true);
    desk.front.1 = "main.rs - Editor";
    let asked = live(&mut ai, &mut desk, 20 * 60, &wants("none"), true).2;
    assert!(asked.contains("main.rs - Editor") && asked.contains("(hidden)") && asked.contains("Sleeps late"), "{asked}");
    assert!(!asked.contains("porn") && !asked.contains("hentai"), "{asked}");
    desk.front.1 = "Hot stepmom gets caught with the neighbor"; // no listed word: the network's job
    live(&mut ai, &mut desk, 180, &wants("none"), true);
    desk.front.1 = "Cooking dinner with my stepmom - YouTube";
    let asked = live(&mut ai, &mut desk, 20 * 60, &wants("none"), true).2;
    assert!(asked.contains("Cooking dinner") && asked.contains("(hidden)") && !asked.contains("caught with"), "{asked}");
}

#[test]
fn the_title_network_counts_like_the_trainer() {
    let _why = testwhy::why!("verified 2027-01-01: the Rust network gives the trainer's exact 8-bit scores; a shifted step or row would only make it quietly worse");
    let scores = [
        ("Minecraft NeoForge 1.21.1 - Singleplayer", -22616),
        ("Cà phê sữa đá ở Hà Nội", -113134),
        ("ロストワンの号哭 - Neru", -100527),
        ("main.rs - Editor", -62079),
        ("PPPP (feat. Hatsune Miku) - TAK", -79333),
        ("", -42012),
        ("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", -4818),
        ("Training AI Waitroom", -5768),
    ];
    for (title, score) in scores {
        assert_eq!(net::guard_net::score(title), score, "{title}");
    }
}

#[test]
fn vocaloid_titles_are_not_hidden() {
    let _why = testwhy::why!("2027-01-01: the title network hid 196 of 238 Vocaloid songs as \"【MV】title / artist\", because it had never seen such brackets in training");
    let guard = net::guard::Guard::default();
    for title in [
        "【MV】Rabbit Hole / DECO*27 feat. Hatsune Miku - DECO*27 (Brave)",
        "【MV】ロストアンブレラ / 稲葉曇 - 稲葉曇 (Brave)",
        "【MV】Poison Girl / Camellia - Camellia (Brave)",
        "【MV】みくみくにしてあげる♪ / ika - ika (Brave)",
    ] {
        assert!(!guard.is_bad_title(title), "{title}");
    }
    assert!(guard.is_bad_title("【MV】Hot stepmom gets caught with the neighbor"), "brackets must not be a way past it");
}

#[test]
fn bad_titles_reach_neither_discord_nor_a_push() {
    let _why = testwhy::why!("2027-01-01: a busy or crashed program came with its last window title in the message, the push and the log that Discord copies, adult or not");
    for title in ["Hot stepmom gets caught with the neighbor", "Some hentai site", "Minecraft 1.21.1"] {
        let mut ai = Assistant::load("", ""); // without Claude the board words its messages itself
        let mut desk = Desk { idle_s: 5.0, front: ("player.exe", title), heavy: "player.exe 5.3", ..LEFT_ALONE };
        let mut told = String::new();
        for second in 0..13 * 60 {
            desk.now += 1000;
            if second == 11 * 60 {
                desk.heavy = "";
                with(&desk, |w| ai.crashed("Crash".into(), &[format!("player.exe crashed (last window \"{title}\")")], w));
            }
            with(&desk, |w| {
                ai.poll(w);
                ai.next_request(&[], w);
            });
            while let Some(out) = ai.next_out() {
                match out {
                    Out::Say(said) => told += &format!("{}\n{}\n", said.headline, said.facts),
                    Out::Push { title, text, .. } => told += &format!("{title}\n{text}\n"),
                    Out::Log(text) | Out::Show(text) => told += &format!("{text}\n"),
                    _ => {}
                }
            }
        }
        assert!(told.contains("Crash") && told.contains("player.exe crashed"), "{told}");
        assert_eq!(told.contains(title), title.starts_with("Minecraft"), "{told}");
    }
}

#[test]
fn a_web_search_is_read_and_paid_for() {
    let _why = testwhy::why!("verified 2027-01-01: after a search the answer is the last text, each search costs a cent, and a refused search tool must not silence the assistant for an hour");
    let reply = |status: u16, body: Value| Reply { status, body: body.to_string().into_bytes(), cut: false, reusable: false, location: None };
    let found = json!({"stop_reason": "end_turn", "usage": {"server_tool_use": {"web_search_requests": 1}}, "content": [
        {"type": "text", "text": "I'll look that up."},
        {"type": "server_tool_use", "name": "web_search", "input": {"query": "new game"}},
        {"type": "web_search_tool_result", "content": []},
        {"type": "text", "text": "{\"say\": \"found it\"}"},
    ]});
    let mut meter = Meter::new(1, 0);
    assert_eq!(meter.answered(Ok(&reply(200, found.clone())), 0).unwrap()["say"], "found it");
    assert_eq!((meter.spent_nano, meter.searches_today(), meter.searched.as_slice()), (10_000_000, 1, &["new game".to_string()][..]));
    for _ in 0..9 {
        assert!(meter.may_search());
        meter.answered(Ok(&reply(200, found.clone())), 0).unwrap();
    }
    assert!(!meter.may_search(), "ten a day");
    let mut meter = Meter::new(1, 0);
    meter.answered(Ok(&reply(400, json!({"error": {"message": "Web search is not enabled for this organization"}}))), 0).unwrap_err();
    assert!(!meter.may_search() && meter.blocked(5 * 60_000).is_none(), "the next question goes out without it");
}
