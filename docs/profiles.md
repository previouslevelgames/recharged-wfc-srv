# Profiles: players who sign in from the launcher

Recharged's launcher signs players in to a **Recharged profile** for
competitive play. A profile is a player, not a console: it is made the first
time someone signs in with Discord, or plays with a Mii instead (see "Playing
without Discord"), and it is no part of WFC. The game's own
logins stay NAS and GPCM's ([login.md](login.md)). Signed in, a player
challenges another to a set by a rule set the server's admins keep; both press
**Ready to play!**, their launchers start the games, the port proves which
friend code its game plays as, the two games find only each other in RANKED,
and both report the result.

The service is off unless it is configured, and the routes below then answer
404.

| Variable | Value |
|---|---|
| `PUBLIC_URL` | The address launchers and browsers use, without a path, e.g. `https://wfc.example.com`, shared with `/admin`. Plain `http://` works only on a local network, for a test server. |
| `DISCORD_CLIENT_ID` | The Discord app's client ID (Discord Developer Portal → the app → **OAuth2**). |
| `DISCORD_CLIENT_SECRET` | Its client secret, from the same page. Set **Password Mask: Yes**. |
| `PROFILES_TEST_SIGN_IN` | `true` lets anyone sign in with a name alone, so a second game on one PC has a player of its own. **Only on a local or test server.** An owner can switch it on or off on the admin dashboard's **Settings** page instead; that switch wins from then on. |

Discord, test sign-in, or both turn the service on, and then `PUBLIC_URL` is
needed too. Playing with a Mii needs no setting of its own: it works on every
server with the service on. In the Discord app, add the redirect
`<PUBLIC_URL>/sign-in/discord/callback` under **OAuth2 → Redirects**, e.g.
`https://wfc.example.com/sign-in/discord/callback`, or
`http://127.0.0.1:8080/sign-in/discord/callback` for a server on your own
computer. The sign-in asks for `identify` (the Discord user's id, username,
display name and avatar) and for the Discord Social SDK's
`openid sdk.social_layer_presence`, for the launcher's Discord friends (see
"Discord friends"), so the Discord app needs the Social SDK switched on in
the Developer Portal.

## Signing in

The launcher never sees a password and needs no local web server: it opens a
page in the browser and asks the server until the sign-in ends.

