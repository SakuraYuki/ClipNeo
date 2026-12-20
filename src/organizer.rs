use crate::history::Entry;
use chrono::{DateTime, Utc};
pub use clipneo_core::{Organizer, Selection};
pub fn candidate(rules: &Organizer, e: &Entry, now: DateTime<Utc>) -> bool {
    e.modified.is_some()
        && !e.pinned
        && !e.starred
        && !rules.members.contains_key(&e.key)
        && e.text_len().is_some_and(|n| n > rules.limit)
        && e.used <= (now - chrono::Duration::days(rules.days)).timestamp_micros()
}
#[derive(Clone, Copy)]
pub enum Mark {
    Pin(bool),
    Star(bool),
}

pub enum Change {
    Save(Organizer),
    Delete(Selection),
    DeleteOne(Selection),
    Mark { key: String, mark: Mark },
}
