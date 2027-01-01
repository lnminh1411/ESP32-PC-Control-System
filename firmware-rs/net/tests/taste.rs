use net::taste;

const SAID: [&str; 4] = [
    "Round two of the mob video, and you're back at the desk. Don't let the stream eat the whole evening.",
    "Honestly the 3050 has spent the last hour on sacrificed rooks and queens that gave up for one knight. It isn't tired, it's entertained.",
    "17 C and cloudy out there with no rain for a good while, and you're indoors watching rooks get sacrificed. Bold choice.",
    "Nobody here, so I guard the chair.",
];

#[test]
fn worn_subjects_repeats_and_questions_are_turned_down() {
    let _why = testwhy::why!("2027-01-01: the graphics card was in 3 of 5 messages, rooks in 3 in a row, and one asked a question the board cannot hear the answer to; the persona forbade repeats and the model forgot");
    let said = SAID.map(String::from);
    let why = |text: &str, news: bool| taste::fault(text, said.iter(), news).unwrap_or_default();
    assert!(why("RTX 3050 pinned at 100% and still only 58 C. Show-off.", false).contains(taste::CARDS));
    assert!(why("Another rook is gone, nya~", false).contains("rook"));
    assert!(why("The night is young, or is it?", true).contains("asks"));
    assert!(why("An hour of sacrificed rooks and queens for one knight, entertained.", true).contains("repeats"));
    assert_eq!(why("Minecraft is open again, build me a cat tower! ✨", false), "");
    assert_eq!(why("Rain starts in 20 minutes, take the umbrella.", true), "", "news may be about a worn subject");
    let named = ["Minh, the sky is clear.", "Minh, the build is done.", "All yours, Minh."].map(String::from);
    assert_eq!(taste::fault("Minh, Minecraft is open!", named.iter(), false), None, "the owner's name is no subject");
    assert_eq!(taste::fault("RTX 3050 is at 98%, nya~", said[3..].iter(), false), None, "a rested subject may come back");
}

#[test]
fn nya_stays_rare() {
    let _why = testwhy::why!("2027-01-01: the owner wants a nya in one of three to five messages, and the model put one in nearly all of them");
    let said = ["Hi, nya~", "NyAIka is here.", "All quiet."].map(String::from);
    assert!(!taste::nya_due(said[..2].iter(), 0) && taste::nya_due(said.iter(), 0), "the third message after one, at the earliest");
    assert!(!taste::nya_due(said.iter(), 1), "or later");
    assert_eq!(taste::without_nya("Only 58 C. Show-off, nya~ 💖"), "Only 58 C. Show-off. 💖");
    assert_eq!(taste::without_nya("Nya! NyAIka sees you, nya, all evening!"), "NyAIka sees you, all evening!");
}

#[test]
fn the_board_s_own_bot_is_not_cute() {
    let _why = testwhy::why!("2027-01-02: the control panel bot posted the weather with a nya and a paw; that bot has the dry voice, only NyAIka is cute");
    assert_eq!(taste::plain("AQI 146, so keep the window shut, nya~ 🐾"), "AQI 146, so keep the window shut.");
}
