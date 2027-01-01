# The assistant (Claude on the board)

The board can ask Claude Haiku 5.5 to watch the PC with it. Claude words the
announcements, drops by in Discord, judges how the PC is doing and proposes
actions. The board decides what actually happens: every action passes its own
checks first, and everything still works with fixed wording when Claude is
unreachable, over budget or switched off.

It is off until `ANTHROPIC_API_KEY` is set.

## What it can do

It sees:

- CPU and graphics card load and temperature, RAM, how full drive C is, uptime,
  a waiting Windows update, running AI jobs, and what keeps the PC awake
- the same readings for the last 2 hours, 24 hours and 14 days
- whether you use the PC, sit at the desk or are away, the weather, and your city
- the current song and its playlist, and the last 300 songs with play counts
- the window titles of the last 24 hours
- which programs use the graphics cards, with the script's name for Python and the like
- crashes, hangs, hardware errors and driver resets
- its own notes, and the background you wrote there

It has two voices. Check-ins and comments are NyAIka, the cheerful cat-girl assistant from
the PC's own AI, with some dry humor. Headlines of announcements and messages with buttons
come from the board's own bot, and those are deadpan and never cute. Bad news is said
plainly first in both. To change a voice, edit `persona.txt`.

Before a check-in goes out, the board compares it with the last messages (`taste.rs`). It
turns down a repeat, a subject that came up too recently, and any question, because it
cannot hear the answer. It also allows a "nya" only in one of three to five messages. Claude gets one more try, then it stays quiet. Real news may be
about a recent subject, and trouble always goes out.

It can:

- write announcements, check-ins, a summary of what you missed and a weekly recap
- judge whether the PC is fine, busy or in trouble
- write, correct and delete its own notes
- search the web when it needs a fact, at most once per question and ten times a day
- lock the PC, switch the board's screens, and switch low power mode
- put the PC to sleep, hibernate it, or reset it when it is frozen, after a
  7-day trial and your permission
- suggest night mode, a screenshot or a restart, with buttons for you to press
- learn from your button presses which actions you want done without asking

It can't:

- read or answer Discord messages. It only sees button presses
- see the screen, files, private browser windows or password managers
- know your exact position. It gets the city name only
- run programs or commands, or use the door, fans or RGB
- restart the PC without your click, skip the board's own checks, or spend more
  than the daily limit

## Turn it on

1. Create a key in the Claude Console for this board only, and give it a
   monthly limit there.
2. In `firmware-rs/settings/settings.h`, set `ANTHROPIC_API_KEY`, and
   `DISCORD_CH_CHECKINS` to the id of a #checkins channel (empty: check-ins go
   to #pc-announcement).
3. Optional: to let another bot post the messages, such as NyAIka, set
   `DISCORD_CHECKINS_TOKEN` to its token and give that bot View Channel, Send
   Messages and Embed Links in #checkins. Messages with buttons still come from
   the board's bot, because Discord sends a click to the bot that posted it. If
   the other bot is refused, the board's bot takes over until the next restart.
4. Build and flash the board, then build and install the helper. An older
   helper works, but then the board gets no crash reports, songs or window titles.

The key is compiled into the board image. Never share a built image, and see
[security.md](security.md).

## What it does

| Job | When |
|---|---|
| Looks at the PC | Every 3 to 5 min while the PC is on. Says nothing unless something is off or a suggestion would help |
| Checks in | In #checkins, at a random moment 15 to 30 min after the last chance. Claude may stay silent when it has nothing new to say |
| Reacts to events | PC on, back at the desk, left home with the PC on, a finished AI job, a warning, a crash. Events within 2 min share one message. Small talk keeps 15 min from the last message, and a song change never starts one |
| Words the announcements | The headline is Claude's. The original text stays under it. Urgent posts (and the emergency push) never wait for Claude |
| Reports crashes | Board crash logs, and on the PC program crashes and hangs, hardware errors and display driver resets from the Windows event log |
| Sums up | What you missed while away, and a recap on Monday at 9:00 |

