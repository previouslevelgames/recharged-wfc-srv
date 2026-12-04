//! RANKED tickets (docs/profiles.md, "RANKED tickets"). A RANKED draft
//! outside a set sorts its two players by their mariostrikers.gg ELO, which
//! each game tells the other. So that no game can tell another ELO than its
//! player's, the server signs it: a ticket says a WFC profile's ELO and when
//! the server said it, under the server's Ed25519 signature. A game gets its
//! own player's ticket with their standing and sends it in its draft entry;
//! the other game checks it with the key that came with its own ticket.
//!
//! A ticket is 76 bytes: the WFC profile (u32), the ELO (i32, -1 for none),
//! the Unix time it was signed at (u32), little-endian, then the signature
//! of [`DOMAIN`] followed by those 12 bytes.

use std::time::{SystemTime, UNIX_EPOCH};

use ring::signature::{Ed25519KeyPair, KeyPair};

/// A ticket's length: its 12 bytes, then the signature's 64.
pub const TICKET_LEN: usize = 76;
const FIELDS_LEN: usize = 12;
/// What the signature covers before the fields, so that it signs nothing but
/// a RANKED ticket.
const DOMAIN: &[u8; 4] = b"RRT1";
/// The ELOs a ticket says: the game takes no other.
const MAX_ELO: i64 = 1_000_000;

/// The key the server signs tickets with.
pub struct TicketKey {
    pair: Ed25519KeyPair,
}

impl TicketKey {
    /// The key of `RANKED_TICKET_KEY`'s 32-byte seed.
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        Self {
            pair: Ed25519KeyPair::from_seed_unchecked(seed).expect("any 32 bytes make a key"),
        }
    }

    /// A key for this run alone, without `RANKED_TICKET_KEY`: a restart makes
    /// another, and the tickets of the one before stop agreeing with it.
    pub fn for_this_run() -> Self {
        Self::from_seed(&rand::random())
    }

    /// The public key, which games check tickets with.
    pub fn public_key(&self) -> [u8; 32] {
        self.pair
            .public_key()
            .as_ref()
            .try_into()
            .expect("an Ed25519 public key is 32 bytes")
    }

    /// The ticket of WFC profile `profile_id` with `elo` (none: no ELO), as
    /// signed at Unix time `at`.
    pub fn sign(&self, profile_id: i32, elo: Option<i64>, at: u32) -> [u8; TICKET_LEN] {
        let elo = elo
            .filter(|elo| (0..MAX_ELO).contains(elo))
            .map_or(-1, |elo| elo as i32);
        let mut ticket = [0; TICKET_LEN];
        ticket[0..4].copy_from_slice(&(profile_id as u32).to_le_bytes());
        ticket[4..8].copy_from_slice(&elo.to_le_bytes());
        ticket[8..12].copy_from_slice(&at.to_le_bytes());
        let mut signed = [0; DOMAIN.len() + FIELDS_LEN];
        signed[..DOMAIN.len()].copy_from_slice(DOMAIN);
        signed[DOMAIN.len()..].copy_from_slice(&ticket[..FIELDS_LEN]);
        ticket[FIELDS_LEN..].copy_from_slice(self.pair.sign(&signed).as_ref());
        ticket
    }

    /// [`TicketKey::sign`] now.
    pub fn sign_now(&self, profile_id: i32, elo: Option<i64>) -> [u8; TICKET_LEN] {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        self.sign(profile_id, elo, u32::try_from(now).unwrap_or(u32::MAX))
    }
}

/// `bytes` in hexadecimal, as the log says a public key.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `RANKED_TICKET_KEY`: the seed as 64 hexadecimal digits.
pub fn parse_seed(text: &str) -> Result<[u8; 32], String> {
    let text = text.trim();
    let invalid = || "RANKED_TICKET_KEY: give 64 hexadecimal digits (32 bytes)".to_owned();
    if text.len() != 64 || !text.is_ascii() {
        return Err(invalid());
    }
    let mut seed = [0; 32];
    for (byte, pair) in seed.iter_mut().zip(text.as_bytes().chunks(2)) {
        let pair = std::str::from_utf8(pair).map_err(|_| invalid())?;
        *byte = u8::from_str_radix(pair, 16).map_err(|_| invalid())?;
    }
    Ok(seed)
}

#[cfg(test)]
mod tests {
    use ring::signature::{ED25519, UnparsedPublicKey};

    use super::*;

    /// The client's tests check the same ticket (tests/ranked_ticket.cpp):
    /// seed 2a…2a, WFC profile 1000000001, ELO 1234, signed at 1764800000.
    const SEED: [u8; 32] = [0x2a; 32];
    const PUBLIC_KEY: &str = "197f6b23e16c8532c6abc838facd5ea789be0c76b2920334039bfa8b3d368d61";
    const TICKET: &str = "01ca9a3bd204000000b630691a9716a5514c7bc8bc3156b1abc98c7427c9a81769a35cd84597d415c59d2db741671977d0a64c3229d9dc6be2f5cf2604eda27d5c530f6366fddc3a872e400c";

    #[test]
    fn a_ticket_says_the_profile_the_elo_and_the_time_signed() {
        let key = TicketKey::from_seed(&SEED);
        let ticket = key.sign(1_000_000_001, Some(1234), 1_764_800_000);
        assert_eq!(hex(&key.public_key()), PUBLIC_KEY);
        assert_eq!(hex(&ticket), TICKET);
        assert_eq!(&ticket[0..4], &1_000_000_001u32.to_le_bytes());
        assert_eq!(&ticket[4..8], &1234i32.to_le_bytes());
        assert_eq!(&ticket[8..12], &1_764_800_000u32.to_le_bytes());

        let mut signed = b"RRT1".to_vec();
        signed.extend_from_slice(&ticket[..12]);
        let public = UnparsedPublicKey::new(&ED25519, key.public_key());
        assert!(public.verify(&signed, &ticket[12..]).is_ok());
        // Another ELO, the same signature: no.
        signed[8] ^= 1;
        assert!(public.verify(&signed, &ticket[12..]).is_err());
    }

    #[test]
    fn no_elo_or_one_out_of_range_is_minus_one() {
        let key = TicketKey::from_seed(&SEED);
        for elo in [None, Some(-5), Some(MAX_ELO)] {
            let ticket = key.sign(1_000_000_001, elo, 1);
            assert_eq!(&ticket[4..8], &(-1i32).to_le_bytes(), "{elo:?}");
        }
    }

    #[test]
    fn the_seed_is_64_hexadecimal_digits() {
        assert_eq!(parse_seed(&"2a".repeat(32)), Ok(SEED));
        assert_eq!(parse_seed(&format!(" {} ", "2A".repeat(32))), Ok(SEED));
        assert!(parse_seed(&"2a".repeat(31)).is_err());
        assert!(parse_seed(&"zz".repeat(32)).is_err());
        assert!(parse_seed(&"é".repeat(32)).is_err());
    }

    #[test]
    fn keys_for_a_run_differ() {
        assert_ne!(
            TicketKey::for_this_run().public_key(),
            TicketKey::for_this_run().public_key()
        );
    }
}
