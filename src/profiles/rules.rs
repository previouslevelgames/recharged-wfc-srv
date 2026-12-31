//! The rules a match is played by (docs/profiles.md, "Rules"): gameplay
//! tweaks, skill level, how a game ends, the games of a series, the stadium
//! and the game's three cheats. The server's admins set rule sets; a
//! challenge plays by one of them or by rules of its own, and RANKED outside
//! a set by the official one, when an admin made one official. The port
//! applies them in both games.
//! Both must play by the very same rules, or the match goes out of sync, so
//! the server pairs two games only once both confirmed the rules' hash.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::PgPool;

/// The port's gameplay tweaks a rule set may switch on: the ones that change
/// play for both teams alike, and mirror match (both players may draft the
/// same captain; 1.2 clients from its release on). Its other tweaks stay off
/// in a match. Fair ball contests (Defender's priority) are on in every other
/// online game; a set plays them only when its rules have them.
pub const TWEAKS: [&str; 5] = [
    "fair_ball_contests",
    "fast_terrain",
    "mirror_match",
    "no_mega_strikes",
    "thunder_island_walls",
];
/// The game's skill levels (`GameplaySettings::eSkillLevel`).
pub const SKILLS: [&str; 5] = ["training", "rookie", "professional", "superstar", "legend"];
/// The stadiums a match can be played in (`eStadiumID` without the low-poly
/// one; the Classroom is the game's tutorial field), or `random`: the host
/// picks one, as in the game.
pub const STADIUMS: [&str; 17] = [
    "battle_dome",
    "bowser_stadium",
    "crater_field",
    "crystal_canyon",
    "the_dump",
    "galactic_stadium",
    "konga_coliseum",
    "lava_pit",
    "pipeline_central",
    "storm_ship",
    "the_palace",
    "thunder_island",
    "the_underground",
    "the_vice",
    "the_wastelands",
    "sand_tomb",
    "the_classroom",
];
/// Games in a series.
pub const SERIES: [u8; 4] = [1, 3, 5, 7];
/// The game's cheats, by the names its settings screen shows, in the order
/// of its enums: the stadium (`eEnvironmentCheat`), the players
/// (`ePlayerCheat`) and the power-ups (`ePowerupCheat`).
pub const STADIUM_CHEATS: [&str; 6] = [
    "none",
    "secure_stadiums",
    "power_shortage",
    "high_voltage",
    "field_tilt",
    "always_white_ball",
];
pub const PLAYER_CHEATS: [&str; 5] = [
    "none",
    "devastating_hits",
    "safe_megastrike",
    "always_sidekick_skillshot",
    "classic_mode",
];
pub const POWERUP_CHEATS: [&str; 12] = [
    "none",
    "explosives",
    "freezing",
    "shells",
    "giant",
    "accelerator",
    "peelin_out",
    "seek_and_destroy",
    "bombs_away",
    "super_captains",
    "infinite",
    "no_power_ups",
];

/// A rule set's rules. Serialized in this field order with the tweaks
/// sorted, which is what [`Rules::hash`] hashes.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    pub tweaks: Vec<String>,
    /// The CPU's skill: no effect on a match between two games (the game
    /// gives both teams the human level), kept for the rules' form.
    #[serde(default = "rookie")]
    pub skill: String,
    /// `time` or `goals`: what ends a game.
    pub limit: String,
    /// A game's length in seconds, when time ends it.
    pub time: u32,
    /// The goals that end a game, when goals do.
    pub goals: u32,
    /// Games in the series.
    pub games: u8,
    /// One of [`STADIUMS`], or `random`.
    pub stadium: String,
    /// One of [`STADIUM_CHEATS`].
    #[serde(default = "none")]
    pub stadium_cheat: String,
    /// One of [`PLAYER_CHEATS`].
    #[serde(default = "none")]
    pub player_cheat: String,
    /// One of [`POWERUP_CHEATS`].
    #[serde(default = "none")]
    pub powerup_cheat: String,
}

