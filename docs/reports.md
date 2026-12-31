# Match reports: the series Recharged builds play online

Retail Mario Strikers Charged tells the server little of its online matches:
a ranked match puts the players' new scores to the leaderboards
([gamestats2.md](gamestats2.md)), without the opponent, a captain or the
stadium, and a friend battle sends nothing. Recharged builds report every
series they play online, ranked or with friends. Both games of a match
report; the server pairs their sides into one match and works out its result
from what both saw. `/admin` shows the matches and each player's record
([install.md](install.md#admin-dashboard)).

## The report

`POST /api/v1/wfc/reports` with a JSON body, on the HTTP port the game
already reaches for NAS and gamestats2 (TCP 80; `PORT` in the container). The
port sends it to the address in its `[online] server`, so the route answers
for any host name, e.g. `Host: 2.31.48.136`. A game behind NAT reports from
the public address of its login ([Trust](#trust)).

```json
{
  "profile_id": 1000000000,
  "release": "R4QE",
  "event": "start",
  "series": 1792000000,
  "mode": "ranked",
  "best_of": 3,
  "side": "home",
  "mii": "Anosch",
  "opponent_mii": "Sam",
  "captains": {"home": "mario", "away": "bowser"},
  "sidekicks": {"home": ["toad", "koopa", "boo"], "away": ["birdo", "boo", "dry_bones"]},
  "game": null,
  "reason": null
}
```

| Field | |
|---|---|
| `profile_id` | the reporter's WFC profile (its Mii's profile, DWC's `gs_profile_id`) |
| `release` | the game code: `R4QE`, `R4QP`, `R4QJ` or `R4QK` |
| `event` | `start` (the series' first kickoff), `game` (a game ended), `score` (a goal in the game being played, see [Live score](#live-score)) or `end` (the series is over) |
| `series` | the series' start time in Unix seconds, by the game's clock: every report of a series carries it, a later series has a larger one |
| `mode` | `ranked` or `friends` |
| `best_of` | games in the series: 1, 3, 5, 7 or 9 |
| `side` | the reporter's team: `home` or `away` |
| `mii`, `opponent_mii` | the Mii names as the reporter's game shows them: 1 to 10 characters (not bytes), no control characters |
| `captains` | per team, a captain in the game's order (`eTeamID`): `mario`, `bowser`, `daisy`, `donkey_kong`, `luigi`, `peach`, `waluigi`, `wario`, `yoshi`, `bowser_jr`, `diddy_kong`, `petey`; or `unknown` when the game had none drafted for that team |
| `sidekicks` | per team, up to three sidekicks in the game's order (`eSidekickID`): `toad`, `koopa`, `hammer_bro`, `birdo`, `boo`, `dry_bones`, `monty_mole`, `shy_guy`; fewer or none when the game does not know them. May be left out |
| `game` | for `event: "game"` and `"score"` only, below; `null` or left out otherwise |
| `reason` | for `event: "end"` only: `decided` (a side won the series) or `abandoned` (it stopped before: a disconnect, or a return to the menus); `null` or left out otherwise |
| `build`, `os`, `cause` | optional, see [Diagnostics](#diagnostics) |
| `replays` | optional: `true` when the game sends a game's replay when asked (Recharged 1.2), see [Replays](#replays). Left out or anything else: it sends none, and is never asked |
| `rules` | optional, `ranked` only: the rules its RANKED search said in matchmaking (`RR`, [profiles.md](profiles.md#rules); 0 the game's own), 0 to 2147483647 (Recharged 1.2). A side keeps the last it said; only matches whose sides said the same go to [mariostrikers.gg](#mariostrikersgg). Left out or anything else: none |

A game:

```json
{"number": 1, "score": {"home": 3, "away": 1}, "captains": {"home": "mario", "away": "bowser"},
 "stadium": "the_palace", "ending": "normal", "seconds": 180}
```

| Field | |
|---|---|
| `number` | from 1 to `best_of` |
| `score` | goals per team, 0 to 99 |
| `captains` | as above, `unknown` allowed |
| `stadium` | one of the rule sets' stadiums ([profiles.md](profiles.md#rules)) or `unknown` |
| `ending` | `normal`, `disconnect` (the connection was lost: the score is what this side saw) or `desync` |
| `seconds` | the game's length on its clock, 0 to 3600 |
| `sync` | optional, for a `desync`: see [Diagnostics](#diagnostics) |

The answers:

| Status | Body | |
|---|---|---|
| 200 | `{"match_id": 12}` | stored, or the same report came before; with `"replay": true` the server wants the game's replay ([Replays](#replays)) |
| 400 | `{"error": "mode: one of ranked, friends"}` | not JSON, or a field missing or out of range; at most 16 KiB |
| 403 | `{"error": "profile not logged in from this address"}` | see [Trust](#trust) |
| 500 | `{"error": "the server's database failed"}` | |

Fields the server does not know are ignored, so later builds can send more.

## Live score

From server 1.3.6, a Recharged 1.2 game tells the goals of the game being
played as they change: `"event": "score"` with `"game": {"number": 2,
"score": {"home": 1, "away": 0}}` (the game's number and its goals so far;
other game fields may be there and are ignored). The side keeps the last one
(`online_match_sides.live_*`) until the game's own `game` report comes; a
score of a game already reported is ignored. It is no result: the games and
the state come from the `game` reports only, and the match's timeline leaves
the scores out. The Matches page shows, under a match's games won, each
game's goals and, while it is in progress, the game being played with the
goals a side's game told last. An older server refuses the event (400): a
game sends it only to a server of 1.3.6 or later.

## Diagnostics

Builds that know them add what went wrong, for the Monitoring page of
`/admin`. They are optional, and one the server cannot read is dropped
without refusing the report:

| Field | |
|---|---|
| `build` | any report: the port's build, e.g. `1.1.0+g0123456789ab`; up to 64 printable characters |
| `os` | any report: the operating system and CPU the game runs on, e.g. `Windows 11 (26100), x86_64`, `macOS 26.3.1, arm64`, `Linux (SteamOS), x86_64`, `Windows 10 (19045), x86_64, Wine 9.0 on Linux`; up to 64 printable characters. The match page shows it under the build |
| `cause` | an end: why the series ended. `decided`; `desync` (out of sync); `disconnect` (the connection was lost); `offline` (the game's online session ended without a result: a disc error, the HOME menu; a network match has no pause menu); `forfeit` (the player left the match on purpose, see [Forfeit](#forfeit)) |
| `game.sync` | a game that ended in `desync`: `{"check": "checksum", "frame": 4812}`, the first of the game's checks that failed (`frame`, `checksum` or `seed`: both machines on the same frame, with the same state checksum and random seed) and on which frame |

The server sees more itself. A game whose GPCM login ends while one of its
sides has no end yet (within 30 minutes of its last report) left WFC in the
middle of the match: its reports can no longer come. The side keeps when and
how: `logout` (the game left online play), `closed` (the connection was
closed without a logout: the game was closed or crashed), `lost` (it broke
off), `replaced` (another login of the profile took over), `banned` (an
admin banned its console) or `restart` (the server restarted, and the game did
not come back within 3 minutes). A game that comes back to its login
([login.md](login.md#coming-back)) did not leave, and its side forgets it. A
connection
that goes silent is not noticed until TCP gives up on it. Refused reports are
counted by profile with the last problem and address (`report_refusals`):
those from another address than the profile's login's, and invalid ones from
its login's addresses. A match that shows no reports from a Recharged side is
often explained there.

## Forfeit

A player who leaves the match on purpose gives it up: the game's end says
`"cause": "forfeit"` (with `reason` as usual, usually `abandoned`). The side
keeps when it came (`online_match_sides.forfeited_at`; `cause` stays empty).
Once both games report the match, the forfeit decides it: `finished`, won by
the other side, whatever the games' score, and the match keeps the
forfeiter's profile (`online_matches.forfeited_by`, `forfeited_at`). Only a
series won before the forfeit stays as it was, counting the games both sides
saw the same and played to the end (the game the forfeit broke off ends in
a `disconnect`). The first side's forfeit counts; the other side's reports
that come later change nothing. A match only one game reports (the other is
a retail game, or its start never came) keeps the end as an abandon.

The opponent's game, whose match broke off, asks whether its opponent
forfeited: `GET /api/v1/wfc/forfeit?profile_id=<its own profile>`, from the
profile's login ([Trust](#trust)).

| Status | Body | |
|---|---|---|
| 200 | `{"forfeit": {"by": "Anosch", "at": "2026-11-10T12:00:00Z"}}` | the latest forfeit against the profile in the last 3 minutes: the forfeiter's Mii name as its own game showed it, and when its end came |
| 200 | `{"forfeit": null}` | none |
| 400 | `{"error": "profile_id: a WFC profile"}` | |
| 403 | `{"error": "profile not logged in from this address"}` | |

An older server answers 404: the game shows the broken-off match as before.

## Errors

`POST /api/v1/wfc/errors`, on the same port: one body per error code the
game showed its player.

```json
{"release": "R4QE", "build": "1.1.0+g0123456789ab", "code": 86420, "phase": "matchmaking",
 "profile_id": 1000000000}
```

| Field | |
|---|---|
| `release` | the game code, as in a report |
| `code` | the number the error popup showed, 1 to 999999. DWC's codes say where: 6xxxx login, 7xxxx friends, 8xxxx matchmaking, 9xxxx other; the thousands the GameSpy part (1 GPCM, 2 persistent storage, 4 QR2, 5 server browser, 6 NAT negotiation, 7 peer connection); the rest the failure (420 repeated failures, 70 timeout…). 86420 is NAT negotiation failing in matchmaking. 2xxxx come from the login's NAS step: 20100 NAS unreachable, 20000 + the `returncd` it refused with (20120 a banned console, [login.md](login.md)), 23000 + an HTTP status other than 200 |
| `phase` | optional: the game's session state, `none`, `login`, `matchmaking`, `prestart`, `loading`, `in_game` or `game_end` |
| `build` | optional, as in a report |
| `profile_id` | optional: the WFC profile, when the game has one |

Errors come before a login, or without one, so anyone may send them: the
server keeps the profile only when the error came from its login's address
([Trust](#trust)), takes 30 errors per address every 10 minutes (then answers 429),
and keeps 30 days of them (`client_errors`).

| Status | Body | |
|---|---|---|
| 200 | `{}` | stored |
| 400 | `{"error": "code: 1 to 999999"}` | not JSON, or the release or the code wrong |
| 429 | `{"error": "too many errors from this address"}` | |

A server from before 1.0.8 answers 404: the game drops the error.

## Desync dossiers

`POST /api/v1/wfc/desyncs`, on the same port: what a game's rollback knew at
a network match's first desync (`src/platform/desync_dossier.h` in
Recharged). A report's `game.sync` says that the machines went out of sync;
the two sides' dossiers say where. Each has the fields of the checksums of
the step before the desync's and of the desync's (checksums go every other
step, so the machines may have diverged a step earlier): for each, where the
game took it (an offset in its game module, or one of the rollback's own
kinds in the top four bits: a pose, a physics body, a collision...), its
size, the FNV-1a hash of its bytes and its first 16. From Recharged 1.1.7
(version 2) it also has the game as the side's rollback played it and the
inputs of the 32 steps through the desync's, once all had arrived: those
should be the same on both sides, and where they differ the network or the
rollback lost one before the checksums showed it. From version 3 it also says
what the side's rollback could no longer correct in the game, each with its
step and why (release builds play without the rollback's log).

Each machine finds the desync at a step whose checksum the other sent (every
other step, its last step confirmed), so the two sides found it at different
steps, and their two steps rarely met. From version 2 a dossier also lists
the steps whose checksums the side sent since the last of the other side's
that matched there (the last 14): the step where the other side found the
desync is one of them, and both sides' dossiers list it.

The game writes the dossier to its data folder (`desyncs/`) at the desync, so
a crash right after it leaves it there, and sends it in the background; it
deletes it once the server answered. One not delivered waits for the next
series of its profile, in this run or a later one.

The body is binary, little-endian (`Content-Type: application/octet-stream`),
258 248 bytes at most (28 856 for version 1, 258 104 for version 2):

| Offset | Size | |
|---|---|---|
| 0 | 4 | `RCDS` |
| 4 | 4 | version, 1 (Recharged 1.1.6), 2 (1.1.7) or 3 |
| 8 | 8 | `series`, as in its reports |
| 16 | 8 | when the game wrote it, Unix seconds |
| 24 | 4 | `profile_id` |
| 28 | 4 | the game of the series, 1 to 9 |
| 32 | 4 | the side, 0 home, 1 away |
| 36 | 4 | the step whose checksums differ |
| 40 | 8 | the checksums, this machine's and the other's |
| 48 | 8 | the random seeds, likewise |
| 56 | 4 | the other machine's index |
| 60 | 4 | the input delay, in steps |
| 64 | 4 | the steps predicted wrong in the game, every machine's (version 1: in the game's whole run) |
| 68 | 4 | the rollback's diagnostic switches: bit 0 the poses, 1 the physics bodies, 2 the collisions |
| 72 | 4 | the release, `R4QE`... |
| 76 | 64 | the build, NUL-padded |
| 140 | 16 | the platform: the system and CPU the game module was built for, lowercase, NUL-padded (`linux x86_64`, `windows x86_64` also under Wine, `macos arm64`...); empty when the game did not know it |
| 156 | 4 | the steps: 2 in version 1, 2 to 16 from version 2 |
| 160 | | each step: its frame, its field count (512 at most) and whether it took more fields than it lists (1, else 0), as three words; then its fields, 28 bytes each: the caller, the size and the hash as three words, then the first 16 bytes, zero-padded |

The steps go in order of frame and list the desync's frame less one and the
desync's; version 1 has those two alone, version 2 also the steps the side
sent, before or after them. A step with no fields was not kept.

Version 2 goes on after the steps with the game, 88 bytes, each a word, its
counts since the game began:

| Offset | |
|---|---|
| 0 | this machine's index |
| 4 | the game's machines, 1 to 4 |
| 8 | the step the rollback's tracking last started after |
| 12 | 1 if still tracking at the desync, else 0 |
| 16 | the input delay the game began with, in steps |
| 20, 24 | times this machine's input delay grew, and shrank |
| 28 | the step of its last change, 0 none |
| 32 | four words: by machine, the steps whose inputs came other than predicted |
| 48 | the steps run with any input predicted |
| 52 | the rollbacks to correct a misprediction |
| 56 | the predicted steps undone (they changed the phase) |
| 60 | the replays cut at a phase change |
| 64 | the predicted steps kept for a disc read |
| 68 | the rollbacks that could not go back |
| 72 | the times tracking stopped with inputs still predicted |
| 76, 80 | the steps that waited for inputs as the original router did, and with the prediction window full |
| 84 | the input steps that follow, 32 |

A misprediction in a step kept for a disc read, before a rollback that could
not go back or when tracking stopped can no longer be corrected: it desyncs.

Then the input steps, the oldest first and the desync's the last, each 20
bytes: its frame (a word), whether it was kept (1, else 0 and nothing else
set: gone from the rollback's ring), its machines' inputs that follow (all
the game's), one bit per machine whose inputs were predicted when the step
first ran, one bit per machine whose inputs then came otherwise, then by team
and player (the game's `cTeam::m_pPlayers`, five each) the pad controlling it
(machine × 4 + the machine's player, -1 the AI), and two zero bytes. Each
machine's inputs are 216 bytes: its player count, its event count (4 at
most each), its remap angle (two bytes), each player's connection state (four
bytes), each player's `PackedDetInput` (four of 16 bytes) and its events (four
`DetermDataEvent`s of 36 bytes).

Version 3 goes on after the input steps with the losses in the game, through
the desync's finding: their count and the losses listed (the first ones, 8 at
most), two words, then each listed, four words: its step (the one a rollback
went back to, the one kept, or the first still predicted), the last step that
had run, its kind, and for a refused rollback (kinds 1 to 4) the last step it
was to run again, else 0. That step is the loss's own when the rollback undid a
step that ran on predicted inputs and changed the match's phase (a goal), the
last run or later when it corrected a misprediction:

| Kind | |
|---|---|
| 1 | a rollback could not go back: its save was gone |
| 2 | a rollback could not go back: a disc read in flight |
| 3 | a rollback could not go back past a disc read that started |
| 4 | a rollback could not go back: more events than a step keeps |
| 5 | a predicted step kept: a disc read in flight |
| 6 | a predicted step kept: a disc read started |
| 7 | a predicted step not undone: the save before it was gone |
| 8 | tracking stopped with inputs still predicted |
| 9 | a disc read started in a step that ran on predicted inputs |

Kinds 1 to 8 are mispredictions it could no longer correct; after a 9 no
rollback goes back past that step, so a misprediction in it or before it desyncs.

Two words end version 3: the floating-point control register of the thread
that ran the steps (MXCSR on x86-64, the low word of FPCR on arm64, 0
elsewhere), as the match found it before setting IEEE rounding to nearest
without flushing denormals, and at the last step that ran.

The server reads a dossier's body only from an address some profile is
logged in from (its GPCM connection's or its NAS login's): from any other it
answers 403 before reading it, so a stranger cannot make it hold dossiers'
bytes in memory. A dossier counts only from its profile's login ([Trust](#trust)), and only for
a series the profile reported, on the side it played: the server keeps it
with that match, one per game and side, 20 per profile a day and 2 MiB of
them (about 20 of a usual size, 8 of the largest), for 14 days
(`desync_dossiers`). As profiles cost nothing to make, an address sends at
most twice that a day whatever its profiles (two players of one home), and
the server takes 64 MiB of dossiers a day from all of them: 896 MiB at most
over the 14 days. Once both sides' of a game are in, it compares them at the
steps both list, from the earliest, and keeps the first field that differs
(`desync_divergences`).

A caller is an offset in a game module, so two sides' callers compare only
when both run the same binary: the same release, build and platform. Then a
field differs by its caller too. Otherwise (Linux against Windows, or a
platform the dossier does not name) the fields are compared by their place in
the step, by size, hash and bytes, and each caller is read in its own side's
module.

| Kind | |
|---|---|
| `path` | the games took the field from different places: they ran different code. Only between sides of the same binary |
| `value` | the same field, different bytes or size |
| `count` | the same fields, but one game took more |
| `none` | every field the same: the random seed, or state outside the checksum |
| `missing` | a step one side did not keep whole, and the others agree; or no step both kept |

The text of a game's two dossiers of version 2 also says where their inputs
diverge: the first step both kept whose inputs differ, the machine and the
parts (a player's buttons, sticks, accelerometers, pointer, state; the events;
the remap angle), and whether the away side has that machine's inputs those
of the home side some steps before or after at every step both kept (a step
lost or added on the way). The same inputs everywhere point at the state.

The Monitoring page lists the games with dossiers and groups the divergences
by both sides' binaries and callers. It shows each field as the game's log
does (`rollback_fields.cpp`'s `LogFields`), its raw caller first: an offset,
or from `0x80000000` up one of the rollback's own kinds by its top four bits
(a pose, a physics body, a collision, a contact, a `DebugPrintf` branch and
its values, the ball's chain or position). It saves each dossier as it came,
and a game's two as text: where they diverge, then each side's header and
every field, for reading or for a debugger. An offset names its code in that
side's module of its build:

| Platform | |
|---|---|
| Linux | `addr2line -f -C -e recharged_game_us.so <offset>` |
| Windows | `addr2line -f -C -e recharged_game_us.dll <ImageBase + offset>`, the ImageBase from `objdump -p recharged_game_us.dll` |
| macOS | `atos -o recharged_game_us.so -l 0 <offset>` |

(`_eu`, `_jp` and `_kr` for the other releases.)

| Status | Body | |
|---|---|---|
| 200 | `{"match_id": 42}` | stored, or stored before |
| 400 | `{"error": "dossier cut short"}` | not a dossier: the game deletes it |
| 403 | `{"error": "profile not logged in from this address"}` | the game sends it again with its next series |
| 413 | `{"error": "..."}` | too big: the game deletes it |
| 422 | `{"error": "no such series"}` | not a series the profile played, or not on that side: the game deletes it |
| 429 | `{"error": "too many dossiers from this profile"}`, `"... from this address"` or `"... today"` | the game sends it again later |

A server from before answers 404: the game keeps its dossiers and sends none
for the rest of the run.

## Replays

The server can keep the replays of online games, as `REPLAYS` chooses
([install.md](install.md#replays)): `all` of them, ranked or with friends,
however they ended (for tests); every `ranked` game that ended `normal`; or, with
`top`, only the ranked games that ended `normal` with a top player: a player of
either side in the first `REPLAY_TOP` places (10 by default) of the season's
board, this season or the last one that ended (as on the board: a Recharged
player's WFC profiles count as one, and equal scores share a place).

Only a game that says it can send one is asked: its reports carry `"replays":
true` (Recharged 1.2). Older games are never asked, and their answers are the
same as before.

A game of a tournament set's two players that ended `normal` is asked whatever
`REPLAYS` says (but `off`): the set's recording plays it again
([tournaments.md](tournaments.md), "Watching a set").

It asks for a game's replay in its answer to a side's `game` report: `{"match_id":
12, "replay": true}`, until one copy came. The first side's report decides; the
other side's, or the same report sent again, gets the same answer. With `top`, the
top players are worked out once a minute, so a player who just reached the top may
wait a minute.

The game then sends the replay file as it keeps it in its `replays` folder (a
`.msc` file, `src/platform/match_replay_file.h` in Recharged), after the game and
never during a match:

`POST /api/v1/wfc/replays?profile_id=1000000000&series=1792000000&game=1`, on
the same port, the body the file (`Content-Type: application/octet-stream`),
1 MiB at most. The server reads only its header (the build, the game ID and the
steps), and only from an address some profile is logged in from (as dossiers);
it counts only from the profile's own login ([Trust](#trust)).

The first copy of a game is kept in `REPLAY_DIR` as `<year>/<month>/<match>-<game>.msc`
(UTC), forever, with a row in `replays`; the other side's copy is only counted.
A file is written whole under a hidden name (`.<match>-<game>-<side>.part`) and
renamed once it is the kept copy, so a reader of the folder never sees half of one.

| Status | Body | |
|---|---|---|
| 200 | `{"match_id": 12}` | kept, or a copy came before: the game deletes its own |
| 400 | `{"error": "replay cut short"}` | not a replay, or its sizes do not add up: the game deletes it |
| 403 | `{"error": "profile not logged in from this address"}` | the game sends it again later |
| 413 | `{"error": "..."}` | too big: the game deletes it |
| 422 | `{"error": "the server did not ask for this game's replay"}` | or `no such series`: the game deletes it |
| 500 | `{"error": "the server could not write the replay"}` | the game sends it again later |

A server without replays answers 404: the game sends none for the rest of the
run.

Once a replay is kept, the server reads the game stats Recharged 1.2 records in
it into `game_stats` and `game_moments` ([stats.md](stats.md)). It only reads them: nothing in a
replay changes the match, its result or the leaderboards.

## Live streams

While a series whose replays the server keeps is played, the games also send it
their steps as each becomes final, so admins can watch the match about half a
second behind the players. The start report's answer says it: `{"match_id": 12,
"stream": true}`, for a game whose reports carry `"replays": true`, when `REPLAYS`
takes the series as it begins (`all`; a ranked series for `ranked`; a ranked one
with a top player for `top`), or the side's player has a tournament set to play
(its spectators watch it: [tournaments.md](tournaments.md), "Watching a set"). It
holds for every game of the series. Older games are never asked.

Each game of the series is one request that lasts the game:

`POST /api/v1/wfc/streams?profile_id=1000000000&series=1792000000&game=1&offset=0`,
on the same port, a chunked body of the game's replay stream (the bytes of the
replay file's stream, `src/platform/match_replay_stream.h` in Recharged) from
byte `offset` on, as the steps become final; the body ends when the game's
recording does. Only from the profile's login address, like replays. Both sides
send the same steps, so the server keeps one stream per game and takes each byte
from whichever side sends it first. The game sends from a thread of its own, at
the lowest priority, and gives up rather than let the match wait; its replay
still comes after the game.

The stream's start, before the steps, is a version and the setup's size (u32 LE
each) and the setup. The sides differ in it: in which machine was local, and
between two versions of Recharged maybe in its size. The server takes the first
start that comes whole and puts each side's steps behind it. `offset` and `have`
count in the side's own stream.

| Status | Body | |
|---|---|---|
| 200 | `{"match_id": 12, "bytes": 81234}` | the game's stream is complete |
| 400 | | the body broke off: what came stays, the game may go on from `have` |
| 403 | `{"error": "profile not logged in from this address"}` | |
| 409 | `{"error": "...", "have": 4096}` | `offset` is past what the server has: send from `have` (0: it has not this side's start) |
| 413 | `{"error": "the stream is too big"}` | over 8 MiB, or the server holds 256 MiB of streams |
| 422 | `{"error": "the server takes no stream of this series"}` | |

A cutscene is no part of the steps: the match stands still while it plays, on
each machine for as long as it lasts there. So when a player skips part of one
(the game numbers the parts a player may skip from 0 in each game, its
presentation's bypass number), the games say so at once, for spectators to skip
it too:

`POST /api/v1/wfc/streams/skips?profile_id=1000000000&series=1792000000&game=1&section=3&after=150`,
without a body, `after` being the hundredths of a second since the part began.
The same checks as a stream; `204` when taken. Both sides may say it: the server
keeps the first word on each part, 512 parts a game at most.

### Coming matches

A series is a match from its first kickoff on, but its players are at it for a
minute or two before that: both have their captains, choose sidekicks and
stadium, and the match loads. From 1.3.48 a game that sends replays says so, so
that spectators are there for the kickoff:

`POST /api/v1/wfc/streams/coming` (the reports' port and checks), with the body
the series' start will have, `"event": "coming"` and `"phase"`: `"captains"` once
both players have theirs, `"loading"` once the match loads. It says it again when
the phase or the draft changes, or `"event": "gone"` when the series does not come
after all (a player left).

| Status | Body | |
|---|---|---|
| 200 | `{"match_id": 12, "stream": true}` | noted: the match has its number, and the game may stream its first game from now on |
| 200 | `{}` | this match streams for nobody: not noted |
| 400 | `{"error": "..."}` | |
| 403 | `{"error": "profile not logged in from this address"}` | |

Both sides' words are of one match, by its two Miis; their start reports open it
under its number. The games begin its stream as it loads (the replay's start,
without steps before the kickoff), a series' next game's as its introduction
begins. Coming matches are in memory only: one nobody says anything about for 3
minutes is forgotten, and so are all when the server restarts. The number of a
match that did not come stays unused.

### How long streams are held

The server holds the streams in memory only, 30 minutes after their last byte.
After a restart the games send them again from their start, and spectators come
back with the ticket they have;
the replays it keeps are the files the games send after each game. However many
watch a game, the server holds one copy of it and sends every spectator from
that copy ([Streams](#streams)).

### Watching

The Matches page of `/admin` shows **Watch** and **Watch (file)** while a match is
played and its games stream, and a **Replay** button once it is over: Replay
plays the match from its first kept game (`replay_game` in the list's rows;
see below), greyed out in the minute the players' games take to send the
replay. The match's page has the same buttons. Watch opens
`recharged://watch/<match>?ticket=...&release=R4QE`, a link
Recharged 1.2 registers itself for when it starts (`GET /admin/api/matches/<match>/watch?as=link`
gives it as `{"url": ...}`). **Watch (file)** downloads the same ticket as
`watch-match-<match>.msc` (`GET /admin/api/matches/<match>/watch`), both signed
in or with the diagnostics token: a replay file of
version 2 whose header is `{"match": 12, "ticket": "...", "release": "R4QE"}`.
Recharged opens it like a replay (open it with Recharged, or drop it on its
launcher) and plays the match from

`GET /api/v1/wfc/streams/<match>` with `Authorization: Bearer <ticket>`

of the server its `[online] server` names. The ticket is good for four hours, for
that match, on the server that made it (its key is new at each start). The body
is a stream of frames: a kind byte, a little-endian u32 length and that many
bytes. `1` a game starts (its number, u32 LE) and its stream follows from its
first byte; `2` the game's next bytes; `3` its stream is complete; `4` a player
skipped a part of a cutscene of the game (its number, u16 LE, then `after`, u16
LE), which the spectator skips too, as far into the part; `0` nothing new
(every 5 seconds). A spectator who comes in a game gets that game from its start,
then follows the series' games, until the match is no longer in progress. One who
comes before the first game (a [coming match](#coming-matches)) waits for it. A
tournament set is watched the same way across its games' matches
([tournaments.md](tournaments.md), "Watching a set").

A spectator whose connection broke asks again with `?from=<game>`, the game it
had last: that game comes again from its start while the server holds it (it
takes the bytes it had not, and skips each part once), then the games after
it; without it, the latest. Recharged comes back by itself, with the same
ticket, for as long as the ticket lasts.

Over the match Recharged shows who plays it and how far the set is (O hides and
shows it). It asks, with the same ticket,

`GET /api/v1/wfc/streams/<match>/info` with `Authorization: Bearer <ticket>`

```json
{"match": 12, "mode": "ranked", "best_of": 3, "state": "in_progress",
 "home": {"name": "Birnen", "mii": "Anosch", "country": "CH"},
 "away": {"name": "Sam", "mii": "Sam", "country": null},
 "games": [{"number": 1, "score": {"home": 2, "away": 1}}]}
```

`name` is the Recharged player the side's profile is bound to, else its Mii;
`country` the player's flag as the menus show it (none for a profile of no
player, or a player who shows none); `games` the games that count so far, with
their goals. A [coming match](#coming-matches) has the `state` `coming` and no
games. For a home nation's flag `region` says which beside `country`
([profiles.md](profiles.md), "Countries"). In a set between parties ([profiles.md](profiles.md), "Sets of a
party") a side whose leader has an online partner has `partner` too, its
`name` and `country` as the side's: `"partner": {"name": "Kiki", "country":
"AT"}`; a side of one player, or of one with a local player 2, has none.
Servers before 1.3.34 send no `partner`. `401`/`403` as the stream, `404` for a
match there is not. Servers before 1.3.7 answer `404` for every match:
Recharged then shows nothing.

A game whose replay the server keeps can be watched after the match too. The
match's page lists those games (`replays` in `GET /admin/api/matches/<match>`:
each game, the side that sent it, its size, steps and when it came) with two
buttons. **Download** gives the file as the game sent it
(`GET /admin/api/matches/<match>/replays/<game>`), a replay to open with
Recharged 1.2 or drop on its launcher. **Replay** opens
`recharged://replay/<match>?game=2&ticket=...&release=R4QE`
(`GET /admin/api/matches/<match>/watch?as=link&game=2`; without `as=link`, the
same ticket as a file, its header naming the game too). Recharged then fetches
the file from

`GET /api/v1/wfc/replays/<match>/<game>` with `Authorization: Bearer <ticket>`

and plays it, then the match's later kept games: `X-Next-Game` names the next
one. `404` for a game whose replay the server does not keep.

### Live games

From server 1.3.22, anyone may watch the RANKED matches and tournament sets
being played, and from 1.3.49 the friends' sets all their players let anyone
watch ([profiles.md](profiles.md), "Viewable sets"), from the Live page of Recharged's launcher. It asks every few
seconds, without signing in,

`GET /api/v1/wfc/live`

```json
{"games": [
  {"kind": "ranked", "match": 12, "set": null, "tournament": null,
   "release": "R4QE", "best_of": 3,
   "home": {"name": "Anosch", "country": "CH", "captain": "mario",
            "sidekicks": ["toad", "koopa", "boo"]},
   "away": {"name": "Sam", "country": null, "captain": "bowser",
            "sidekicks": ["birdo", "boo", "dry_bones"]},
   "series": {"home": 1, "away": 0},
   "game": {"number": 2, "score": {"home": 0, "away": 1}},
   "started_at": "2026-12-05T20:14:03Z",
   "watch": "recharged://watch/12?ticket=...&release=R4QE",
   "watching": 3, "seats": 50, "full": false}],
 "seats": {"taken": 3, "total": 200, "stopped": false}}
```

A ranked match is listed while its games stream; a tournament set
(`"kind": "tournament"`, `set` and `tournament`: its `id`, `name`, `format`,
`side`, `round` and the side's `last_round`, to name the round) while one of its
games is played or between two of them, until it is decided, in the set's
places (its matches are friends' matches and not listed again). A
viewable friends' set's match is listed as a ranked one, as
`"kind": "friendly"` (Recharged before 1.2.12 skips it). Any other friends'
match is never listed, nor from 1.3.31 a co-op set's games
([profiles.md](profiles.md), "Co-op against the CPU"). `series` is the games
each side won, `game` the game being played (its number in the series and its
goals as a side's game told them last, see [Live score](#live-score); 0-0
while its stream runs and no goal was told), none between games. `captain` and
`sidekicks` are of the match being played or coming (a set's last one between
games), by the server's names; none for a set whose first game does not come yet.
`watching` is the spectators who took a seat of it, `seats` its seats (none: no
limit), `full` whether no seat is free for it, its own or the server's (or an
owner stopped the streams: `stopped`, see [Streams](#streams)). From 1.3.48 a
[coming match](#coming-matches) is listed too: `coming` is `captains` or
`loading` (absent for every other game), `started_at` when it was told of, and
`game` is there once its stream began. A ranked or friendly match whose stream has not
begun is only listed for `GET /api/v1/wfc/live?coming=1`, since Recharged before
1.2.12 gives such a match up after a minute and a half; a set is listed for
all. A side has `region` beside `country` for a home nation's flag. `watch`
is the link the launcher opens, with a ticket anyone may use, for this match or
set alone, for four hours; it lets no one download kept replays. At most 100
games; the database is asked at most every 5 seconds, the seats every time.
`404` on a server without replays.

### Streams

Every spectator who came by a Live page's link takes a seat while their stream
runs, and so does every replay being downloaded (the dashboard's, the public
API's), so that the streams cannot take all of the server's upload, which the
matches being played need. An admin's Watch, Replay or download takes a seat
that is counted but never refused.

The **Streams** page of `/admin` shows them: the seats held now, the live
streams watched and by how many, the games the server holds and their bytes in
memory, and what it uploads: at the live edge, to spectators who catch up with
a game, and of replays. Its charts show the last 15 minutes, a sample every 5
seconds, and the last 48 hours by 10 minutes, with the spectators who joined,
were turned away or were ended by an owner. The Monitoring page's timeline shows
the spectators beside the players online. Each minute the server keeps a sample
in `stream_samples`, a row per server, for 30 days.

An owner sets four limits on the Streams page, which hold at once for the next
spectator and are kept across restarts (`stream_seats`); a limit not set is no
limit, the default:

| Limit | | |
|---|---|---|
| `per_stream` | seats a game | spectators of one match or set; 0: only admins watch |
| `total` | seats in all | spectators of every game together, and replays being downloaded |
| `per_address` | streams an address | games one address watches at once, from 1 |
| `catch_up_kib` | catch-up speed | KiB a second, from 1, for every spectator who catches up and every replay sent, all together |

(`PUT /admin/api/streams/limits` with the four, `null` for none, at most
100,000 seats and 1 GiB a second; `GET /admin/api/streams` gives them, who set
them last, and the page's numbers.) Lowering a limit turns no one out, unless
the owner ticks **Apply now** (`"trim": true`): then the newest live streams
over the new limits end at once, the admins' never. A spectator who comes in a
game gets the game so far at once, tens of KB a minute of play: the catch-up.
With a catch-up speed, those catch-ups and the replays share it, so 50
spectators who come at once do not fill the upload; each waits its turn. What
was played since a spectator's last bytes (half a KB a second) never waits.

An address (an IPv6 one with its /64) holds one seat of a stream: a new
connection of it to the same stream takes its seat over and the old
connection's stream ends, so a spectator whose connection broke comes back at
once, and a computer that starts many games fills one seat. An address that
comes more than 12 times in a minute waits: each time the game comes from its
start. When no seat is free, the stream answers

| Status | Body |
|---|---|
| 429 | `{"error": "all 50 seats of this game are taken"}` |
| 429 | `{"error": "all 200 seats of the server's live games are taken"}` |
| 429 | `{"error": "you watch another live game already"}` |
| 429 | `{"error": "you joined too often in the last minute: wait a moment"}`, with `Retry-After: 60` |
| 429 | `{"error": "the server paused its live streams: try again later"}` |

and Recharged shows the reason and stops. The public API answers a download
it has no seat for with `429` (`server_busy`), or `503` (`streams_stopped`)
while the streams are stopped ([public-api.md](public-api.md#errors)).

**Stop.** In an emergency, an owner stops every live stream on the Streams
page (`PUT /admin/api/streams/stop` with `{"enabled": true}`; `false` lets them
go on). Every stream being watched ends at once, the admins' too, the way a
match's stream ends, so Recharged does not try again. From then on anyone but
an admin is refused, a live stream and a replay download alike, with the last
answer above, until an owner lets the streams go on; it holds across restarts
(the switch `streams_paused`). Downloads under way finish. The Live page then
says `"stopped": true` and lists every game as full.

**One copy for all.** The server sends each game's stream from the one copy
it holds, in pieces of 64 KiB that every spectator's connection shares. At the
live edge it sends what came every quarter of a second, so a spectator's
connection gets four writes a second rather than one for each of the game's 50
steps (Recharged keeps two seconds in hand). What the spectators of a game
learn from the database, whether its match is still played, a set and its
matches, what `/info` shows, is asked at most every 5 seconds for all of them
(`/info` every 2), however many they are.

## Trust

A report counts only from its `profile_id`'s login. Newer Recharged builds
prove it with the login's GPCM ticket (`lt`) in an `X-Login-Ticket` header, on
reports, error codes, desync dossiers, replays, streams and forfeits alike:
with the ticket of that profile's login, the report counts from any address.
Some networks send a game's requests out by two or more addresses in turn
(carrier-grade NAT), and the address check refused part of their reports.
Without the header, or with another ticket, the server goes by the address, as
for gamestats2's puts ([gamestats2.md](gamestats2.md#trust)): the one its GPCM
connection came from, or the one of the NAS login whose token GPCM accepted
(some networks send the game's HTTP out by another address than its GPCM
connection). Refused, the answer is 403; the refusals are counted on the
Monitoring page. The ticket is not stored with the report. The game reports
while it is online, and a profile id is easy to learn. The rest is the game's
word. A result two games agree on is what the server keeps; a game they saw
differently stays disputed.

## Pairing

A reporter's series is its side of a match, found by `profile_id` and
`series`. The first report of a series opens the side:

- It joins an open match whose first side named this report's Mii as its
  opponent and is named by this report's `opponent_mii`, with the same
  captains (an `unknown` one agrees with any). The match has to be in
  progress, started within 3 minutes, of the same mode and `best_of`, its
  first side on the other team, without an end yet, and the other team's
  side still free. The release may differ: Recharged 1.2 plays across
  releases. Each side keeps its game's release; the match's `release` is the
  first side's.
- Otherwise it opens a new match. Its other side is known by the Mii name
  only until the other game joins; against a retail game it stays so.
- Both games send their start at the first kickoff, within seconds of each
  other. A series the server does not know yet (its start was lost) is opened
  by its first game or end just the same.

Some series still end up as two matches of one side each. The server joins
them when it starts and in its daily maintenance
([install.md](install.md#daily-maintenance)): two matches of one side each, the
same mode and `best_of`, on opposite teams, each naming the other's Mii, with
the same captains, and either

- of different releases and started within 3 minutes of each other: servers
  before 1.3.6 paired a side only with one of the same release; or
- the later one opened while the earlier one's side still reported, with at
  least one game both reported and every such game the same (goals,
  stadium, captains): a side whose first reports were refused or lost opened
  its own match once the 3 minutes were over.

The later one's side, games, reports, dossiers and replays go to the earlier
(a game whose replay both kept keeps the earlier's copy), which is worked out
again.

A report that came before, the same profile, series and event (for a game,
the same number), changes nothing: the first one stays, and the answer has
the same match. A side keeps the names and captains of its first report;
sidekicks a later report knows replace a team's empty list.

## Games and states

A game **counts** when both sides saw it the same (score, captains and
stadium; an `unknown` captain or stadium agrees with any), or when only one
side reported it. A game the two sides saw differently is **disputed** and
does not count. Endings and lengths are each side's own.

| State | When |
|---|---|
| `in_progress` | until one of the others |
| `finished` | a side won more than half the series' games (2 of 3), with or without ends; or both sides ended without that: the side that won more games wins, or it is a draw; or a side forfeited ([Forfeit](#forfeit)) |
| `disputed` | the series is over as above, and a game is disputed |
| `abandoned` | a side ended with `abandoned` before the series was decided, or nobody plays it any longer ([below](#when-a-match-is-over)) and the games do not decide it |

- While both games report, only the games both saw the same decide the
  series. A game one side alone reported counts once the other's report can
  no longer come: when both sides ended, or nobody plays the match any longer.
  A match with one reporter (the other is a retail game) is decided by its
  view.
- Only games played to the end decide the series: a game a disconnect or a
  desync broke off (`ending` other than `normal`, on either side) counts in
  the score but wins nothing, whoever was leading. A best of 1 broken off is
  `abandoned`; a best of 3 is decided only by the games before the break.
  A forfeit still decides the match ([Forfeit](#forfeit)).
- A game may never send its end (it was closed right after the last whistle;
  a report is tried a few times, then dropped), so the deciding game is
  enough. An end that comes after the decision changes nothing.
- An end with `abandoned` may come without any game: the session was left
  after the first kickoff.

### RANKED suspects

A RANKED match a player is losing can be made to count for nothing three
ways, and nothing the server is told proves who did it:

- **a disconnect**: a game it broke off decides nothing (above), so cutting
  the connection while losing loses nothing (a forfeit from the pause menu
  still does). Both games see the connection lost, and each says only what
  its side saw;
- **a desync**: a game out of sync decides nothing either, and a game
  changed to touch its own state (its score, its time) goes out of sync with
  the other;
- **a dispute**: each game sends its own scores, so a game changed to lie
  can send any; a game the two reports see otherwise is disputed, and so is
  its match, which goes nowhere ([mariostrikers.gg](#mariostrikersgg), Ranked
  Rushes).

So `/admin`'s Competitive page shows, for each player with such a RANKED
match among their last 20 within 90 days (no co-op set's, no set's game, a
forfeit's left out: it decides its match), the most marks first:

- the matches a **disconnect** broke off, and how the player stood then:
  **behind**, **level** or **ahead** in the broken game's score, and when it
  was level in the series (the games played to the end before it). A break
  counts so only where the two reports of every game up to it give the same
  scores, which neither game can make alone (where they don't, the match is
  disputed). A game alone reported counts as it says: the usual case of a
  game closed, which sends nothing, so the other's report. Behind in the
  broken game counts even ahead in the series: the break wins that player
  the series. With them, how many times the player's login left WFC before
  the opponent's (`online_match_sides.left_at`: a game closed or cut from
  the network; a hint only, as a game blocked from its opponent stays
  logged in), and how many different opponents the matches broken off while
  behind were against;
- the matches a **desync** broke off (a game either side saw end in
  `desync`), behind or ahead at the break as for a disconnect;
- the **disputed** matches: a game whose two reports give other scores (a
  game a desync broke off aside: the two games had parted, and each may
  have seen its own), and how many different opponents they were against.
  Each side of a dispute claims more for itself, so one dispute tells
  nothing of who lied; a liar disputes matches against many opponents, each
  of whom shows the one dispute with them.

Bad luck (a bad connection, a bug that desyncs) breaks off matches won and
lost alike, and often against the same opponent; escaping losses breaks off
mostly lost ones, against many. The page marks a player who broke off
behind 3 times or more, at least twice as often as ahead (*Disconnects
behind*, *Desyncs behind*), and one who disputed matches against 3
opponents or more (*Disputes many*). The most marks are the breaks while
behind and the opponents disputed with. Nothing is penalised: the numbers
are there to choose a policy from.

### When a match is over

A game may never send its end: it crashed, its computer lost the network, or it
did not come back after the server restarted. Nobody plays a match any longer
when

- each of its sides ended or left WFC, the last at least 5 minutes ago, and no
  report came for 5 minutes: the match ended as the last side left;
- or nothing came for 30 minutes: an abandoned match ended then.

The server looks once a minute, with each report, and before a page shows
matches. A report that comes even later shows the series went on, and the match
is worked out again.

## mariostrikers.gg

With `MARIOSTRIKERS_API_KEY` ([profiles.md](profiles.md#mariostrikersgg)),
the server sends RANKED results to mariostrikers.gg, which rates MSC 1v1 there
and gives the players [XP](profiles.md#xp) for them (its Recharged API,
`POST /matches`). Every report the site keeps is real, so
nothing goes until an owner switches the reports on, on `/admin`'s
Settings page, and then only matches that ended since; switched off and on
again, the matches between are never sent.

A match goes when it is a RANKED match (`mode` `ranked`), `finished` with a
winner, both its sides reported by games whose WFC profiles play for two
different Discord players, both said the same `rules` (Recharged 1.2: its
RANKED plays by the server's official rules, or says the game's own), and no
set of those two was playing then (a set's games, a tournament's too, meet in
RANKED as well: see [profiles.md](profiles.md#sets)). Disputed and abandoned
matches, draws, friend battles, matches against a game without Discord (or a
retail one) and RANKED matches of older Recharged (no `rules`) do not go; the
database's view `ranked_decided` has the matches that do. A
[forfeit](#forfeit) goes as a loss, whatever the score was: from 1.3.50 also
when its player was level or ahead, of the matches that ended since the
server's update to it (the switch `mariostrikers_forfeits`, which the update
sets). A match goes as soon as both games sent their end, else 2 minutes after
its end, as a late report may still change it, and within 29 days:

```json
{"match_id": "wfc-2026-11-27-000123", "played_at": "2026-11-27T18:04:11Z",
 "player1": {"discord_id": "195905866527014912", "score": 1, "goals": 10},
 "player2": {"discord_id": "329703291980087296", "score": 0, "goals": 7},
 "duration_seconds": 312, "ruleset": "ranked-0"}
```

| Field | |
|---|---|
| `match_id` | `wfc-`, the day the match started (UTC) and its number here |
| `played_at` | its end |
| `player1`, `player2` | the home side's player and the away side's |
| `score` | the games they won. After a forfeit the winner has those that win the series and the other the ones they won before: 1 and 0 of a single game |
| `goals` | theirs in all the games, from 1.3.50. After a forfeit those at that moment, so the winner may have fewer; when the game it broke off was in neither game's report, as told last ([Live score](#live-score)). Neither player has them when the games saw one differently, or none was told |
| `forfeit` | `player1` or `player2`, whose forfeit decided it; left out for a match played to its end. From 1.3.50 |
| `duration_seconds` | from the first game's start report, which is its kick-off, to its end, 7200 at most; left out when no start came. From 1.3.50. Not by the games' own `seconds`: RANKED has no clock, and they are 0 |
| `ruleset` | `ranked-` and the `rules` both games said: 0 is the game's own, and other official rules have another number. From 1.3.50 |

When a report finishes a RANKED match,
and once a minute, the server makes a row of `mariostrikers_reports` for each
match due, and sends the rows waiting (50 a minute at most). The site answers
a report it has with the one it keeps, so sending
one again changes nothing. A row is `sent` once the site keeps it, with its
status there (`pending` until it is rated); `refused` when the site said no
(`error` has its code and message, e.g. `409 MATCH_ID_CONFLICT`); after a
failure (the site failed or could not be reached) it is tried again after 2,
4, 8 ... minutes, an hour at most, and is `failed` after 10 tries. A key the
site does not take (`401`) holds every row until the next minute; its asking
to wait (`429`) holds them for as long as it says. Once the site keeps a
report, the two players' standings are asked again 5, 15 and 45 seconds
later, within the 100 a minute (see profiles.md, "mariostrikers.gg"), so
their new ELO shows without waiting for the 5 minutes.

The site's answer also has what the match gave each player in
[XP](profiles.md#xp). The row keeps each side's (`home_xp`, `away_xp`) for
that side's player, who alone gets it. When the site does not know it yet,
the server asks for the match again (`GET /matches/{match_id}`) after 1, 2,
4, 8, 16 and 32 minutes (`xp_next_at`, `xp_tries`), then no more; also while
the reports are switched off.

### ELO at the start

The first report of a RANKED match's side (its game's start) keeps the ELO
its player has on mariostrikers.gg then, from the standings the server keeps
([profiles.md](profiles.md#mariostrikersgg)), in `online_match_sides.elo`:
the site rates the match only after it ends, so it is the ELO the match was
played at, also of a player who hides their statistics there. `elo_at` says
when it was looked at; `elo` stays `null` for a player without one (no
Discord, a server without the site's key, the site not answered yet). A Ranked Rush averages the ELO of the
opponents its players met by it ([events.md](events.md#ranked-rush)).

## Tables

| Table | |
|---|---|
| `online_matches` | one row per match: release, mode, `best_of`, state, each team's Mii and captain, games won, winner, times, the forfeit that decided it |
| `online_match_sides` | each side a game reported: profile, its game's release, `series`, the names and captains it saw, sidekicks, the end's reason, cause and forfeit, the [live score](#live-score), its player's [ELO at the start](#elo-at-the-start) |
| `online_match_games` | each side's view of each game |
| `online_match_events` | each report as it came, for the match's timeline |
| `report_refusals` | the refused reports of each known profile: how many, the last problem and address |
| `client_errors` | the error codes the games showed, 30 days |
| `desync_dossiers` | the games' desync dossiers, 14 days |
| `desync_divergences` | where a game's two dossiers first differ |
| `replays` | the games whose replay the server asked for: the sides' places, and the copy kept, its file, size, SHA-256 and steps |
| `stream_seats` | the streams' limits an owner set last ([Streams](#streams)) |
| `stream_samples` | what the streams sent, a row a minute and server, 30 days ([Streams](#streams)) |
| `mariostrikers_reports` | the RANKED matches sent to mariostrikers.gg: the report, its state there, the tries and the XP the match gave each side ([mariostrikers.gg](#mariostrikersgg)) |

These matches are not the profiles' test matches ([profiles.md](profiles.md#matches)),
which two players who signed in from the launcher arrange and report
themselves: every Recharged build reports its online series, signed in or not.
