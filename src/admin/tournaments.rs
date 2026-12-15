//! The Tournaments page (docs/tournaments.md, "The admin page"): the
//! tournaments the server runs, made, started, called off and decided here.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use axum_extra::extract::cookie::CookieJar;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use time::OffsetDateTime;
use tracing::{info, warn};

use super::{AdminState, error, maintenance::Operation};
use crate::profiles::{
    mariostrikers::ladder,
    player_names,
    rules::{self, RuleSet},
    tournaments::{
        bracket::{Format, MAX_ENTRANTS},
        deletion,
        store::{
            self, Entered, Entrant, Invite, NewTournament, PlayedGame, Refusal, Seeding, Set,
            Tournament,
        },
        watched,
    },
};

/// The page's tabs (docs/tournaments.md, "The admin page"): `live` (open
/// for entries or running, in the game), `drafts` (still taking entries,
/// not in the game yet), `ended` (finished or called off, in the game or
/// hidden) and `archive` (kept as a record, hidden).
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Tab {
    Live,
    Drafts,
    Ended,
    Archive,
}

impl Tab {
    const ALL: [Tab; 4] = [Tab::Live, Tab::Drafts, Tab::Ended, Tab::Archive];

    fn of(tournament: &Tournament) -> Tab {
        let open = matches!(tournament.state.as_str(), "registration" | "running");
        if tournament.archived_at.is_some() {
            Tab::Archive
        } else if !open {
            Tab::Ended
        } else if tournament.hidden_at.is_some() {
            Tab::Drafts
        } else {
            Tab::Live
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Tab::Live => "live",
            Tab::Drafts => "drafts",
            Tab::Ended => "ended",
            Tab::Archive => "archive",
        }
    }
}

/// `?tab=`: the tab whose tournaments come in full (`live` without it); in
/// the archive, `open` names the one whose card is open (the others come as
/// a line each).
#[derive(Deserialize)]
pub struct Query {
    tab: Option<Tab>,
    open: Option<i64>,
}

impl Query {
    /// The tab asked for, `live` without one.
    pub(super) fn tab(&self) -> Tab {
        self.tab.unwrap_or(Tab::Live)
    }
}

#[derive(Serialize)]
pub struct Tournaments {
    /// The tab shown, and its tournaments with their entrants and brackets
    /// (in the archive, the open one's).
    tab: Tab,
    tournaments: Vec<Shown>,
    /// The archive's lines: each archived tournament and its winner.
    archived: Vec<Archived>,
    /// How many each tab has, by name.
    counts: std::collections::BTreeMap<&'static str, usize>,
    rule_sets: Vec<RuleSet>,
    series: &'static [u8],
}

/// An archived tournament on its line: what it was, and who won it.
#[derive(Serialize)]
struct Archived {
    #[serde(flatten)]
    tournament: Tournament,
    /// The player in first place; none for one called off or a draft.
    winner: Option<String>,
}

#[derive(Serialize)]
struct Shown {
    #[serde(flatten)]
    tournament: Tournament,
    entrants: Vec<NamedEntrant>,
    /// The Discord accounts an admin entered whose players haven't come yet.
    invites: Vec<Invite>,
    sets: Vec<ShownSet>,
}

/// A set, where its players come from and the games it played, as the
/// tournament's page has them (docs/tournaments.md, "Routes"): the page
/// draws the bracket from them.
#[derive(Serialize)]
struct ShownSet {
    #[serde(flatten)]
    set: Set,
    from: Option<serde_json::Value>,
    played: Vec<PlayedGame>,
    /// Both its players are known and it is to be played: Watch is offered
    /// (Recharged waits for their next game).
    watchable: bool,
    /// One of its players' matches is played and streams now: the card is
    /// ringed.
    live: bool,
    /// Its players' online matches while it had them (the Matches page's),
    /// the first first: each of its games is one.
    online: Vec<i64>,
    /// It is over and recorded: the games of its recording that Watch plays
    /// again (those whose replay the server keeps).
    recorded: i64,
}

/// An entrant and the player's name.
#[derive(Serialize)]
struct NamedEntrant {
    #[serde(flatten)]
    entrant: Entrant,
    name: String,
}

