//! Ranked Rushes (docs/events.md, "Ranked Rush"): a span of time in which
//! the RANKED results that count make a standings table of their own, by
//! wins, losses, the average ELO of the opponents met and the first to win.
//! Whoever leads it when it ends wins. Admins make them on the dashboard's
//! Events page, beside tournaments; players play RANKED as always.

pub(in crate::profiles) mod routes;
pub mod store;