Songs count only when they come from Spotify or from Brave with no private
window open. If the helper can't tell, it says nothing about the song
([helper.md](helper.md)).

With each question Claude gets the PC's recent past as rows of numbers: the last
2 hours in 10-minute steps, the last 24 hours by the hour, and the last 14 days.
They cover CPU and graphics card load and temperature, RAM, and how much you
used the PC. The hours and days survive a restart of the board, apart from the
last 30 minutes.

It also gets the song and its playlist, the songs you played, the window titles of
the last 24 hours, and the city your phone is in. The city comes from OpenWeather
(needs `OWM_API_KEY`), which gets the position rounded to about 1 km. Claude gets
only the city name.

## What it may do by itself

| Action | Rule |
|---|---|
| Lock, board screens on or off, low power mode on or off | By itself |
| Sleep, hibernate, reset a frozen PC | Only reported for the first 7 days ("I would have..."). After that it asks once for permission. Each one is announced 60 s ahead with a Cancel button |
| Night mode, screenshot | Suggested with buttons |
| Restart | Suggested with buttons, always |

The board refuses an action when it doesn't fit, whatever Claude says. Without
your click, sleep and hibernate need 30 min without input, nothing running, no
media, no AI job, and a desk that was checked and found empty (or you away from
home). The same checks run again at the end of the 60 s.

It learns from the buttons. After five yeses it asks whether to do that action
by itself from then on; after two noes it goes back to suggesting. Restart
never becomes automatic.

## Frozen PC

The PC counts as frozen when it is on, its statistics have been silent for
5 min, and Windows accepts no USB reports in that time. If Windows still takes
the reports, only the helper has stopped, and the board says so instead. A
frozen PC also sends a Pushover message. The board resets it at most once in
6 hours.

## Notes

The assistant keeps a `notes.md` in the board's flash with what it learns about
you and the PC: favourite songs, usual hours, programs that crash often. It works
with the PC off too. At least one line is asked for every 3 hours.

- `## Facts` holds lasting things and `## Log` holds dated history, in terse
  caveman style.
- `## Owner`, `## PC` and `## System` are yours, for background. The assistant
  reads them and never changes them.
