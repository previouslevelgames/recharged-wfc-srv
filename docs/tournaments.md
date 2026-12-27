# Tournaments

The server runs tournaments: a bracket of single or double elimination (or
single with an ash bracket) whose sets are the server's own matches ([profiles.md](profiles.md), "Matches").
Players join and play them from the game (its trophy room); admins make,
start and decide them on the dashboard's Events page (`/admin/events`, see
[events.md](events.md)). The code is in
`src/profiles/tournaments/`: `bracket.rs` (the bracket, without the
database), `store.rs` (the tables) and `routes.rs` (the routes).

## Who plays

Only a player who signed in with Discord: `account` is `discord` in their
sign-in (a Mii player who connected Discord too, see "Playing without
Discord" in profiles.md). A test player plays too while test sign-in is on,
for tests on one machine. Anybody else is answered 403
`{"error": "discord_required", "message": "…"}` when joining or pressing
READY, and the tournament's page says `"eligible": false, "reason":
"discord_required"`.

## Entering players

An admin may enter players too, while it takes entries (even once
`registration_ends_at` passed), by their Discord accounts: for those who
signed up elsewhere, as on a Discord server. Each is given as a Discord id
or mention (`<@id>`), a Discord username or a name a player has here, or a
name on mariostrikers.gg's ladder (whose rows say their Discord account).
A Discord account whose player is here joins at once; one nobody signed in
with yet waits (`tournament_invites`) and its player joins the first time
they are seen (any request about matches or tournaments), in the order the
admin entered them. Waiting places count toward `max_entrants`. Those who
haven't come when it starts don't play, and are forgotten.

## A tournament

| Field | |
|---|---|
| `format` | `single` or `double` elimination, or `single_ash`: single elimination with an ash bracket |
| `state` | `registration` (open for entries), `running`, `finished` or `cancelled` |
| `rule_set`, `rules` | The rules its matches are played by, copied from a rule set when it was made |
| `best_of`, `semifinals_best_of`, `finals_best_of` | Games of a set, of a semifinal and of a final (1, 3, 5 or 7: first to 1, 2, 3 or 4). Finals: in single elimination the last round (and the ash bracket's); in double the winners' final, the losers' final, the grand final and its reset. Semifinals: the round before the final on the winners', the losers' and the ash bracket's side (none on a side of one round) |
| `max_entrants` | The most who can join (2 to 256), or `null` |
| `registration_ends_at` | When entries close (Unix seconds), or `null`: when it starts. Nobody joins after it; the admin still starts it with whoever is in |
| `starts_at` | When its games begin (Unix seconds), or `null`: as soon as it starts. Before it no READY is taken, though the admin may start it and decide sets; never before `registration_ends_at` |

When it starts, the entrants get their seeds (in the order they joined, at
random, or as the admin gives them) and the bracket its sets. Byes fill the
first round up to a power of 2, against the best seeds (1 against 8, 4
against 5, …). In double elimination the losers of each winners' round drop
into the losers' bracket crossed, so two players don't meet again soon; the
grand final's reset is played only when the player from the losers' bracket
wins the grand final.

With an ash bracket (`single_ash`), the losers of the first round play a
single elimination of their own, its sets on the side `ash` (with 16
entrants, 8 players from the quarterfinals). Only the sets of the first
round that are played count: a bye is no loss, so with 12 entrants the ash
bracket has 4 players, with 10 it is one final, and with fewer than 2 such
sets there is none. It is seeded by the seed expected to lose each of those
sets (the worse one), byes to the best, and a set of it is ready as soon as
the two sets its players come from are decided, alongside the main bracket.
It gives no places: an entrant's `place` is the one of the main bracket, and
the tournament ends when both are over.

## Sets

| `state` | |
|---|---|
| `pending` | Waiting for its players: the sets they come from aren't decided |
| `ready` | Both players are known: to be played |
| `playing` | Its match is open (`match`) |
| `finished` | `winner`, the games each won (`home_wins`, `away_wins`), and `decided_by`: `match`, `organizer`, or `walkover` (nobody came against the winner, or the other left) |
| `disputed` | The two games reported different series, or a draw: the organizer decides |
| `void` | Nobody plays it: both places are empty, or a reset that isn't needed |

A set is played one game at a time, each a match of one game, so the
players draft again before each: the first player's READY makes the game's
match, accepted at once, by the tournament's rules with one game, and counts
as that player's Ready to play!; the other's READY makes it go. Its winner
has one more game (`home_wins`, `away_wins`), and the set is theirs once
they have more than half of its `games`; until then it is `ready` for the
next game. A game without a winner is played again. A player who forfeits
a game gives that game up and the set goes on.

A game that breaks off (a player closed their game or lost the connection)
is not counted: the set's next game goes on from it. Its `resume`, from the
game's own match report ([reports.md](reports.md): the last game either
player's game reported with `"ending": "disconnect"` since the match was
played), says the stadium, the seconds on its clock, and each team as it
was: its player, captain, sidekicks and score. The next game's match is
played in that stadium, on the same sides (`game_home` is the resumed game's
home player), and the games skip the draft and start from that score and
clock. Without such a report (or with a team's captain or sidekicks
unknown) the game is played again from the start. A game that ends normally
clears it. The players take the game's home side in turn: the lower seed (the higher
number) in the first game, the other in the second, and so on
(`game_home`; the game swaps its sides to follow it). From there it is a
set like any other: the games meet in RANKED, report, may forfeit. A READY
while either player has another match to play is refused (409), and a
player's match still waiting for both is called off by another set of
theirs, as for challenges.

Every sweep of the matches (any request about them) moves on the sets whose
match ended: a result counts, a match without one (called off, expired,
broken off) leaves the set `ready` to be played again, and a disputed one or
a draw leaves it `disputed`.

A player who leaves a running tournament, or whom an admin disqualifies,
loses their open sets without playing and goes no further, not into the
losers' bracket either. The tournament ends with its last set; each entrant
then has a `place` (players out in the same round share one).

## Routes

| Route | |
|---|---|
| `GET /api/v1/tournaments` | `{"tournaments": [...]}`: open for entries or running, the newest first, then the last 10 that ended; no draft, and none an admin hid (see "Drafts, hiding and the archive"). With a session, each says whether the player `joined`, and their `place` once it ended (`null` before). |
| `GET /api/v1/tournaments/<id>` | `{"tournament", "entrants", "sets", "me", "poll_interval"}`: the tournament, its entrants (`player`, `seed`, `dropped`, `place`), its sets in the bracket's order (`id`, `index`, `side`, `round`, `position`, `games`, `state`, `home`, `away`, `winner`, `decided_by`, `home_wins`, `away_wins`, `match`, `game_home` (who plays at home in its next game while it is `ready` or `playing`), `played` (the games it played, in their order: `home_captain`, `away_captain`, `home_score`, `away_score`, `stadium`, `interrupted`, `home_stats` and `away_stats` (each team's stats as a [report](profiles.md#results) has them, `null` when no report of the game had them), from its home player's report of each finished match, else its away player's; a game's stats from the other report when that one has none), and `from`, where its two players come from: `{"seed": n}` (from 0; past the entrants, a bye), `{"winner": <set id>}` or `{"loser": <set id>}`; players by id), and with a session `me`: `{"player", "entrant", "eligible", "reason", "dropped", "place", "set"}`, `set` being the player's set to play now (else the next one waiting). Ask again after `poll_interval` seconds while the page is open. `404` for a draft or one an admin hid. |
| `POST /api/v1/tournaments/<id>/join` | Join one open for entries: its page as above. 404 for a draft; 409 when it is full, its entries closed (`registration_ends_at`), it is running or the player is in it. |
| `DELETE /api/v1/tournaments/<id>/join` | Leave: before the start, out of it; once it runs, the player gives up (see "Sets"). |
| `POST /api/v1/tournaments/<id>/sets/<set>/ready` | `{"ready": true}` or `false`: READY for the player's set, or taken back. `{"match": …}`, the set's match as `GET /api/v1/matches/current` shows it, or `null` for a READY taken back before there was one. 404 for a set not the player's, 409 for a set not to be played, a READY before the tournament's `starts_at`, or a player with another match. |

A match's view has `tournament`, `{"id", "name", "set", "side", "round",
"games", "home_wins", "away_wins", "won", "lost", "state", "winner",
"home"}` for a tournament set's match, `null` otherwise: the set's best of,
the games each place has won so far, the same as the player's (`won`) and
the opponent's (`lost`), the set's `state`, its `winner` once finished
(`"you"` or `"opponent"`), who plays at home in its next game (`"you"`
or `"opponent"`), and `resume`, `null` or the game the next one goes on
from: `{"stadium", "seconds", "home": "you" | "opponent", "you":
{"captain", "sidekicks", "score"}, "opponent": {...}}`.

## The admin page

The Events page (`/admin/events`) has four tabs (`GET
/admin/api/tournaments?tab=`, with `counts`, how many each has; `GET
/admin/api/events?tab=` adds the tab's Ranked Rushes, see
[events.md](events.md#the-admin-page)):

| Tab | |
|---|---|
| `live` (the default) | In the game: open for entries or running, the running ones first |
| `drafts` | Taking entries, not in the game yet (see "Drafts, hiding and the archive"), the newest first |
| `ended` | Finished or called off, in the game or hidden from it, the last ended first |
| `archive` | Kept as records: a line each (`archived`, with its `winner`), the last archived first; `&open=<id>` adds that one's full card |

A tab's tournaments come with their entrants and sets (each with its `from`
and `played`, as on the tournament's page). The sets are drawn as the
bracket, laid out as the game's own: the rounds in columns, the losers' or
the ash bracket below, a line from each set to the one its winner goes to. A
set opened shows its players, its games, its players' matches on the
Matches page (`online`) and the organizer's decisions. A set whose two
players are known and that is to be played (`watchable`) has an eye on its
card's corner and **Watch** and **Watch (file)** in it: they watch the whole
set, from before its first game on (see "Watching a set"); the card and the
eye are red while one of its games streams (`live`). Once the set is over
and recorded, a green replay button takes the eye's place, and **Replay**
and **Replay (file)** the buttons': they play its games again (`recorded`:
how many).

An admin makes one, a draft (`POST /admin/api/tournaments` with `name`,
`format`, `rule_set` (an id), `best_of`, `semifinals_best_of`,
`finals_best_of`, `max_entrants`, `registration_ends_at`, `starts_at`),
changes its settings until it starts (**Edit…**: `POST …/<id>/settings`
with the same fields; `rule_set` `null` keeps its rules, as a rule set may
have changed since they were copied; 409 once it runs, or for a
`max_entrants` below its entrants and those still waiting), publishes it
(**Publish**: `POST …/<id>/hide` with `{"hidden": false}`), starts it (`POST
…/<id>/start` with `{"seeding": "joined"}`, `"shuffled"` or the players' ids
in seed order; 409 for a draft), calls it off (`POST …/<id>/cancel`),
disqualifies an entrant (`POST …/<id>/entrants/<player>/drop`), and decides
a set (`POST …/<id>/sets/<set>/decide` with `{"winner": <player id>}`, or
`null` to have it played again), enters players (`POST …/<id>/entrants`
with `{"players": [...]}`, see "Entering players": each line answers
`{"line", "outcome", "name", "message"}`, `outcome` being `joined`,
`invited` (waits for their first sign-in), `already`, `unknown`, `ambiguous`
(more than one has the name: give the id) or `refused` (it is full)) and
takes back one still waiting (`DELETE …/<id>/invites/<discord id>`). A
finished set can be changed until a set after it has a result; calling off a
tournament ends its open matches, and nobody plays its sets not played yet.

The rarer actions sit in the menu at the end of a tournament's head, by
where it is:

| It is | Its menu |
|---|---|
| A draft | **Edit…**, **Archive**, **Delete…** |
| Open for entries | **Edit…**, **Unpublish** (back to the drafts; its entrants stay), **Call off…**, **Delete…** |
| Running | **Call off…**, **Delete…** |
| Over | **Hide from the game** or **Show in the game again**, **Archive**, **Delete…** |
| Archived | **Unarchive**, **Delete…** |

While it takes entries the page lists its entrants in the seeds the admin
gives them: each row's arrows move a player a seed up or down (the order
stays while the page is open; players who join later go last), **Start in
this order** starts it with those seeds, **Start** in the order they joined
and **Start shuffled** at random. **Add players** enters players by their
Discord accounts, one per line; those still waiting for their first sign-in
are listed under the entrants, each with Remove.

### Drafts, hiding and the archive

Two switches decide where a tournament is: `hidden_at` (the game doesn't
show it, since then; null while it does) and `archived_at` (kept as a
record, since then). Hidden, a tournament is out of the game:
`GET /api/v1/tournaments` doesn't list it, its page and joining answer
`404`, and the last 10 that ended are counted without it. Everything else
stays: its entrants' places, its sets with their recordings and Watch, the
matches played as its games with their replays and stats.

- **A draft** is a tournament taking entries that is hidden: a new one
  starts as one, so it can be set up (its settings, its players entered here)
  before the game shows it. It can't be started. **Publish** (`POST
  /admin/api/tournaments/<id>/hide` with `{"hidden": false}`) puts it in the
  game, open for entries; **Unpublish** (`{"hidden": true}`) takes one open
  for entries back to the drafts, its entrants staying in.
- **One running** is never hidden (409), as its players have sets to play.
- **One over** (finished or called off) is hidden with **Hide from the game**
  and shown again with **Show in the game again**: it is listed once more if
  it is among the last 10 that ended.
- **The archive** keeps a draft or one that is over as a record, off the
  active tabs: **Archive** (`POST …/<id>/archive` with `{"archived": true}`;
  409 for one running or open for entries in the game) hides it too.
  **Unarchive** (`{"archived": false}`) brings it back to the drafts or the
  ended ones, still hidden: showing it again is a step of its own. Nothing
  archives by itself. Its card on the archive tab shows it as it was,
  without its tools, and the server refuses its settings, new entrants and
  showing it (409) until it is unarchived; **Delete…** still removes it.

### Deleting a tournament

**Delete…** in a tournament's menu removes it as if it had never been made,
for one made to try something out: its settings, entrants and invites, its
sets with their recordings, the matches its players were paired for with
their reports, and the online matches played as its games (as its sets count
them, unless another tournament counts them too) with their replays and stats.
The players stay. It takes two asks, as deleting a player does: `POST
/admin/api/tournaments/<id>/delete` answers what would go, a token and the
phrase to type; `POST …/<id>/delete/confirm` with `{"token", "phrase"}`
deletes it. Refused (409) while a game of its sets is played.

A player still in a tournament open or running (not left) can't be deleted,
nor merged with a player in the same one: take them out of it first. Merged,
`from`'s places in tournaments become `into`'s; deleted, the entrant stays
without its player (`player_id` null), so the seeds and the bracket stay as
they were.

## Watching a set

Each game of a set is a match of its own, and players also play a set as
best-of-one matches they start themselves, so a match's Watch ends with its
one game. A set is watched as one stream instead: from the moment it has its
two players (`players_at`), its games are the online matches
([reports.md](reports.md)) those two play each other, in either order and
whatever each match's best of, both games having reported, until the set is
finished or void. The set counts them by player against its own best of: a
game that ended normally with a winner counts for that player; one that broke
off or fell out of sync, or a draw, is played again under the same number; a
match given up counts one game for the other player. While a player has a set
to play, their games stream, and the replays of the set's games are kept,
whatever `REPLAYS` says (but `off`: [reports.md](reports.md), "Replays").

**Watch** opens `recharged://watch-set/<set>?ticket=...&release=R4QE`
(`GET /admin/api/tournaments/<id>/sets/<set>/watch?as=link`); **Watch
(file)** downloads the same ticket as `watch-set-<set>.msc` (without
`as=link`), a replay file of version 2 whose header is `{"set": 6, "ticket":
"...", "release": "R4QE"}`. Both for an admin or the diagnostics token, while
the set is watchable, or once it is over while its recording has a game to
play again (else `404`); the release is the one the set's players last played
online with. The ticket is good for four hours, for that set only (a match's
ticket does not open a set, nor the other way round). Recharged then plays

`GET /api/v1/wfc/streams/sets/<set>` with `Authorization: Bearer <ticket>`

the frames of a match's stream (reports.md, "Watching"), one game after
another: the game being played when the spectator comes, from its start, or
the next one, then each game after it, whichever player's game hosts it
(from 1.3.48 from before its kickoff on: reports.md, "Coming matches"),
until a player has won the set (or it is decided otherwise, or the
tournament is over). Games over before the spectator came are not sent.
Between games only `0` comes, every 5 seconds. A game's frame `1` says the
game's number in this stream (u32 LE, one more for each game, a game played
again too), its number in the set (u32 LE), a byte of flags (bit 0: the
set's away player plays the game's home side; bit 1: a game of the set's
recording), then the online match (i64 LE) and its game there (u32 LE). A
spectator whose connection broke asks again with `?from=<match>.<game>`, the
game it had last: that game comes again from its start while the server holds
it, then the games after it, those over in between too.