/// The tournaments of `query`'s tab, and how many each tab has; `live`
/// tells the online matches whose games stream.
pub async fn read(
    pool: &PgPool,
    query: &Query,
    live: impl Fn(i64) -> bool,
) -> Result<Tournaments, sqlx::Error> {
    store::seat_invited(pool).await?;
    let tab = query.tab();
    let all = store::all(pool).await?;
    let counts = Tab::ALL
        .iter()
        .map(|&each| {
            (
                each.name(),
                all.iter().filter(|t| Tab::of(t) == each).count(),
            )
        })
        .collect();
    let mut shown: Vec<Tournament> = all.into_iter().filter(|t| Tab::of(t) == tab).collect();
    // Live: running first, then open for entries; ended: the last ended
    // first; hidden: the last hidden first; drafts: the newest first.
    let time = |t: &Tournament| match tab {
        Tab::Archive => t.archived_at,
        Tab::Ended => t.ended_at,
        Tab::Live | Tab::Drafts => None,
    };
    shown.sort_by(|a, b| {
        (b.state == "running")
            .cmp(&(a.state == "running"))
            .then(time(b).cmp(&time(a)))
            .then(b.id.cmp(&a.id))
    });
    let mut archived = Vec::new();
    if tab == Tab::Archive {
        let ids: Vec<i64> = shown.iter().map(|t| t.id).collect();
        let mut winners = store::winners(pool, &ids).await?;
        let mut names = player_names(pool, &winners.values().copied().collect::<Vec<_>>()).await?;
        let (open, lines): (Vec<_>, Vec<_>) =
            shown.into_iter().partition(|t| Some(t.id) == query.open);
        for tournament in lines.iter().chain(&open) {
            let winner = winners
                .remove(&tournament.id)
                .and_then(|player| names.remove(&player));
            archived.push(Archived {
                tournament: tournament.clone(),
                winner,
            });
        }
        archived.sort_by(|a, b| {
            b.tournament
                .archived_at
                .cmp(&a.tournament.archived_at)
                .then(b.tournament.id.cmp(&a.tournament.id))
        });
        shown = open;
    }
    let mut tournaments = Vec::new();
    for tournament in shown {
        let listed = store::entrants(pool, tournament.id).await?;
        let ids: Vec<i64> = listed
            .iter()
            .filter_map(|entrant| entrant.player_id)
            .collect();
        let mut names = player_names(pool, &ids).await?;
        let entrants: Vec<NamedEntrant> = listed
            .into_iter()
            .map(|entrant| NamedEntrant {
                name: entrant
                    .player_id
                    .and_then(|id| names.remove(&id))
                    .unwrap_or_default(),
                entrant,
            })
            .collect();
        let (invites, sets, mut played, mut online, recorded) = tokio::try_join!(
            store::invites(pool, tournament.id),
            store::sets(pool, tournament.id),
            store::played_games(pool, tournament.id),
            watched::matches_by_set(pool, tournament.id),
            watched::recordings(pool, tournament.id),
        )?;
        let seeded = entrants
            .iter()
            .filter(|entrant| entrant.entrant.seed.is_some())
            .count();
        let mut from = store::sources(&tournament, seeded, &sets).into_iter();
        let running = tournament.state == "running";
        let sets = sets
            .into_iter()
            .map(|set| {
                let matches = online.remove(&set.id).unwrap_or_default();
                ShownSet {
                    from: from.next(),
                    played: played.remove(&set.id).unwrap_or_default(),
                    watchable: watched::watchable(
                        running,
                        set.home.is_some() && set.away.is_some(),
                        &set.state,
                    ),
                    live: matches
                        .iter()
                        .any(|&(match_id, in_progress)| in_progress && live(match_id)),
                    online: matches.into_iter().map(|(match_id, _)| match_id).collect(),
                    recorded: recorded.get(&set.id).copied().unwrap_or(0),
                    set,
                }
            })
            .collect();
        tournaments.push(Shown {
            tournament,
            entrants,
            invites,
            sets,
        });
    }
    Ok(Tournaments {
        tab,
        tournaments,
        archived,
        counts,
        rule_sets: rules::list(pool).await?,
        series: &rules::SERIES,
    })
}

