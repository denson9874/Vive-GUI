use crate::models::{FeatureCatalog, FeatureEntry, OperationLog, ReleaseNote, ViveToolInstall};
use anyhow::{Context, Result};
use chrono::Utc;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppState {
    pub catalog: Option<FeatureCatalog>,
    pub release_notes: Vec<ReleaseNote>,
    pub vivetool: Option<ViveToolInstall>,
    pub operation_logs: Vec<OperationLog>,
    pub last_checked_at: Option<chrono::DateTime<Utc>>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            catalog: None,
            release_notes: Vec::new(),
            vivetool: None,
            operation_logs: Vec::new(),
            last_checked_at: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct StateStore {
    root: PathBuf,
    state_path: PathBuf,
}

impl StateStore {
    pub fn new() -> Result<Self> {
        let project_dirs = ProjectDirs::from("", "", "ViveIdManager")
            .context("failed to locate local app data directory")?;
        Self::from_root(project_dirs.data_local_dir().to_path_buf())
    }

    pub fn from_root(root: PathBuf) -> Result<Self> {
        fs::create_dir_all(&root)
            .with_context(|| format!("failed to create {}", root.display()))?;
        let state_path = root.join("state.json");
        Ok(Self { root, state_path })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn vivetool_dir(&self) -> PathBuf {
        self.root.join("vivetool")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    pub fn load(&self) -> Result<AppState> {
        if !self.state_path.exists() {
            return Ok(AppState::default());
        }

        let contents = fs::read_to_string(&self.state_path)
            .with_context(|| format!("failed to read {}", self.state_path.display()))?;
        match serde_json::from_str(&contents) {
            Ok(state) => Ok(state),
            Err(err) => {
                let corrupt_path = self
                    .state_path
                    .with_extension(format!("corrupt-{}.json", Utc::now().timestamp()));
                let _ = fs::rename(&self.state_path, corrupt_path);
                eprintln!("State file was corrupt and has been reset: {err}");
                Ok(AppState::default())
            }
        }
    }

    pub fn save(&self, state: &AppState) -> Result<()> {
        fs::create_dir_all(&self.root)
            .with_context(|| format!("failed to create {}", self.root.display()))?;
        let json = serde_json::to_string_pretty(state).context("failed to serialize app state")?;
        fs::write(&self.state_path, json)
            .with_context(|| format!("failed to write {}", self.state_path.display()))
    }
}

pub fn merge_catalog_update(
    state: &mut AppState,
    mut new_catalog: FeatureCatalog,
) -> Option<ReleaseNote> {
    let now = Utc::now();
    state.last_checked_at = Some(now);

    let old_ids = state
        .catalog
        .as_ref()
        .map(FeatureCatalog::all_ids)
        .unwrap_or_default();

    let added_entries = collect_added_entries(&new_catalog, &old_ids, now);

    if let Some(old_catalog) = &state.catalog {
        carry_forward_first_seen(old_catalog, &mut new_catalog);
    }

    let release_note = if state.catalog.is_some() && !added_entries.is_empty() {
        Some(ReleaseNote {
            detected_at: now,
            source_updated_at: new_catalog.source_updated_at.clone(),
            http_last_modified: new_catalog.http_last_modified.clone(),
            content_hash: new_catalog.content_hash.clone(),
            added_entries,
        })
    } else {
        None
    };

    if let Some(note) = &release_note {
        if !state
            .release_notes
            .iter()
            .any(|existing| existing.content_hash == note.content_hash)
        {
            state.release_notes.insert(0, note.clone());
        }
    }

    state.catalog = Some(new_catalog);
    release_note
}

fn collect_added_entries(
    catalog: &FeatureCatalog,
    old_ids: &BTreeSet<u64>,
    first_seen_at: chrono::DateTime<Utc>,
) -> Vec<FeatureEntry> {
    catalog
        .all_entries()
        .filter_map(|entry| {
            let ids = entry
                .ids
                .iter()
                .copied()
                .filter(|id| !old_ids.contains(id))
                .collect::<Vec<_>>();
            if ids.is_empty() {
                None
            } else {
                let mut added = entry.clone();
                added.ids = ids;
                added.first_seen_at = first_seen_at.clone();
                Some(added)
            }
        })
        .collect()
}

fn carry_forward_first_seen(old_catalog: &FeatureCatalog, new_catalog: &mut FeatureCatalog) {
    let mut old_seen = old_catalog
        .all_entries()
        .flat_map(|entry| {
            entry
                .ids
                .iter()
                .map(move |id| (*id, entry.first_seen_at.clone()))
        })
        .collect::<std::collections::BTreeMap<_, _>>();

    for group in &mut new_catalog.groups {
        for entry in &mut group.entries {
            if let Some(first_seen) = entry.ids.iter().find_map(|id| old_seen.remove(id)) {
                entry.first_seen_at = first_seen;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::FeatureGroup;

    fn catalog(ids: Vec<u64>) -> FeatureCatalog {
        let now = Utc::now();
        FeatureCatalog {
            title: "Test".to_owned(),
            source_url: "https://example.test".to_owned(),
            source_updated_at: Some("today".to_owned()),
            http_last_modified: None,
            fetched_at: now,
            content_hash: ids.iter().map(u64::to_string).collect::<Vec<_>>().join("-"),
            groups: vec![FeatureGroup {
                path: vec!["Root".to_owned()],
                entries: ids
                    .into_iter()
                    .map(|id| FeatureEntry {
                        ids: vec![id],
                        description: format!("Feature {id}"),
                        group_path: vec!["Root".to_owned()],
                        source_url: "https://example.test".to_owned(),
                        first_seen_at: now,
                    })
                    .collect(),
            }],
        }
    }

    #[test]
    fn first_catalog_does_not_create_release_note() {
        let mut state = AppState::default();
        let note = merge_catalog_update(&mut state, catalog(vec![12345678]));
        assert!(note.is_none());
        assert!(state.release_notes.is_empty());
    }

    #[test]
    fn only_new_ids_are_added_to_release_note() {
        let mut state = AppState::default();
        merge_catalog_update(&mut state, catalog(vec![11111111, 22222222]));
        let note = merge_catalog_update(&mut state, catalog(vec![11111111, 22222222, 33333333]))
            .expect("new id should create release note");
        assert_eq!(note.added_entries.len(), 1);
        assert_eq!(note.added_entries[0].ids, vec![33333333]);
    }

    #[test]
    fn corrupt_state_resets_cleanly() {
        let temp = tempfile::tempdir().expect("temp dir");
        let store = StateStore::from_root(temp.path().to_path_buf()).expect("store");
        fs::write(temp.path().join("state.json"), "{not-json").expect("write corrupt state");
        let state = store.load().expect("corrupt state is recoverable");
        assert!(state.catalog.is_none());
    }
}