fn rookie() -> String {
    "rookie".into()
}

fn none() -> String {
    "none".into()
}

impl Rules {
    /// The rules if they are valid, with the tweaks sorted and once each;
    /// otherwise what is wrong.
    pub fn check(mut self) -> Result<Self, String> {
        self.tweaks.sort();
        self.tweaks.dedup();
        if let Some(tweak) = self
            .tweaks
            .iter()
            .find(|tweak| !TWEAKS.contains(&tweak.as_str()))
        {
            return Err(format!(
                "tweaks: {tweak} is not one of {}",
                TWEAKS.join(", ")
            ));
        }
        if !SKILLS.contains(&self.skill.as_str()) {
            return Err(format!("skill: one of {}", SKILLS.join(", ")));
        }
        if !matches!(self.limit.as_str(), "time" | "goals") {
            return Err("limit: time or goals".into());
        }
        if !(60..=900).contains(&self.time) || !self.time.is_multiple_of(30) {
            return Err("time: 60 to 900 seconds, in steps of 30".into());
        }
        if !(1..=10).contains(&self.goals) {
            return Err("goals: 1 to 10".into());
        }
        if !SERIES.contains(&self.games) {
            return Err("games: 1, 3, 5 or 7".into());
        }
        if self.stadium != "random" && !STADIUMS.contains(&self.stadium.as_str()) {
            return Err(format!("stadium: random or one of {}", STADIUMS.join(", ")));
        }
        for (field, value, names) in [
            ("stadium_cheat", &self.stadium_cheat, &STADIUM_CHEATS[..]),
            ("player_cheat", &self.player_cheat, &PLAYER_CHEATS[..]),
            ("powerup_cheat", &self.powerup_cheat, &POWERUP_CHEATS[..]),
        ] {
            if !names.contains(&value.as_str()) {
                return Err(format!("{field}: one of {}", names.join(", ")));
            }
        }
        Ok(self)
    }

    /// The rules as JSON, in their canonical form.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("rules serialize")
    }

    /// SHA-256 of [`Rules::to_json`], in lowercase hex.
    pub fn hash(&self) -> String {
        Sha256::digest(self.to_json().as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// What a Recharged game says it plays RANKED by with these rules (`RR`,
    /// docs/profiles.md, "Official RANKED rules"), and a match's sides keep
    /// (`online_match_sides.rules`).
    pub fn ranked_key(&self) -> i64 {
        ranked_key(&self.hash())
    }

    /// Rules read back from the database: checked when they were saved.
    pub fn from_json(json: &str) -> Result<Self, String> {
        serde_json::from_str::<Self>(json)
            .map_err(|error| error.to_string())?
            .check()
    }
}

/// A rule set as the launcher and `/admin` see it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RuleSet {
    pub id: i64,
    pub name: String,
    pub rules: Rules,
    pub hash: String,
    /// RANKED outside a set plays by it (at most one is). Rules of a
    /// challenge's own are not.
    pub official: bool,
}

/// Why a rule set could not be saved.
#[derive(Debug, PartialEq)]
pub enum SaveError {
    Invalid(String),
    NameTaken,
    NotFound,
}

pub async fn list(pool: &PgPool) -> Result<Vec<RuleSet>, sqlx::Error> {
    let rows =
        sqlx::query!("SELECT rule_set_id, name, rules, official FROM rule_sets ORDER BY name")
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| rule_set(row.rule_set_id, row.name, &row.rules, row.official))
        .collect())
}

pub async fn get(pool: &PgPool, id: i64) -> Result<Option<RuleSet>, sqlx::Error> {
    let row = sqlx::query!(
        "SELECT rule_set_id, name, rules, official FROM rule_sets WHERE rule_set_id = $1",
        id,
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|row| rule_set(row.rule_set_id, row.name, &row.rules, row.official)))
}