fn refused(refusal: Refusal) -> Response {
    let (status, message) = match refusal {
        Refusal::NotFound => (
            StatusCode::NOT_FOUND,
            "no such tournament or set".to_owned(),
        ),
        Refusal::State(state) => (StatusCode::CONFLICT, format!("it is {state}")),
        Refusal::Full => (StatusCode::CONFLICT, "it is full".into()),
        Refusal::Closed => (StatusCode::CONFLICT, "its entries are closed".into()),
        Refusal::NotYet => (StatusCode::CONFLICT, "its games have not begun yet".into()),
        Refusal::Joined => (StatusCode::CONFLICT, "already in it".into()),
        Refusal::NotIn => (StatusCode::NOT_FOUND, "not in it".into()),
        Refusal::TooFew => (
            StatusCode::CONFLICT,
            "it needs at least two entrants".into(),
        ),
        Refusal::BadSeeding => (
            StatusCode::BAD_REQUEST,
            "the seeding names each entrant once".into(),
        ),
        Refusal::Settled => (
            StatusCode::CONFLICT,
            "a set after this one has a result already".into(),
        ),
        Refusal::Busy => (StatusCode::CONFLICT, "a player has a match to play".into()),
        Refusal::Draft => (
            StatusCode::CONFLICT,
            "it is a draft: publish it first".into(),
        ),
        Refusal::Published => (
            StatusCode::CONFLICT,
            "the game shows it: unpublish it first".into(),
        ),
        Refusal::Archived => (
            StatusCode::CONFLICT,
            "it is archived: unarchive it first".into(),
        ),
        Refusal::Entered(taken) => (
            StatusCode::CONFLICT,
            format!("it has {taken} entrants already (waiting ones counted)"),
        ),
    };
    error(status, &message)
}

pub(super) fn database(failure: sqlx::Error) -> Response {
    warn!(target: "admin", error = %failure, "database error");
    error(StatusCode::INTERNAL_SERVER_ERROR, "the database failed")
}

/// The answer to a change that may call matches off: their pairings end,
/// `done` logs it.
fn applied(
    state: &AdminState,
    outcome: Result<Result<Vec<i64>, Refusal>, sqlx::Error>,
    done: impl FnOnce(),
) -> Response {
    match outcome {
        Ok(Ok(called_off)) => {
            state.pairings.end_all(called_off);
            done();
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(Err(refusal)) => refused(refusal),
        Err(failure) => database(failure),
    }
}

/// Who may change tournaments: an editor's address. Otherwise the status
/// [`denied`] answers with.
pub(super) fn editor(
    state: &AdminState,
    jar: &CookieJar,
    headers: &HeaderMap,
) -> Result<String, StatusCode> {
    state.editor(jar, headers).map(|editor| editor.email)
}

/// The answer to one who may not change tournaments ([`editor`]'s status).
pub(super) fn denied(status: StatusCode) -> Response {
    match status {
        StatusCode::UNAUTHORIZED => error(StatusCode::UNAUTHORIZED, "signed out"),
        status => status.into_response(),
    }
}

#[derive(Deserialize)]
pub struct NewForm {
    name: String,
    format: String,
    /// The rule set whose rules it copies; none when changing a tournament:
    /// the rules it has.
    #[serde(default)]
    rule_set: Option<i64>,
    best_of: u8,
    semifinals_best_of: u8,
    finals_best_of: u8,
    #[serde(default)]
    max_entrants: Option<i32>,
    /// When entries close, in Unix seconds; none: when it starts.
    #[serde(default)]
    registration_ends_at: Option<i64>,
    /// When its sets begin to be played, in Unix seconds; none: as soon as it
    /// starts.
    #[serde(default)]
    starts_at: Option<i64>,
}

/// The settings `form` gives, checked; or the answer refusing them.
async fn settings(pool: &PgPool, form: NewForm) -> Result<store::Settings, Response> {
    let name = form.name.trim();
    if !(1..=64).contains(&name.chars().count()) {
        return Err(error(StatusCode::BAD_REQUEST, "name: 1 to 64 characters"));
    }
    let Some(format) = Format::parse(&form.format) else {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "format: single, double or single_ash",
        ));
    };
    if ![form.best_of, form.semifinals_best_of, form.finals_best_of]
        .iter()
        .all(|games| rules::SERIES.contains(games))
    {
        return Err(error(StatusCode::BAD_REQUEST, "best of 1, 3, 5 or 7"));
    }
    if form
        .max_entrants
        .is_some_and(|max| !(2..=MAX_ENTRANTS as i32).contains(&max))
    {
        return Err(error(
            StatusCode::BAD_REQUEST,
            &format!("max_entrants: 2 to {MAX_ENTRANTS}"),
        ));
    }
    let time = |seconds: Option<i64>| seconds.map(OffsetDateTime::from_unix_timestamp).transpose();
    let (Ok(registration_ends_at), Ok(starts_at)) =
        (time(form.registration_ends_at), time(form.starts_at))
    else {
        return Err(error(StatusCode::BAD_REQUEST, "a time out of range"));
    };
    if let (Some(closes), Some(starts)) = (registration_ends_at, starts_at)
        && closes > starts
    {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "entries must close before its games begin",
        ));
    }
    let rule_set = match form.rule_set {
        None => None,
        Some(id) => match rules::get(pool, id).await {
            Ok(Some(rule_set)) => Some(rule_set),
            Ok(None) => return Err(error(StatusCode::NOT_FOUND, "no such rule set")),
            Err(failure) => return Err(database(failure)),
        },
    };
    Ok(store::Settings {
        name: name.to_owned(),
        format,
        rule_set,
        best_of: form.best_of,
        semifinals_best_of: form.semifinals_best_of,
        finals_best_of: form.finals_best_of,
        max_entrants: form.max_entrants,
        registration_ends_at,
        starts_at,
    })
}

