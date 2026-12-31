// The admin dashboard. Every page under /admin is this script: it shows the
// section for its path, polls that section's JSON and renders it. Everything
// is built with DOM calls, so values from the server are never parsed as
// HTML.
'use strict';

const POLL_MS = 5000;
// SERVER_LABEL (e.g. DEV), which the server puts in the header, before every
// tab title.
const LABEL = document.getElementById('server-label')?.textContent;
// Transactions per second kept for the sparkline: 5 minutes of polls.
const HISTORY = 60;
// NETWORK_PERSISTENT_* (docs/gamestats2.md, "Categories").
// The two boards every game puts and reads; the EU categories count on them
// (docs/gamestats2.md, "Categories").
const CATEGORIES = ['Season', 'Striker of the day'];
// The board that starts every day; the season's starts every week
// (docs/gamestats2.md, "Seasons").
const DAILY_BOARDS = new Set([1]);
// DWCRnkRegion.
const REGIONS = { 1: 'JP', 2: 'US', 4: 'EU', 8: 'KR' };
// DWC's status in GPCM's \status\ (docs/login.md, "Mutual friends"): what
// the game is doing online, with its badge tone and what it means.
const STATUSES = {
  0: ['Offline', null, 'Not logged in to WFC'],
  1: ['In the online menus', 'good', 'Logged in to WFC, neither searching nor playing'],
  2: ['In a match', 'accent', 'Playing an online match'],
  3: ['Searching RANKED', 'warning', "In the game's RANKED search, for anybody"],
  4: ['Looking for friends', 'warning', 'Searching for a match among friends'],
  5: ["Joining a friend's room", 'warning', 'Joining the friend match another player hosts'],
  6: ['Hosting a friend room', 'warning', 'Its game hosts a friend match: friends join its room'],
};
// A Recharged set's match by the set's kind (docs/profiles.md, "Matches"):
// unranked, as its games report it, though they meet in RANKED's search.
const SET_MATCHES = {
  challenge: ['In a friend match', 'a challenge or a rematch'],
  random: ['In a random match', 'from a search for a random opponent'],
  tournament: ['In a tournament set', "a tournament's set"],
  coop: ['In a co-op match', 'co-op against the CPU'],
};
// A finished co-op set's result as the Matches table names its winner.
const COOP_RESULTS = {
  players: (match) => `${match.challenger} & ${match.challenged}`,
  cpu: () => 'CPU',
  draw: () => 'Draw',
};
// A login's status as STATUSES names it, a match by whom it is with (the
// game matches with anybody only for RANKED; friends meet in a room one of
// them hosts; a Recharged set's games search as for RANKED, but the server
// lets each find only the set's other games), and a hosted room with who is
// in it.
function statusOf(online) {
  const [name, tone, about] = STATUSES[online.status] || ['Logged in', 'good', 'Logged in to WFC'];
  if (online.matchmaking === 'set' && online.set) {
    const id = online.set.match_id;
    if (online.status === 3) return ['Finding its set opponent', tone, `Set ${id}: in the game's RANKED search, which finds only the set's other games`];
    if (online.status === 2) {
      const [setName, kind] = SET_MATCHES[online.set.kind] || ['In a set', 'a Recharged set'];
      return [setName, tone, `Playing set ${id}, ${kind}: unranked`];
    }
  }
  if (online.status === 2 && online.matchmaking === 'anybody') return ['In a RANKED match', tone, 'Playing a RANKED match against anybody'];
  if (online.status === 2 && online.matchmaking === 'friends') return ['In a friend match', tone, 'Playing a match with friends'];
  if (online.status === 6 && online.room_players >= 2) {
    const friends = online.room_players - 1;
    return [name, 'accent', `${online.room_players} players in the room: the host and ${friends} ${friends === 1 ? 'friend' : 'friends'}`];
  }
  return [name, tone, about];
}
// A profile not logged in to WFC whose Recharged player has the launcher or
// game open (docs/profiles.md, "Activity"), with its badge tone.
const RECHARGED = {
  launcher: ['In the launcher', 'accent', "Recharged's launcher is open; its game is not logged in to WFC"],
  game: ['In the game', 'accent', "Recharged's game runs; it is not logged in to WFC"],
  match: ['In a match', 'accent', "Recharged's game plays a match without WFC"],
};
function rechargedOf(recharged) {
  const [name, tone, about] = RECHARGED[recharged.activity] || RECHARGED.launcher;
  const doing = recharged.match_kind ? `${recharged.match_kind} match` : recharged.screen ? `screen ${recharged.screen}` : null;
  return [name, tone, doing ? `${about} (${doing})` : about];
}
// The players in a room a login hosts, as a short note; '' for none.
function roomNote(online) {
  return online.status === 6 && online.room_players >= 2 ? `${online.room_players} players in the room · ` : '';
}
// DWC's dwc_mtype in a session's heartbeat (dwc_match.h), with its badge
// tone. A session without one is not matchmaking.
const MATCH_TYPES = {
  0: ['Ranked search', 'warning'],
  1: ['Searching friends', 'warning'],
  2: ['Hosting friends', 'accent'],
  3: ['Joining a friend', 'accent'],
};
// DWC's match commands (dwc_match.h), with their badge tone.
const MATCH_COMMANDS = {
  0x01: ['Reservation', 'accent'],
  0x02: ['Reservation accepted', 'good'],
  0x03: ['Reservation declined', 'serious'],
  0x04: ['Asked to wait', 'warning'],
  0x05: ['Reservation cancelled', 'serious'],
  0x06: ['Address sent', 'accent'],
  0x07: ['New player', 'accent'],
  0x08: ['Close requested', null],
  0x09: ['Closed', null],
  0x0a: ['Connection closed', null],
  0x0b: ['Prior reservation', 'accent'],
  0x0c: ['Cancel', 'serious'],
  0x0d: ['Cancel sync', null],
  0x0e: ['Cancel sync ack', null],
  0x0f: ['Cancel ack', null],
  0x10: ['Host closed a guest', null],
  0x11: ['Poll timeout', 'warning'],
  0x12: ['Poll timeout ack', null],
  0x13: ['Host blocks guests', 'warning'],
  0x20: ['Friend accepted', 'good'],
  0x40: ['Guest waiting', null],
  0x41: ['Host keepalive', null],
};
// The RANKED queue (docs/profiles.md, "RANKED queue"): Recharged's own,
// in the database, not in the games' WFC sessions. An entry's state, with
// its badge tone.
const QUEUE_STATES = {
  waiting: ['Waiting', 'warning'],
  offered: ['Offered a match', 'accent'],
  going: ['Going to RANKED', 'good'],
};
const QUEUE_VIA = { game: 'from the game', launcher: 'from the launcher', notice: 'from a notice that someone waits' };
// Why nobody is put together with a waiting player now.
const QUEUE_HELD = {
  quiet: 'Recharged not heard from: leaves at the next sweep',
  match: 'In a match: not offered until it ends',
  online: 'In the game’s own online matchmaking or match',
  challenged: 'A challenge waits for an answer',
};
// What a player who waits again is asked about, whether they stay.
const QUEUE_NOTICES = {
  already_gone: 'Asked whether to stay: whoever waited was gone',
  opponent_gone: 'Asked whether to stay: the opponent fell through',
  turned_down: 'Asked whether to stay: turned the connection down',
  no_connection: 'Asked whether to stay: the games found no connection',
};
// How a stay in the queue ended, with its badge tone; `played` here is a
// RANKED match with somebody else (the offer's own is the offer's event).
const QUEUE_LEFT = {
  played: ['Left: RANKED with another', 'good'],
  left: ['Left the queue', null],
  declined: ['Declined the offer', 'warning'],
  unanswered: ['Didn’t answer the offer', 'warning'],
  gone: ['Closed Recharged', null],
  not_arrived: ['Never reached the search', 'critical'],
};
// How an offer ended, with its badge tone.
const OFFER_OUTCOMES = {
  played: ['Offer played', 'good'],
  declined: ['Offer declined', 'warning'],
  unanswered: ['Offer not answered', 'warning'],
  left: ['Offer ended: a player left', null],
  gone: ['Offer ended: Recharged closed', null],
  not_met: ['Offer ended: games didn’t meet', 'critical'],
  refused: ['Offer ended: connection turned down', 'warning'],
  lost: ['Offer ended: connection lost', 'critical'],
};
const SEVERITY = ['good', 'warning', 'serious', 'critical'];
// tracing's levels, as the log files write them, with their badge tone.
const LEVELS = {
  ERROR: ['Error', 'critical'],
  WARN: ['Warning', 'warning'],
  INFO: ['Info', null],
  DEBUG: ['Debug', null],
  TRACE: ['Trace', null],
};
// What a rule set can hold (src/profiles/rules.rs), with the names players
// know.
const TWEAK_NAMES = {
  fair_ball_contests: "Defender's priority",
  fast_terrain: 'Fast terrain',
  mirror_match: 'Mirror match',
  no_mega_strikes: 'No Mega Strikes',
  thunder_island_walls: 'Thunder Island walls',
};
// The game's cheats as its settings screen names them.
const STADIUM_CHEAT_NAMES = {
  none: 'None',
  secure_stadiums: 'Secure Stadiums',
  power_shortage: 'Power Shortage',
  high_voltage: 'High Voltage',
  field_tilt: 'Field Tilt',
  always_white_ball: 'Always White Ball',
};
const PLAYER_CHEAT_NAMES = {
  none: 'None',
  devastating_hits: 'Devastating Hits',
  safe_megastrike: 'Safe Megastrike',
  always_sidekick_skillshot: 'Always Sidekick Skillshot',
  classic_mode: 'Classic Mode',
};
const POWERUP_CHEAT_NAMES = {
  none: 'None',
  explosives: 'Explosives',
  freezing: 'Freezing',
  shells: 'Shells',
  giant: 'Giant',
  accelerator: 'Accelerator',
  peelin_out: "Peelin' Out",
  seek_and_destroy: 'Seek and Destroy',
  bombs_away: 'Bombs Away',
  super_captains: 'Super Captains',
  infinite: 'Infinite',
  no_power_ups: 'No Power-Ups',
};
const STADIUM_NAMES = {
  random: 'Random (the host picks)',
  battle_dome: 'The Battle Dome',
  bowser_stadium: 'Bowser Stadium',
  crater_field: 'Crater Field',
  crystal_canyon: 'Crystal Canyon',
  the_dump: 'The Dump',
  galactic_stadium: 'Galactic Stadium',
  konga_coliseum: 'Konga Coliseum',
  lava_pit: 'Lava Pit',
  pipeline_central: 'Pipeline Central',
  storm_ship: 'Storm Ship',
  the_palace: 'The Palace',
  thunder_island: 'Thunder Island',
  the_underground: 'The Underground',
  the_vice: 'The Vice',
  the_wastelands: 'The Wastelands',
  sand_tomb: 'Sand Tomb',
  the_classroom: 'The Classroom',
  unknown: 'Unknown',
};
// The captains and sidekicks a match report names (src/reports/report.rs).
const CAPTAIN_NAMES = {
  mario: 'Mario',
  bowser: 'Bowser',
  daisy: 'Daisy',
  donkey_kong: 'Donkey Kong',
  luigi: 'Luigi',
  peach: 'Peach',
  waluigi: 'Waluigi',
  wario: 'Wario',
  yoshi: 'Yoshi',
  bowser_jr: 'Bowser Jr.',
  diddy_kong: 'Diddy Kong',
  petey: 'Petey Piranha',
  unknown: 'Unknown',
};
const SIDEKICK_NAMES = {
  toad: 'Toad',
  koopa: 'Koopa',
  hammer_bro: 'Hammer Bro',
  birdo: 'Birdo',
  boo: 'Boo',
  dry_bones: 'Dry Bones',
  monty_mole: 'Monty Mole',
  shy_guy: 'Shy Guy',
};
// An online match's state (docs/reports.md, "Games and states"), with its
// badge tone.
const ONLINE_STATES = {
  in_progress: ['In progress', 'accent'],
  finished: ['Finished', 'good'],
  disputed: ['Disputed', 'warning'],
  abandoned: ['Abandoned', null],
};
// A game of an online match: whether its sides saw it the same.
const GAME_STATUSES = {
  agreed: ['Agreed', 'good'],
  disputed: ['Disputed', 'warning'],
  only_home: ['Home only', null],
  only_away: ['Away only', null],
};
const MODES = { ranked: 'Ranked', friends: 'Friends' };
const ENDINGS = { normal: 'Normal', disconnect: 'Disconnect', desync: 'Desync' };
// Why a series ended, as a Recharged build's end says (docs/reports.md,
// "Diagnostics"), with its badge tone.
const CAUSES = {
  decided: ['Decided', 'good'],
  desync: ['Out of sync', 'serious'],
  disconnect: ['Lost connection', 'warning'],
  offline: ['Went offline', null],
};
// The game's sync checks: the first one that failed in a desync.
const SYNC_CHECKS = { frame: 'Frame mismatch', checksum: 'Checksum mismatch', seed: 'Random seed mismatch' };
// How a game's GPCM login ended while its match was in progress.
const LEFT_HOW = {
  logout: 'logged out of WFC',
  closed: 'closed without logging out',
  lost: 'connection broke off',
  replaced: 'another login took over',
  banned: 'its console was banned',
  restart: 'did not come back after the server restarted',
};
// Why the NAT relay took a pair of games (docs/install.md, "NAT relay").
const RELAY_REASONS = {
  always: ['Every match', 'The relay is set to carry every match (NATNEG_RELAY=always)'],
  new_port: ['New port per address', "A game's router gives it a new public port for every address, so the other game's packets would not arrive"],
  failed_before: ['Failed without it', 'The same two addresses failed to reach each other directly in the last 24 hours'],
  failed_with_several: ['Failed with several', 'One of the two failed to reach three or more others directly in the last 24 hours, and they played a set of three or four computers'],
};
// How the NAT relay let a pair go.
const RELAY_ENDS = {
  idle: 'nothing came for a minute',
  replaced: 'a game began another match',
  restart: 'the server restarted',
};
// A Monitoring incident, with its badge tone.
const INCIDENTS = {
  desync: ['Out of sync', 'serious'],
  disconnect: ['Lost connection', 'warning'],
  left: ['Left WFC', 'warning'],
  offline: ['Went offline', null],
  abandoned: ['Abandoned', null],
};
// How a game's two desync dossiers differ (docs/reports.md, "Desync
// dossiers"), with its badge tone and what it means.
const DIVERGENCES = {
  path: ['Different code', 'serious', 'The games took the field from different places: they ran different code (only between sides of the same binary)'],
  value: ['Different value', 'serious', 'The same field, different bytes or size'],
  count: ['More fields', 'warning', 'The same fields, but one game took more'],
  none: ['Same fields', null, 'Every field the same: the random seed, or state outside the checksum'],
  missing: ['Not kept', null, 'A step one game did not keep whole'],
};
// DWC's error codes (dwc_error.h): 86420 is the matchmaking sequence (8),
// NAT negotiation (6), repeated failures (420).
const DWC_SEQUENCES = { 6: 'Login', 7: 'Friends', 8: 'Matchmaking', 9: 'Other' };
const DWC_PARTS = {
  1: 'GPCM (presence)',
  2: 'Persistent storage',
  4: 'QR2 (master server)',
  5: 'Server browser',
  6: 'NAT negotiation',
  7: 'Peer connection',
};
const DWC_KINDS = {
  1: 'out of memory',
  2: 'bad parameter',
  3: 'socket',
  9: 'unexpected',
  10: 'network',
  20: 'server',
  30: 'DNS',
  40: 'bad data',
  50: 'socket',
  60: 'bind',
  70: 'timeout',
  80: 'peer',
  100: 'too many connections',
  200: 'stats sign-in',
  210: 'stats load',
  220: 'stats save',
  410: 'other',
  420: 'repeated failures',
  430: 'server or client failure',
  600: 'closed',
  610: 'transfer header',
  620: 'transfer body',
};
// The login's NAS step (dwc_auth_interface.c): it shows 20100 when it cannot
// reach NAS, 20000 + the returncd NAS refused it with (docs/login.md), 23000 +
// an HTTP status other than 200, and 29000 or 29001 when the console's storage
// failed it. This server's NAS refuses with 103 and 120, never 110.
const NAS_ERRORS = {
  20100: 'NAS unreachable',
  20101: 'NAS answer unreadable',
  20103: 'NAS refused: bad request',
  20110: 'Service ended: another server’s NAS',
  20120: 'Console banned',
  29000: 'Console storage (NAND) failed',
  29001: 'Console storage (NAND) corrupt',
};
// The codes the game shows as the Wii not getting online
// (GetOnlineErrorPopup), its own connection's.
const NETWORK_ERRORS = [
  [50100, 50499],
  [51000, 51099],
  [51300, 51499],
  [52000, 52299],
];
// The game's session state when an error came (NetworkSession::mSessionState).
const PHASES = {
  none: 'Menus',
  login: 'Login',
  matchmaking: 'Matchmaking',
  prestart: 'Before kickoff',
  loading: 'Loading',
  in_game: 'In a game',
  game_end: 'After a game',
};
// Why a report was refused (src/reports/mod.rs).
const REFUSALS = { elsewhere: 'From another address', invalid: 'Invalid report' };
// A release by the first four characters of its game id (gsbrcd).
const RELEASES = { R4QE: 'US', R4QP: 'Europe', R4QJ: 'Japan', R4QK: 'Korea' };
// A match's state (docs/profiles.md, "Matches"), with its badge tone.
const MATCH_STATES = {
  challenged: ['Challenged', 'warning'],
  accepted: ['Accepted', 'accent'],
  finished: ['Finished', 'good'],
  disputed: ['Disputed', 'serious'],
  declined: ['Declined', null],
  cancelled: ['Cancelled', null],
  expired: ['Expired', null],
  dissolved: ['Dissolved', null],
};

const ICONS = {
  overview: 'M3 3h7v7H3zM14 3h7v7h-7zM14 14h7v7h-7zM3 14h7v7H3z',
  players: 'M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2M9 11a4 4 0 1 0 0-8 4 4 0 0 0 0 8zM22 21v-2a4 4 0 0 0-3-3.87M16 3.13a4 4 0 0 1 0 7.75',
  matchmaking: 'M5 12.55a11 11 0 0 1 14.08 0M1.42 9a16 16 0 0 1 21.16 0M8.53 16.11a6 6 0 0 1 6.95 0M12 20h.01',
  matches: 'M7 16V4M3 8l4-4 4 4M17 8v12M21 16l-4 4-4-4',
  monitoring: 'M22 12h-4l-3 9L9 3l-3 9H2',
  streams: 'M4.9 19.1a10 10 0 0 1 0-14.2M7.8 16.2a6 6 0 0 1 0-8.4M16.2 7.8a6 6 0 0 1 0 8.4M19.1 4.9a10 10 0 0 1 0 14.2M12 13a1 1 0 1 0 0-2 1 1 0 0 0 0 2z',
  stats: 'M18 20V10M12 20V4M6 20v-6M3 20h18',
  leaderboards: 'M6 9H4.5a2.5 2.5 0 0 1 0-5H6M18 9h1.5a2.5 2.5 0 0 0 0-5H18M4 22h16M10 14.66V17c0 .55-.47.98-.97 1.21C7.85 18.75 7 20.24 7 22M14 14.66V17c0 .55.47.98.97 1.21C16.15 18.75 17 20.24 17 22M18 2H6v7a6 6 0 0 0 12 0V2z',
  competitive: 'M4 22v-7M4 15V3h13l-3 6 3 6H4',
  tournaments: 'M3 4h6v5H3zM3 15h6v5H3zM9 6.5h3v11H9M12 12h4M16 9.5h5v5h-5z',
  database: 'M12 8c4.97 0 9-1.34 9-3s-4.03-3-9-3-9 1.34-9 3 4.03 3 9 3zM21 12c0 1.66-4 3-9 3s-9-1.34-9-3M3 5v14c0 1.66 4 3 9 3s9-1.34 9-3V5',
  logs: 'M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8zM14 2v6h6M16 13H8M16 17H8M10 9H8',
  settings: 'M4 21v-7M4 10V3M12 21v-9M12 8V3M20 21v-5M20 12V3M1 14h6M9 8h6M17 16h6',
  maintenance: 'M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z',
  keys: 'M21 2l-2 2m-7.61 7.61a5.5 5.5 0 1 1-7.78 7.78 5.5 5.5 0 0 1 7.78-7.78zm0 0L15.5 7.5m0 0 3 3L22 7l-3-3m-3.5 3.5L19 4',
  good: 'M20 6 9 17l-5-5',
  warning: 'M12 9v4m0 4h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z',
  serious: 'M12 9v4m0 4h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z',
  critical: 'M18 6 6 18M6 6l12 12',
  pending: 'M12 6v6l4 2',
  watch: 'M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8zM12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z',
  // Watch as a file: a page with Watch's eye on it.
  watchFile: 'M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8zM14 2v6h6M7.5 15s1.8-3 4.5-3 4.5 3 4.5 3-1.8 3-4.5 3-4.5-3-4.5-3zM12 16a1 1 0 1 0 0-2 1 1 0 0 0 0 2z',
  replay: 'M1 4v6h6M3.51 15a9 9 0 1 0 2.13-9.36L1 10',
  download: 'M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3',
  // A menu of more actions: three dots, one above the other.
  more: 'M12 5h.01M12 12h.01M12 19h.01',
};

// The sections, in the order of the server's PAGES (src/admin/mod.rs). An
// owner's section, in the server's OWNER_PAGES, shows to owners only, in the
// Owners group.
const SECTIONS = [
  {
    path: '/admin',
    name: 'Overview',
    icon: 'overview',
    intro: 'Every part of the WFC server at a glance.',
    api: 'overview',
    render: renderOverview,
  },
  {
    path: '/admin/players',
    group: 'Game',
    name: 'Players',
    icon: 'players',
    intro: 'The consoles that registered, their profiles with friend codes, and who is online.',
    api: 'players',
    render: renderPlayers,
    detail: renderPlayer,
  },
  {
    path: '/admin/matchmaking',
    group: 'Game',
    name: 'Matchmaking',
    icon: 'matchmaking',
    intro: 'The games online, and what each is doing in matchmaking.',
    api: 'matchmaking',
    render: renderMatchmaking,
  },
  {
    path: '/admin/matches',
    group: 'Game',
    name: 'Matches',
    icon: 'matches',
    intro: 'The series Recharged builds play online, ranked and with friends, as both games reported them.',
    api: 'matches',
    render: renderMatches,
    detail: renderMatch,
  },
  {
    path: '/admin/leaderboards',
    group: 'Game',
    name: 'Leaderboards',
    icon: 'leaderboards',
    intro: 'gamestats2: the scores players put, and who leads each board.',
    api: 'leaderboards',
    render: renderLeaderboards,
  },
  {
    path: '/admin/stats',
    group: 'Game',
    name: 'Stats',
    icon: 'stats',
    intro: 'What the characters did in the online games whose replays the server keeps, over any span of days, and those rows as CSV.',
    api: 'stats',
    render: renderStats,
    // Sums over many games: no need to ask every 5 seconds.
    pollMs: 60000,
  },
  {
    path: '/admin/competitive',
    group: 'Game',
    name: 'Competitive',
    icon: 'competitive',
    intro: 'Recharged profiles: the rules matches are played by, the players who signed in from the launcher, and their matches.',
    api: 'competitive',
    render: renderCompetitive,
    editor: true,
  },
  {
    path: '/admin/events',
    group: 'Game',
    name: 'Events',
    icon: 'tournaments',
    intro: 'What the server runs for the players: tournaments, whose sets are matches, and Ranked Rushes, RANKED standings of their own over a span of time.',
    api: 'events',
    render: renderEvents,
    editor: true,
  },
  {
    path: '/admin/monitoring',
    group: 'System',
    name: 'Monitoring',
    icon: 'monitoring',
    intro: 'How online matches go wrong: games out of sync, lost connections, games that left WFC mid-match, and reports the server refused.',
    api: 'monitoring',
    render: renderMonitoring,
  },
  {
    path: '/admin/streams',
    group: 'System',
    name: 'Streams',
    icon: 'streams',
    intro: 'The live streams and replays the server sends: who watches, what it uploads, and the limits and the stop switch, which owners set.',
    api: 'streams',
    render: renderStreams,
  },
  {
    path: '/admin/database',
    group: 'System',
    name: 'Database',
    icon: 'database',
    intro: 'PostgreSQL, where the server keeps its data: health, load and schema.',
    api: 'database',
    render: renderDatabase,
  },
  {
    path: '/admin/logs',
    group: 'System',
    name: 'Logs',
    icon: 'logs',
    intro: "The server's log files, one per day: read them here, or download a whole day.",
    api: 'logs',
    render: renderLogs,
  },
  {
    path: '/admin/settings',
    group: 'Owners',
    name: 'Settings',
    icon: 'settings',
    intro: "What the server tells and allows, at once and as easily turned back: the launcher's message and texture pack, test sign-in and the reports to mariostrikers.gg.",
    api: 'settings',
    render: renderSettings,
    owner: true,
  },
  {
    path: '/admin/maintenance',
    group: 'Owners',
    name: 'Maintenance',
    icon: 'maintenance',
    intro: "The daily maintenance that keeps the server's data tidy, and operations on the data that cannot be undone, which ask twice.",
    api: 'maintenance',
    render: renderMaintenance,
    owner: true,
  },
  {
    path: '/admin/keys',
    group: 'Owners',
    name: 'API keys',
    icon: 'keys',
    intro: 'Keys for the public API, what each may do, and every address that used it.',
    api: 'keys',
    render: renderKeys,
    owner: true,
  },
];

const integer = new Intl.NumberFormat();
const compact = new Intl.NumberFormat(undefined, { notation: 'compact', maximumFractionDigits: 1 });
// Exact below 10,000, then 12.9K.
const count = (value) => (value < 10000 ? integer : compact).format(value);
const percent = new Intl.NumberFormat(undefined, { style: 'percent', maximumFractionDigits: 1 });
const clock = new Intl.DateTimeFormat(undefined, { timeStyle: 'medium' });
const dateTime = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' });
// Calendar days, as the server sends them ("2026-10-15"): no time zone to shift them.
const calendarDay = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeZone: 'UTC' });
const hourMinute = new Intl.DateTimeFormat(undefined, { timeStyle: 'short' });
const weekdayDay = new Intl.DateTimeFormat(undefined, { weekday: 'short', day: 'numeric' });

// The page for this path: a section, or a row of one that opens a page of
// its own (/admin/matches/12).
const route = (() => {
  const path = window.location.pathname;
  const found = SECTIONS.find((candidate) => candidate.path === path);
  if (found) return { section: found, id: null };
  const row = path.match(/^(\/admin\/[a-z]+)\/(\d+)$/);
  const parent = row && SECTIONS.find((candidate) => candidate.path === row[1] && candidate.detail);
  return parent ? { section: parent, id: row[2] } : { section: SECTIONS[0], id: null };
})();
const section = route.section;

let timer = null;
let lastData = null; // For re-rendering on a click, between polls.
let previous = null; // The last transaction counters.
let samples = []; // { at, rate } for the sparkline.
let hover = null; // The pointer's position across the sparkline, 0 to 1.
let category = 0; // The board whose leaders are shown.
// The Monitoring timeline across polls: the column picked by the pointer or
// the keyboard (its start, in ms), whether the chart has the keyboard focus,
// and whether its table is open.
const timelineView = { column: null, focused: false, table: false };
let polls = 0; // Polls started, so a slow answer never replaces a newer one.

// --- DOM helpers ---------------------------------------------------------

function h(tag, props, ...children) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(props || {})) {
    if (value == null || value === false) continue;
    if (key === 'class') node.className = value;
    // The pages' policy (style-src 'self') drops style attributes: styles
    // are an object of properties, set through the CSSOM.
    else if (key === 'style') Object.assign(node.style, value);
    else if (key.startsWith('on')) node.addEventListener(key.slice(2), value);
    else node.setAttribute(key, value === true ? '' : value);
  }
  // Children nest freely (a cell's buttons, each a list of its own): append()
  // would write an inner list as its text.
  node.append(...children.flat(Infinity).filter((child) => child != null && child !== false));
  return node;
}

function svg(tag, attributes, ...children) {
  const node = document.createElementNS('http://www.w3.org/2000/svg', tag);
  for (const [key, value] of Object.entries(attributes || {})) node.setAttribute(key, value);
  node.append(...children);
  return node;
}

/** A button (or link, `tag`) with its icon and its `label`; `title`, after the
 * label, is its tooltip. `tone` colours it: 'watch' blue, 'replay' green. */
function actionButton(tag, props, name, label, title, tone) {
  return h(
    tag,
    { ...props, class: tone ? `button action-button ${tone}` : 'button action-button', title: title ? `${label}: ${title}` : label },
    icon(name),
    label,
  );
}

function icon(name) {
  return svg(
    'svg',
    { viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', 'stroke-width': '2', 'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true' },
    svg('path', { d: ICONS[name] || ICONS.pending }),
  );
}

// --- Formatting ----------------------------------------------------------

function bytes(value) {
  const units = ['B', 'kB', 'MB', 'GB', 'TB'];
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${unit > 0 && value < 10 ? value.toFixed(1) : Math.round(value)} ${units[unit]}`;
}

function duration(seconds) {
  const s = Math.max(0, Math.floor(seconds));
  const days = Math.floor(s / 86400);
  const hours = Math.floor((s % 86400) / 3600);
  const minutes = Math.floor((s % 3600) / 60);
  if (days) return `${days}d ${hours}h`;
  if (hours) return `${hours}h ${minutes}m`;
  if (minutes) return `${minutes}m ${s % 60}s`;
  return `${s}s`;
}

function since(iso, now) {
  return (now - Date.parse(iso)) / 1000;
}

/** A <time> that says how long ago, with the date on hover. */
function ago(iso, now) {
  if (!iso) return h('span', { class: 'sub' }, 'never');
  const seconds = since(iso, now);
  const text = seconds < 45 ? 'just now' : `${duration(seconds).split(' ')[0]} ago`;
  return h('time', { datetime: iso, title: dateTime.format(new Date(iso)) }, text);
}

function shortVersion(version) {
  return version.split(' ')[0];
}

// --- Building blocks -----------------------------------------------------

function table(columns, rows, empty) {
  if (!rows.length) return h('p', { class: 'empty' }, empty);
  return h(
    'table',
    null,
    h('thead', null, h('tr', null, columns.map((column) => h('th', { class: column.num ? 'num' : null, scope: 'col' }, column.label)))),
    h(
      'tbody',
      null,
      rows.map((row) =>
        h('tr', null, columns.map((column) => h('td', { class: column.class || (column.num ? 'num' : null) }, column.cell(row)))),
      ),
    ),
  );
}

/** A card holding a table, with an optional row of controls above it. */
function card(title, note, body, tools) {
  return h(
    'section',
    { class: 'card' },
    h('header', { class: 'card-head' }, h('h2', null, title), note && h('p', null, note)),
    tools && h('div', { class: 'card-tools' }, tools),
    h('div', { class: 'table-wrap' }, body),
  );
}

function banner({ level, title, detail }) {
  return h(
    'section',
    { class: 'status', 'data-level': level, 'aria-live': 'polite' },
    h('span', { class: 'status-icon' }, icon(level)),
    h('div', { class: 'status-text' }, h('strong', null, title), h('span', null, detail)),
  );
}

function unreachable(error) {
  return banner({ level: 'critical', title: 'Database unreachable', detail: error || 'No answer.' });
}

function tile(label, value, sub, ...extra) {
  return h(
    'article',
    { class: 'tile' },
    h('span', { class: 'tile-label' }, label),
    h('span', { class: 'tile-value' }, value),
    ...extra,
    h('span', { class: 'tile-sub' }, sub),
  );
}

/** Sends a change to the server. Returns its JSON answer, or throws with
 * the error it gives. */
async function send(method, path, body) {
  const response = await fetch(path, {
    method,
    headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
    body: body && JSON.stringify(body),
  });
  if (response.status === 401) window.location.reload();
  const answer = response.status === 204 ? null : await response.json().catch(() => null);
  if (!response.ok) throw new Error((answer && answer.error) || `HTTP ${response.status}`);
  return answer;
}

function badge(tone, text) {
  return h('span', { class: 'badge', 'data-tone': tone }, text);
}

/** How the database is doing, from its summary. */
function databaseHealth(db, now) {
  const issues = [];
  const usage = db.open_connections / db.max_connections;
  if (usage >= 0.9) issues.push(['serious', `Connections at ${percent.format(usage)} of max_connections`]);
  else if (usage >= 0.75) issues.push(['warning', `Connections at ${percent.format(usage)} of max_connections`]);
  const about = `PostgreSQL ${shortVersion(db.version)} · ${db.name} · up ${duration(since(db.started_at, now))}`;
  if (!issues.length) return { level: 'good', title: 'Database healthy', detail: about };
  issues.sort((a, b) => SEVERITY.indexOf(b[0]) - SEVERITY.indexOf(a[0]));
  return { level: issues[0][0], title: issues[0][1], detail: issues.slice(1).map((issue) => issue[1]).join(' · ') || about };
}

// --- Overview ------------------------------------------------------------

function serviceCard(target, { tone, status, facts, text, foot }) {
  return h(
    'a',
    { class: 'service', href: target.path },
    h(
      'div',
      { class: 'service-head' },
      h('span', { class: 'service-icon' }, icon(target.icon)),
      h('strong', null, target.name),
      badge(tone, status),
    ),
    text && h('p', { class: 'service-text' }, text),
    facts && h('dl', { class: 'service-facts' }, facts.map(([label, value]) => h('div', null, h('dt', null, label), h('dd', null, value)))),
    foot && h('p', { class: 'service-foot' }, foot),
  );
}

function renderOverview(data, now) {
  const content = data.content;
  const sections = SECTIONS.filter((target) => !target.owner || data.viewer.owner);
  let status;
  if (!content) {
    status = { level: 'critical', title: 'Database unreachable', detail: `The leaderboards are down with it. ${data.error || ''}` };
  } else {
    const health = databaseHealth(content.database, now);
    status = health.level === 'good'
      ? { level: 'good', title: 'Everything is running', detail: `${sections.length - 1} sections` }
      : health;
  }

  const cards = sections.filter((target) => target.path !== '/admin').map((target) => {
    // Files on the server's disk, there without the database too.
    if (target.path === '/admin/logs') {
      return serviceCard(target, {
        tone: null,
        status: 'Daily files',
        text: content ? target.intro : 'The database does not answer: the logs say why.',
        foot: 'One file per day (UTC), in LOG_DIR',
      });
    }
    if (!content) return serviceCard(target, { tone: 'critical', status: 'Down', text: 'The database does not answer.' });
    if (target.owner) return serviceCard(target, { tone: null, status: 'Owners only', text: target.intro });
    if (target.path === '/admin/database') {
      const db = content.database;
      return serviceCard(target, {
        tone: 'good',
        status: 'Running',
        facts: [
          ['Version', shortVersion(db.version)],
          ['Size', bytes(db.size_bytes)],
          ['Connections', `${db.open_connections} / ${db.max_connections}`],
        ],
        foot: `PostgreSQL · up ${duration(since(db.started_at, now))}`,
      });
    }
    if (target.path === '/admin/players') {
      const players = content.players;
      return serviceCard(target, {
        tone: 'good',
        status: 'Live',
        facts: [
          ['On WFC', count(players.online)],
          ['In Recharged', count(players.recharged)],
          ['Last sign-in', players.last_login ? ago(players.last_login, now) : 'none yet'],
        ],
        foot: `NAS and GPCM · ${count(players.profiles)} profiles · ${count(players.accounts)} accounts`,
      });
    }
    if (target.path === '/admin/matchmaking') {
      const games = content.matchmaking;
      return serviceCard(target, {
        tone: 'good',
        status: 'Live',
        facts: [
          ['Sessions', count(games.sessions)],
          ['Ranked search', count(games.searching)],
          ['RANKED queue', count(games.queued)],
        ],
        foot: `${count(games.with_friends)} with friends · QR2, server browser and NAT negotiation`,
      });
    }
    if (target.path === '/admin/matches') {
      const matches = content.matches;
      return serviceCard(target, {
        tone: 'good',
        status: 'Live',
        facts: [
          ['In progress', count(matches.in_progress)],
          ['Matches', count(matches.matches)],
          ['Last report', matches.last_report ? ago(matches.last_report, now) : 'none yet'],
        ],
        foot: `Recharged's match reports · ${count(matches.disputed)} disputed`,
      });
    }
    if (target.path === '/admin/leaderboards') {
      const boards = content.leaderboards;
      return serviceCard(target, {
        tone: 'good',
        status: 'Live',
        facts: [
          ['Entries', count(boards.entries)],
          ['Players', count(boards.players)],
          ['Last score', boards.last_put ? ago(boards.last_put, now) : 'none yet'],
        ],
        foot: 'gamestats2 · get2.asp and put2.asp',
      });
    }
    return serviceCard(target, { tone: 'good', status: 'Live', text: target.intro });
  });

  return [banner(status), h('section', { class: 'services', 'aria-label': 'Sections' }, cards)];
}

// --- Players -------------------------------------------------------------

function presence(player, now) {
  if (player.cpu_buddy) return [badge('accent', 'Server'), h('span', { class: 'sub' }, 'Accepts every friend request; never plays')];
  if (player.banned && !player.online) return [badge('critical', 'Banned'), h('span', { class: 'sub' }, 'Its console logs in nowhere')];
  if (!player.online && player.recharged) {
    const [name, tone, about] = rechargedOf(player.recharged);
    return [h('span', { class: 'badge', 'data-tone': tone, title: about }, name), h('span', { class: 'sub' }, 'Not on WFC')];
  }
  if (!player.online) return badge(null, 'Offline');
  const [name, tone, about] = statusOf(player.online);
  // A status counts from when the game sent it, the login from its start.
  const start = player.online.status_since || player.online.since;
  return [
    h('span', { class: 'badge', 'data-tone': tone, title: about }, name),
    h('span', { class: 'sub' }, [roomNote(player.online), 'since ', ago(start, now)]),
  ];
}

function renderPlayers(data, now) {
  const content = data.content;
  if (!content) return [unreachable(data.error)];
  const { totals, profiles } = content;
  const shown = profiles.filter((player) => !player.cpu_buddy).length;

  return [
    h(
      'section',
      { class: 'tiles', 'aria-label': 'Key figures' },
      tile('Online', count(totals.online), 'Logged in to GPCM now'),
      tile('In Recharged', count(totals.recharged), 'Launcher or game open, on WFC or not'),
      tile('Profiles', count(totals.profiles), 'One per console and Mii'),
      tile('Accounts', count(totals.accounts), 'Consoles registered with NAS'),
      tile('Last sign-in', totals.last_login ? ago(totals.last_login, now) : '—', totals.last_login ? dateTime.format(new Date(totals.last_login)) : 'Nobody yet'),
    ),
    card(
      'Players',
      pageSearch.text
        ? `${integer.format(shown)} ${shown === 1 ? 'profile matches' : 'profiles match'} “${pageSearch.text}”, online first${shown >= 200 ? ' (the 200 that signed in last)' : ''}`
        : shown < totals.profiles
          ? `The ${integer.format(shown)} profiles that signed in last, online first, of ${integer.format(totals.profiles)}`
          : 'Every profile, online first; the CPU buddy is the server\'s own',
      table(
        [
          { label: 'Player', cell: (p) => [h('a', { href: playerPath(p.profile_id) }, who(p.player, p.mii_name)), h('span', { class: 'sub' }, `Profile ${p.profile_id}`)] },
          { label: 'Friend code', cell: (p) => h('code', null, p.friend_code) },
          { label: 'Status', cell: (p) => presence(p, now) },
          {
            label: 'Friends',
            num: true,
            cell: (p) => (p.online ? [`${p.online.mutual_friends}`, h('span', { class: 'sub' }, `of ${p.online.friend_requests} asked`)] : '—'),
          },
          { label: 'Last sign-in', cell: (p) => (p.cpu_buddy ? '—' : ago(p.last_login_at, now)) },
          { label: 'Console', cell: (p) => [h('code', null, `${p.user_id}`), h('span', { class: 'sub' }, p.gsbrcd)] },
          { label: 'Address', cell: (p) => p.last_ip || '—' },
          { label: 'Scores', num: true, cell: (p) => integer.format(p.scores) },
          { label: 'Joined', cell: (p) => ago(p.created_at, now) },
        ],
        profiles,
        pageSearch.text ? `No profile matches “${pageSearch.text}”.` : 'No players yet. A console appears here after its first sign-in.',
      ),
    ),
  ];
}

// --- A player's page -----------------------------------------------------

function record(won, lost, drawn) {
  return `${integer.format(won)}–${integer.format(lost)}–${integer.format(drawn)}`;
}

function playedResult(match, now) {
  if (match.result) {
    const [name, tone] = { won: ['Won', 'good'], lost: ['Lost', 'critical'], drawn: ['Drawn', null] }[match.result];
    return [badge(tone, name), h('span', { class: 'sub' }, ago(match.ended_at || match.started_at, now))];
  }
  return onlineState({ ...match, last_report_at: match.started_at }, now);
}

function renderPlayer(data, now) {
  const detail = data.content;
  if (!detail) {
    if (data.error) return [unreachable(data.error)];
    return [banner({ level: 'warning', title: 'No such profile', detail: `No profile ${route.id} has signed in.` })];
  }
  const { profile, stats, standing, matches, relayed, relay_kept_days: keptDays, technical } = detail;
  const opponent = (r) => (r.games[0].profile_id === profile.profile_id ? r.games[1] : r.games[0]);
  const player = profile.player;
  setHead(who(player?.name, profile.mii_name), [`Profile ${profile.profile_id} · friend code `, h('code', null, profile.friend_code)]);
  const client = technical.builds[0];
  const relayedNow = relayed.find((r) => !r.ended_at);
  const version = technical.sessions.find((session) => session.version)?.version;

  return [
    h(
      'section',
      { class: 'tiles words', 'aria-label': 'Key figures' },
      tile(
        'Status',
        profile.cpu_buddy ? 'Server' : profile.online ? statusOf(profile.online)[0] : profile.recharged ? rechargedOf(profile.recharged)[0] : 'Offline',
        !profile.online
          ? profile.recharged
            ? rechargedOf(profile.recharged)[2]
            : 'Not logged in to GPCM'
          : profile.online.status_since
            ? [statusOf(profile.online)[2], ' · since ', ago(profile.online.status_since, now), ' · logged in to GPCM ', ago(profile.online.since, now)]
            : [statusOf(profile.online)[2], ' · logged in to GPCM ', ago(profile.online.since, now)],
      ),
      tile('Release', RELEASES[profile.release] ? `${RELEASES[profile.release]} · ${profile.release}` : profile.release, version ? versionText(version) : profile.gsbrcd),
      tile(
        'Client',
        client?.build ? client.build.split('+')[0] : '—',
        client ? [client.build ? h('code', null, client.build) : 'No build named', client.os ? ` · ${client.os}` : ''] : 'No series reported',
      ),
      tile(
        'Relay',
        relayedNow ? badge('warning', 'Relayed now') : relayed.length ? `${integer.format(relayed.length)} relayed` : 'Direct',
        relayedNow ? `Since ${ago(relayedNow.started_at, now).textContent}: ${relayReasonText(relayedNow)}` : `Matches the NAT relay carried in ${keptDays} days`,
      ),
      tile('Last sign-in', profile.cpu_buddy ? '—' : ago(profile.last_login_at, now), profile.last_ip || 'No address'),
      tile('Recharged player', player ? player.name : '—', player ? (player.discord ? `Discord ${player.discord} · player #${player.player_id}` : `Player #${player.player_id}`) : 'Not signed in from the launcher'),
    ),
    profile.cpu_buddy ? null : playerCard(profile),
    profile.cpu_buddy ? null : connectionCard(profile, technical, now),
    profile.cpu_buddy ? null : clientCard(technical, now),
    card(
      'Record',
      'The series its Recharged build reported, by mode; a game counts when both sides saw it the same, or only one reported it',
      table(
        [
          { label: 'Mode', cell: (m) => MODES[m.mode] || m.mode },
          { label: 'Series', num: true, cell: (m) => integer.format(m.series.played) },
          { label: 'Won–lost–drawn', num: true, cell: (m) => record(m.series.won, m.series.lost, m.series.drawn) },
          {
            label: 'Other series',
            cell: (m) => h('span', { class: 'sub' }, `${m.series.in_progress} in progress · ${m.series.disputed} disputed · ${m.series.abandoned} abandoned`),
          },
          { label: 'Games', num: true, cell: (m) => integer.format(m.games.played) },
          { label: 'Won–lost–drawn', num: true, cell: (m) => record(m.games.won, m.games.lost, m.games.drawn) },
          { label: 'Goals', num: true, cell: (m) => [`${integer.format(m.games.goals_for)} : ${integer.format(m.games.goals_against)}`, h('span', { class: 'sub' }, 'for : against')] },
          {
            label: 'Captains',
            class: 'wrap',
            cell: (m) => (m.captains.length ? m.captains.map((c) => `${captainName(c.captain)} ×${c.games}`).join(', ') : h('span', { class: 'sub' }, 'none')),
          },
        ],
        stats,
        'No modes.',
      ),
    ),
    card(
      'Ranked standing',
      'Its rows on the leaderboards, ranked as on the Leaderboards page',
      table(
        [
          { label: 'Board', cell: (e) => CATEGORIES[e.category] || `Category ${e.category}` },
          { label: 'Rank', num: true, cell: (e) => [`${e.rank}`, h('span', { class: 'sub' }, `of ${integer.format(e.entries)}`)] },
          { label: 'Score', num: true, cell: (e) => integer.format(e.score) },
          { label: 'Wins', num: true, cell: (e) => (e.wins == null ? '—' : integer.format(e.wins)) },
          { label: 'Losses', num: true, cell: (e) => (e.losses == null ? '—' : integer.format(e.losses)) },
          { label: 'Updated', cell: (e) => ago(e.updated_at, now) },
        ],
        standing,
        'No scores on the leaderboards.',
      ),
    ),
    card(
      'Matches',
      'The series its game reported, the newest first',
      table(
        [
          { label: 'Started', cell: (m) => [ago(m.started_at, now), h('span', { class: 'sub' }, dateTime.format(new Date(m.started_at)))] },
          { label: 'Mode', cell: (m) => [MODES[m.mode] || m.mode, h('span', { class: 'sub' }, `${m.release} · best of ${m.best_of}`)] },
          { label: 'Played as', cell: (m) => [captainName(m.captain), h('span', { class: 'sub' }, m.side === 'home' ? 'Home' : 'Away')] },
          { label: 'Games', num: true, cell: (m) => h('a', { href: matchPath(m) }, `${m.games_won} – ${m.games_lost}`) },
          { label: 'Opponent', cell: (m) => [profileLink(teamName(m.opponent), m.opponent.profile_id), h('span', { class: 'sub' }, captainName(m.opponent.captain))] },
          { label: 'Result', cell: (m) => playedResult(m, now) },
          { label: '', class: 'actions', cell: (m) => h('a', { class: 'button', href: matchPath(m) }, 'Details') },
        ],
        matches,
        'No matches reported yet. They appear here when its Recharged build plays online.',
      ),
    ),
    card(
      'Relay',
      `The matches of its games the NAT relay carried, because they could not reach the other game directly, the newest first; kept ${keptDays} days`,
      table(
        [
          { label: 'Started', cell: (r) => [ago(r.started_at, now), h('span', { class: 'sub' }, dateTime.format(new Date(r.started_at)))] },
          { label: 'Opponent', cell: (r) => relayedGame(opponent(r)) },
          { label: 'Why', cell: (r) => relayReason(r) },
          { label: 'Length', cell: (r) => relayLength(r, now) },
          { label: 'Traffic', num: true, cell: (r) => relayTraffic(r) },
          { label: 'Match', cell: (r) => (r.match_id == null ? h('span', { class: 'sub' }, 'none reported') : h('a', { href: matchPath({ id: r.match_id }) }, `Match ${r.match_id}`)) },
        ],
        relayed,
        `The relay carried none of its games in the last ${keptDays} days.`,
      ),
    ),
    profile.cpu_buddy
      ? null
      : card(
          'Matchmaking',
          'Its searches (with why they left other searching games out), match commands and NAT negotiations among the server’s latest, in memory since the last start',
          table(
            [
              { label: 'When', cell: (e) => [ago(e.last_at, now), h('span', { class: 'sub' }, `from ${clock.format(new Date(e.first_at))}`)] },
              { label: 'What', cell: (e) => eventWhat(e) },
              { label: 'Who', cell: (e) => eventWho(e, eventNames(technical.names, technical.players)) },
              { label: 'Filter', class: 'query', cell: (e) => eventDetail(e, eventNames(technical.names, technical.players)) },
            ],
            technical.events,
            'No matchmaking of its games since the server started.',
          ),
        ),
    profile.cpu_buddy
      ? null
      : card(
          'Client errors',
          `The error codes its game showed and sent, the latest first; kept ${technical.errors_kept_days} days`,
          table(
            [
              { label: 'When', cell: (e) => [ago(e.received_at, now), h('span', { class: 'sub' }, dateTime.format(new Date(e.received_at)))] },
              { label: 'Code', cell: (e) => [h('code', null, `${e.code}`), h('span', { class: 'sub' }, errorMeaning(e.code) || 'Not known')] },
              { label: 'While', cell: (e) => (e.phase ? PHASES[e.phase] || e.phase : '—') },
              { label: 'Build', cell: (e) => [e.build ? h('code', null, e.build) : '—', h('span', { class: 'sub' }, e.release)] },
              { label: 'From', cell: (e) => h('code', null, e.address) },
            ],
            technical.errors,
            'Its game sent no error codes.',
          ),
        ),
    profile.cpu_buddy || !technical.refusals.length
      ? null
      : card(
          'Refused reports',
          'Its match reports the server did not take: its matches then show no report from its side',
          table(
            [
              { label: 'Why', cell: (r) => [REFUSALS[r.kind] || r.kind, h('span', { class: 'sub' }, r.problem)] },
              { label: 'Reports', num: true, cell: (r) => integer.format(r.count) },
              { label: 'From', cell: (r) => h('code', null, r.address) },
              { label: 'Last', cell: (r) => [ago(r.last_at, now), h('span', { class: 'sub' }, `first ${ago(r.first_at, now).textContent}`)] },
            ],
            technical.refusals,
            'No report was refused.',
          ),
        ),
  ];
}

/** A game's network version (`AP`) in a few words. */
function versionText(version) {
  if (version.kind === 'original') {
    const region = { US: 'US', EU: 'European', JP: 'Japanese', KR: 'Korean' }[version.region] || 'Unknown';
    return `${region} game, build 0x${version.build.toString(16).toUpperCase()}`;
  }
  if (version.kind === 'recharged') return `Recharged online protocol ${version.protocol}`;
  return `Unknown version ${version.word}`;
}

/** Why the relay carried a match, in a few words. */
function relayReasonText(relayed) {
  return { always: 'the relay takes every match', new_port: 'a router gives a new port per address', failed_before: 'the two failed without it before', failed_with_several: 'one of the two failed with several others' }[relayed.reason] || relayed.reason;
}

// The sessions whose heartbeat fields are open, by address: each poll draws
// the page again.
const openHeartbeats = new Set();

/** What keeps a profile's game out of everyone else's searches: a set, or
 * an offer of the RANKED queue, whose ranked search lists only the other
 * player's game. */
function keptFor(technical) {
  let what = null;
  if (technical.queue_offer != null) what = `RANKED queue offer ${technical.queue_offer}`;
  else if (technical.set != null) what = `Set ${technical.set}`;
  else if (technical.sees !== 'everyone') what = 'A set';
  if (!what) return 'Nothing: its RANKED search lists every game';
  if (technical.sees === 'only') {
    return `${what}: lists only ${technical.others.length === 1 ? 'profile' : 'profiles'} ${technical.others.join(', ')}`;
  }
  return `${what}: lists nobody until the other games are ready`;
}

/** Its WFC login, its games' master-server sessions now and how a set or a
 * RANKED queue offer keeps it: what decides whom its RANKED search meets. */
function connectionCard(profile, technical, now) {
  const online = profile.online;
  const facts = [
    ['GPCM connection', technical.gpcm_from ? h('code', null, technical.gpcm_from) : 'Not logged in'],
    ['NAS login', technical.nas_from ? h('code', null, technical.nas_from) : '—'],
    ['Last sign-in from', profile.last_ip ? h('code', null, profile.last_ip) : '—'],
    ['DWC status', online ? `${statusOf(online)[0]}${online.status_since ? ` · ${ago(online.status_since, now).textContent}` : ''}` : 'Offline'],
    ['Friends this login', online ? `${online.mutual_friends} mutual of ${online.friend_requests} asked` : '—'],
    ['Console (NAS account)', h('code', null, `${profile.user_id}`)],
    ['Login id', technical.login_id ? h('code', null, technical.login_id) : '—'],
    ['Nick', h('code', null, technical.unique_nick)],
    ['Game id', h('code', null, profile.gsbrcd)],
    ['Kept for', keptFor(technical)],
  ];
  const sessions = table(
    [
      {
        label: 'Address',
        cell: (g) => [h('code', null, g.address), h('span', { class: 'sub' }, g.fields.localip0 ? `local ${g.fields.localip0}:${g.fields.localport}` : 'no local address')],
      },
      {
        label: 'Heard',
        cell: (g) => [`${Math.round(g.quiet_secs)} s ago`, h('span', { class: 'sub' }, g.listed ? 'answered the challenge' : 'no challenge answer yet')],
      },
      { label: 'Matchmaking', cell: (g) => matchState({ match_type: num(g.fields.dwc_mtype), players: num(g.fields.numplayers), max_players: num(g.fields.maxplayers), reserved_with: reserved(g.fields) }) },
      { label: 'Version', cell: (g) => (g.version ? [versionText(g.version), h('span', { class: 'sub' }, `AP ${g.version.word}`)] : h('span', { class: 'sub' }, 'No AP: not searching')) },
      { label: 'Mode', cell: (g) => matchMode({ mode: num(g.fields.GT), region_group: g.fields.CO }) },
      { label: 'Points', num: true, cell: (g) => g.fields.PT ?? '—' },
      { label: 'NAT negotiation', cell: (g) => (g.fields.natneg && g.fields.natneg !== '0' ? 'Yes' : 'No') },
    ],
    technical.sessions,
    'Its game sends no heartbeats now: it is offline, or its UDP does not reach the master server.',
  );
  return card(
    'Connection now',
    'Where its login came from and what its game tells the master server, live: a RANKED search meets only games of the same version, mode and region group',
    [
      h('dl', { class: 'facts' }, facts.map(([label, value]) => h('div', null, h('dt', null, label), h('dd', null, value)))),
      sessions,
      ...technical.sessions.map((g) =>
        h(
          'details',
          {
            class: 'heartbeats',
            open: openHeartbeats.has(g.address),
            ontoggle: (event) => (event.target.open ? openHeartbeats.add(g.address) : openHeartbeats.delete(g.address)),
          },
          h('summary', null, `All ${Object.keys(g.fields).length} heartbeat fields of ${g.address}`),
          h('code', { class: 'fields' }, Object.entries(g.fields).map(([name, value]) => `${name} = ${value}`).join('\n')),
        ),
      ),
    ],
  );
}

/** The builds and systems its game reported, and its Recharged launcher's
 * last word. */
function clientCard(technical, now) {
  const recharged = technical.recharged;
  const facts = recharged && [
    ['Plays', recharged.game ? `${RELEASES[recharged.game] || recharged.game} · ${recharged.game}` : 'Not said'],
    ['Screen', recharged.screen || '—'],
    ['Activity', [recharged.activity || '—', recharged.match_kind ? ` · ${recharged.match_kind}` : '', recharged.set_game ? ` · set game ${recharged.set_game}` : ''].join('')],
    ['Open to challenges', recharged.available ? 'Yes' : 'No'],
    ['Country', recharged.country || '—'],
    ['Last heartbeat', recharged.heartbeat_at ? ago(recharged.heartbeat_at, now) : '—'],
  ];
  return card(
    'Client',
    'The Recharged builds and systems its game reported with its series, the latest first, and what its Recharged launcher or game said last',
    [
      facts && h('dl', { class: 'facts' }, facts.map(([label, value]) => h('div', null, h('dt', null, label), h('dd', null, value)))),
      table(
        [
          { label: 'Build', cell: (b) => (b.build ? h('code', null, b.build) : h('span', { class: 'sub' }, 'Not named')) },
          { label: 'System', cell: (b) => b.os || '—' },
          { label: 'Release', cell: (b) => `${RELEASES[b.release] || b.release} · ${b.release}` },
          { label: 'Series', num: true, cell: (b) => integer.format(b.series) },
          { label: 'Last', cell: (b) => ago(b.last_at, now) },
        ],
        technical.builds,
        'Its game named no build or system in a report.',
      ),
    ],
  );
}

/** A heartbeat field as a number; null when missing. */
function num(value) {
  return value == null || value === '' ? null : Number(value);
}

/** `dwc_mresv` when it names another profile. */
function reserved(fields) {
  const with_ = num(fields.dwc_mresv);
  return with_ && String(with_) !== fields.dwc_pid ? with_ : null;
}

// --- Matchmaking ---------------------------------------------------------

function matchState(game) {
  const [name, tone] = MATCH_TYPES[game.match_type] || ['Online', 'good'];
  let sub;
  if (game.match_type == null) sub = 'Not matchmaking';
  else if (game.reserved_with) sub = `Reserved with ${game.reserved_with}`;
  else sub = `${game.players ?? 0} of ${game.max_players ?? 0} found`;
  return [badge(tone, name), h('span', { class: 'sub' }, sub)];
}

// GT: 1 tournament, 2 two players at one console; CO: the region group.
function matchMode(game) {
  if (game.mode == null) return '—';
  const kinds = [];
  if (game.mode & 1) kinds.push('Tournament');
  if (game.mode & 2) kinds.push('Two players');
  return [kinds.join(', ') || 'Normal', h('span', { class: 'sub' }, `Region group ${game.region_group ?? '—'}`)];
}

// A profile in an event: its name (`eventNames`) and number.
function party(profile, names) {
  if (profile == null) return h('span', { class: 'sub' }, 'Unknown');
  return [names[profile] || 'Unnamed', h('span', { class: 'sub' }, `Profile ${profile}`)];
}

function eventWhat(event) {
  if (event.kind === 'search') {
    const repeats = event.searches > 1 ? ` · ${integer.format(event.searches)} times` : '';
    return [badge('warning', 'Search'), h('span', { class: 'sub' }, `Found ${event.found}${repeats}`)];
  }
  if (event.kind === 'command') {
    const [name, tone] = MATCH_COMMANDS[event.command] || [`Command 0x${event.command.toString(16)}`, null];
    const via = event.via === 'gpcm' ? 'between friends, GPCM' : 'server browser';
    const repeats = event.count > 1 ? ` · ${integer.format(event.count)} times` : '';
    return [badge(tone, name), h('span', { class: 'sub' }, `${via}${repeats}`)];
  }
  const failed = event.reports.some((report) => report.result !== 1);
  const done = event.reports.length >= 2 && !failed;
  let state;
  if (failed) state = badge('critical', 'NAT negotiation failed');
  else if (done) state = badge('good', 'NAT negotiation ok');
  else state = badge('warning', event.connected ? 'NAT negotiation connecting' : 'NAT negotiation started');
  const relayed = event.relayed ? ' · through the relay' : '';
  return [state, h('span', { class: 'sub' }, `Cookie ${event.cookie}${relayed} · ${event.reports.length} of 2 reports`)];
}

function eventWho(event, names) {
  if (event.kind === 'search') return party(event.profile_id, names);
  if (event.kind === 'command') {
    return h('div', { class: 'pair' }, h('div', null, party(event.from, names)), h('span', { class: 'sub' }, '→'), h('div', null, party(event.to, names)));
  }
  if (!event.games.length) return '—';
  return h(
    'div',
    { class: 'pair' },
    event.games.flatMap((game, index) => [
      index ? h('span', { class: 'sub' }, '↔') : null,
      h('div', null, game.profile_id == null ? [game.address, h('span', { class: 'sub' }, 'No session')] : party(game.profile_id, names)),
    ]),
  );
}

// The game's own part of a search filter, in its parentheses, and why it
// left out the other games in a ranked search.
function eventDetail(event, names) {
  if (event.kind !== 'search') return '—';
  const own = event.filter.match(/\((.*)\)\s*$/);
  const filter = h('code', { title: event.filter }, own ? own[1] : event.filter);
  const missed = (event.missed || []).map((miss) =>
    h('span', { class: 'sub', title: `Profile ${miss.profile_id}` }, `Left out ${names[miss.profile_id] || miss.profile_id}: ${miss.why}`),
  );
  return missed.length ? [filter, ...missed] : filter;
}

/** A player of the RANKED queue, to their profile's page. */
function queuePlayer(player, sub) {
  const name = profileLink(player.name || `Player ${player.player_id}`, player.profile_id);
  return [name, h('span', { class: 'sub' }, sub ?? (player.profile_id == null ? 'No WFC profile' : `Profile ${player.profile_id}`))];
}

function queueState(entry) {
  const [name, tone] = QUEUE_STATES[entry.state] || [entry.state, null];
  const offer = entry.offer;
  let sub;
  if (offer && entry.state === 'offered') {
    const mine = offer.accepted ? 'Accepted' : 'Not answered';
    const theirs = offer.opponent_accepted ? 'the opponent accepted' : 'the opponent hasn’t';
    sub = `${mine}, ${theirs} · ${offer.expires_in} s left`;
  } else if (offer) {
    let arrived = 'neither game yet';
    if (offer.arrived && offer.opponent_arrived) arrived = 'both games';
    else if (offer.arrived) arrived = 'this game';
    else if (offer.opponent_arrived) arrived = 'the opponent’s game';
    sub = offer.met ? 'The games met: choosing teams' : `In the RANKED search: ${arrived} · ${offer.expires_in} s left`;
  } else if (entry.held) {
    sub = entry.held === 'match' && entry.match_kind ? `${QUEUE_HELD.match} (${entry.match_kind})` : QUEUE_HELD[entry.held] || entry.held;
  } else {
    sub = 'Can be offered a match';
  }
  const notice = entry.notice && h('span', { class: 'sub' }, QUEUE_NOTICES[entry.notice] || entry.notice);
  return [badge(tone, name), h('span', { class: 'sub' }, sub), notice];
}

/** The opponent of an entry's offer, or whom it is kept apart from. */
function queueWith(entry, now) {
  if (entry.offer) {
    const offer = entry.offer;
    const sub = [`Offer ${offer.offer_id} · `, ago(offer.offered_at, now)];
    return offer.opponent ? queuePlayer(offer.opponent, sub) : ['—', h('span', { class: 'sub' }, sub)];
  }
  if (!entry.apart.length) return '—';
  return entry.apart.map((apart) => {
    const name = apart.player.name;
    const [text, title] =
      apart.why === 'blocked'
        ? [`Not with ${name}: blocked`, 'One of them blocked the other']
        : apart.why === 'skill'
          ? [`Not with ${name} for ${duration(apart.secs)}: ${apart.gap} ELO apart`, 'RANKED by skill: their ELO windows widen the longer they wait']
          : [`Not with ${name} for ${duration(apart.secs)}: their offer fell through`, 'Their last offer fell through'];
    return h('span', { class: 'sub', title }, text);
  });
}

function queueRecharged(entry) {
  const [name] = RECHARGED[entry.activity] || RECHARGED.launcher;
  const kind = entry.activity === 'match' && entry.match_kind ? ` (${entry.match_kind})` : '';
  const heard = entry.heard_secs == null ? 'Never heard from' : `Heard ${duration(entry.heard_secs)} ago`;
  return [`${name}${kind}`, h('span', { class: 'sub' }, heard)];
}

// A RANKED queue event in Recent activity.
function queueWhat(event) {
  const offer = event.offer_id != null ? ` · offer ${event.offer_id}` : '';
  let name;
  let tone = 'accent';
  if (event.kind === 'joined') name = 'Joined the queue';
  else if (event.kind === 'offered') name = 'Queue offer';
  else if (event.kind === 'accepted') [name, tone] = ['Offer accepted', 'good'];
  else if (event.kind === 'going') [name, tone] = ['Going to RANKED', 'good'];
  else if (event.kind === 'offer_ended') [name, tone] = OFFER_OUTCOMES[event.outcome] || [`Offer ${event.outcome}`, null];
  else [name, tone] = QUEUE_LEFT[event.outcome] || [`Left: ${event.outcome}`, null];
  return [badge(tone, name), h('span', { class: 'sub' }, `RANKED queue${offer}`)];
}

function queueWho(event) {
  if (event.players) {
    const [first, second] = event.players;
    return h('div', { class: 'pair' }, h('div', null, queuePlayer(first)), h('span', { class: 'sub' }, '↔'), h('div', null, queuePlayer(second)));
  }
  return queuePlayer(event.player);
}

function queueDetail(event) {
  if (event.kind === 'joined') return [QUEUE_VIA[event.via] || event.via, h('span', { class: 'sub' }, event.game)];
  if (event.kind === 'left') {
    const what = event.left_for ? `for ${event.left_for}` : null;
    return [`Waited ${duration(event.waited_secs)}`, what && h('span', { class: 'sub' }, what)];
  }
  return '—';
}

function renderMatchmaking(data, now) {
  const content = data.content;
  if (!content) return [unreachable(data.error)];
  const { totals, sessions, activity, queue } = content;
  const names = eventNames(content.names, content.players);
  const idle = totals.sessions - totals.searching - totals.with_friends;
  const waiting = queue.entries.filter((entry) => entry.state === 'waiting').length;
  // The games' events and the queue's in one list, the latest first.
  const events = [
    ...activity.map((event) => ({ at: event.last_at, event })),
    ...queue.events.map((event) => ({ at: event.at, queue: event })),
  ].sort((a, b) => Date.parse(b.at) - Date.parse(a.at));

  return [
    h(
      'section',
      { class: 'tiles', 'aria-label': 'Key figures' },
      tile('Sessions', count(totals.sessions), 'Games sending heartbeats'),
      tile('Ranked search', count(totals.searching), 'Looking for an opponent'),
      tile('With friends', count(totals.with_friends), 'Hosting, joining or searching'),
      tile('Not matchmaking', count(idle), 'Online in the menus'),
      tile('RANKED queue', count(totals.queued), `${count(waiting)} waiting · in Recharged, not on WFC`),
    ),
    card(
      'Sessions',
      'One per game, from its last heartbeat; matchmaking first',
      table(
        [
          {
            label: 'Player',
            cell: (g) => (g.profile_id == null
              ? ['—', h('span', { class: 'sub' }, 'No profile until matchmaking')]
              : [who(g.player, g.mii_name), h('span', { class: 'sub' }, `Profile ${g.profile_id}`)]),
          },
          {
            label: 'Doing',
            cell: (g) => {
              const kept = g.queue_offer != null ? `RANKED queue offer ${g.queue_offer}` : g.set != null ? `Kept for set ${g.set}` : null;
              return [...matchState(g), kept && h('span', { class: 'sub' }, kept)];
            },
          },
          { label: 'Mode', cell: (g) => matchMode(g) },
          { label: 'Points', num: true, cell: (g) => (g.points == null ? '—' : integer.format(g.points)) },
          { label: 'Address', cell: (g) => [g.address, h('span', { class: 'sub' }, g.local_address ? `Local ${g.local_address}` : '')] },
          { label: 'Heard', cell: (g) => [ago(g.heard_at, now), g.listed ? null : h('span', { class: 'sub' }, 'Unchallenged')] },
        ],
        sessions,
        'No game is online. A game appears here with its first heartbeat after it signs in.',
      ),
    ),
    card(
      'RANKED queue',
      'Recharged’s own queue, the longest waiting first: its players reach WFC only when their games go to RANKED for an offer',
      table(
        [
          { label: 'Player', cell: (e) => queuePlayer(e.player, `${e.game} · ${QUEUE_VIA[e.via] || e.via}${e.elo == null ? '' : ` · ELO ${e.elo}`}`) },
          { label: 'State', cell: (e) => queueState(e) },
          { label: 'Waiting', cell: (e) => h('time', { datetime: e.joined_at, title: dateTime.format(new Date(e.joined_at)) }, duration(since(e.joined_at, now))) },
          { label: 'With', cell: (e) => queueWith(e, now) },
          { label: 'Recharged', cell: (e) => queueRecharged(e) },
        ],
        queue.entries,
        'Nobody is in the queue. A player joins it with QUEUE RANKED in the launcher or PLAY RANKED in the game.',
      ),
    ),
    card(
      'Recent activity',
      'The latest searches, match commands and NAT negotiations, kept in memory until the server restarts, and the RANKED queue’s of the last day',
      table(
        [
          {
            label: 'When',
            cell: ({ event, queue: e }) => {
              if (e) return ago(e.at, now);
              const last = ago(event.last_at, now);
              const first = ago(event.first_at, now);
              return [last, first.textContent === last.textContent ? null : h('span', { class: 'sub' }, ['since ', first])];
            },
          },
          { label: 'What', cell: ({ event, queue: e }) => (e ? queueWhat(e) : eventWhat(event)) },
          { label: 'Who', cell: ({ event, queue: e }) => (e ? queueWho(e) : eventWho(event, names)) },
          { label: 'Detail', class: 'query', cell: ({ event, queue: e }) => (e ? queueDetail(e) : eventDetail(event, names)) },
        ],
        events,
        'Nothing yet. Searches, reservations, NAT negotiations and the RANKED queue appear here as games make them.',
      ),
    ),
  ];
}

// --- Matches -------------------------------------------------------------

function captainName(captain) {
  return CAPTAIN_NAMES[captain] || captain;
}

function onlineState(match, now) {
  const [name, tone] = ONLINE_STATES[match.state] || [match.state, null];
  const sub = match.ended_at ? ['ended ', ago(match.ended_at, now)] : ['last report ', ago(match.last_report_at, now)];
  const forfeit = match.forfeited_by && h('span', { class: 'sub' }, `forfeit by ${teamName(match[match.forfeited_by])}`);
  return [badge(tone, name), forfeit, h('span', { class: 'sub' }, sub)];
}

function playerPath(profileId) {
  return `/admin/players/${profileId}`;
}

/** How the dashboard names a WFC profile: its Recharged player's name, then
 * its Mii's in brackets when that is another name; the Mii's alone (or
 * `unnamed`) for a profile no Recharged player has. */
function who(player, mii, unnamed = 'Unnamed') {
  if (!player) return mii || unnamed;
  const same = !mii || mii.trim().toLowerCase() === player.trim().toLowerCase();
  return same ? player : `${player} (${mii})`;
}

/** The names `who` gives the profiles of events: `names` has their Miis',
 * `players` their Recharged players'. */
function eventNames(names, players = {}) {
  const ids = new Set([...Object.keys(names), ...Object.keys(players)]);
  return Object.fromEntries([...ids].map((id) => [id, who(players[id], names[id])]));
}

/** A team's name: its player's and Mii's. */
function teamName(team) {
  return who(team.player, team.mii);
}

/** A name, to its profile's page when a game reported it. */
function profileLink(name, profileId) {
  return profileId == null ? name : h('a', { href: playerPath(profileId) }, name);
}

/** A team in the list: its name, bold when it won, and its captain. */
function matchTeam(team, won) {
  const link = profileLink(teamName(team), team.profile_id);
  const name = won ? h('strong', null, link) : link;
  const reported = team.profile_id == null ? ' · no reports' : '';
  return [name, h('span', { class: 'sub' }, `${captainName(team.captain)}${reported}`)];
}

function matchPath(match) {
  return `/admin/matches/${match.id}`;
}

/** The releases a match is played with: its sides' games', one each when
 * they differ (Recharged 1.2 plays across releases). */
function matchReleases(match) {
  const releases = [match.home.release, match.away.release].filter(Boolean);
  return releases.length ? [...new Set(releases)].join(' + ') : match.release;
}

/** The list's score: the games won, linked to the match; under it each
 * game's goals and, while a game is played, its goals so far as a player's
 * game last told them (Recharged 1.2). */
function matchScore(match) {
  const goals = (game) => `${game.score.home}:${game.score.away}`;
  const parts = match.games.map((game) => h('span', { title: `Game ${game.number}` }, goals(game)));
  if (match.playing) {
    parts.push(
      h(
        'span',
        { class: 'live', 'data-state': 'live', title: `Game ${match.playing.number}, being played: its goals so far` },
        h('span', { class: 'live-dot' }),
        goals(match.playing),
      ),
    );
  }
  const games = parts.length > 0 && h('span', { class: 'sub goals' }, parts.flatMap((part, i) => (i ? [' · ', part] : [part])));
  return [h('a', { href: matchPath(match) }, `${match.score.home} – ${match.score.away}`), games];
}

/** A note at the bottom of the window, for what a button did: outside the
 * page body, which every poll redraws. One at a time; it closes by itself. */
const toast = {
  node: null,
  timer: 0,
  show(level, title, detail, ms = 20000) {
    this.hide();
    const close = h('button', { class: 'toast-close', type: 'button', 'aria-label': 'Close', onclick: () => this.hide() }, icon('critical'));
    this.node = h('div', { class: 'toast' }, banner({ level, title, detail }), close);
    document.body.append(this.node);
    this.timer = setTimeout(() => this.hide(), ms);
  },
  hide() {
    clearTimeout(this.timer);
    this.node?.remove();
    this.node = null;
  },
};

/** Asks the server for a recharged:// link (`api`, as `{ url }`; `gone` says
 * why a 404 has none) and opens it. A browser hands such a link only to a
 * program that signed up for it, and stays silent otherwise: Recharged 1.2's
 * launcher signs up each time it starts. When the page keeps the focus (no
 * "Open Recharged?" question, no Recharged window), it says what to do;
 * `file` names the button that gives the same as a file. */
async function openInRecharged(button, api, gone, file) {
  button.disabled = true;
  let url;
  try {
    const response = await fetch(api, { credentials: 'same-origin' });
    if (!response.ok) throw new Error(response.status === 404 ? gone : `The server answered HTTP ${response.status}.`);
    url = (await response.json()).url;
  } catch (error) {
    toast.show('critical', 'Nothing to open', error.message);
    return;
  } finally {
    button.disabled = false;
  }
  let left = false;
  const away = () => {
    left = true;
  };
  window.addEventListener('blur', away, { once: true });
  window.location.href = url;
  toast.show('pending', 'Opening Recharged…', 'Let your browser open it, if it asks.', 5000);
  setTimeout(() => {
    window.removeEventListener('blur', away);
    if (left || document.hidden) return;
    toast.show(
      'warning',
      'Nothing opened?',
      `Start Recharged 1.2 once on this computer: its launcher signs up for these links. Then try again, or use ${file} and open its file with Recharged.`,
    );
  }, 4000);
}

/** While a match's games stream (REPLAYS on the server), Watch opens it in
 * Recharged (a recharged:// link with a ticket, which Recharged 1.2 registers
 * itself for); Watch (file) downloads the same ticket as a file, to open with
 * Recharged or drop on its launcher, where the link opens nothing. A ticket
 * lasts four hours. The server says when (`watch`): a game streams now, or
 * the next one will. */
function watchButton(match) {
  if (!match.watch) return null;
  const watch = (event) =>
    openInRecharged(event.currentTarget, `/admin/api/matches/${match.id}/watch?as=link`, 'The match no longer streams.', 'Watch (file)');
  return [
    actionButton(
      'button',
      { type: 'button', onclick: watch },
      'watch',
      'Watch',
      'the match in Recharged 1.2, half a second behind the players. Without Recharged 1.2 started once on this computer, use Watch (file).',
      'watch',
    ),
    actionButton(
      'a',
      { href: `/admin/api/matches/${match.id}/watch`, download: '' },
      'watchFile',
      'Watch (file)',
      'the same as Watch, from a small file (no replay): open it with Recharged 1.2, or drop it on its launcher. For when Watch opens nothing; it works for four hours.',
    ),
  ];
}

/** A tournament set's Watch and Watch (file), while both its players are
 * known and it is to be played: Recharged waits for their next game, then
 * follows each game of the set, whichever player hosts it, until the set is
 * won. Once the set is over and recorded, Replay and Replay (file) instead:
 * Recharged plays its games again, one after the other, with the results
 * between them. A ticket lasts four hours. */
function setWatchButtons(tournamentId, set) {
  const recorded = !set.watchable && set.recorded > 0;
  if (!set.watchable && !recorded) return null;
  const api = `/admin/api/tournaments/${tournamentId}/sets/${set.id}/watch`;
  const label = recorded ? 'Replay' : 'Watch';
  const watch = (event) =>
    openInRecharged(event.currentTarget, `${api}?as=link`, 'Nobody plays this set now, and it has no recording.', `${label} (file)`);
  return [
    actionButton(
      'button',
      { type: 'button', onclick: watch },
      recorded ? 'replay' : 'watch',
      label,
      recorded
        ? 'the set again in Recharged 1.2: its games one after the other, from their replays, with the results between them. Without Recharged 1.2 started once on this computer, use Replay (file).'
        : "the set in Recharged 1.2: it waits for the players' next game, then follows each game of the set until it is won. Without Recharged 1.2 started once on this computer, use Watch (file).",
      recorded ? 'replay' : 'watch',
    ),
    actionButton(
      'a',
      { href: api, download: '' },
      'watchFile',
      `${label} (file)`,
      `the same as ${label}, from a small file: open it with Recharged 1.2, or drop it on its launcher. For when ${label} opens nothing; it works for four hours.`,
    ),
  ];
}

/** The list's buttons, and the match page's: Watch and Watch (file) while the
 * match is played and its games stream, then Replay from its first kept game
 * (Recharged goes on with the match's later kept games), also for a series
 * one side ended that waits for the other side's reports. Between the two,
 * while the players' games send the replay (about a minute after the match),
 * Replay waits greyed out. */
function playButton(match) {
  if (match.watch) return watchButton(match);
  if (match.replay_game != null) {
    const play = (event) =>
      openInRecharged(
        event.currentTarget,
        `/admin/api/matches/${match.id}/watch?as=link&game=${match.replay_game}`,
        'The server keeps no replay of this match.',
        'Download',
      );
    return actionButton('button', { type: 'button', onclick: play }, 'replay', 'Replay', 'the match from its start in Recharged 1.2.', 'replay');
  }
  if (match.live) {
    return actionButton(
      'button',
      { type: 'button', disabled: true },
      'replay',
      'Replay',
      "the players' games send the replay about a minute after the match: reload the page then.",
      'replay',
    );
  }
  return null;
}

/** A game whose replay the server keeps: Replay opens it in Recharged (a
 * recharged:// link with a ticket, as Watch does), then the match's later kept
 * games; Download gives the replay file itself, for Recharged 1.2 (open it, or
 * drop it on its launcher). */
function replayButtons(match, kept) {
  const play = (event) =>
    openInRecharged(
      event.currentTarget,
      `/admin/api/matches/${match.id}/watch?as=link&game=${kept.game}`,
      'The server keeps no replay of this game.',
      'Download',
    );
  return [
    actionButton(
      'button',
      { type: 'button', onclick: play },
      'replay',
      'Replay',
      `game ${kept.game} in Recharged 1.2, then the match's later games. Without Recharged 1.2 started once on this computer, download the file.`,
      'replay',
    ),
    actionButton(
      'a',
      { href: `/admin/api/matches/${match.id}/replays/${kept.game}`, download: '' },
      'download',
      'Download',
      `the replay file (${bytes(kept.bytes)}, ${duration(kept.steps / 50)}, sent by the ${kept.side} side): open it with Recharged 1.2, or drop it on its launcher.`,
    ),
  ];
}

/** A game the NAT relay carried: its name (to its profile) and address. */
function relayedGame(game) {
  const name = game.profile_id == null ? h('span', { class: 'sub' }, 'Profile unknown') : profileLink(who(game.player, game.mii_name, `Profile ${game.profile_id}`), game.profile_id);
  return [name, h('span', { class: 'sub' }, h('code', null, game.address))];
}

/** Why the relay took a pair, the reason's explanation on hover. */
function relayReason(relayed) {
  const [name, why] = RELAY_REASONS[relayed.reason] || [relayed.reason, ''];
  return h('span', { title: why }, name);
}

/** How long the relay carried a pair, and how it ended. */
function relayLength(relayed, now) {
  if (!relayed.ended_at) return [badge('accent', 'Relaying'), h('span', { class: 'sub' }, ['for ', duration(since(relayed.started_at, now))])];
  const length = duration(since(relayed.started_at, now) - since(relayed.ended_at, now));
  return [length, h('span', { class: 'sub' }, RELAY_ENDS[relayed.ended_why] || relayed.ended_why || 'ended')];
}

/** What the relay passed on, both ways; nothing is counted until the end. */
function relayTraffic(relayed) {
  if (!relayed.ended_at) return h('span', { class: 'sub' }, 'counted at the end');
  return [bytes(relayed.bytes), h('span', { class: 'sub' }, `${integer.format(relayed.packets)} packets`)];
}

function renderMatches(data, now) {
  const content = data.content;
  if (!content) return [unreachable(data.error)];
  const { totals, matches, relay_kept_days: keptDays } = content;
  const ended = totals.finished + totals.disputed + totals.abandoned;
  const connection = (m) => {
    if (m.relayed) return badge('accent', 'Relayed');
    return h('span', { class: 'sub' }, since(m.started_at, now) > keptDays * 86400 ? '—' : 'Direct');
  };

  return [
    h(
      'section',
      { class: 'tiles', 'aria-label': 'Key figures' },
      tile('In progress', count(totals.in_progress), 'Series being played'),
      tile('Finished', count(totals.finished), `${count(totals.disputed)} disputed · ${count(totals.abandoned)} abandoned`),
      tile('Matches', count(totals.matches), `${count(totals.ranked)} ranked · ${count(totals.matches - totals.ranked)} with friends`),
      tile('One-sided', count(totals.one_sided), 'Only one game reported'),
    ),
    card(
      'Matches',
      matches.length < totals.matches
        ? `In progress first, then the newest: ${integer.format(matches.length)} of ${integer.format(totals.matches)}`
        : `In progress first, then the newest; ${integer.format(ended)} ended`,
      table(
        [
          { label: 'Started', cell: (m) => [ago(m.started_at, now), h('span', { class: 'sub' }, dateTime.format(new Date(m.started_at)))] },
          { label: 'Mode', cell: (m) => [MODES[m.mode] || m.mode, h('span', { class: 'sub' }, `${matchReleases(m)} · best of ${m.best_of}`)] },
          { label: 'Home', cell: (m) => matchTeam(m.home, m.winner === 'home') },
          { label: 'Score', num: true, cell: matchScore },
          { label: 'Away', cell: (m) => matchTeam(m.away, m.winner === 'away') },
          { label: 'State', cell: (m) => onlineState(m, now) },
          { label: 'Connection', cell: connection },
          { label: '', class: 'actions', cell: (m) => [playButton(m), h('a', { class: 'button', href: matchPath(m) }, 'Details')] },
        ],
        matches,
        'No matches yet. A match appears here when a Recharged build reports the first kickoff of a series.',
      ),
    ),
  ];
}

/** What a finished match came to, for its banner. */
function matchResult(match) {
  const score = `${match.score.home} – ${match.score.away}`;
  const winner = match.winner === 'home' ? match.home : match.away;
  if (match.forfeited_by) return `${teamName(winner)} won, forfeit by ${teamName(match[match.forfeited_by])} at ${score}`;
  if (!match.winner) return `A draw, ${score}`;
  return `${teamName(winner)} won, ${score}`;
}

function matchBanner(match, now, why) {
  const times = match.ended_at
    ? `Ended ${ago(match.ended_at, now).textContent} · took ${duration(since(match.started_at, now) - since(match.ended_at, now))}`
    : `Last report ${ago(match.last_report_at, now).textContent}`;
  if (match.state === 'finished') return banner({ level: 'good', title: matchResult(match), detail: times });
  if (match.state === 'disputed') {
    return banner({ level: 'warning', title: 'Disputed', detail: `The two games saw a game differently · ${times}` });
  }
  if (match.state === 'abandoned') {
    return banner({ level: 'serious', title: 'Abandoned', detail: `${why || 'The series stopped before a side won it'} · ${times}` });
  }
  const playing = match.playing && `Game ${match.playing.number} being played, ${match.playing.score.home}:${match.playing.score.away} · `;
  return banner({ level: 'pending', title: `In progress, ${match.score.home} – ${match.score.away}`, detail: `${playing || ''}${times}` });
}

/** Why a series stopped, from what its games told and GPCM saw: the first
 * of a desync, a lost connection, a game that went offline or left WFC. */
function stopCause(detail) {
  const views = detail.games.flatMap((game) => [game.home, game.away]).filter(Boolean);
  const desync = detail.games.find((game) => [game.home, game.away].some((view) => view?.ending === 'desync'));
  if (desync) return `Game ${desync.number} went out of sync`;
  const lost = detail.games.find((game) => [game.home, game.away].some((view) => view?.ending === 'disconnect'));
  if (lost) return `Game ${lost.number} lost its connection`;
  const reporters = detail.sides.filter((side) => side.reporter);
  const cause = (name) => reporters.find((side) => side.reporter.cause === name);
  if (cause('desync')) return 'The series went out of sync';
  if (cause('disconnect')) return 'The connection was lost';
  if (cause('offline')) return `${teamName(cause('offline'))}'s game went offline`;
  const left = reporters.find((side) => side.reporter.left_at);
  if (left) return `${teamName(left)}'s game ${LEFT_HOW[left.reporter.left_how] || 'left WFC'}`;
  return views.length ? null : 'It stopped before a game ended';
}

function sideReporter(side) {
  const reporter = side.reporter;
  if (!reporter) return h('span', { class: 'sub' }, 'No reports: a retail game, or its reports never came (see Monitoring)');
  return [
    h('a', { href: playerPath(reporter.profile_id) }, `Profile ${reporter.profile_id}`),
    h('span', { class: 'sub' }, ['Friend code ', h('code', null, reporter.friend_code)]),
    reporter.build && h('span', { class: 'sub' }, ['Build ', h('code', null, reporter.build)]),
    reporter.os && h('span', { class: 'sub' }, ['OS ', reporter.os]),
  ];
}

function sideEnd(side, now) {
  const reporter = side.reporter;
  if (!reporter) return '—';
  const left = reporter.left_at && h('span', { class: 'sub' }, `Left WFC ${ago(reporter.left_at, now).textContent}: ${LEFT_HOW[reporter.left_how] || reporter.left_how}`);
  if (!reporter.reason) return [badge(null, 'No end yet'), h('span', { class: 'sub' }, ['last report ', ago(reporter.last_report_at, now)]), left];
  if (reporter.forfeit) return [badge('warning', 'Forfeit'), h('span', { class: 'sub' }, ago(reporter.ended_at, now))];
  const [name, tone] = reporter.reason === 'decided' ? ['Decided', 'good'] : ['Abandoned', null];
  const cause = reporter.reason === 'abandoned' && CAUSES[reporter.cause];
  return [badge(tone, name), cause && h('span', { class: 'sub' }, cause[0]), h('span', { class: 'sub' }, ago(reporter.ended_at, now))];
}

/** What a desync's side knew: the first check that failed, and when. */
function syncText(sync) {
  const check = SYNC_CHECKS[sync.check] || sync.check;
  return sync.frame == null ? check : `${check} at frame ${integer.format(sync.frame)}`;
}

/** A game's ending, with what a desync's sides knew of it. */
function endingCell(row) {
  const views = row.other ? [row.game.home, row.game.away] : [row.view];
  const syncs = [...new Set(views.filter((view) => view.sync).map((view) => syncText(view.sync)))];
  // gameCell may give both sides' values: h() flattens one level only.
  return [gameCell(row, 'ending', (ending) => ENDINGS[ending] || ending), ...syncs.map((text) => h('span', { class: 'sub' }, text))].flat();
}

/** A value both sides reported: once when they agree, else each side's. */
function eachSide(home, away, format) {
  const [mine, theirs] = [home, away].map((value) => (value == null ? null : format(value)));
  if (mine == null || theirs == null || mine === theirs) return mine ?? theirs ?? '—';
  return [`${mine} (home)`, h('span', { class: 'sub' }, `${theirs} (away)`)];
}

function gameRows(games) {
  const rows = [];
  for (const game of games) {
    if (game.status === 'disputed') {
      rows.push({ game, seen: 'Home saw', view: game.home, first: true });
      rows.push({ game, seen: 'Away saw', view: game.away, first: false });
    } else {
      rows.push({ game, seen: game.status === 'agreed' ? 'Both' : game.status === 'only_home' ? 'Home' : 'Away', view: game.home || game.away, other: game.home && game.away, first: true });
    }
  }
  return rows;
}

/** A game's field: its view's, or both views' when both sides saw it the
 * same game (an unknown name gives way to a known one). */
function gameCell(row, field, format) {
  if (!row.other) return format(row.view[field]);
  const known = (value) => (value === 'unknown' ? null : value);
  return eachSide(known(row.game.home[field]), known(row.game.away[field]), format);
}

function renderMatch(data, now) {
  const detail = data.content;
  if (!detail) {
    if (data.error) return [unreachable(data.error)];
    return [banner({ level: 'warning', title: 'No such match', detail: `No game reported a match ${route.id}.` })];
  }
  const { match, sides, games, events, relayed, relay_kept_days: keptDays, desyncs, dossiers_kept_days: dossierDays, replays } = detail;
  const outOfSync = games.some((game) => ['home', 'away'].some((side) => game[side]?.ending === 'desync'));
  setHead(`${teamName(match.home)} vs ${teamName(match.away)}`, [
    `${MODES[match.mode] || match.mode} · ${matchReleases(match)} · best of ${match.best_of} · started `,
    ago(match.started_at, now),
  ]);
  const bySide = { home: sides[0], away: sides[1] };
  const gameOf = (event) => games.find((game) => game.number === event.game);

  return [
    matchBanner(match, now, match.state === 'abandoned' ? stopCause(detail) : null),
    card(
      'Players',
      'Each side as its own game reported it',
      table(
        [
          { label: 'Side', cell: (side) => (side.side === 'home' ? 'Home' : 'Away') },
          { label: 'Player', cell: (side) => (match.winner === side.side ? h('strong', null, teamName(side)) : teamName(side)) },
          { label: 'Reported by', cell: (side) => sideReporter(side) },
          { label: 'Captain', cell: (side) => captainName(side.captain) },
          { label: 'Sidekicks', cell: (side) => (side.sidekicks.length ? side.sidekicks.map((name) => SIDEKICK_NAMES[name] || name).join(', ') : h('span', { class: 'sub' }, 'unknown')) },
          { label: 'Games won', num: true, cell: (side) => `${match.score[side.side]}` },
          { label: 'End', cell: (side) => sideEnd(side, now) },
        ],
        sides,
        'No sides.',
      ),
      playButton(match),
    ),
    card(
      'Connection',
      relayed.length
        ? "The NAT relay carried the games: they could not reach each other directly, so every packet went through the server"
        : 'Whether the NAT relay carried the games',
      table(
        [
          { label: 'Started', cell: (r) => [ago(r.started_at, now), h('span', { class: 'sub' }, dateTime.format(new Date(r.started_at)))] },
          { label: 'Why', cell: (r) => relayReason(r) },
          { label: 'Games', cell: (r) => [relayedGame(r.games[0]), relayedGame(r.games[1])].flat() },
          { label: 'Length', cell: (r) => relayLength(r, now) },
          { label: 'Traffic', num: true, cell: (r) => relayTraffic(r) },
          { label: 'Server', cell: (r) => [r.server || '—', h('span', { class: 'sub' }, `cookie ${r.cookie}`)] },
        ],
        relayed,
        since(match.started_at, now) > keptDays * 86400
          ? `Unknown: the server keeps the relay's matches ${keptDays} days.`
          : match.home.profile_id == null && match.away.profile_id == null
            ? 'Unknown: no side reported its profile.'
            : 'Direct: the relay carried no game of these players while the match ran.',
      ),
    ),
    card(
      'Games',
      "A game counts when both games saw it the same, or only one reported it; each side's view where they differ",
      table(
        [
          { label: 'Game', cell: (row) => (row.first ? `${row.game.number}` : '') },
          {
            label: 'Status',
            cell: (row) => {
              if (!row.first) return '';
              const [name, tone] = GAME_STATUSES[row.game.status] || [row.game.status, null];
              return badge(tone, name);
            },
          },
          { label: 'Seen by', cell: (row) => row.seen },
          { label: 'Score', num: true, cell: (row) => `${row.view.score.home} – ${row.view.score.away}` },
          { label: 'Captains', cell: (row) => gameCell(row, 'captains', (c) => `${captainName(c.home)} vs ${captainName(c.away)}`) },
          { label: 'Stadium', cell: (row) => gameCell(row, 'stadium', (name) => STADIUM_NAMES[name] || name) },
          { label: 'Ending', cell: endingCell },
          { label: 'Length', cell: (row) => gameCell(row, 'seconds', gameLength) },
          {
            label: 'Replay',
            class: 'actions',
            cell: (row) => {
              const kept = row.first && replays.find((replay) => replay.game === row.game.number);
              return kept ? replayButtons(match, kept) : '';
            },
          },
        ],
        gameRows(games),
        'No game reported yet.',
      ),
    ),
    desyncs.length || outOfSync
      ? card(
        'Desync dossiers',
        'What each side\'s rollback knew at the first desync of a game, and the first field of the checksum that differs once both are in',
        desyncTable(
          desyncs,
          now,
          false,
          since(match.started_at, now) > dossierDays * 86400
            ? `None: the server keeps dossiers ${dossierDays} days.`
            : 'None came: only Recharged 1.1.6 and later send them, and a game sends its own with its next series.',
        ),
      )
      : null,
    card(
      'Reports',
      'As the games sent them, the first first; a report that came again is kept once',
      table(
        [
          { label: 'When', cell: (e) => [h('time', { datetime: e.at, title: dateTime.format(new Date(e.at)) }, clock.format(new Date(e.at))), h('span', { class: 'sub' }, ago(e.at, now))] },
          { label: 'Side', cell: (e) => [e.side === 'home' ? 'Home' : 'Away', h('span', { class: 'sub' }, teamName(bySide[e.side]))] },
          {
            label: 'Report',
            cell: (e) => {
              if (e.event === 'start') return 'Start';
              if (e.event === 'end') return `End: ${bySide[e.side].reporter?.reason || 'unknown'}`;
              const view = gameOf(e)?.[e.side];
              return view ? `Game ${e.game}: ${view.score.home} – ${view.score.away}` : `Game ${e.game}`;
            },
          },
          { label: 'Body', class: 'query', cell: (e) => h('code', { title: e.body }, e.body) },
        ],
        events,
        'No reports.',
      ),
    ),
  ];
}

// --- Monitoring ----------------------------------------------------------

/** What an error code means, in a few words; null for a code not known. The
 * game shows DWC's codes without their sign (GetOnlineErrorPopup). */
function errorMeaning(code) {
  if (NAS_ERRORS[code]) return NAS_ERRORS[code];
  if (code > 20101 && code < 21000) return `NAS refused (returncd ${code - 20000})`;
  if (code >= 23000 && code < 24000) return `NAS answered HTTP ${code - 23000}`;
  if (NETWORK_ERRORS.some(([low, high]) => code >= low && code <= high)) return 'Wii could not get online';
  if (code < 60000 || code > 99999) return null;
  const parts = [DWC_SEQUENCES[Math.floor(code / 10000)], DWC_PARTS[Math.floor((code % 10000) / 1000)], DWC_KINDS[code % 1000]];
  return parts.filter(Boolean).join(' · ') || null;
}

/** `part` of `whole` as a share, for a sub line. */
function share(part, whole) {
  return whole ? percent.format(part / whole) : '—';
}

/** A count that is not 0 stands out. */
function flagged(value, tone) {
  return value ? h('strong', { 'data-tone': tone, class: 'flag' }, integer.format(value)) : h('span', { class: 'zero' }, '0');
}

function incidentWhat(incident) {
  const [name, tone] = INCIDENTS[incident.kind] || [incident.kind, null];
  let detail = null;
  if (incident.kind === 'desync') {
    detail = incident.sync_check ? `Game ${incident.game} · ${syncText({ check: incident.sync_check, frame: incident.sync_frame })}` : `Game ${incident.game}`;
  } else if (incident.kind === 'disconnect') {
    detail = `Game ${incident.game}`;
  } else if (incident.kind === 'left') {
    detail = LEFT_HOW[incident.how] || incident.how;
  }
  return [badge(tone, name), detail && h('span', { class: 'sub' }, detail)];
}

// --- Monitoring timeline -------------------------------------------------

// What went wrong, in the timeline's order: the stack from its baseline up,
// each kind with its series color (admin.css, --series-2 to --series-5).
const PROBLEM_KINDS = [
  { kind: 'desync', name: 'Out of sync' },
  { kind: 'disconnect', name: 'Lost connection' },
  { kind: 'left', name: 'Left WFC' },
  { kind: 'error', name: 'Error codes' },
];
// The plots' heights in pixels, as admin.css sets them.
const PLAYERS_HEIGHT = 80;
const MATCHES_HEIGHT = 80;
const PROBLEMS_HEIGHT = 120;
// Hours between the time axis' labels.
const AXIS_HOURS = 6;

/** 0, then whole steps of 1, 2 or 5 × 10^n up to at least `max`. */
function niceTicks(max) {
  const rough = Math.max(1, max) / 2;
  const power = 10 ** Math.floor(Math.log10(rough));
  const step = Math.max(1, [1, 2, 5, 10].map((m) => m * power).find((value) => value >= rough));
  const ticks = [0];
  while (ticks[ticks.length - 1] < max || ticks.length < 2) ticks.push(ticks[ticks.length - 1] + step);
  return ticks;
}

/** The timeline's columns from the server's rows, and the matches in progress
 * as a step function: `levels` holds [time, matches from then on]. */
function timelineModel(timeline, now) {
  const start = Date.parse(timeline.from);
  const step = timeline.column_minutes * 60000;
  const columns = [];
  const byStart = new Map();
  for (let at = Math.floor(start / step) * step; at < now; at += step) {
    const column = { at, end: at + step, kinds: {}, codes: new Map(), total: 0, peak: 0 };
    for (const { kind } of PROBLEM_KINDS) column.kinds[kind] = 0;
    columns.push(column);
    byStart.set(at, column);
  }
  const totals = Object.fromEntries(PROBLEM_KINDS.map(({ kind }) => [kind, 0]));
  for (const problem of timeline.problems) {
    const column = byStart.get(Date.parse(problem.at));
    if (!column || !(problem.kind in column.kinds)) continue;
    column.kinds[problem.kind] += problem.count;
    column.total += problem.count;
    totals[problem.kind] += problem.count;
    if (problem.code != null) column.codes.set(problem.code, (column.codes.get(problem.code) || 0) + problem.count);
  }

  // +1 where a match starts, -1 where it stops; ends first at a tie.
  let level = 0;
  const changes = [];
  for (const match of timeline.matches) {
    const begun = Date.parse(match.started_at);
    const stopped = match.ended_at ? Date.parse(match.ended_at) : now;
    if (stopped <= start || begun >= now || stopped <= begun) continue;
    if (begun <= start) level += 1;
    else changes.push([begun, 1]);
    if (stopped < now) changes.push([stopped, -1]);
  }
  changes.sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  const levels = [[start, level]];
  for (const [at, delta] of changes) {
    level += delta;
    levels.push([at, level]);
  }
  // Each column's peak: its level at its start, then every change inside it.
  let index = 0;
  for (const column of columns) {
    while (index + 1 < levels.length && levels[index + 1][0] <= column.at) index += 1;
    let peak = levels[index][1];
    for (let next = index + 1; next < levels.length && levels[next][0] < column.end; next += 1) peak = Math.max(peak, levels[next][1]);
    column.peak = peak;
  }
  // Players online: the server's samples, the most of each span of
  // online_minutes, and each column's most.
  const onlineStep = (timeline.online_minutes || 10) * 60000;
  const online = (timeline.online || []).map((point) => ({ ...point, at: Date.parse(point.at) }));
  for (const point of online) {
    const column = byStart.get(Math.floor(point.at / step) * step);
    if (!column) continue;
    const most = column.online || { wfc: 0, playing: 0, recharged: 0 };
    column.online = {
      wfc: Math.max(most.wfc, point.wfc),
      playing: Math.max(most.playing, point.playing),
      recharged: Math.max(most.recharged, point.recharged),
    };
  }
  // Spectators of the live streams: the server's samples, the most of each
  // span of online_minutes, and each column's most.
  const spectators = (timeline.spectators || []).map((point) => ({ ...point, at: Date.parse(point.at) }));
  for (const point of spectators) {
    const column = byStart.get(Math.floor(point.at / step) * step);
    if (column) column.watching = Math.max(column.watching || 0, point.watching);
  }
  const onlineNow = timeline.online_now || { wfc: 0, playing: 0, recharged: 0 };
  return {
    start,
    now,
    step,
    columns,
    totals,
    online,
    onlineStep,
    onlineNow,
    spectators,
    watchingMost: Math.max(0, ...spectators.map((point) => point.watching)),
    onlineMost: Math.max(
      onlineNow.wfc,
      onlineNow.recharged,
      ...online.map((point) => Math.max(point.wfc, point.recharged)),
      ...spectators.map((point) => point.watching),
    ),
    levels,
    current: level,
    most: Math.max(0, ...levels.map(([, value]) => value)),
    worst: Math.max(0, ...columns.map((column) => column.total)),
  };
}

/** A sampled series as step paths in a plot's 0–1000 box: a run of adjacent
 * spans is one path, a span without a sample breaks it. `y` maps a value. */
function stepRuns(points, value, start, now, span, width, y) {
  const vx = (at) => (((Math.min(now, Math.max(start, at)) - start) / span) * 1000).toFixed(2);
  const runs = [];
  let run = null;
  for (const point of points) {
    const end = point.at + width;
    if (end <= start || point.at >= now) continue;
    if (run && run.next === point.at) run.d += ` V${y(value(point))} H${vx(end)}`;
    else {
      run = { from: Math.max(start, point.at), d: `M${vx(point.at)},${y(value(point))} H${vx(end)}` };
      runs.push(run);
    }
    run.next = end;
  }
  return runs.map((each) => ({ line: each.d, area: `${each.d} V__BASE__ H${vx(each.from)} Z` }));
}

/** A plot's horizontal hairlines and the y-axis labels for `ticks`. */
function yAxis(ticks, height, format = count) {
  const top = ticks[ticks.length - 1];
  const y = (value) => height - (value / top) * height;
  const labels = h('div', { class: 'tl-y', 'aria-hidden': 'true' });
  const grid = h('div', { class: 'tl-grid', 'aria-hidden': 'true' });
  for (const value of ticks) {
    const label = h('span', null, format(value));
    label.style.top = `${y(value)}px`;
    labels.append(label);
    const line = h('span', { class: value === 0 ? 'tl-base' : null });
    line.style.top = `${Math.min(height - 1, y(value))}px`;
    grid.append(line);
  }
  return { labels, grid, y };
}

function timelineChart(timeline, now) {
  const model = timelineModel(timeline, now);
  const { start, step, columns, totals } = model;
  const span = now - start;
  const x = (at) => ((at - start) / span) * 100;
  const hours = Math.round(span / 3600000);

  // Players online: logged in to WFC as an area, with Recharged open as a
  // line, by the server's samples (gaps where it took none).
  const playerTicks = niceTicks(model.onlineMost);
  const playerAxis = yAxis(playerTicks, PLAYERS_HEIGHT);
  const py = (value) => Math.min(PLAYERS_HEIGHT - 1, Math.max(1, playerAxis.y(value))).toFixed(1);
  const players = svg('svg', { viewBox: `0 0 1000 ${PLAYERS_HEIGHT}`, preserveAspectRatio: 'none', 'aria-hidden': 'true' });
  for (const run of stepRuns(model.online, (point) => point.wfc, start, now, span, model.onlineStep, py)) {
    players.append(
      svg('path', { class: 'tl-area', 'data-kind': 'online', d: run.area.replace('__BASE__', `${PLAYERS_HEIGHT}`) }),
      svg('path', { class: 'tl-line', 'data-kind': 'online', d: run.line, 'vector-effect': 'non-scaling-stroke' }),
    );
  }
  for (const run of stepRuns(model.online, (point) => point.recharged, start, now, span, model.onlineStep, py)) {
    players.append(svg('path', { class: 'tl-line', 'data-kind': 'recharged', d: run.line, 'vector-effect': 'non-scaling-stroke' }));
  }
  // Watching the live streams (the Streams page), dashed: people too, but
  // not players.
  for (const run of stepRuns(model.spectators, (point) => point.watching, start, now, span, model.onlineStep, py)) {
    players.append(svg('path', { class: 'tl-line', 'data-kind': 'watching', d: run.line, 'vector-effect': 'non-scaling-stroke' }));
  }
  const playerDot = h('span', { class: 'tl-dot', 'data-kind': 'online' });
  playerDot.style.top = `${playerAxis.y(model.onlineNow.wfc)}px`;
  const playerCross = h('span', { class: 'tl-cross' });
  const playerPlot = h(
    'div',
    { class: 'tl-plot', style: { height: `${PLAYERS_HEIGHT}px` } },
    playerAxis.grid,
    h('div', { class: 'tl-clip' }, players),
    playerDot,
    !model.online.length && !model.spectators.length && h('div', { class: 'tl-none' }, h('span', null, 'No samples yet: the server counts the players online every minute.')),
    playerCross,
  );

  // Matches in progress: a step area, its line 2px whatever the width.
  const matchTicks = niceTicks(model.most);
  const matchAxis = yAxis(matchTicks, MATCHES_HEIGHT);
  const vx = (at) => ((at - start) / span) * 1000;
  // 1px in from the plot's edges, so a 2px line at 0 or the top shows whole.
  const vy = (value) => Math.min(MATCHES_HEIGHT - 1, Math.max(1, matchAxis.y(value))).toFixed(1);
  let path = `M0,${vy(model.levels[0][1])}`;
  for (const [at, value] of model.levels.slice(1)) path += ` H${vx(at).toFixed(2)} V${vy(value)}`;
  path += ' H1000';
  const area = svg('svg', { viewBox: `0 0 1000 ${MATCHES_HEIGHT}`, preserveAspectRatio: 'none', 'aria-hidden': 'true' });
  area.append(
    svg('path', { class: 'tl-area', d: `${path} V${MATCHES_HEIGHT} H0 Z` }),
    svg('path', { class: 'tl-line', d: path, 'vector-effect': 'non-scaling-stroke' }),
  );
  const endDot = h('span', { class: 'tl-dot' });
  endDot.style.top = `${matchAxis.y(model.current)}px`;
  const matchCross = h('span', { class: 'tl-cross' });
  const matchPlot = h('div', { class: 'tl-plot', style: { height: `${MATCHES_HEIGHT}px` } }, matchAxis.grid, h('div', { class: 'tl-clip' }, area), endDot, matchCross);

  // What went wrong: one stacked column per period, 2px apart.
  const problemTicks = niceTicks(model.worst);
  const problemAxis = yAxis(problemTicks, PROBLEMS_HEIGHT);
  const unit = PROBLEMS_HEIGHT / problemTicks[problemTicks.length - 1];
  const bars = h('div', { class: 'tl-clip' });
  const columnNodes = new Map();
  for (const column of columns) {
    if (!column.total) continue;
    const stack = h('div', { class: 'tl-stack' });
    let shown = 0;
    for (const { kind } of PROBLEM_KINDS) {
      const value = column.kinds[kind];
      if (!value) continue;
      // The 2px gaps come out of the segments above the first, so the stack
      // stays as tall as its total.
      const height = Math.max(2, value * unit - (shown ? 2 : 0));
      stack.append(h('span', { class: 'tl-seg', 'data-kind': kind, style: { height: `${height.toFixed(1)}px` } }));
      shown += 1;
    }
    const node = h('div', { class: 'tl-col' }, stack);
    node.style.left = `${x(column.at)}%`;
    node.style.width = `${(step / span) * 100}%`;
    bars.append(node);
    columnNodes.set(column.at, node);
  }
  const problemCross = h('span', { class: 'tl-cross' });
  const problemPlot = h(
    'div',
    { class: 'tl-plot', style: { height: `${PROBLEMS_HEIGHT}px` } },
    problemAxis.grid,
    bars,
    !model.worst && h('div', { class: 'tl-none' }, h('span', null, `Nothing went wrong in the last ${hours} hours.`)),
    problemCross,
  );

  // The error codes on the timeline, the lowest first, and what they mean:
  // the readout names a column's codes, this key says what they are. It is
  // outside the chart: pointing at it leaves the chart and shows it whole.
  const keyEntries = new Map();
  for (const code of [...new Set(columns.flatMap((column) => [...column.codes.keys()]))].sort((a, b) => a - b)) {
    keyEntries.set(code, h('div', { class: 'tl-code' }, h('dt', null, String(code)), h('dd', null, errorMeaning(code) || 'unknown')));
  }
  const codeKey = keyEntries.size > 0 && h('dl', { class: 'tl-codes', 'data-kind': 'error' }, ...keyEntries.values());

  // Local time: a label every AXIS_HOURS hours, the day's name at midnight.
  const axis = h('div', { class: 'tl-x', 'aria-hidden': 'true' });
  const tick = new Date(start);
  tick.setMinutes(0, 0, 0);
  while (tick.getTime() <= start || tick.getHours() % AXIS_HOURS) tick.setHours(tick.getHours() + 1);
  for (; tick.getTime() < now; tick.setHours(tick.getHours() + AXIS_HOURS)) {
    const left = x(tick.getTime());
    if (left > 94) break;
    const label = h('span', null, tick.getHours() === 0 ? weekdayDay.format(tick) : hourMinute.format(tick));
    label.style.left = `${left}%`;
    axis.append(label);
    for (const plot of [playerPlot, matchPlot, problemPlot]) {
      const line = h('span', { class: 'tl-vline', 'aria-hidden': 'true' });
      line.style.left = `${left}%`;
      plot.prepend(line);
    }
  }
  axis.append(h('span', { class: 'tl-now' }, 'now'));

  // The readout for the picked column: every series, values first.
  const tip = h('div', { class: 'tl-tip', 'aria-hidden': 'true' });
  const chart = h(
    'div',
    {
      class: 'tl-chart',
      tabindex: '0',
      role: 'group',
      'aria-label': `Last ${hours} hours: ${model.onlineNow.wfc} players online now, at most ${model.onlineMost}; ${model.current} matches in progress now, at most ${model.most} at once; ${count(columns.reduce((sum, column) => sum + column.total, 0))} problems. Arrow keys step through the half hours; the table below lists them.`,
    },
    h(
      'div',
      { class: 'tl-head' },
      h('span', { class: 'tl-key', 'data-kind': 'online' }),
      h('strong', null, 'Players online'),
      h('span', { class: 'sub' }, `${count(model.onlineNow.wfc)} now · ${count(model.onlineMost)} at most`),
      h('span', { class: 'tl-legend' }, h('span', { class: 'tl-key', 'data-kind': 'recharged' }), 'With Recharged open', h('span', { class: 'sub' }, `${count(model.onlineNow.recharged)} now`)),
      model.spectators.length > 0 &&
        h('span', { class: 'tl-legend' }, h('span', { class: 'tl-key', 'data-kind': 'watching' }), h('a', { href: '/admin/streams' }, 'Watching streams'), h('span', { class: 'sub' }, `${count(model.watchingMost)} at most`)),
    ),
    h('div', { class: 'tl-row' }, playerAxis.labels, playerPlot),
    h('div', { class: 'tl-head' }, h('span', { class: 'tl-key', 'data-kind': 'matches' }), h('strong', null, 'Matches in progress'), h('span', { class: 'sub' }, `${count(model.current)} now · ${count(model.most)} at most`)),
    h('div', { class: 'tl-row' }, matchAxis.labels, matchPlot),
    h(
      'div',
      { class: 'tl-head' },
      h('strong', null, 'What went wrong'),
      PROBLEM_KINDS.map(({ kind, name }) => h('span', { class: 'tl-legend' }, h('span', { class: 'tl-swatch', 'data-kind': kind }), name, h('span', { class: 'sub' }, count(totals[kind])))),
    ),
    h('div', { class: 'tl-row' }, problemAxis.labels, problemPlot),
    h('div', { class: 'tl-row' }, h('span'), axis),
    tip,
  );

  const show = () => {
    for (const node of columnNodes.values()) node.classList.remove('is-active');
    const column = columns.find((candidate) => candidate.at === timelineView.column);
    // The picked column's codes stand out in the key.
    for (const [code, entry] of keyEntries) entry.classList.toggle('is-dim', Boolean(column) && !column.codes.has(code));
    if (!column) {
      timelineView.column = null;
      chart.classList.remove('is-picking');
      return;
    }
    chart.classList.add('is-picking');
    columnNodes.get(column.at)?.classList.add('is-active');
    const middle = Math.min(100, Math.max(0, x(column.at + step / 2)));
    for (const cross of [playerCross, matchCross, problemCross]) cross.style.left = `${middle}%`;
    const value = (number) => h('strong', { class: number ? null : 'zero' }, count(number));
    const codes = [...column.codes].sort((a, b) => b[1] - a[1] || a[0] - b[0]);
    tip.replaceChildren(
      ...[
        h('span', { class: 'tl-tip-when' }, `${weekdayDay.format(column.at)} ${hourMinute.format(column.at)}–${hourMinute.format(column.end)}`),
        column.online && h('span', { class: 'tl-tip-row' }, h('span', { class: 'tl-key', 'data-kind': 'online' }), value(column.online.wfc), 'players online at most'),
        column.online && h('span', { class: 'tl-tip-row' }, h('span', { class: 'tl-key', 'data-kind': 'recharged' }), value(column.online.recharged), 'with Recharged open'),
        column.online && h('span', { class: 'tl-tip-row' }, h('span', { class: 'tl-key' }), value(column.online.playing), 'in an online match'),
        column.watching != null && h('span', { class: 'tl-tip-row' }, h('span', { class: 'tl-key', 'data-kind': 'watching' }), value(column.watching), 'watching streams at most'),
        h('span', { class: 'tl-tip-row' }, h('span', { class: 'tl-key', 'data-kind': 'matches' }), value(column.peak), 'matches at most'),
        ...PROBLEM_KINDS.map(({ kind, name }) => h('span', { class: 'tl-tip-row' }, h('span', { class: 'tl-key', 'data-kind': kind }), value(column.kinds[kind]), name)),
        codes.length > 0 && h('span', { class: 'tl-tip-codes' }, codes.map(([code, times]) => (times > 1 ? `${code} ×${times}` : `${code}`)).join(' · ')),
      ].filter(Boolean),
    );
    // Beside the crosshair, on the side with room.
    tip.style.left = `calc(var(--tl-gutter) + (100% - var(--tl-gutter)) * ${middle / 100})`;
    tip.dataset.side = middle > 60 ? 'left' : 'right';
  };
  const pick = (event) => {
    const rect = problemPlot.getBoundingClientRect();
    const fraction = (event.clientX - rect.left) / rect.width;
    timelineView.column = fraction < 0 || fraction > 1 ? null : Math.floor((start + fraction * span) / step) * step;
    show();
  };
  chart.addEventListener('pointermove', pick);
  chart.addEventListener('pointerdown', pick);
  chart.addEventListener('pointerleave', () => {
    if (timelineView.focused) return;
    timelineView.column = null;
    show();
  });
  chart.addEventListener('keydown', (event) => {
    const index = columns.findIndex((column) => column.at === timelineView.column);
    const last = columns.length - 1;
    const moves = { ArrowLeft: Math.max(0, index - 1), ArrowRight: index < 0 ? last : Math.min(last, index + 1), Home: 0, End: last };
    if (event.key === 'Escape') timelineView.column = null;
    else if (event.key in moves) timelineView.column = columns[moves[event.key]].at;
    else return;
    event.preventDefault();
    show();
  });
  chart.addEventListener('focus', () => {
    timelineView.focused = true;
    if (timelineView.column == null) timelineView.column = columns[columns.length - 1].at;
    show();
  });
  // A poll replaces the chart: only a blur that leaves it in the page is
  // the reader moving on.
  chart.addEventListener('blur', () => {
    setTimeout(() => {
      if (!chart.isConnected || document.activeElement === chart) return;
      timelineView.focused = false;
      timelineView.column = null;
      show();
    });
  });
  // Back to the new chart once render() has put it in the page.
  if (timelineView.focused) queueMicrotask(() => chart.isConnected && chart.focus({ preventScroll: true }));
  show();

  // The same numbers without the chart: every half hour with something in it.
  const rows = columns.filter((column) => column.total || column.peak || column.online?.wfc || column.watching).reverse();
  const details = h(
    'details',
    { class: 'tl-table', open: timelineView.table },
    h('summary', null, 'Show as a table'),
    table(
      [
        { label: 'From', cell: (c) => `${weekdayDay.format(c.at)} ${hourMinute.format(c.at)}` },
        { label: 'Players at most', num: true, cell: (c) => (c.online ? integer.format(c.online.wfc) : '—') },
        { label: 'Recharged open', num: true, cell: (c) => (c.online ? integer.format(c.online.recharged) : '—') },
        { label: 'Watching streams', num: true, cell: (c) => (c.watching != null ? integer.format(c.watching) : '—') },
        { label: 'Matches at most', num: true, cell: (c) => integer.format(c.peak) },
        ...PROBLEM_KINDS.map(({ kind, name }) => ({ label: name, num: true, cell: (c) => flagged(c.kinds[kind], kind === 'desync' ? 'serious' : 'warning') })),
        { label: 'Codes', class: 'wrap', cell: (c) => [...c.codes].map(([code, times]) => (times > 1 ? `${code} ×${times}` : `${code}`)).join(', ') },
      ],
      rows,
      `No matches and nothing wrong in the last ${hours} hours.`,
    ),
  );
  details.addEventListener('toggle', () => {
    timelineView.table = details.open;
  });

  return h(
    'section',
    { class: 'card' },
    h('header', { class: 'card-head' }, h('h2', null, `Last ${hours} hours`), h('p', null, `Players online and those watching streams, the matches Recharged builds reported, and what went wrong, by ${timeline.column_minutes} minutes; your local time`)),
    h('div', { class: 'timeline' }, chart, codeKey, details),
  );
}

/** A side of a desync: who, its build and platform, how to name the code at
 * its callers, and its dossier to save. */
function dossierSide(desync, side) {
  const dossier = desync[side];
  if (!dossier) return h('span', { class: 'sub' }, 'No dossier yet');
  return [
    h('a', { href: playerPath(dossier.profile_id) }, who(dossier.player, dossier.mii, `Profile ${dossier.profile_id}`)),
    h('span', { class: 'sub' }, h('code', null, dossier.build), ` · ${dossier.platform || 'unknown platform'}`),
    h('span', { class: 'sub', title: dossier.symbolize }, h('a', { href: `/admin/api/desyncs/${desync.match_id}/${desync.game}/${side}`, download: '' }, 'Raw dossier')),
  ];
}

function divergenceWhat(desync) {
  if (!desync.kind) return h('span', { class: 'sub' }, 'Waiting for the other side');
  const [name, tone, about] = DIVERGENCES[desync.kind] || [desync.kind, null, null];
  const where = desync.field_index == null ? null : `Frame ${integer.format(desync.diverged_frame)} · field ${desync.field_index}`;
  return [h('span', { title: about }, badge(tone, name)), where && h('span', { class: 'sub' }, where)];
}

/** The field where the two sides diverged, as each side took it: its raw
 * caller, then what the server reads in it. */
function divergenceField(desync) {
  if (desync.field_index == null) return h('span', { class: 'sub' }, '—');
  const line = (label, field) => h('span', { class: 'sub' }, `${label} `, field ? h('code', null, field) : 'no field there');
  return [
    line('Home', desync.home_field),
    line('Away', desync.away_field),
    !desync.same_binary && h('span', { class: 'sub' }, 'Different binaries: compared by place, each caller in its own module'),
  ];
}

/** Where one side's binary took a field: raw caller, then its kind. */
function spotText(spot) {
  return [
    spot.field ? h('code', null, spot.field) : h('span', { class: 'sub' }, 'no field'),
    h('span', { class: 'sub' }, h('code', null, spot.build), ` · ${spot.platform || 'unknown platform'}`),
  ];
}

/** The games with desync dossiers, the Monitoring's (`withMatch`) or one
 * match's. */
function desyncTable(desyncs, now, withMatch, empty) {
  const game = (d) => `Game ${d.game} · frame ${integer.format(d.frame)} · ${d.release}`;
  return table(
    [
      { label: 'When', cell: (d) => ago(d.at, now) },
      withMatch
        ? { label: 'Match', cell: (d) => [h('a', { href: `/admin/matches/${d.match_id}` }, `Match ${d.match_id}`), h('span', { class: 'sub' }, game(d))] }
        : { label: 'Game', cell: (d) => [`Game ${d.game}`, h('span', { class: 'sub' }, `frame ${integer.format(d.frame)}`)] },
      { label: 'Diverged', cell: divergenceWhat },
      { label: 'Field', class: 'wrap', cell: divergenceField },
      { label: 'Home', class: 'wrap', cell: (d) => dossierSide(d, 'home') },
      { label: 'Away', class: 'wrap', cell: (d) => dossierSide(d, 'away') },
      { label: '', class: 'actions', cell: (d) => h('a', { class: 'button', href: `/admin/api/desyncs/${d.match_id}/${d.game}`, download: '' }, 'Text') },
    ],
    desyncs,
    empty,
  );
}

function renderMonitoring(data, now) {
  const content = data.content;
  if (!content) return [unreachable(data.error)];
  const { days, by_day: byDay, by_build: byBuild, by_stadium: byStadium, incidents, errors, desyncs, divergences, refusals } = content;
  const sum = (field) => byDay.reduce((total, day) => total + day[field], 0);
  const [matches, games] = [sum('matches'), sum('games')];
  const recent = refusals.filter((refusal) => since(refusal.last_at, now) < days * 86400);
  const window = `Last ${days} days`;
  const build = (name) => (name ? h('code', null, name) : h('span', { class: 'sub' }, 'Not named'));

  return [
    timelineChart(content.timeline, now),
    h(
      'section',
      { class: 'tiles', 'aria-label': 'Key figures' },
      tile('Games', count(games), `${count(matches)} matches · ${window.toLowerCase()}`),
      tile('Out of sync', count(sum('desyncs')), `${share(sum('desyncs'), games)} of games`),
      tile('Lost connection', count(sum('disconnects')), `${share(sum('disconnects'), games)} of games`),
      tile('Abandoned', count(sum('abandoned')), `${share(sum('abandoned'), matches)} of matches`),
      tile('Left WFC mid-match', count(sum('left')), 'Games that left before their end'),
      tile('Error codes', count(sum('errors')), `${count(errors.length)} different`),
      tile('Refused reports', count(recent.length), `${recent.length === 1 ? 'Profile' : 'Profiles'} refused lately`),
    ),
    card(
      'Incidents',
      `${window}, the newest first: what went wrong for a side of a match`,
      table(
        [
          { label: 'When', cell: (i) => [h('time', { datetime: i.at, title: dateTime.format(new Date(i.at)) }, ago(i.at, now))] },
          { label: 'What', cell: incidentWhat },
          { label: 'Player', cell: (i) => [who(i.player, i.mii), h('span', { class: 'sub' }, h('a', { href: playerPath(i.profile_id) }, `Profile ${i.profile_id}`))] },
          { label: 'Match', cell: (i) => [h('a', { href: `/admin/matches/${i.match_id}` }, `Match ${i.match_id}`), h('span', { class: 'sub' }, i.side === 'home' ? 'Home' : 'Away')] },
          { label: 'Build', cell: (i) => build(i.build) },
        ],
        incidents,
        `Nothing went wrong in the last ${days} days.`,
      ),
    ),
    card(
      'Error codes',
      `${window}: the numbers error popups showed players, the most frequent first`,
      table(
        [
          { label: 'Code', cell: (e) => [h('code', null, String(e.code)), errorMeaning(e.code) && h('span', { class: 'sub' }, errorMeaning(e.code))] },
          { label: 'Times', num: true, cell: (e) => integer.format(e.count) },
          { label: 'Players', num: true, cell: (e) => [integer.format(e.players), h('span', { class: 'sub' }, `${integer.format(e.addresses)} ${e.addresses === 1 ? 'address' : 'addresses'}`)] },
          { label: 'When', class: 'wrap', cell: (e) => (e.phases.length ? e.phases.map((phase) => PHASES[phase] || phase).join(', ') : h('span', { class: 'sub' }, 'unknown')) },
          { label: 'Builds', class: 'wrap', cell: (e) => (e.builds.length ? e.builds.flatMap((name, index) => [index ? ', ' : null, h('code', null, name)]) : h('span', { class: 'sub' }, 'not named')) },
          { label: 'Last', cell: (e) => ago(e.last_at, now) },
        ],
        errors,
        `No error codes in the last ${days} days.`,
      ),
    ),
    card(
      'Desync dossiers',
      'Games out of sync whose Recharged builds sent what their rollback knew, the newest first: once both sides are in, the first field of the checksum that differs. The text has both sides whole, for reading or for a debugger',
      desyncTable(desyncs, now, true, 'No desync dossier yet: only Recharged 1.1.6 and later send them.'),
    ),
    card(
      'Where games diverge',
      `${window}: the fields both dossiers of a game point at, the most frequent first, by the two sides' binaries. A caller is an offset in its own side's game module`,
      table(
        [
          { label: 'Diverged', cell: (v) => [divergenceWhat({ kind: v.kind }), h('span', { class: 'sub' }, v.release)].flat() },
          { label: 'Home', class: 'wrap', cell: (v) => spotText(v.home) },
          { label: 'Away', class: 'wrap', cell: (v) => [...spotText(v.away), !v.same_binary && h('span', { class: 'sub' }, 'Another binary')] },
          { label: 'Games', num: true, cell: (v) => integer.format(v.games) },
          { label: 'Last', cell: (v) => ago(v.last_at, now) },
        ],
        divergences,
        `No game in the last ${days} days had both dossiers point at a field.`,
      ),
    ),
    card(
      'By day',
      'UTC days; a game counts once, however many sides reported it; players online at most, as sampled every minute',
      table(
        [
          { label: 'Day', cell: (d) => calendarDay.format(new Date(d.day)) },
          { label: 'Players online', num: true, cell: (d) => (d.peak_online == null ? '—' : integer.format(d.peak_online)) },
          { label: 'Matches', num: true, cell: (d) => integer.format(d.matches) },
          { label: 'Abandoned', num: true, cell: (d) => flagged(d.abandoned, 'warning') },
          { label: 'Games', num: true, cell: (d) => integer.format(d.games) },
          { label: 'Out of sync', num: true, cell: (d) => flagged(d.desyncs, 'serious') },
          { label: 'Lost connection', num: true, cell: (d) => flagged(d.disconnects, 'warning') },
          { label: 'Left WFC', num: true, cell: (d) => flagged(d.left, 'warning') },
          { label: 'Errors', num: true, cell: (d) => flagged(d.errors, 'warning') },
        ],
        byDay,
        'No days.',
      ),
    ),
    card(
      'By build',
      "Each build's own series and the games it reported; a build from before reports named it shows as not named",
      table(
        [
          { label: 'Build', cell: (b) => build(b.build) },
          { label: 'Series', num: true, cell: (b) => integer.format(b.sides) },
          { label: 'Games', num: true, cell: (b) => integer.format(b.games) },
          { label: 'Out of sync', num: true, cell: (b) => [flagged(b.desyncs, 'serious'), h('span', { class: 'sub' }, share(b.desyncs, b.games))] },
          { label: 'Lost connection', num: true, cell: (b) => [flagged(b.disconnects, 'warning'), h('span', { class: 'sub' }, share(b.disconnects, b.games))] },
          { label: 'Left WFC', num: true, cell: (b) => flagged(b.left, 'warning') },
          { label: 'Last seen', cell: (b) => ago(b.last_seen, now) },
        ],
        byBuild,
        `No series reported in the last ${days} days.`,
      ),
    ),
    card(
      'By stadium',
      'Where games go out of sync',
      table(
        [
          { label: 'Stadium', cell: (s) => STADIUM_NAMES[s.stadium] || s.stadium },
          { label: 'Games', num: true, cell: (s) => integer.format(s.games) },
          { label: 'Out of sync', num: true, cell: (s) => [flagged(s.desyncs, 'serious'), h('span', { class: 'sub' }, share(s.desyncs, s.games))] },
          { label: 'Lost connection', num: true, cell: (s) => [flagged(s.disconnects, 'warning'), h('span', { class: 'sub' }, share(s.disconnects, s.games))] },
        ],
        byStadium,
        `No games reported in the last ${days} days.`,
      ),
    ),
    card(
      'Refused reports',
      'Reports of known profiles the server did not take, the latest first: a game whose matches show no reports from its side is often here',
      table(
        [
          { label: 'Player', cell: (r) => [who(r.player, r.mii, 'Unknown'), h('span', { class: 'sub' }, h('a', { href: playerPath(r.profile_id) }, `Profile ${r.profile_id}`))] },
          { label: 'Why', cell: (r) => [REFUSALS[r.kind] || r.kind, h('span', { class: 'sub' }, r.problem)] },
          { label: 'Reports', num: true, cell: (r) => integer.format(r.count) },
          { label: 'From', cell: (r) => h('code', null, r.address) },
          { label: 'Last', cell: (r) => [ago(r.last_at, now), h('span', { class: 'sub' }, `first ${ago(r.first_at, now).textContent}`)] },
        ],
        refusals,
        'No report was refused.',
      ),
    ),
  ];
}

// --- Streams -------------------------------------------------------------

// The Streams page's charts: the seats held, and the upload by what it went
// for, stacked; each series with its color (admin.css).
const SEAT_SERIES = [
  { kind: 'spectators', name: 'Spectators', value: (point) => point.spectators, area: true },
  { kind: 'admins', name: 'Admins watching', value: (point) => point.admins },
  { kind: 'downloads', name: 'Replays downloading', value: (point) => point.downloads },
];
const UPLOAD_SERIES = [
  { kind: 'live', name: 'Live', value: (point) => point.live },
  { kind: 'catch-up', name: 'Catching up', value: (point) => point.catch_up },
  { kind: 'replay', name: 'Replays', value: (point) => point.replay },
];
// Each chart's pick and table, across the polls that draw it again.
const streamViews = {
  recent: { at: null, focused: false, table: false },
  history: { at: null, focused: false, table: false },
};

/** Bytes a second. */
function rate(value) {
  return `${bytes(value)}/s`;
}

/** Ticks for bytes up to `max`, in whole KiB or MiB. */
function byteTicks(max) {
  const unit = max >= 1048576 ? 1048576 : 1024;
  return niceTicks(max / unit).map((value) => value * unit);
}

/** Labels every `minutes` of local time from `start` to `now`, with a line
 * in each plot; at midnight the day, when the labels are hours apart. */
function timeAxis(start, now, minutes, plots) {
  const span = now - start;
  const axis = h('div', { class: 'tl-x', 'aria-hidden': 'true' });
  const tick = new Date(start);
  tick.setSeconds(0, 0);
  while (tick.getTime() <= start || (tick.getHours() * 60 + tick.getMinutes()) % minutes) tick.setMinutes(tick.getMinutes() + 1);
  for (; tick.getTime() < now; tick.setMinutes(tick.getMinutes() + minutes)) {
    const left = ((tick.getTime() - start) / span) * 100;
    if (left > 92) break;
    const midnight = minutes >= 60 && tick.getHours() === 0 && tick.getMinutes() === 0;
    const label = h('span', null, midnight ? weekdayDay.format(tick) : hourMinute.format(tick));
    label.style.left = `${left}%`;
    axis.append(label);
    for (const plot of plots) {
      const line = h('span', { class: 'tl-vline', 'aria-hidden': 'true' });
      line.style.left = `${left}%`;
      plot.prepend(line);
    }
  }
  axis.append(h('span', { class: 'tl-now' }, 'now'));
  return axis;
}

/** A chart of samples from `start` to `now`, each `width` ms wide: plots of
 * step lines (a plot that says so stacks its series), a crosshair and a
 * readout for the sample picked, and the samples as a table. */
function seriesChart({ view, label, points, start, now, width, axisMinutes, plots, when, readout, empty, columns, rowEmpty }) {
  const span = now - start;
  const x = (at) => ((at - start) / span) * 100;
  const rows = [];
  const plotNodes = [];
  const crosses = [];
  for (const plot of plots) {
    const format = plot.bytes ? rate : count;
    // A stacked series stands on those before it.
    const level = (point, index) =>
      plot.stacked
        ? plot.series.slice(0, index + 1).reduce((sum, series) => sum + series.value(point), 0)
        : plot.series[index].value(point);
    const most = Math.max(0, ...points.map((point) => Math.max(...plot.series.map((_, index) => level(point, index)))));
    const axis = yAxis(plot.bytes ? byteTicks(most) : niceTicks(most), plot.height, format);
    const y = (value) => Math.min(plot.height - 1, Math.max(1, axis.y(value))).toFixed(1);
    const drawing = svg('svg', { viewBox: `0 0 1000 ${plot.height}`, preserveAspectRatio: 'none', 'aria-hidden': 'true' });
    // The top of a stack first: the series below draw over it.
    for (let index = plot.series.length - 1; index >= 0; index -= 1) {
      const series = plot.series[index];
      for (const run of stepRuns(points, (point) => level(point, index), start, now, span, width, y)) {
        if (series.area || plot.stacked) {
          drawing.append(svg('path', { class: 'tl-area', 'data-kind': series.kind, d: run.area.replace('__BASE__', `${plot.height}`) }));
        }
        drawing.append(svg('path', { class: 'tl-line', 'data-kind': series.kind, d: run.line, 'vector-effect': 'non-scaling-stroke' }));
      }
    }
    const cross = h('span', { class: 'tl-cross' });
    crosses.push(cross);
    const node = h(
      'div',
      { class: 'tl-plot', style: { height: `${plot.height}px` } },
      axis.grid,
      h('div', { class: 'tl-clip' }, drawing),
      !points.length && h('div', { class: 'tl-none' }, h('span', null, empty)),
      cross,
    );
    plotNodes.push(node);
    const latest = points[points.length - 1];
    rows.push(
      h(
        'div',
        { class: 'tl-head' },
        h('strong', null, plot.title),
        plot.series.map((series) =>
          h('span', { class: 'tl-legend' }, h('span', { class: 'tl-key', 'data-kind': series.kind }), series.name, latest && h('span', { class: 'sub' }, format(series.value(latest)))),
        ),
      ),
      h('div', { class: 'tl-row' }, axis.labels, node),
    );
  }
  const axis = timeAxis(start, now, axisMinutes, plotNodes);

  const tip = h('div', { class: 'tl-tip', 'aria-hidden': 'true' });
  const chart = h('div', { class: 'tl-chart', tabindex: '0', role: 'group', 'aria-label': label }, rows, h('div', { class: 'tl-row' }, h('span'), axis), tip);
  const value = (number, format) => h('strong', { class: number ? null : 'zero' }, format(number));
  const show = () => {
    const point = points.find((candidate) => candidate.at === view.at);
    if (!point) {
      view.at = null;
      chart.classList.remove('is-picking');
      return;
    }
    chart.classList.add('is-picking');
    const middle = Math.min(100, Math.max(0, x(point.at + width / 2)));
    for (const cross of crosses) cross.style.left = `${middle}%`;
    tip.replaceChildren(
      h('span', { class: 'tl-tip-when' }, when(point)),
      ...plots.flatMap((plot) =>
        plot.series.map((series) =>
          h('span', { class: 'tl-tip-row' }, h('span', { class: 'tl-key', 'data-kind': series.kind }), value(series.value(point), plot.bytes ? rate : count), series.name),
        ),
      ),
      ...readout(point).map(([number, text, format]) => h('span', { class: 'tl-tip-row' }, h('span', { class: 'tl-key' }), value(number, format || count), text)),
    );
    // Beside the crosshair, on the side with room.
    tip.style.left = `calc(var(--tl-gutter) + (100% - var(--tl-gutter)) * ${middle / 100})`;
    tip.dataset.side = middle > 60 ? 'left' : 'right';
  };
  const pick = (event) => {
    const rect = plotNodes[0].getBoundingClientRect();
    const fraction = (event.clientX - rect.left) / rect.width;
    const at = start + fraction * span;
    view.at = fraction < 0 || fraction > 1 ? null : (points.find((point) => point.at <= at && at < point.at + width)?.at ?? null);
    show();
  };
  chart.addEventListener('pointermove', pick);
  chart.addEventListener('pointerdown', pick);
  chart.addEventListener('pointerleave', () => {
    if (view.focused) return;
    view.at = null;
    show();
  });
  chart.addEventListener('keydown', (event) => {
    if (!points.length) return;
    const index = points.findIndex((point) => point.at === view.at);
    const last = points.length - 1;
    const moves = { ArrowLeft: Math.max(0, index - 1), ArrowRight: index < 0 ? last : Math.min(last, index + 1), Home: 0, End: last };
    if (event.key === 'Escape') view.at = null;
    else if (event.key in moves) view.at = points[moves[event.key]].at;
    else return;
    event.preventDefault();
    show();
  });
  chart.addEventListener('focus', () => {
    view.focused = true;
    if (view.at == null && points.length) view.at = points[points.length - 1].at;
    show();
  });
  // A poll replaces the chart: only a blur that leaves it in the page is
  // the reader moving on.
  chart.addEventListener('blur', () => {
    setTimeout(() => {
      if (!chart.isConnected || document.activeElement === chart) return;
      view.focused = false;
      view.at = null;
      show();
    });
  });
  if (view.focused) queueMicrotask(() => chart.isConnected && chart.focus({ preventScroll: true }));
  show();

  // The same numbers without the chart: the samples with something in them.
  const details = h(
    'details',
    { class: 'tl-table', open: view.table },
    h('summary', null, 'Show as a table'),
    table(
      columns,
      points.filter((point) => plots.some((plot) => plot.series.some((series) => series.value(point))) || readout(point).some(([number]) => number)).reverse(),
      rowEmpty,
    ),
  );
  details.addEventListener('toggle', () => {
    view.table = details.open;
  });
  return h('div', { class: 'timeline wide-axis' }, chart, details);
}

/** The plots of both Streams charts: seats and upload. */
function streamPlots(seats, upload) {
  return [
    { title: seats, height: 80, series: SEAT_SERIES },
    { title: upload, height: 80, bytes: true, stacked: true, series: UPLOAD_SERIES },
  ];
}

/** A live stream watched now: what it is, from what its spectators see. */
function watchedStream(row) {
  const info = row.info;
  const versus = (home, away) => `${(home && home.name) || 'Not drawn yet'} vs ${(away && away.name) || 'not drawn yet'}`;
  if (row.kind === 'match') {
    return [
      h('a', { href: `/admin/matches/${row.id}` }, `Match ${row.id}`),
      h('span', { class: 'sub' }, info ? versus(info.home, info.away) : 'Not in the database'),
    ];
  }
  return [
    h('span', null, `Set ${row.id}`),
    h('span', { class: 'sub' }, info ? `${info.tournament.name} · ${versus(info.home, info.away)}` : 'Not in the database'),
  ];
}

function watchedGames(row) {
  const games = (row.info && row.info.games) || [];
  if (!games.length) return h('span', { class: 'sub' }, 'None over yet');
  return games.map((game) => `${game.score.home}–${game.score.away}`).join(' · ');
}

function renderStreams(data, now) {
  // Database down: the controls keep what they last showed.
  if (!data.content) return [unreachable(data.error)];
  const sent = data.content.streams;
  streamControls.load(sent, data.viewer.owner);
  if (!sent) {
    return [banner({ level: 'pending', title: 'No streams on this server', detail: 'It keeps no replays (REPLAYS is off), so its games do not stream.' })];
  }
  const { limits } = sent;
  const every = sent.every_seconds * 1000;
  // A point counts the seconds before it.
  const recent = sent.recent.map((point) => ({ ...point, at: Date.parse(point.at) - every }));
  const columnWidth = sent.history_minutes * 60000;
  const history = sent.history.map((column) => ({ ...column, at: Date.parse(column.at) }));
  const last = recent[recent.length - 1];
  const sum = (field) => recent.reduce((total, point) => total + point[field], 0);
  const seatsIn =
    limits.total == null
      ? `${plural(sent.taken, 'seat', 'seats')} taken · no limit in all`
      : `${count(sent.taken)} of ${plural(limits.total, 'seat', 'seats')} taken`;
  const upload = last ? last.live + last.catch_up + last.replay : 0;
  const recentStart = now - 15 * 60000;
  const historyStart = now - sent.history_hours * 3600000;

  return [
    h(
      'section',
      { class: 'tiles', 'aria-label': 'Now' },
      tile('Spectators', count(sent.now.spectators), `${seatsIn} · ${plural(sent.now.admins, 'admin', 'admins')} watching too`),
      tile('Replays downloading', count(sent.now.downloads), 'Each takes a seat in all'),
      tile('Upload', last ? rate(upload) : '—', last ? `Live ${rate(last.live)} · catching up ${rate(last.catch_up)} · replays ${rate(last.replay)}` : 'No sample yet'),
      tile('Games held', count(sent.games), `${count(sent.streaming)} under way · ${bytes(sent.held)} in memory`),
      tile('Joined lately', count(sum('joins')), `Last 15 minutes · ${count(sum('refused'))} turned away · ${count(sum('ended'))} ended by an owner`),
    ),
    card(
      'Watched now',
      'The live streams someone watches, the most watched first',
      table(
        [
          { label: 'Stream', cell: watchedStream },
          { label: 'Games', class: 'wrap', cell: watchedGames },
          {
            label: 'Spectators',
            num: true,
            cell: (row) => [
              limits.per_stream == null ? integer.format(row.spectators) : `${integer.format(row.spectators)} / ${integer.format(limits.per_stream)}`,
              row.full && h('span', { class: 'sub' }, badge('warning', 'Full')),
            ],
          },
          { label: 'Admins', num: true, cell: (row) => integer.format(row.admins) },
        ],
        sent.watched,
        sent.stopped ? 'Nobody watches: the live streams are stopped.' : 'Nobody watches a live stream now.',
      ),
    ),
    h(
      'section',
      { class: 'card' },
      h('header', { class: 'card-head' }, h('h2', null, 'Last 15 minutes'), h('p', null, `A sample every ${sent.every_seconds} seconds: the most seats held in it, and the upload; your local time`)),
      seriesChart({
        view: streamViews.recent,
        label: `Last 15 minutes: ${count(sent.now.spectators)} spectators now, uploading ${last ? rate(upload) : 'nothing yet'}. Arrow keys step through the samples; the table below lists them.`,
        points: recent,
        start: recentStart,
        now,
        width: every,
        axisMinutes: 5,
        plots: streamPlots('Seats held', 'Upload'),
        when: (point) => `${clock.format(point.at)}–${clock.format(point.at + every)}`,
        readout: (point) => [
          [point.joins, 'joined'],
          [point.refused, 'turned away'],
          [point.ended, 'ended by an owner'],
          [point.replays, 'replays begun'],
          [point.games, 'games held'],
        ],
        empty: 'No sample yet: the server takes one every few seconds.',
        columns: [
          { label: 'At', cell: (point) => clock.format(point.at + every) },
          { label: 'Spectators', num: true, cell: (point) => integer.format(point.spectators) },
          { label: 'Admins', num: true, cell: (point) => integer.format(point.admins) },
          { label: 'Downloads', num: true, cell: (point) => integer.format(point.downloads) },
          { label: 'Live', num: true, cell: (point) => rate(point.live) },
          { label: 'Catching up', num: true, cell: (point) => rate(point.catch_up) },
          { label: 'Replays', num: true, cell: (point) => rate(point.replay) },
          { label: 'Joined', num: true, cell: (point) => integer.format(point.joins) },
          { label: 'Turned away', num: true, cell: (point) => integer.format(point.refused) },
          { label: 'Ended', num: true, cell: (point) => integer.format(point.ended) },
          { label: 'Games', num: true, cell: (point) => integer.format(point.games) },
        ],
        rowEmpty: 'Nothing streamed in the last 15 minutes.',
      }),
    ),
    h(
      'section',
      { class: 'card' },
      h(
        'header',
        { class: 'card-head' },
        h('h2', null, `Last ${sent.history_hours} hours`),
        h('p', null, `By ${sent.history_minutes} minutes, every server added up: the most seats held in a minute, and the upload on average; your local time`),
      ),
      seriesChart({
        view: streamViews.history,
        label: `Last ${sent.history_hours} hours of streams. Arrow keys step through the columns; the table below lists them.`,
        points: history,
        start: historyStart,
        now,
        width: columnWidth,
        axisMinutes: 360,
        plots: streamPlots('Seats held at most', 'Upload on average'),
        when: (column) => `${weekdayDay.format(column.at)} ${hourMinute.format(column.at)}–${hourMinute.format(column.at + columnWidth)}`,
        readout: (column) => [
          [column.joins, 'joined'],
          [column.refused, 'turned away'],
          [column.ended, 'ended by an owner'],
          [column.replays, 'replays begun'],
          [column.games, 'games held at most'],
        ],
        empty: 'No samples yet: the server keeps one every minute.',
        columns: [
          { label: 'From', cell: (column) => `${weekdayDay.format(column.at)} ${hourMinute.format(column.at)}` },
          { label: 'Spectators', num: true, cell: (column) => integer.format(column.spectators) },
          { label: 'Admins', num: true, cell: (column) => integer.format(column.admins) },
          { label: 'Downloads', num: true, cell: (column) => integer.format(column.downloads) },
          { label: 'Upload', num: true, cell: (column) => rate(column.live + column.catch_up + column.replay) },
          { label: 'Joined', num: true, cell: (column) => integer.format(column.joins) },
          { label: 'Turned away', num: true, cell: (column) => flagged(column.refused, 'warning') },
          { label: 'Ended', num: true, cell: (column) => integer.format(column.ended) },
          { label: 'Replays', num: true, cell: (column) => integer.format(column.replays) },
          { label: 'Games', num: true, cell: (column) => integer.format(column.games) },
        ],
        rowEmpty: `Nothing streamed in the last ${sent.history_hours} hours.`,
      }),
    ),
  ];
}

/** The Streams page's controls (docs/reports.md, "Streams"): the switch
 * that stops every live stream, and the limits. Like the launcher's message,
 * the card stays out of the polled page so typing survives each refresh.
 * Owners change them; the other admins see them. None on a server without
 * replays, whose games do not stream. */
const streamControls = {
  node: null,
  state: null,
  owner: false,
  busy: false,
  refill: false, // The fields take the limits of the next poll.

  load(state, owner) {
    if (!state) {
      if (this.node) this.node.remove();
      this.node = null;
      return;
    }
    this.owner = owner;
    if (!this.node) this.build(state);
    this.state = state;
    if (this.refill) {
      this.fill(state.limits);
      this.refill = false;
    }
    this.show();
  },

  build(state) {
    this.inputs = {};
    const limit = (key, least, most, label, about) => {
      const input = h('input', { type: 'number', min: String(least), max: String(most), step: '1', placeholder: 'no limit', disabled: !this.owner });
      this.inputs[key] = input;
      return h('label', { class: 'editor-field' }, h('span', null, label), input, h('small', null, about));
    };
    const fields = [
      limit('per_stream', 0, state.most_seats, 'Seats a game', 'Spectators of one match or tournament set. 0: only admins watch.'),
      limit('total', 0, state.most_seats, 'Seats in all', 'Every stream together, replays downloaded too: what the server sends at most.'),
      limit('per_address', 1, state.most_seats, 'Streams an address', 'Live streams one address watches at once (an IPv6 address with its /64).'),
      limit('catch_up_kib', 1, state.most_kib, 'Catch-up speed (KiB/s)', 'Spectators who catch up with a game and replays, all together. The live edge never waits.'),
    ];
    this.fill(state.limits);
    this.trim = h('input', { type: 'checkbox' });
    this.saveButton = h('button', { class: 'button primary', type: 'submit' }, 'Save');
    this.saveStatus = h('span', { class: 'editor-status', role: 'status' });
    this.stopButton = h('button', { type: 'button', onclick: () => this.stop(!this.state.stopped) });
    this.stopStatus = h('span', { class: 'editor-status', role: 'status' });
    this.stopAbout = h('p');
    this.badge = h('span');
    this.limitsShown = h('p', { class: 'editor-note' });
    this.node = h(
      'section',
      { class: 'card stream-controls' },
      h('header', { class: 'card-head' }, h('h2', null, 'Live streams'), this.badge),
      h(
        'div',
        { class: 'operation' },
        h(
          'p',
          null,
          "Anyone may watch the RANKED matches and tournament sets on the launcher's Live page. Each spectator takes a seat while they watch, and so does each replay downloaded; when the seats are taken, the next is turned away until one leaves. Admins watching from here take a seat that is counted but never refused.",
        ),
        this.stopAbout,
        h('div', { class: 'editor-actions' }, this.stopButton, this.stopStatus),
      ),
      h(
        'form',
        { class: 'editor', onsubmit: (event) => { event.preventDefault(); this.save(); } },
        h('div', { class: 'editor-row' }, fields),
        this.limitsShown,
        this.owner && h('label', { class: 'editor-check' }, this.trim, h('span', null, 'Apply now: the newest live streams over the new limits end (their spectators do not reconnect)')),
        this.owner && h('div', { class: 'editor-actions' }, this.saveButton, this.saveStatus),
      ),
    );
    document.getElementById('body').before(this.node);
  },

  /** `limits` into the fields. */
  fill(limits) {
    for (const [key, input] of Object.entries(this.inputs)) input.value = limits[key] ?? '';
  },

  show() {
    const { stopped, switched, limits, set } = this.state;
    this.badge.replaceChildren(stopped ? badge('critical', 'Stopped') : badge('good', 'Running'));
    const by = switched ? ` by ${switched.changed_by}, ${dateTime.format(new Date(switched.changed_at))}` : '';
    this.stopAbout.textContent = stopped
      ? `Stopped${by}: every spectator but an admin is turned away, across restarts, until an owner lets the streams go on.`
      : 'The stop ends every live stream at once, the admins’ too, and turns away every spectator but an admin, across restarts, until an owner lets the streams go on. Replays being downloaded finish.';
    this.stopButton.className = stopped ? 'button primary' : 'button destroy';
    this.stopButton.textContent = stopped ? 'Let the streams go on' : 'Stop every live stream';
    this.stopButton.disabled = this.busy;
    this.stopButton.hidden = !this.owner;
    const seats = (limit) => (limit == null ? 'no limit' : count(limit));
    const speed = limits.catch_up_kib == null ? 'no limit' : `${count(limits.catch_up_kib)} KiB/s`;
    const how = set ? `Set by ${set.changed_by}, ${dateTime.format(new Date(set.changed_at))}.` : 'No limit set yet.';
    this.limitsShown.textContent = `In force: a game ${seats(limits.per_stream)} · in all ${seats(limits.total)} · an address ${seats(limits.per_address)} · catching up ${speed}. ${how} An empty field is no limit.`;
    this.saveButton.disabled = this.busy;
  },

  say(status, text, tone) {
    status.textContent = text;
    status.dataset.tone = tone || '';
  },

  async stop(enabled) {
    const ask = enabled
      ? 'Stop every live stream now? Every spectator is cut off, the admins too, and only admins may watch until an owner lets the streams go on, across restarts.'
      : 'Let the streams go on? Anyone may watch again, within the limits.';
    if (!window.confirm(ask)) return;
    this.busy = true;
    this.say(this.stopStatus, enabled ? 'Stopping…' : 'Letting them go on…');
    this.show();
    try {
      const answer = await send('PUT', '/admin/api/streams/stop', { enabled });
      this.state.stopped = enabled;
      this.say(this.stopStatus, enabled ? `Stopped: ${plural(answer.ended, 'live stream', 'live streams')} ended.` : 'The streams go on.', 'good');
    } catch (error) {
      this.say(this.stopStatus, error.message, 'critical');
    }
    this.busy = false;
    this.show();
    poll();
  },

  async save() {
    const form = { trim: this.trim.checked };
    for (const [key, input] of Object.entries(this.inputs)) form[key] = input.value === '' ? null : Number(input.value);
    if (form.trim && !window.confirm('End the newest live streams over the new limits now? Their spectators do not reconnect.')) return;
    this.busy = true;
    this.say(this.saveStatus, 'Saving…');
    this.show();
    try {
      const answer = await send('PUT', '/admin/api/streams/limits', form);
      this.trim.checked = false;
      this.refill = true;
      this.say(
        this.saveStatus,
        form.trim ? `Saved: ${plural(answer.ended, 'live stream', 'live streams')} over them ended.` : 'Saved: the next spectator gets a seat by them.',
        'good',
      );
    } catch (error) {
      this.say(this.saveStatus, error.message, 'critical');
    }
    this.busy = false;
    this.show();
    poll();
  },
};

// --- Leaderboards --------------------------------------------------------

function renderLeaderboards(data, now) {
  const content = data.content;
  if (!content) return [unreachable(data.error)];
  const { totals, categories, current = [], top, found } = content;

  const choices = h(
    'div',
    { class: 'segmented', role: 'group', 'aria-label': 'Board' },
    CATEGORIES.map((name, index) =>
      h(
        'button',
        {
          type: 'button',
          'aria-pressed': String(index === category),
          onclick: () => {
            category = index;
            render(lastData);
          },
        },
        name,
      ),
    ),
  );
  const leaders = top.filter((entry) => entry.category === category);
  const currentBoard = current.find((board) => board.category === category);
  const past = (content.past || []).find((board) => board.category === category);
  // Players with a game this season (or day), linked profiles as one.
  const playersOf = (c) => (current.find((board) => board.category === c)?.players ?? 0);
  const standings = [
    { label: 'Rank', num: true, cell: (e) => `${e.rank}` },
    {
      label: 'Player',
      cell: (e) => {
        // A Recharged player's WFC profiles are one row, its points added up.
        const ids = e.profile_ids && e.profile_ids.length ? e.profile_ids : [e.profile_id];
        const profiles = ids.length > 1 ? `Profiles ${ids.join(', ')}` : `Profile ${ids[0]}`;
        return [who(e.player, e.name, 'Unknown'), h('span', { class: 'sub' }, profiles)];
      },
    },
    { label: 'Region', cell: (e) => REGIONS[e.region] || `${e.region}` },
    { label: 'Score', num: true, cell: (e) => integer.format(e.score) },
    { label: 'Wins', num: true, cell: (e) => (e.wins == null ? '—' : integer.format(e.wins)) },
    { label: 'Losses', num: true, cell: (e) => (e.losses == null ? '—' : integer.format(e.losses)) },
  ];
  const daily = DAILY_BOARDS.has(category);
  const leadersNote = currentBoard
    ? `${calendarDay.formatRange(new Date(currentBoard.first_day), new Date(currentBoard.last_day))} · ${count(currentBoard.players)} ${currentBoard.players === 1 ? 'player' : 'players'} · the first 10, ranked as the game ranks them`
    : `The first 10 of this ${daily ? 'day' : 'season'}, ranked as the game ranks them`;
  const pastNote = past
    ? `${calendarDay.formatRange(new Date(past.first_day), new Date(past.last_day))} · ${count(past.players)} ${past.players === 1 ? 'player' : 'players'} · kept when the game started the next one`
    : `The final standings, once a ${daily ? 'day' : 'season'} with scores has ended`;

  return [
    h(
      'section',
      { class: 'tiles', 'aria-label': 'Key figures' },
      tile('Entries', count(totals.entries), 'Rows in scores'),
      tile('Players', count(totals.players), 'This season, linked profiles as one'),
      tile('Last score', totals.last_put ? ago(totals.last_put, now) : '—', totals.last_put ? dateTime.format(new Date(totals.last_put)) : 'No scores yet'),
      tile('Boards in use', [`${categories.length}`, h('small', null, `/ ${CATEGORIES.length}`)], 'Categories with scores'),
    ),
    found &&
      card(
        'Found',
        `The rows of the current boards that match “${pageSearch.text}”, with their rank`,
        table(
          [
            { label: 'Board', cell: (e) => CATEGORIES[e.category] || `${e.category}` },
            ...standings,
            { label: 'Updated', cell: (e) => ago(e.updated_at, now) },
          ],
          found,
          `No row on any board matches “${pageSearch.text}”.`,
        ),
      ),
    card(
      'Leaders',
      leadersNote,
      table(
        [...standings, { label: 'Updated', cell: (e) => ago(e.updated_at, now) }],
        leaders,
        `No scores on ${CATEGORIES[category]} yet.`,
      ),
      choices,
    ),
    card(
      daily ? 'Last day' : 'Last season',
      pastNote,
      table(
        [...standings, { label: 'Last played', cell: (e) => dateTime.format(new Date(e.updated_at)) }],
        past ? past.top : [],
        `No ${daily ? 'day' : 'season'} of ${CATEGORIES[category]} has ended with scores yet.`,
      ),
    ),
    card(
      'Boards',
      ['Entries by category and region, from ', h('code', null, 'scores')],
      table(
        [
          { label: 'Category', cell: (c) => [CATEGORIES[c.category] || `Category ${c.category}`, h('span', { class: 'sub' }, `#${c.category}`)] },
          { label: 'Entries', num: true, cell: (c) => integer.format(c.players) },
          { label: 'Players', num: true, cell: (c) => integer.format(playersOf(c.category)) },
          { label: 'JP', num: true, cell: (c) => integer.format(c.jp) },
          { label: 'US', num: true, cell: (c) => integer.format(c.us) },
          { label: 'EU', num: true, cell: (c) => integer.format(c.eu) },
          { label: 'KR', num: true, cell: (c) => integer.format(c.kr) },
          { label: 'Top score', num: true, cell: (c) => integer.format(c.top_score) },
          { label: 'Last score', cell: (c) => ago(c.last_put, now) },
        ],
        categories,
        'No scores yet. They appear after the first match played online.',
      ),
    ),
  ];
}

// --- Database ------------------------------------------------------------

function sparkline() {
  const rates = samples.map((sample) => sample.rate);
  const top = Math.max(1, ...rates);
  const width = HISTORY - 1;
  const height = 36;
  // Newest at the right edge; y leaves room for the 2px stroke.
  const x = (index) => width - (rates.length - 1 - index);
  const y = (rate) => height - 2 - (rate / top) * (height - 4);
  const points = rates.map((rate, index) => `${x(index)},${y(rate).toFixed(2)}`).join(' ');

  const plot = svg('svg', { viewBox: `0 0 ${width} ${height}`, preserveAspectRatio: 'none', 'aria-hidden': 'true' });
  plot.append(svg('line', { class: 'spark-base', x1: 0, x2: width, y1: height - 0.5, y2: height - 0.5, 'vector-effect': 'non-scaling-stroke' }));
  if (rates.length > 1) {
    plot.append(
      svg('polygon', { class: 'spark-area', points: `${x(0)},${height} ${points} ${width},${height}` }),
      svg('polyline', { class: 'spark-line', points, 'vector-effect': 'non-scaling-stroke' }),
    );
  }

  const box = h('div', { class: 'spark', role: 'img', 'aria-label': `Transactions per second over the last ${rates.length} polls` }, plot);
  const showHover = () => {
    box.querySelectorAll('.spark-dot, .spark-tip').forEach((node) => node.remove());
    if (hover == null || !rates.length) return;
    // The inverse of x(), clamped to the samples there are.
    const index = Math.min(rates.length - 1, Math.max(0, Math.round(hover * width) - width + rates.length - 1));
    const sample = samples[index];
    const left = `${(x(index) / width) * 100}%`;
    const dot = h('span', { class: 'spark-dot' });
    dot.style.left = left;
    dot.style.top = `${(y(sample.rate) / height) * 100}%`;
    const tip = h('span', { class: 'spark-tip' }, `${sample.rate.toFixed(1)}/s · ${clock.format(sample.at)}`);
    tip.style.left = left;
    box.append(dot, tip);
  };
  box.addEventListener('pointermove', (event) => {
    const rect = box.getBoundingClientRect();
    hover = Math.min(1, Math.max(0, (event.clientX - rect.left) / rect.width));
    showHover();
  });
  box.addEventListener('pointerleave', () => {
    hover = null;
    showHover();
  });
  showHover();
  return box;
}

/** Turns the transaction counters into a rate since the last poll. */
function sample(data) {
  const db = data.content;
  if (!db) return;
  const at = new Date(data.now);
  const total = db.commits + db.rollbacks;
  if (previous && total >= previous.total && at > previous.at) {
    samples.push({ at, rate: (total - previous.total) / ((at - previous.at) / 1000) });
    samples = samples.slice(-HISTORY);
  }
  previous = { at, total };
}

function renderDatabase(data, now) {
  const db = data.content;
  const pool = data.server.pool;
  if (!db) {
    return [
      unreachable(data.error),
      h(
        'section',
        { class: 'tiles' },
        tile('Server uptime', duration(since(data.server.started_at, now)), `Revision ${data.server.revision.slice(0, 7)}`),
        tile('Connection pool', `${pool.size}`, `${pool.idle} idle of ${pool.max} max`),
      ),
    ];
  }

  const usage = db.open_connections / db.max_connections;
  const meter = h(
    'div',
    {
      class: 'meter',
      'data-level': usage >= 0.9 ? 'serious' : usage >= 0.75 ? 'warning' : null,
      role: 'meter',
      'aria-valuemin': 0,
      'aria-valuemax': db.max_connections,
      'aria-valuenow': db.open_connections,
      'aria-label': 'Connections used',
    },
    h('div', { class: 'meter-fill' }),
  );
  meter.firstChild.style.width = `${Math.min(100, usage * 100)}%`;
  const blocks = db.blocks_hit + db.blocks_read;
  const rows = db.tables.reduce((sum, table) => sum + table.rows, 0);
  const rate = samples.at(-1);
  const tone = { active: 'accent', 'idle in transaction': 'warning', 'idle in transaction (aborted)': 'critical' };

  const cards = {
    tables: () =>
      card(
        'Tables',
        "Row counts are PostgreSQL's estimates · the largest first",
        table(
          [
            { label: 'Table', cell: (t) => h('code', null, t.name) },
            { label: 'Rows', num: true, cell: (t) => integer.format(t.rows) },
            { label: 'Size', num: true, cell: (t) => bytes(t.total_bytes) },
            { label: 'Indexes', num: true, cell: (t) => bytes(t.index_bytes) },
            { label: 'Dead rows', num: true, cell: (t) => integer.format(t.dead_rows) },
            { label: 'Seq. scans', num: true, cell: (t) => count(t.seq_scans) },
            { label: 'Index scans', num: true, cell: (t) => (t.index_scans == null ? '—' : count(t.index_scans)) },
            { label: 'Vacuumed', cell: (t) => ago(t.last_vacuum, now) },
            { label: 'Analyzed', cell: (t) => ago(t.last_analyze, now) },
          ],
          db.tables,
          'No tables.',
        ),
      ),
    connections: () =>
      card(
        'Connections',
        'Clients of PostgreSQL, besides this dashboard',
        table(
          [
            { label: 'PID', num: true, cell: (c) => `${c.pid}` },
            { label: 'State', cell: (c) => badge(tone[c.state], c.state || 'unknown') },
            { label: 'For', cell: (c) => (c.state_since ? duration(since(c.state_since, now)) : '—') },
            { label: 'Application', cell: (c) => [c.application || '—', h('span', { class: 'sub' }, [c.user, c.database].filter(Boolean).join(' @ '))] },
            { label: 'Client', cell: (c) => c.client || 'local socket' },
            { label: 'Connected', cell: (c) => (c.connected_at ? ago(c.connected_at, now) : '—') },
            { label: 'Waiting for', cell: (c) => c.wait || '—' },
            { label: 'Query', class: 'query', cell: (c) => (c.query ? h('code', { title: c.query }, c.query) : '—') },
          ],
          db.connections,
          'No other connections.',
        ),
      ),
    migrations: () =>
      card(
        'Migrations',
        'Applied by the server when it starts · the latest first',
        table(
          [
            { label: 'Version', cell: (m) => h('code', null, `${m.version}`) },
            { label: 'Description', cell: (m) => m.description },
            { label: 'Applied', cell: (m) => ago(m.installed_on, now) },
            { label: 'Took', num: true, cell: (m) => (m.execution_ms < 1 ? '<1 ms' : `${integer.format(m.execution_ms)} ms`) },
            { label: 'Status', cell: (m) => badge(m.success ? 'good' : 'critical', m.success ? 'Applied' : 'Failed') },
          ],
          db.migrations,
          'No migrations applied.',
        ),
      ),
  };
  const counts = {
    tables: integer.format(db.tables.length),
    connections: integer.format(db.connections.length),
    migrations: integer.format(db.migrations.length),
  };

  return [
    banner(databaseHealth(db, now)),
    h(
      'section',
      { class: 'tiles', 'aria-label': 'Key figures' },
      tile('Uptime', duration(since(db.started_at, now)), `Since ${dateTime.format(new Date(db.started_at))}`),
      tile('Size', bytes(db.size_bytes), `${db.tables.length} tables · ≈${count(rows)} rows`),
      tile('Connections', [`${db.open_connections}`, h('small', null, `/ ${db.max_connections}`)], `${db.active_connections} active · pool ${pool.size}/${pool.max}`, meter),
      tile('Cache hit ratio', blocks ? percent.format(db.blocks_hit / blocks) : '—', `${count(db.blocks_read)} blocks read from disk`),
      tile('Transactions', rate ? [rate.rate.toFixed(1), h('small', null, '/s')] : '—', `${count(db.commits)} commits · ${count(db.rollbacks)} rollbacks`, sparkline()),
    ),
    databaseTabs.render(counts),
    cards[databaseTabs.tab](),
  ];
}

/** The Database page's tabs below its figures, one card each, kept in the
 * address (#connections) so a reload stays on them. Every poll brings all
 * three: a tab only redraws. */
const databaseTabs = {
  NAMES: { tables: 'Tables', connections: 'Connections', migrations: 'Migrations' },
  tab: 'tables',

  read() {
    const tab = window.location.hash.slice(1);
    this.tab = Object.hasOwn(this.NAMES, tab) ? tab : 'tables';
  },

  go(tab) {
    this.tab = tab;
    const hash = tab === 'tables' ? '' : `#${tab}`;
    window.history.replaceState(null, '', `${window.location.pathname}${window.location.search}${hash}`);
    if (lastData) render(lastData);
  },

  render(counts) {
    // A redraw keeps the focus on the tab that had it.
    const had = document.activeElement?.dataset?.tab;
    const node = h(
      'div',
      { class: 'segmented page-tabs', role: 'group', 'aria-label': 'Database' },
      Object.entries(this.NAMES).map(([name, label]) =>
        h(
          'button',
          { type: 'button', 'aria-pressed': String(name === this.tab), 'data-tab': name, onclick: () => this.go(name) },
          label,
          counts[name] && h('span', { class: 'tab-count' }, counts[name]),
        ),
      ),
    );
    if (had) queueMicrotask(() => node.querySelector(`[data-tab="${had}"]`)?.focus());
    return node;
  },
};

databaseTabs.read();
if (section.api === 'database') {
  window.addEventListener('hashchange', () => {
    databaseTabs.read();
    if (lastData) render(lastData);
  });
}

// --- Logs ----------------------------------------------------------------

/** The Logs page's controls. They stay out of the polled page, so typing
 * survives each refresh. */
// The search box of the Players and Leaderboards lists: it stays above the
// page while the page refreshes, and the server searches with every refresh
// (?q=), so it finds profiles beyond the rows a page shows.
const pageSearch = {
  placeholders: {
    players: 'Search: Mii, player, profile, friend code, console or address',
    leaderboards: 'Search: Mii, player or profile',
  },
  text: '',
  typing: null,

  // The page's box, when it has one (the lists, not a profile's page).
  shown() {
    return !route.id && Object.hasOwn(this.placeholders, section.api);
  },

  query() {
    return this.shown() && this.text ? `?${new URLSearchParams({ q: this.text })}` : '';
  },

  build() {
    if (!this.shown()) return;
    const label = this.placeholders[section.api];
    const input = h('input', {
      type: 'search',
      placeholder: label,
      'aria-label': label,
      oninput: () => {
        clearTimeout(this.typing);
        this.typing = setTimeout(() => {
          this.text = input.value.trim();
          poll();
        }, 300);
      },
    });
    document.getElementById('body').before(h('section', { class: 'card log-tools', 'aria-label': 'Search' }, input));
  },
};

const logs = {
  node: null,
  day: null, // The file shown, or null for the newest.
  level: '', // The least severe level shown, or '' for all.
  text: '',
  paused: false,
  typing: null, // The search's pending refresh.

  query() {
    const params = new URLSearchParams();
    if (this.day) params.set('day', this.day);
    if (this.level) params.set('level', this.level);
    if (this.text) params.set('q', this.text);
    const query = params.toString();
    return query && `?${query}`;
  },

  load(content) {
    if (!this.node) this.build();
    const days = content.files.map((file) => file.day);
    // The file asked for is gone: follow the newest again.
    if (this.day && !days.includes(this.day)) this.day = null;
    const select = this.node.querySelector('select');
    if (select.dataset.days !== days.join()) {
      select.dataset.days = days.join();
      select.replaceChildren(
        ...days.map((day, index) => h('option', { value: day }, `${calendarDay.format(new Date(day))}${index ? '' : ' · newest'}`)),
      );
    }
    select.value = content.day;
  },

  build() {
    const select = h('select', {
      'aria-label': 'Day',
      onchange: () => {
        this.day = select.selectedIndex > 0 ? select.value : null;
        poll();
      },
    });
    const levels = h(
      'div',
      { class: 'segmented', role: 'group', 'aria-label': 'Levels' },
      [['', 'All'], ['warn', 'Warnings and errors'], ['error', 'Errors']].map(([level, name]) =>
        h(
          'button',
          {
            type: 'button',
            'aria-pressed': String(level === this.level),
            onclick: (event) => {
              this.level = level;
              for (const button of levels.children) button.setAttribute('aria-pressed', String(button === event.currentTarget));
              poll();
            },
          },
          name,
        ),
      ),
    );
    const search = h('input', {
      type: 'search',
      placeholder: 'Search',
      'aria-label': 'Search the lines',
      oninput: () => {
        clearTimeout(this.typing);
        this.typing = setTimeout(() => {
          this.text = search.value.trim();
          poll();
        }, 300);
      },
    });
    const pause = h(
      'button',
      {
        class: 'button',
        type: 'button',
        'aria-pressed': 'false',
        onclick: () => {
          this.paused = !this.paused;
          pause.setAttribute('aria-pressed', String(this.paused));
          pause.textContent = this.paused ? 'Resume' : 'Pause';
          if (!this.paused) poll();
          else {
            clearTimeout(timer);
            setLive('paused', 'Paused');
          }
        },
      },
      'Pause',
    );
    this.node = h('section', { class: 'card log-tools', 'aria-label': 'Filters' }, select, levels, search, pause);
    document.getElementById('body').before(this.node);
  },
};

function renderLogs(data, now) {
  const content = data.content;
  if (!content) return [banner({ level: 'critical', title: 'Logs unreadable', detail: data.error || 'No answer.' })];
  if (!content.dir) {
    return [banner({ level: 'warning', title: 'No log files', detail: 'The server logs to stderr only. Set LOG_DIR to keep a file per day and read it here.' })];
  }
  if (!content.files.length) {
    return [banner({ level: 'pending', title: 'No log files yet', detail: `The server writes them to ${content.dir}.` })];
  }
  logs.load(content);
  const filtered = logs.level || logs.text;
  const note = [
    `${integer.format(content.matched)} ${filtered ? 'matching ' : ''}${content.matched === 1 ? 'line' : 'lines'}, newest first`,
    content.lines.length < content.matched && `the last ${integer.format(content.lines.length)} shown`,
    content.partial && `only the file's last ${bytes(content.scanned_bytes)} searched: download it for the rest`,
  ].filter(Boolean).join(' · ');

  const lines = table(
    [
      {
        label: 'Time',
        cell: (line) => h('time', { datetime: line.time, title: dateTime.format(new Date(line.time)) }, clock.format(new Date(line.time))),
      },
      {
        label: 'Level',
        cell: (line) => {
          const [name, tone] = LEVELS[line.level] || [line.level, null];
          return badge(tone, name);
        },
      },
      { label: 'Source', cell: (line) => (line.target ? h('code', null, line.target) : '—') },
      { label: 'Message', class: 'log-text', cell: (line) => line.text },
    ],
    content.lines,
    filtered ? 'No lines match.' : 'Nothing logged on this day yet.',
  );
  lines.classList.add('log-lines');

  return [
    card(calendarDay.format(new Date(content.day)), note, lines),
    card(
      'Files',
      `One per day (UTC) in ${content.dir}; the oldest go after LOG_RETENTION_DAYS`,
      table(
        [
          { label: 'Day', cell: (file) => [calendarDay.format(new Date(file.day)), file.day === content.day && h('span', { class: 'sub' }, 'Shown above')] },
          { label: 'Size', num: true, cell: (file) => bytes(file.bytes) },
          { label: 'Last written', cell: (file) => ago(file.modified, now) },
          { label: '', class: 'actions', cell: (file) => h('a', { class: 'button', href: `/admin/api/logs/${file.day}`, download: '' }, 'Download') },
        ],
        content.files,
        'No files.',
      ),
    ),
  ];
}

// --- Stats ---------------------------------------------------------------

/** A UTC day (`2026-12-04`) moved by `days`. */
function shiftDay(day, days) {
  const date = new Date(`${day}T00:00:00Z`);
  date.setUTCDate(date.getUTCDate() + days);
  return date.toISOString().slice(0, 10);
}

const calendarMonth = new Intl.DateTimeFormat(undefined, { month: 'long', year: 'numeric', timeZone: 'UTC' });

/** `value` per one of `of`, or a dash for none. */
function perOne(value, of, digits = 1) {
  return of ? (value / of).toFixed(digits) : '—';
}

// The page's controls: the span (two days, both included, UTC), the mode,
// how the periods group, and the CSV of the span.
const statsView = {
  node: null,
  from: null, // The span asked for; null for the server's default.
  to: null,
  mode: 'ranked',
  by: 'day',

  query() {
    const params = new URLSearchParams({ mode: this.mode, by: this.by });
    if (this.from) params.set('from', this.from);
    if (this.to) params.set('to', this.to);
    return `?${params}`;
  },

  /** Spans one click away, by the server's today and seasons. */
  shortcuts(content) {
    const today = content.today;
    return [
      ['Today', today, today],
      ['7 days', shiftDay(today, -6), today],
      ['30 days', shiftDay(today, -29), today],
      ['This season', content.season.first, content.season.last],
      ['Last season', content.previous_season.first, content.previous_season.last],
      ['This month', `${today.slice(0, 8)}01`, today],
      ['All', content.first_day || today, today],
    ];
  },

  load(content) {
    if (!this.node) this.build();
    // The span as the server read it (turned round, or its default).
    this.from = content.from;
    this.to = content.to;
    if (document.activeElement !== this.fromInput) this.fromInput.value = content.from;
    if (document.activeElement !== this.toInput) this.toInput.value = content.to;
    this.spans.replaceChildren(
      ...this.shortcuts(content).map(([name, from, to]) =>
        h(
          'button',
          {
            type: 'button',
            'aria-pressed': String(from === content.from && to === content.to),
            onclick: () => {
              this.from = from;
              this.to = to;
              poll();
            },
          },
          name,
        ),
      ),
    );
    const span = new URLSearchParams({ from: content.from, to: content.to, mode: content.mode });
    this.download.href = `/admin/api/stats.csv?${span}`;
    this.download.title = `${plural(content.totals.rows, 'row', 'rows')}: one per character of each game, every column of game_stats with the players' names`;
    this.moments.href = `/admin/api/moments.csv?${span}`;
    this.moments.title = `${plural(content.totals.moments, 'row', 'rows')}: one per moment the game counted (goals, shots, passes, items, hits, steals...) in ranked games, every column of game_moments with the players' names`;
  },

  build() {
    const day = (label, key) =>
      h('input', {
        type: 'date',
        'aria-label': label,
        required: true,
        onchange: (event) => {
          if (!event.target.value) return;
          this[key] = event.target.value;
          poll();
        },
      });
    const choice = (label, key, options) => {
      const group = h(
        'div',
        { class: 'segmented', role: 'group', 'aria-label': label },
        options.map(([value, name]) =>
          h(
            'button',
            {
              type: 'button',
              'aria-pressed': String(this[key] === value),
              onclick: (event) => {
                this[key] = value;
                for (const button of group.children) button.setAttribute('aria-pressed', String(button === event.currentTarget));
                poll();
              },
            },
            name,
          ),
        ),
      );
      return group;
    };
    this.fromInput = day('From', 'from');
    this.toInput = day('To', 'to');
    this.spans = h('div', { class: 'segmented', role: 'group', 'aria-label': 'Span' });
    this.download = h('a', { class: 'button action-button', download: '' }, icon('download'), 'CSV');
    this.moments = h('a', { class: 'button action-button', download: '' }, icon('download'), 'Moments');
    this.node = h(
      'section',
      { class: 'card log-tools stats-tools', 'aria-label': 'Span' },
      h('label', null, h('span', null, 'From'), this.fromInput),
      h('label', null, h('span', null, 'To'), this.toInput),
      this.spans,
      choice('Mode', 'mode', [['ranked', 'Ranked'], ['friends', 'Friends'], ['all', 'Both']]),
      choice('Periods', 'by', [['day', 'Days'], ['week', 'Weeks'], ['month', 'Months'], ['season', 'Seasons']]),
      this.download,
      this.moments,
    );
    document.getElementById('body').before(this.node);
  },
};

function periodName(period, by) {
  const first = new Date(period.first);
  if (by === 'day') return calendarDay.format(first);
  if (by === 'month') return calendarMonth.format(first);
  return calendarDay.formatRange(first, new Date(period.last));
}

/** A bar `value` of `max` long, behind a count. */
function statBar(value, max) {
  const fill = h('span', { style: { width: `${max ? (100 * value) / max : 0}%` } });
  return h('span', { class: 'stat-bar' }, h('span', { class: 'stat-track' }, fill), integer.format(value));
}

function renderStats(data) {
  const content = data.content;
  if (!content) return [unreachable(data.error)];
  statsView.load(content);
  const totals = content.totals;
  const games = totals.games;
  const span = content.from === content.to
    ? calendarDay.format(new Date(content.from))
    : calendarDay.formatRange(new Date(content.from), new Date(content.to));
  const modeName = { ranked: 'ranked', friends: 'friends', all: 'ranked and friends' }[content.mode];
  const counted = 'games that ended normally';
  const periodMax = Math.max(0, ...content.periods.map((period) => period.games));
  const teams = 2 * games;
  const played = content.played;
  const all = (key) => played.reduce((sum, mode) => sum + mode[key], 0);

  return [
    content.keeps_replays
      ? null
      : banner({ level: 'warning', title: 'The server keeps no replays', detail: 'Stats come from kept replays only: set REPLAYS to ranked or all, or no new games are counted.' }),
    content.keeps_replays && content.pending > 0
      ? banner({ level: 'pending', title: `${plural(content.pending, 'kept replay', 'kept replays')} still to read`, detail: 'The server reads them in the background, a batch every 10 minutes.' })
      : null,
    h(
      'section',
      { class: 'tiles', 'aria-label': 'Key figures' },
      tile('Games', count(games), `${span}, ${modeName} · ${integer.format(totals.cut_short)} more cut short`),
      tile(
        'With stats',
        share(games + totals.cut_short, totals.reported),
        content.mode === 'friends'
          ? `Of ${plural(totals.reported, 'game', 'games')} the reports name: older builds send none. Moments: ranked games only`
          : `Of ${plural(totals.reported, 'game', 'games')} the reports name, with ${plural(totals.moments, 'moment', 'moments')} (ranked games only): older builds send none`,
      ),
      tile('Won to 0', count(totals.shutouts), `${share(totals.shutouts, games)} of the games: the loser scored none`),
      tile(
        'Biggest win',
        totals.biggest_win ? `${totals.biggest_win.winner}–${totals.biggest_win.loser}` : '—',
        totals.biggest_win ? `${plural(totals.biggest_win.games, 'game', 'games')} ended so` : 'No game won yet',
      ),
      tile('Profiles', count(totals.profiles), 'WFC profiles that played them'),
      tile('Goals', perOne(totals.goals, games, 2), 'A game, both teams'),
      tile('Length', games ? duration(totals.seconds / games) : '—', 'A game on average, overtime included'),
    ),
    card(
      'Ranked and friends',
      'Sets begun in this span that played a game, and their games, whatever the mode shown: every game the match reports name counts, with stats or not',
      table(
        [
          { label: 'Mode', cell: (row) => ({ ranked: 'Ranked', friends: 'Friends' })[row.mode] || row.mode },
          { label: 'Sets', num: true, cell: (row) => integer.format(row.sets) },
          { label: 'Of all sets', num: true, cell: (row) => share(row.sets, all('sets')) },
          { label: 'Games', num: true, cell: (row) => integer.format(row.games) },
          { label: 'Of all games', num: true, cell: (row) => share(row.games, all('games')) },
          { label: 'Games a set', num: true, cell: (row) => perOne(row.games, row.sets) },
          { label: 'Time played', num: true, cell: (row) => (row.seconds ? duration(row.seconds) : '—') },
          { label: 'Of all time', num: true, cell: (row) => share(row.seconds, all('seconds')) },
        ],
        all('sets') ? played : [],
        'No sets begun in this span.',
      ),
    ),
    card(
      'Periods',
      `${{ day: 'Days', week: 'Weeks from Monday', month: 'Months', season: "The game's weekly seasons" }[content.by]} (UTC), newest first`,
      table(
        [
          { label: { day: 'Day', week: 'Week', month: 'Month', season: 'Season' }[content.by], cell: (period) => periodName(period, content.by) },
          { label: 'Games', cell: (period) => statBar(period.games, periodMax) },
          { label: 'Cut short', num: true, cell: (period) => integer.format(period.cut_short) },
          { label: 'Won to 0', num: true, cell: (period) => integer.format(period.shutouts) },
          { label: 'Profiles', num: true, cell: (period) => integer.format(period.profiles) },
          { label: 'Goals a game', num: true, cell: (period) => perOne(period.goals, period.games, 2) },
          { label: 'Length', num: true, cell: (period) => (period.games ? duration(period.seconds / period.games) : '—') },
        ],
        content.periods,
        'No games with stats in this span.',
      ),
    ),
    card(
      'Captains',
      `Their teams in the ${counted}: picks, results, goals and shots a game (the whole team's), and the captain's own goals and Mega Strikes`,
      table(
        [
          { label: 'Captain', cell: (row) => CAPTAIN_NAMES[row.captain] || row.captain },
          { label: 'Picks', num: true, cell: (row) => integer.format(row.teams) },
          { label: 'Pick rate', num: true, cell: (row) => share(row.teams, teams) },
          { label: 'Won', num: true, cell: (row) => h('span', { title: `${row.wins} won · ${row.draws} drawn · ${row.losses} lost` }, share(row.wins, row.teams)) },
          { label: 'Lost', num: true, cell: (row) => share(row.losses, row.teams) },
          { label: 'Won to 0', num: true, cell: (row) => h('span', { title: `${share(row.shutouts, row.teams)} of its games` }, integer.format(row.shutouts)) },
          { label: 'Lost to 0', num: true, cell: (row) => h('span', { title: `${share(row.shut_out, row.teams)} of its games: no goal scored` }, integer.format(row.shut_out)) },
          { label: 'Goals for', num: true, cell: (row) => perOne(row.goals_for, row.teams, 2) },
          { label: 'Goals against', num: true, cell: (row) => perOne(row.goals_against, row.teams, 2) },
          { label: 'Shots', num: true, cell: (row) => perOne(row.shots, row.teams) },
          { label: "Captain's goals", num: true, cell: (row) => h('span', { title: `${row.captain_goals} of the team's ${row.goals_for}` }, share(row.captain_goals, row.goals_for)) },
          { label: 'Mega Strikes', num: true, cell: (row) => h('span', { title: 'Balls in, of the balls shot' }, row.mega_strike_balls ? `${integer.format(row.mega_strike_goals)} / ${integer.format(row.mega_strike_balls)}` : '—') },
        ],
        content.captains,
        'No games with stats in this span.',
      ),
    ),
    card(
      'Sidekicks',
      `In the ${counted}: picks (twice in a team counts twice), the teams with them and how many won, and what one did a game`,
      table(
        [
          { label: 'Sidekick', cell: (row) => SIDEKICK_NAMES[row.sidekick] || row.sidekick },
          { label: 'Picks', num: true, cell: (row) => integer.format(row.picks) },
          { label: 'Teams', num: true, cell: (row) => h('span', { title: `In ${share(row.teams, teams)} of the teams` }, integer.format(row.teams)) },
          { label: 'Won', num: true, cell: (row) => share(row.wins, row.teams) },
          { label: 'Goals', num: true, cell: (row) => perOne(row.goals, row.picks, 2) },
          { label: 'Shots', num: true, cell: (row) => perOne(row.shots, row.picks) },
          { label: 'Skillshots', num: true, cell: (row) => perOne(row.skillshots, row.picks, 2) },
          { label: 'Hits', num: true, cell: (row) => perOne(row.hits, row.picks) },
          { label: 'Steals', num: true, cell: (row) => perOne(row.steals, row.picks) },
        ],
        content.sidekicks,
        'No games with stats in this span.',
      ),
    ),
    card(
      'Stadiums',
      `Where the ${counted} were played`,
      table(
        [
          { label: 'Stadium', cell: (row) => STADIUM_NAMES[row.stadium] || row.stadium },
          { label: 'Games', num: true, cell: (row) => integer.format(row.games) },
          { label: 'Share', num: true, cell: (row) => share(row.games, games) },
          { label: 'Goals a game', num: true, cell: (row) => perOne(row.goals, row.games, 2) },
          { label: 'Length', num: true, cell: (row) => duration(row.seconds / row.games) },
        ],
        content.stadiums,
        'No games with stats in this span.',
      ),
    ),
  ];
}

// --- Competitive ---------------------------------------------------------

function gameLength(seconds) {
  const minutes = Math.floor(seconds / 60);
  return seconds % 60 ? `${minutes} min ${seconds % 60} s` : `${minutes} min`;
}

function rulesSummary(rules) {
  const end = rules.limit === 'time' ? `${gameLength(rules.time)} games` : `First to ${rules.goals} goals`;
  const cheats = [
    STADIUM_CHEAT_NAMES[rules.stadium_cheat],
    PLAYER_CHEAT_NAMES[rules.player_cheat],
    POWERUP_CHEAT_NAMES[rules.powerup_cheat],
  ].filter((name, n) => [rules.stadium_cheat, rules.player_cheat, rules.powerup_cheat][n] !== 'none' && name);
  return [`${end}, best of ${rules.games}`, STADIUM_NAMES[rules.stadium] || rules.stadium, ...cheats].join(' · ');
}

function renderCompetitive(data, now) {
  if (!data.content) return [unreachable(data.error)];
  const { rule_sets: ruleSets, totals, matches, suspects } = data.content;
  const officialSet = ruleSets.find((set) => set.official);
  editor.load(data.content.choices);
  const sets = card(
    'Rule sets',
    'What a match is played by. A challenge picks one; a match keeps the rules it was made with. RANKED outside a set plays by the official one.',
    table(
      [
        { label: 'Name', cell: (set) => (set.official ? [h('strong', null, set.name), ' ', badge('good', 'Official for RANKED')] : h('strong', null, set.name)) },
        { label: 'Tweaks', class: 'wrap', cell: (set) => (set.rules.tweaks.length ? set.rules.tweaks.map((tweak) => TWEAK_NAMES[tweak] || tweak).join(', ') : h('span', { class: 'sub' }, 'none')) },
        { label: 'Rules', class: 'wrap', cell: (set) => rulesSummary(set.rules) },
        { label: '', class: 'actions', cell: (set) => h('button', { class: 'button', type: 'button', onclick: () => editor.edit(set) }, 'Edit') },
      ],
      ruleSets,
      'No rule sets yet: add one below.',
    ),
  );
  const played = card(
    'Matches',
    'The latest sets between players who signed in.',
    table(
      [
        { label: 'Made', cell: (match) => ago(match.created_at, now) },
        // A co-op set's two players are on one side, against the CPU.
        { label: 'Challenger', cell: (match) => (match.coop ? `${match.challenger} & ${match.challenged}` : match.challenger) },
        { label: 'Challenged', cell: (match) => (match.coop ? h('span', { class: 'sub' }, `co-op vs CPU (${match.coop})`) : match.challenged) },
        { label: 'Rules', cell: (match) => match.rule_set },
        {
          label: 'State',
          cell: (match) => {
            const [text, tone] = MATCH_STATES[match.state] || [match.state, null];
            return badge(tone, text);
          },
        },
        {
          label: 'Winner',
          cell: (match) => {
            if (match.coop_result) return COOP_RESULTS[match.coop_result](match);
            if (match.forfeited_by) return [match.winner || '–', h('span', { class: 'sub' }, `forfeit by ${match.forfeited_by}`)];
            return match.winner || (match.state === 'finished' ? 'Draw' : h('span', { class: 'sub' }, '–'));
          },
        },
      ],
      matches,
      'No matches yet.',
    ),
  );
  // Marks, hints to look at and nothing more: broken off behind 3 times or
  // more, at least twice as often as ahead, by disconnects or by desyncs;
  // disputed matches against 3 opponents or more.
  const mostlyBehind = (behind, ahead) => behind >= 3 && behind >= 2 * ahead;
  const marks = (player) => [
    mostlyBehind(player.behind, player.ahead) && badge('warning', 'Disconnects behind'),
    mostlyBehind(player.desyncs_behind, player.desyncs_ahead) && badge('warning', 'Desyncs behind'),
    player.disputed_opponents >= 3 && badge('warning', 'Disputes many'),
  ].filter(Boolean).flatMap((mark) => [' ', mark]);
  const ofThem = (total, parts) => (total ? [count(total), h('span', { class: 'sub' }, parts)] : count(total));
  const suspected = card(
    'RANKED suspects',
    'Each player\'s last 20 RANKED matches that count for nothing: broken off by a disconnect or a desync, which decide nothing, or disputed, the two games reporting other scores. A player losing can do all three: cut the connection, change their game so it desyncs, or report another score. For a break, how they stood then: the broken game\'s score, then the series when it was level, where both games reported the same scores (a break they disagree on counts as disputed). Bad luck breaks off matches won and lost alike, against few opponents; escaping losses breaks off mostly lost ones, and a liar disputes matches against many (each of their opponents shows one dispute with them). Who left WFC first is a hint only: a game blocked from its opponent stays logged in. Nothing is penalised.',
    table(
      [
        { label: 'Player', cell: (player) => [h('strong', null, player.name), ...marks(player)] },
        { label: 'RANKED', num: true, cell: (player) => count(player.ranked) },
        { label: 'Disconnects', num: true, cell: (player) => ofThem(player.broken, `${player.behind} behind · ${player.level} level · ${player.ahead} ahead`) },
        { label: 'Left WFC first', num: true, cell: (player) => count(player.left_first) },
        { label: 'Opponents behind', num: true, cell: (player) => count(player.opponents) },
        { label: 'Desyncs', num: true, cell: (player) => ofThem(player.desyncs, `${player.desyncs_behind} behind · ${player.desyncs_ahead} ahead`) },
        { label: 'Disputed', num: true, cell: (player) => ofThem(player.disputed, `${player.disputed_opponents} opponents`) },
        { label: 'Last', cell: (player) => (player.last_at ? ago(player.last_at, now) : '–') },
      ],
      suspects || [],
      'No RANKED match lately counts for nothing.',
    ),
  );
  return [
    h(
      'div',
      { class: 'tiles' },
      tile('Players', count(totals.players), `${count(totals.discord)} with Discord · ${count(totals.mii)} by Mii · ${count(totals.test)} test`),
      tile('Matches', count(totals.matches), `${count(totals.finished)} finished`),
      tile('Rule sets', count(ruleSets.length), officialSet ? `RANKED plays by ${officialSet.name}` : 'RANKED plays by the game\'s own rules'),
    ),
    sets,
    suspected,
    played,
  ];
}

/** The rule set editor. It stays out of the polled page, so typing survives
 * each refresh. */
const editor = {
  node: null,
  choices: null,
  editing: null, // The rule set's id, or null for a new one.

  load(choices) {
    if (this.choices) return;
    this.choices = choices;
    this.render(null);
  },

  edit(set) {
    this.render(set);
    this.node.scrollIntoView({ behavior: 'smooth', block: 'start' });
  },

  field(label, control) {
    return h('label', { class: 'editor-field' }, h('span', null, label), control);
  },

  select(id, values, names, selected) {
    return h(
      'select',
      { id },
      values.map((value) => h('option', { value, selected: String(value) === String(selected) }, names ? names[value] || value : String(value))),
    );
  },

  render(set) {
    const rules = set
      ? set.rules
      : { tweaks: ['fair_ball_contests'], skill: 'rookie', limit: 'time', time: 180, goals: 5, games: 3, stadium: 'random' };
    const cheat = (name) => rules[name] || 'none';
    // The CPU's skill: no effect between two games, kept as it was.
    this.skill = rules.skill || 'rookie';
    this.editing = set ? set.id : null;
    const choices = this.choices;
    const body = h(
      'form',
      { class: 'editor', onsubmit: (event) => { event.preventDefault(); this.save(); } },
      this.field('Name', h('input', { id: 'rule-name', value: set ? set.name : '', maxlength: '48', required: true })),
      h(
        'label',
        { class: 'editor-check' },
        h('input', { type: 'checkbox', id: 'rule-official', checked: Boolean(set && set.official) }),
        'Official for RANKED: RANKED outside a set plays by these rules, in every Recharged game that knows them (another official rule set no longer is)',
      ),
      h(
        'fieldset',
        { class: 'editor-field' },
        h('legend', null, 'Gameplay tweaks for both teams'),
        choices.tweaks.map((tweak) =>
          h('label', { class: 'editor-check' }, h('input', { type: 'checkbox', name: 'tweak', value: tweak, checked: rules.tweaks.includes(tweak) }), TWEAK_NAMES[tweak] || tweak),
        ),
      ),
      h(
        'div',
        { class: 'editor-row' },
        this.field('A game ends', this.select('rule-limit', ['time', 'goals'], { time: 'On time', goals: 'On goals' }, rules.limit)),
        this.field('Seconds', h('input', { id: 'rule-time', type: 'number', min: '60', max: '900', step: '30', value: rules.time })),
        this.field('Goals', h('input', { id: 'rule-goals', type: 'number', min: '1', max: '10', value: rules.goals })),
      ),
      h(
        'div',
        { class: 'editor-row' },
        this.field('Games in the series', this.select('rule-games', choices.series, null, rules.games)),
        this.field('Stadium', this.select('rule-stadium', ['random', ...choices.stadiums], STADIUM_NAMES, rules.stadium)),
      ),
      h(
        'div',
        { class: 'editor-row' },
        this.field('Stadium cheat', this.select('rule-stadium-cheat', choices.stadium_cheats, STADIUM_CHEAT_NAMES, cheat('stadium_cheat'))),
        this.field('Player cheat', this.select('rule-player-cheat', choices.player_cheats, PLAYER_CHEAT_NAMES, cheat('player_cheat'))),
        this.field('Power-up cheat', this.select('rule-powerup-cheat', choices.powerup_cheats, POWERUP_CHEAT_NAMES, cheat('powerup_cheat'))),
      ),
      h(
        'div',
        { class: 'editor-actions' },
        h('button', { class: 'button primary', type: 'submit' }, set ? 'Save changes' : 'Add rule set'),
        set && h('button', { class: 'button', type: 'button', onclick: () => this.render(null) }, 'New rule set'),
        set && h('button', { class: 'button danger', type: 'button', onclick: () => this.remove() }, 'Delete'),
        h('span', { class: 'editor-status', id: 'rule-status', role: 'status' }),
      ),
    );
    const node = h('section', { class: 'card' }, h('header', { class: 'card-head' }, h('h2', null, set ? `Edit ${set.name}` : 'New rule set'), h('p', null, 'Both games apply these rules; the server pairs two games only once both confirmed them.')), body);
    // Above the polled page (the rule sets and the many matches under it).
    if (this.node) this.node.replaceWith(node);
    else document.getElementById('body').before(node);
    this.node = node;
  },

  status(text, tone) {
    setStatus(document.getElementById('rule-status'), text, tone);
  },

  async save() {
    const value = (id) => document.getElementById(id).value;
    const form = {
      name: value('rule-name'),
      official: document.getElementById('rule-official').checked,
      rules: {
        tweaks: [...this.node.querySelectorAll('input[name=tweak]:checked')].map((box) => box.value),
        skill: this.skill,
        limit: value('rule-limit'),
        time: Number(value('rule-time')),
        goals: Number(value('rule-goals')),
        games: Number(value('rule-games')),
        stadium: value('rule-stadium'),
        stadium_cheat: value('rule-stadium-cheat'),
        player_cheat: value('rule-player-cheat'),
        powerup_cheat: value('rule-powerup-cheat'),
      },
    };
    try {
      const path = this.editing ? `/admin/api/rules/${this.editing}` : '/admin/api/rules';
      const saved = await send(this.editing ? 'PUT' : 'POST', path, form);
      this.render(saved);
      this.status('Saved', 'good');
      poll();
    } catch (error) {
      this.status(error.message, 'critical');
    }
  },

  async remove() {
    if (!window.confirm('Delete this rule set? Matches made with it keep their rules.')) return;
    try {
      await send('DELETE', `/admin/api/rules/${this.editing}`);
      this.render(null);
      this.status('Deleted', 'good');
      poll();
    } catch (error) {
      this.status(error.message, 'critical');
    }
  },
};

// --- Tournaments ---------------------------------------------------------

const TOURNAMENT_STATES = {
  registration: ['Open for entries', 'accent'],
  running: ['Running', 'warning'],
  finished: ['Finished', 'good'],
  cancelled: ['Called off', null],
};

const SET_STATES = {
  pending: ['Waiting for players', null],
  ready: ['To play', 'accent'],
  playing: ['Playing', 'warning'],
  finished: ['Finished', 'good'],
  disputed: ['Disputed', 'serious'],
  void: ['Not played', null],
};

const FORMAT_NAMES = {
  single: 'Single elimination',
  double: 'Double elimination',
  single_ash: 'Single elimination + ash bracket',
};

/** An editor's status line says `text`, in `tone`. */
function setStatus(status, text, tone) {
  status.textContent = text;
  status.dataset.tone = tone || '';
}

/** A tournament's action, then the page again (`after`, if given: the tab
 * it goes to); errors in its status line. */
function tournamentAction(id, method, path, body, confirmText, after) {
  return statusAction(`tournament-status-${id}`, method, path, body, confirmText, after);
}

/** An action, then the page again (`after`, if given, instead); errors in
 * the status line `statusId`. */
async function statusAction(statusId, method, path, body, confirmText, after) {
  if (confirmText && !window.confirm(confirmText)) return;
  const status = document.getElementById(statusId);
  try {
    await send(method, path, body);
    if (status) setStatus(status, '');
    if (after) after();
    else poll();
  } catch (error) {
    if (status) setStatus(status, error.message, 'critical');
  }
}

/** A menu of actions behind one button (a tournament's Call off, Hide and
 * Delete…). Polls redraw the page beneath it, so the open menu is kept by its
 * `key`, and the button or item that had the focus gets it back. `items`:
 * `{ label, note, tone, disabled, action }`, or null for a line between. */
const actionMenus = {
  open: null, // The key of the open menu.

  build(key, label, items) {
    const had = document.activeElement?.dataset?.menu === key ? document.activeElement.dataset.menuItem : null;
    const listId = `menu-${key}`;
    const button = h(
      'button',
      {
        class: 'menu-button',
        type: 'button',
        title: label,
        'aria-label': label,
        'aria-haspopup': 'menu',
        'aria-controls': listId,
        'aria-expanded': String(this.open === key),
        'data-menu': key,
        'data-menu-item': 'button',
        onclick: () => (list.hidden ? this.show(key, button, list) : this.close(button)),
        onkeydown: (event) => {
          if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
          event.preventDefault();
          this.show(key, button, list, event.key === 'ArrowUp' ? -1 : 0);
        },
      },
      icon('more'),
    );
    const entries = items.filter((item) => item !== false && item !== undefined);
    const list = h(
      'div',
      {
        class: 'menu-list',
        id: listId,
        role: 'menu',
        'aria-label': label,
        hidden: this.open !== key,
        onkeydown: (event) => this.navigate(event, button, list),
        onfocusout: (event) => {
          // Tabbed out of it: it closes. (A redraw removes it: that is no leaving.)
          if (list.isConnected && !list.hidden && !list.parentNode.contains(event.relatedTarget)) this.close(null);
        },
      },
      entries.map((item, index) =>
        item === null
          ? h('div', { class: 'menu-separator', role: 'separator' })
          : h(
              'button',
              {
                class: item.tone ? `menu-item ${item.tone}` : 'menu-item',
                type: 'button',
                role: 'menuitem',
                tabindex: '-1',
                disabled: item.disabled,
                'data-menu': key,
                'data-menu-item': String(index),
                onclick: () => {
                  this.close(button);
                  item.action();
                },
              },
              h('span', null, item.label),
              item.note && h('small', null, item.note),
            ),
      ),
    );
    if (had != null) {
      // After the redraw puts it in the page.
      const again = had === 'button' ? button : list.querySelector(`[data-menu-item="${had}"]`);
      if (again) queueMicrotask(() => again.focus());
    }
    return h('div', { class: 'menu' }, button, list);
  },

  /** The menu's items that can be chosen. */
  items(list) {
    return [...list.querySelectorAll('.menu-item:not(:disabled)')];
  },

  show(key, button, list, at = 0) {
    this.close(null);
    this.open = key;
    list.hidden = false;
    button.setAttribute('aria-expanded', 'true');
    this.items(list).at(at)?.focus();
  },

  /** Closes the open menu; the focus goes back to `button`, if given. */
  close(button) {
    this.open = null;
    for (const list of document.querySelectorAll('.menu-list:not([hidden])')) {
      list.hidden = true;
      list.parentNode.querySelector('.menu-button')?.setAttribute('aria-expanded', 'false');
    }
    button?.focus();
  },

  navigate(event, button, list) {
    const items = this.items(list);
    const at = items.indexOf(document.activeElement);
    const to = {
      ArrowDown: (at + 1) % items.length,
      ArrowUp: (at - 1 + items.length) % items.length,
      Home: 0,
      End: items.length - 1,
    }[event.key];
    if (event.key === 'Escape') {
      event.preventDefault();
      this.close(button);
    } else if (to !== undefined && items.length) {
      event.preventDefault();
      items[to].focus();
    }
  },
};

// A click anywhere but in the open menu closes it.
document.addEventListener('pointerdown', (event) => {
  if (actionMenus.open && !event.target.closest?.('.menu')) actionMenus.close(null);
});

/** Where a tournament is (docs/tournaments.md, "Drafts, hiding and the
 * archive"): `draft` (taking entries, not in the game), `open` (taking entries
 * in the game), `running`, `ended` (finished or called off), `archived`. */
function tournamentStage(tournament) {
  if (tournament.archived_at != null) return 'archived';
  if (tournament.state === 'running') return 'running';
  if (tournament.state === 'registration') return tournament.hidden_at != null ? 'draft' : 'open';
  return 'ended';
}

/** Its state as badges: a draft is one still taking entries that the game
 * doesn't show; one that is over may be hidden, or archived. */
function tournamentBadges(tournament) {
  const stage = tournamentStage(tournament);
  const [text, tone] = tournament.state === 'registration' && tournament.hidden_at != null
    ? ['Draft', null]
    : TOURNAMENT_STATES[tournament.state] || [tournament.state, null];
  const extra = stage === 'archived' ? 'Archived' : stage === 'ended' && tournament.hidden_at != null ? 'Not in the game' : null;
  return [badge(tone, text), extra && [' ', badge(null, extra)]];
}

/** A tournament's menu, by where it is: a draft is edited, archived or
 * deleted; one open for entries edited, unpublished or called off; one
 * running called off; one over hidden or shown, or archived; one archived
 * brought back. Delete… is always there. */
function tournamentMenu(tournament) {
  const base = `/admin/api/tournaments/${tournament.id}`;
  const stage = tournamentStage(tournament);
  const act = (path, body, confirmText, after) => tournamentAction(tournament.id, 'POST', `${base}/${path}`, body, confirmText, after);
  const entrants = Array.isArray(tournament.entrants) ? tournament.entrants.length : tournament.entrants;
  const edit = ['draft', 'open'].includes(stage) && {
    label: 'Edit…',
    note: 'Its settings, until it starts',
    action: () => tournamentSettings.open(tournament),
  };
  const archive = ['draft', 'ended'].includes(stage) && {
    label: 'Archive',
    note: 'Kept as a record, off these tabs',
    action: () => act('archive', { archived: true }),
  };
  const items = {
    draft: [edit, archive],
    open: [
      edit,
      {
        label: 'Unpublish',
        note: 'Back to the drafts: off the game',
        action: () =>
          act(
            'hide',
            { hidden: true },
            entrants ? `Unpublish ${tournament.name}? The game no longer shows it; its ${plural(entrants, 'entrant stays', 'entrants stay')} in.` : null,
            () => tournamentTabs.go('drafts'),
          ),
      },
      {
        label: 'Call off…',
        note: 'Entries close',
        tone: 'danger',
        action: () => act('cancel', null, `Call ${tournament.name} off? Entries close.`),
      },
    ],
    running: [
      {
        label: 'Call off…',
        note: 'Its open matches end',
        tone: 'danger',
        action: () => act('cancel', null, `Call ${tournament.name} off? Its open matches end.`),
      },
    ],
    ended: [
      tournament.hidden_at != null
        ? { label: 'Show in the game again', note: 'The game lists the last 10 that ended', action: () => act('hide', { hidden: false }) }
        : { label: 'Hide from the game', note: 'Off its list and pages; kept here', action: () => act('hide', { hidden: true }) },
      archive,
    ],
    archived: [
      {
        label: 'Unarchive',
        note: tournament.state === 'registration' ? 'Back to the drafts' : 'Back to Ended, still hidden',
        action: () => act('archive', { archived: false }, null, () => tournamentTabs.go(tournament.state === 'registration' ? 'drafts' : 'ended')),
      },
    ],
  }[stage];
  return actionMenus.build(`tournament-${tournament.id}`, `More for ${tournament.name}`, [
    ...items,
    null,
    {
      label: 'Delete…',
      note: 'With its sets, matches and replays',
      tone: 'danger',
      action: () => tournamentDeletion.ask(tournament),
    },
  ]);
}

/** Deleting a tournament with everything of it (docs/tournaments.md,
 * "Deleting a tournament"), in two asks: Delete… arms it on the server, which
 * says what goes, then the dialog sends back its token with the phrase typed
 * out. The dialog stays out of the polled page, so typing survives each
 * refresh; once done it says what went, as the card is gone. */
const tournamentDeletion = {
  dialog: null,

  async ask(tournament) {
    const status = document.getElementById(`tournament-status-${tournament.id}`);
    try {
      const asked = await send('POST', `/admin/api/tournaments/${tournament.id}/delete`);
      if (status) setStatus(status, '');
      this.open(tournament, asked);
    } catch (error) {
      if (status) setStatus(status, error.message, 'critical');
    }
  },

  show(...children) {
    if (!this.dialog) {
      this.dialog = h('dialog', { class: 'confirm', 'aria-labelledby': 'tournament-delete-title' });
      document.body.append(this.dialog);
    }
    this.dialog.replaceChildren(h('form', { method: 'dialog' }, ...children));
    if (!this.dialog.open) this.dialog.showModal();
  },

  open(tournament, asked) {
    const { phrase, expires_at: expiresAt, impact, token } = asked;
    const input = h('input', { type: 'text', autocomplete: 'off', autocapitalize: 'off', spellcheck: 'false' });
    const confirm = h('button', { class: 'button destroy', type: 'submit', disabled: true }, 'Delete tournament');
    const status = h('span', { class: 'editor-status', role: 'status' });
    input.addEventListener('input', () => {
      confirm.disabled = input.value.trim() !== phrase;
    });
    confirm.addEventListener('click', async (event) => {
      event.preventDefault();
      confirm.disabled = true;
      try {
        const deleted = await send('POST', `/admin/api/tournaments/${tournament.id}/delete/confirm`, { token, phrase: input.value.trim() });
        this.done(deleted);
      } catch (error) {
        setStatus(status, `${error.message}`, 'critical');
      }
      poll();
    });
    const format = FORMAT_NAMES[tournament.format] || tournament.format;
    const waiting = impact.invites ? [' and ', plural(impact.invites, 'Discord account', 'Discord accounts'), ' still waiting for a first sign-in'] : null;
    const kept = impact.replays ? [' (', plural(impact.replays, 'replay file', 'replay files'), ')'] : null;
    this.show(
      h('h2', { id: 'tournament-delete-title' }, `Delete ${impact.name}?`),
      h('p', null, 'It goes with everything of it, as if it had never been made:'),
      h('ul', null,
        h('li', null, `its settings: ${format}, ${tournament.rule_set}, best of ${tournament.best_of} (semifinals ${tournament.semifinals_best_of}, finals ${tournament.finals_best_of}), its schedule`),
        h('li', null, plural(impact.entrants, 'entrant', 'entrants'), waiting),
        impact.sets ? h('li', null, plural(impact.sets, 'set', 'sets'), ' of its bracket, with their results and recordings') : null,
        impact.matches ? h('li', null, plural(impact.matches, 'match', 'matches'), ' its players were paired for, with what their games reported', impact.open ? ` (${integer.format(impact.open)} still open: their launchers stop waiting)` : null) : null,
        impact.online_matches ? h('li', null, plural(impact.online_matches, 'online match', 'online matches'), ' played as its games, with their replays', kept, ' and stats: gone from the Matches page and the players’ records') : null,
      ),
      h('p', null, 'The players stay, and so do the games they played outside it.'),
      impact.state === 'running' ? warningNote('It is running: ', 'it vanishes for its players at once.') : null,
      warningNote('This cannot be undone.'),
      h('label', { class: 'editor-field' }, h('span', null, 'Type ', h('code', null, phrase), ' to confirm'), input),
      h('p', { class: 'confirm-expires' }, `This confirmation expires at ${clock.format(new Date(expiresAt))}.`),
      h('div', { class: 'editor-actions' }, status, h('button', { class: 'button', type: 'button', onclick: () => this.dialog.close() }, 'Cancel'), confirm),
    );
    input.focus();
  },

  /** What went, in the dialog: the card is gone with the tournament. */
  done(deleted) {
    const went = [
      plural(deleted.entrants, 'entrant', 'entrants'),
      plural(deleted.sets, 'set', 'sets'),
      plural(deleted.matches, 'match', 'matches'),
      plural(deleted.online_matches, 'online match', 'online matches'),
    ].join(', ');
    this.show(
      h('h2', { id: 'tournament-delete-title' }, `${deleted.name} is deleted`),
      h('p', null, `It went with ${went}${deleted.replays ? ` and ${plural(deleted.replays, 'replay file', 'replay files')}` : ''}.`),
      h('div', { class: 'editor-actions' }, h('button', { class: 'button primary', type: 'submit' }, 'Close')),
    );
  },
};

// The seeds an admin gives the entrants of a tournament in registration, by
// tournament id: its players' ids, best seed first. Kept across polls until
// the page is left.
const seedOrders = new Map();

/** The players of a tournament in registration in the seed order its admin
 * gives them: the order kept (without those gone since), then those who
 * joined since, in the order they joined. */
function seedOrder(tournament) {
  const players = tournament.entrants.filter((entrant) => entrant.player_id != null).map((entrant) => entrant.player_id);
  const kept = (seedOrders.get(tournament.id) || []).filter((id) => players.includes(id));
  const order = [...kept, ...players.filter((id) => !kept.includes(id))];
  seedOrders.set(tournament.id, order);
  return order;
}

/** Moves a player `by` seeds (-1 up, 1 down), then the page again. */
function moveSeed(tournament, playerId, by) {
  const order = seedOrder(tournament);
  const from = order.indexOf(playerId);
  const to = from + by;
  if (from < 0 || to < 0 || to >= order.length) return;
  [order[from], order[to]] = [order[to], order[from]];
  if (lastData) render(lastData);
}

function renderTournament(tournament) {
  const base = `/admin/api/tournaments/${tournament.id}`;
  const stage = tournamentStage(tournament);
  const running = stage === 'running';
  // In registration the entrants are in the seeds the admin gives them, which
  // Start in this order sends; once started, in the seeds they got. One
  // archived is a record: nothing on it changes.
  const registration = ['draft', 'open'].includes(stage);
  const order = registration ? seedOrder(tournament) : [];
  // The server lists them in the order they joined until it seeds them.
  const joined = tournament.entrants.filter((entrant) => entrant.player_id != null).map((entrant) => entrant.player_id);
  const planned = (entrant) => order.indexOf(entrant.player_id);
  const rows = registration
    ? [...tournament.entrants].sort((a, b) => (planned(a) < 0) - (planned(b) < 0) || planned(a) - planned(b))
    : tournament.entrants;
  const moveButton = (entrant, by) =>
    h(
      'button',
      {
        class: 'button seed-move',
        type: 'button',
        title: by < 0 ? 'A better seed' : 'A worse seed',
        'aria-label': `${entrant.name}: ${by < 0 ? 'a better seed' : 'a worse seed'}`,
        disabled: by < 0 ? planned(entrant) === 0 : planned(entrant) === order.length - 1,
        onclick: () => moveSeed(tournament, entrant.player_id, by),
      },
      by < 0 ? '↑' : '↓',
    );
  const entrants = table(
    [
      {
        label: 'Seed',
        num: true,
        cell: (entrant) => {
          const seed = registration ? planned(entrant) : entrant.seed;
          return seed == null || seed < 0 ? '–' : integer.format(seed + 1);
        },
      },
      {
        label: 'Player',
        cell: (entrant) =>
          entrant.player_id == null
            ? h('span', { class: 'sub' }, 'deleted player')
            : [h('strong', null, entrant.name), entrant.dropped && h('span', { class: 'sub' }, ' left')],
      },
      { label: 'Place', num: true, cell: (entrant) => (entrant.place ? integer.format(entrant.place) : '–') },
      {
        label: '',
        class: 'actions',
        cell: (entrant) =>
          (registration || running) &&
          !entrant.dropped &&
          entrant.player_id != null && [
            registration && moveButton(entrant, -1),
            registration && moveButton(entrant, 1),
            h(
              'button',
              {
                class: 'button',
                type: 'button',
                onclick: () =>
                  tournamentAction(
                    tournament.id,
                    'POST',
                    `${base}/entrants/${entrant.player_id}/drop`,
                    null,
                    running ? `Disqualify ${entrant.name}? They lose their open sets.` : `Take ${entrant.name} out?`,
                  ),
              },
              running ? 'Disqualify' : 'Remove',
            ),
          ],
      },
    ],
    rows,
    'Nobody has joined yet.',
  );
  // Discord accounts entered here whose players haven't signed in yet: they
  // join the first time they do, and don't play if they haven't by the start.
  const invites =
    registration &&
    tournament.invites.length > 0 &&
    h(
      'div',
      { class: 'tournament-invites' },
      h('h3', null, `Waiting for their first sign-in (${integer.format(tournament.invites.length)})`),
      table(
        [
          { label: 'Name', cell: (invite) => h('strong', null, invite.name) },
          { label: 'Discord id', cell: (invite) => h('span', { class: 'sub' }, invite.discord_id) },
          {
            label: '',
            class: 'actions',
            cell: (invite) =>
              h(
                'button',
                {
                  class: 'button',
                  type: 'button',
                  onclick: () => tournamentAction(tournament.id, 'DELETE', `${base}/invites/${invite.discord_id}`, null, `Take ${invite.name} out?`),
                },
                'Remove',
              ),
          },
        ],
        tournament.invites,
        '',
      ),
    );
  const sets = tournament.sets.length ? renderBracket(tournament) : null;
  const waitingNote = tournament.invites.length
    ? ` ${plural(tournament.invites.length, 'player', 'players')} still waiting for their first sign-in won't play.`
    : '';
  // A draft is published first (the game then shows it), and started after.
  const start = (seeding, kind, how, label) =>
    stage === 'open' &&
    h('button', { class: kind, type: 'button', disabled: tournament.entrants.length < 2, onclick: () => tournamentAction(tournament.id, 'POST', `${base}/start`, { seeding }, `Start it with the entrants seeded ${how}? Entries close.${waitingNote}`) }, label);
  const tools = [
    stage === 'draft' &&
      h(
        'button',
        {
          class: 'button primary',
          type: 'button',
          title: 'The game shows it: players join from there',
          onclick: () => tournamentAction(tournament.id, 'POST', `${base}/hide`, { hidden: false }, null, () => tournamentTabs.go('live')),
        },
        'Publish',
      ),
    registration && h('button', { class: 'button', type: 'button', onclick: () => tournamentEntry.open(tournament) }, 'Add players'),
    start('joined', 'button primary', 'in the order they joined', 'Start'),
    start('shuffled', 'button', 'at random', 'Start shuffled'),
    start(order, 'button', 'in the order shown', 'Start in this order'),
    registration &&
      order.some((id, index) => id !== joined[index]) &&
      h(
        'button',
        {
          class: 'button',
          type: 'button',
          onclick: () => {
            seedOrders.delete(tournament.id);
            if (lastData) render(lastData);
          },
        },
        'Order they joined',
      ),
    h('span', { class: 'editor-status', id: `tournament-status-${tournament.id}`, role: 'status' }),
  ];
  const format = FORMAT_NAMES[tournament.format] || tournament.format;
  const waiting = registration && tournament.invites.length ? ` (${integer.format(tournament.invites.length)} waiting)` : '';
  const limit = tournament.max_entrants ? ` of ${integer.format(tournament.max_entrants)}` : '';
  // Its schedule while it matters: when entries close, when games begin.
  const past = (seconds) => seconds * 1000 <= Date.now();
  const closes = registration && tournament.registration_ends_at;
  const starts = (registration || running) && tournament.starts_at && !past(tournament.starts_at);
  const schedule = [
    closes && ` · Entries ${past(closes) ? 'closed' : 'close'} ${timeAt(closes)}`,
    starts && ` · Games from ${timeAt(tournament.starts_at)}`,
  ].filter(Boolean).join('');
  const node = card(
    [tournament.name, ' ', tournamentBadges(tournament)],
    `${format} · ${tournament.rule_set}, best of ${tournament.best_of} (semifinals ${tournament.semifinals_best_of}, finals ${tournament.finals_best_of}) · ${integer.format(tournament.entrants.length)}${limit} entrants${waiting}${schedule}`,
    [entrants, invites],
    tools,
  );
  // Edit…, Publish, Call off, Hide, Archive and Delete… in its menu, at the
  // head's end.
  const head = node.querySelector('.card-head');
  head.classList.add('has-menu');
  head.append(tournamentMenu(tournament));
  // The bracket first, the entrants under it.
  if (sets) node.querySelector('.table-wrap').before(sets);
  return node;
}

/** The archive: a line each, the last archived first, with its winner and
 * its menu (Unarchive, Delete…). Its name opens its full card above the
 * list (`opened`, as the server sends it), and closes it again. */
function renderArchive(archived, opened) {
  if (!archived.length) return [h('p', { class: 'empty' }, 'Nothing archived: a draft, or one that is over, goes here from its menu.')];
  const lines = h(
    'section',
    { class: 'card' },
    h(
      'header',
      { class: 'card-head' },
      h('h2', null, `Archive (${integer.format(archived.length)})`),
      h('p', null, 'Kept as records, hidden from the game. Their sets, recordings and stats stay.'),
    ),
    h(
      'ul',
      { class: 'archive-list' },
      archived.map((tournament) => {
        const open = opened.some((shown) => shown.id === tournament.id);
        const facts = [
          FORMAT_NAMES[tournament.format] || tournament.format,
          plural(tournament.entrants, 'entrant', 'entrants'),
          tournament.winner && `won by ${tournament.winner}`,
          tournament.ended_at ? `ended ${timeAt(tournament.ended_at)}` : `made ${timeAt(tournament.created_at)}`,
          `archived ${timeAt(tournament.archived_at)}`,
        ];
        return h(
          'li',
          { class: open ? 'open' : null },
          h(
            'div',
            { class: 'archive-line' },
            h(
              'div',
              null,
              h(
                'button',
                {
                  class: 'archive-open',
                  type: 'button',
                  'aria-expanded': String(open),
                  title: open ? 'Close its card' : 'Open its card',
                  onclick: () => tournamentTabs.openArchived(open ? null : tournament.id),
                },
                tournament.name,
              ),
              ' ',
              tournamentBadges(tournament)[0],
            ),
            h('span', { class: 'sub' }, facts.filter(Boolean).join(' · ')),
          ),
          // The open one's card has its status line and menu.
          !open && h('span', { class: 'editor-status', id: `tournament-status-${tournament.id}`, role: 'status' }),
          !open && tournamentMenu(tournament),
        );
      }),
    ),
  );
  return [...opened.map(renderTournament), lines];
}

// The bracket, laid out as the game's (mscharged-competitive's
// src/ui/rui_bracket.cpp): the rounds in columns, the winners' bracket (the
// grand final and its reset after it) above the losers' or the ash
// bracket's, each set level with the middle of the sets its winners come
// from, so no lines cross. Design pixels:
const BRACKET = { width: 220, height: 56, columnGap: 40, rowGap: 12, head: 56, sectionGap: 28 };

/** A set's column caption, as the game says it: "Winners Round 2",
 * "Losers Final", "Grand Final", "Ash Final". */
function roundText(tournament, set, last) {
  const single = tournament.format !== 'double';
  if (set.side === 'grand_final') return 'Grand Final';
  if (set.side === 'grand_final_reset') return 'Grand Final Reset';
  const final = set.round === last[set.side];
  if (set.side === 'ash') return final ? 'Ash Final' : `Ash Round ${set.round}`;
  if (set.side === 'losers') return final ? 'Losers Final' : `Losers Round ${set.round}`;
  if (single) return final ? 'Final' : `Round ${set.round}`;
  return final ? 'Winners Final' : `Winners Round ${set.round}`;
}

/** Where each set's card goes: `{cells: [{set, x, y}], columns: [{x, y,
 * caption}], sections: [{y, title}], width, height}`. */
function layOutBracket(tournament) {
  const last = {};
  for (const set of tournament.sets) last[set.side] = Math.max(last[set.side] || 0, set.round);
  const winners = last.winners || 0;
  // Its column's number: the winners' rounds up, the losers' (or the ash
  // bracket's) negative; a grand final's reset only when it is played.
  const shown = tournament.sets
    .filter((set) => !(set.side === 'grand_final_reset' && set.state === 'void'))
    .map((set) => ({
      set,
      round:
        set.side === 'losers' || set.side === 'ash' ? -set.round : set.side === 'grand_final' ? winners + 1 : set.side === 'grand_final_reset' ? winners + 2 : set.round,
      caption: roundText(tournament, set, last),
      // The sets whose winners come here: the lines.
      feeders: (set.from || []).filter((from) => from && from.winner != null).map((from) => from.winner),
    }));
  const out = { cells: [], columns: [], sections: [], width: 0, height: 0 };
  const step = BRACKET.width + BRACKET.columnGap;
  let top = 0;
  for (const losers of [false, true]) {
    const section = shown.filter((item) => item.round < 0 === losers);
    if (!section.length) continue;
    if (out.sections.length) top += BRACKET.sectionGap;
    out.sections.push({ y: top, title: losers ? (tournament.format === 'single_ash' ? 'Ash bracket' : 'Losers bracket') : tournament.format === 'double' ? 'Winners bracket' : 'Bracket' });
    const rounds = [...new Set(section.map((item) => Math.abs(item.round)))].sort((a, b) => a - b);
    const columnOf = (item) => rounds.indexOf(Math.abs(item.round));
    const byId = new Map(section.map((item) => [item.set.id, item]));
    const feeders = (item) => item.feeders.filter((id) => byId.has(id) && id !== item.set.id).map((id) => byId.get(id));
    const fed = new Set(section.flatMap((item) => feeders(item)));
    // A tree from each last set back: the last rounds first, then in order.
    const roots = section.filter((item) => !fed.has(item)).sort((a, b) => columnOf(b) - columnOf(a));
    const ys = new Map();
    const floors = new Map(); // A column's next free height.
    const visiting = new Set();
    let cursor = top + BRACKET.head;
    const place = (item, y) => {
      const column = columnOf(item);
      const at = Math.max(y, floors.get(column) ?? -Infinity);
      ys.set(item, at);
      floors.set(column, at + BRACKET.height + BRACKET.rowGap);
      cursor = Math.max(cursor, at + BRACKET.height + BRACKET.rowGap);
    };
    const layOut = (item) => {
      if (ys.has(item) || visiting.has(item)) return;
      visiting.add(item);
      const from = feeders(item);
      from.forEach(layOut);
      const placed = from.filter((other) => ys.has(other));
      place(item, placed.length ? placed.reduce((sum, other) => sum + ys.get(other), 0) / placed.length : cursor);
    };
    roots.forEach(layOut);
    section.forEach(layOut);
    const captioned = new Set();
    let bottom = top + BRACKET.head;
    for (const item of section) {
      const column = columnOf(item);
      const x = column * step;
      out.cells.push({ ...item, losers, x, y: ys.get(item) });
      bottom = Math.max(bottom, ys.get(item) + BRACKET.height);
      if (!captioned.has(column)) {
        captioned.add(column);
        out.columns.push({ x, y: top + 30, caption: item.caption, games: item.set.games });
      }
    }
    out.width = Math.max(out.width, rounds.length * step - BRACKET.columnGap);
    top = bottom;
  }
  out.height = top;
  return out;
}

/** Whether a set's place `n` (0 home, 1 away) is a bye: a seed past the
 * entrants. */
function isBye(tournament, set, n) {
  const from = set.from && set.from[n];
  return from != null && from.seed != null && from.seed >= tournament.entrants.filter((entrant) => entrant.seed != null).length;
}

// How far each tournament's bracket is scrolled sideways, kept across polls.
const bracketScroll = new Map();

/** A tournament's bracket: its sets as cards joined by lines; a card opens
 * the set ([`tournamentSet`]). */
function renderBracket(tournament) {
  const layout = layOutBracket(tournament);
  const names = new Map(tournament.entrants.map((entrant) => [entrant.player_id, entrant.name]));
  const seeds = new Map(tournament.entrants.map((entrant) => [entrant.player_id, entrant.seed]));
  const canvas = h('div', { class: 'bracket-canvas', style: { width: `${layout.width}px`, height: `${layout.height}px` } });
  const lines = svg('svg', { class: 'bracket-lines', width: layout.width, height: layout.height, 'aria-hidden': 'true' });
  const cells = new Map(layout.cells.map((cell) => [cell.set.id, cell]));
  const middle = (cell) => cell.y + BRACKET.height / 2;
  for (const cell of layout.cells) {
    for (const id of cell.feeders) {
      const from = cells.get(id);
      if (!from || from.losers !== cell.losers) continue;
      const x0 = from.x + BRACKET.width;
      const x1 = cell.x;
      const xm = (x0 + x1) / 2;
      const done = from.set.state === 'finished';
      lines.append(svg('path', { d: `M${x0} ${middle(from)}H${xm}V${middle(cell)}H${x1}`, 'data-done': done ? 'true' : 'false' }));
    }
  }
  canvas.append(lines);
  for (const section of layout.sections) {
    canvas.append(h('h3', { class: 'bracket-section', style: { top: `${section.y}px` } }, section.title));
  }
  for (const column of layout.columns) {
    canvas.append(
      h('span', { class: 'bracket-caption', style: { left: `${column.x}px`, top: `${column.y}px`, width: `${BRACKET.width}px` } }, column.caption, h('span', { class: 'sub' }, ` · Bo${column.games}`)),
    );
  }
  for (const cell of layout.cells) {
    const set = cell.set;
    const [stateText] = SET_STATES[set.state] || [set.state];
    const slot = (id, wins, n) => {
      if (id == null && isBye(tournament, set, n)) {
        return h('span', { class: 'bracket-slot', 'data-lost': 'true' }, h('span', { class: 'bracket-seed' }), h('span', { class: 'bracket-name' }, 'bye'), h('span'));
      }
      const won = set.winner != null && set.winner === id;
      const lost = set.state === 'finished' && id != null && !won;
      const seed = seeds.get(id);
      return h(
        'span',
        { class: 'bracket-slot', 'data-won': won ? 'true' : null, 'data-lost': lost ? 'true' : null },
        h('span', { class: 'bracket-seed' }, seed == null ? '' : integer.format(seed + 1)),
        h('span', { class: 'bracket-name' }, id == null ? '—' : names.get(id) || `#${id}`),
        h('span', { class: 'bracket-score' }, wins == null ? '' : integer.format(wins)),
      );
    };
    const label = `${cell.caption}: ${names.get(set.home) || 'to be decided'} against ${names.get(set.away) || 'to be decided'}, ${stateText}${set.live ? ', streaming' : ''}`;
    // Watch, on the card's corner (beside it, not in it: the card is a button).
    // A set over and recorded: Replay plays its games again.
    const recorded = !set.watchable && set.recorded > 0;
    const pair = `${names.get(set.home)} against ${names.get(set.away)}`;
    const watch =
      (set.watchable || recorded) &&
      h(
        'button',
        {
          class: 'bracket-watch',
          type: 'button',
          'data-live': set.live ? 'true' : null,
          'data-recorded': recorded ? 'true' : null,
          'aria-label': recorded ? `Replay ${pair}` : `Watch ${pair}`,
          title: recorded
            ? `Replay ${pair} in Recharged 1.2: the set's games one after the other, from their replays, with the results between them.`
            : `Watch ${pair} in Recharged 1.2: it waits for their next game, then follows each game of the set.`,
          style: { left: `${cell.x + BRACKET.width - 13}px`, top: `${cell.y - 11}px` },
          onclick: (event) =>
            openInRecharged(
              event.currentTarget,
              `/admin/api/tournaments/${tournament.id}/sets/${set.id}/watch?as=link`,
              'Nobody plays this set now, and it has no recording.',
              recorded ? 'Replay (file) in the set' : 'Watch (file) in the set',
            ),
        },
        icon(recorded ? 'replay' : 'watch'),
      );
    canvas.append(
      h(
        'button',
        {
          class: 'bracket-set',
          type: 'button',
          'data-state': set.state,
          'data-live': set.live ? 'true' : null,
          'aria-label': label,
          title: `${stateText}${set.decided_by && set.decided_by !== 'match' ? ` · by ${set.decided_by}` : ''}`,
          style: { left: `${cell.x}px`, top: `${cell.y}px`, width: `${BRACKET.width}px`, height: `${BRACKET.height}px` },
          onclick: () => tournamentSet.open(tournament.id, set.id),
        },
        slot(set.home, set.home_wins, 0),
        slot(set.away, set.away_wins, 1),
      ),
    );
    if (watch) canvas.append(watch);
  }
  const wrap = h('div', { class: 'bracket', onscroll: (event) => bracketScroll.set(tournament.id, event.target.scrollLeft) }, canvas);
  // Back where it was before this poll, once it is on the page.
  queueMicrotask(() => {
    wrap.scrollLeft = bracketScroll.get(tournament.id) || 0;
  });
  return wrap;
}

/** A set of the bracket, opened from its card: its players, its games and
 * the organizer's decisions. The dialog stays out of the polled page and
 * follows each poll's data while it is open. */
const tournamentSet = {
  dialog: null,
  picked: null, // [tournament id, set id]
  error: null, // The last decision's error, while the dialog is open.
  tournaments: [],

  /** The polled tournaments: an open dialog shows its set as it is now. */
  load(tournaments) {
    this.tournaments = tournaments;
    if (this.dialog && this.dialog.open) this.show();
  },

  open(tournamentId, setId) {
    this.picked = [tournamentId, setId];
    this.error = null;
    if (!this.dialog) {
      this.dialog = h('dialog', { class: 'confirm set-dialog', 'aria-labelledby': 'set-title' });
      document.body.append(this.dialog);
    }
    this.show();
    if (!this.dialog.open) this.dialog.showModal();
  },

  show() {
    const [tournamentId, setId] = this.picked;
    const tournament = this.tournaments.find((t) => t.id === tournamentId);
    const set = tournament && tournament.sets.find((s) => s.id === setId);
    if (!set) {
      this.dialog.close();
      return;
    }
    const last = {};
    for (const other of tournament.sets) last[other.side] = Math.max(last[other.side] || 0, other.round);
    const names = new Map(tournament.entrants.map((entrant) => [entrant.player_id, entrant.name]));
    const seeds = new Map(tournament.entrants.map((entrant) => [entrant.player_id, entrant.seed]));
    const name = (id, n) => (id != null ? names.get(id) || `#${id}` : n != null && isBye(tournament, set, n) ? 'Bye' : 'To be decided');
    const [stateText, stateTone] = SET_STATES[set.state] || [set.state, null];
    const status = h('span', { class: 'editor-status', role: 'status', 'data-tone': this.error ? 'critical' : null }, this.error || '');
    const base = `/admin/api/tournaments/${tournament.id}`;
    const decide = (winner, label, kind) =>
      h(
        'button',
        {
          class: kind,
          type: 'button',
          onclick: async () => {
            if (!window.confirm(winner == null ? 'Have this set played again?' : `${name(winner)} wins this set?`)) return;
            try {
              await send('POST', `${base}/sets/${set.id}/decide`, { winner });
              this.dialog.close();
              poll();
            } catch (error) {
              this.error = error.message;
              setStatus(status, error.message, 'critical');
            }
          },
        },
        label,
      );
    const open = ['ready', 'playing', 'disputed'].includes(set.state);
    const changeable = set.state === 'finished' && set.decided_by !== 'walkover';
    const decidable = tournament.state === 'running' && (open || changeable) && set.home != null && set.away != null;
    const player = (id, wins, side) =>
      h(
        'tr',
        null,
        h('td', { class: 'num' }, seeds.get(id) == null ? '–' : integer.format(seeds.get(id) + 1)),
        h('td', null, set.winner != null && set.winner === id ? h('strong', null, name(id)) : name(id, side === 'home' ? 0 : 1), h('span', { class: 'sub' }, ` ${side}`)),
        h('td', { class: 'num' }, wins == null ? '–' : integer.format(wins)),
      );
    const games = set.played.length
      ? table(
          [
            { label: 'Game', num: true, cell: (game) => integer.format(game.number) },
            { label: 'Home', cell: (game) => captainName(game.home_captain) },
            { label: 'Score', cell: (game) => [`${game.home_score} - ${game.away_score}`, game.interrupted && h('span', { class: 'sub' }, ' broke off')] },
            { label: 'Away', cell: (game) => captainName(game.away_captain) },
            { label: 'Stadium', cell: (game) => (game.stadium ? STADIUM_NAMES[game.stadium] || game.stadium : '–') },
          ],
          set.played.map((game, n) => ({ ...game, number: n + 1 })),
          '',
        )
      : h('p', { class: 'sub' }, 'No games reported yet.');
    const how = set.decided_by && set.decided_by !== 'match' ? ` · decided by ${set.decided_by}` : '';
    // Watch the set (it waits for the next game), and its games' matches on
    // the Matches page: each game is a match of its own.
    const watch = setWatchButtons(tournament.id, set);
    const matches = set.online.length > 0 && h('p', { class: 'set-matches' }, h('span', { class: 'sub' }, 'Matches: '), set.online.map((id, n) => [n > 0 && ' · ', h('a', { href: matchPath({ id }) }, `#${id}`)]));
    const match = (watch || matches) && h('div', { class: 'editor-actions' }, watch, matches);
    this.dialog.replaceChildren(
      h(
        'form',
        { method: 'dialog' },
        h('h2', { id: 'set-title' }, `${roundText(tournament, set, last)} · Best of ${set.games}`),
        h('p', null, badge(stateTone, stateText), h('span', { class: 'sub' }, how)),
        match,
        h(
          'table',
          { class: 'set-players' },
          h('thead', null, h('tr', null, h('th', { class: 'num', scope: 'col' }, 'Seed'), h('th', { scope: 'col' }, 'Player'), h('th', { class: 'num', scope: 'col' }, 'Games'))),
          h('tbody', null, player(set.home, set.home_wins, 'home'), player(set.away, set.away_wins, 'away')),
        ),
        h('div', { class: 'table-wrap' }, games),
        decidable && h('p', null, changeable ? 'Changing the result works until a set after this one has a result.' : 'Decide the set, or have it played again.'),
        h(
          'div',
          { class: 'editor-actions' },
          status,
          decidable && [decide(set.home, `${name(set.home)} wins`, 'button'), decide(set.away, `${name(set.away)} wins`, 'button'), decide(null, 'Play again', 'button')],
          h('button', { class: 'button primary', type: 'submit' }, 'Close'),
        ),
      ),
    );
  },
};

/** The dialog that enters players in a tournament open for entries, by
 * their Discord accounts: one per line, as a Discord id or mention, a Discord
 * username, a player's name here or a name on mariostrikers.gg. Who never
 * signed in here waits and joins at their first sign-in. Out of the polled
 * page, so typing survives each refresh. */
const tournamentEntry = {
  dialog: null,

  open(tournament) {
    if (!this.dialog) {
      this.text = h('textarea', { rows: '10', spellcheck: 'false', placeholder: '123456789012345678\n<@123456789012345678>\na_discord_username\nA name on mariostrikers.gg' });
      this.title = h('h2', { id: 'entry-title' });
      this.status = h('span', { class: 'editor-status', role: 'status' });
      this.results = h('div', { class: 'table-wrap' });
      this.addButton = h('button', { class: 'button primary', type: 'button', onclick: () => this.add() }, 'Add');
      this.dialog = h(
        'dialog',
        { class: 'confirm set-dialog entry-dialog', 'aria-labelledby': 'entry-title' },
        h(
          'form',
          { method: 'dialog' },
          this.title,
          h('p', null, 'One per line: a Discord id or mention, a Discord username, a name here or on mariostrikers.gg. Who never signed in to Recharged joins at their first sign-in with Discord.'),
          h('label', { class: 'editor-field' }, 'Players', this.text),
          this.results,
          h('div', { class: 'editor-actions' }, this.status, this.addButton, h('button', { class: 'button', type: 'submit' }, 'Close')),
        ),
      );
      document.body.append(this.dialog);
    }
    this.tournament = tournament;
    this.title.textContent = `Add players to ${tournament.name}`;
    this.results.replaceChildren();
    setStatus(this.status, '');
    if (!this.dialog.open) this.dialog.showModal();
    this.text.focus();
  },

  async add() {
    const players = this.text.value.split('\n').map((line) => line.trim()).filter(Boolean);
    if (!players.length) return;
    this.addButton.disabled = true;
    setStatus(this.status, 'Adding…');
    try {
      const { entered } = await send('POST', `/admin/api/tournaments/${this.tournament.id}/entrants`, { players });
      const OUTCOMES = {
        joined: ['Joined', 'good'],
        invited: ['Joins at first sign-in', 'accent'],
        already: ['Already added', null],
        unknown: ['Not found', 'critical'],
        ambiguous: ['Ambiguous', 'warning'],
        refused: ['Refused', 'critical'],
      };
      this.results.replaceChildren(
        table(
          [
            { label: 'Line', cell: (row) => row.line },
            { label: 'Player', cell: (row) => row.name || '–' },
            { label: '', cell: (row) => { const [text, tone] = OUTCOMES[row.outcome] || [row.outcome, null]; return [badge(tone, text), row.message && h('span', { class: 'sub' }, ` ${row.message}`)]; } },
          ],
          entered,
          '',
        ),
      );
      // The lines not entered stay, to be fixed and added again.
      const left = entered.filter((row) => ['unknown', 'ambiguous', 'refused'].includes(row.outcome));
      this.text.value = left.map((row) => row.line).join('\n');
      setStatus(this.status, `${integer.format(entered.length - left.length)} of ${integer.format(entered.length)} in`, left.length ? 'critical' : 'good');
      poll();
    } catch (error) {
      setStatus(this.status, error.message, 'critical');
    } finally {
      this.addButton.disabled = false;
    }
  },
};

/** The Tournaments page's tabs (docs/tournaments.md, "The admin page"),
 * kept in the address (#drafts, #archive/12) so a reload stays on them. */
const tournamentTabs = {
  NAMES: { live: 'Live', drafts: 'Drafts', ended: 'Ended', archive: 'Archive' },
  EMPTY: {
    live: 'Nothing in the game now: publish a tournament from Drafts, or make a Ranked Rush.',
    drafts: 'No drafts: a new tournament starts as one.',
    ended: 'No event has ended yet.',
  },
  tab: 'live',
  open: null, // The archived tournament whose card is open.
  scroll: false, // Its card is to be scrolled to, once there.

  read() {
    const [tab, open] = window.location.hash.slice(1).split('/');
    this.tab = Object.hasOwn(this.NAMES, tab) ? tab : 'live';
    this.open = this.tab === 'archive' && /^\d+$/.test(open || '') ? Number(open) : null;
  },

  write() {
    const hash = this.tab === 'live' ? '' : `#${this.tab}${this.open != null ? `/${this.open}` : ''}`;
    window.history.replaceState(null, '', `${window.location.pathname}${window.location.search}${hash}`);
  },

  query() {
    return `?${new URLSearchParams(this.open != null ? { tab: this.tab, open: this.open } : { tab: this.tab })}`;
  },

  go(tab) {
    this.tab = tab;
    this.open = null;
    this.write();
    poll();
  },

  /** Opens an archived tournament's card (`id`), or closes it (null). */
  openArchived(id) {
    this.open = id;
    this.scroll = id != null;
    this.write();
    poll();
  },

  render(tab, counts) {
    // A redraw keeps the focus on the tab that had it.
    const had = document.activeElement?.dataset?.tab;
    const node = h(
      'div',
      { class: 'segmented tournament-tabs', role: 'group', 'aria-label': 'Events' },
      Object.entries(this.NAMES).map(([name, label]) =>
        h(
          'button',
          { type: 'button', 'aria-pressed': String(name === tab), 'data-tab': name, onclick: () => this.go(name) },
          label,
          h('span', { class: 'tab-count' }, integer.format(counts[name] || 0)),
        ),
      ),
    );
    if (had) queueMicrotask(() => node.querySelector(`[data-tab="${had}"]`)?.focus());
    return node;
  },
};

tournamentTabs.read();
if (section.api === 'events') {
  window.addEventListener('hashchange', () => {
    tournamentTabs.read();
    poll();
  });
}

/** The Events page: a tab's Ranked Rushes, then its tournaments. Its tabs
 * count both. */
function renderEvents(data) {
  if (!data.content) return [unreachable(data.error)];
  const { tab, tournaments, archived, counts, rushes, rush_counts: rushCounts, rule_sets: ruleSets, series } = data.content;
  const all = Object.fromEntries(Object.keys(tournamentTabs.NAMES).map((name) => [name, (counts[name] || 0) + (rushCounts[name] || 0)]));
  eventForm.load(ruleSets, series, all.live + all.drafts === 0);
  tournamentSettings.load(ruleSets, series);
  rushSettings.ruleSets = ruleSets;
  tournamentSet.load(tournaments);
  if (tab === 'archive' && tournamentTabs.scroll && tournaments.length) {
    tournamentTabs.scroll = false;
    queueMicrotask(() => document.querySelector('#body section.card')?.scrollIntoView({ behavior: 'smooth', block: 'start' }));
  }
  let shown;
  if (tab === 'archive') shown = renderArchive(archived, tournaments);
  else if (tournaments.length || rushes.length) shown = [...rushes.map(renderRush), ...tournaments.map(renderTournament)];
  else shown = [h('p', { class: 'empty' }, tournamentTabs.EMPTY[tab])];
  return [tournamentTabs.render(tab, all), ...shown];
}

/** Unix seconds as the page shows a time. */
function timeAt(seconds) {
  return dateTime.format(new Date(seconds * 1000));
}

/** A datetime-local input's value as Unix seconds; empty: null. */
function unixSeconds(input) {
  return input.value ? Math.floor(new Date(input.value).getTime() / 1000) : null;
}

/** Unix seconds as a datetime-local input's value, in this browser's time
 * zone; none: empty. */
function localTime(seconds) {
  if (seconds == null) return null;
  const at = new Date(seconds * 1000);
  const two = (value) => String(value).padStart(2, '0');
  return `${at.getFullYear()}-${two(at.getMonth() + 1)}-${two(at.getDate())}T${two(at.getHours())}:${two(at.getMinutes())}`;
}

/** A tournament's settings as fields, for the new one's form and Edit…'s
 * dialog. `current` fills them in and offers to keep its rules (the rule
 * set they were copied from may have changed since). `values()` reads them
 * as the server takes them. */
function tournamentFields(ruleSets, series, current) {
  const { field, select } = editor;
  const bestOf = Object.fromEntries(series.map((games) => [games, `Best of ${games} (first to ${(games + 1) / 2})`]));
  const ruleIds = ruleSets.map((set) => set.id);
  const ruleNames = Object.fromEntries(ruleSets.map((set) => [set.id, set.name]));
  if (current) {
    ruleIds.unshift('');
    ruleNames[''] = `Keep its rules (${current.rule_set})`;
  }
  const competitive = (ruleSets.find((set) => set.name === 'Competitive') || {}).id;
  const name = h('input', { maxlength: '64', required: true, value: current?.name });
  const format = select(null, Object.keys(FORMAT_NAMES), FORMAT_NAMES, current?.format ?? 'double');
  const rules = select(null, ruleIds, ruleNames, current ? '' : competitive);
  const sets = select(null, series, bestOf, current?.best_of ?? 3);
  const semifinals = select(null, series, bestOf, current?.semifinals_best_of ?? 3);
  const finals = select(null, series, bestOf, current?.finals_best_of ?? 5);
  const max = h('input', { type: 'number', min: '2', max: '256', placeholder: 'no limit', value: current?.max_entrants });
  // In this browser's time zone; empty: when it starts, and at once.
  const closes = h('input', { type: 'datetime-local', value: localTime(current?.registration_ends_at) });
  const starts = h('input', { type: 'datetime-local', value: localTime(current?.starts_at) });
  // A tournament's sets play their own best of, whatever the rule set says.
  const note = h('p', { class: 'editor-note' });
  const noteRules = () => {
    const chosen = ruleSets.find((set) => String(set.id) === rules.value);
    const games = chosen ? chosen.rules.games : current?.rules.games;
    note.textContent = games
      ? `Sets, semifinals and finals override the rules' best of ${games}.`
      : "Sets, semifinals and finals override the rules' best of.";
  };
  rules.addEventListener('change', noteRules);
  noteRules();
  // A local date and time as Unix seconds; empty: none.
  return {
    nodes: [
      field('Name', name),
      h('div', { class: 'editor-row' }, field('Format', format), field('Rules', rules)),
      h(
        'div',
        { class: 'editor-row' },
        field('Sets', sets),
        field('Semifinals', semifinals),
        field('Finals', finals),
        field('Most entrants', max),
      ),
      h('div', { class: 'editor-row' }, field('Entries close', closes), field('Games from', starts)),
      note,
    ],
    values: () => ({
      name: name.value,
      format: format.value,
      rule_set: rules.value ? Number(rules.value) : null,
      best_of: Number(sets.value),
      semifinals_best_of: Number(semifinals.value),
      finals_best_of: Number(finals.value),
      max_entrants: max.value ? Number(max.value) : null,
      registration_ends_at: unixSeconds(closes),
      starts_at: unixSeconds(starts),
    }),
    clear() {
      for (const input of [name, closes, starts]) input.value = '';
    },
    focus: () => name.focus(),
  };
}

// What each kind of event is, under the new event's head.
const EVENT_KINDS = {
  tournament: ['Tournament', 'A draft first, out of the game: publish it to open it for entries, start it here when everybody is in.'],
  rush: ['Ranked Rush', 'RANKED standings of their own between its start and its end: nobody joins, every RANKED result that counts counts. Only this page shows them until you publish them after its end.'],
};

/** The form for a new event, above the tabs: a tournament or a Ranked
 * Rush. It stays out of the polled page, so typing survives each refresh;
 * folded while an event is live or in the drafts, open when there is none.
 * A new tournament is a draft; a new Rush counts from its start. */
const eventForm = {
  node: null,
  kind: 'tournament',

  load(ruleSets, series, unfolded) {
    if (this.node) return;
    this.forms = { tournament: tournamentFields(ruleSets, series, null), rush: rushFields(ruleSets, null) };
    this.status = h('span', { class: 'editor-status', role: 'status' });
    this.submit = h('button', { class: 'button primary', type: 'submit' });
    this.note = h('p');
    this.fields = h('div', { class: 'event-fields' });
    this.kinds = h(
      'div',
      { class: 'segmented', role: 'group', 'aria-label': 'Kind of event' },
      Object.entries(EVENT_KINDS).map(([kind, [label]]) =>
        h('button', { type: 'button', 'data-kind': kind, onclick: () => this.choose(kind) }, label),
      ),
    );
    const body = h(
      'form',
      { class: 'editor', onsubmit: (event) => { event.preventDefault(); this.save(); } },
      this.kinds,
      this.fields,
      h('div', { class: 'editor-actions' }, this.submit, this.status),
    );
    this.node = h(
      'details',
      { class: 'card new-tournament', open: unfolded },
      h('summary', { class: 'card-head' }, h('h2', null, 'New event'), this.note),
      body,
    );
    this.choose(this.kind);
    document.getElementById('body').before(this.node);
  },

  choose(kind) {
    this.kind = kind;
    for (const button of this.kinds.children) button.setAttribute('aria-pressed', String(button.dataset.kind === kind));
    this.fields.replaceChildren(...this.forms[kind].nodes);
    this.submit.textContent = kind === 'rush' ? 'Make Ranked Rush' : 'Make draft';
    this.note.textContent = EVENT_KINDS[kind][1];
    setStatus(this.status, '');
  },

  async save() {
    const form = this.forms[this.kind];
    try {
      if (this.kind === 'rush') {
        await send('POST', '/admin/api/rushes', form.values());
        form.clear();
        setStatus(this.status, 'Made: it is in Live', 'good');
        tournamentTabs.go('live');
      } else {
        await send('POST', '/admin/api/tournaments', form.values());
        form.clear();
        setStatus(this.status, 'Made: it is in Drafts', 'good');
        tournamentTabs.go('drafts');
      }
    } catch (error) {
      setStatus(this.status, error.message, 'critical');
    }
  },
};

/** Edit…: the settings of a tournament still taking entries, in a dialog
 * out of the polled page, so typing survives each refresh. */
const tournamentSettings = {
  dialog: null,
  ruleSets: [],
  series: [],

  load(ruleSets, series) {
    this.ruleSets = ruleSets;
    this.series = series;
  },

  open(tournament) {
    if (!this.dialog) {
      this.dialog = h('dialog', { class: 'confirm set-dialog settings-dialog', 'aria-labelledby': 'settings-title' });
      document.body.append(this.dialog);
    }
    const fields = tournamentFields(this.ruleSets, this.series, tournament);
    const status = h('span', { class: 'editor-status', role: 'status' });
    const save = h('button', { class: 'button primary', type: 'submit' }, 'Save');
    const entrants = tournament.entrants.length + tournament.invites.length;
    this.dialog.replaceChildren(
      h(
        'form',
        {
          class: 'editor',
          onsubmit: async (event) => {
            event.preventDefault();
            save.disabled = true;
            try {
              await send('POST', `/admin/api/tournaments/${tournament.id}/settings`, fields.values());
              this.dialog.close();
              poll();
            } catch (error) {
              setStatus(status, error.message, 'critical');
            }
            save.disabled = false;
          },
        },
        h('h2', { id: 'settings-title' }, `Edit ${tournament.name}`),
        tournament.hidden_at == null && warningNote('The game shows it: ', 'its players see the changes at once.'),
        fields.nodes,
        entrants > 0 && h('p', { class: 'editor-note' }, `It has ${plural(entrants, 'entrant', 'entrants')} (waiting ones counted): Most entrants can't be fewer.`),
        h(
          'div',
          { class: 'editor-actions' },
          status,
          h('button', { class: 'button', type: 'button', onclick: () => this.dialog.close() }, 'Cancel'),
          save,
        ),
      ),
    );
    if (!this.dialog.open) this.dialog.showModal();
    fields.focus();
  },
};

// --- Ranked Rushes ------------------------------------------------------

// A Rush's stage (docs/events.md, "Stages"), with its badge tone.
const RUSH_STAGES = {
  scheduled: ['Scheduled', 'accent'],
  running: ['Running', 'warning'],
  settling: ['Settling', 'warning'],
  finished: ['Finished', 'good'],
  cancelled: ['Called off', null],
};

/** A Rush's name, times and rules as fields, for the new one's form and
 * Edit…'s dialog. Once it started its start and rules stay, once it ended its
 * end too: those fields are off and send what it has. `values()` reads them
 * as the server takes them. */
function rushFields(ruleSets, current) {
  const { field, select } = editor;
  const started = current != null && current.stage !== 'scheduled';
  const ended = current != null && !['scheduled', 'running'].includes(current.stage);
  const name = h('input', { maxlength: '64', required: true, value: current?.name });
  // In this browser's time zone; an empty start: at once.
  const starts = h('input', { type: 'datetime-local', value: localTime(current?.starts_at), disabled: started });
  const ends = h('input', { type: 'datetime-local', required: true, value: localTime(current?.ends_at), disabled: ended });
  // '': the official rules. A rule set deleted since its end is none.
  const ruleIds = ['', ...ruleSets.map((set) => set.id)];
  const ruleNames = { '': 'Official RANKED rules', ...Object.fromEntries(ruleSets.map((set) => [set.id, set.name])) };
  const rules = select(null, ruleIds, ruleNames, current?.rule_set_id ?? '');
  rules.disabled = started;
  const note = h(
    'p',
    { class: 'editor-note' },
    'The RANKED results mariostrikers.gg rates count, by the start of their match; a forfeit is a loss, whatever the score was. The table goes by wins, then fewer losses; players level on both share their place until you mark who won their tiebreaker. Two Rushes never overlap. With a rule set of its own, RANKED plays by it while the Rush runs (the games switch within a minute), and only the matches played by it count; once the Rush began, its rule set keeps its rules until the Rush is final.',
  );
  return {
    nodes: [
      field('Name', name),
      h('div', { class: 'editor-row' }, field('Starts (empty: at once)', starts), field('Ends', ends)),
      field('RANKED rules while it runs', rules),
      note,
    ],
    values: () => ({
      name: name.value,
      starts_at: started ? current.starts_at : unixSeconds(starts),
      ends_at: ended ? current.ends_at : unixSeconds(ends),
      rule_set_id: started ? current.rule_set_id : rules.value === '' ? null : Number(rules.value),
    }),
    clear() {
      for (const input of [name, starts, ends]) input.value = '';
      rules.value = '';
    },
    focus: () => name.focus(),
  };
}

/** A Rush's action, then the page again; errors in its status line. */
function rushAction(rush, path, confirmText, body, after) {
  return statusAction(`rush-status-${rush.id}`, 'POST', `/admin/api/rushes/${rush.id}/${path}`, body, confirmText, after);
}

/** A Rush's menu: Edit… always (what its stage lets change), Call off…
 * before its end, Undo tiebreakers once one is marked, Unpublish once its
 * standings are public, Delete… but while it runs. */
function rushMenu(rush) {
  const open = ['scheduled', 'running'].includes(rush.stage);
  // Level on wins and losses, but not in their place.
  const broken = rush.standings.some((row, index) => {
    const above = rush.standings[index - 1];
    return above && above.wins === row.wins && above.losses === row.losses && above.place !== row.place;
  });
  return actionMenus.build(`rush-${rush.id}`, `More for ${rush.name}`, [
    {
      label: 'Edit…',
      note: { scheduled: 'Its name and times', running: 'Its name and its end' }[rush.stage] || 'Its name',
      action: () => rushSettings.open(rush),
    },
    open && {
      label: 'Call off…',
      note: 'Nobody wins it',
      tone: 'danger',
      action: () => rushAction(rush, 'cancel', `Call ${rush.name} off? Nobody wins it.`),
    },
    broken && {
      label: 'Undo tiebreakers',
      note: 'Level players share their place again',
      action: () => rushAction(rush, 'tiebreak', null, { winner: null }),
    },
    rush.published_at != null && {
      label: 'Unpublish',
      note: 'Its standings back to this page only',
      action: () => rushAction(rush, 'publish', null, { published: false }, () => tournamentTabs.go('live')),
    },
    null,
    {
      label: 'Delete…',
      note: rush.stage === 'running' ? 'Call it off first' : 'With its standings',
      tone: 'danger',
      disabled: rush.stage === 'running',
      action: () => rushAction(rush, 'delete', `Delete ${rush.name} and its standings? This can't be undone.`),
    },
  ]);
}

/** A Rush's card: its stage, its times and its standings. Those are for the
 * admins alone until they are final and one publishes them. Once final, who
 * won the tiebreaker of one of the first three places is marked in them. */
function renderRush(rush) {
  const published = rush.published_at != null;
  const publishable = rush.stage === 'finished' && !published;
  const sharing = (place) => rush.standings.filter((other) => other.place === place);
  const tied = (row) => rush.stage === 'finished' && row.place <= 3 && sharing(row.place).length > 1;
  const first = new Intl.ListFormat('en').format(sharing(1).map((row) => row.name));
  const firstShared = sharing(1).length > 1;
  const [text, tone] = publishable ? ['To publish', 'warning'] : RUSH_STAGES[rush.stage] || [rush.stage, null];
  const winner = published && first ? (firstShared ? ` · ${first} share first place` : ` · Won by ${first}`) : '';
  const left = rush.stage === 'running' ? ` · ${duration(rush.ends_at - Date.now() / 1000)} left` : '';
  const standings = table(
    [
      { label: 'Place', num: true, cell: (place) => integer.format(place.place) },
      {
        label: 'Player',
        cell: (place) => [h('strong', null, place.name), place.player_id == null && h('span', { class: 'sub' }, ' deleted since')],
      },
      { label: 'Wins', num: true, cell: (place) => integer.format(place.wins) },
      { label: 'Losses', num: true, cell: (place) => integer.format(place.losses) },
      rush.standings.some(tied) && {
        label: 'Tiebreaker',
        class: 'actions',
        cell: (place) =>
          tied(place) &&
          place.player_id != null &&
          h(
            'button',
            {
              class: 'button',
              type: 'button',
              title: `${place.name} gets place ${place.place} alone`,
              'aria-label': `${place.name} won the tiebreaker`,
              onclick: () => rushAction(rush, 'tiebreak', null, { winner: place.player_id }),
            },
            'Won it',
          ),
      },
      {
        label: "Opponents' ELO",
        num: true,
        cell: (place) => (place.opponents_elo == null ? '–' : integer.format(Math.round(place.opponents_elo))),
      },
      { label: 'Last win', cell: (place) => (place.last_win_at == null ? '–' : timeAt(place.last_win_at)) },
    ].filter(Boolean),
    rush.standings,
    rush.stage === 'scheduled' ? 'It has not started yet.' : 'No RANKED result counts yet.',
  );
  const hidden = {
    running: 'Players don\'t see these standings until you publish them, after its end.',
    settling: 'Its last matches are still being played. Then you can publish the standings.',
    finished: !published && 'The standings are final. Players don\'t see them yet.',
  }[rush.stage];
  const node = card(
    [rush.name, ' ', badge(tone, text), ' ', badge(null, 'Ranked Rush')],
    `${timeAt(rush.starts_at)} – ${timeAt(rush.ends_at)} · ${rush.rule_set || 'Official RANKED rules'}${left}${winner}`,
    standings,
    [
      publishable &&
        firstShared &&
        warningNote('First place is shared: ', `${first} are level on wins and losses. Once they played a tiebreaker, press “Won it” beside its winner.`),
      h(
        'div',
        { class: 'editor-actions' },
        publishable &&
          h(
            'button',
            {
              class: 'button primary',
              type: 'button',
              title: 'The game shows the standings',
              onclick: () =>
                rushAction(
                  rush,
                  'publish',
                  firstShared && `${first} share first place. Publish without a tiebreaker?`,
                  { published: true },
                  () => tournamentTabs.go('ended'),
                ),
            },
            'Publish standings',
          ),
        hidden && h('span', null, hidden),
        h('span', { class: 'editor-status', id: `rush-status-${rush.id}`, role: 'status' }),
      ),
    ],
  );
  const head = node.querySelector('.card-head');
  head.classList.add('has-menu');
  head.append(rushMenu(rush));
  return node;
}

/** Edit…: a Rush's name and times, in a dialog out of the polled page, so
 * typing survives each refresh. */
const rushSettings = {
  dialog: null,
  ruleSets: [], // The rule sets to pick from, from the page's last answer.

  open(rush) {
    if (!this.dialog) {
      this.dialog = h('dialog', { class: 'confirm set-dialog settings-dialog', 'aria-labelledby': 'rush-settings-title' });
      document.body.append(this.dialog);
    }
    const fields = rushFields(this.ruleSets, rush);
    const status = h('span', { class: 'editor-status', role: 'status' });
    const save = h('button', { class: 'button primary', type: 'submit' }, 'Save');
    this.dialog.replaceChildren(
      h(
        'form',
        {
          class: 'editor',
          onsubmit: async (event) => {
            event.preventDefault();
            save.disabled = true;
            try {
              await send('POST', `/admin/api/rushes/${rush.id}/settings`, fields.values());
              this.dialog.close();
              poll();
            } catch (error) {
              setStatus(status, error.message, 'critical');
            }
            save.disabled = false;
          },
        },
        h('h2', { id: 'rush-settings-title' }, `Edit ${rush.name}`),
        rush.stage === 'running' && warningNote('It runs: ', 'its start stays; its end may move, not into the past.'),
        fields.nodes,
        h(
          'div',
          { class: 'editor-actions' },
          status,
          h('button', { class: 'button', type: 'button', onclick: () => this.dialog.close() }, 'Cancel'),
          save,
        ),
      ),
    );
    if (!this.dialog.open) this.dialog.showModal();
    fields.focus();
  },
};

// --- Settings ------------------------------------------------------------

/** `1 entry`, `2 entries`. */
function plural(value, one, many) {
  return `${integer.format(value)} ${value === 1 ? one : many}`;
}

/** A warning inside a card or dialog. */
function warningNote(...text) {
  return h('p', { class: 'warning-note' }, icon('warning'), h('span', null, ...text));
}

function renderSettings(data) {
  if (!data.content) return [unreachable(data.error)];
  const settings = data.content;
  launcherMessage.load(settings.launcher_message);
  texturePack.load(settings.texture_pack);
  const body = [
    testSignInCard(settings.test_sign_in),
    rankedBySkillCard(settings.ranked_by_skill),
    mariostrikersReportsCard(settings.mariostrikers_reports),
  ];
  if (Object.values(settings).every((setting) => setting == null)) {
    body.push(banner({ level: 'pending', title: 'Nothing to set', detail: 'This server runs without profiles: it has no launcher message, texture pack or switches.' }));
  }
  return body;
}

/** Test sign-in: a player name alone, without Discord (docs/profiles.md).
 * None on a server without profiles. */
function testSignInCard(test) {
  if (!test) return null;
  const how = test.switch
    ? `Switched ${test.enabled ? 'on' : 'off'} by ${test.switch.changed_by}, ${dateTime.format(new Date(test.switch.changed_at))}.`
    : `${test.enabled ? 'On' : 'Off'} from PROFILES_TEST_SIGN_IN until an owner switches it here.`;
  return h(
    'section',
    { class: 'card' },
    h(
      'header',
      { class: 'card-head' },
      h('h2', null, 'Test sign-in'),
      badge(test.enabled ? 'warning' : null, test.enabled ? 'On' : 'Off'),
    ),
    h(
      'div',
      { class: 'operation' },
      h('p', null, 'Lets anyone sign in with a player name alone, without Discord, so that a second game on one computer has a player of its own. A test player has no Discord account: no Discord friends, and nobody finds it by its Discord name. The sign-in page shows it as a test server\'s extra, below Discord.'),
      test.enabled && warningNote('On: anyone who finds this server can sign in under any test name. Keep it off on a public server.'),
      h(
        'div',
        { class: 'editor-actions' },
        h(
          'button',
          { class: test.enabled ? 'button primary' : 'button', type: 'button', disabled: testSwitch.busy, onclick: () => testSwitch.set(!test.enabled) },
          test.enabled ? 'Switch off' : 'Switch on',
        ),
        testSwitch.result
          ? h('span', { class: 'editor-status', role: 'status', 'data-tone': testSwitch.result[1] }, testSwitch.result[0])
          : h('span', { class: 'editor-status', role: 'status' }, how),
      ),
    ),
  );
}

/** Switching test sign-in: it takes effect at once, for the next sign-in. */
const testSwitch = {
  busy: false,
  result: null, // [text, tone] of the last attempt.

  async set(enabled) {
    this.busy = true;
    this.result = null;
    render(lastData);
    try {
      await send('PUT', '/admin/api/settings/test-sign-in', { enabled });
      this.result = [enabled ? 'Test sign-in is on.' : 'Test sign-in is off.', 'good'];
    } catch (error) {
      this.result = [error.message, 'critical'];
    }
    this.busy = false;
    poll();
  },
};

/** RANKED by skill (docs/profiles.md, "RANKED by skill"): a ranked search
 * lists the games near its player's ELO first. None on a server without
 * profiles. */
function rankedBySkillCard(skill) {
  if (!skill) return null;
  const how = skill.switch
    ? `Switched ${skill.enabled ? 'on' : 'off'} by ${skill.switch.changed_by}, ${dateTime.format(new Date(skill.switch.changed_at))}.`
    : 'Off until an owner switches it on here.';
  return h(
    'section',
    { class: 'card' },
    h(
      'header',
      { class: 'card-head' },
      h('h2', null, 'RANKED by skill'),
      badge(skill.enabled ? 'good' : 'warning', skill.enabled ? 'On' : 'Off'),
    ),
    h(
      'div',
      { class: 'operation' },
      h('p', null, 'A RANKED search outside a set lists only the games whose player\'s ELO on mariostrikers.gg is within 100 of its own player\'s, 100 more every 15 seconds it goes on, and anybody after a minute. A player without an ELO meets anybody.'),
      !skill.enabled && warningNote('Off: RANKED pairs anybody with anybody, whatever their ELOs.'),
      h(
        'div',
        { class: 'editor-actions' },
        h(
          'button',
          { class: 'button', type: 'button', disabled: skillSwitch.busy, onclick: () => skillSwitch.set(!skill.enabled) },
          skill.enabled ? 'Switch off' : 'Switch on',
        ),
        skillSwitch.result
          ? h('span', { class: 'editor-status', role: 'status', 'data-tone': skillSwitch.result[1] }, skillSwitch.result[0])
          : h('span', { class: 'editor-status', role: 'status' }, how),
      ),
    ),
  );
}

/** Switching RANKED by skill: the next ranked search lists so. */
const skillSwitch = {
  busy: false,
  result: null, // [text, tone] of the last attempt.

  async set(enabled) {
    this.busy = true;
    this.result = null;
    render(lastData);
    try {
      await send('PUT', '/admin/api/settings/ranked-by-skill', { enabled });
      this.result = [enabled ? 'RANKED by skill is on.' : 'RANKED by skill is off.', 'good'];
    } catch (error) {
      this.result = [error.message, 'critical'];
    }
    this.busy = false;
    poll();
  },
};

/** RANKED results sent to mariostrikers.gg (docs/reports.md,
 * "mariostrikers.gg"). None without profiles with a mariostrikers.gg key. */
function mariostrikersReportsCard(reports) {
  if (!reports) return null;
  const how = reports.switch
    ? `Switched ${reports.enabled ? 'on' : 'off'} by ${reports.switch.changed_by}, ${dateTime.format(new Date(reports.switch.changed_at))}${reports.enabled ? ': matches ended since go' : ''}.`
    : 'Off until an owner switches it on here.';
  const columns = [
    { label: 'Report', cell: (row) => row.report_id },
    { label: 'State', cell: (row) => (row.site_status ? `${row.state} (${row.site_status})` : row.state) },
    { label: 'Tries', num: true, cell: (row) => count(row.tries) },
    { label: 'Error', cell: (row) => row.error || '' },
    { label: 'Due', cell: (row) => dateTime.format(new Date(row.made_at)) },
  ];
  return h(
    'section',
    { class: 'card' },
    h(
      'header',
      { class: 'card-head' },
      h('h2', null, 'mariostrikers.gg reports'),
      badge(reports.enabled ? 'warning' : null, reports.enabled ? 'On' : 'Off'),
    ),
    h(
      'div',
      { class: 'operation' },
      h('p', null, 'Sends the results of RANKED matches between two Discord players to mariostrikers.gg, which rates them and gives the players XP: only matches that end while it is on. A forfeit goes as a loss, whatever the score was. Sets (tournaments too), friend battles, disputed and abandoned matches and draws never go.'),
      warningNote('Every report the site keeps is real and counts in its ratings: switch it on on the public server only, never on a test server.'),
      h('p', null, `${count(reports.waiting)} waiting · ${count(reports.sent)} sent · ${count(reports.refused)} refused · ${count(reports.failed)} failed`),
      reports.latest.length ? h('div', { class: 'table-wrap' }, table(columns, reports.latest, '')) : null,
      h(
        'div',
        { class: 'editor-actions' },
        h(
          'button',
          { class: reports.enabled ? 'button primary' : 'button', type: 'button', disabled: reportsSwitch.busy, onclick: () => reportsSwitch.set(!reports.enabled) },
          reports.enabled ? 'Switch off' : 'Switch on',
        ),
        reportsSwitch.result
          ? h('span', { class: 'editor-status', role: 'status', 'data-tone': reportsSwitch.result[1] }, reportsSwitch.result[0])
          : h('span', { class: 'editor-status', role: 'status' }, how),
      ),
    ),
  );
}

/** Switching the reports: on, the matches that end from now on go. */
const reportsSwitch = {
  busy: false,
  result: null, // [text, tone] of the last attempt.

  async set(enabled) {
    if (enabled && !window.confirm('Send RANKED results to mariostrikers.gg? Every report counts in its ratings.')) return;
    this.busy = true;
    this.result = null;
    render(lastData);
    try {
      await send('PUT', '/admin/api/settings/mariostrikers-reports', { enabled });
      this.result = [enabled ? 'Reports are on.' : 'Reports are off.', 'good'];
    } catch (error) {
      this.result = [error.message, 'critical'];
    }
    this.busy = false;
    poll();
  },
};

/** The message on the launcher's Play page (docs/profiles.md, "Launcher
 * message"). The card stays out of the polled page, above it, so typing
 * survives each refresh; each poll redraws only the message shown now. None
 * on a server without profiles. */
const launcherMessage = {
  node: null,
  current: null, // The message launchers show now, or null.
  busy: false,

  load(state) {
    if (!state) {
      if (this.node) this.node.remove();
      this.node = null;
      return;
    }
    if (!this.node) this.build(state.max_length);
    this.current = state.current;
    this.show();
  },

  build(maxLength) {
    // The admin's own time zone, which the dashboard shows every time in.
    const zone = Intl.DateTimeFormat().resolvedOptions().timeZone;
    this.maxLength = maxLength;
    this.text = h('textarea', { rows: '6', maxlength: String(maxLength), required: true, 'aria-describedby': 'message-count' });
    this.text.addEventListener('input', () => this.counted());
    this.count = h('span', { class: 'message-count', id: 'message-count' });
    this.tone = h('select', null, h('option', { value: 'info' }, 'Info'), h('option', { value: 'warning' }, 'Warning'));
    this.until = h('input', { type: 'datetime-local' });
    this.postButton = h('button', { class: 'button primary', type: 'submit' }, 'Post');
    this.removeButton = h('button', { class: 'button danger', type: 'button', onclick: () => this.remove() }, 'Remove');
    this.status = h('span', { class: 'editor-status', role: 'status' });
    this.badge = h('span');
    this.shown = h('div', { class: 'operation' });
    const field = (label, control) => h('label', { class: 'editor-field' }, label, control);
    this.node = h(
      'section',
      { class: 'card' },
      h('header', { class: 'card-head' }, h('h2', null, 'Launcher message'), this.badge),
      this.shown,
      h(
        'form',
        { class: 'editor message-editor', onsubmit: (event) => { event.preventDefault(); this.post(); } },
        field(h('span', { class: 'message-label' }, h('span', null, 'New message (Markdown)'), this.count), this.text),
        h(
          'div',
          { class: 'editor-row' },
          field(h('span', null, 'Tone'), this.tone),
          field(h('span', null, `Show until (optional, your time: ${zone})`), this.until),
        ),
        h('div', { class: 'editor-actions' }, this.postButton, this.removeButton, this.status),
      ),
    );
    document.getElementById('body').before(this.node);
    this.counted();
  },

  /** The message shown now, and the buttons that depend on it. */
  show() {
    const message = this.current;
    const tone = message && (message.tone === 'warning' ? 'Warning' : 'Info');
    this.badge.replaceChildren(message ? badge(message.tone === 'warning' ? 'warning' : 'accent', `Showing · ${tone}`) : badge(null, 'None'));
    const about = h(
      'p',
      null,
      'Launchers show this on their Play page until it ends or is removed. A new post replaces it, and players who closed the old one see the new one. The launcher renders simple Markdown: headings, bold, italic, ',
      h('code', null, 'code'),
      ', links, lists and ',
      h('code', null, '---'),
      '.',
    );
    if (message) {
      const until = message.ends_at ? `until ${dateTime.format(new Date(message.ends_at))}` : 'until removed';
      this.shown.replaceChildren(
        about,
        h('pre', { class: 'message-text' }, message.markdown),
        h('p', { class: 'message-meta' }, `${tone} · posted by ${message.posted_by}, ${dateTime.format(new Date(message.posted_at))} · shows ${until}`),
        h('div', { class: 'editor-actions' }, h('button', { class: 'button', type: 'button', onclick: () => this.edit() }, 'Copy to the form')),
      );
    } else {
      this.shown.replaceChildren(about, h('p', { class: 'message-meta' }, 'No message: launchers show none.'));
    }
    this.postButton.disabled = this.busy;
    this.removeButton.disabled = this.busy || !message;
  },

  counted() {
    this.count.textContent = `${integer.format(this.text.value.length)} / ${integer.format(this.maxLength)}`;
  },

  say(text, tone) {
    this.status.textContent = text;
    this.status.dataset.tone = tone || '';
  },

  /** The message shown now into the form, to post a changed one. */
  edit() {
    const message = this.current;
    if (!message) return;
    this.text.value = message.markdown;
    this.tone.value = message.tone;
    this.until.value = message.ends_at ? localInput(message.ends_at) : '';
    this.counted();
    this.text.focus();
  },

  async post() {
    this.busy = true;
    this.say('Posting…');
    this.show();
    try {
      // The field is the admin's local time; the server takes UTC.
      const until = this.until.value;
      const form = { markdown: this.text.value, tone: this.tone.value, ends_at: until ? new Date(until).toISOString() : null };
      const state = await send('POST', '/admin/api/settings/launcher-message', form);
      this.current = state.current;
      this.text.value = '';
      this.tone.value = 'info';
      this.until.value = '';
      this.counted();
      this.say('Posted: launchers show it from their next check.', 'good');
    } catch (error) {
      this.say(error.message, 'critical');
    }
    this.busy = false;
    this.show();
  },

  async remove() {
    if (!window.confirm('Remove the message? Launchers then show none.')) return;
    this.busy = true;
    this.show();
    try {
      const state = await send('DELETE', '/admin/api/settings/launcher-message');
      this.current = state.current;
      this.say('Removed.', 'good');
    } catch (error) {
      this.say(error.message, 'critical');
    }
    this.busy = false;
    this.show();
  },
};

/** The HD texture pack the launcher's Extras page offers (docs/profiles.md,
 * "Texture pack"). Like the launcher's message, its card stays out of the
 * polled page. None on a server without profiles. */
const texturePack = {
  node: null,
  current: null, // The pack launchers offer now, or null.
  busy: false,

  load(state) {
    if (!state) {
      if (this.node) this.node.remove();
      this.node = null;
      return;
    }
    if (!this.node) this.build();
    this.current = state.current;
    this.show();
  },

  build() {
    const text = (attributes) => h('input', { type: 'text', required: true, autocomplete: 'off', spellcheck: 'false', ...attributes });
    this.fields = {
      name: text({ maxlength: '80', placeholder: 'HD texture pack' }),
      author: text({ maxlength: '80' }),
      author_page: text({ type: 'url', maxlength: '1000', required: false, placeholder: 'https://www.youtube.com/@…' }),
      link: text({ type: 'url', maxlength: '1000', placeholder: 'https://drive.google.com/file/d/…/view' }),
      file_name: text({ maxlength: '80', value: 'R4Q.zip' }),
      bytes: text({ type: 'number', min: '1', step: '1' }),
      sha256: text({ minlength: '64', maxlength: '64', pattern: '[0-9A-Fa-f]{64}' }),
    };
    this.setButton = h('button', { class: 'button primary', type: 'submit' }, 'Offer it');
    this.removeButton = h('button', { class: 'button danger', type: 'button', onclick: () => this.remove() }, 'Remove');
    this.status = h('span', { class: 'editor-status', role: 'status' });
    this.badge = h('span');
    this.shown = h('div', { class: 'operation' });
    const field = (label, control) => h('label', { class: 'editor-field' }, h('span', null, label), control);
    const row = (...fields) => h('div', { class: 'editor-row' }, ...fields);
    this.node = h(
      'section',
      { class: 'card' },
      h('header', { class: 'card-head' }, h('h2', null, 'Texture pack'), this.badge),
      this.shown,
      h(
        'form',
        { class: 'editor message-editor', onsubmit: (event) => { event.preventDefault(); this.set(); } },
        row(field('Name', this.fields.name), field('Originally made by', this.fields.author)),
        field('The author\'s page (optional: a channel or website the launcher links to)', this.fields.author_page),
        field('Link (Google Drive sharing link, or the file\'s https address)', this.fields.link),
        row(field('File name', this.fields.file_name), field('Size in bytes', this.fields.bytes)),
        field('SHA-256 (sha256sum R4Q.zip)', this.fields.sha256),
        h('div', { class: 'editor-actions' }, this.setButton, this.removeButton, this.status),
      ),
    );
    document.getElementById('body').before(this.node);
  },

  /** The pack offered now, and the buttons that depend on it. */
  show() {
    const pack = this.current;
    this.badge.replaceChildren(pack ? badge('accent', 'Offered') : badge(null, 'None'));
    const about = h(
      'p',
      null,
      "Recharged 1.2.12's launcher offers this pack on its Extras page and downloads it from its author's own link. This server keeps no copy. A file with another size or SHA-256 is refused, so enter the new ones when the author changes the file.",
    );
    if (pack) {
      this.shown.replaceChildren(
        about,
        h('p', null, h('strong', null, pack.name), ' by ', pack.author_page ? h('a', { href: pack.author_page, target: '_blank', rel: 'noreferrer' }, pack.author) : pack.author, ` · ${pack.file_name} · ${bytes(pack.bytes)} · `, h('a', { href: pack.page, target: '_blank', rel: 'noreferrer' }, 'Open its page')),
        h('pre', { class: 'message-text' }, pack.sha256),
        h('p', { class: 'message-meta' }, `Set by ${pack.posted_by}, ${dateTime.format(new Date(pack.posted_at))}`),
        h('div', { class: 'editor-actions' }, h('button', { class: 'button', type: 'button', onclick: () => this.edit() }, 'Copy to the form')),
      );
    } else {
      this.shown.replaceChildren(about, h('p', { class: 'message-meta' }, 'No pack: launchers offer none.'));
    }
    this.setButton.disabled = this.busy;
    this.removeButton.disabled = this.busy || !pack;
  },

  say(text, tone) {
    this.status.textContent = text;
    this.status.dataset.tone = tone || '';
  },

  /** The pack offered now into the form, to set a changed one. */
  edit() {
    if (!this.current) return;
    for (const [name, input] of Object.entries(this.fields)) input.value = this.current[name] ?? '';
    this.fields.name.focus();
  },

  async change(method, form, done) {
    this.busy = true;
    this.say('');
    this.show();
    try {
      const state = await send(method, '/admin/api/settings/texture-pack', form);
      this.current = state.current;
      this.say(done, 'good');
    } catch (error) {
      this.say(error.message, 'critical');
    }
    this.busy = false;
    this.show();
  },

  set() {
    const form = Object.fromEntries(Object.entries(this.fields).map(([name, input]) => [name, input.value]));
    form.bytes = Number(form.bytes);
    return this.change('POST', form, 'Set: launchers offer it from their next check.');
  },

  remove() {
    if (!window.confirm('Remove the texture pack? Launchers then offer none.')) return undefined;
    return this.change('DELETE', undefined, 'Removed.');
  },
};

/** An RFC 3339 time as a datetime-local field's value, in the browser's time
 * zone: `2026-11-21T22:00`. */
function localInput(iso) {
  const at = new Date(iso);
  const two = (value) => String(value).padStart(2, '0');
  return `${at.getFullYear()}-${two(at.getMonth() + 1)}-${two(at.getDate())}T${two(at.getHours())}:${two(at.getMinutes())}`;
}

// --- Maintenance ---------------------------------------------------------

/** The games online keep their totals (docs/gamestats2.md, "Seasons"). */
function onlineWarning(online) {
  if (!online) return null;
  return warningNote(
    `${count(online)} ${online === 1 ? 'game is' : 'games are'} online now. `,
    'A game keeps its totals until it logs in again, and its next match puts them back. Wipe when no one is online.',
  );
}

function renderMaintenance(data, now) {
  if (!data.content) return [unreachable(data.error)];
  const boards = data.content.leaderboards;
  const empty = boards.entries + boards.past_entries === 0;
  return [
    maintenanceCard(data.content.daily, now),
    h(
      'section',
      { class: 'tiles', 'aria-label': 'What a wipe deletes' },
      tile('Entries', count(boards.entries), 'Every board, as it stands'),
      tile('Past seasons', count(boards.past_entries), 'Final standings kept'),
      tile('Players', count(boards.players), 'With a score in either'),
      tile('Online now', count(boards.online), 'Games that keep their totals'),
    ),
    h(
      'section',
      { class: 'card danger-zone' },
      h('header', { class: 'card-head' }, h('h2', null, 'Wipe all leaderboards'), h('p', null, 'Asks twice · cannot be undone')),
      h(
        'div',
        { class: 'operation' },
        h('p', null, 'Deletes every score on every board (season, striker of the day, friends and the alternate boards) and the final standings kept from past seasons. Profiles, matches and rule sets stay.'),
        h('p', null, 'Each game then finds no score of its own when it logs in, and starts again from 0.'),
        onlineWarning(boards.online),
        h(
          'div',
          { class: 'editor-actions' },
          h('button', { class: 'button destroy', type: 'button', disabled: empty || wipe.busy, onclick: () => wipe.ask() }, 'Wipe all leaderboards…'),
          wipe.result
            ? h('span', { class: 'editor-status', role: 'status', 'data-tone': wipe.result[1] }, wipe.result[0])
            : empty && h('span', { class: 'editor-status', role: 'status' }, 'Nothing to wipe: the boards are empty.'),
        ),
      ),
    ),
  ];
}

/** What each task of the daily maintenance did, as the runs' table says it. */
const MAINTENANCE_TASKS = {
  settle_idle: (n) => `${integer.format(n)} quiet ${n === 1 ? 'match' : 'matches'} settled`,
  join_split: (n) => `${integer.format(n)} split ${n === 1 ? 'match' : 'matches'} joined`,
  expired_sessions: (n) => `${integer.format(n)} expired ${n === 1 ? 'session' : 'sessions'} deleted`,
  orphan_replay_files: (n) => `${integer.format(n)} unlisted replay ${n === 1 ? 'file' : 'files'} deleted`,
  missing_replay_files: (n) => `${integer.format(n)} listed replay ${n === 1 ? 'file' : 'files'} missing`,
  old_runs: (n) => `${integer.format(n)} old ${n === 1 ? 'run' : 'runs'} forgotten`,
};

/** The daily maintenance: when it runs and what its last runs did, with
 * Run now. */
function maintenanceCard(maintenance, now) {
  const subtitle = maintenance.at
    ? `Every day at ${maintenance.at}${maintenance.next_at ? ` · next ${dateTime.format(new Date(maintenance.next_at))}` : ''}`
    : 'Off: MAINTENANCE_AT is off';
  const running = maintenance.running;
  // The run going on shows in its row.
  const tools = h(
    'div',
    { class: 'editor-actions' },
    h(
      'button',
      { class: 'button', type: 'button', disabled: running || maintenanceRun.busy, onclick: () => maintenanceRun.start() },
      'Run now',
    ),
    maintenanceRun.failed && h('span', { class: 'editor-status', role: 'status', 'data-tone': 'critical' }, maintenanceRun.failed),
  );
  const done = (run) => {
    const parts = [];
    for (const task of run.tasks) {
      if (task.error) {
        parts.push(h('span', { class: 'badge', 'data-tone': 'critical', title: task.error }, `${task.task} failed`));
      } else if (task.task === 'vacuum') {
        parts.push(task.bytes > 0 ? `vacuumed, ${bytes(task.bytes)} freed` : 'vacuumed');
      } else if (task.count > 0) {
        const text = MAINTENANCE_TASKS[task.task] ? MAINTENANCE_TASKS[task.task](task.count) : `${task.task}: ${task.count}`;
        parts.push(task.bytes > 0 ? `${text} (${bytes(task.bytes)})` : text);
      }
    }
    if (!run.finished_at) {
      parts.unshift(running && run === maintenance.runs[0] ? badge('accent', 'Running') : badge('warning', 'Unfinished'));
    }
    return parts.flatMap((part, index) => (index ? [' · ', part] : [part]));
  };
  return card(
    'Daily maintenance',
    subtitle,
    table(
      [
        { label: 'Ran', cell: (run) => [ago(run.started_at, now), run.started_by && h('span', { class: 'sub' }, `By ${run.started_by}`)] },
        {
          label: 'Took',
          num: true,
          cell: (run) => (run.finished_at ? duration((Date.parse(run.finished_at) - Date.parse(run.started_at)) / 1000) : '—'),
        },
        { label: 'Size after', num: true, cell: (run) => (run.size_bytes == null ? '—' : bytes(run.size_bytes)) },
        { label: 'What it did', class: 'wrap', cell: done },
      ],
      maintenance.runs,
      'No runs yet.',
    ),
    tools,
  );
}

/** Starting the daily maintenance now, for an owner: it goes on after the
 * answer, and the polled page shows it running and then what it did. */
const maintenanceRun = {
  busy: false,
  failed: null, // Why the last attempt failed.

  async start() {
    this.busy = true;
    this.failed = null;
    render(lastData);
    try {
      await send('POST', '/admin/api/maintenance/run');
    } catch (error) {
      this.failed = error.message;
    }
    this.busy = false;
    poll();
  },
};

/** Wiping the leaderboards, in two asks: the button arms it on the server,
 * then the dialog sends back its token with the phrase typed out. The dialog
 * stays out of the polled page, so typing survives each refresh. */
const wipe = {
  dialog: null,
  asked: null, // The server's answer to the first ask, while the dialog is open.
  busy: false,
  result: null, // [text, tone] of the last attempt.

  async ask() {
    this.busy = true;
    this.result = null;
    render(lastData);
    try {
      this.asked = await send('POST', '/admin/api/maintenance/wipe-leaderboards');
      this.open();
    } catch (error) {
      this.result = [error.message, 'critical'];
    }
    this.busy = false;
    render(lastData);
  },

  open() {
    const { phrase, expires_at: expiresAt, impact } = this.asked;
    const input = h('input', { type: 'text', autocomplete: 'off', autocapitalize: 'off', spellcheck: 'false', 'aria-describedby': 'wipe-expires' });
    const confirm = h('button', { class: 'button destroy', type: 'submit', disabled: true }, 'Wipe leaderboards');
    input.addEventListener('input', () => {
      confirm.disabled = input.value.trim() !== phrase;
    });
    const form = h(
      'form',
      { onsubmit: (event) => { event.preventDefault(); this.confirm(input.value, confirm); } },
      h('h2', { id: 'wipe-title' }, 'Wipe all leaderboards?'),
      h(
        'p',
        null,
        'This deletes ',
        h('strong', null, plural(impact.entries, 'entry', 'entries')),
        ` of ${plural(impact.players, 'player', 'players')} on every board, and `,
        h('strong', null, plural(impact.past_entries, 'row', 'rows')),
        ' kept from past seasons. It cannot be undone.',
      ),
      onlineWarning(impact.online),
      h('label', { class: 'editor-field' }, h('span', null, 'Type ', h('code', null, phrase), ' to confirm'), input),
      h('p', { class: 'confirm-expires', id: 'wipe-expires' }, `This confirmation expires at ${clock.format(new Date(expiresAt))}.`),
      h(
        'div',
        { class: 'editor-actions' },
        h('button', { class: 'button', type: 'button', onclick: () => this.dialog.close() }, 'Cancel'),
        confirm,
      ),
    );
    if (!this.dialog) {
      this.dialog = h('dialog', { class: 'confirm', 'aria-labelledby': 'wipe-title' });
      this.dialog.addEventListener('close', () => {
        this.asked = null;
      });
      document.body.append(this.dialog);
    }
    this.dialog.replaceChildren(form);
    this.dialog.showModal();
    input.focus();
  },

  async confirm(phrase, button) {
    button.disabled = true;
    const { token } = this.asked;
    try {
      const wiped = await send('POST', '/admin/api/maintenance/wipe-leaderboards/confirm', { token, phrase });
      this.result = [`Wiped ${plural(wiped.scores, 'entry', 'entries')} and ${plural(wiped.past_scores, 'row', 'rows')} of past seasons.`, 'good'];
    } catch (error) {
      this.result = [error.message, 'critical'];
    }
    this.dialog.close();
    poll();
  },
};

// --- A profile's player ----------------------------------------------------

/** The Recharged player a profile plays for, with every profile of theirs,
 * and the owner's tools for players with more than one: link this profile
 * to another player, unlink it, merge another player into this one. */
function playerCard(profile) {
  const player = profile.player;
  const tools = [
    h('button', { class: 'button', type: 'button', onclick: () => playerTools.openLink(profile) }, 'Link WFC profile…'),
  ];
  if (player) {
    tools.push(h('button', { class: 'button', type: 'button', onclick: () => playerTools.unlink(profile) }, 'Unlink'));
    tools.push(h('button', { class: 'button', type: 'button', onclick: () => playerTools.openMerge(player) }, 'Keep this player and merge another…'));
  }
  if (profile.ban) {
    tools.push(h('button', { class: 'button', type: 'button', onclick: () => playerTools.liftBan(profile) }, 'Lift ban…'));
  }
  tools.push(h('button', { class: 'button destroy', type: 'button', onclick: () => playerTools.askDelete(profile) }, 'Delete and ban player…'));
  const result = playerTools.result && h('p', { class: 'tile-sub', 'data-tone': playerTools.result[1] }, playerTools.result[0]);
  const ban = profile.ban
    && warningNote(`Its console is banned: banned as ${profile.ban.name} by ${profile.ban.banned_by}, ${clock.format(new Date(profile.ban.banned_at))} (ban #${profile.ban.ban_id}). NAS and GPCM refuse every Mii on it.`);
  const body = player
    ? [
        h('p', null, h('strong', null, player.name), ` · player #${player.player_id}`, player.discord ? ` · Discord ${player.discord}` : ''),
        table(
          [
            { label: 'WFC profile', cell: (p) => [h('a', { href: playerPath(p.profile_id) }, p.mii_name || 'Unnamed'), h('span', { class: 'sub' }, `Profile ${p.profile_id}`)] },
            { label: 'Release', cell: (p) => p.release },
          ],
          player.profiles,
          'No profiles.',
        ),
        ban,
        result,
      ]
    : [h('p', { class: 'sub' }, 'No Recharged player has proved this profile theirs.'), ban, result];
  return card('Recharged player', 'Linked WFC profiles share one leaderboard row per season or day. In the game, the row shows the highest-scoring profile’s Mii name, not the Recharged player name.', body, tools);
}

/** Linking a profile to a player, unlinking it, merging two players,
 * deleting and banning one (the last two in two asks, as the leaderboard
 * wipe) and lifting a ban. The dialogs stay out of the polled page, so typing
 * survives each refresh. */
const playerTools = {
  dialog: null,
  result: null, // [text, tone] of the last action.

  show(title, ...content) {
    if (!this.dialog) {
      this.dialog = h('dialog', { class: 'confirm', 'aria-labelledby': 'player-tools-title' });
      document.body.append(this.dialog);
    }
    this.dialog.replaceChildren(h('form', { method: 'dialog' }, h('h2', { id: 'player-tools-title' }, title), ...content));
    if (!this.dialog.open) this.dialog.showModal();
  },

  done(text, tone) {
    this.result = [text, tone];
    if (this.dialog && this.dialog.open) this.dialog.close();
    poll();
  },

  playerInput() {
    return h('input', { type: 'number', min: '1', step: '1', inputmode: 'numeric', autocomplete: 'off', required: true });
  },

  /** Link a profile with another WFC profile of the same person (by its
   * profile number, as on its page; a player is made for both when neither
   * has one), or to a player by their number. */
  openLink(profile) {
    const input = this.playerInput();
    const kinds = [
      { key: 'profile', label: 'Combine two WFC profiles', field: 'Other WFC profile number', about: 'Find this number under the other profile’s Mii name. Both WFC profiles are kept and assigned to the same Recharged player. If either already has a player, that player is kept. If neither does, a player is created using this profile’s Mii name (or the other Mii name if this one is blank). If they belong to different players, cancel and use “Keep this player and merge another…” on the player you want to keep.' },
      { key: 'player', label: 'Assign to a Recharged player', field: 'Recharged player number to assign this profile to', about: `Only WFC profile #${profile.profile_id} moves to the player entered below. Its previous Recharged player, if any, is not deleted, and their other profiles do not move. Find the destination player number in the Recharged player card (player #…).` },
    ];
    let kind = kinds[0];
    const field = h('span', null, kind.field);
    const about = h('p', null, kind.about);
    const buttons = kinds.map((choice) =>
      h('button', {
        type: 'button',
        'aria-pressed': String(choice === kind),
        onclick: () => {
          kind = choice;
          buttons.forEach((button, index) => button.setAttribute('aria-pressed', String(kinds[index] === kind)));
          field.textContent = kind.field;
          about.textContent = kind.about;
          input.focus();
        },
      }, choice.label),
    );
    const submit = h('button', { class: 'button', type: 'submit' }, 'Link WFC profile');
    submit.addEventListener('click', async (event) => {
      event.preventDefault();
      const number = Number(input.value);
      if (!Number.isInteger(number) || number < 1) return;
      const path = `/admin/api/wfc-profiles/${profile.profile_id}/player`;
      try {
        if (kind.key === 'profile') {
          const paired = await send('PUT', path, { profile_id: number });
          this.done(`WFC profiles #${profile.profile_id} and #${number} are both kept and linked to ${paired.created ? 'new' : 'existing'} Recharged player ${paired.name} (#${paired.player_id}). Their leaderboard rows are combined per season or day; the game shows the highest-scoring profile’s Mii name.`, 'good');
        } else {
          await send('PUT', path, { player_id: number });
          this.done(`WFC profile #${profile.profile_id} is now linked to Recharged player #${number}. No WFC profiles or Recharged players were deleted.`, 'good');
        }
      } catch (error) {
        this.done(error.message, 'critical');
      }
    });
    this.show(
      `Link WFC profile #${profile.profile_id} (${profile.mii_name || 'Unnamed'})`,
      h('p', null, 'No WFC profile is deleted. Profiles linked to the same Recharged player have their points, wins and losses added into one leaderboard row per season or day.'),
      h('p', null, 'Leaderboard name in the game: the highest-scoring profile’s Mii name is shown, regardless of which profile you start from; your own combined row keeps your own Mii. Linking does not let you choose the displayed name.'),
      h('div', { class: 'segmented', role: 'group', 'aria-label': 'Link with' }, buttons),
      about,
      h('label', { class: 'editor-field' }, field, input),
      h('div', { class: 'editor-actions' }, h('button', { class: 'button', type: 'button', onclick: () => this.dialog.close() }, 'Cancel'), submit),
    );
    input.focus();
  },

  liftBan(profile) {
    const ban = profile.ban;
    const submit = h('button', { class: 'button', type: 'submit' }, 'Lift ban');
    submit.addEventListener('click', async (event) => {
      event.preventDefault();
      try {
        await send('DELETE', `/admin/api/bans/${ban.ban_id}`);
        this.done(`Ban #${ban.ban_id} (${ban.name}) is lifted.`, 'good');
      } catch (error) {
        this.done(error.message, 'critical');
      }
    });
    this.show(
      `Lift the ban of ${ban.name}?`,
      h('p', null, 'Every console and Discord account of this ban can play again. A Discord sign-in makes a new Recharged player; what the delete removed stays gone.'),
      h('div', { class: 'editor-actions' }, h('button', { class: 'button', type: 'button', onclick: () => this.dialog.close() }, 'Cancel'), submit),
    );
  },

  async unlink(profile) {
    const submit = h('button', { class: 'button destroy', type: 'submit' }, 'Unlink');
    submit.addEventListener('click', async (event) => {
      event.preventDefault();
      try {
        await send('PUT', `/admin/api/wfc-profiles/${profile.profile_id}/player`, { player_id: null });
        this.done(`Profile ${profile.profile_id} plays for nobody now.`, 'good');
      } catch (error) {
        this.done(error.message, 'critical');
      }
    });
    this.show(
      `Unlink ${profile.mii_name || 'this profile'}?`,
      h('p', null, `It stops counting for ${profile.player.name}. A launcher that proves it again links it again.`),
      h('div', { class: 'editor-actions' }, h('button', { class: 'button', type: 'button', onclick: () => this.dialog.close() }, 'Cancel'), submit),
    );
  },

  openMerge(into) {
    const input = this.playerInput();
    const next = h('button', { class: 'button', type: 'submit' }, 'Review merge');
    next.addEventListener('click', async (event) => {
      event.preventDefault();
      const from = Number(input.value);
      if (!Number.isInteger(from) || from < 1) return;
      try {
        const asked = await send('POST', '/admin/api/players/merge', { from, into: into.player_id });
        this.confirmMerge(asked, from, into);
      } catch (error) {
        this.done(error.message, 'critical');
      }
    });
    this.show(
      `Keep ${into.name} (player #${into.player_id})`,
      h('p', null, h('strong', null, 'Player kept: '), `${into.name} (#${into.player_id}). This Recharged player and their name remain.`),
      h('p', null, 'Enter the other Recharged player to remove. Their WFC profiles, sets, friends and chats move to the player above; their launchers stay signed in as that player. No WFC profiles are deleted. You will review both players before confirming.'),
      h('p', null, 'The combined leaderboard row uses the highest-scoring WFC profile’s Mii name, not necessarily the name of the Recharged player kept. In the game, your own combined row keeps your own Mii.'),
      h('label', { class: 'editor-field' }, h('span', null, 'Recharged player number to remove'), input),
      h('div', { class: 'editor-actions' }, h('button', { class: 'button', type: 'button', onclick: () => this.dialog.close() }, 'Cancel'), next),
    );
    input.focus();
  },

  confirmMerge(asked, from, into) {
    const { phrase, expires_at: expiresAt, impact, token } = asked;
    const input = h('input', { type: 'text', autocomplete: 'off', autocapitalize: 'off', spellcheck: 'false' });
    const confirm = h('button', { class: 'button destroy', type: 'submit', disabled: true }, `Remove player #${impact.from.player_id} and merge`);
    input.addEventListener('input', () => {
      confirm.disabled = input.value.trim() !== phrase;
    });
    confirm.addEventListener('click', async (event) => {
      event.preventDefault();
      confirm.disabled = true;
      try {
        await send('POST', '/admin/api/players/merge/confirm', { from, into: into.player_id, token, phrase: input.value.trim() });
        this.done(`Kept ${impact.into.name} (player #${impact.into.player_id}). Removed ${impact.from.name} (player #${impact.from.player_id}) and moved their WFC profiles and data to the kept player. No WFC profiles were deleted. The game’s leaderboard shows the highest-scoring profile’s Mii name.`, 'good');
      } catch (error) {
        this.done(error.message, 'critical');
      }
    });
    const kinds = (side) => (side.signs_in_with.length ? side.signs_in_with.join(', ') : 'no account');
    this.show(
      'Confirm which Recharged player stays',
      h('p', null, h('strong', null, 'Keep: '), `${impact.into.name} (player #${impact.into.player_id}, ${kinds(impact.into)}). This player and their name remain.`),
      h('p', null, h('strong', null, 'Remove: '), `${impact.from.name} (player #${impact.from.player_id}, ${kinds(impact.from)}). This Recharged player is deleted after their data moves to ${impact.into.name} (#${impact.into.player_id}).`),
      h('p', null, h('strong', null, 'Leaderboard: '), 'WFC profiles are kept, with points, wins and losses combined per season or day. In the game, the row shows the highest-scoring profile’s Mii name, not necessarily the kept player’s name; your own combined row keeps your own Mii.'),
      h('ul', null,
        h('li', null, plural(impact.profiles, 'WFC profile', 'WFC profiles'), ' and ', plural(impact.matches, 'set', 'sets'), ` move to ${impact.into.name} (#${impact.into.player_id})`),
        h('li', null, plural(impact.friends, 'friend', 'friends'), ` move to ${impact.into.name} (#${impact.into.player_id})`),
        impact.between ? h('li', null, plural(impact.between, 'set', 'sets'), ' between these two players are deleted (a player cannot play themselves)') : null,
        h('li', null, impact.identities.length
          ? `${impact.from.name}’s ${impact.identities.join(', ')} sign-in accounts move to ${impact.into.name}. Any other sign-in accounts of the removed player are deleted.`
          : `${impact.from.name}’s sign-in accounts, if any, are deleted; ${impact.into.name} already has an account of each kind.`),
      ),
      warningNote('This cannot be undone.'),
      h('label', { class: 'editor-field' }, h('span', null, 'Type ', h('code', null, phrase), ' to confirm'), input),
      h('p', { class: 'confirm-expires' }, `This confirmation expires at ${clock.format(new Date(expiresAt))}.`),
      h('div', { class: 'editor-actions' }, h('button', { class: 'button', type: 'button', onclick: () => this.dialog.close() }, 'Cancel'), confirm),
    );
    input.focus();
  },

  /** The first ask: what deleting the profile's player would remove. */
  async askDelete(profile) {
    try {
      const asked = await send('POST', '/admin/api/players/delete', { profile_id: profile.profile_id });
      this.confirmDelete(asked, profile);
    } catch (error) {
      this.done(error.message, 'critical');
    }
  },

  confirmDelete(asked, profile) {
    const { phrase, expires_at: expiresAt, impact, token } = asked;
    const player = impact.player;
    const input = h('input', { type: 'text', autocomplete: 'off', autocapitalize: 'off', spellcheck: 'false' });
    const confirm = h('button', { class: 'button destroy', type: 'submit', disabled: true }, player ? `Delete and ban player #${player.player_id}` : 'Delete its data and ban its console');
    input.addEventListener('input', () => {
      confirm.disabled = input.value.trim() !== phrase;
    });
    confirm.addEventListener('click', async (event) => {
      event.preventDefault();
      confirm.disabled = true;
      try {
        const deleted = await send('POST', '/admin/api/players/delete/confirm', { profile_id: profile.profile_id, token, phrase: input.value.trim() });
        const rows = `${plural(deleted.scores, 'board row', 'board rows')}, ${plural(deleted.past_scores, 'past-season row', 'past-season rows')} and ${plural(deleted.online_matches, 'online match', 'online matches')}`;
        const banned = `${plural(deleted.consoles, 'console is', 'consoles are')} banned (ban #${deleted.ban_id})`;
        this.done(deleted.player
          ? `Deleted Recharged player ${deleted.player.name} (#${deleted.player.player_id}) with ${plural(deleted.sets, 'set', 'sets')}, and ${rows} of their WFC profiles. Their ${banned}.`
          : `Deleted ${rows} of WFC profile #${profile.profile_id}. Its ${banned}.`, 'good');
      } catch (error) {
        this.done(error.message, 'critical');
      }
    });
    const profiles = impact.profiles.map((p) => `${p.mii_name || 'Unnamed'} (#${p.profile_id}, ${p.release})`).join(', ');
    const kinds = player && (player.signs_in_with.length ? player.signs_in_with.join(', ') : 'no account');
    this.show(
      player ? `Delete and ban ${player.name} (player #${player.player_id})?` : `Delete the data of ${profile.mii_name || 'this profile'} and ban its console?`,
      player
        ? h('p', null, h('strong', null, 'Recharged player: '), `${player.name} (#${player.player_id}, ${kinds}) is deleted with their sign-ins and launcher sessions (their launchers are signed out), friends, chats and search.`)
        : h('p', null, 'No Recharged player plays this profile: only its own data goes.'),
      h('p', null, h('strong', null, player ? 'Their WFC profiles: ' : 'WFC profile: '), profiles),
      h('ul', null,
        h('li', null, plural(impact.scores, 'row', 'rows'), ' on every board and ', plural(impact.past_scores, 'row', 'rows'), ' of past seasons and days'),
        h('li', null, plural(impact.online_matches, 'online match', 'online matches'), ' they reported, also gone from their opponents’ records'),
        player ? h('li', null, plural(impact.sets, 'set', 'sets'), ', also gone from their opponents’ history') : null,
        player ? h('li', null, plural(impact.friends, 'friend entry', 'friend entries'), ' (both ways)') : null,
        h('li', null, plural(impact.mii_friends, 'Mii friend entry', 'Mii friend entries'), ' of these profiles'),
      ),
      h('p', null, h('strong', null, 'Banned: '), plural(impact.consoles, 'console', 'consoles'), ' (NAS and GPCM refuse every Mii on them)', player ? [' and ', plural(impact.identities, 'Discord account', 'Discord accounts'), ' (they make no new player)'] : null, '. The WFC profiles stay, marked banned; the profile’s page lifts the ban.'),
      impact.online
        ? warningNote(`${plural(impact.online, 'of these profiles is', 'of these profiles are')} logged in now. `, 'Their games are disconnected from this server.')
        : null,
      warningNote('This cannot be undone.'),
      h('label', { class: 'editor-field' }, h('span', null, 'Type ', h('code', null, phrase), ' to confirm'), input),
      h('p', { class: 'confirm-expires' }, `This confirmation expires at ${clock.format(new Date(expiresAt))}.`),
      h('div', { class: 'editor-actions' }, h('button', { class: 'button', type: 'button', onclick: () => this.dialog.close() }, 'Cancel'), confirm),
    );
    input.focus();
  },
};

// --- API keys ------------------------------------------------------------

const regionNames = new Intl.DisplayNames(undefined, { type: 'region' });

/** A country's name, from its two letters. */
function regionName(code) {
  try {
    return regionNames.of(code) || code;
  } catch {
    // Not a region the browser knows: the letters alone.
    return code;
  }
}

function countryCell(code) {
  if (!code) return '—';
  return `${regionName(code)} (${code})`;
}

const KEY_STATES = {
  active: ['good', 'Active'],
  expired: [null, 'Expired'],
  revoked: ['critical', 'Revoked'],
};

/** The API keys page: the form for a new key above the polled page, then
 * a card per key with the addresses it came from. */
function renderKeys(data, now) {
  if (!data.content) return [unreachable(data.error)];
  const content = data.content;
  newKey.load(content);
  const keys = content.keys;
  const active = keys.filter((key) => key.state === 'active');
  const addresses = new Set(keys.flatMap((key) => key.addresses.map((address) => address.address)));
  return [
    !content.replays &&
      warningNote('This server keeps no replays (REPLAYS is off): keys with Replays get none.'),
    h(
      'section',
      { class: 'tiles', 'aria-label': 'The keys' },
      tile('Active keys', count(active.length), `${count(keys.length)} made`),
      tile('Requests', count(keys.reduce((sum, key) => sum + key.requests, 0)), 'With any key'),
      tile('Downloads', count(keys.reduce((sum, key) => sum + key.downloads, 0)), 'Replay files'),
      tile('Addresses', count(addresses.size), 'That used a key'),
    ),
    ...(keys.length ? keys.map((key) => keyCard(key, now)) : [card('Keys', null, h('p', { class: 'empty' }, 'No key yet: make one above.'))]),
  ];
}

function keyCard(key, now) {
  const [tone, state] = KEY_STATES[key.state] || [null, key.state];
  const countries = [...new Set(key.addresses.map((address) => address.country).filter(Boolean))];
  const facts = [
    `Made by ${key.created_by}, ${dateTime.format(new Date(key.created_at))}`,
    key.expires_at ? `${key.state === 'expired' ? 'Expired' : 'Expires'} ${dateTime.format(new Date(key.expires_at))}` : 'Never expires',
    key.revoked_at && `Revoked by ${key.revoked_by}, ${dateTime.format(new Date(key.revoked_at))}`,
  ].filter(Boolean);
  const columns = [
    { label: 'Address', cell: (row) => h('code', null, row.address) },
    { label: 'Country', cell: (row) => countryCell(row.country) },
    { label: 'First', cell: (row) => ago(row.first_at, now) },
    { label: 'Last', cell: (row) => ago(row.last_at, now) },
    { label: 'Requests', num: true, cell: (row) => count(row.requests) },
    { label: 'Downloads', num: true, cell: (row) => count(row.downloads) },
  ];
  const revoke =
    key.state !== 'revoked' &&
    h('button', { class: 'button danger', type: 'button', disabled: keyRevoke.busy === key.id, onclick: () => keyRevoke.ask(key) }, 'Revoke…');
  return h(
    'section',
    { class: 'card' },
    h(
      'header',
      { class: 'card-head' },
      h('h2', null, key.name),
      badge(tone, state),
    ),
    h(
      'div',
      { class: 'operation' },
      h('p', null, h('code', null, `${key.prefix}…`), ' · ', key.actions.map((action) => actionName(action)).join(', ')),
      key.note && h('p', null, key.note),
      h('p', { class: 'message-meta' }, facts.join(' · ')),
      h(
        'p',
        { class: 'message-meta' },
        key.last_used_at ? ['Last used ', ago(key.last_used_at, now)] : 'Never used',
        ` · ${plural(key.addresses.length, 'address', 'addresses')}`,
        countries.length ? ` · ${countries.map((code) => regionName(code)).join(', ')}` : '',
      ),
      revoke && h('div', { class: 'editor-actions' }, revoke, keyRevoke.result && keyRevoke.result[2] === key.id
        ? h('span', { class: 'editor-status', role: 'status', 'data-tone': keyRevoke.result[1] }, keyRevoke.result[0])
        : null),
    ),
    h('div', { class: 'table-wrap' }, table(columns, key.addresses, 'No request with this key yet.')),
  );
}

/** An action's name, as the form shows it. */
function actionName(id) {
  const action = (newKey.actions || []).find((candidate) => candidate.id === id);
  return action ? action.name : id;
}

/** Revoking a key: for good, after the browser's confirmation. */
const keyRevoke = {
  busy: null, // The key being revoked.
  result: null, // [text, tone, key id] of the last attempt.

  async ask(key) {
    if (!window.confirm(`Revoke the key "${key.name}" (${key.prefix}…)? Its next request is refused, and it cannot work again.`)) return;
    this.busy = key.id;
    this.result = null;
    render(lastData);
    try {
      await send('POST', `/admin/api/keys/${key.id}/revoke`);
      this.result = ['Revoked.', 'good', key.id];
    } catch (error) {
      this.result = [error.message, 'critical', key.id];
    }
    this.busy = null;
    poll();
  },
};

/** The form for a new key. Like the launcher's message, it stays out of the
 * polled page so typing survives each refresh; so does the new key, which
 * the server shows only once. */
const newKey = {
  node: null,
  actions: null,

  load(content) {
    this.actions = content.actions;
    if (!this.node) this.build(content);
  },

  build(content) {
    const zone = Intl.DateTimeFormat().resolvedOptions().timeZone;
    const field = (label, control) => h('label', { class: 'editor-field' }, label, control);
    this.name = h('input', { maxlength: '80', required: true, placeholder: 'Who it is for' });
    this.note = h('input', { maxlength: '500', placeholder: 'What it is for, how to reach them' });
    this.expires = h('input', { type: 'datetime-local' });
    this.checks = content.actions.map((action) =>
      h('input', { type: 'checkbox', value: action.id, checked: true }),
    );
    this.button = h('button', { class: 'button primary', type: 'submit' }, 'Make key');
    this.status = h('span', { class: 'editor-status', role: 'status' });
    this.made = h('div', { class: 'operation key-made', hidden: true });
    this.node = h(
      'section',
      { class: 'card' },
      h('header', { class: 'card-head' }, h('h2', null, 'New key'), h('p', null, 'Shown once · revoke it any time')),
      h(
        'div',
        { class: 'operation' },
        h(
          'p',
          null,
          `A key gives its holder the actions chosen here, over HTTPS, ${content.per_minute} requests a minute at most. The API's reference: `,
          h('a', { href: content.openapi, target: '_blank', rel: 'noopener' }, 'OpenAPI description'),
          '.',
        ),
      ),
      h(
        'form',
        { class: 'editor message-editor', onsubmit: (event) => { event.preventDefault(); this.post(); } },
        h('div', { class: 'editor-row' }, field(h('span', null, 'Name'), this.name), field(h('span', null, 'Note (optional)'), this.note)),
        h(
          'fieldset',
          { class: 'editor-field' },
          h('legend', null, 'Actions'),
          content.actions.map((action, index) =>
            h('label', { class: 'editor-check' }, this.checks[index], h('span', null, h('strong', null, action.name), ` · ${action.about}`)),
          ),
        ),
        field(h('span', null, `Expires (optional, your time: ${zone})`), this.expires),
        h('div', { class: 'editor-actions' }, this.button, this.status),
      ),
      this.made,
    );
    document.getElementById('body').before(this.node);
  },

  say(text, tone) {
    this.status.textContent = text;
    this.status.dataset.tone = tone || '';
  },

  async post() {
    const actions = this.checks.filter((check) => check.checked).map((check) => check.value);
    if (!actions.length) {
      this.say('Choose at least one action.', 'critical');
      return;
    }
    this.button.disabled = true;
    this.say('Making…');
    try {
      const until = this.expires.value;
      const form = {
        name: this.name.value,
        note: this.note.value,
        actions,
        expires_at: until ? new Date(until).toISOString() : null,
      };
      const made = await send('POST', '/admin/api/keys', form);
      this.show(form.name, made.key);
      this.name.value = '';
      this.note.value = '';
      this.expires.value = '';
      this.say('Made.', 'good');
      poll();
    } catch (error) {
      this.say(error.message, 'critical');
    }
    this.button.disabled = false;
  },

  /** The new key, once: the server keeps only its hash. */
  show(name, key) {
    const copy = h('button', { class: 'button', type: 'button' }, 'Copy');
    copy.addEventListener('click', async () => {
      try {
        await navigator.clipboard.writeText(key);
        copy.textContent = 'Copied';
      } catch {
        copy.textContent = 'Select and copy it';
      }
    });
    const forget = h('button', { class: 'button', type: 'button', onclick: () => { this.made.replaceChildren(); this.made.hidden = true; } }, 'Done');
    this.made.hidden = false;
    this.made.replaceChildren(
      warningNote(`The key for ${name}. Copy it now: the server keeps only its hash and cannot show it again.`),
      h('pre', { class: 'message-text' }, key),
      h('div', { class: 'editor-actions' }, copy, forget),
    );
  },
};

// --- Page ----------------------------------------------------------------

function renderNav() {
  const nav = document.getElementById('nav');
  let group;
  for (const target of SECTIONS) {
    if (target.group !== group) {
      group = target.group;
      const owners = SECTIONS.every((other) => other.group !== group || other.owner);
      if (group) nav.append(h('p', { class: 'nav-group', 'data-owner': owners, hidden: owners }, group));
    }
    nav.append(
      h(
        'a',
        {
          class: 'nav-item',
          href: target.path,
          'aria-current': target === section ? 'page' : null,
          'data-owner': target.owner,
          hidden: target.owner,
        },
        icon(target.icon),
        h('span', null, target.name),
      ),
    );
  }
}

function renderViewer(viewer) {
  const label = viewer.name || viewer.email;
  const initials = label
    .split(/[\s@.]+/)
    .filter(Boolean)
    .slice(0, 2)
    .map((part) => part[0].toUpperCase())
    .join('');
  const avatar = h('span', { class: 'avatar', title: viewer.email }, initials);
  if (viewer.picture) {
    const image = h('img', { src: viewer.picture, alt: '', referrerpolicy: 'no-referrer' });
    image.addEventListener('error', () => avatar.replaceChildren(initials));
    avatar.replaceChildren(image);
  }
  document.getElementById('viewer').replaceChildren(avatar, h('span', { class: 'viewer-email' }, viewer.email));
  for (const item of document.querySelectorAll('#nav [data-owner]')) item.hidden = !viewer.owner;
}

/** The running version in the bar that stays on screen, for a look after an update. */
function renderVersion(data) {
  document.getElementById('server-version').textContent = `Version ${data.server.version}`;
}

function renderFooter(data, now) {
  document.getElementById('footer').replaceChildren(
    `Version ${data.server.version} · Revision `,
    h('code', { title: data.server.revision }, data.server.revision.slice(0, 12)),
    ` · Server up ${duration(since(data.server.started_at, now))}`,
  );
}

function render(data) {
  const now = Date.parse(data.now);
  renderViewer(data.viewer);
  renderVersion(data);
  renderFooter(data, now);
  let body;
  if (route.id) body = section.detail(data, now);
  else body = section.render(data, now);
  document.getElementById('body').replaceChildren(...body.filter((node) => node != null));
}

/** A row's page: its title and what it is, once its data is there. */
function setHead(title, intro) {
  document.getElementById('page-title').textContent = title;
  document.getElementById('page-intro').replaceChildren(...[intro].flat());
  document.title = pageTitle(`${title} · ${section.name}`);
}

/** The tab's title for `title`, after the server's label. */
function pageTitle(title) {
  return `${LABEL ? `${LABEL} · ` : ''}${title} · Recharged WFC`;
}

function setLive(state, text) {
  document.getElementById('live').dataset.state = state;
  document.getElementById('live-text').textContent = text;
}

async function poll() {
  clearTimeout(timer);
  const asked = ++polls;
  try {
    const query =
      { logs: () => logs.query(), stats: () => statsView.query(), events: () => tournamentTabs.query() }[section.api]?.() ??
      pageSearch.query();
    const api = route.id ? `${section.api}/${route.id}` : section.api || 'overview';
    const response = await fetch(`/admin/api/${api}${query}`, {
      cache: 'no-store',
      headers: { Accept: 'application/json' },
    });
    if (response.status === 401) {
      // The session ended: the page itself now shows the sign-in.
      window.location.reload();
      return;
    }
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    const data = await response.json();
    if (asked !== polls) return;
    if (section.api === 'database') sample(data);
    lastData = data;
    render(data);
    const at = clock.format(new Date(data.now));
    setLive(logs.paused ? 'paused' : 'live', logs.paused ? `Paused · ${at}` : `Live · ${at}`);
  } catch (error) {
    if (asked !== polls) return;
    setLive('error', 'Server unreachable · retrying');
  }
  if (!document.hidden && !logs.paused) timer = setTimeout(poll, section.pollMs || POLL_MS);
}

document.title = pageTitle(section.name);
renderNav();
document.getElementById('content').replaceChildren(
  h(
    'header',
    { class: 'page-head' },
    h('span', { class: 'page-icon' }, icon(section.icon)),
    h(
      'div',
      null,
      route.id && h('a', { class: 'page-back', href: section.path }, `‹ ${section.name}`),
      h('h1', { id: 'page-title' }, route.id ? `${section.name} · ${route.id}` : section.name),
      h('p', { id: 'page-intro' }, route.id ? 'Loading…' : section.intro),
    ),
  ),
  h('div', { class: 'page-body', id: 'body' }, banner({ level: 'pending', title: 'Loading…', detail: 'Asking the server.' })),
);

pageSearch.build();

document.addEventListener('visibilitychange', () => {
  if (document.hidden) {
    clearTimeout(timer);
    setLive('paused', 'Paused');
  } else {
    poll();
  }
});

poll();
