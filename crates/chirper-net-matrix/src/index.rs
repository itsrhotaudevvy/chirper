//! What the session and the sync task both need and neither owns: the reactions on each message,
//! the last event of each room (for read receipts without an explicit event), and the history
//! cursor of each room. Memory only; the sync rebuilds it, and the state file keeps the cursors.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use chirper_bridge::{Reaction, RemoteUser};

/// One reaction event: who put which key on which message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReactionEntry {
    pub target: String,
    pub key: String,
    pub sender: String,
}

/// The shared index. Callers hold the lock only for a synchronous step.
#[derive(Default, Debug)]
pub struct Index {
    /// Reaction event id to its entry, so a redaction of a reaction can be placed.
    by_event: HashMap<String, ReactionEntry>,
    /// Message id to key to the senders of that key, for the full set of reactions.
    by_target: HashMap<String, BTreeMap<String, BTreeSet<String>>>,
    last_event: HashMap<String, String>,
    prev_batch: HashMap<String, String>,
}

/// The index as the session and the sync task share it.
pub type Shared = Arc<Mutex<Index>>;

/// A new shared index.
pub fn shared() -> Shared {
    Arc::new(Mutex::new(Index::default()))
}

/// Lock the shared index. A poisoned lock still holds consistent maps, so it is read anyway.
pub fn lock(shared: &Shared) -> MutexGuard<'_, Index> {
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Index {
    /// Record a reaction event. Recording the same event twice changes nothing.
    pub fn add_reaction(&mut self, event: &str, entry: ReactionEntry) {
        self.by_target
            .entry(entry.target.clone())
            .or_default()
            .entry(entry.key.clone())
            .or_default()
            .insert(entry.sender.clone());
        self.by_event.insert(event.to_owned(), entry);
    }

    /// Forget a reaction event (it was redacted). Returns what it was, when it was known.
    pub fn remove_reaction(&mut self, event: &str) -> Option<ReactionEntry> {
        let entry = self.by_event.remove(event)?;
        if let Some(keys) = self.by_target.get_mut(&entry.target) {
            if let Some(senders) = keys.get_mut(&entry.key) {
                senders.remove(&entry.sender);
                if senders.is_empty() {
                    keys.remove(&entry.key);
                }
            }
            if keys.is_empty() {
                self.by_target.remove(&entry.target);
            }
        }
        Some(entry)
    }

    /// The reaction event of `sender` with `key` on `target`, when the index knows it.
    pub fn reaction_event(&self, target: &str, key: &str, sender: &str) -> Option<String> {
        self.by_event
            .iter()
            .find(|(_, entry)| entry.target == target && entry.key == key && entry.sender == sender)
            .map(|(event, _)| event.clone())
    }

    /// The full reaction set of a message, as the bridge model wants it.
    pub fn reactions_of(&self, target: &str, me: &str) -> Vec<Reaction> {
        let Some(keys) = self.by_target.get(target) else {
            return Vec::new();
        };
        keys.iter()
            .map(|(key, senders)| Reaction {
                key: key.clone(),
                count: i64::try_from(senders.len()).unwrap_or(i64::MAX),
                from_me: senders.contains(me),
                senders: senders
                    .iter()
                    .map(|id| RemoteUser {
                        id: id.clone(),
                        ..RemoteUser::default()
                    })
                    .collect(),
            })
            .collect()
    }

    /// Remember the newest event seen in a room.
    pub fn note_event(&mut self, room: &str, event: &str) {
        self.last_event.insert(room.to_owned(), event.to_owned());
    }

    /// The newest event seen in a room.
    pub fn last_event(&self, room: &str) -> Option<&str> {
        self.last_event.get(room).map(String::as_str)
    }

    /// Remember the history cursor of a room from a sync.
    pub fn set_prev_batch(&mut self, room: &str, token: &str) {
        self.prev_batch.insert(room.to_owned(), token.to_owned());
    }

    /// The history cursor of a room, when a sync has given one.
    pub fn prev_batch(&self, room: &str) -> Option<&str> {
        self.prev_batch.get(room).map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(target: &str, key: &str, sender: &str) -> ReactionEntry {
        ReactionEntry {
            target: target.to_owned(),
            key: key.to_owned(),
            sender: sender.to_owned(),
        }
    }

    #[test]
    fn reactions_aggregate_per_key_and_sender() {
        let mut index = Index::default();
        index.add_reaction("$r1", entry("$m", "👍", "@a:x"));
        index.add_reaction("$r2", entry("$m", "👍", "@b:x"));
        index.add_reaction("$r3", entry("$m", "🎉", "@me:x"));
        index.add_reaction("$r1", entry("$m", "👍", "@a:x"));
        let reactions = index.reactions_of("$m", "@me:x");
        let thumbs = reactions.iter().find(|r| r.key == "👍").expect("thumbs");
        assert_eq!(thumbs.count, 2);
        assert!(!thumbs.from_me);
        let party = reactions.iter().find(|r| r.key == "🎉").expect("party");
        assert!(party.from_me);
    }

    #[test]
    fn a_redaction_removes_its_reaction_only() {
        let mut index = Index::default();
        index.add_reaction("$r1", entry("$m", "👍", "@a:x"));
        index.add_reaction("$r2", entry("$m", "👍", "@b:x"));
        assert_eq!(
            index.remove_reaction("$r1"),
            Some(entry("$m", "👍", "@a:x"))
        );
        assert_eq!(index.remove_reaction("$r1"), None);
        assert_eq!(index.reactions_of("$m", "@me:x")[0].count, 1);
        index.remove_reaction("$r2");
        assert!(index.reactions_of("$m", "@me:x").is_empty());
    }

    #[test]
    fn own_reactions_are_found_for_removal() {
        let mut index = Index::default();
        index.add_reaction("$mine", entry("$m", "👍", "@me:x"));
        assert_eq!(
            index.reaction_event("$m", "👍", "@me:x").as_deref(),
            Some("$mine")
        );
        assert_eq!(index.reaction_event("$m", "👍", "@other:x"), None);
    }
}