/// `POST /admin/api/tournaments`: a new tournament, a draft open for
/// entries that the game shows once it is published.
pub async fn create(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Json(form): Json<NewForm>,
) -> Response {
    let email = match editor(&state, &jar, &headers) {
        Ok(email) => email,
        Err(status) => return denied(status),
    };
    let settings = match settings(&state.pool, form).await {
        Ok(settings) => settings,
        Err(response) => return response,
    };
    let Some(rule_set) = settings.rule_set else {
        return error(StatusCode::BAD_REQUEST, "rule_set: a rule set's id");
    };
    let new = NewTournament {
        name: settings.name,
        organizer: None,
        format: settings.format,
        rule_set,
        best_of: settings.best_of,
        semifinals_best_of: settings.semifinals_best_of,
        finals_best_of: settings.finals_best_of,
        max_entrants: settings.max_entrants,
        registration_ends_at: settings.registration_ends_at,
        starts_at: settings.starts_at,
    };
    match store::create_draft(&state.pool, &new).await {
        Ok(id) => {
            info!(target: "admin", %email, id, name = %new.name, "tournament made (a draft)");
            (StatusCode::CREATED, Json(serde_json::json!({ "id": id }))).into_response()
        }
        Err(failure) => database(failure),
    }
}

/// `POST /admin/api/tournaments/<id>/settings`: the settings of one still
/// taking entries, as [`create`] takes them (no `rule_set`: its rules stay).
pub async fn update(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(form): Json<NewForm>,
) -> Response {
    let email = match editor(&state, &jar, &headers) {
        Ok(email) => email,
        Err(status) => return denied(status),
    };
    let settings = match settings(&state.pool, form).await {
        Ok(settings) => settings,
        Err(response) => return response,
    };
    match store::update(&state.pool, id, &settings).await {
        Ok(Ok(())) => {
            info!(target: "admin", %email, id, name = %settings.name, "tournament settings changed");
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(Err(refusal)) => refused(refusal),
        Err(failure) => database(failure),
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
pub enum SeedingForm {
    /// `joined` or `shuffled`.
    Named(String),
    /// The players in seed order.
    Given(Vec<i64>),
}

#[derive(Deserialize)]
pub struct StartForm {
    seeding: SeedingForm,
}

/// `POST /admin/api/tournaments/<id>/start`.
pub async fn start(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(form): Json<StartForm>,
) -> Response {
    let email = match editor(&state, &jar, &headers) {
        Ok(email) => email,
        Err(status) => return denied(status),
    };
    let seeding = match form.seeding {
        SeedingForm::Named(name) if name == "joined" => Seeding::Joined,
        SeedingForm::Named(name) if name == "shuffled" => Seeding::Shuffled,
        SeedingForm::Named(_) => {
            return error(
                StatusCode::BAD_REQUEST,
                "seeding: joined, shuffled or players",
            );
        }
        SeedingForm::Given(players) => Seeding::Given(players),
    };
    match store::start(&state.pool, id, seeding).await {
        Ok(Ok(())) => {
            info!(target: "admin", %email, id, "tournament started");
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(Err(refusal)) => refused(refusal),
        Err(failure) => database(failure),
    }
}

/// `POST /admin/api/tournaments/<id>/cancel`.
pub async fn cancel(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let email = match editor(&state, &jar, &headers) {
        Ok(email) => email,
        Err(status) => return denied(status),
    };
    applied(&state, store::cancel(&state.pool, id).await, || {
        info!(target: "admin", %email, id, "tournament called off");
    })
}

#[derive(Deserialize)]
pub struct ArchiveForm {
    archived: bool,
}

/// `POST /admin/api/tournaments/<id>/archive`: `{"archived": true}` keeps a
/// draft or one that is over as a record, hidden and off the active tabs
/// (docs/tournaments.md, "Drafts, hiding and the archive"); `false` brings it
/// back, still hidden.
pub async fn archive(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(form): Json<ArchiveForm>,
) -> Response {
    let email = match editor(&state, &jar, &headers) {
        Ok(email) => email,
        Err(status) => return denied(status),
    };
    match store::archive(&state.pool, id, form.archived).await {
        Ok(Ok(())) => {
            info!(target: "admin", %email, id, archived = form.archived, "tournament archived or unarchived");
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(Err(refusal)) => refused(refusal),
        Err(failure) => database(failure),
    }
}

#[derive(Deserialize)]
pub struct HideForm {
    hidden: bool,
}

/// `POST /admin/api/tournaments/<id>/hide`: `{"hidden": true}` takes a
/// tournament off the game (docs/tournaments.md, "Drafts, hiding and the
/// archive": one still taking entries becomes a draft again), `false`
/// publishes or shows it.
pub async fn hide(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(form): Json<HideForm>,
) -> Response {
    let email = match editor(&state, &jar, &headers) {
        Ok(email) => email,
        Err(status) => return denied(status),
    };
    match store::hide(&state.pool, id, form.hidden).await {
        Ok(Ok(())) => {
            info!(target: "admin", %email, id, hidden = form.hidden, "tournament hidden or shown");
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(Err(refusal)) => refused(refusal),
        Err(failure) => database(failure),
    }
}

/// `POST /admin/api/tournaments/<id>/delete`: the first ask of deleting a
/// tournament with everything of it (docs/tournaments.md, "Deleting a
/// tournament"): what it would remove, the phrase to type and the token for
/// the second ask; or why it can't be.
pub async fn arm_delete(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    let email = match editor(&state, &jar, &headers) {
        Ok(email) => email,
        Err(status) => return denied(status),
    };
    match deletion::plan(&state.pool, id).await {
        Ok(Ok(plan)) => {
            info!(target: "admin", %email, id, "tournament deletion asked");
            let operation = Operation::DeleteTournament { id };
            Json(state.confirmations.arm(operation, &email, plan)).into_response()
        }
        Ok(Err(deletion::NOT_FOUND)) => error(StatusCode::NOT_FOUND, deletion::NOT_FOUND),
        Ok(Err(refusal)) => error(StatusCode::CONFLICT, refusal),
        Err(failure) => database(failure),
    }
}

/// The second ask: the first ask's token and the phrase typed out.
#[derive(Deserialize)]
pub struct DeleteConfirmation {
    token: String,
    phrase: String,
}

/// `POST /admin/api/tournaments/<id>/delete/confirm`: deletes it, as
/// [`arm_delete`] listed. Its open matches' pairings end and its replay
/// files go.
pub async fn delete(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(confirmation): Json<DeleteConfirmation>,
) -> Response {
    let email = match editor(&state, &jar, &headers) {
        Ok(email) => email,
        Err(status) => return denied(status),
    };
    let operation = Operation::DeleteTournament { id };
    if let Err(refusal) =
        state
            .confirmations
            .confirm(operation, &email, &confirmation.token, &confirmation.phrase)
    {
        return super::refused(operation, refusal);
    }
    match deletion::delete(&state.pool, id).await {
        Ok(Ok(deleted)) => {
            state.pairings.end_all(deleted.called_off);
            if let Some(replays) = &state.replays {
                replays.forget(deleted.replay_files).await;
            }
            let gone = &deleted.deletion;
            warn!(target: "admin", %email, id, name = %gone.name, state = %gone.state,
                  entrants = gone.entrants, invites = gone.invites, sets = gone.sets,
                  matches = gone.matches, online_matches = gone.online_matches,
                  replays = gone.replays, "tournament deleted");
            Json(deleted.deletion).into_response()
        }
        Ok(Err(deletion::NOT_FOUND)) => error(StatusCode::NOT_FOUND, deletion::NOT_FOUND),
        Ok(Err(refusal)) => error(StatusCode::CONFLICT, refusal),
        Err(failure) => database(failure),
    }
}

/// `POST /admin/api/tournaments/<id>/entrants/<player>/drop`: disqualifies
/// an entrant of a running tournament (or takes one out before it starts).
pub async fn drop_entrant(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path((id, player_id)): Path<(i64, i64)>,
) -> Response {
    let email = match editor(&state, &jar, &headers) {
        Ok(email) => email,
        Err(status) => return denied(status),
    };
    applied(
        &state,
        store::leave(&state.pool, id, player_id).await,
        || {
            info!(target: "admin", %email, id, player_id, "tournament entrant dropped");
        },
    )
}

/// Players an admin enters at once at most.
const MAX_ENTERED: usize = 256;

#[derive(Deserialize)]
pub struct EnterForm {
    /// Each a Discord account: its id, a mention (`<@id>`), a Discord
    /// username a player here has, a player's name here, or a name on
    /// mariostrikers.gg's ladder.
    players: Vec<String>,
}

/// The Discord account `line` names, and the name to show for it; none
/// when nothing here knows it, an error message when more than one fits.
async fn discord_account(
    pool: &PgPool,
    line: &str,
) -> Result<Result<Option<(String, String)>, &'static str>, sqlx::Error> {
    let line = line.trim();
    let mention = line
        .strip_prefix("<@")
        .and_then(|rest| rest.strip_suffix('>'))
        .map(|id| id.trim_start_matches('!'));
    let id = mention.unwrap_or(line);
    if (15..=20).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_digit()) {
        // A name to show while they haven't come: theirs here or on the
        // ladder, else the id.
        let here = sqlx::query_scalar!(
            "SELECT username FROM player_identities WHERE provider = 'discord' AND external_id = $1",
            id,
        )
        .fetch_optional(pool)
        .await?;
        let site = || async {
            ladder::ladder().await.and_then(|ladder| {
                ladder
                    .rows
                    .iter()
                    .find(|row| row.discord_id.as_deref() == Some(id))
                    .map(|row| row.name.clone())
            })
        };
        let name = match here {
            Some(name) => name,
            None => site().await.unwrap_or_else(|| id.to_owned()),
        };
        return Ok(Ok(Some((id.to_owned(), name))));
    }
    let name = line.strip_prefix('@').unwrap_or(line);
    if name.is_empty() {
        return Ok(Ok(None));
    }
    // A Discord username, then a player's name here.
    let here = sqlx::query!(
        r#"SELECT i.external_id AS "id!", i.username AS "name!" FROM player_identities i
           WHERE i.provider = 'discord' AND lower(i.username) = lower($1)
           UNION ALL
           SELECT i.external_id, p.display_name FROM players p
           JOIN player_identities i ON i.player_id = p.player_id AND i.provider = 'discord'
           WHERE lower(p.display_name) = lower($1)"#,
        name,
    )
    .fetch_all(pool)
    .await?;
    let mut found: Vec<(String, String)> = here.into_iter().map(|row| (row.id, row.name)).collect();
    found.sort();
    found.dedup_by(|a, b| a.0 == b.0);
    match found.len() {
        0 => {}
        1 => return Ok(Ok(found.pop())),
        _ => {
            return Ok(Err(
                "more than one player has that name: give the Discord id",
            ));
        }
    }
    // A name on mariostrikers.gg.
    let Some(ladder) = ladder::ladder().await else {
        return Ok(Ok(None));
    };
    let mut rows = ladder
        .rows
        .iter()
        .filter(|row| row.name.eq_ignore_ascii_case(name))
        .filter_map(|row| Some((row.discord_id.clone()?, row.name.clone())));
    Ok(match (rows.next(), rows.next()) {
        (Some(account), None) => Ok(Some(account)),
        (Some(_), Some(_)) => {
            Err("more than one player on mariostrikers.gg has that name: give the Discord id")
        }
        (None, _) => Ok(None),
    })
}

/// `POST /admin/api/tournaments/<id>/entrants` with `{"players": [...]}`:
/// enters each in a tournament open for entries ([`EnterForm`]). Each
/// answers `{"line", "outcome", "name", "message"}`, `outcome` being
/// `joined`, `invited` (nobody signed in with that Discord account yet:
/// they join when they do), `already`, `unknown` (nothing here knows the
/// name), `ambiguous` or `refused` (`message` says why).
pub async fn enter(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(form): Json<EnterForm>,
) -> Response {
    let email = match editor(&state, &jar, &headers) {
        Ok(email) => email,
        Err(status) => return denied(status),
    };
    let lines: Vec<&str> = form
        .players
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() > MAX_ENTERED {
        return error(
            StatusCode::BAD_REQUEST,
            &format!("at most {MAX_ENTERED} players at once"),
        );
    }
    let mut answers = Vec::new();
    for line in lines {
        let answer = |outcome: &str, name: Option<&str>, message: Option<&str>| serde_json::json!({ "line": line, "outcome": outcome, "name": name, "message": message });
        let (discord_id, name) = match discord_account(&state.pool, line).await {
            Ok(Ok(Some(account))) => account,
            Ok(Ok(None)) => {
                answers.push(answer("unknown", None, None));
                continue;
            }
            Ok(Err(message)) => {
                answers.push(answer("ambiguous", None, Some(message)));
                continue;
            }
            Err(failure) => return database(failure),
        };
        let shown: String = name.chars().take(64).collect();
        let outcome = match store::enter(&state.pool, id, &discord_id, &shown).await {
            Ok(Ok(Entered::Joined(player_id))) => {
                info!(target: "admin", %email, id, player_id, "tournament entrant entered");
                "joined"
            }
            Ok(Ok(Entered::Invited)) => {
                info!(target: "admin", %email, id, discord_id, "tournament entrant invited");
                "invited"
            }
            Ok(Ok(Entered::Already)) => "already",
            Ok(Err(Refusal::NotFound)) => return refused(Refusal::NotFound),
            Ok(Err(Refusal::State(state))) => return refused(Refusal::State(state)),
            Ok(Err(Refusal::Full)) => {
                answers.push(answer("refused", Some(&shown), Some("it is full")));
                continue;
            }
            Ok(Err(refusal)) => return refused(refusal),
            Err(failure) => return database(failure),
        };
        answers.push(answer(outcome, Some(&shown), None));
    }
    Json(serde_json::json!({ "entered": answers })).into_response()
}

/// `DELETE /admin/api/tournaments/<id>/invites/<discord_id>`: takes back a
/// Discord account still waiting for its place.
pub async fn uninvite(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path((id, discord_id)): Path<(i64, String)>,
) -> Response {
    let email = match editor(&state, &jar, &headers) {
        Ok(email) => email,
        Err(status) => return denied(status),
    };
    match store::uninvite(&state.pool, id, &discord_id).await {
        Ok(Ok(())) => {
            info!(target: "admin", %email, id, discord_id, "tournament invite taken back");
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(Err(refusal)) => refused(refusal),
        Err(failure) => database(failure),
    }
}

#[derive(Deserialize)]
pub struct DecideForm {
    /// The player who wins the set; none: it is played again.
    winner: Option<i64>,
}

/// `POST /admin/api/tournaments/<id>/sets/<set>/decide`.
pub async fn decide(
    State(state): State<Arc<AdminState>>,
    jar: CookieJar,
    headers: HeaderMap,
    Path((id, set_id)): Path<(i64, i64)>,
    Json(form): Json<DecideForm>,
) -> Response {
    let email = match editor(&state, &jar, &headers) {
        Ok(email) => email,
        Err(status) => return denied(status),
    };
    let outcome = store::decide(&state.pool, id, set_id, form.winner).await;
    applied(&state, outcome, || {
        info!(target: "admin", %email, id, set_id, winner = ?form.winner, "tournament set decided");
    })
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::*;
    use crate::profiles::tournaments::store::{create, create_draft};

    async fn made(pool: &PgPool, name: &str, draft: bool) -> i64 {
        let new = NewTournament {
            name: name.into(),
            organizer: None,
            format: Format::Single,
            rule_set: rules::list(pool).await.unwrap().remove(0),
            best_of: 3,
            semifinals_best_of: 3,
            finals_best_of: 5,
            max_entrants: None,
            registration_ends_at: None,
            starts_at: None,
        };
        if draft {
            create_draft(pool, &new).await.unwrap()
        } else {
            create(pool, &new).await.unwrap()
        }
    }

    async fn tab(pool: &PgPool, tab: Tab, open: Option<i64>) -> Tournaments {
        read(
            pool,
            &Query {
                tab: Some(tab),
                open,
            },
            |_| false,
        )
        .await
        .unwrap()
    }

    fn names(page: &Tournaments) -> Vec<&str> {
        page.tournaments
            .iter()
            .map(|shown| shown.tournament.name.as_str())
            .collect()
    }

    #[sqlx::test]
    async fn each_tournament_is_on_one_tab(pool: PgPool) {
        made(&pool, "Open Cup", false).await;
        made(&pool, "Draft Cup", true).await;
        let ended = made(&pool, "Ended Cup", false).await;
        store::cancel(&pool, ended).await.unwrap().unwrap();
        let hidden = made(&pool, "Hidden Cup", false).await;
        store::cancel(&pool, hidden).await.unwrap().unwrap();
        store::hide(&pool, hidden, true).await.unwrap().unwrap();
        let won = made(&pool, "Won Cup", false).await;
        let winner: i64 = sqlx::query_scalar(
            "INSERT INTO players (display_name) VALUES ('Mario') RETURNING player_id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO tournament_entrants (tournament_id, player_id, place) VALUES ($1, $2, 1)",
        )
        .bind(won)
        .bind(winner)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE tournaments SET state = 'finished', ended_at = now() WHERE tournament_id = $1",
        )
        .bind(won)
        .execute(&pool)
        .await
        .unwrap();
        store::archive(&pool, won, true).await.unwrap().unwrap();

        let live = tab(&pool, Tab::Live, None).await;
        assert_eq!(names(&live), ["Open Cup"]);
        let counts: Vec<(&str, usize)> = live.counts.iter().map(|(k, v)| (*k, *v)).collect();
        assert_eq!(
            counts,
            [("archive", 1), ("drafts", 1), ("ended", 2), ("live", 1)]
        );
        assert_eq!(names(&tab(&pool, Tab::Drafts, None).await), ["Draft Cup"]);
        // The ended ones, whether the game shows them or not.
        let mut ended = names(&tab(&pool, Tab::Ended, None).await)
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        ended.sort();
        assert_eq!(ended, ["Ended Cup", "Hidden Cup"]);

        // The archive: a line each; a card only for the one opened.
        let archive = tab(&pool, Tab::Archive, None).await;
        assert!(archive.tournaments.is_empty());
        assert_eq!(archive.archived.len(), 1);
        assert_eq!(archive.archived[0].winner.as_deref(), Some("Mario"));
        let opened = tab(&pool, Tab::Archive, Some(won)).await;
        assert_eq!(names(&opened), ["Won Cup"]);
        assert_eq!(opened.archived.len(), 1);
    }
}
