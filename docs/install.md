# Installing the server

One container runs the server and PostgreSQL 18. To run several servers on
one database, PostgreSQL gets a container of its own instead
([Several servers on one database](#several-servers-on-one-database)). The
image is `ghcr.io/previouslevelgames/recharged-wfc-srv`; `stable` is the latest
release.
`GET /status` returns `{"status":"ok","revision":"<Git commit SHA>"}`;
`GET /api/v1/online` the players online ([Players online](#players-online)).

The game reaches the server on five ports:

| Port | Service |
|---|---|
| TCP 80 | NAS (registration and login), gamestats2 (leaderboards) and Recharged's match reports, plus `/status`, `/api/v1/online` and `/admin` |
| TCP 29900 | GPCM: logins, friends and their status |
| UDP 27900 | QR2 master: the games' heartbeats |
| TCP 28910 | Server browser: finding a match |
| UDP 27901 | NAT negotiation: connecting two games |
| UDP 27910-27925 | Only with `NATNEG_RELAY_PORTS`: the [NAT relay](#nat-relay)'s pair ports (the range you set) |

## Unraid setup

In **Docker → Add Container**, enable **Advanced View** and use these settings:

| Setting | Value |
|---|---|
| Name | `recharged-wfc-srv` |
| Repository | `ghcr.io/previouslevelgames/recharged-wfc-srv:stable` |
| Network | `bridge` |
| Port (HTTP) | Config Type **Port**: Container Port `8080`, Host Port `80`, TCP. The game sends NAS and gamestats2 requests to port 80. |
| Port (GPCM) | Config Type **Port**: Container Port `29900`, Host Port `29900`, TCP |
| Port (master) | Config Type **Port**: Container Port `27900`, Host Port `27900`, UDP |
| Port (server browser) | Config Type **Port**: Container Port `28910`, Host Port `28910`, TCP |
| Port (NAT negotiation) | Config Type **Port**: Container Port `27901`, Host Port `27901`, UDP |
| Relay ports | Only with `NATNEG_RELAY_PORTS` ([NAT relay](#nat-relay)): add ` -p 27910-27925:27910-27925/udp` to **Extra Parameters**, the same range on both sides |
| Path (SQL data) | Config Type **Path**: Container Path `/var/lib/postgresql`, Host Path `/mnt/user/appdata/recharged-wfc-srv/postgres`, Access Mode **Read/Write** |
| Path (logs) | Config Type **Path**: Container Path `/var/log/recharged-wfc-srv`, Host Path `/mnt/user/appdata/recharged-wfc-srv/logs`, Access Mode **Read/Write** |
| Path (Replays) | Only with `REPLAYS` ([Replays](#replays)): Config Type **Path**, Container Path `/var/lib/recharged-wfc-srv/replays`, Host Path `/mnt/user/appdata/recharged-wfc-srv/replays`, Access Mode **Read/Write** |
| WebUI | `http://[IP]:[PORT:8080]/status` |
| Extra Parameters (Advanced) | `--stop-timeout=30` |
| Autostart | Enabled |

Unraid's own web UI uses port 80 by default. Move it (**Settings → Management
Access → HTTP port**, e.g. `8088`), or give the container its own address
(**Network** `Custom: br0`, a fixed IP, no port mappings) and set `PORT` to `80`
with the extra parameter `--sysctl net.ipv4.ip_unprivileged_port_start=80`.

## Environment variables

Configure these directly in the Unraid container editor; no `.env` file is needed.
Choose **Add another Path, Port, Variable, Label or Device → Config Type: Variable**,
enter the **Key** and **Value** from the table, and set **Password Mask: Yes** for
`POSTGRES_PASSWORD`. Optional variables already have defaults in the image.

| Variable (Key) | Required | Value |
|---|---|---|
| `POSTGRES_PASSWORD` | yes | Generate a password in the Unraid terminal with `openssl rand -hex 32` and paste the output. Keep it across container updates. |
| `POSTGRES_DB` | no | Database name. Default: `recharged_wfc`. |
| `POSTGRES_USER` | no | Database user. Default: `recharged_wfc`. |
| `POSTGRES_HOST` | no | The name or address of a database container, e.g. `recharged-wfc-db`, for [several servers on one database](#several-servers-on-one-database). The container then starts no PostgreSQL of its own and needs no **Path (SQL data)**. Unset: the bundled PostgreSQL. |
| `POSTGRES_PORT` | no | The database's port. Default: `5432`. |
| `PGDATA` | no | SQL data directory inside the container. Default: `/var/lib/postgresql/18/docker`, beneath the mapped `/var/lib/postgresql` path. Leave unset to use this default. |
| `PORT` | no | HTTP port inside the container (NAS, gamestats2, `/status`, `/admin`). Default: `8080`; the Host Port mapping makes it 80. |
| `GPCM_PORT` | no | GPCM port inside the container. Default: `29900`. |
| `MASTER_PORT` | no | UDP port of the master server inside the container. Default: `27900`. |
| `SERVER_BROWSER_PORT` | no | TCP port of the server browser inside the container. Default: `28910`. |
| `NATNEG_PORT` | no | UDP port of NAT negotiation inside the container. Default: `27901`. |
| `NATNEG_RELAY_ADDRESS` | for the relay | The IPv4 address the players' games reach this server at, as in their `online.server` (a host name works too), e.g. `203.0.113.10`. It switches on the relay for games that cannot reach each other; see [NAT relay](#nat-relay). Unset, there is no relay. |
| `NATNEG_RELAY` | no | Which matches the relay carries: `auto` (default) only those whose games cannot reach each other, `always` every match (to try it out), `off` none. |
| `NATNEG_RELAY_MAX` | no | Relayed matches at once, at most. Default: `16`. Further matches try without the relay. |
| `NATNEG_RELAY_PORTS` | no | A UDP port of its own for each relayed pair, e.g. `27910-27925` (ranges and single ports, comma-separated), so a game of three or four computers can be relayed to each of the others; at most one relayed pair per port. Map the same ports on the host and forward them on the router; see [NAT relay](#nat-relay). Unset: every relayed pair shares UDP 27901. |
| `PUBLIC_URL` | for `/admin` and profiles | The HTTPS address browsers use for this server, without a path, e.g. `https://wfc.example.com`. See [Admin dashboard](#admin-dashboard). |
| `GOOGLE_CLIENT_ID` | for `/admin` | Client ID of the Google OAuth client. |
| `GOOGLE_CLIENT_SECRET` | for `/admin` | Client secret of the Google OAuth client. Set **Password Mask: Yes**. |
| `ADMIN_GOOGLE_EMAILS` | for `/admin` | Google addresses allowed in, comma-separated, e.g. `you@gmail.com, teammate@gmail.com`. |
| `OWNER_GOOGLE_EMAILS` | no | Owners, above admins: Google addresses, comma-separated, e.g. `you@gmail.com`. They sign in too, and only they see **Settings**, **Maintenance** and **API keys**. Unset, no one does. |
| `ADMIN_DIAGNOSTICS_TOKEN` | no | A secret of at least 32 characters without spaces. Sent as `Authorization: Bearer <token>`, it reads the dashboard's data without a Google sign-in, for diagnosing from a script; see [Diagnosing a set](#diagnosing-a-set). It reads every page but **Settings**, **Maintenance** and **API keys** and changes nothing. Set **Password Mask: Yes**. Unset, there is none. |
| `DISCORD_CLIENT_ID` | for profiles | Client ID of the Discord app players sign in with. See [profiles.md](profiles.md). |
| `DISCORD_CLIENT_SECRET` | for profiles | Its client secret. Set **Password Mask: Yes**. |
| `PROFILES_TEST_SIGN_IN` | no | `true` lets anyone sign in to a profile with a name alone, for tests with two games on one PC. Never on a public server. An owner's switch on **Settings** wins over it. |
| `MARIOSTRIKERS_API_KEY` | no | The key of mariostrikers.gg's Recharged API: players show their rank and title there ([profiles.md](profiles.md#mariostrikersgg)), the menus its ladder, and RANKED results go there once an owner switches them on ([reports.md](reports.md#mariostrikersgg)). Set **Password Mask: Yes**. Unset, they show none. |
| `RANKED_NEEDS_DISCORD` | no | With Discord sign-in, RANKED outside a set meets only players who signed in with Discord ([profiles.md](profiles.md#ranked-needs-discord)). `false` lets everyone meet in RANKED, Wii and Dolphin players and Mii-only Recharged players too. Default: `true`. |
| `RANKED_TICKET_KEY` | no | The seed of the key that signs RANKED tickets, by which a RANKED draft trusts each player's ELO ([profiles.md](profiles.md#ranked-tickets)): 64 hexadecimal digits, e.g. from `openssl rand -hex 32`. Keep it secret; the log says its public key at start. Default: a key the server makes once and keeps in the database. |
| `RANKED_QUEUE_WEBHOOK` | no | A Discord channel's webhook (**Server Settings → Integrations → Webhooks**, *Copy Webhook URL*): the channel hears when someone starts waiting in the RANKED queue and nobody else waits, at most once in 15 minutes, never who ([profiles.md](profiles.md#ranked-queue)). Set **Password Mask: Yes**. Unset, no posts. |
| `MARIOSTRIKERS_URL` | no | Another address of mariostrikers.gg, e.g. a test server's. Default: `https://mariostrikers.gg`. |
| `GEOIP_COUNTRY_DB` | no | The country database for players' flags ([profiles.md](profiles.md#countries)). Default: the one the image carries, DB-IP's free country database of the month it was built (CC BY 4.0, [db-ip.com](https://db-ip.com)). Unreadable, players have no flags. |
| `SERVER_LABEL` | no | A short name such as `DEV` for a test server: `/admin` and the sign-in pages show it in their header and tab title, with an orange tab icon, so they are not mistaken for the live server's. At most 16 letters, digits, spaces, `-`, `_` or `.`. Unset, no label. |
| `LOG_DIR` | no | Log folder inside the container. Default: `/var/log/recharged-wfc-srv`, the mapped **Path (logs)**. Leave unset to use this default. |
| `LOG_RETENTION_DAYS` | no | Days of log files to keep. Default: `14`. |
| `REPLAYS` | no | Which online games' replays the server keeps: `all` (every game, for tests), `ranked` (every ranked game) or `top` (ranked games with a player in the first `REPLAY_TOP` places of the season's board, this season or the last). See [Replays](#replays). Unset or `off`: none. |
| `REPLAY_TOP` | no | The places `top` counts, 1 to 1000. Default: `10`. |
| `REPLAY_DIR` | no | Replay folder inside the container. Default: `/var/lib/recharged-wfc-srv/replays`, the mapped **Path (Replays)**. Leave unset to use this default. |
| `MAINTENANCE_AT` | no | When the [daily maintenance](#daily-maintenance) runs, `HH:MM`. Default: `09:00`. `off`: only when an owner starts it. |
| `MAINTENANCE_TIME_ZONE` | no | The time zone of `MAINTENANCE_AT`, as PostgreSQL names it (e.g. `Europe/Zurich`, `UTC`). Default: `Europe/Zurich`. An unknown one stops the server at the start. |
| `RUST_LOG` | no | Which messages to log. Default: `info`. `info,tower_http=debug` adds one line per HTTP request. |

With the mapping above, the **SQL data lives on your Unraid server at**
`/mnt/user/appdata/recharged-wfc-srv/postgres/18/docker`.
To store it elsewhere on the server, choose another **Host Path** for
**Path (SQL data)**. Keep this mapping when updating or replacing the container
so the database persists. `PGDATA` refers to a path inside the container;
keep it at its default for this setup.

`POSTGRES_DB`, `POSTGRES_USER`, and `POSTGRES_PASSWORD` initialize an empty data
folder; changing them later does not update an existing database or its credentials.

PostgreSQL must never run in two containers on the same data folder: stop a
database container before giving its folder back to the server container, and
the other way round.

Click **Apply**. The container starts PostgreSQL on internal `127.0.0.1:5432`, then
the server. Open `http://<unraid-ip>/status` to check the running revision. The
container health check checks both.

## Logs

The server writes one log file per day (UTC) to **Path (logs)**, e.g.
`/mnt/user/appdata/recharged-wfc-srv/logs/recharged-wfc-srv.2026-10-23.log`,
and deletes the oldest once there are more than `LOG_RETENTION_DAYS`. The files
survive container updates. Admins can also read them, and download a whole day,
on the dashboard's **Logs** page (`/admin/logs`), without access to the server.
The container log (**Docker → container icon → Logs**) shows the same lines plus
PostgreSQL's, but Docker deletes it whenever Unraid recreates the container,
e.g. on an update.

## Replays

With `REPLAYS` set, the server keeps the replays of online games: `all` of
them while testing, then every `ranked` game, or with `top` only the ranked
games of the top players ([reports.md](reports.md#replays)). Recharged 1.2
games send them after the game when the server asks; older games send none. Each is a file of tens of KB in **Path
(Replays)**, by year and month, e.g.
`/mnt/user/appdata/recharged-wfc-srv/replays/2026/11/1234-1.msc`, kept for
good. Map the path: without it the files live inside the container, and Docker
deletes them whenever Unraid recreates it, e.g. on an update. The server's log
says at the start where it keeps them, or why not (`Replays off: ...`).

The server also reads each kept replay's game stats (what every character did:
shots, goals, passes, hits, items...) and its moments (each goal, shot, item,
hit, steal and foul: when, by whom and where) into the database, for the
dashboard's **Stats** page and its CSVs ([stats.md](stats.md)). They come only from kept
replays: with `REPLAYS` off, or set to `top`, few games or none get stats.

The games of those series also stream to the server as they are played: the
dashboard's **Matches** page then has a **Watch** button, whose file a Recharged
set to this server opens to watch the match live ([reports.md](reports.md#live-streams)).
The streams stay in memory only.

## Daily maintenance

Once a day at `MAINTENANCE_AT` (09:00 in Zurich unless set), when few play,
the server tidies its data:

- it joins the matches one series opened twice
  ([reports.md](reports.md#pairing)), as it does at the start;
- it deletes the expired sign-ins of the launcher's profiles;
- it deletes the replay files in **Path (Replays)** that no replay row lists
  any more (a deleted player's games, a file a stopped server left half
  written), once they are a day old, and counts the listed files that are
  missing;
- it has PostgreSQL vacuum and analyze every table, which frees the room of
  deleted and updated rows for new ones and keeps the planner's statistics
  fresh (PostgreSQL's autovacuum does both too, at its own times).

The dashboard's **Maintenance** page shows when it runs next and what its runs of
the last 90 days did, with the database's size after each. An owner's **Run
now** there starts a run at once (also with `MAINTENANCE_AT` off); it goes on
in the background and does not stand in for the next day's. Several servers on
one database run it once: the first takes it, and a daily run in the last 12
hours stops the others. It never deletes matches, games, stats or replays that
rows still list.

## Connecting the game

The port (Recharged's `online` branch) sends every Nintendo WFC name to one
IPv4 address. Set it in the game's `recharged.ini`:

```ini
[online]
server = 192.168.1.42
```

That address must reach the container on TCP 80, TCP 29900, UDP 27900, TCP
28910 and UDP 27901; for players outside your network, forward those five ports
on the router (and the relay's pair ports, with `NATNEG_RELAY_PORTS`), or run the
container on a server with its own public address.
The traffic is plain HTTP and GameSpy's own protocols, so it cannot go through a
Cloudflare Tunnel. On its first login the game registers the console and keeps
the userid in `data/shared2/DWC_AUTHDATA`.

## Players online

`GET /api/v1/online`, on TCP 80 like the game's own requests, needs no
session and tells how many players are online now, for the launcher and the
game to show:

```json
{"wfc": 12, "playing": 4, "recharged": 3}
```

- `wfc`: logged in to Nintendo WFC on this server, from any game: Recharged,
  a Wii or Dolphin. A game logs in when it goes online, not when it starts.
- `playing`: of them, in an online match (DWC's status 2).
- `recharged`: Recharged open, on any server of the database: a launcher or
  game that signed in to a profile (Recharged 1.2) asked in the last minute.
  Recharged 1.1 never counts here.

These are the numbers of the Monitoring page's chart, of this second rather
than the last minute. `wfc` and `playing` count this server's players only,
the ones who can meet there ([Several servers on one database](#several-servers-on-one-database)).
The server counts at most once in 10 seconds and answers that count until then
(`Cache-Control: public, max-age=10`), however often it is asked.

## NAT relay

Two games normally reach each other directly: NAT negotiation tells each the
other's public address. Some internet connections give a game a new public
port for every address it sends to, carrier-grade NAT (one public address
shared by many customers) above all. The other game's packets then never
arrive, and the game stops with error 86070 ("Disconnected from network during
data transmission"), whoever hosts.

With `NATNEG_RELAY_ADDRESS` set, NAT negotiation gives such a pair this
server's address instead, and the server passes every packet of their match on
to the other game. It takes a pair when one game's router gives it a new port
per address (its heartbeats and its negotiation come from different ports), or
when the same two public addresses failed without it in the last 24 hours, so
the second try works. The server keeps those pairs across restarts
(`relay_failures`, from 1.3.41). It needs no other port: the games send to UDP
27901, which they already reach. Set the address the games use, exactly: the
relay only recognises a game by the address its packets to that IP come from.

On UDP 27901 a game can be relayed to one other game at a time: two relayed
games would be the same address to it. Two players meet that way, but in a
match of three or four computers (2v2 parties) a game that needs the relay
needs it to each of the others, and a second relayed pair ends the first. With
`NATNEG_RELAY_PORTS` (e.g. `27910-27925`) each relayed pair gets a port of its
own from that range instead, named in its CONNECTs, and the port tells the
relay the pair. Map the range on the host with the same numbers inside the
container (Unraid: **Relay ports** above; Compose publishes `27910-27925`, or
`NATNEG_RELAY_PORTS_PUBLISHED`) and forward it on the router. It carries at
most one relayed pair per port, and `NATNEG_RELAY_MAX` at most.

In such a match every pair must connect, six for four computers, and one that
fails ends it for all. So from 1.3.41 the relay takes a third kind of pair
there, with `NATNEG_RELAY_PORTS`: one with a player who failed without it with
three or more others (public addresses) in the last 24 hours. Only that
player's pairs: the others in the match play directly, and that player does
too in a match of two, until the two fail.

A relayed match costs the server its traffic twice, in and out, and the players
the way through the server, which adds to their lag. The log has one line per
negotiation (`connect`, with each game's `nat` and the `relay` decision) and
one per relayed match when it ends (`relay ended`, with its `packets` and
`kib`); the dashboard's **Matchmaking** shows "through the relay".

The server also keeps each relayed match 30 days (`relay_sessions`): why the
relay took it, the two games' addresses and the profiles that played there
(the master server's session at the game's socket, else the only GPCM login
from its IP), how long it ran and its traffic. **Matches** marks the matches
it carried (Connection "Relayed"), a match's page shows them under
**Connection**, and a player's page lists its relayed matches under **Relay**,
each with the match it reported.

## Admin dashboard

`/admin` shows the server to admins who sign in with Google: an **Overview**,
then **Players**, **Matchmaking**, **Matches**, **Leaderboards**, **Stats** and
**Competitive** under Game, and **Monitoring**, **Streams**, **Database** and
**Logs** under System, each at its own address (e.g.
`/admin/database`), refreshed every 5 seconds. **Matches** lists the series
Recharged builds report ([reports.md](reports.md)), in progress first, with
the games won and under them each game's goals, and the goals of the game
being played ([live score](reports.md#live-score)); a match
opens its own page (e.g. `/admin/matches/12`) with both players, whether the
[NAT relay](#nat-relay) carried their games, each game as both sides saw it,
and the reports as they came. **Matchmaking** lists each game's
master-server session and what it does in matchmaking, then the RANKED queue
([profiles.md](profiles.md#ranked-queue), from 1.3.44): who waits, since when
and from where, their offer with its opponent, what keeps a player from an
offer now and whom from, and what their Recharged does; its players reach the
sessions only once an offer sends their games to RANKED. Its recent activity
holds the latest searches, match commands and NAT negotiations, and the
queue's joins, offers, answers and ends of the last day. **Players** lists the profiles online first:
logged in to WFC, then those whose Recharged player has the launcher or game
open without that login (**In the launcher**, **In the game**, **In a match**:
a heartbeat in the last minute), each on the Mii that player plays with (one
of the game their Recharged says it plays, else the one that logged in last).
A login in a match says whom with: **In a RANKED match**, **In a friend
match** (the game's own friend rooms, or a Recharged challenge or rematch),
**In a random match** (a search's set) or **In a tournament set**; a set's
games meet through the game's RANKED search but play unranked, and while they
look for each other the login is **Finding its set opponent** (from server
1.3.24; before, a set's games showed as RANKED). Its **In Recharged** tile counts every player with Recharged open, on WFC or
not, as Monitoring does. A profile on **Players** opens
its own page too (e.g. `/admin/players/1000000000`): its friend code and
console, its release and the Recharged build and system its game reported
last, whether the relay carries it now, its record in the reported matches by
mode (series and games won, lost and drawn, goals, captains), its standing on
the leaderboards, its matches and the ones the relay carried. For diagnosing,
**Connection now** shows where its WFC login came from (GPCM and NAS), its
DWC status, login id and game id, whether a set or a RANKED queue offer
keeps it, and each
master-server session of its game with the network version (`AP`: the disc's
region and build, or the Recharged protocol), mode, region group, points and
every heartbeat field; **Client** the builds and systems it reported and what
its Recharged launcher said last; **Matchmaking** its latest searches (with
why they left other games out), match commands and NAT negotiations;
**Client errors** the codes its game sent, and **Refused reports** its
reports the server did not take. The search box of **Players** finds profiles by any part of their
Mii, Recharged player, profile number, friend code, console or address
("laso" finds RAULASO, "0868" a friend code), beyond the 200 the list shows;
the one of **Leaderboards** finds a Mii, player, profile or friend code on
every board, with its rank. **Stats** sums the game stats of any span of days
(captains, sidekicks, stadiums, games won to 0 and the biggest win, by day,
week, month or season), compares the ranked and friends sets played, and
downloads them, and the games' moments, as CSV ([stats.md](stats.md#the-stats-page)); it refreshes every minute. **Monitoring** starts with the last 48 hours as a timeline that moves
with the clock: the players online (logged in to WFC, and of them with
Recharged open; the server counts them every minute and keeps 30 days) and
the spectators of the live streams, the
matches in progress, and below them what went wrong in each half hour, with a
key to its error codes and a table of the same numbers. Its by-day table
shows each day's most players online. Then it shows how online matches
go wrong over the last 14 days: games out of sync and lost connections by day, build and stadium, games
that left WFC in the middle of a match, the error codes players saw, the
desync dossiers with where each game's two first differ
([reports.md](reports.md#desync-dossiers)), to save for `addr2line`, and the
reports the server refused ([reports.md](reports.md#diagnostics)).
**Streams** (with `REPLAYS`) shows the live streams and replays the server
sends: the seats held, the streams watched and by how many, what the server
uploads (at the live edge, to spectators who catch up, of replays), the last 15
minutes and the last 48 hours. There owners limit how many spectators of the
launcher's Live page watch one game, all games together and from one address,
and how fast spectators who catch up and replays may upload
([reports.md](reports.md#streams)), so the streams leave upload for the
matches; the limits hold at once and stay across restarts, and an empty field
is no limit. **Stop every live stream** ends every stream being watched at
once and turns spectators away until an owner lets them go on, across
restarts: for an emergency, when the matches need the upload. Other admins see
the page but change nothing.
Only the Google accounts in `ADMIN_GOOGLE_EMAILS` or `OWNER_GOOGLE_EMAILS` get
in. Owners also see three pages of their own, under **Owners**.

**Settings** (`/admin/settings`) holds what takes effect at once and can be
turned back, each kept across restarts and updates. **Launcher message** posts
a short Markdown message, such as a restart tonight at 22:00, that launchers
show on their Play page ([profiles.md](profiles.md#launcher-message)), until
the time in **Show until** (in your browser's time zone) or until you remove
it; a new post replaces it. **Texture pack** sets the HD texture pack that
launchers offer to download from its author's own link
([profiles.md](profiles.md#texture-pack)). **Test sign-in** switches
sign-in with a name alone on or off ([profiles.md](profiles.md)) and wins over
`PROFILES_TEST_SIGN_IN`. **RANKED by skill** switches on (and off again)
matching RANKED players by their ELO
([profiles.md](profiles.md#ranked-by-skill)). The message, the texture pack
and the two switches need profiles.
**mariostrikers.gg reports** switches RANKED results to mariostrikers.gg on or
off, for the matches that end from then on, and shows the latest reports and
how the site answered ([reports.md](reports.md#mariostrikersgg)): every report
counts in the site's ratings, so switch it on on the public server only. It
needs `MARIOSTRIKERS_API_KEY`.

**Maintenance** (`/admin/maintenance`) shows the
[daily maintenance](#daily-maintenance), with **Run now**, and operations that
cannot be undone: **Wipe all leaderboards** deletes every board's scores and the
final standings of past seasons. It asks twice: the button shows what would go,
then the wipe runs only once you type `wipe all leaderboards` within 5 minutes.
A game that is online keeps its totals until it logs in again and puts them
back after its next match, so wipe when no one is online.

**API keys** (`/admin/keys`) makes the keys of the server's
[public API](public-api.md): a key for someone outside, with the actions it may
take (so far, downloading the replays of ranked games of the last 7 days), shown
once; the page lists every address each key came from, and revokes it for good.

Without the four `/admin` variables, the server runs as before and `/admin`
answers 404. With only some of them, the container stops at start and its log
names the missing ones.

Google signs in only on an HTTPS address (plain HTTP works only for
`localhost`), so `/admin` needs a public hostname. In Cloudflare Zero Trust,
open your tunnel → **Public Hostname** → **Add**: for example subdomain `wfc`,
Service Type `HTTP`, URL `<unraid-ip>:80` (the HTTP Host Port). Then sign in at
`https://wfc.example.com/admin`, never at `http://<unraid-ip>/admin`. The tunnel
carries the dashboard and the [public API](public-api.md); the game still
needs the five ports above.

1. In [Google Cloud Console → Credentials](https://console.cloud.google.com/apis/credentials),
   **Create credentials → OAuth client ID**, type **Web application**. Under
   **Authorized redirect URIs** add exactly `<PUBLIC_URL>/admin/callback`, e.g.
   `https://wfc.example.com/admin/callback`. Adding the URI to an OAuth client
   you already have works too, but Google then shows that client's app name
   when you sign in.
2. On the **OAuth consent screen**, user type **External** in **Testing** is
   enough: add every admin as a **test user**. The scopes are only `openid`,
   `email` and `profile`.
3. Add the four variables `PUBLIC_URL`, `GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET`
   and `ADMIN_GOOGLE_EMAILS` (see [Environment variables](#environment-variables)),
   and `OWNER_GOOGLE_EMAILS` with your own address for the owners' pages, and click
   **Apply**. The log shows `Admin dashboard at https://wfc.example.com/admin`.

Sessions last 12 hours and live in the server's memory: restarting or updating
the container signs everyone out. To remove an admin, edit `ADMIN_GOOGLE_EMAILS`
and **Apply**. Turn on 2-step verification for the admin Google accounts, because
they are the only key to `/admin`.

### Diagnosing a set

`GET /admin/api/sets/<id>` shows a competitive set (docs/profiles.md) as the
server sees it right now: the set's state and times, how the server keeps its
games for RANKED (each side's ready game, its partner's in a set of parties,
and a game another game of the same player replaced), each player's last
heartbeat, Ready to play! and game call (the partners after the leaders, each
with `partner_of`, their leader), their WFC profiles with their logins and
master-server sessions (searching, listed, last heartbeat), the reports, and
the matchmaking events of those profiles since the set began: searches and
how many games they found, match commands and whether they reached the other
game, NAT negotiations and whether the relay carried them. The server keeps
the last 1000 events.

### Diagnosing matchmaking

When two players search RANKED at the same time and never meet,
`GET /admin/api/matchmaking/profiles/<pid>?with=<pid>` shows both WFC
profiles as the server sees them right now: the WFC login with its DWC status
and since when, every master-server session of the profile's games with all
its heartbeat fields and its network version (`AP`, decoded: `original` with
the disc's region and build, or `recharged` with the port's protocol), and
whether a set or a RANKED queue offer keeps it (`set`, `queue_offer`).
`searches` then takes each one's latest ranked search
and says whether it lists the other's game now (`lists`), and if not, why:
the part of the filter the other's session fails, with its value (such as
`AP = 1380122625 (AP is 467902516)`: two versions that never meet), a set
that keeps one of the games, or no session at all (the other game's
heartbeats don't arrive). `events` holds the two profiles' latest
matchmaking events. Without `with`, it shows one profile.

A player in the RANKED queue is in no matchmaking until an offer sends their
game to RANKED. `GET /admin/api/matchmaking` has `queue`: `entries`, everyone
in it now, the longest waiting first, with `state` and `notice` (as
`ranked_queue` in [profiles.md](profiles.md#ranked-queue)), `elo` (with
RANKED by skill on, their ELO, if the server knows it), `held` (why
nobody is put together with them now: `quiet`, their Recharged unheard for a
minute; `match`; `online`, in the game's own online matchmaking or match; or
`challenged`), `apart` (the waiting players they are not put together with:
`blocked`; `failed` for `secs` after an offer of theirs fell through; or
`skill` for `secs`, their ELOs `gap` apart, until a window takes it in) and
`offer` (the opponent, both answers, the seconds left, and whether each game
reached the RANKED search and met), and `events`, the last day's joins,
offers, answers and ends, the latest first.

Each search event (here and on the **Matchmaking** page) also keeps the
profiles it found and, for every other game in a ranked search it left out,
the latest reason (`found_profiles`, `missed`). The server browser's `list`
line in the log has the same, so a search still explains itself after a
restart.

`GET /admin/api/leaderboards?top=1000` reads the whole RANKED boards (each
Recharged player's WFC profiles one row, with their `profile_ids`; `top`
defaults to 10), and `?q=<name>` every row of a player.

With `ADMIN_DIAGNOSTICS_TOKEN` set, a script reads these (and the other pages'
`/admin/api/…` data) without signing in:

```sh
curl -H "Authorization: Bearer $TOKEN" https://wfc.example.com/admin/api/sets/22
```

Every request with a bearer token goes to the log with its path. To take the
token away, change or remove the variable and **Apply**.

## Updates and restarts

Enable **CA Auto Update Applications** for this container to deploy new `stable`
images automatically. Every release is also tagged `v<version>` and
`sha-<full-commit>`; for a rollback, use an earlier one as the repository tag.

To try a release before it is merged, run a second container with the
repository `ghcr.io/previouslevelgames/recharged-wfc-srv:test`, which follows
the newest release pull request ([how releases work](development.md#releases)).
Give a test container its own **Path (SQL data)** and **Host Port**: the server
applies its database migrations on start, so a test build would upgrade the
release container's database.

With a [database container](#several-servers-on-one-database), give a test
server a database container of its own.

### While players are in a match

From 1.3.36 a match outlives an update or a restart, as long as the server is
back quickly. Pull the new image first, e.g. with a second container that uses
the same repository, so that the update only swaps the containers.

- Two games connected to each other play on: the match itself does not need the
  server. A relayed match ([NAT relay](#nat-relay)) pauses until the server is
  back, and both games give up after about 20 seconds without it. The server
  goes on relaying it with the same `NATNEG_RELAY_ADDRESS` and
  `NATNEG_RELAY_PORTS`; a match whose port is gone ends.
- Games with a Recharged from 1.2.9 on keep quiet about the lost connection and
  come back to their WFC login ([login.md](login.md#coming-back)). Older
  versions, Wiis and Dolphin show their error and leave the match, as before.
- Their reports and replays count from the first second on, before the games
  are back; a set goes on with its next game. Live streams start again.
- A game that is not back three minutes after the start is logged out, and the
  match notes it as left. Once both games left a match, it is settled 5 minutes
  later ([reports.md](reports.md#when-a-match-is-over)).

What ends with the server: sign-ins to `/admin`, parties and their invites,
searches and friend rooms (the games start them again), and uploads under way
(the games send them again).

On a stop the server takes at most 4 seconds to store what the next start
needs. Docker's 10 seconds are enough; do not shorten them (`--stop-timeout`).
A server that was killed instead is taken over too: at once by a container
with the same host name, otherwise after half a minute, in which its games'
reports are refused.

Make the [GHCR package public](https://github.com/orgs/previouslevelgames/packages/container/recharged-wfc-srv/settings)
for pulls without credentials, or run `docker login ghcr.io` on Unraid.

## Several servers on one database

PostgreSQL can run in a container of its own, which several server containers
share: they keep one set of players, profiles, scores and matches. A server
container with `POSTGRES_HOST` uses the database there and starts no
PostgreSQL of its own.

Each server keeps who is online in its own memory: players see each other
online, as friends and in matchmaking, only on the same server. A game's NAS
login and its GPCM connection must reach the same server too. `/admin` shows
the players, matchmaking and activity of the server you are signed in to, and
its players online right now; **Monitoring**'s timeline adds up every server's
count of each minute. Until the servers share the rest, send all of the game's
traffic to one of them.

### The network

The servers reach the database container by its name on a Docker network of
their own. Create it once in the Unraid terminal:

```bash
docker network create recharged-wfc
```

Unraid keeps networks made this way across restarts with **Settings → Docker →
Preserve user defined networks: Yes** (Advanced View, with Docker stopped), and
lists it under **Network** as `Custom: recharged-wfc`. A server inside another
container's network, such as a VPN container's, reaches the database when that
container is on `recharged-wfc`.

### The database container

In **Docker → Add Container** (Advanced View):

| Setting | Value |
|---|---|
| Name | `recharged-wfc-db` |
| Repository | `postgres:18-bookworm`. Keep `-bookworm`: the server image is built on it, so a database the bundled PostgreSQL made keeps its collations. |
| Network | `Custom: recharged-wfc` |
| Path (SQL data) | Config Type **Path**: Container Path `/var/lib/postgresql`, Host Path `/mnt/user/appdata/recharged-wfc-srv/postgres`, Access Mode **Read/Write**: the server's **Path (SQL data)** so far, which keeps its data. |
| Variables | `POSTGRES_PASSWORD` (**Password Mask: Yes**), `POSTGRES_USER` and `POSTGRES_DB`, as on the servers. They initialize an empty folder only. |
| Extra Parameters (Advanced) | `--stop-timeout=30` |
| Autostart | Enabled |

It needs no **Port**: only the servers reach it, over the network. Keep it
above the servers in the Docker tab, so it starts first; a server waits for the
database anyway and logs `Waiting for PostgreSQL` until it answers.

On a folder that holds a database, its log says `Skipping initialization`. If
it initializes a new database instead, stop it: **Host Path** does not point at
the old data.

### The server containers

Set them up as in [Unraid setup](#unraid-setup), with these differences:

- **Network** `Custom: recharged-wfc`.
- The variable `POSTGRES_HOST` = `recharged-wfc-db`, and the same
  `POSTGRES_PASSWORD`, `POSTGRES_USER` and `POSTGRES_DB` as the database.
- No **Path (SQL data)**. Without it, a server whose `POSTGRES_HOST` goes
  missing starts an empty database of its own instead of opening the shared
  folder a second time.
- Each server its own **Path (logs)**, e.g. `.../recharged-wfc-srv/logs-2`:
  two servers would write the same daily file.
- The same **Path (Replays)** on every server: a game's replay is kept once,
  whichever server takes it.
- Each server its own **Host Ports**, or its own address: the game's ports are
  fixed.

### Switching an existing container

1. Stop `recharged-wfc-srv`, and copy its data folder while it is stopped,
   e.g. `cp -a /mnt/user/appdata/recharged-wfc-srv/postgres /mnt/user/appdata/recharged-wfc-srv/postgres.bak`.
2. Create the network and the database container as above, on the same
   **Host Path**, and start it. Check its log for `Skipping initialization`.
3. Edit `recharged-wfc-srv`: add `POSTGRES_HOST`, remove **Path (SQL data)**,
   and move it to the network. **Apply**.

To go back, stop the server and the database container, give the server its
**Path (SQL data)** again and remove `POSTGRES_HOST`.

### Updates

The first server to start on a new version updates the database, while the
others wait for it. Update every server to the same version together: a server
older than the database refuses to start (`migration … was previously applied
but is missing`). CA Auto Update on every server container does this.

The games logged in to a server come back to the same one, as its address is
the one they know; their logins are in the database, so any of the servers
would take them ([Updates and restarts](#updates-and-restarts)).

## Docker Compose

```bash
cp .env.example .env
# Set POSTGRES_PASSWORD and POSTGRES_DATA_DIR in .env, and the /admin variables
# to enable the admin dashboard.
docker compose pull
docker compose up -d --no-build --wait
```

Compose runs PostgreSQL in a container of its own, `db`, and the server as
`server`. `POSTGRES_DATA_DIR`, `LOG_DATA_DIR` and `REPLAY_DATA_DIR` set the
**host** folders for the SQL data, the logs and the replays, and `HTTP_PORT` sets the host HTTP port (default 80,
which the game needs); GPCM, the master server, the server browser and NAT
negotiation use 29900, 27900/udp, 28910 and 27901/udp. In Unraid, use the
**Path** and **Port** mappings above. Repeat the last two commands to update.
To build locally instead, run `./scripts/build.sh` before
`docker compose up -d --no-build --wait`.

The Compose file before this one ran the database inside the server container.
Coming from it, run `docker compose down` once before the first `up`; the
database container then opens the same `POSTGRES_DATA_DIR`.

`COMPOSE_PROFILES=second-server` adds `server-2` on the same database, with its
own log folder `SERVER_2_LOG_DATA_DIR` and the host ports `SERVER_2_HTTP_PORT`
(8081), `SERVER_2_GPCM_PORT` (39900), `SERVER_2_MASTER_PORT` (37900/udp),
`SERVER_2_SERVER_BROWSER_PORT` (38910) and `SERVER_2_NATNEG_PORT` (37901/udp).
`SERVER_2_LABEL` labels its pages, and `SERVER_2_PUBLIC_URL` gives it its own
`PUBLIC_URL`. See [Several servers on one database](#several-servers-on-one-database)
for what the servers share.