1. `POST /api/v1/sign-in` starts a sign-in:

   ```json
   {"id": "<43 letters and digits>", "code": "ABCD-EFGH",
    "url": "https://wfc.example.com/sign-in?id=<id>",
    "expires_in": 600, "poll_interval": 2, "link": false}
   ```

   The launcher shows the code and opens `url`; a Steam Deck can show it as a
   QR code instead. 503 when too many sign-ins are waiting (1000). `link` is
   `true` for a sign-in that connects Discord to a Mii player (see "Playing
   without Discord").
2. The page shows the same code, so that someone who got a sign-in link from
   somebody else can tell that it isn't theirs, and **Continue with
   Discord**: `/sign-in/discord` sends the browser to Discord (authorization
   code with PKCE, `state` names the sign-in). On a test server the page also
   takes a test name.
3. Discord returns to `/sign-in/discord/callback`. The server trades the code
   for the user, finds the player by its Discord id or makes one, opens a
   session, and the page says the player is signed in. A refusal (e.g.
   **Cancel** on Discord's page) ends the sign-in with the reason.
4. `GET /api/v1/sign-in/<id>`, every `poll_interval` seconds, answers
   `{"status": "waiting"}` until the sign-in ends, then once:

   ```json
   {"status": "signed_in", "token": "<43 characters>",
    "player": {"id": 7, "name": "Nelly", "avatar_url": "https://cdn.discordapp.com/…",
               "discord": "nelly", "test": false},
    "discord": {"access_token": "…", "refresh_token": "…", "expires_in": 604800,
                "scope": "identify openid sdk.social_layer_presence"}}
   ```

   or `{"status": "refused", "message": "Sign-in was cancelled."}`, or for
   a link that can't be made a 409 (see "Playing without Discord"). After
   that, or 10 minutes after it began, it is 404. `discord` comes with a
   Discord sign-in that Discord granted the SDK's scopes: Discord's tokens for
   the launcher's Discord friends, kept in memory with the sign-in until this
   answer and not after.

Sign-ins wait in the server's memory; a restart drops them, and the launcher
starts again.

### Playing without Discord

Discord is not needed to play: the launcher's **Play with a Mii** makes a
player without an account, under a name of its own.

`POST /api/v1/sign-in/mii` with `{"name": "Nelly"}` makes the player and
signs in at once, answering like a sign-in that ended:
`{"status": "signed_in", "token": "…", "player": {…, "account": "mii",
"friend_code": null}}`. The name is the profile's, which other players see,
as long as a Discord display name may be: 1 to 32 characters (counted as
characters, not bytes), without spaces around it and without control
characters or invisible formatting ones. (The Mii's own name in its record
has 10 at most; the launcher fits it.) A name belongs to one player (see
"Names"): 409 `{"error": "that name is taken: choose another one"}` when
another player has it. 400 for a name that isn't one; 429 `{"error": "too many new players from here: try again in an hour"}`
after 5 new players from one address within an hour (an IPv6 address counts
with its /64). The address is the caller's, or, from a proxy on the server's
own network (loopback, private or link-local, such as a Cloudflare Tunnel's
connector), the one it names in `CF-Connecting-IP`, else last in
`X-Forwarded-For`. The count lives in memory: a restart forgets it.

A Mii player is the same as any other: friends, chat, challenges and sets,
rematches and the leaderboard. Others find it in their lists and challenge or
add it by its player id; a name looks up Discord usernames (and test names)
only.

**What identifies it.** A Mii player has nothing to sign in with until its
game logs in to WFC. Every WFC profile a player's port proves first (`POST
/api/v1/wfc`, see "Friend codes") identifies that player from then on, kept
in `player_identities` as provider `wfc` with the profile id: Discord and test
players' too, and a player with a Mii of each game version has one for each.
A WFC profile identifies one player at most, the first that proved it: a
profile proven later by another player (the same Mii on another computer that
made a new player) is only bound to that one, as any profile is, and still
identifies the first. The player's `friend_code` is the identifying profile
it played with last. (Up to 1.3.0 only a Mii player's first proven profile
identified it; the others were added when 1.3.1 started.)

**Coming back.** `POST /api/v1/sign-in/wfc` with
`{"profile_id": 1000000000, "login_ticket": "<lt>"}` (the proof of `POST
/api/v1/wfc`, sent by the game after its WFC login, without a session)
answers a new session for the player that profile identifies, as a sign-in
that ended, and binds the profile to it again. So a player gets its profile
back on another computer, or after signing out or losing its session, by
logging in to WFC with the same Mii. 403 for a profile not logged in with
that ticket, 404 `{"error": "no Recharged profile signs in with this WFC
profile"}` when it identifies nobody (no player is made). A Mii player that
signs out before its game ever logged in to WFC can't come back.

**From the game save.** `POST /api/v1/sign-in/save` with
`{"user_id": 1234567890123, "gsbrcd": "R4QEabcdefg"}`, without a session, signs
in the same player without starting the game. A Mii's slot in the game's
online save keeps its WFC login id once it logged in: the console's userid and
the slot's player id, which with the game code make `gsbrcd`. That is all the
game's NAS login sends (WFC has no password), so the launcher, reading the
slot, proves as much as the game's login does. The answer is a sign-in that
ended for the player that WFC profile identifies, and the profile is bound to
it again; 404 when the Mii has never been online here or plays for no
profile, 403 for a banned console, 429 after 10 from one address within a
minute. From 1.3.1.

**Importing, signed in.** `POST /api/v1/me/take-over-save` with the same
`{"user_id", "gsbrcd"}` and a session: the launcher imported an old game save
and the player chose to keep the profile one of its Miis plays for. That
profile goes into the one signed in, which then has its name, its face and
its friend code first, and everything of both (as an admin's merge, see "One
player, two profiles"); a Mii that played for nobody becomes the player's,
its friend code first. The Discord account stays the signed-in profile's.
The answer is the player. 404 for a Mii never online here, 409 when the
merge can't be done (two Discord accounts, a set still to play), and the
limits of a sign-in from the save. From 1.3.1.

**Before a new profile.** `POST /api/v1/sign-in/wfc/known` with
`{"profile_ids": [1000000000, 1000000001]}` (at most 32, no session) answers
`{"profiles": [{"profile_id": 1000000000, "sign_in": "game"}]}`: of the WFC
profiles asked about, those that play for a player already, and how that
player signs in again: `game` (the profile identifies it: its WFC login, as
above), otherwise the account of the player it is bound to (`discord`,
`test`). The signed-out launcher asks it for the Miis of its game save, so a
player picking one of them gets their profile back instead of a new one. It
names no player. One address asks it at most 20 times a minute (429 after).

**Connecting Discord.** A Mii player can connect Discord to the same profile,
keeping its friends, chat, sets and WFC profiles: the launcher starts the
sign-in above with the player's session (`Authorization: Bearer <token>` on
`POST /api/v1/sign-in`), whose answer then has `"link": true`. The page says
which profile Discord joins and offers Discord only (no test name). When
Discord returns, the player gets the Discord account and keeps its name; its
picture is Discord's from then on, it signs in with Discord, and the poll answers
`signed_in` with a new session for the same player (the old one goes on). A
player that got another Discord account meanwhile ends the sign-in with 409
`{"error": "Your Recharged profile has a Discord account already"}`, and
nothing changes. A session of any other player, an expired one or none starts
an ordinary sign-in, as before.

**Discord has a profile already** (from 1.3.1; before, 409 and nothing
changed). Discord is how a player takes its profile to any computer, so
connecting it on a fresh install finds the profile it had:

- The profile signed in has played nothing yet (no sets, friends, chats or
  tournaments: one made a moment ago): it goes into the Discord account's
  profile at once, and the poll answers `signed_in` for that one with
  `"welcome_back": true`.
- It has played (one brought from an old game save): the page sends the
  player back to the launcher, and the poll answers `{"status":
  "discord_has_profile", "player": {...}, "takeover": "<token>"}` with the
  Discord account's profile. Nothing changes unless the player keeps the
  profile signed in: `POST /api/v1/sign-in/take-over` with `{"takeover":
  "<token>"}` and that profile's session puts it into the Discord account's
  profile, which then has its name, its face and its friend code first (its
  WFC profiles bound last), and everything of both (as an admin's merge, see
  "One player, two profiles"). The answer is a sign-in that ended, with the
  Discord Social SDK's tokens of the sign-in. 404 for another session's token,
  a used or an expired one (10 minutes), 409 when the merge can't be done now
  (a set still to play). The `wfc` identity stays: the game's login
still signs the player in too.

**Disconnecting Discord.** `DELETE /api/v1/me/discord` takes the Discord
account off the player, who keeps everything else (name, face, friends, sets,
WFC profiles), stays signed in and signs in again by its Miis; the answer is
the player. 409 `{"error": "play online once first: then your Mii signs you in
again without Discord"}` while no WFC profile identifies it yet, and for a
player without Discord. Discord can be connected again as above. From 1.3.1.

### Test sign-in

On a test server, `POST /api/v1/sign-in/test` with `{"name": "Mario"}`
signs in at once and answers like a sign-in that ended. A test name has 1 to
16 letters, digits, `-` or `_`; the same name in other letters is the same
player. 403 while test sign-in is off. The sign-in page shows it in a box of
its own, marked as a test server's, below Discord: a test player has no
Discord account, so no Discord friends, and nobody finds it by Discord name.

## Names

A name belongs to one player, in any letter case ("Nelly" and "NELLY" are
one name), so nobody can pose as another player. The name is the player's
own: a Discord sign-in never changes it. A player made by a Discord (or test)
sign-in gets the first free of the account's display name and username, else
the display name with a number after it ("Nelly 2"), and the sign-in's answer
has `"created": true`, so the launcher can offer to choose another name.

| Route | |
|---|---|
| `GET /api/v1/names?name=<name>` | `{"name": "Nelly", "free": false}`, without a session: whether a player could take the name now (trimmed), as the launcher shows it while it is typed. Only a hint: making or renaming a player takes the name. 400 for a name that isn't one, 429 after 60 asks a minute from one address. |
| `PUT /api/v1/me/name` | `{"name": "<name>"}`: the player is called that from now on, and the answer is the player. 409 `{"error": "that name is taken: choose another one"}` when another player is. The old name is free at once. |

Up to 1.3.0 names needn't be unique; the players that shared one kept it in
the oldest, the later ones got a number after it.

## Sessions

The launcher sends the token as `Authorization: Bearer <token>`; a missing,
expired or closed one is 401 `{"error": "signed out"}`. A session lasts 90
days. The database keeps only the token's SHA-256.

| Route | Answer |
|---|---|
| `GET /api/v1/server` | `{"version", "revision", "sign_in": {"discord": true, "test": false, "mii": true}, "discord_application": "<client id>", "ranked_needs_discord": true}`, without a session: what the launcher can offer (`discord_application` is `null` without Discord sign-in; see "Discord friends"; `mii` from 1.2.3; `ranked_needs_discord`: see "RANKED needs Discord") |
| `GET /api/v1/me` | the player, as in a sign-in, with `wfc` (see "Friend codes") and `discord_id`: the Discord account id (a string; `null` for test and Mii players), from which the launcher makes the player's Mii |
| `POST /api/v1/sign-out` | 204; the session is closed, and the player leaves their party (see "Parties"). A Mii player comes back by its game's WFC login (see "Playing without Discord") |

Every request with a session is also the player's heartbeat, as is a
sign-in: their Recharged (the launcher, or the game it started) is open. A
player without one for 60 seconds has closed it ("Online now", and the sets
it ends, see "Sets").

### Activity

The game's requests say what it is doing in a `Recharged-Activity` header:
`game` outside a match, `match` from a match's loading until it is unloaded
(offline, classic online or a set's). The launcher sends none, and neither do
builds before 1.2.0's games. `players.activity` keeps the value of the last
heartbeat (`NULL` for the launcher); a changed activity is written at once.
The lists show it, and nobody can challenge a player in a match.

In a match, games from Recharged 1.2.0 (test builds since 2026-11-02) also
say its kind in a `Recharged-Match` header: `ranked` and `friends` (online, or friends on a LAN; a Recharged set's match is `friends`, unranked, which Recharged up to 1.2.5 said as `ranked`), `tournament`
(an online tournament), `cpu` (Domination against the computer, or the
computer against itself), `local` (Domination with players on both teams at
one computer), `cup` (Road to the Striker Cup), `challenge` (a Striker
Challenge) or `training` (a Strikers 101 lesson). `players.match_kind`
keeps it with the activity; the lists show it as `match` (`null` outside a
match, for kinds this server doesn't know and from games that don't say).

Games from Recharged 1.2.0 (builds since 2026-11-04) also say which screens
they show in a `Recharged-Screen` header: `starting` (the title screen and
before), `menus` (the main menu, the options, the Hall of Fame and the rest),
`domination` (Domination's captains, sidekicks, stadium and rules), `cup`
(Road to the Striker Cup's Cup Central), `cup_team` (the Cup's captain and
sidekicks), `challenges` (choosing a Striker Challenge), `lessons` (choosing
a Strikers 101 lesson), `results` (after a match), `online` (the game's online
menus), `ranked` (its RANKED menu, which looks for a match), `room` (a friend
match's invitations and room) or `draft` (an online match's captains and
sidekicks). In a match they say none. In a set, a `Recharged-Set-Game` header
says the game of its series the game plays, or last played between two (1 to
7). `players.screen` and `players.set_game` keep both with the activity (the
launcher says neither); the lists show them as `screen` and in `set` (`null`
for screens this server doesn't know and from games that don't say).

Launchers and games from Recharged 1.2.0 (builds since 2026-11-02) say which
game they play in a `Recharged-Game` header: the first four characters of its
id (`R4QE`, `R4QP`, `R4QJ`, `R4QK`). `players.game` keeps the last one said (a
request without the header keeps it). Players of two versions can play a set
and be asked by a search: Recharged 1.2 plays a match between two versions by
the rules of the European version (revision 2). Only Recharged 1.2 and later
use sets and searches; Recharged 1.1, which has no such fallback, keeps its own
version in the game's online matchmaking and never meets another version.

Launchers and games from Recharged 1.2.12 on say their online version in a
`Recharged-Online-Version` header, in every request (see "Versions").

Errors are JSON, `{"error": "<what went wrong>"}`. Every response is
`no-store`; the pages allow no scripts and no framing.

## Launcher message

`GET /api/v1/message` (from 1.2.25) gives the launcher, without a session,
the message for its Play page, such as a server restart: `{"message": null}`
when there is none, else `{"message": {"id": 7, "markdown": "...", "tone":
"info", "posted_at": "2026-11-21T18:00:00Z", "ends_at": null}}`. Owners post
it on the admin dashboard's **Settings** page
([install.md](install.md#admin-dashboard)): Markdown of at most 2000
characters, stored as written (the launcher renders headings, bold, italic,
`code`, links, lists and `---`), the `tone` `info` or `warning`, and
`ends_at`, the time it stops showing (RFC 3339), or `null` until it is
removed. Only the newest post shows, until its end or until an owner removes
it; an older one never comes back. Every post has a new `id`, an edited
message too, so a launcher that remembers the message a player closed shows
an edited one again. `launcher_messages` keeps every post, with who posted
and removed it; the launcher never gets those addresses.

## Texture pack

`GET /api/v1/texture-pack` (from 1.3.50) gives the launcher, without a
session, the HD texture pack its Extras page offers to download: `{"pack":
null}` when there is none, else `{"pack": {"id": 3, "name": "HD textures",
"author": "...", "author_page": "https://...", "file_name": "R4Q.zip", "url":
"https://...", "page": "https://...", "bytes": 576091163, "sha256": "..."}}`.
`author_page` (from 1.3.51), the author's channel or website, is null when none
is set; the launcher opens it from the author's name. Owners set it on the
admin dashboard's **Settings** page ([install.md](install.md#admin-dashboard))
with a Google Drive sharing link or a file's own https address. `url` is the
file itself, `page` what a browser opens when the launcher can't get it. The
launcher downloads the pack from there, never from this server, and keeps it
only with this size and SHA-256: when the author changes the file, set the new
ones. Only the newest pack is offered, until an owner removes it.
`texture_packs` keeps every one, with who set and removed it.

## Players

`players` has one row per player, with the name to show: the Discord display
name (or the username) at the last sign-in, a Mii player's own name, and the
time of the last heartbeat. `player_identities` holds the
accounts a player signs in with, one per provider (`discord`, `test`, and
`wfc`, a Mii player's WFC profile), with the username other players look
them up by (for `wfc` the profile's friend code, which looks up nobody) and
the avatar.

A player as the launcher sees it, in a sign-in, `GET /api/v1/me`, the lists
of `GET /api/v1/players` and a match's opponent:

```json
{"id": 7, "name": "Nelly", "avatar_url": null, "mii_data": "AEAATgBlAGwAbAB5…",
 "discord": null, "test": false, "account": "mii", "friend_code": "0868-9934-5920",
 "country": "CH"}
```

`account` is what the player signs in with: `discord`, `test` (a test name),
or `mii` (neither, see "Playing without Discord"). `friend_code` is the
friend code of the WFC profile that identifies the player and that it played
with last (see "Playing without Discord"), `null` without one. Both from 1.2.3. `country` is the flag beside the name (see
"Countries"), `null` for none; from 1.2.11. `mii_data` is the player's Mii
(see "Miis"), `null` for none; from 1.2.22. `mariostrikers` is the player's rank
and title on mariostrikers.gg (see "mariostrikers.gg"), `null` for none;
from 1.3.8.
`player_sessions` holds the sessions, `player_wfc_profiles` the friend codes
proven theirs, `rule_sets` the rules, `matches` and `match_reports` the
matches and what each game reported. The series every Recharged build reports
online are separate ([reports.md](reports.md)).

## Countries

A player's flag: the country their launcher or game connects from, as two
capital letters of ISO 3166-1, found in DB-IP's free "IP to Country Lite"
database (CC BY 4.0, <https://db-ip.com>), which the server image carries
(`GEOIP_COUNTRY_DB` names another; without one, nobody has a flag). The
server looks it up at `GET /api/v1/me` and `GET /api/v1/players`, the lists
launchers and games read every few seconds, and keeps only the letters
(`players.country`), never the address.

The player chooses (`players.country_choice`): `auto` shows that country (the
default), `none` no flag, or two letters another one (for a VPN, or a
country of their heart). `PUT /api/v1/me/country` with `{"country": "auto"}`
(or `"none"`, or the letters) answers `{"country", "country_detected",
"country_choice"}`: the flag others see, the country found, and the choice;
422 for another value. `GET /api/v1/me` has `country_detected` and
`country_choice` too.

From 1.3.48 the home nations of the United Kingdom have their own flags. Where
the server tells a flag, `country` stays `GB` and `region` beside it says which:
`ENG`, `NIR`, `SCT` or `WLS`; there is no `region` for any other flag, so
Recharged before 1.2.12 shows the Union Jack as before. `you_country` has
`you_region`, `country_detected` has `region_detected`. An address only says
`GB`: `auto` shows a player from there the home nation whose flag they fly on
mariostrikers.gg (`players.home_nation`), which the server reads from the site
every hour for the players of this season's ladder. The player chooses one
with `GB-ENG`, `GB-NIR`, `GB-SCT` or `GB-WLS`, or `GB` for the Union Jack.

## Available for random games

A player can make themselves available for random games
(`players.available`, off by default). `PUT /api/v1/me/available` with
`{"available": true}` (or `false`) switches it and answers the same;
`GET /api/v1/me` has it as `available`. A search may ask an available
player (see "Random opponents"). Nobody sees who is available:
`available_count` in `GET /api/v1/players` only says how many others with
Recharged open are available or searching (from 1.3.3; up to 1.3.2
`available` listed them to the players available too). Up to 1.3.11 an
available player took anybody's challenge, and the game called being
unavailable **Do not disturb**; from 1.3.12 only friends challenge each
other (see "Challenges"), and the game no longer switches it.

## Random opponents

A player can search for a random opponent by rules they choose: `POST
/api/v1/search` with the rules as a challenge has them (`"rule_set": <id>`, or
`"rules": {…}` and `"name"`) and `"game"`, the first four characters of their
game's id (`R4QE`). It answers `{"search": {"rule_set", "rules", "since",
"asked"}}` (`since` in Unix seconds, `asked` how many players it asked so
far); 409 while the player has a set to play, as for the RANKED queue (see
there). Searching again starts over with
the new rules; `DELETE /api/v1/search` stops (204), withdrawing the
challenge that waits for an answer (`cancelled`).

The server sends the searcher's rules as a challenge (`"random": true`) to a
player who has Recharged open, is open to challenges or searching too, of
any version of the game, isn't in a match
(nor in the game's own online matchmaking or match: a WFC profile of theirs
with DWC's status 2 to 6) and has no set to play, at random among them; the
oldest search asks first,
so of two searchers the one who searched first decides. The player asked
answers it as any challenge. A decline, or no answer in 30 seconds
(`expired`), and the search asks another player it hasn't asked yet; an
accepted one ends the search, and the set goes on as a challenge's. A search
whose player closed Recharged ends. Searches move on with every request to the
server. `GET /api/v1/matches/current` has the player's `search` (`null` when
they don't search) and asks again every 2 seconds while they search.

A search asks only players of its player's shape (see "Parties"): nobody in
a party of two, and a player with a local player 2 only another one, as one
without only one without. Nobody in a party of two searches. Nor does it ask
players whose games can't meet the searcher's (see "Versions").

## Mii profiles

The game's own online players without a Recharged launcher show in the
launcher by their Mii and friend code: the WFC profiles logged in to GPCM, as
`{"profile_id", "mii", "mii_data", "game", "friend_code", "online", "status",
"match", "last_online", "friend"}`. `mii` is the Mii name of the profile's last login,
`mii_data` its own Mii (see "Miis"; `null` for a profile whose player's
launcher never sent it, and for every Wii's; from 1.2.22), `player_id` the
Recharged player whose profile it is when a launcher proved it (a Mii or
Discord player, challenged as that player; `null` for a Wii's) and
`player_activity` what that player's Recharged does while it is open
(`launcher`, `game` or `match`, else `null`; both from 1.2.24),
`game` the release (`R4QE`, `R4QP`, `R4QJ`, `R4QK`), `friend_code` the code
the game shows for it (`0868-9934-5920`), `status` while logged in what the
game does (`menu`, `matchmaking` or `match`, from DWC's status), `match`
whom that matchmaking or match is with (`ranked`: the game matches with
anybody only for ranked matches; `friends`: in a room one of them hosts,
whose host plays once a friend has joined, or a Recharged set's match, which
is unranked; `null` otherwise, for a set's games while they look for each
other (they search as for RANKED, but each finds only its opponent; up to
1.3.23 `ranked`) and for a game that was already playing when the server
started) and `last_online` the last
login in Unix seconds.

`GET /api/v1/players` has them as `mii_friends`: the Mii profiles the
player keeps as friends (`friend_profiles`, those logged in first by name,
then the last online first). Up to 1.3.2, while the player was available
for random games, `game_online` listed the other profiles logged in too.

| Route | |
|---|---|
| `POST /api/v1/friends/miis` | `{"profile_id": <id>}`: adds that Mii profile to the player's friends, and answers `{"mii_friends": [...]}`. 404 for no such profile, 409 with the list full (200, as for players). |
| `DELETE /api/v1/friends/miis/<profile_id>` | Takes it off; the answer as above. |

## Friends

Friends are kept on the server, so they follow the player to every computer
they sign in on. Two players become friends by a friend request: one sends
it, the other accepts or declines it. Accepted, each is the other's friend;
removed by either, by neither. Playing someone does not make them a friend:
they show among the players last played with (`recent` in `GET
/api/v1/players`) until a request makes them one.

A friendship is two rows of `friends`, one each way; a row alone is a request
from its `player_id`, waiting for the other's answer. Accepting adds the
second row, declining or taking back removes the first. A request nobody
answers ends after 30 days. A player has at most 200 friends and requests sent
together, and at most 30 requests sent waiting for their answer.

Up to 1.3.11 each player kept a list of their own, without requests (up to
1.2.0 a challenge added its opponent and an accept the challenger, and the
players of earlier sets came in when the list began). From 1.3.12 those kept
both ways are friends, and those kept one way are requests from the player
who kept them, with their 30 days from then.

`GET /api/v1/players` has the player's `friends` (online first by name, then
the others by when they were last online), `requests` (sent to them, the
latest first) and `requests_sent` (sent by them, the latest first). Every
listed player has `friend` (the two are friends) and `request` (`sent` by the
player who asks, `received` by them, `null` for none), from 1.3.12.

| Route | |
|---|---|
| `POST /api/v1/friends` | `{"player_id": <id>}`, or `{"name": "<Discord username>"}` instead (a Mii player only by id): accepts their request, or sends them one, and answers `{"friends": [...], "requests": [...], "requests_sent": [...]}` as in `GET /api/v1/players`. A friend or a request sent already changes nothing. 400 for yourself, 404 for nobody of that name, 409 with 200 friends and requests or 30 requests waiting, or for a player they blocked (see "Blocked players"). The answer has `blocked` too, from 1.3.41. Up to 1.3.11 it added them, and the answer had `friends` only. |
| `DELETE /api/v1/friends/<id>` | Ends what is between the two: the friendship (for both), the request sent (taken back) or the one received (declined). Nothing is no error. The answer as above. |

### Blocked players

A player can block another: no friend requests, party invites or challenges
from them any more. The list is kept on the server like the friends, at most
200 players. From 1.3.41.

Blocking ends what is between the two: the friendship or a friend request
either way, the Mii friends of the player that are the other's WFC profiles,
a party invite or the party of the two, and a challenge that still waits for
its answer (`declined` by the player who blocks, or their own `cancelled`). A
set already accepted goes on. While it blocks:

- Their friend request is sent as any other, but the player doesn't see it. It
  waits its 30 days, and shows if they are unblocked by then.
- Neither challenges the other, nor asks for a rematch, whether they are
  Discord friends or keep a Mii friend; a search for a random opponent never
  pairs them.
- They can't be friends, so neither invites the other to a party (Discord
  friends neither) or writes them.
- `recent` in `GET /api/v1/players` leaves them out for the player who blocked
  them.

Nobody is told that they are blocked: the friendship is gone, and
`do_not_disturb` is `true` for them as for a stranger. Discord's own friends
list stays as it is. RANKED, tournaments and the game's own friend rooms don't
look at the list.

`GET /api/v1/players` has the player's `blocked` players by name, and the
answers about friends too; every listed player has `blocked` (the player who
asks blocked them). Unblocked, two players are strangers again.

| Route | |
|---|---|
| `POST /api/v1/blocks` | `{"player_id": <id>}`: blocks that player, and answers `{"friends": [...], "requests": [...], "requests_sent": [...], "blocked": [...]}`. Blocked already changes nothing. 400 for yourself, 404 for no such player, 409 with 200 blocked, or (`in_set`) while the party of the two plays a set. |
| `DELETE /api/v1/blocks/<id>` | Blocks them no longer. Nothing is no error. The answer as above. |

### Finding a player

A player can find anyone who has signed in to Recharged, to add them as a
friend or challenge them: `GET /api/v1/players/search?q=<what they typed>`
answers `{"players": [...]}`, at most 20, as in `GET /api/v1/players`
(whether online, a friend, a request, whether they take the player's
challenge); never the player who asks. 400
for nothing (spaces only) or more than a name has (32 characters). From
1.3.8.

Players write names in many ways, so the search forgives. It looks at each
player's name and Discord username with letter case, accents ("Mário" is
"mario"), full-width letters, spaces and marks taken out ("mario bros" finds
"Mario_Bros"), and finds:

1. the name itself;
2. a name that starts with what was typed;
3. a word of the name that does ("bros" in "Mario Bros" or "MarioBros", "64"
   in "Mario64");
4. a name that has it anywhere;
5. from four characters on, a name a typo away (two from eight characters):
   a letter more, less, another or two swapped ("mairo" finds "Mario").

The best come first, then those online, then by name. One character finds
only that name ("X"). A whole friend code (any spacing) finds its player;
part of one finds nobody. What has no letter or digit ("★★") is looked for
as typed. The search reads every player's names: a part of a name or a typo
has no index to look it up by, which is fine for some ten thousand players.
A search names players the player didn't know yet, with whether they are
online; nobody is listed without one.

### Challenges

Only friends challenge each other: the two are friends (see "Friends"), the
challenged keeps one of the challenger's WFC profiles as a Mii friend (see
"Mii profiles"), or they are Discord friends. The server keeps no Discord
friends (see "Discord friends"), so for those it takes the challenger's word:
`"discord_friend": true` in the challenge. Anybody else's challenge is refused
(409); a friend request waiting for its answer is no friendship yet. Each
player in the lists says it as the player who asks sees it: `do_not_disturb`
is `true` when they would refuse that player's challenge now (named for Do not
disturb, see "Available for random games"). A rematch of a set that ended, a
search's challenge and a tournament's sets don't ask whether they are friends.
From 1.3.12; from 1.3.3 up to 1.3.11 a player available for random games or
searching took anybody's challenge, and the others only their own friends'.

When one of the two blocked the other, no challenge or rematch between them
goes, and a search doesn't pair them; a tournament's sets are played all the
same (see "Blocked players").

### Versions

Every release of Recharged has an online version, the word by which the
game's online search tells apart games that can't play each other (`AP`: `RC`
and a number, 0x52430002 in 1.2.7 to 1.2.11, 0x52430003 from 1.2.12 on). It
changes when an update changes how a match plays. Two games of different words
never find each other: both would search until somebody gives up.

From 1.3.50, players whose Recharged have different words start no set
together. A challenge, an accept, READY in a ready check, Ready to play!, a
rematch and a co-op set are refused (409) when any two computers of the set
differ: `{"error": "<a sentence for the player>", "code": "<code>", "older":
"<name>", "newer": "<name>"}`, with the names of two players whose versions
differ.

| `code` | |
|---|---|
| `version_older` | The player who asks has an older version than another one of the set |
| `version_newer` | The player who asks has a newer version than another one of the set |
| `version_other` | Two others of the set have different versions |

Declining, calling off and taking Ready to play! back always work. A search
for a random opponent asks nobody of another version.

Recharged says its word with every request: `Recharged-Online-Version: <AP>`
from 1.2.12 on (its first test builds only in `Recharged-Ranked-Search`, see
"RANKED queue"). The releases before say nothing: a launcher or game that
hasn't for 15 seconds counts as 1.2.11 or older, which is another version than
any newer word, and nobody can tell two such releases apart. Without anything
known (a player whose Recharged just opened, or right after the server
restarted) nothing is refused. The server keeps the words in memory only.

## Parties

Two friends play 2v2 as one team: a **party of two**. A player can also play
with a **local player 2**, a second controller at the same computer, who has
no account: the server keeps only that it is there. A party with a partner or
a local player 2 is full. The player who invited leads the party: the leader
starts its matches. From 1.3.29.

The server keeps parties in memory, not in the database: a restart ends every
party, invite and local player 2, and the players make them again.

- A player invites a friend (see "Friends") who has Recharged open, whose game
  is in its menus (`game`, see "Activity") and who has no set that is open,
  goes or plays. Neither player's party may be full. A Discord friend too, from
  1.3.42: the server keeps no Discord friends, so as for a challenge it takes
  the word of the player who invites, `"discord_friend": true` in the invite.
- An invite waits 60 seconds for its answer; sent again, it waits its whole
  time again. A player has at most 5 invites waiting.
- The invited player accepts, or declines; the player who invited can take it
  back. An invite back accepts the one that waits: the party forms, led by the
  player who invited first.
- When a party forms, every other invite to or from its players goes, and
  their searches for a random opponent stop.
- The leader can make the other member the leader. The leader takes the
  other member out, or a member leaves: either ends the party. So does a
  member who closes Recharged (no heartbeat for 60 seconds); one who signs
  out leaves it. While the party's set is open, goes or plays, its leader
  stays and so do its players (see "Sets of a party").
- A local player 2 comes only to a player without a partner, and takes the
  invites to and from them away. It goes when its player leaves (also
  without a party), signs out or closes Recharged.
- The requests that read parties settle them first (the party's routes,
  `GET /api/v1/matches/current`, the lists): nothing watches them in between.

Every route answers the player's party:

```json
{"id": 7, "leader": 12, "members": [{…}, {…}], "guest": false,
 "invites": [{"from": {…}, "expires_in": 41}],
 "invites_sent": [{"to": {…}, "expires_in": 41}],
 "ended": {"by": {…}, "why": "left", "at": 1765300000}}
```

`id` is the party's, counted from 1 in each run of the server (0 without a
party), and `leader` its leader (the player themself without a party).
`members` are its two players as in `GET /api/v1/players`, the leader first
(`[]` without a party of two). `guest` says whether a local player 2 plays
with the player. `invites` are the invites to the player and `invites_sent`
theirs, the latest first, each with the seconds it still waits. `ended` says
how the player's last party ended when the other member ended it: `left`,
`kicked` or `offline` (closed Recharged), by whom, and when (Unix seconds);
for 2 minutes, or until another party forms, else `null`.

| Route | |
|---|---|
| `GET /api/v1/party` | The player's party. |
| `POST /api/v1/party/invites` | `{"player_id": <id>}`: invites them, sends the invite again, or accepts theirs. With `"discord_friend": true` (from 1.3.42, older servers ignore it) a Discord friend who isn't a friend here too. |
| `POST /api/v1/party/invites/<id>/accept` | Accepts the invite of player `<id>`, who leads the party. |
| `DELETE /api/v1/party/invites/<id>` | Ends the invite between the player and player `<id>`, either way: declines theirs, or takes the player's back. None is no error. |
| `PUT /api/v1/party/leader` | `{"player_id": <id>}`: the leader makes the other member the leader. |
| `DELETE /api/v1/party/members/<id>` | The leader takes the other member out: the party ends (`kicked` for them). |
| `DELETE /api/v1/party` | The player leaves: the party ends (`left` for the other member), and their local player 2 goes. Without either, nothing happens. |
| `PUT /api/v1/party/guest` | `{"guest": true}` or `false`: a local player 2 plays with the player, or no longer. |

A refusal is `{"error": "<a sentence for the player>", "code": "<code>"}`:

| `code` | | |
|---|---|---|
| `yourself` | 400 | An invite to the player themself |
| `no_player` | 404 | An invite to nobody |
| `not_friends` | 403 | An invite to a player who isn't a friend, nor by `discord_friend` a Discord friend, or where one of the two blocked the other |
| `offline` | 409 | An invite to a player without Recharged open; the accept of an invite from a player who closed it |
| `busy` | 409 | An invite to a player whose game isn't in its menus, or who has a set that is open, goes or plays; a change of the local player 2 while the player's set is open, goes or plays |
| `in_party` | 409 | An invite to a player whose party is full; the accept of a player whose own party is full; a party's search for a random opponent; a challenge of the other member of a party instead of its leader (see "Sets of a party") |
| `party_full` | 409 | An invite from a player whose party is full; the accept of an invite whose player's party is full; a local player 2 in a party of two |
| `too_many_invites` | 409 | A sixth invite waiting |
| `invite_gone` | 404 | The accept of an invite that ran out, was declined or taken back |
| `not_leader` | 403 | The other member hands over, takes out, or does what the leader does for the party: a challenge, a search, an answer, Ready to play!, a rematch, a call-off, a report or a forfeit (see "Sets of a party") |
| `not_member` | 404 | Handing over to, or taking out, a player who isn't the other member, or without a party |
| `party_shape` | 409 | Two against one with a game that didn't say it plays that, or the accept of a challenge between as many players that would be two against one now (see "Two against one"); a co-op set without a party of two |
| `in_set` | 409 | Handing over, taking out or leaving while the party's set is open, goes or plays; leaving with a local player 2 then too (see "Sets of a party") |

The lists show every player's `party` (see "Matches"): while online, their
party is full, with a partner or a local player 2, and nobody can invite
them. `GET /api/v1/matches/current` has the player's `party`, as above, and
asks again within 2 seconds while they have a party, a local player 2 or
invites either way.

### Sets of a party

Each side of a set has two players or one. Two are a party of
two, whose members play from their own computers, or a player with a local
player 2 at theirs. Each computer runs its own game, so 2 to 4 games meet
for a set in RANKED (from 1.3.30; 1.3.29 refused a set with a party of two):

| Sides | Games that meet |
|---|---|
| A party of two against a party of two | 4 |
| A party of two against a player with a local player 2 | 3 |
| A party of two against one alone | 3 |
| A player with a local player 2 against another, or against one alone | 2 |
| One against one | 2 |

- The leaders play the set for their sides (`home` and `away` are the
  leaders): one challenges the other side's leader, who answers, and only
  they press Ready to play!, call the set off, ask for a rematch, report and
  forfeit. The other member is refused all that (`not_leader`, 403), and a
  challenge of them instead of their leader too (`in_party`, 409).
- A party searches no random opponent (`in_party`, 409; the other member's
  search `not_leader`; see "Random opponents").
- The challenge keeps each side's partner as the parties stand then
  (`matches.home_partner`, `away_partner`), so that the challenged party's
  partner sees it too. The accept takes them again as the parties stand
  then, and so do a rematch and its accept.
- A partner sees the set from their side, in `GET /api/v1/matches/current`
  and `GET /api/v1/matches/<id>` (see "Matches"): `side` is their leader's,
  `opponent` the other side's leader, and `first_pick`, `winner`, `games`
  and `forfeited_by` are as their leader sees them. `team` names the others.
- A partner has no Ready to play! of their own: their game says it is ready
  as the leaders' games do, for their own seat (see "Meeting in RANKED").
  The set plays once all its games are ready. From 1.3.41 a partner takes
  their side's back (`{"ready": false}`): their game stopped on its way to
  the match or left its search, so the set waits for Ready to play! again and
  the other games leave their search (see "Sets"). It only does so for a set
  that goes or plays, with no game of it begun; one that is `open` already
  stays as it is. `{"ready": true}` is refused (`not_leader`).
- While a party's set is open, goes or plays, the party stays as it is: its
  leader neither hands over nor takes the other member out, and neither
  member leaves (`in_set`, 409). Nobody changes their local player 2 then
  (`busy`), nor leaves with one (`in_set`). A challenge waiting for its
  answer keeps nobody: its accept takes the parties as they stand.
- A partner who closes Recharged (no heartbeat for 60 seconds) ends their
  party and their set (`dissolved`), unless a leader reported it: then the
  reports settle it (see "Results"). A playing set with a partner's game
  quiet for 60 seconds and no report was broken off, as with a leader's
  game (see "Sets").

### Two against one

From 1.3.39 two players play one alone: a party of two from their two
computers, or a player with a local player 2. Only sets of a challenge or a
rematch; a search and a tournament set have as many players on both sides.

- Older games would look for an opponent with as many players and never meet
  theirs. So every computer's game says that it plays two against one,
  `"uneven": true`, in the challenge, the accept, the rematch and the READY
  of a ready check. Without it such a set is refused (`party_shape`, 409), as
  every one was up to 1.3.38.
- The set says `uneven` (`matches.uneven`). The accept takes the players as
  the parties stand then, as its partners: one against one when a local
  player 2 went. But a challenge between as many players doesn't become two
  against one (`party_shape`): its challenger's game may not play that.
- Otherwise it is a set as any: it counts where a set with two on each side
  does.

### Viewable sets

From 1.3.49 anyone may watch the games of a set between friends, but only when
**everybody** who plays it said so:

- The challenger asks for it: `"viewable": true` in the challenge. The set
  shows `viewable` (`matches.viewable`) to everybody it asks.
- The challenged player's accept says whether they let anyone watch too,
  `"viewable": true`. Without it the set is accepted as any, but stays
  private. With a ready check (see "Ready checks") every computer's READY
  says it, `{"ready": true, "viewable": true}`: one READY without it makes the
  set private. Nobody can turn it on again, nor can an answer ask for it when
  the challenger didn't.
- A rematch is asked and answered as any challenge, whatever the set before
  was: `"viewable": true` in `…/rematch` and in the accept (or in the other
  player's own `…/rematch`, which accepts it).
- Games from before 1.2.12 never say it, so a set with one is private.
- While the set plays, its games stream and are listed with the live games as
  `friendly` ([reports.md](reports.md), "Live games"). Their replays are kept
  as a tournament set's are and public ([public-api.md](public-api.md)).
- Only the games that met for the set and started after count
  (`viewable_online_match`): never another match of the same players.
- Searches, RANKED, tournament sets and co-op sets have no such choice.

### Co-op against the CPU

From 1.3.31 a party of two plays a set together, on one side, against the
game's CPU at the rules' `skill` (`training` too):

- Only its leader starts one: `POST /api/v1/matches` with `{"coop": true,
  "rule_set": <id>}`, or `"rules"` and `"name"` as a challenge's, and no
  opponent (400 with one). The partner is refused (`not_leader`, 403), a
  player without a party of two (alone, or with a local player 2) too
  (`party_shape`, 409), and a leader whose partner doesn't have Recharged
  open (`partner_offline`, 409). 409 while either has a challenge waiting or
  a set that goes or plays; their stopped sets are called off.
- It needs no answer: 201, `stage` `go`, both ready (from 1.3.33 with
  `"ready_check": true` it waits for the partner's READY instead, see "Ready
  checks"). `home` is the leader,
  `away` the partner (`matches.coop`); no partners, turn (`first_pick` is
  `null`) or tournament. Each sees the other as `opponent`, the leader as
  `challenger`; `local_players` is 1 and 1, and there is no `team`.
- Then it is a set as any (see "Sets"): either takes Ready to play! back and
  both press it again, its two games meet in RANKED, either calls it off,
  and the sweeps end it as any.
- Both games report from the players' side: `my_score` is the players',
  `opponent_score` the CPU's. Either report settles it at once: `finished`
  when a game counts (see "Results"), else `dissolved`; never `disputed`.
  The other report is kept (200) and changes nothing. `winner` is `you` for
  both when the players won more of the games that count, `opponent` when
  the CPU did, `draw` otherwise, and `coop_result` `players`, `cpu` or
  `draw` (`matches.coop_result`; `matches.winner` stays `null`). A player
  without a report of their own sees the other's `games`.
- No forfeit (409). Only the leader asks for a rematch (the partner:
  `not_leader`), after one that was played: a new co-op set by the same
  rules (`rematch_of`) at once, `{"stadium": "<stadium>"}` picking its
  stadium. The party must still be the two of them, the one asking its
  leader, with the partner online (`party_shape`, `not_leader`,
  `partner_offline`); the one asking leads the new set.
- While it is open, goes or plays, the party stays as it is (`in_set`, see
  "Sets of a party").
- It counts nowhere else: not in `recent` (see "Matches"), `GET
  /api/v1/me/stats`, the RANKED boards, mariostrikers.gg's reports, Live,
  the game stats ([stats.md](stats.md)) or the public API, and neither does
  an online match of either player's profiles while it went on after its
  games met. The lists show it as the players' `set`, with `coop`.

### Ready checks

From 1.3.33 a game starts a set with `"ready_check": true`: a challenge, a
co-op set (`POST /api/v1/matches`) or a rematch (`…/rematch`). Then every
computer of the set says it is ready before it goes, so nobody is pulled into
a set without seeing it first:

- The set waits in `stage` `invited` (`state` `challenged`) for every
  computer's READY: the leaders', and each online partner's (in a co-op set
  the partner's). A local player 2 plays at their player's computer, which
  answers for both. The one who started it is ready by starting it.
- `POST /api/v1/matches/<id>/ready-check` with `{"ready": true}` (READY) or
  `false` (NOT NOW) answers for the player's computer, a leader's or a
  partner's. The challenged leader's accept and decline answer the same way;
  their READY is their accept, and a rematch whose turn is theirs may pick
  its stadium with it (`{"ready": true, "stadium": …}`, see "Turns").
- The last READY makes the set go at once (`go`, all ready). One NOT NOW
  ends it for everybody (`declined`), and so does a call-off (`…/cancel`,
  `cancelled`); `ended_by` says who.
- Unanswered for 60 seconds it expires (`expired`). It also ends
  (`cancelled`, nobody's) when its parties change before it goes: a partner
  leaves or is taken out, or a local player 2 comes or goes on one side
  only. A READY then is refused (`party_shape`, 409); a co-op set's
  partner without Recharged open too (`partner_offline`).
- 409 for an answer to a set without a ready check, or to one that no longer
  waits; 403 for a stadium from anybody but the challenged leader whose turn
  the rematch is.

The set shows its ready check to everybody in it, `null` for a set without
one:

```json
"ready_check": {"started_by": 12, "expires_at": 1765300060, "expires_in": 41,
                "computers": [{"player_id": 12, "team": "yours", "players": 1, "answer": "ready"},
                              {"player_id": 8, "team": "theirs", "players": 2, "answer": "waiting"},
                              {"player_id": 5, "team": "yours", "players": 1, "answer": "waiting"}],
                "ended_by": null}
```

`started_by` is the player who started it, `expires_at` its end in Unix
seconds and `expires_in` the seconds it still waits (0 once it no longer
does). `computers` are the leaders' first, the one who started it first,
then the partners'; `team` is `yours` for the player's side (a co-op set's
two both), `theirs` for the other, `players` the players at that computer
(2 with a local player 2) and `answer` `ready`, `waiting` or `not_now`. Once
the set went, every computer is `ready`; after it expired or its parties
changed, the ones that never answered stay `waiting`. `ended_by` is the
player whose NOT NOW or call-off ended it, else `null`.

## Chat

Two players who keep each other as friends can write each other: one line of
at most 300 characters per message (line breaks become spaces), at most 20
messages a minute. `chat_messages` keeps them 30 days, with when the
recipient's launcher showed them. They are not encrypted on the server: its
operator can read them in the database.

In the lists of `GET /api/v1/players`, a player has `chat` (the two keep each
other), `unread` (their messages not shown yet) and, with `chat`, `discord_id`
(for the launcher's link to their Discord profile; `null` for test players).

| Route | |
|---|---|
| `GET /api/v1/chat/<id>` | `{"messages": [{"id", "mine", "body", "sent_at"}], "can_send": true}`: the latest 50 with player `<id>`, oldest first, or with `?after=<message id>` only later ones; theirs count as read now. `can_send` is whether the two keep each other. |
| `POST /api/v1/chat/<id>` | `{"body": "..."}`: a message, 201 with it as above. 400 for an empty or too long one, 403 unless the two keep each other as friends, 429 after 20 in a minute. |

## Discord friends

The launcher can show the player's Discord friends, with who is online and
who plays Recharged, through the Discord Social SDK. Signing in with Discord
already gives the SDK's permission (the scopes
`openid sdk.social_layer_presence`, for the application in
`discord_application`): the sign-in's answer hands the launcher Discord's
tokens, and the SDK then reads the friends list from Discord itself. A player
who signed in earlier connects with the SDK's own authorization instead.
The friends list never reaches the server. The server only does what the SDK
can't do itself, as the confidential client that holds the secret: it trades
the SDK's code (and later its refresh token) for tokens, and it tells which
of the friends play Recharged. It keeps neither the tokens nor the IDs it
was asked about.

| Route | |
|---|---|
| `POST /api/v1/discord/token` | `{"code", "code_verifier", "redirect_uri"}` from the SDK's authorization, or `{"refresh_token"}` from an earlier answer: `{"access_token", "refresh_token", "expires_in", "scope"}` from Discord. The redirect must be the SDK's local web server, `http://127.0.0.1[:port]/callback` (add `http://127.0.0.1/callback` to the Discord app's redirects). 400 when Discord refuses (a used code, a link the user ended: connect again), 403 for another Discord account than the player signed in with, 404 without Discord sign-in, 502 when Discord can't be reached. |
| `POST /api/v1/players/discord` | `{"ids": ["<Discord account id>", ...]}`, at most 200: `{"players": [...]}`, those of them who have signed in to Recharged (not the player), by name, as in `GET /api/v1/players`, each with its `discord_id`. |

## mariostrikers.gg

mariostrikers.gg, the community's site, keeps MSC's rated play: each player's
ELO and rank of the season, and a title they choose. It knows players by their
Discord account, so a Discord player who has a profile there shows their rank
and title in Recharged. Signing in to Recharged with Discord gives them that
profile: right after Discord's callback, the server passes the login's access
token once to the site (`POST /players`), which asks Discord whose it is and
finds the account's profile or makes one with its name. The token is not kept,
and nothing waits for the answer; until the site has registered Recharged's
Discord application, the site says no and the log says so. A Discord player
who signed in before, or whose login failed, gets theirs when their launcher
next trades its Discord tokens (see "Discord friends"): the server passes that
access token on too, when it has `identify` (a sign-in's authorization: the
SDK's own asks for presence only), once a run for each account the site may
lack a profile for, and again at the next trade after a login that failed. A
refresh token's answer doesn't name its account (Discord sends the OpenID
token for a code only), so the server asks Discord's user endpoint whose the
token is first. With
`MARIOSTRIKERS_API_KEY`, the key of the site's Recharged API, every player
the launcher and the game get has

```json
"mariostrikers": {"rank": "Silver II", "tier": "Silver", "elo": 812, "placement": null,
                  "season_reward": {"number": 2, "name": "Silver", "wins": 3, "required": 5},
                  "title": "TOURNAMENT WINNER", "title_style": "tournament"}
```

`rank` is the MSC 1v1 rank of the season (`Unranked` until the placement
matches are played) and `tier` its tier, from the site's rank ladder; both
and `elo` are `null` for a player who hides their statistics there, and
between two seasons. The site still gives the server the ELO of a player who
hides their statistics, which it uses for RANKED by skill and Ranked Rushes
alone: no player list, RANKED ticket or ladder gives it. `placement` is `{"played": 1, "required": 5}` while the
placement matches are still to be played, `null` after them. `season_reward`
is their season reward level: `number` 0 (`Unranked`) during the placement
matches, then 1 (Bronze) to 7 (Strikers Titan), with the `wins` of the
`required` ones that level asks for; `null` with `rank`. `title` is the
title they chose, in capitals, with its look on the site (`title_style`),
`null` without one; the site gives MSC's titles only (an SMS or MSBL one is
none here). `mariostrikers` is `null` without the key, for players without
Discord or a profile there, and until the site answered.

Nothing waits for the site: the server answers with what it keeps and asks
the site again in the background for a player whose standing is missing or
older than 5 minutes (15 for an account without a profile there, 1 after a
failure; 5, 15 and 45 seconds after the site took a RANKED result of
theirs), at most 100 players a minute (one ask of the site's API each, for
the rating and the title), and not while the site says to wait (429). The
ELO and rank of a player on the season's ladder (see "Leaderboard") come from
the ladder when it was read after their standing: they are a minute old at
most, as a RANKED draft sorts the players by their ELO; a player who hides
their statistics there stays hidden. Looking at a standing reads the ladder
again once it is a minute old. The standings live in memory: a restart asks
again.
`MARIOSTRIKERS_URL` points at another address of the site (a test server's).
RANKED results go to the site too, once an owner switches them on
([reports.md](reports.md#mariostrikersgg)), and give the players [XP](#xp).

### Titles

A Discord player picks their title among those the site lets them pick in
Recharged (MSC's: the Free Titles and the titles they won), from 1.3.28. The
pick becomes their title in Recharged, on mariostrikers.gg and on Discord.

`GET /api/v1/me/mariostrikers/titles` (with a session) is the site's list:

```json
{"selected": "recharged-dev", "locked_until": null,
 "titles": [{"code": "recharged-dev", "title": "RECHARGED DEV", "title_style": "developer"},
            {"code": "three-ghosts", "title": "3 GHOSTS", "title_style": "free"}]}
```

`selected` is the code of the title shown (`""` for none; while a title of
shame shows, its code, in no list); `locked_until` is set while a
moderator's title of shame keeps the player from picking (ISO 8601).

`PUT /api/v1/me/mariostrikers/title` with
`{"discord_access_token": "…", "title": "three-ghosts"}` (`""` for no title)
picks it: the site acts for the Discord account of the token, which the
launcher or the game holds from the player's Discord sign-in (see "Discord
friends"); the server sends it with this one request to the site and keeps
nothing of it. The answer is `{"mariostrikers": …}`, the player's standing
with the new title, which every player list has from then on.

Both answer `{"error", "code"}` otherwise: 404 `no_site` without
`MARIOSTRIKERS_API_KEY`, 404 `no_profile` when the site has no profile for
the player's Discord (and 404 for a player without Discord), 401
`discord_token` when Discord does not take the token (sign in with Discord
again), 403 `discord_application` for another application's token (and 403
for another account's), 409 `locked` with `locked_until` while a title of
shame keeps the title, 422 `not_available` for a title the player cannot
pick, 503 `unavailable` when the site or Discord can't answer.

`GET /api/v1/wfc/{profile_id}/mariostrikers` (with a session) is
`{"mariostrikers": …, "avatar_url": …, "name": …}` of whoever the WFC profile
plays for: the game's RANKED rows show its opponent's rank and title by it,
as the draft knows the opponent only by their WFC profile, and their Discord
picture and Discord username (`name`, as of their last sign-in) in place of
the Mii's. `null` as above, and for a profile of nobody;
`avatar_url` and `name` are null without Discord. For one of the asking player's own profiles it also has
`"ranked_ticket": {"ticket": "<base64>", "key": "<base64>"}` (see "RANKED
tickets"), from 1.3.17. Where RANKED needs Discord, a Discord player the
site has no profile for (it answered 404) gets
`"ranked_blocked": "mariostrikers_profile"` instead of a ticket, from 1.3.20:
the site would not rate their RANKED results, so their game doesn't search
(see "RANKED needs Discord"). `"country"` is that player's flag (see
"Countries"), `null` without one, from 1.3.24: the game shows it beside the
name on those rows.

### XP

RANKED matches give their players XP on mariostrikers.gg: the site works it
out from the server's reports ([reports.md](reports.md#mariostrikersgg)) and
keeps it, and the server passes on what it answers. **A player's XP is
theirs alone.** No standing, player list, lobby or RANKED row has any; the
one answer with it is `GET /api/v1/me/mariostrikers/xp` (with a session), from
1.3.50, which gives the signed-in player their own:

```json
{"xp": {"level": 14, "max_level": 999, "xp_in_level": 150, "xp_for_level": 350,
        "total_xp": 4700, "daily_bonus_available": false, "boosted_matches_left": 2,
        "xp_day_ends_at": "2026-12-10T00:00:00Z"},
 "match": null}
```

`xp` is the site's own XP object: `xp_in_level` of the `xp_for_level` the
level takes (`null` at `max_level`), whether the next RANKED match gives the
day's bonus and how many more give double, both until `xp_day_ends_at`. It
is `null`, and then nothing about XP is shown, while the site has XP switched
off for the player, without Discord or a profile there, and without
`MARIOSTRIKERS_API_KEY`.

After a RANKED match, `?match_id=` with the match's number, which the server's
answer to its game's reports has ([reports.md](reports.md#the-report)), asks
what it gave the player, as `match`:

```json
{"status": "awarded", "gained": 460,
 "parts": {"match": 30, "goals": 100, "win": 50, "boost": 180, "reduction": 0, "daily_bonus": 100},
 "reduced_by": [], "reason": null, "level_before": 49, "level_after": 50,
 "title": {"code": "xp-level-50", "title": "WARMED UP", "title_style": "plain"},
 "level": 50, "...": "the rest of xp, as it was after the match"}
```

`{"status": "pending"}` means that it is still to come, so ask again in a few
seconds: the match is not over for both games yet, or the site has not
answered. `awarded` gave `gained`, made up of `parts` (`reduced_by` names the
rules that halved it), and `none` gave nothing, for the `reason` `forfeit`,
`too_short` or `not_counted`. The player reached a new level when
`level_after` is above `level_before`; `title` is there when the match
unlocked one, which is then among their [titles](#titles). `match` is `null`
without a `match_id`, and when nothing is to come: a match that was not
RANKED or not theirs, one that does not go to the site or that it refused,
and while XP is off for the player.

The site is asked for a player's XP when their launcher or game asks and what
the server keeps is older than 5 minutes or of an XP day that is over, at
most 100 times a minute; one without XP is asked for again after an hour. A
Discord sign-in's answer and each match's bring it too. While the site can't
answer, the last XP stays until its day ends; without any, the answer is 503
with the `code` `unavailable`. What a match gave is kept with its report;
the rest lives in memory only.

## Friend codes

`POST /api/v1/wfc` with `{"profile_id": 1000000000, "login_ticket": "<lt>"}`:
the port's proof that its game is logged in to WFC as that profile. The ticket
is GPCM's `lt`, which the server hands out at every login and the game keeps
(GameSpy's `gpGetLoginTicket`); an address can't prove it, as the launcher may
reach the server through a proxy or over IPv6 while the game uses IPv4. The
profile is then the player's, until another player proves it, and the answer
is `{"profile_id", "game": "R4QE", "friend_code": "0868-9934-5920", "mii"}`.
403 for a profile not logged in with that ticket. `GET /api/v1/me` lists the
player's profiles as `wfc`, the latest first. A profile the player proves
first also identifies it from then on (see "Playing without Discord").

## Miis

A player's launcher sends the Miis of their WFC profiles (from 1.2.22), so
launchers and games show players by their Mii's head: `POST
/api/v1/me/miis` with `{"miis": [{"profile_id": 1000000123, "data":
"<Base64>"}]}`, at most 32. `data` is the Mii's RFLCharData, the 74 bytes the
game keeps for it, in standard Base64. A Mii is stored only for a profile
bound to the player (see "Friend codes"), and only when its data is 74 bytes
that are not all zero; any other is left out without an error. A Mii sent
again replaces the one before. The answer is `{"stored": <how many>}`; 400 for
more than 32 or a body that isn't such a list. `profiles.mii_data` keeps it,
with `mii_stored_at`, when it last came. A player can never send the Mii of a
profile that isn't theirs. A Wii sends none, and neither do launchers before
1.2.22: their players and profiles show without one.

### Restoring

Each item of `POST /api/v1/me/miis` can also carry `slot`: the Mii's slot of
the game's online save (GameInfoSaveSlot, 2832 bytes, standard Base64, as the
port writes it), its whole online self: its WFC login id, the game's own
friend roster and its records. It is stored as `profiles.slot_data` for a
profile bound to the player only, like the Mii; the answer counts them as
`slots`. `GET /api/v1/me/restore` answers what a fresh install needs to be
that player again: `{"mii": "<Base64>" | null, "slots": [{"profile_id",
"game", "friend_code", "data"}]}`, the profile's own face and the slots of the
player's bound profiles, the latest bound first. The launcher writes those
into the game save, so after a reinstall, or on another computer, a Discord
sign-in brings back the same friend codes. Both from 1.3.1.

`PUT /api/v1/me/mii` with `{"data": "<Base64>"}` (the same 74 bytes) sets the
profile's own face: the Mii the player made or chose in the launcher, the same
on every computer and in every game version (`players.mii_data`). The answer
is the player; 400 for data that isn't a Mii. From 1.3.1.

A player's Mii is `mii_data` wherever the launcher sees a player (see
"Players"): their profile's own face, else the Mii of their bound profile that
logged in to WFC last, of those with one; `null` for none. It goes with its profile to the player who
proves that profile next. A Mii profile (see "Mii profiles") has its own Mii
as `mii_data`.

## Stats

`GET /api/v1/me/stats` (from 1.2.22) gives the player's record in the online
series their WFC profiles reported ([reports.md](reports.md)), counted as the
admin dashboard counts a profile's record:

```json
{"today": "2026-11-10",
 "season": {"first_day": "2026-11-05", "last_day": "2026-11-11"},
 "modes": [
   {"mode": "ranked",
    "all": {"series": {"played": 3, "won": 2, "lost": 1, "drawn": 0, "disputed": 0,
                       "abandoned": 0, "in_progress": 0},
            "games": {"played": 7, "won": 5, "lost": 2, "drawn": 0,
                      "goals_for": 21, "goals_against": 12}},
    "season": {…}, "today": {…}},
   {"mode": "friends", …}]}
```

`modes` has `ranked` and `friends`, each with three periods: `all` (all
time), `season` (the series started from `first_day` to `last_day`, the
current season of the game's RANKED board) and `today`, each by the UTC day
the series started on. A series is `played` once a game reported it; `won`,
`lost` and `drawn` once it is finished ([reports.md](reports.md#games-and-states)),
`disputed`, `abandoned` and `in_progress` otherwise, so these six add up to
`played`. `games` are the games that count, from the player's side, with the
goals of those. All the player's profiles count together; a series between
two of their own counts once, from its home side. A player without a profile
has zeros.

## Leaderboard

`GET /api/v1/leaderboard` gives the launcher the game's own RANKED
leaderboards, as its LEADERBOARD menu shows them: `{"season": {...},
"daily": {...}}`, the season's board (category 0) and the striker of the
day's (category 1) of `docs/gamestats2.md`. Each has `first_day` and
`last_day` of the current season (or the day), `players` on it, the first 20
as `top`, and `you`, the player's row, or `null`. As on the game's boards, a
player's WFC profiles (see "Friend codes": one for each game they play) are
one row, their points, wins and losses added up, with the Mii of the best one
(`docs/gamestats2.md`, "One row per player"). A row is `{"rank", "mii", "player", "wins",
"losses", "points", "region", "you"}`: the rank as the game counts it (equal
points share it), the Mii's name and record from the game's submission, the
Recharged player whose profile it is (`null` when no launcher proved it), and
the game's region (1 JP, 2 US, 4 EU, 8 KR). Rows of an ended season, which
stay in `scores` until their player's next ranked game, are left out, and so
are rows without a game (0 points, no wins, no losses: the game also puts the
empty record of a season or day it has not played yet). `players` counts the
rows that are left, a player's profiles once; a Mii name joins nothing.

With `MARIOSTRIKERS_API_KEY` (see "mariostrikers.gg") it also has
`mariostrikers`, the site's MSC 1v1 ladder of the season, whole, which the
game's menus show instead of the boards above:

```json
"mariostrikers": {"season": {"name": "Dusk Season 2026", "ends_at": "2026-12-02T08:00:00.000Z"},
                  "players": 7,
                  "rows": [{"position": 1, "name": "einBirnenbaum", "rank": "Silver III",
                            "tier": "Silver", "elo": 940, "wins": 6, "losses": 0, "you": false}]}
```

`rows` are every player on the ladder in its order, by the name they have
there; `you` marks the signed-in player's own, by their Discord account.
Players without a rank (`Unranked`, until their placement matches are
played) are not on it. `season` is `null` between two seasons. The server
reads the site's public leaderboard (`/api/leaderboards/msc/elo1v1`, 500 rows
a page, up to 20 pages) and the season when a launcher asks, at most once a
minute, keeping the last one read while the site fails. `mariostrikers` is
`null` without the key, and until the site first answered.

### One player, two profiles

A person with two rows (two WFC accounts, a Mii of each version, or a Mii
player and a Discord player) is put together on the admin dashboard, on a
profile's page (owners only):

- **Link WFC profile…** puts that WFC profile together with another WFC profile of the
  same person, by its profile number (`PUT
  /admin/api/wfc-profiles/<profile>/player`, `{"profile_id": <other>}`): both
  play for the player either plays for already, or for a new one named after
  the Mii when neither does (a person who never signed in from a launcher);
  refused when they play for two players (merge those). It answers the player
  (`player_id`, `name`, `created`). Or it binds the profile to a player by
  their number (`{"player_id": <id>}`, or `null` to unlink). A launcher that
  proves a profile later binds it to its own player again (merge the made one
  into it then).
- **Keep this player and merge another…**, in two asks as the leaderboard wipe
  (`POST /admin/api/players/merge` with `{"from", "into"}` answers what it
  moves, the phrase and a token; `.../merge/confirm` with them merges): the
  WFC profiles, sets and reports, chats, friends, Mii friends and blocked
  players and the sessions (their launchers stay signed in) become `into`'s
  (a friend of one whom the other blocked is no friend then), and so do the
  accounts `from` signs in with that `into` has none of; the sets with both
  of them go (against each other, or in one party), and `from` is gone.
  Refused while either has a set to play, and for two players who both sign
  in with Discord.

### Deleting a player

**Delete and ban player…** on a profile's page (any admin, not only owners),
in two asks as the leaderboard wipe (`POST /admin/api/players/delete` with
`{"profile_id"}` answers what goes, the phrase and a token;
`.../delete/confirm` with the profile, the token and the phrase deletes),
removes the Recharged player the profile plays for and every row their WFC
profiles have on the boards: the `scores` of every category and the
`past_scores` of ended seasons and days. With them go the online matches the
profiles reported (both sides), the Mii friends of the profiles (the
player's own and other players'), and the player's sign-ins, sessions (their
launchers are signed out), friends, blocks, chats, search and sets (for their
opponents too; a set they played as a partner stays, without them). A
profile no player plays for loses only its own rows.
Refused while the player has a set to play or a profile an online match in
progress, and for the CPU buddy.

The WFC profiles stay: DWC logs in only to the profile number its save holds
and refuses any other (`DWCi_GPConnectCallback`), so deleting a profile
would not keep its Mii out, only make its next login a new profile. The
game sends its Mii name again at every login, so the delete bans instead
(`bans`):

- **The consoles** of the profiles (`banned_accounts`, by DWC userid), never
  the CPU buddy's account. NAS answers their `login` with `returncd` `120`,
  which the game shows as error 20120 (docs/login.md), and GPCM refuses a
  token NAS gave before the ban. Every Mii on such a console is out, not only
  the player's. Their games logged in to this server are disconnected at
  once, with a GP error; a server sharing the database keeps its own logins
  until they end.
- **The player's Discord accounts** (`banned_identities`): a sign-in with one
  is refused (`This account is banned from this server`) and makes no new
  player.

The Players page marks a banned console's profiles **Banned**, and a
profile's page names the ban: whom it was for, the admin and when. **Lift
ban…** there (`DELETE /admin/api/bans/<id>`, any admin) lets its consoles
log in again and its Discord accounts make a new player; what the delete
removed stays gone, and the consoles start again from 0 on the boards.

A ban doesn't reach what doesn't identify the console or the account: a
console whose WFC data is erased registers a new userid, and **Play with a
Mii** in a launcher makes a new player under any name. Such a player can't
play online from a banned console, and is deleted the same way.

## Rules

A match is played by rules: one of the server's rule sets, which its admins
keep on `/admin/competitive`, or rules a challenge brings along (a player's own
preset, perhaps changed for that challenge). `GET /api/v1/rules`, without a
session, lists the rule sets: `{"rule_sets": [{"id", "name", "rules", "hash",
"official"}]}`. At most one is `official`: RANKED outside a set plays by it
(see "Official RANKED rules").

| Rule | Values |
|---|---|
| `tweaks` | The port's gameplay tweaks for both teams: `fair_ball_contests` (Defender's priority: when both teams reach a loose ball at once, the defending team gets it; without it the home team does, and in a tournament the player away drafts first), `fast_terrain`, `no_mega_strikes`, `thunder_island_walls`, and `mirror_match` (both players may draft the same captain). The others stay off. Every other online game plays with fair ball contests; a set only when its rules have them (a game too old to know them as a rule refuses such a set). |
| `skill` | `training`, `rookie`, `professional`, `superstar`, `legend`; `rookie` when left out. The CPU's skill: no effect on a match between two games (the game gives both teams the human level) |
| `limit` | `time` or `goals`: what ends a game |
| `time` | A game's length in seconds, 60 to 900 in steps of 30 |
| `goals` | The goals that end a game, 1 to 10 |
| `games` | Games in the series: 1, 3, 5 or 7 |
| `stadium` | `random` (the host picks, as in the game) or one stadium: `battle_dome`, `bowser_stadium`, `crater_field`, `crystal_canyon`, `the_dump`, `galactic_stadium`, `konga_coliseum`, `lava_pit`, `pipeline_central`, `storm_ship`, `the_palace`, `thunder_island`, `the_underground`, `the_vice`, `the_wastelands`, `sand_tomb`, `the_classroom` (from 1.3.51) |
| `stadium_cheat` | The game's stadium cheat: `none`, `secure_stadiums`, `power_shortage`, `high_voltage`, `field_tilt`, `always_white_ball`; `none` when left out |
| `player_cheat` | `none`, `devastating_hits`, `safe_megastrike`, `always_sidekick_skillshot`, `classic_mode`; `none` when left out |
| `powerup_cheat` | `none`, `explosives`, `freezing`, `shells`, `giant`, `accelerator`, `peelin_out`, `seek_and_destroy`, `bombs_away`, `super_captains`, `infinite`, `no_power_ups`; `none` when left out |

The hash is the SHA-256 of the rules' canonical JSON: the fields in this
order, the tweaks sorted, no spaces, e.g.
`{"tweaks":["no_mega_strikes"],"skill":"rookie","limit":"time","time":180,"goals":5,"games":3,"stadium":"random","stadium_cheat":"none","player_cheat":"none","powerup_cheat":"none"}`.
Both games must play by the very same rules or the match goes out of sync, so
the server pairs them only once both confirmed it. A match keeps the rules it
was made with when its rule set changes.

The server starts with two: **Retail ranked** (the game's own ranked rules:
Rookie, 3 minutes, best of 3, random stadium) and **Competitive** (Rookie,
first to 10 goals, best of 3, random stadium, with no Mega Strikes, fast
terrain and Thunder Island walls; 3 minutes before 1.2.7).

### Official RANKED rules

An admin can make one rule set official on `/admin/competitive` (**Official
for RANKED** in its editor; making another one official takes it from the
first, and a rule set saved without saying keeps what it was). None is at
first. The game's own RANKED, outside a set, then plays by its rules in every
Recharged game that knows them: its players cannot change them,
and the launcher marks the rule set as official. Without an official rule
set, RANKED keeps the game's own rules. While a Ranked Rush with rules of its
own runs, `GET /api/v1/rules` gives its rule set as the official one instead
([events.md](events.md#rules)).

Both games of a RANKED match must have the same rules, so a game searches
RANKED with the rules it plays by: their hash's first 31 bits (0 for the
game's own), `RR` in its session and `RR = <n>` in its search's filter. The
server browser lists to a ranked search only the games whose `RR` is the
searcher's, so a game that still has the earlier rules meets only games like
it, and an older Recharged, which says no `RR`, only older ones: a search
without `RR` lists only the games without one. A set's game meets its opponent whatever their `RR` (see "Meeting in
RANKED"). The server browser's log and `/admin`'s activity say "plays RANKED
by other rules" for a game left out so.

## Matches

| Route | |
|---|---|
| `GET /api/v1/players` | `{"recent": [...], "friends": [...], "requests": [...], "requests_sent": [...], "blocked": [...], "mii_friends": [...], "available_count": <n>}`: the last 10 players played a set with (finished or disputed, each once, the latest first; of a set of parties both of the other side; no co-op set), the player's friends and friend requests (see "Friends"), from 1.3.41 the players they blocked (see "Blocked players"), and Mii friends (see "Mii profiles"), and how many others are available (see "Available for random games"). Nobody else: up to 1.3.2 `online` listed who has Recharged open (by name, at most 100). Each is a player as in a sign-in, with `online`, `busy` (has a set to play), `activity` (while online: `launcher`, `game` or `match`, see "Activity"), `match` (in a match: its kind, see "Activity"), `game` (while online: the game their Recharged plays, `R4QE` and so on, see "Activity"), `last_online` (their last heartbeat in Unix seconds, `null` before the first), `friend` (the two are friends; up to 1.3.11 the player kept them as one), from 1.3.12 `request` (see "Friends"), and from 1.2.12 `screen` (while online: the screens their game shows, see "Activity"), `searching` (while online: they search for a random opponent) and `set` (while online: their set to play, or playing, else `null`: `{"stage", "challenger", "opponent", "games", "game", "coop"}`, its stage as in "Sets", whether they sent the challenge, the opponent's name (a partner's: their leader's, and the other leader's; in a co-op set the other player of the party), the games of its series, the game their game plays or last played, `null` when it doesn't say, and from 1.3.31 whether it is a co-op set, see "Co-op against the CPU"). `busy` counts a challenge waiting for an answer and a set that goes or plays, not a stopped one, a partner's too. From 1.3.3 `do_not_disturb` (they would refuse the player's challenge, see "Challenges"), from 1.3.41 `blocked` (the player blocked them). `party` (while online: their party is full, see "Parties"). |
| `GET /api/v1/players/search?q=<name>` | `{"players": [...]}`: the players a search for `q` finds by name, Discord username or friend code, as in `GET /api/v1/players` (see "Finding a player"); from 1.3.8. |
| `POST /api/v1/matches` | `{"opponent": "<Discord username>", "rule_set": <id>}`, or `"opponent_id": <player id>` instead of the name (a Mii player only by id): a challenge, 201. Instead of a rule set, `"rules": {…}` (see "Rules") and `"name"`, the preset they come from (1 to 48 characters; `Custom` without one): the match's `rule_set` then is that name; 400 for rules the game doesn't have. `"discord_friend": true` when the challenger's Discord says the two are friends there (from 1.3.3). `"ready_check": true`: every computer of the set answers before it goes, from 1.3.33 (see "Ready checks"). `"uneven": true`: the game plays two against one, from 1.3.39, also in the accept, the rematch and `…/ready-check` (see "Two against one"). `"viewable": true`: the player lets anyone watch the set, from 1.3.49, also in the accept, the rematch and `…/ready-check` (see "Viewable sets"). 404 for nobody of that name, 409 when either already has a match to play, or the opponent doesn't have Recharged open, is playing a match (see "Activity") or takes no challenge from the player (see "Challenges"); a party's refusals with a `code` (see "Sets of a party"). `{"coop": true, "rule_set": <id>}` (or `"rules"` and `"name"`), without an opponent: a party's co-op set against the CPU, from 1.3.31 (see "Co-op against the CPU"). |
| `GET /api/v1/matches/current` | `{"match": …, "search": …, "party": …, "poll_interval": 2, "server_time": <unix seconds>}`: the match still to be played, or the last one that ended within the hour, or `null` (a partner's too, see "Sets of a party"); the player's search (see "Random opponents") and party (see "Parties"); `poll_interval` is how soon to ask again (2 while the set waits for its players or the player searches, 10 while they play, 5 otherwise; at most 2 while the player has a party, a local player 2 or invites) |
| `GET /api/v1/matches/<id>` | The match `<id>` as the player sees it, one of its leaders or partners (from 1.3.30); 404 for one not theirs |
| `POST /api/v1/search`, `DELETE /api/v1/search` | Search for a random opponent, and stop (see "Random opponents") |
| `POST /api/v1/matches/<id>/accept`, `…/decline` | The challenged player's answer; the accept of a rematch whose turn is theirs may say `{"stadium": "<stadium>"}`, see "Turns"; `"uneven": true` as in a challenge; `"viewable": true` lets anyone watch the set too, from 1.3.49, see "Viewable sets" |
| `POST /api/v1/matches/<id>/cancel` | Either player (of a set of parties, either leader), before the result |
| `POST /api/v1/matches/<id>/ready-check` | `{"ready": true}` or `false`: the player's computer answers the set's ready check, from 1.3.33; see "Ready checks" |
| `POST /api/v1/matches/<id>/ready-to-play` | `{"ready": true}` or `false`: the launcher's Ready to play!, see "Sets" |
| `POST /api/v1/matches/<id>/ready` | `{"profile_id", "rules_hash"}`: the game's, see below |
| `POST /api/v1/matches/<id>/report` | `{"games": [...]}`, see below |
| `POST /api/v1/matches/<id>/forfeit` | `{"games": [...]}`: the player gives the playing set up, see "Forfeit"; 409 for a co-op set |
| `POST /api/v1/matches/<id>/rematch` | After a set that was played (finished, a forfeit too, or disputed): the same opponent and rules again, `{"stadium": "<stadium>"}` from the player whose turn it is; see "Sets" and "Turns". A co-op set's leader plays it again at once (see "Co-op against the CPU"). `"ready_check": true` asks every computer again, from 1.3.33 (see "Ready checks") |

A match as the player sees it:

```json
{"id": 12, "state": "accepted", "side": "challenger",
 "opponent": {"id": 8, "name": "Sam", "avatar_url": "…", "mii_data": null,
              "discord": "sam", "account": "discord", "friend_code": null,
              "wfc": [{"profile_id": 1000000001, "game": "R4QE", "friend_code": "…", "mii": "Sam"}],
              "mariostrikers": null, "country": "CH"},
 "you_mariostrikers": {"rank": "Gold I", …}, "you_country": null,
 "rule_set": "Competitive", "rules": {…}, "rules_hash": "…",
 "paired": false, "reported": false, "winner": null, "games": [], "created_at": 1792771200,
 "stage": "open", "reason": null, "you_ready": true, "opponent_ready": false,
 "opponent_online": true, "go_at": null, "playing_at": null, "rematch_of": null,
 "first_pick": "you", "random": false, "forfeited_by": null, "forfeited_at": null,
 "tournament": null, "local_players": {"you": 1, "opponent": 1},
 "uneven": false, "viewable": false, "coop": false, "coop_result": null, "ready_check": null}
```

`local_players` are the players at each side's computer: 2 with a local
player 2, else 1 (see "Parties").

`uneven` marks a set of two against one, from 1.3.39 (see "Two against
one").

`coop` marks a co-op set, from 1.3.31, and `coop_result` is a finished one's
`players`, `cpu` or `draw`, else `null` (see "Co-op against the CPU").

`ready_check` is the set's ready check, from 1.3.33, `null` for a set
without one (see "Ready checks").

A set with a party of two (see "Sets of a party") also has `team`, from
1.3.30:

```json
"team": {"you": "partner", "games": 4,
         "partner": {"id": 5, "name": "Kim", …, "wfc": […], "online": true},
         "opponent_partner": {"id": 9, "name": "Max", …, "online": true}}
```

`you` is `leader` or `partner`, the player's place on their side. `partner`
is the other player of their party (a partner's is their leader), and
`opponent_partner` the other side's partner, each as `opponent` is, with
`online`; a side with a local player 2 has none. `games` counts the games that
meet for the set, 3 or 4. A set without a party of two has no `team`: one
against one, or players with a local player 2, which `local_players` shows.

`opponent.mariostrikers` and `you_mariostrikers` are the two players' ranks
and titles on mariostrikers.gg (see "mariostrikers.gg"), from 1.3.8: the
game shows them on the set's RANKED screens. `opponent.country` and
`you_country` are their flags (see "Countries"), `null` without one, from
1.3.24: the game shows them beside the names there.

`first_pick` is the set's turn (see "Turns"), `you` or `opponent`; `null` for
a tournament's set and for sets from servers before 1.3.3.

`tournament` is `{"id", "name", "set", "side", "round", "games", "home_wins",
"away_wins"}` for the match of a
tournament's set ([tournaments.md](tournaments.md)), `null` otherwise.

`forfeited_by` is `you` or `opponent` for a set one of them gave up (see
"Forfeit"), with `forfeited_at` in Unix seconds; `null` otherwise.

`random` marks a challenge a search sent (see "Random opponents"). `state` is
`challenged`, `accepted`, `declined`, `cancelled`, `expired` (a challenge
unanswered for 10 minutes, a random one for 30 seconds, a ready check for
60 seconds, a stopped set nobody is ready for after 10 minutes, or an
accepted match unchanged for 2 hours),
`dissolved` (a player closed Recharged, or the set was broken off, see
"Sets"), `finished` or `disputed`. Each player has one match to play at a
time: a challenge waiting for its answer, or a set that goes or plays. A
stopped set (`open`, see "Sets") keeps nobody from another one.

### Sets

A match is a **set**: the series both players play by its rules. `stage`
says where it is, and older launchers and games, which only know `state`,
still work:

| `stage` | `state` | |
|---|---|---|
| `invited` | `challenged` | Waiting for the challenged player's answer; the challenge is the challenger's **Ready to play!** |
| `open` | `accepted` | Both are in, but one took **Ready to play!** back (`you_ready`, `opponent_ready`) or the set waits for it again |
| `go` | `accepted` | Both are ready (`go_at`): both launchers start their games |
| `playing` | `accepted` | The games found each other in RANKED (`playing_at`) |
| `finished`, `disputed` | the same | The result |
| `dissolved` | `declined`, `cancelled`, `expired` or `dissolved` | Ended without a result; `reason` is the state |

- The accept is the challenged player's Ready to play!: with the
  challenger's, the set goes at once. Either may take theirs back before
  the games met (`open`) and press it again; their game, if it said it is
  ready, then counts as not ready until it says so again.
- From 1.3.15 taking it back after the games met sets the set back too, as
  long as no game of it began (neither player's game reported a match since
  they met, and no series was reported): a game that stopped on its way to
  the match (a popup in the search or the draft) lets the other game leave
  its search at once, instead of searching until the set is broken off.
  Once a game began, the reports and the rules below end the set.
- A set whose games haven't met 5 minutes after the go waits for Ready to
  play! again.
- A set that stopped before its games met (`open`: a player took Ready to
  play! back, left the search or the games never met) keeps neither player
  from another set: a challenge, an accept or a search of either calls it
  off (`cancelled`), and nobody ready for it for 10 minutes ends it
  (`expired`). The launchers and games of 1.2.0 call it off at once when
  their player leaves the search, closes the game or answers **Not now**.
- A player without a heartbeat for 60 seconds has closed Recharged: their
  sets without a report of theirs end (`dissolved`), unless the other
  player's report settles them (see "Results"). So a challenger set
  lasts while both have Recharged open, and only a player with Recharged
  open can be challenged. A partner's set ends the same way while no
  leader reported it (see "Sets of a party").
- A playing set with a game that stopped saying it is ready (below) 60
  seconds ago (a partner's too), and that neither player reported, was
  broken off: it ends without a result (`dissolved`), even while both have
  Recharged open. A set with one report waits for the other's, 5 minutes at
  most, or until the other player closed Recharged, or (when the report's
  last game broke off) until the other's game has not said it is ready for
  25 seconds: then the one report settles it (see "Results"), or it ends
  without a result when nothing in it counts. The 60 seconds outlast a
  game's call that failed while its match goes on; after a report of a game
  that broke off, that match is over. A game that closes during its set's
  match reports the series with that game broken off, so the set is settled
  at once.
- A game saying it is ready (below) counts as its player's Ready to play!,
  for launchers without the button; a partner's game doesn't, a partner has
  none.
- `rematch`: the first player to ask challenges the other with the ended
  set's rules (`rematch_of` names it); the other's **Rematch** accepts it,
  as their accept does. Only a set that was played has a rematch:
  `finished` (a forfeit too) or `disputed`; one that ended without a result
  (called off, expired, broken off) is refused (409), a new challenge plays
  it again. Its turn is the other player's (see "Turns").

### Turns

A set's turn (`first_pick`, from 1.3.3) is the player who drafts first in its
games, and who picked its stadium. The game puts that player on the side
that drafts first: at home with Defence priority (`fair_ball_contests`),
away without it, so with the side the first pick changes hands too.

- A challenge's turn is the challenger's (a search's, the searcher's): they
  set up its rules, the stadium among them.
- A rematch's turn is the other player's than the set it plays again
  (`first_pick` there; a set from before turns counts as the challenger's),
  whoever asks for it. So the turn goes back and forth while the two play
  on, and a new challenge gives it to its challenger again.
- The player whose turn the rematch is picks its stadium: `{"stadium": …}`
  (`random` or one of the stadiums of "Rules") with their **Rematch**, or,
  when the other asked first, with their accept (`…/accept` or their
  **Rematch**). The rules and `rules_hash` change to it; the other rules stay
  the ended set's. Without a stadium (older games) the ended set's stays.
  A stadium from the other player is refused (403), one the rules don't
  have too (400).

### Meeting in RANKED

Once the match is accepted, the port says every 10 seconds that its game is
ready: logged in to WFC as `profile_id`, one of the player's profiles, and
applying the rules with `rules_hash`. Readiness lasts 30 seconds without being
said again, so a game that went away stops being kept. A partner's game says
it too, for its own seat (see "Sets of a party"). The answer is `{"paired",
"replaced"}`: `paired` once all the set's games are ready (2, 3 or 4), and
the set's stage is then `playing`. A player has one game in a set: when
another of their games (another WFC profile) says it is ready while the first
still is, the newer one takes the set, and the one it replaced is answered
`replaced` and leaves it; until it stops saying it is ready, its search lists
nobody and nobody's lists it. The games go on saying it while they play the
set; `matches.home_game_ready_at` and `away_game_ready_at` keep the last time
each did (`home_partner_game_ready_at` and `away_partner_game_ready_at` the
partners'), even when the answer was a 409 (such as a WFC login the server
lost while the match goes on). For two minutes after a start of the server no
set ends because someone was not heard from: nobody was while it was gone.

While a game is ready, RANKED in WFC Central works differently for it
([login.md](login.md), "Server browser"): its search lists nobody until all
the set's games are ready, then only the set's other games (whatever region
group the game puts them in, and whichever version they are), and nobody
else's search lists any of them. A set's
games don't count on the RANKED boards ([gamestats2.md](gamestats2.md),
"`put2.asp`").

### RANKED queue

From 1.3.43 a player can wait for a RANKED match while they do something
else (a match against the computer, a Strikers 101 lesson, the menus, only the
launcher): `POST /api/v1/ranked/queue` with `"game"`, the first four
characters of their game's id, and `"via"` where they join from (`game`, the
default, `launcher`, or `notice`: a notice that someone waits). As for RANKED,
only without a party (409 `in_party`) and without a set to play (409: a
challenge waiting for its answer, a set that goes or plays, or a tournament's
with a player ready for it). A set the player has reported no longer counts,
and their stopped sets are called off, as another set calls them off. Where
RANKED needs Discord, 403 `ranked_needs_discord` for a player without it and
403 `mariostrikers_profile` for one the site has no profile for. A search for
a random opponent stops. Joining again keeps the player's place. Joining with
`notice` (TAKE IT) is the player's yes to the match with whoever waits: their
side of the offer is accepted at once, and only the other player is still
asked. When whoever waited has left or found another match by then, the player
waits alone: the answer says so (`notice` `already_gone`), and their game or
launcher asks whether they stay, by joining again as `game` or `launcher`, or
leave. `DELETE /api/v1/ranked/queue` leaves it (204); `?for=cup` says what for
(the game leaves it for the cup, a Striker Challenge, a match of two players
at one computer or the game's own RANKED search, `cup`, `challenge`, `local`,
`ranked`), which only the reports read.

The server puts the two who waited longest together in an offer, at once when
a second player joins (with RANKED by skill on, the two closest in ELO: see
below). Nobody is offered whose game is in a match other than
against the computer or a Strikers 101 lesson (`Recharged-Match` `cpu` or
`training`; see "Activity"), in the game's own online matchmaking or match,
with a challenge waiting, nor somebody they blocked or who blocked them. Both
answer within 30 seconds (a player who took a notice has already): `POST
/api/v1/ranked/queue/answer` with `{"accept": true}` or `false` (not now: the
player leaves the queue). Once both accepted, their games go to RANKED by
themselves and say every few seconds that they are online, as a set's do
("Meeting in RANKED"): `POST /api/v1/ranked/queue/ready` with
`{"profile_id", "met"}` (`met`: the game is connected to the opponent's),
answered `{"paired", "opponent_profile"}`: the opponent's WFC profile once
both are ready, `null` before. The two meet in RANKED as a set's games do, but
their match is RANKED: it counts on the boards and goes to mariostrikers.gg as
any other. The stay in the queue ends (`played`) once a game of theirs plays a
RANKED match.

When the opponent declines, doesn't answer, closes Recharged, meets somebody
else in RANKED on the way, or their game doesn't reach the search within 150
seconds, the other player waits again with their place and is told so
(`notice` `opponent_gone`); when both games reached the search but found no
connection, both wait again (`no_connection`) and are not put together for 5
minutes. Games that met have no such limit: they choose their teams. Whoever
didn't answer leaves the queue (`unanswered`), as whoever declined does
(`declined`), and whoever never reached the search (`not_arrived`). A player
who closed Recharged (`gone`), started a set or joined a party (`left`) leaves
it too. The queue moves on with every request to the server.

When the match falls through after the games met and before it started, the
games say so: `POST /api/v1/ranked/queue/failed` with `{"why"}`, answered as
joining is. Both then wait again with their places, told why, and are not
put together for 5 minutes; when both games say it, the first counts.

| `why` | meaning | this player | the opponent |
| --- | --- | --- | --- |
| `declined` | the player turned the connection down on the game's own screen | `turned_down` | `opponent_gone` |
| `opponent_declined` | the opponent did | `opponent_gone` | `turned_down` |
| `unanswered` | the player didn't answer there in time | leaves the queue (`unanswered`) | `opponent_gone` |
| `opponent_unanswered` | the opponent didn't | `opponent_gone` | nothing: their game says `unanswered` |
| `lost` | the connection was lost | `no_connection` | `no_connection` |

With every `notice`, the player's game or launcher asks whether they stay in
the queue (it joins again, which keeps their place) or leave it. The notice
stands until they say, or until their next offer; meanwhile they wait on.

From 1.3.44, with **RANKED by skill** switched on (see "RANKED by skill"), the
queue puts together only players whose ELOs on mariostrikers.gg are near: no
further apart than the wider of their two windows, 100 for a player who has
waited less than 2 minutes, then 200, 300, 400 and 500, each 2 minutes later,
and anybody once one of them has waited 10 minutes. A player whose ELO the
server doesn't know meets anybody. Of the players who may meet, the two
closest in ELO are put together first, then those with an ELO unknown, each
time the longest waiting first: a player whose nearest opponent is far waits
on while a closer pair plays. Switched off, the queue goes by the wait alone.
The server's log has both ELOs with each offer.

`GET /api/v1/matches/current` (and the queue's routes) has `ranked_queue`:
`{"since", "via", "state", "offer", "notice"}`, `state` `waiting`, `offered`
(answer the offer) or `going` (both accepted), `offer` `{"expires_in",
"accepted", "opponent_accepted"}` while there is one (`expires_in`: seconds
left to answer, or for the games to meet); `null` outside the queue. For a
minute after a stay ended, `ranked_queue_ended` says how: `{"outcome",
"left_for", "secs_ago"}`, `outcome` `played`, `left`, `declined`,
`unanswered`, `gone` or `not_arrived`. `ranked_waiting` is `{"count",
"since"}` while others wait in the queue without an offer (how many, and
since when the longest of them waits), else `null`: it says somebody waits,
never who, and only counts players this one would be put together with
(RANKED by skill too, as if they joined now), not those who have a `notice`
to answer first. The answer asks again within 2
seconds while the player has an offer.

From 1.3.44 a request may say how the player's game would search RANKED:
`Recharged-Ranked-Search: <AP> <RR>`, its online version word and the rules
it plays RANKED by (`RR` 0, or left out, for the game's own). These answers
then also have `ranked_searching`: `{"count", "since"}` while others are in
the game's own RANKED search for one player whom that search would meet there
now (how many, and since when the longest of them searches), else `null`. It
counts the games the server browser would list for such a search, whose WFC
login says it searches too: none kept for a set, none of the player's own or
of somebody they blocked or who blocked them, and only those of players
RANKED is for ("RANKED needs Discord"). So a player of an older Recharged, or
anyone who searches RANKED from the game's own menus, shows beside the queue:
TAKE IT sends the player's game into that search, where the two meet as any
two RANKED players do (by skill once their windows reach each other, within
a minute of their searches: `ranked_searching` doesn't go by skill), and a
queued player leaves the queue for it (`?for=ranked`). Without the header
there is no `ranked_searching`.

With `RANKED_QUEUE_WEBHOOK`, a Discord channel's webhook, the channel hears
when someone starts waiting and nobody else waits: "Someone is waiting for a
RANKED match. Open Recharged and take it!", never who, at most once in 15
minutes, without mentions. A player who took a notice too late counts once
they stay.

Every stay in the queue is kept (`ranked_queue`, with how it ended) and every
offer (`ranked_offers`: when each player accepted, when the games went, how
it ended: `played`, `declined`, `unanswered`, `left`, `gone`, `not_met`, and
once the games met `refused` (the connection turned down) or `lost`); the log
says each step under the target `ranked_queue`. From 1.3.44 the dashboard's
**Matchmaking** page shows the queue and its last day ([install.md](install.md#diagnosing-matchmaking)).

### RANKED needs Discord

With Discord sign-in, RANKED outside a set is for Discord players: a ranked
search by a game in no set lists only the games whose WFC profile plays for a
player who signed in with Discord (`player_wfc_profiles`), and a game whose
player has none finds nobody. With `MARIOSTRIKERS_API_KEY` the player also
needs their profile on mariostrikers.gg, which rates the RANKED results (see
"mariostrikers.gg"): a game whose Discord player the site has no profile for,
or has not answered for yet, is left out the same way, until a login reaches
the site. While the site fails before its first answer for a player, RANKED
goes on. A test player counts while test sign-in is on.
The games of a set meet as above, whoever their players are, and a lookup of
one host (a friend's game) is no search. The server browser's log and
`/admin`'s activity say "has no Discord, which RANKED needs", or "has no
mariostrikers.gg profile (yet)", for a game left out so.
`RANKED_NEEDS_DISCORD=false` lets everyone meet in RANKED again.

### RANKED by skill

From 1.3.37 RANKED outside a set can match players by skill, once an owner
switches it on (see below): a ranked search
by a game in no set lists only the games whose player's ELO on
mariostrikers.gg (see "mariostrikers.gg") is near its own player's. Two
games meet when their ELOs are no further apart than the wider of their two
searches' windows: 100 for a search that began less than 15 seconds ago,
then 200, 300 and 400, each 15 seconds later, and anybody once a search has
gone on for a minute. So a player searching alone at either end of the
ladder still finds an opponent within a minute, and whoever has searched the
longer decides. A search begins with the first list its game asks for, and
is over once its game has asked for none in 20 seconds; the server keeps
these times in memory.

Hidden statistics hide nothing here: the server uses the ELO the site gives
it (see "mariostrikers.gg"). A game whose player's ELO the server doesn't know
(a server without the site's key, or the site not answered yet) meets
anybody, as before, and so does its search. The games of a set meet as above, whatever their ELOs. The
server browser's log and `/admin`'s activity say "its player's ELO 1400 is
more than 100 from the searching player's 1000 (RANKED by skill)" for a game
left out so. It is off unless an owner switches **RANKED by skill** on on
`/admin`'s Settings page (`PUT /admin/api/settings/ranked-by-skill` with
`{"enabled": true}`), which holds across restarts; switched off again, RANKED
lists as without it, from the next search on. From 1.3.44 the RANKED queue
goes by it too, with windows that widen more slowly (see "RANKED queue").

### Stadium preferences

From 1.3.47 each player likes up to three stadiums and dislikes up to three
(`players.stadiums_liked`, `players.stadiums_disliked`); the rest are neutral.
A RANKED match outside a set is then played in a stadium drawn by both
players' choices. How often a stadium comes up, against the others:

| | Weight |
|---|---|
| liked by both players | 4 |
| liked by one player | 3 |
| neutral, or liked by one and disliked by the other | 2 |
| disliked by one player | 1 |
| disliked by both players | 0 |

So nobody bans a stadium alone. Preferences belong to the player, whichever
of their WFC profiles or computers plays.

- `GET /api/v1/me/stadiums`: `{"liked": [...], "disliked": [...]}`, by the
  names of "Rules" (`stadium`).
- `PUT /api/v1/me/stadiums` with both lists saves them and answers them; 422
  for more than three in one, a stadium twice, or one RANKED doesn't have.
- `POST /api/v1/ranked/stadium` with `{"opponent": <WFC profile id>}` draws
  the stadium of a match against that profile's player (`{"stadium":
  "lava_pit"}`), anew at every ask. An opponent without a Recharged player is
  neutral about all of them.

The game that hosts the draft asks for the stadium once it knows its
opponent, and names it in the match's start, as it always did with its own
random pick, so the other game needs no new version. Without an answer in
time (or with a server or a host from before) the host's own random pick
stands. A fixed stadium of the official rules or of a Ranked Rush comes
first, and a set's stadium is its rules'.

### RANKED tickets

A RANKED draft outside a set sorts its two players by their ELO on
mariostrikers.gg, which each game sends the other in its draft entry. So that
a modified game cannot send another ELO than its player's, the server signs
it: a player's own standing (`GET /api/v1/wfc/{profile_id}/mariostrikers` for
one of their profiles) has their RANKED ticket and the key that checks it.

A ticket is 76 bytes: the WFC profile (u32), the ELO (i32, -1 for none, which
the game counts as 500), the Unix time it was signed at (u32), little-endian,
then the Ed25519 signature of `RRT1` followed by those 12 bytes. Each game
sends its own in its draft entry and checks the other's with the key that came
with its own: the signature, that the ticket's profile is the one DWC
connected it to, and that the two tickets were signed at most two minutes
apart. A game asks again every 30 seconds while in RANKED, so a ticket seen in
an earlier draft is soon too old. Any check failing, both games leave the
draft.

Before the site's first answer for the player the ELO is unknown, not
missing: the answer has no ticket then, and the game asks again. When the site
fails before it answered, the ELO counts as none until it answers, so that
RANKED goes on while the site is down. A player without Discord has no ELO: a
ticket with -1. `RANKED_TICKET_KEY` holds the
key's seed; the log says its public key at start. Without it the server makes a
key once and keeps it in the database.

### Results

After the series, each game reports what it saw, game by game:

```json
{"games": [{"my_score": 3, "opponent_score": 1, "my_captain": "mario",
            "opponent_captain": "bowser", "stadium": "the_palace"}]}
```

A report holds 1 to `games` games (the whole series, decided or not, e.g.
when it ended early); captains and stadiums are lowercase names.

A game also says what the game's results screen showed of each team besides
the goals (Recharged 1.2 from 2026-12-03 on, servers from 1.3.16):
`"my_stats"` and `"opponent_stats"`, both or neither, each `{"shots_on_goal",
"skillshots", "hits", "steals", "mega_strikes", "mega_strike_goals",
"possession"}`: the counts (below 1000, no more Mega Strike goals than Mega
Strikes) and the hundredths of a second the team had the ball (below an
hour; the screen shows each team's share). They don't count for the result,
and two reports agree whatever their stats. A server before 1.3.16 refuses
them (422 for the unknown fields); the games then report without them.

A game that broke off (a player left or lost the connection; 1.2.0 games from
2026-11-03 on) is the report's last, with its score then, `"interrupted":
true` and `"played"`, how much of its clock went (0 to 1). It counts at that
score once a third of it was played and a goal was scored: a third of its
clock, or for a goal limit, a third of the goals by the leader (first to 10:
4). A 0-0 that broke off never counts. A server before 1.2.8 refuses such a
report; the games then report the series without it.

The second report settles the match: `finished` with the series' winner (more
of the counting games won; `winner` is `you`, `opponent` or `draw`) when both
saw the same games (a broken-off game's `played` may differ a little), no
result (`dissolved`) when nothing counts, and `disputed` when they saw
different games. A player reports once. The view then shows the player's own
report as `games`. When the other player closed Recharged, their game went
quiet for 25 seconds after a report whose last game broke off, or 5 minutes
pass without their report, the one report settles the set the same way.

In a set of parties the leaders' games report for their sides; a partner's
report is refused (`not_leader`, 403), and a partner sees the result as their
leader does (see "Sets of a party").

### Forfeit

A player who leaves the set's match on purpose gives the set up: their game
sends `POST /api/v1/matches/<id>/forfeit` with the games played to the end
before (`{"games": [...]}` as in a report, none during the first game). It is
taken only while the set is `playing` (accepted, and the games met in
RANKED) and the player has not reported it; 409 otherwise (`invited`, `open`
and `go` have no match to leave, and a set with a result is over), 404 for a
match not the player's, 400 for games that don't fit the series. The set is
`finished` at once with the opponent as `winner`, whatever the games' score;
the games are the player's report. The answer is the match as the player
sees it, with `forfeited_by: "you"`. The opponent's report that still comes
is kept (200, the match as they see it) but changes nothing: it can't
dispute the set. Otherwise it is a finished set the opponent won, like any
other (recent opponents, rematch; its games stay off the RANKED boards as
every set's do). An older server answers 404: the game then leaves the set
as before, and it ends as a set broken off.

In a set of parties a leader gives the set up for their side; a partner's
forfeit is refused (`not_leader`, 403).