- `claude notes` on the board's console prints the file. `claude note owner
  <text>` adds a line (also `pc`, `system`, `fact`, `log`), and `claude note
  remove <text>` takes out the line with exactly that text.
- It stays under 50,000 tokens (`ASSIST_NOTES_MAX_TOKENS`, counted as 3 bytes a
  token). Over that, the oldest log lines go first.
- Its whole text goes to Anthropic with every question, mostly as cached input.
  Leave out anything you don't want there.
- There is no other copy. Flashing new firmware keeps it; erasing the whole
  flash deletes it.

## Songs and windows

Two more files in the flash, saved every 15 min and when the PC goes off:

- `songs.txt`: the last 300 songs, one line each:
  `song - artist (source) | 16x | time of the last play | playlist`. A song on
  repeat counts each round. `claude songs` prints the newest.
- `windows.txt`: how long each window title was in front, by the hour, for
  24 hours. Older hours are deleted. `claude windows` prints them.

The board also remembers the last title of each program that was in front, up to
24 of them, until it restarts. Claude then reads `javaw.exe (last window
"Minecraft ...")` instead of only `javaw.exe` when a program is busy, keeps the PC
awake or crashes. A program that was never in front stays a bare name.
`claude windows` lists these pairs last.

The playlist name comes from Spotify only. Titles of private browser windows,
password managers, and browsers the helper can't check are never sent to the
board ([helper.md](helper.md)). These console answers stay out of the log and
Discord.

## Content guard

Everything that goes to Claude passes a filter on the board first: window titles,
songs and playlists, notes, events, post texts and Claude's own history. A text with
adult content or a slur is replaced by `(hidden)`. A bad line in the notes is left
out, and a post that matches keeps its original title. Good titles beside a bad
one still go through.

- The words are in `firmware-rs/net/src/guard_terms.txt`, taken from ContentGuard in
  [local-llm-stack](https://github.com/lnminh1411/local-llm-stack). To add one, put
  it in lower case on its own line, keep the list sorted, and build and flash the
  board again. The two lists are separate copies.
- Upper and lower case don't matter, and `h3nt@i` counts like `hentai`. Words that
  contain "hentai" or "porn" always match.
- Mild words such as "damn", "kill" and "hell" pass, or many song titles would
  disappear.
- `claude` on the console shows how many texts it kept out of the last question, and
  whether the title network passed its self-test.
- The same filter covers what the assistant posts to Discord, sends to Pushover and
  writes to the log, which Discord gets a copy of. What was hidden is never logged
  or posted. Only the count is kept, and `claude` shows it.
- It changes only what is sent. `songs.txt` and `windows.txt` on the board still hold
  the full titles.

### The title network

Song, playlist and window titles without a listed word are then judged by a small
neural network on the board. It reads the first 80 letters, so it also sees unusual
spellings and names that no list has.

| | |
|---|---|
| Size | 47,361 weights of 8 bits, 48 KB of flash |
| Speed | about 4 ms a title, each title once. The sums run in the ESP32-S3's vector instructions |
| Adult titles caught | 88 to 90 % of 20,000 it never trained on, 89 to 91 % together with the word list |
| Normal titles hidden by mistake | 0.3 % of the test titles |

- Harmless titles that sound suggestive are its weak spot: it hid 4 of 40 picked to be
  tricky, such as "My wife left me for a robot".
- Vocaloid titles are the stress test, because they are short, odd and full of symbols:
  3 of 238 songs are hidden in at least one of four ways a player writes them. The
  network never trained on these. One of the three contains a listed word.
- A title that says nothing, like "Episode 3 - Player", gets through.
- It learned adult titles mostly in English. Vietnamese and Japanese ones are less
  reliable.
- Notes and events are checked by words only.
- `NET_LIMIT` in `guard.rs` sets how strict it is. 35,394 hides 1 of those 40 and
  catches 83 to 86 %.

To train it again, see `scripts/title_guard/`: `data.py` builds the lists, `train.py`
tests on a site it has not seen, `export.py` writes `guard_net.bin`, and
`voca.py <limit>` runs the Vocaloid test. That takes
about 6 minutes on a CPU. Then copy `guard_net.bin` into `firmware-rs/net/src/`, put
the new limit in `guard.rs`, and put the new scores from `vec.json` into `SAMPLE` and
the test `the_title_network_counts_like_the_trainer`. The adult titles come from
[rawcatalog/Pornhub](https://huggingface.co/datasets/rawcatalog/Pornhub) and
[Aster1231/XVideos-250k](https://huggingface.co/datasets/Aster1231/XVideos-250k)
(both ODC-BY). The titles are not in this repository.

## Cost

The first requests on the board cost about $0.0005 to $0.001 each. With the PC on
16 h a day that is roughly $5 a month. Big notes
add to every request. `ASSIST_USD_PER_DAY` (1.0) is a hard stop: past it the
assistant is quiet until midnight and posts use their fixed wording. There is
also a limit of 60 requests an hour. A web search costs about $0.015 with the text it reads,
and counts toward the same stop. The search words leave the board without a check: the
content guard cleans what Claude gets, and `persona.txt` tells it to keep names, places,
notes and files out of a search. Each search is written to the log.

## Console

`claude` shows whether it is on, today's spend, the next look and check-in, the
size of the notes, and what it does by itself. `claude now` looks right away and
`claude chat` makes it say something.
`claude allow` lets it sleep, hibernate and reset without waiting for the trial
to end, and `claude watch` takes that back.

## Settings

The `ASSIST_*` and `FREEZE_*` keys are in
[settings-reference.md](settings-reference.md).

The code is in `firmware-rs/net/src/`: `assistant.rs` (rules), `claude.rs`
(request and spending), `freeze.rs`, `notebook.rs` (notes), `diary.rs`
(songs and windows) and `persona.txt` (the instructions), and `guard.rs` and `guard_net.rs` (the content guard).