### The recording

Once a set is finished or void (or its tournament is over), the server records
it: the games it counted, in order, until a player won it, each with its
match, its game, its goals and its winner (`tournament_set_games`,
`recorded_at`). It looks for sets to record every half minute, and records
one at once when its Watch is asked for. A set the organizer opens again, or
that gets other players, loses its recording and is recorded again once it is
over.

The Watch of a recorded set plays the recording: each game whose replay the
server keeps comes as frame `1` with bit 1 set, then frame `5`, the replay
file as the game sent it (its stream and the parts of cutscenes skipped are
in it), then `3`; after the last, the stream ends. A game won because the
other player gave the match up, or one whose replay the server does not keep,
is passed over (the set's standing tells of it). With `from`, the recording
plays from that game. The bracket shows a replay button on a recorded set's
card (`recorded` in the page's sets: the games of its recording that play
again).

`GET /api/v1/wfc/streams/sets/<set>/info`, with the same ticket, tells what
Recharged shows over it:

```json
{"set": 6, "tournament": {"id": 4, "name": "Winter Cup", "format": "double"},
 "side": "grand_final", "round": 1, "last_round": 1, "best_of": 3,
 "state": "ready", "over": false,
 "home": {"name": "BKXO", "country": "CH"}, "away": {"name": "nana_6161", "country": null},
 "games": [{"number": 1, "score": {"home": 10, "away": 8}, "winner": "home"}]}
```

`home` and `away` are the set's places, also in `games` (the goals and
winner of each game it counts, whichever side each player had; a recorded
set's, its recording's); `over` once no game comes. `401`/`403` as the
stream, `404` for a set there is not. A home nation's flag has `region` beside
`country` ([profiles.md](profiles.md), "Countries").