/// Saves a new rule set (`id` none) or changes one. Matches made earlier keep
/// the rules they were made with. `official`: whether RANKED plays by it
/// from now on (made official, no longer by the rule set that was); none
/// keeps what it was (a new one is not).
pub async fn save(
    pool: &PgPool,
    id: Option<i64>,
    name: &str,
    rules: Rules,
    official: Option<bool>,
) -> Result<Result<RuleSet, SaveError>, sqlx::Error> {
    let name = name.trim();
    if !(1..=48).contains(&name.chars().count()) {
        return Ok(Err(SaveError::Invalid("name: 1 to 48 characters".into())));
    }
    let rules = match rules.check() {
        Ok(rules) => rules,
        Err(error) => return Ok(Err(SaveError::Invalid(error))),
    };
    let json = rules.to_json();
    // A refused save changes nothing: the other rule set stays official.
    let mut tx = pool.begin().await?;
    if official == Some(true) {
        sqlx::query!(
            "UPDATE rule_sets SET official = false, updated_at = now()
             WHERE official AND rule_set_id IS DISTINCT FROM $1",
            id,
        )
        .execute(&mut *tx)
        .await?;
    }
    let saved = match id {
        None => sqlx::query!(
            "INSERT INTO rule_sets (name, rules, official) VALUES ($1, $2, $3)
                 ON CONFLICT (name) DO NOTHING
                 RETURNING rule_set_id, official",
            name,
            json,
            official.unwrap_or(false),
        )
        .fetch_optional(&mut *tx)
        .await?
        .map(|row| (row.rule_set_id, row.official)),
        Some(id) => {
            if sqlx::query_scalar!(
                "SELECT rule_set_id FROM rule_sets WHERE name = $1 AND rule_set_id <> $2",
                name,
                id,
            )
            .fetch_optional(&mut *tx)
            .await?
            .is_some()
            {
                return Ok(Err(SaveError::NameTaken));
            }
            let updated = sqlx::query!(
                "UPDATE rule_sets
                 SET name = $2, rules = $3, official = coalesce($4, official), updated_at = now()
                 WHERE rule_set_id = $1
                 RETURNING rule_set_id, official",
                id,
                name,
                json,
                official,
            )
            .fetch_optional(&mut *tx)
            .await?
            .map(|row| (row.rule_set_id, row.official));
            if updated.is_none() {
                return Ok(Err(SaveError::NotFound));
            }
            updated
        }
    };
    let Some((id, official)) = saved else {
        return Ok(Err(SaveError::NameTaken));
    };
    tx.commit().await?;
    Ok(Ok(RuleSet {
        id,
        name: name.to_owned(),
        hash: rules.hash(),
        rules,
        official,
    }))
}

pub async fn delete(pool: &PgPool, id: i64) -> Result<bool, sqlx::Error> {
    let deleted = sqlx::query!("DELETE FROM rule_sets WHERE rule_set_id = $1", id)
        .execute(pool)
        .await?
        .rows_affected();
    Ok(deleted == 1)
}

/// The first 31 bits of a rules' `hash`, at least 1 (0 is the game's own
/// rules), as the game reckons them.
fn ranked_key(hash: &str) -> i64 {
    let first = hash
        .get(..8)
        .and_then(|digits| u32::from_str_radix(digits, 16).ok())
        .unwrap_or(0);
    i64::from((first >> 1).max(1))
}

