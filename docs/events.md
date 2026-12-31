# Events

Events are what admins run for the players on the dashboard's **Events**
page (`/admin/events`; up to 1.3.36 **Tournaments**, whose address leads
there): tournaments ([tournaments.md](tournaments.md)) and Ranked Rushes.

## Ranked Rush

A Ranked Rush is a span of time in which RANKED makes a standings table of
its own. Players play RANKED as always, by the official rules, with whoever
the search finds: nobody joins a Rush, and every RANKED result that counts
counts for it. Whoever leads the table when it ends wins it; players level
at the top play a [tiebreaker](#tiebreakers).

The results that count are those mariostrikers.gg rates
([reports.md](reports.md#mariostrikersgg); the database's view
`ranked_decided`): a RANKED match finished with a winner, between two Discord
players whose games said the same rules, not a game of a set or of a co-op
set. A [forfeit](reports.md#forfeit) is a loss, whatever the score was; only
in a Rush that began before the server's update to 1.3.50, one by a player who
was level or ahead counts for nobody, as when it began. Whether reports go to
the site doesn't matter: they go as always. A
match counts for the Rush its start (`started_at`, its first kickoff) falls
in: from `starts_at`, before `ends_at`. A match that began before the end
counts however late it ends; one that began after it doesn't.

The table goes by wins, more first, then by losses, fewer first. Players
level on both share their `place`, and the next one counts them all: 1, 1, 3.

A row also has the average ELO of the opponents its player met
(`opponents_elo`): the ELO each opponent had on mariostrikers.gg as their game
began the match ([reports.md](reports.md#elo-at-the-start)), so the match's
own rating doesn't count. It and the last win decide nothing, only the order
the players of a shared place are listed in.

Two Rushes never overlap (one called off is in nobody's way), so a match
counts for one Rush at most.

### Stages

| `stage` | |
|---|---|
| `scheduled` | Its start is still to come |
| `running` | Its matches count now |
| `settling` | It ended; matches that began before its end are still being played |
| `finished` | Its standings are final (`settled_at`): the first place won it, once they are published |
| `cancelled` | An admin called it off: nobody wins it |

Once a minute the server settles the Rushes that ended whose matches are all
over: no RANKED match that began while it ran is still in progress (a match
is over once both games sent their end, or 30 minutes after its last report:
[reports.md](reports.md#games-and-states)). Its table is copied to
`ranked_rush_places` as it stands, and stays so: a player deleted since
keeps their place by the name they had. For a Rush from 20:00 to 22:00, a
match that began at 21:55 and ends at 22:12 counts, and the Rush is final
within a minute of 22:12; a match that began at 22:01 doesn't count and
isn't waited for.

### Tiebreakers

Players who share a place in the final standings play a match for it, e.g. a
private one: what they play after the Rush's end doesn't count for it. An
admin then marks its winner (**Won it** on the Events page, for the first
three places), who keeps the place alone; the others share the next. Of four
players level at the top who played two semifinals and a final, marking the
final's winner and then its loser gives the places 1, 2, 3 and 3. **Undo
tiebreakers** takes them all back. Standings may be published with a shared
place, and a tiebreaker marked after that.

### Publishing the standings

How the players of a Rush stand is for the admins alone, on the Events page,
until one of them publishes it (`published_at`), which takes standings that
are final. Until then the routes below give no standings and no `players`,
and a player their own row without its `place`: their wins and losses, and
nothing about the others. RANKED's own leaderboard stays as it is.

### Rules

A Rush plays RANKED by the official rules
([profiles.md](profiles.md#official-ranked-rules)), or by a rule set of its
own (`rule_set_id`). While a Rush with one runs, `GET /api/v1/rules` gives its
rule set as the `official` one in place of the server's: the games ask once a
minute, so within a minute of its start RANKED plays by its rules, and within
a minute of its end by the official ones again. A game still on the other
rules says another `RR` and meets only games like it, so no match mixes the
two. Only the matches played by the Rush's rules count (both sides' `rules`
are their `RR`); one played by the rules from before, in the minute after
its start, doesn't. Reports go to mariostrikers.gg as for any RANKED match.

Once the Rush began, its rule set stays until its standings are final: its
rules can't change (a new name can; save other rules as a new rule set), and
nobody deletes it while the Rush is still to be settled (409, naming the
Rush). Before its start, its rules may change, and the Rush plays by them as
they are when it runs.

### Routes

For the launcher and the game, to show a Rush: no session is needed (a
player's own row comes with one), and answers are not cached.

| Route | |
|---|---|
| `GET /api/v1/rushes/current` | The Rush to show now: the one running or settling, else the next to start, else the last that finished in the past 7 days (none called off); its first 10 places |
| `GET /api/v1/rushes` | The Rushes the game's LEADERBOARD shows beside RANKED's own: each from its start until a day past its end, or past the time its standings were published (none called off), the earliest start first, as `{"rushes": [<rush>, …], "now": …}` |
| `GET /api/v1/rushes/<id>` | That Rush with its whole standings, once published; 404 for none |

```json
{"rush": {"id": 3, "name": "Weekend Rush", "stage": "finished",
          "starts_at": 1797000000, "ends_at": 1797172800,
          "settled_at": 1797173460, "published_at": 1797174000,
          "rule_set": {"id": 4, "name": "Rush rules"}},
 "standings": [{"place": 1, "player_id": 12, "name": "Birnen", "wins": 7,
                "losses": 1, "last_win_at": 1797090000}],
 "players": 23, "me": null, "now": 1797180000}
```

While `published_at` is `null`, `standings` is empty, `players` is `null` and
so is the `place` of `me`.

`rush` is `null` when there is none to show; its `rule_set` is `null` for the
official rules. `players` is how many have a
row; `me` is the signed-in player's row, `null` without one. Times are Unix
seconds; `now` is the server's clock, for a countdown. A row's `player_id` is
`null` for a player deleted since the standings were made final. No row has
`opponents_elo`: over one match it is the opponent's own ELO, which they may
hide on mariostrikers.gg. Only the admin page shows it, rounded.

## The admin page

The Events page has the tabs tournaments have (`GET
/admin/api/events?tab=`, see [tournaments.md](tournaments.md#the-admin-page)):
its answer has the tab's tournaments as `GET /admin/api/tournaments` does,
and its Rushes in `rushes`, each with its `standings`, as they stand or as
they were made final (none before its start). `rush_counts` says how many
Rushes each tab has. A Rush is on `live` until its standings are published, then
on `ended`; Rushes have no drafts and no archive.

The page's **New event** card makes either kind: a tournament (a draft) or
a Rush. Each Rush is a card with its stage, its times and its standings
table; its menu has **Edit…**, **Call off…**, **Undo tiebreakers**,
**Unpublish** and **Delete…**. Once its standings are final, it has **Won it**
beside the players who share one of the first three places, and **Publish
standings**.

An admin makes a Rush (`POST /admin/api/rushes` with `name`, 1 to 64
characters, `starts_at`, Unix seconds or `null` for at once, `ends_at`, and
`rule_set_id`, a rule set's id or `null` for the official rules),
changes it (`POST …/<id>/settings` with the same fields), calls it off
(`POST …/<id>/cancel`, before its start or while it runs) and deletes it
with its standings (`POST …/<id>/delete`; not while it runs). A start in the
past is refused (400), as is an end before the start, and times that overlap
another Rush (409, naming it). Once it runs, its start and rules stay and
its end may move, but not into the past; once it ended, only its name
changes.

`POST …/<id>/tiebreak` with `{"winner": <player_id>}` gives that player the
place they share alone (409 when they share it with nobody), `null` takes
every tiebreaker back (409 before the standings are final).

`POST …/<id>/publish` with `{"published": true}` makes its final standings
public, `false` takes them back (409 before they are final).

## Tables

| Table | |
|---|---|
| `ranked_rushes` | each Rush: name, times, rule set, when it was called off, settled or published |
| `ranked_rush_places` | a settled Rush's standings: each row's `position` when they were made final, and the `place` it shares or has alone |
