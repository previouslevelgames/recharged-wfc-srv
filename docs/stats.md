# Game stats

The server keeps what each character did in the online games whose replays it
keeps ([reports.md](reports.md#replays)). Recharged 1.2 writes the game's own
counters into each replay (the game's `StatsTracker`: shots, goals, passes,
hits, items...), one set per character. Once a replay is kept, the server reads
those counters into the table `game_stats`, ten rows a game: the captain, the
three sidekicks and the goalie of each team. The replay also lists the game's
moments: each goal, shot, Mega Strike, item, hit, steal and foul the game
counted, and in replays of newer builds each pass, pass received or
intercepted, goalie save or shot off the post, deke, steal attempt and item
that hit a player: when, by whom and where. A ranked game's go to the table
`game_moments`, a row each; a friends' game keeps its moments in its replay
file only, as they are most of the rows (about 270 a game). Between them the
two tables keep all the replay says about a ranked game except its inputs:
what happened between the moments (where everyone ran) only the game itself
can tell, by playing the replay.

Which games have stats follows `REPLAYS` ([install.md](install.md#replays)):
with `ranked`, every ranked game that ended normally; with `all`, every game,
friends and cut short too. From 1.3.31 a co-op set's games keep none
([profiles.md](profiles.md), "Co-op against the CPU"): their replays are read
and add no rows. Older Recharged builds send no replays, so their games have
no stats. A replay kept before this table existed is read in the
background, a batch every 10 minutes, so the table also covers replays kept
before the upgrade.

## The table

One flat table, on purpose: every row carries its game, its team and the
opponent's, so a sum over any span of `played_at` needs no join. The admin
dashboard's **Stats** page sums it, and its CSV is this table.

| Column | |
|---|---|
| `match_id`, `game` | The match (as on the dashboard's **Matches** page) and the game's number in it |
| `side`, `slot` | `home` or `away`; 0 the captain, 1 to 3 the sidekicks in the team's order, 4 the goalie |
| `role`, `character` | `captain`, `sidekick` or `goalie`; `mario`, `toad`... as the match reports name them, `kritter` for the goalie |
| `played_at` | When the replay came, right after the game |
| `mode` | `ranked` or `friends` |
| `release`, `build`, `rules` | The side's game (`R4QE`...), its Recharged build and rules, as its reports said |
| `best_of` | The series' length |
| `stadium` | As the match reports name it |
| `seconds` | The game's length in seconds of play, overtime included |
| `ending` | `normal`, `disconnect` or `desync`, as the reports of the game said |
| `profile_id`, `opponent_profile_id` | The two WFC profiles; empty for a side that reported nothing |
| `captain`, `sidekick_1` to `sidekick_3` | The row's team |
| `opponent_captain`, `opponent_sidekick_1` to `_3` | The other team |
| `team_goals`, `opponent_goals`, `result` | The game's score, and `win`, `loss` or `draw` for the row's team |
| `limit_type`, `game_time`, `goal_limit` | What ended the game: the clock (`time`, its length in seconds) or a goal limit (`goals`) |
| `items_on`, `mega_strikes_on`, `skillshots_on` | Whether the row's team had items, Mega Strikes and Skillshots |
| `powerup_cheat`, `environment_cheat`, `player_cheat` | The game's cheats (`none`, `secure`, `power`...) |
| `tweaks`, `set_tweaks`, `sim_profile` | The Recharged tweaks the recording player had on and those of the match's rules, by their `[gameplay]` keys (`fast_terrain`...; `bit_N` for one this server does not know), and its simulation profile |
| `resumed_at`, `resumed_team_goals`, `resumed_opponent_goals` | A set's game that went on from one that broke off: the clock and the score it started from; its counters are those from there on. Empty for any other game |
| `series_wins`, `opponent_series_wins` | The games each team had won in the series when this one began |
| `name`, `opponent_name` | The players as the game named them: a set's profile names, else the Mii names |

Then the character's 39 counters, in the game's order (`ePlayerStats`). The
game counts some only for certain characters or modes, so many are 0.

| Columns | |
|---|---|
| `low_charge_shots`, `medium_charge_shots`, `high_charge_shots` | Shots by charge |
| `skillshots` | Skillshots shot |
| `shots_on_goal` | Shots the goalie saved, that hit the post or went in |
| `goals_for` | The character's own goals. The game counts an own goal for the team it counted for, in the scorer's slot: the moments say who put it in |
| `regular_goals`, `one_timer_goals`, `skillshot_goals` | Goals by kind (not all of them: `goals_for` is the total) |
| `mega_strikes`, `mega_strike_goals` | Balls of the character's Mega Strikes, and those that went in |
| `goals_against` | The goals the team let in, on every character's row |
| `assists` | |
| `passes`, `non_volley_passes`, `volley_passes`, `perfect_passes`, `passes_received` | |
| `interceptions` | Passes it intercepted |
| `hits`, `steal_attempts`, `steals`, `dekes`, `fouls` | |
| `possession` | Time with the ball, in hundredths of a second |
| `items`, `mushrooms`, `drawable_items`, `stars_and_chain_chomps`, `captain_items` | Items used |
| `items_hit` | Items that hit it |
| `button_presses`, `games_played`, `wins`, `overtime_wins`, `losses`, `overtime_losses`, `stat_37`, `stat_38` | The game keeps these for a team or a console, not a character: 0 in these rows so far. `result` says who won |

## The moments

`game_moments` has a row for each moment of a ranked game, in the order they
happened, flat like `game_stats`: every row carries its game and both teams'
captains and profiles.

| Column | |
|---|---|
| `match_id`, `game`, `moment` | The game, and the moment's number in it from 0 |
| `played_at`, `mode`, `stadium` | As in `game_stats` |
| `side`, `slot`, `role`, `character` | The team (a goal's: the team it counted for) and the player, slot as in `game_stats`. An own goal's player plays for the other team |
| `profile_id`, `opponent_profile_id`, `captain`, `opponent_captain` | The team's and the other's |
| `stat` | The `game_stats` counter it added to: `goals_for`, `low_charge_shots`, `medium_charge_shots`, `high_charge_shots`, `skillshots`, `mega_strikes`, `items`, `hits`, `steals` or `fouls`; in replays of newer builds also `volley_passes` and `non_volley_passes` (a pass is one or the other), `passes_received`, `interceptions`, `shots_on_goal` (a goalie's save or a shot off the post: a goal and a Mega Strike are moments of their own), `dekes`, `steal_attempts` and `items_hit` (the player an item hit) |
| `step` | When: the game's steps since it began, 50 a second |
| `clock` | The match clock then, in seconds (overtime on); empty in a game to a goal limit |
| `count` | A goal: the goals it made; an item: how many; a Mega Strike: its balls; else 1 |
| `goal_type`, `assist_slot`, `assist_character`, `own_goal` | A goal's type (`regular`, `one_timer`, `skillshot`, `deflection`, `unclassified`, `own_goal`, `mega_strike`, `carried_in`), who assisted, and whether it went into the shooter's own net |
| `item` | An item's: `green_shell`, `red_shell`, `spiny_shell`, `freeze_shell`, `banana`, `bob_omb`, `chain_chomp`, `mushroom`, `star`, or a captain's own (`captain_mario`...) |
| `x`, `y` | Where the player stood, from the field's centre: `x` along it (home shoots at the goal at positive `x`, away at negative), `y` across. Empty for a goal |
| `goal_line`, `sideline`, `box_x`, `box_y`, `corner_radius` | The field's size: the goal line's `x`, the sideline's `y`, the penalty box's `x` and `y`, the corners' radius |

A shot's charge and a goal are two moments: a goal's shot is the same
player's shot just before it. A game keeps at most 1024 moments; passes,
saves, dekes and the like stop at 768, so that its goals, shots, items, hits,
steals and fouls keep the rest.

## The Stats page

`/admin/stats` sums the table over a span of days (UTC, both included): the
last 30 days at first, or any two days, with shortcuts for today, the last 7 and
30 days, this and the last season (the game's weekly seasons, as on the
leaderboards), this month and everything. It shows ranked games, friends or both.

- **Games**, how many of the games the match reports name have stats, how
  many were won to 0 (the loser scored none; a 0–0 draw is not one), and the
  biggest win (the most goals between the teams) and how many games ended so.
- **Ranked and friends**: for each mode, the sets begun in the span that
  played a game, their games, the games a set and the time played, each with
  its share of both modes. Unlike the rest of the page, this comes from the
  match reports, not the replays: it counts every reported game, with stats or
  not, whichever mode the page shows. A set's game counts once, though both
  sides report it; its length is the longer of the two the sides reported.
- **Periods**: the games, games won to 0, profiles, goals and length by day,
  week (from Monday), month or season.
- **Captains**: how often picked, won and lost, won to 0 and lost to 0, goals
  for and against, the team's shots, the captain's share of the team's goals
  and its Mega Strikes.
- **Sidekicks**: picks, the teams with them and how many won, and what one
  did a game.
- **Stadiums**: games, goals and length.

Captains, sidekicks and stadiums count only the games that ended normally: a game
cut short says little about who plays well. **CSV** downloads the span's
`game_stats` rows, every column above, then the names of the row's Recharged
player and Mii and the opponent's; **Moments** the span's `game_moments` rows
with the players' names (ranked games only: with `mode=friends` it is empty).
The diagnostics token reads them too:

```sh
curl -H "Authorization: Bearer $TOKEN" -o stats.csv \
  'https://wfc.example.com/admin/api/stats.csv?from=2026-12-01&to=2026-12-07&mode=ranked'
curl -H "Authorization: Bearer $TOKEN" -o moments.csv \
  'https://wfc.example.com/admin/api/moments.csv?from=2026-12-01&to=2026-12-07&mode=ranked'
```

`mode` is `ranked`, `friends` or `all`.

## Reading replays again

A replay is read once. To read every kept replay again, e.g. after a fix to the
reader, delete their rows and mark them unread; the server reads them again
within 10 minutes:

```sql
DELETE FROM game_moments;
DELETE FROM game_stats;
UPDATE replays SET stats_read_at = NULL WHERE file IS NOT NULL;
```

Friends' games add their `game_stats` rows again, not their moments. A replay
whose file is gone, or that has no stats, is marked read and adds no rows. Deleting a kept replay's row deletes its stats and moments with it. The
replay files are where all of it comes from: keep them, and back them up.
