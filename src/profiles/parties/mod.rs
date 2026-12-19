//! Parties of two (docs/profiles.md, "Parties"): two online friends who play
//! 2v2 as one team, or a player with a local player 2, a second controller on
//! the same PC, who has no account: the server keeps only a flag. The leader,
//! the player who invited, starts the party's matches. Kick and leave both
//! close the party, and so does a member who closes Recharged.
//!
//! Parties live in memory: a restart of the server ends every party, invite
//! and local player 2, and the players make them again. Nothing watches them:
//! the requests that read them settle them first ([`Parties::watched`],
//! [`Parties::settle`]), and invites run out by themselves.

pub(super) mod routes;

use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use time::OffsetDateTime;
use tracing::info;

use super::{matches::Side, search::Shapes};

/// An invite waits this long for its answer.
pub const INVITE_SECS: u64 = 60;
/// The player left behind learns this long why their party ended.
pub const ENDED_SECS: u64 = 120;
/// The invites a player sent that wait for their answer, at most.
pub const MAX_INVITES: usize = 5;

const INVITE: Duration = Duration::from_secs(INVITE_SECS);
const ENDED: Duration = Duration::from_secs(ENDED_SECS);

/// The parties, local players 2 and invites. A plain `std` mutex: it is never
/// held across an `.await`.
#[derive(Default)]
pub struct Parties {
    store: Mutex<Store>,
}

#[derive(Default)]
struct Store {
    /// The id of the last party formed; the first is 1.
    last_id: u64,
    parties: Vec<Party>,
    /// The players a local player 2 plays with.
    guests: HashSet<i64>,
    /// The invites waiting for their answer, the oldest first.
    invites: Vec<Invite>,
    /// Why a player's last party ended, while they may still learn it.
    ended: HashMap<i64, Ended>,
    /// How far the tests moved the clock on.
    skipped: Duration,
}

/// Two players who play 2v2 as one team.
#[derive(Clone, Debug, PartialEq)]
pub struct Party {
    /// From 1 on, in this run of the server.
    pub id: u64,
    /// Who starts the party's matches: the player who invited, or whom the
    /// leader made it.
    pub leader: i64,
    /// Both players, the leader first.
    pub members: Vec<i64>,
    /// When it formed.
    pub since: OffsetDateTime,
}

impl Party {
    /// The member who isn't `player_id`.
    fn partner(&self, player_id: i64) -> Option<i64> {
        self.members
            .iter()
            .copied()
            .find(|&member| member != player_id)
    }
}

/// An invite from one player to another, waiting for its answer.
struct Invite {
    from: i64,
    to: i64,
    /// When it was sent, or sent again.
    sent: Instant,
}

/// Why a player's party ended, for them to learn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ended {
    /// The member who ended it.
    pub by: i64,
    pub why: Why,
    pub at: OffsetDateTime,
    /// Until when the player learns it.
    until: Instant,
}

/// How a party ended for the member left behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The partner left.
    Left,
    /// The leader took the player out.
    Kicked,
    /// The partner closed Recharged, or lost the connection.
    Offline,
}

impl Why {
    pub fn name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Kicked => "kicked",
            Self::Offline => "offline",
        }
    }
}

/// What a player sees of the parties: their party, their local player 2, the
/// invites either way with the seconds each still waits (the latest first),
/// and why their last party ended.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    pub party: Option<Party>,
    pub guest: bool,
    /// Who invited the player.
    pub invites: Vec<(i64, u64)>,
    /// Whom the player invited.
    pub invites_sent: Vec<(i64, u64)>,
    pub ended: Option<Ended>,
}

impl Seen {
    /// Whether the player's party screens should follow it closely: a party,
    /// a local player 2 or invites.
    pub fn lively(&self) -> bool {
        self.party.is_some()
            || self.guest
            || !self.invites.is_empty()
            || !self.invites_sent.is_empty()
    }
}

/// Where a player stands in their party.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Without a partner, with a local player 2 or not.
    Alone,
    /// The leader of a party of two.
    Leader,
    /// The other member of a party of two.
    Member,
}

/// What [`Parties::invite`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invited {
    Sent,
    /// Sent again: it waits its whole time again.
    Again,
    /// The other player had invited the player: that invite is accepted, and
    /// the party formed with the other player as its leader.
    Joined,
}

