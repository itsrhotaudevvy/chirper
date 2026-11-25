//! The state file of a login: the sync position and the room cache, in `state.json` under the
//! login's private data directory. Written atomically and readable by its owner only.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use chirper_bridge::{Error, Result};

use crate::chats::RoomInfo;

/// The file name under the login's data directory.
const FILE: &str = "state.json";

/// What survives a restart.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateFile {
    /// The `next_batch` of the last sync that was applied.
    #[serde(default)]
    pub since: Option<String>,
    /// Every room the account knows, joined or invited, by room id.
    #[serde(default)]
    pub rooms: BTreeMap<String, RoomInfo>,
}

fn path(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

/// Load the state. A missing or unreadable file is an empty state: the next sync starts over.
pub fn load(dir: &Path) -> StateFile {
    let Ok(bytes) = fs::read(path(dir)) else {
        return StateFile::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

/// Write the state atomically: a temporary file with mode 0600, then a rename over the old one.
pub fn save(dir: &Path, state: &StateFile) -> Result<()> {
    let bytes = serde_json::to_vec(state)
        .map_err(|e| Error::Internal(format!("the Matrix state does not encode: {e}")))?;
    let target = path(dir);
    let temporary = dir.join(format!("{FILE}.tmp"));
    write_private(&temporary, &bytes)
        .and_then(|()| fs::rename(&temporary, &target))
        .map_err(|e| Error::Internal(format!("saving the Matrix state failed: {e}")))
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    fs::write(path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("chirper-matrix-{name}-{nanos}"));
        fs::create_dir_all(&dir).expect("scratch directory");
        dir
    }

    #[test]
    fn the_state_round_trips_and_missing_files_are_empty() {
        let dir = scratch("roundtrip");
        assert!(load(&dir).rooms.is_empty());
        let mut state = StateFile {
            since: Some("s72_1".to_owned()),
            ..StateFile::default()
        };
        state.rooms.insert(
            "!a:x".to_owned(),
            RoomInfo {
                name: "General".to_owned(),
                ..RoomInfo::default()
            },
        );
        save(&dir, &state).expect("saved");
        let loaded = load(&dir);
        assert_eq!(loaded.since.as_deref(), Some("s72_1"));
        assert_eq!(loaded.rooms["!a:x"].name, "General");
    }

    #[cfg(unix)]
    #[test]
    fn the_state_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("mode");
        save(&dir, &StateFile::default()).expect("saved");
        let mode = fs::metadata(path(&dir))
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
