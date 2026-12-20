use crate::history::Entry;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Organizer {
    pub revision: i64,
    pub groups: Vec<String>,
    pub members: BTreeMap<String, String>,
    pub enabled: bool,
    pub limit: usize,
    pub days: i64,
}

impl Default for Organizer {
    fn default() -> Self {
        Self {
            revision: 0,
            groups: Vec::new(),
            members: BTreeMap::new(),
            enabled: false,
            limit: 10000,
            days: 7,
        }
    }
}

impl Organizer {
    pub fn rename(&mut self, old: Option<&str>, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty()
            || name.encode_utf16().count() > 40
            || self.groups.iter().any(|g| g == name)
        {
            return false;
        }
        if let Some(old) = old {
            let Some(group) = self.groups.iter_mut().find(|g| g.as_str() == old) else {
                return false;
            };
            *group = name.to_owned();
            for g in self.members.values_mut().filter(|g| g.as_str() == old) {
                *g = name.to_owned();
            }
        } else {
            self.groups.push(name.to_owned());
        }
        true
    }

    pub fn dissolve(&mut self, name: &str) {
        self.groups.retain(|g| g != name);
        self.members.retain(|_, g| g != name);
    }

    pub fn candidate(&self, e: &Entry, now: DateTime<Utc>) -> bool {
        e.modified.is_some()
            && !e.pinned
            && !e.starred
            && !self.members.contains_key(&e.key)
            && e.text_len().is_some_and(|n| n > self.limit)
            && e.used <= (now - chrono::Duration::days(self.days)).timestamp_micros()
    }
}

#[derive(Serialize)]
pub struct Selection {
    pub revision: i64,
    pub items: BTreeMap<String, i64>,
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
