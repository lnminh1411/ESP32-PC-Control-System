//! Bugs the C++ firmware had on the PC link, kept fixed.

use embassy_usb::{Handler, control::Request};
use link::{
    log,
    stats::Stats,
    usb::{Control, Signal},
};

#[test]
fn a_value_no_float_holds_reads_as_missing() {
    let _why = testwhy::why!("646ce07: net_down=Infinity hung the board, a graph line ran 2^31 steps; such values count as missing");
    let mut stats = Stats::default();
    stats.line("@s net_down=Infinity net_up=1e400 cpu_load=5", 0);
    stats.line("@e 1", 0);
    let view = stats.at(0);
    assert!(view.num("net_down").is_nan() && view.num("net_up").is_nan());
    assert_eq!(view.num("cpu_load"), 5.0);
}

#[test]
fn a_text_keeps_all_120_bytes() {
    let _why = testwhy::why!("2a33305: titles cut below the PC's 120 bytes no longer matched its CRC, so their picture never came; keep 120");
    let title = "ệ".repeat(40);
    let mut stats = Stats::default();
    stats.line(&format!("@t media.title {title}"), 0);
    stats.line("@e 1", 0);
    assert_eq!(stats.at(0).text("media.title"), title);
}

#[test]
fn a_terminal_that_raises_rts_first_still_gets_output() {
    let _why = testwhy::why!("1ed880e: pyserial raises RTS, then DTR, which parked the reset sequence and lost all output; connected follows DTR alone");
    let mut terminal = Vec::new();
    let mut control = Control::new(|signal| match signal {
        Signal::Terminal(open) => terminal.push(open),
        other => panic!("{other:?}"),
    });
    for lines in [2, 3] {
        control.control_out(Request::parse(&[0x21, 0x22, lines, 0, 1, 0, 0, 0]), &[]);
    }
    assert_eq!(terminal, [false, true]);
}

#[test]
fn a_key_in_a_log_line_is_cut_out() {
    let _why = testwhy::why!("b3da995: whole URLs with API keys reached the log and Discord; everything after a key mark is cut");
    assert_eq!(log::clean("bad url https://host/data?appid=SECRET&x=1".into()), "bad url https://host/data?appid=<redacted>");
}

#[test]
fn a_warning_tells_the_assistant_card_and_unit() {
    let _why = testwhy::why!("2027-01-01: Claude got \"GPU2 98 (limit 90)\", took the load for a temperature and posted that the readings disagree");
    let load = link::pcwarn::Warning { label: "GPU2", value: 98.0, limit: 90.0, temp: false, level: link::pcwarn::Level::High };
    assert_eq!(load.words(), format!("{} load 98 % (limit 90 %)", settings::PC_GPU2_LABEL));
    let heat = link::pcwarn::Warning { label: "GPU1", value: 82.0, limit: 80.0, temp: true, level: link::pcwarn::Level::Critical };
    assert_eq!(heat.words(), format!("{} temperature 82 C (limit 80 C)", settings::PC_GPU1_LABEL));
}