/// Why the parties refuse. The endpoints answer each with the code that
/// fits (docs/profiles.md, "Parties").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The player's party is full: a partner, or a local player 2.
    OwnFull,
    /// The other player's party is full.
    TheirsFull,
    /// As many of the player's invites as can be wait for their answer.
    TooManyInvites,
    /// No invite from that player waits.
    InviteGone,
    /// Only the party's leader may.
    NotLeader,
    /// That player isn't the other member of the player's party.
    NotMember,
}

/// The parties and local players 2 a sweep looks at, as they were before it
/// asked the database who has Recharged open.
#[derive(Debug, Default)]
pub struct Watched {
    /// The members of the parties, and the players with a local player 2.
    pub players: Vec<i64>,
    parties: Vec<u64>,
}

impl Parties {
    /// The store, without the invites and ended parties that ran out. A
    /// request that panicked while it held the store leaves it usable for
    /// the others.
    fn store(&self) -> MutexGuard<'_, Store> {
        let mut store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        store.expire();
        store
    }

    /// Whether there is no party, local player 2 or invite at all: then the
    /// parties change nothing for anybody.
    pub fn is_empty(&self) -> bool {
        let store = self.store();
        store.parties.is_empty() && store.guests.is_empty() && store.invites.is_empty()
    }

    /// What `player_id` sees.
    pub fn seen(&self, player_id: i64) -> Seen {
        let store = self.store();
        let now = store.now();
        let left = |invite: &Invite| {
            let left = INVITE.saturating_sub(now.saturating_duration_since(invite.sent));
            left.as_secs() + u64::from(left.subsec_nanos() > 0)
        };
        Seen {
            party: store.party_of(player_id).cloned(),
            guest: store.guests.contains(&player_id),
            invites: store
                .invites
                .iter()
                .rev()
                .filter(|invite| invite.to == player_id)
                .map(|invite| (invite.from, left(invite)))
                .collect(),
            invites_sent: store
                .invites
                .iter()
                .rev()
                .filter(|invite| invite.from == player_id)
                .map(|invite| (invite.to, left(invite)))
                .collect(),
            ended: store.ended.get(&player_id).copied(),
        }
    }

    pub fn role(&self, player_id: i64) -> Role {
        match self.store().party_of(player_id) {
            None => Role::Alone,
            Some(party) if party.leader == player_id => Role::Leader,
            Some(_) => Role::Member,
        }
    }

    /// `player_id`'s partner in their party of two.
    pub fn partner(&self, player_id: i64) -> Option<i64> {
        self.store()
            .party_of(player_id)
            .and_then(|party| party.partner(player_id))
    }

    /// The players of `player_id`'s side in a set: 2 with a partner or a
    /// local player 2, else 1.
    pub fn team_size(&self, player_id: i64) -> u8 {
        if self.store().full(player_id) { 2 } else { 1 }
    }

    /// `player_id`'s side of a set: their partner, and how many they are.
    pub fn side(&self, player_id: i64) -> Side {
        Side {
            partner: self.partner(player_id),
            players: self.team_size(player_id),
        }
    }

    /// Whether a local player 2 plays with `player_id`.
    pub fn has_guest(&self, player_id: i64) -> bool {
        self.store().guests.contains(&player_id)
    }

    /// The players at `player_id`'s Recharged: 2 with a local player 2, else
    /// 1.
    pub fn local_players(&self, player_id: i64) -> u8 {
        if self.has_guest(player_id) { 2 } else { 1 }
    }

    /// The players whose party is full: in a party of two, or with a local
    /// player 2.
    pub fn full(&self) -> HashSet<i64> {
        let store = self.store();
        store
            .members()
            .chain(store.guests.iter().copied())
            .collect()
    }

    /// Who plays in a party, for the searches.
    pub fn shapes(&self) -> Shapes {
        let store = self.store();
        Shapes {
            paired: store.members().collect(),
            guests: store.guests.iter().copied().collect(),
        }
    }

    /// Whether an invite from `from` to `to` waits for its answer.
    pub fn invited(&self, from: i64, to: i64) -> bool {
        self.store().invite_index(from, to).is_some()
    }

    /// `from` invites `to`, or sends their invite again; when `to` had
    /// invited `from`, that invite is accepted instead.
    pub fn invite(&self, from: i64, to: i64) -> Result<Invited, Refusal> {
        let mut store = self.store();
        if store.full(to) {
            return Err(Refusal::TheirsFull);
        }
        if store.full(from) {
            return Err(Refusal::OwnFull);
        }
        if store.invite_index(to, from).is_some() {
            store.form(to, from);
            return Ok(Invited::Joined);
        }
        let sent = store.now();
        if let Some(index) = store.invite_index(from, to) {
            store.invites.remove(index);
            store.invites.push(Invite { from, to, sent });
            return Ok(Invited::Again);
        }
        if store
            .invites
            .iter()
            .filter(|invite| invite.from == from)
            .count()
            >= MAX_INVITES
        {
            return Err(Refusal::TooManyInvites);
        }
        store.invites.push(Invite { from, to, sent });
        Ok(Invited::Sent)
    }

    /// `player_id` accepts the invite of `from`: the two are a party, `from`
    /// its leader, and every other invite to or from either is gone.
    pub fn accept(&self, player_id: i64, from: i64) -> Result<(), Refusal> {
        let mut store = self.store();
        if store.invite_index(from, player_id).is_none() {
            return Err(Refusal::InviteGone);
        }
        if store.full(from) {
            return Err(Refusal::TheirsFull);
        }
        if store.full(player_id) {
            return Err(Refusal::OwnFull);
        }
        store.form(from, player_id);
        Ok(())
    }

    /// Ends the invite between `player_id` and `other`, either way: declines
    /// theirs, withdraws the player's own.
    pub fn decline(&self, player_id: i64, other: i64) {
        self.store().invites.retain(|invite| {
            ![(player_id, other), (other, player_id)].contains(&(invite.from, invite.to))
        });
    }

    /// The leader `player_id` makes their partner `to` the leader.
    pub fn hand_over(&self, player_id: i64, to: i64) -> Result<(), Refusal> {
        let mut store = self.store();
        let index = store.led(player_id, to)?;
        let party = &mut store.parties[index];
        party.leader = to;
        party.members = vec![to, player_id];
        info!(target: "profiles", party = party.id, from = player_id, to, "party leader");
        Ok(())
    }

    /// The leader `player_id` takes `member` out: the party ends, and
    /// `member` learns why.
    pub fn kick(&self, player_id: i64, member: i64) -> Result<(), Refusal> {
        let mut store = self.store();
        let index = store.led(player_id, member)?;
        store.close(index, player_id, Why::Kicked);
        store.end_for(member, player_id, Why::Kicked);
        Ok(())
    }

    /// `player_id` leaves their party, which ends (the partner learns why),
    /// and their local player 2 goes. Nothing without either.
    pub fn leave(&self, player_id: i64) {
        self.store().leave(player_id);
    }

    /// A local player 2 plays with `player_id`, or no longer. One comes only
    /// without a partner; the invites either way go then.
    pub fn set_guest(&self, player_id: i64, guest: bool) -> Result<(), Refusal> {
        let mut store = self.store();
        if !guest {
            store.guests.remove(&player_id);
            return Ok(());
        }
        if store.party_of(player_id).is_some() {
            return Err(Refusal::OwnFull);
        }
        store.drop_invites(player_id);
        store.guests.insert(player_id);
        Ok(())
    }

    /// `player_id` signed out: they leave their party, and their invites
    /// either way go.
    pub fn sign_out(&self, player_id: i64) {
        let mut store = self.store();
        store.leave(player_id);
        store.drop_invites(player_id);
    }

    /// The parties and local players 2 for a sweep to look at: whether their
    /// players still have Recharged open.
    pub fn watched(&self) -> Watched {
        let store = self.store();
        Watched {
            players: store
                .members()
                .chain(store.guests.iter().copied())
                .collect(),
            parties: store.parties.iter().map(|party| party.id).collect(),
        }
    }

    /// Of the players `watched`, those not `online` closed Recharged: their
    /// party ends (an online partner learns why), and their local player 2
    /// goes.
    pub fn settle(&self, watched: &Watched, online: &HashSet<i64>) {
        let gone: HashSet<i64> = watched
            .players
            .iter()
            .copied()
            .filter(|player_id| !online.contains(player_id))
            .collect();
        if gone.is_empty() {
            return;
        }
        let mut store = self.store();
        store.guests.retain(|guest| !gone.contains(guest));
        while let Some(index) = store.parties.iter().position(|party| {
            watched.parties.contains(&party.id)
                && party.members.iter().any(|member| gone.contains(member))
        }) {
            let by = store.parties[index]
                .members
                .iter()
                .copied()
                .find(|member| gone.contains(member))
                .expect("a member is gone");
            let party = store.close(index, by, Why::Offline);
            for member in party.members {
                if !gone.contains(&member) {
                    store.end_for(member, by, Why::Offline);
                }
            }
        }
    }

    /// Moves the clock on by `time`, for the tests.
    #[cfg(test)]
    pub fn pass(&self, time: Duration) {
        self.store().skipped += time;
    }
}