fn rule_set(id: i64, name: String, json: &str, official: bool) -> Option<RuleSet> {
    match Rules::from_json(json) {
        Ok(rules) => Some(RuleSet {
            id,
            name,
            hash: rules.hash(),
            rules,
            official,
        }),
        Err(error) => {
            tracing::warn!(target: "profiles", id, %error, "rule set not understood");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn competitive() -> Rules {
        Rules {
            tweaks: vec![
                "thunder_island_walls".into(),
                "no_mega_strikes".into(),
                "fast_terrain".into(),
                "no_mega_strikes".into(),
            ],
            skill: "rookie".into(),
            limit: "time".into(),
            time: 180,
            goals: 5,
            games: 3,
            stadium: "random".into(),
            stadium_cheat: "none".into(),
            player_cheat: "none".into(),
            powerup_cheat: "none".into(),
        }
    }

    #[test]
    fn the_ranked_key_is_the_hash_s_first_31_bits() {
        assert_eq!(
            ranked_key(&format!("ffffffff{}", "0".repeat(56))),
            0x7fff_ffff
        );
        assert_eq!(
            ranked_key(&format!("80000001{}", "0".repeat(56))),
            0x4000_0000
        );
        assert_eq!(ranked_key(&format!("00000001{}", "0".repeat(56))), 1);
    }

    #[test]
    fn rules_are_canonical_and_hashed() {
        let rules = competitive().check().unwrap();
        assert_eq!(
            rules.tweaks,
            ["fast_terrain", "no_mega_strikes", "thunder_island_walls"]
        );
        assert_eq!(
            rules.to_json(),
            r#"{"tweaks":["fast_terrain","no_mega_strikes","thunder_island_walls"],"skill":"rookie","limit":"time","time":180,"goals":5,"games":3,"stadium":"random","stadium_cheat":"none","player_cheat":"none","powerup_cheat":"none"}"#
        );
        assert_eq!(rules.hash().len(), 64);
        assert_eq!(Rules::from_json(&rules.to_json()).unwrap(), rules);
        // Rules saved before the cheats (and a challenge without a skill)
        // read with none and the rookie level.
        assert_eq!(
            Rules::from_json(
                r#"{"tweaks":["fast_terrain","no_mega_strikes","thunder_island_walls"],"limit":"time","time":180,"goals":5,"games":3,"stadium":"random"}"#
            )
            .unwrap(),
            rules
        );
        // Mirror match and fair ball contests sort in with the others.
        let mut mirror = competitive();
        mirror.tweaks.push("mirror_match".into());
        mirror.tweaks.push("fair_ball_contests".into());
        assert_eq!(
            mirror.check().unwrap().tweaks,
            [
                "fair_ball_contests",
                "fast_terrain",
                "mirror_match",
                "no_mega_strikes",
                "thunder_island_walls"
            ]
        );
    }

    #[test]
    fn invalid_rules_say_what_is_wrong() {
        type Change = fn(&mut Rules);
        let cases: [(&str, Change); 10] = [
            ("tweaks", |rules| rules.tweaks.push("super_team".into())),
            ("skill", |rules| rules.skill = "easy".into()),
            ("limit", |rules| rules.limit = "score".into()),
            ("time", |rules| rules.time = 185),
            ("goals", |rules| rules.goals = 0),
            ("games", |rules| rules.games = 2),
            ("stadium", |rules| rules.stadium = "low_poly_stadium".into()),
            ("stadium_cheat", |rules| rules.stadium_cheat = "tilt".into()),
            ("player_cheat", |rules| {
                rules.player_cheat = "glass_jaw".into()
            }),
            ("powerup_cheat", |rules| {
                rules.powerup_cheat = "butterfingers".into()
            }),
        ];
        for (field, change) in cases {
            let mut rules = competitive();
            change(&mut rules);
            let error = rules.check().unwrap_err();
            assert!(error.starts_with(field), "{field}: {error}");
        }
        assert!(Rules::from_json(r#"{"tweaks": []}"#).is_err());
        assert!(
            Rules::from_json(
                r#"{"tweaks":[],"skill":"rookie","limit":"time","time":180,"goals":5,"games":3,"stadium":"random","cheats":true}"#
            )
            .is_err()
        );
    }

    #[sqlx::test]
    async fn the_seeded_rule_sets_are_valid(pool: PgPool) {
        let sets = list(&pool).await.unwrap();
        let names: Vec<&str> = sets.iter().map(|set| set.name.as_str()).collect();
        assert_eq!(names, ["Competitive", "Retail ranked"]);
        assert_eq!(
            sets[0].rules.tweaks,
            [
                "fair_ball_contests",
                "fast_terrain",
                "no_mega_strikes",
                "thunder_island_walls"
            ]
        );
        assert_eq!(sets[1].rules.tweaks, ["fair_ball_contests"]);
    }

    #[sqlx::test]
    async fn rule_sets_are_saved_and_deleted(pool: PgPool) {
        let saved = save(
            &pool,
            None,
            " Long games ",
            {
                let mut rules = competitive();
                rules.time = 300;
                rules
            },
            None,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(saved.name, "Long games");
        assert_eq!(get(&pool, saved.id).await.unwrap(), Some(saved.clone()));

        assert_eq!(
            save(&pool, None, "Long games", competitive(), None)
                .await
                .unwrap(),
            Err(SaveError::NameTaken)
        );
        assert_eq!(
            save(&pool, Some(saved.id), "Competitive", competitive(), None)
                .await
                .unwrap(),
            Err(SaveError::NameTaken)
        );
        assert!(matches!(
            save(
                &pool,
                Some(saved.id),
                "Long games",
                {
                    let mut rules = competitive();
                    rules.games = 4;
                    rules
                },
                None,
            )
            .await
            .unwrap(),
            Err(SaveError::Invalid(_))
        ));
        let renamed = save(&pool, Some(saved.id), "Longer games", competitive(), None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(renamed.id, saved.id);
        assert_ne!(renamed.hash, saved.hash);

        assert!(delete(&pool, saved.id).await.unwrap());
        assert!(!delete(&pool, saved.id).await.unwrap());
        assert_eq!(
            save(&pool, Some(saved.id), "Gone", competitive(), None)
                .await
                .unwrap(),
            Err(SaveError::NotFound)
        );
    }

    #[sqlx::test]
    async fn one_rule_set_at_most_is_official(pool: PgPool) {
        let official = |sets: &[RuleSet]| {
            sets.iter()
                .filter(|set| set.official)
                .map(|set| set.name.clone())
                .collect::<Vec<_>>()
        };
        // None at first: RANKED stays the game's own.
        let sets = list(&pool).await.unwrap();
        assert!(official(&sets).is_empty());
        let (competitive_set, retail) = (&sets[0], &sets[1]);

        let saved = save(
            &pool,
            Some(competitive_set.id),
            "Competitive",
            competitive_set.rules.clone(),
            Some(true),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(saved.official);
        assert_eq!(official(&list(&pool).await.unwrap()), ["Competitive"]);
        assert!(get(&pool, saved.id).await.unwrap().unwrap().official);

        // Another made official takes it from the first, a new one too.
        save(
            &pool,
            Some(retail.id),
            "Retail ranked",
            retail.rules.clone(),
            Some(true),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(official(&list(&pool).await.unwrap()), ["Retail ranked"]);
        save(&pool, None, "Season 1", competitive(), Some(true))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(official(&list(&pool).await.unwrap()), ["Season 1"]);

        // A refused save leaves it where it was.
        assert_eq!(
            save(&pool, None, "Competitive", competitive(), Some(true))
                .await
                .unwrap(),
            Err(SaveError::NameTaken)
        );
        assert_eq!(official(&list(&pool).await.unwrap()), ["Season 1"]);

        // Saved without saying, it stays official; then it no longer is,
        // and none is.
        let season = list(&pool)
            .await
            .unwrap()
            .into_iter()
            .find(|set| set.name == "Season 1")
            .unwrap();
        let kept = save(&pool, Some(season.id), "Season 1", competitive(), None)
            .await
            .unwrap()
            .unwrap();
        assert!(kept.official);
        save(
            &pool,
            Some(season.id),
            "Season 1",
            season.rules,
            Some(false),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(official(&list(&pool).await.unwrap()).is_empty());
    }
}