impl Store {
    fn now(&self) -> Instant {
        Instant::now() + self.skipped
    }

    /// The time of day, as [`Store::now`].
    fn wall(&self) -> OffsetDateTime {
        OffsetDateTime::now_utc() + self.skipped
    }

    fn expire(&mut self) {
        let now = self.now();
        self.invites
            .retain(|invite| now.saturating_duration_since(invite.sent) < INVITE);
        self.ended.retain(|_, ended| now < ended.until);
    }

    fn party_of(&self, player_id: i64) -> Option<&Party> {
        self.parties
            .iter()
            .find(|party| party.members.contains(&player_id))
    }

    /// The members of every party.
    fn members(&self) -> impl Iterator<Item = i64> + '_ {
        self.parties
            .iter()
            .flat_map(|party| party.members.iter().copied())
    }

    /// Whether `player_id` has a full party: a partner, or a local player 2.
    fn full(&self, player_id: i64) -> bool {
        self.guests.contains(&player_id) || self.party_of(player_id).is_some()
    }

    fn invite_index(&self, from: i64, to: i64) -> Option<usize> {
        self.invites
            .iter()
            .position(|invite| invite.from == from && invite.to == to)
    }

    /// The party of `leader` and `member` forms.
    fn form(&mut self, leader: i64, member: i64) {
        self.last_id += 1;
        let party = Party {
            id: self.last_id,
            leader,
            members: vec![leader, member],
            since: self.wall(),
        };
        info!(target: "profiles", party = party.id, leader, member, "party formed");
        self.parties.push(party);
        // Neither goes on with another invite, and how an earlier party of
        // theirs ended is past.
        self.drop_invites(leader);
        self.drop_invites(member);
        self.ended.remove(&leader);
        self.ended.remove(&member);
    }

    /// The index of the party `player_id` leads, with `other` its other
    /// member.
    fn led(&self, player_id: i64, other: i64) -> Result<usize, Refusal> {
        let Some(index) = self
            .parties
            .iter()
            .position(|party| party.members.contains(&player_id))
        else {
            return Err(Refusal::NotMember);
        };
        let party = &self.parties[index];
        if party.leader != player_id {
            return Err(Refusal::NotLeader);
        }
        if other == player_id || !party.members.contains(&other) {
            return Err(Refusal::NotMember);
        }
        Ok(index)
    }

    /// The party at `index` ends, by `by`.
    fn close(&mut self, index: usize, by: i64, why: Why) -> Party {
        let party = self.parties.remove(index);
        let seconds = (self.wall() - party.since).whole_seconds();
        info!(target: "profiles", party = party.id, by, why = why.name(), seconds, "party ended");
        party
    }

    /// `player_id` learns that `by` ended their party.
    fn end_for(&mut self, player_id: i64, by: i64, why: Why) {
        let ended = Ended {
            by,
            why,
            at: self.wall(),
            until: self.now() + ENDED,
        };
        self.ended.insert(player_id, ended);
    }

    fn leave(&mut self, player_id: i64) {
        self.guests.remove(&player_id);
        if let Some(index) = self
            .parties
            .iter()
            .position(|party| party.members.contains(&player_id))
        {
            let party = self.close(index, player_id, Why::Left);
            if let Some(partner) = party.partner(player_id) {
                self.end_for(partner, player_id, Why::Left);
            }
        }
    }

    /// The invites to and from `player_id` go.
    fn drop_invites(&mut self, player_id: i64) {
        self.invites
            .retain(|invite| invite.from != player_id && invite.to != player_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn online(players: &[i64]) -> HashSet<i64> {
        players.iter().copied().collect()
    }

    /// An invite and its accept make a party of two, its inviter the leader;
    /// the leader hands over, kicks, and the kicked player learns it.
    #[test]
    fn a_party_forms_and_ends() {
        let parties = Parties::default();
        assert_eq!(parties.invite(1, 2), Ok(Invited::Sent));
        assert_eq!(parties.invite(1, 3), Ok(Invited::Sent));
        assert_eq!(parties.invite(4, 2), Ok(Invited::Sent));
        assert!(parties.invited(1, 2));
        assert_eq!(parties.seen(2).invites, [(4, 60), (1, 60)]);
        assert_eq!(parties.accept(2, 3), Err(Refusal::InviteGone));
        assert_eq!(parties.accept(2, 1), Ok(()));
        let party = parties.seen(2).party.unwrap();
        assert_eq!((party.id, party.leader, party.members), (1, 1, vec![1, 2]));
        // Every other invite of either went.
        assert!(parties.seen(3).invites.is_empty() && parties.seen(4).invites_sent.is_empty());
        assert_eq!(parties.role(1), Role::Leader);
        assert_eq!(parties.role(2), Role::Member);
        assert_eq!(parties.full(), online(&[1, 2]));
        assert_eq!((parties.partner(1), parties.partner(2)), (Some(2), Some(1)));
        assert_eq!(parties.partner(3), None);
        assert_eq!((parties.team_size(2), parties.team_size(3)), (2, 1));

        assert_eq!(parties.hand_over(1, 1), Err(Refusal::NotMember));
        assert_eq!(parties.hand_over(1, 3), Err(Refusal::NotMember));
        assert_eq!(parties.hand_over(2, 1), Err(Refusal::NotLeader));
        assert_eq!(parties.hand_over(3, 1), Err(Refusal::NotMember));
        assert_eq!(parties.hand_over(1, 2), Ok(()));
        assert_eq!(parties.seen(1).party.unwrap().members, [2, 1]);
        assert_eq!(parties.kick(1, 2), Err(Refusal::NotLeader));
        assert_eq!(parties.kick(2, 1), Ok(()));
        assert_eq!(parties.seen(2), Seen::default());
        let ended = parties.seen(1).ended.unwrap();
        assert_eq!((ended.by, ended.why), (2, Why::Kicked));
        // A new party forgets how the last one ended.
        parties.invite(1, 3).unwrap();
        parties.accept(3, 1).unwrap();
        assert_eq!(parties.seen(1).ended, None);
        assert_eq!(parties.seen(1).party.unwrap().id, 2);
    }

    /// The refusals of invites and accepts, by whose party is full.
    #[test]
    fn full_parties_refuse() {
        let parties = Parties::default();
        parties.set_guest(5, true).unwrap();
        assert_eq!(parties.invite(1, 5), Err(Refusal::TheirsFull));
        assert_eq!(parties.invite(5, 1), Err(Refusal::OwnFull));
        for to in 10..15 {
            assert_eq!(parties.invite(1, to), Ok(Invited::Sent));
        }
        assert_eq!(parties.invite(1, 15), Err(Refusal::TooManyInvites));
        // Sent again: no new one, the latest now.
        assert_eq!(parties.invite(1, 10), Ok(Invited::Again));
        assert_eq!(parties.seen(1).invites_sent[0].0, 10);

        // An accept can't meet a full party through the endpoints: forming
        // a party and a local player 2 drop the invites. The store still
        // checks.
        {
            let mut store = parties.store.lock().unwrap();
            let sent = store.now();
            store.invites.push(Invite {
                from: 5,
                to: 2,
                sent,
            });
            store.invites.push(Invite {
                from: 3,
                to: 5,
                sent,
            });
        }
        assert_eq!(parties.accept(2, 5), Err(Refusal::TheirsFull));
        assert_eq!(parties.accept(5, 3), Err(Refusal::OwnFull));
    }

    /// Two invites crossing: the second accepts the first.
    #[test]
    fn crossing_invites_make_the_party() {
        let parties = Parties::default();
        parties.invite(1, 2).unwrap();
        assert_eq!(parties.invite(2, 1), Ok(Invited::Joined));
        let party = parties.seen(2).party.unwrap();
        assert_eq!((party.leader, party.members), (1, vec![1, 2]));
    }

    /// Invites wait 60 seconds, a party's end is told for 120.
    #[test]
    fn invites_and_ends_run_out() {
        let parties = Parties::default();
        assert!(parties.is_empty());
        parties.invite(1, 2).unwrap();
        assert!(!parties.is_empty());
        parties.pass(Duration::from_millis(19_500));
        assert_eq!(parties.seen(2).invites, [(1, 41)]);
        parties.invite(1, 2).unwrap();
        parties.pass(Duration::from_secs(59));
        assert_eq!(parties.seen(1).invites_sent, [(2, 1)]);
        parties.pass(Duration::from_secs(1));
        assert!(parties.seen(1).invites_sent.is_empty());
        assert!(parties.is_empty());
        assert_eq!(parties.accept(2, 1), Err(Refusal::InviteGone));

        parties.invite(1, 2).unwrap();
        parties.accept(2, 1).unwrap();
        parties.leave(2);
        // How it ended is no party.
        assert!(parties.is_empty());
        assert_eq!(parties.seen(1).ended.unwrap().why, Why::Left);
        parties.pass(Duration::from_secs(119));
        assert!(parties.seen(1).ended.is_some());
        parties.pass(Duration::from_secs(1));
        assert_eq!(parties.seen(1).ended, None);
    }

    /// A member who closed Recharged ends the party, which the other
    /// learns; a player who closed it loses their local player 2.
    #[test]
    fn players_who_left_end_their_parties() {
        let parties = Parties::default();
        parties.invite(1, 2).unwrap();
        parties.accept(2, 1).unwrap();
        parties.invite(3, 4).unwrap();
        parties.accept(4, 3).unwrap();
        parties.set_guest(5, true).unwrap();
        parties.set_guest(6, true).unwrap();
        let watched = parties.watched();
        assert_eq!(watched.players.len(), 6);
        // Both of 3 and 4 left: nobody learns it.
        parties.settle(&watched, &online(&[1, 6]));
        let ended = parties.seen(1).ended.unwrap();
        assert_eq!((ended.by, ended.why), (2, Why::Offline));
        assert!(parties.seen(1).party.is_none());
        assert!(parties.seen(3).ended.is_none() && parties.seen(4).ended.is_none());
        assert!(parties.role(3) == Role::Alone && parties.role(4) == Role::Alone);
        assert!(!parties.has_guest(5) && parties.has_guest(6));

        // A party formed after the sweep looked is the next sweep's.
        let watched = parties.watched();
        parties.invite(1, 2).unwrap();
        parties.accept(2, 1).unwrap();
        parties.settle(&watched, &online(&[]));
        assert!(parties.seen(1).party.is_some());
        assert!(!parties.has_guest(6));
    }

    /// Leaving ends the party and the local player 2; signing out also
    /// ends the invites.
    #[test]
    fn leaving_and_signing_out() {
        let parties = Parties::default();
        parties.leave(1);
        parties.set_guest(1, true).unwrap();
        parties.leave(1);
        assert!(!parties.has_guest(1));
        parties.invite(1, 2).unwrap();
        parties.accept(2, 1).unwrap();
        assert_eq!(parties.set_guest(1, true), Err(Refusal::OwnFull));
        parties.invite(3, 1).unwrap_err();
        parties.sign_out(1);
        let ended = parties.seen(2).ended.unwrap();
        assert_eq!((ended.by, ended.why), (1, Why::Left));
        parties.invite(3, 1).unwrap();
        parties.invite(1, 4).unwrap();
        parties.sign_out(1);
        assert!(parties.seen(3).invites_sent.is_empty() && parties.seen(4).invites.is_empty());

        // A local player 2 takes the invites either way.
        parties.invite(3, 1).unwrap();
        parties.invite(1, 4).unwrap();
        parties.set_guest(1, true).unwrap();
        assert_eq!(parties.local_players(1), 2);
        assert_eq!((parties.team_size(1), parties.partner(1)), (2, None));
        assert!(parties.seen(1).lively());
        assert!(parties.seen(3).invites_sent.is_empty() && parties.seen(4).invites.is_empty());
        assert_eq!(
            parties.shapes(),
            Shapes {
                paired: vec![],
                guests: vec![1]
            }
        );
        assert!(!parties.is_empty());
    }

    /// A request that panicked while it held the store leaves it usable.
    #[test]
    fn a_panic_leaves_the_store_usable() {
        let parties = Parties::default();
        parties.invite(1, 2).unwrap();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _store = parties.store();
            panic!("a request panics");
        }));
        assert!(panicked.is_err() && parties.store.is_poisoned());
        assert!(parties.invited(1, 2));
        parties.accept(2, 1).unwrap();
        assert_eq!(parties.role(1), Role::Leader);
    }
}
