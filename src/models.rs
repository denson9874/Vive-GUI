use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeatureCatalog {
    pub title: String,
    pub source_url: String,
    pub source_updated_at: Option<String>,
    pub http_last_modified: Option<String>,
    pub fetched_at: DateTime<Utc>,
    pub content_hash: String,
    pub groups: Vec<FeatureGroup>,
}

impl FeatureCatalog {
    pub fn empty(source_url: impl Into<String>) -> Self {
        Self {
            title: "ViveTool codes".to_owned(),
            source_url: source_url.into(),
            source_updated_at: None,
            http_last_modified: None,
            fetched_at: Utc::now(),
            content_hash: String::new(),
            groups: Vec::new(),
        }
    }

    pub fn all_entries(&self) -> impl Iterator<Item = &FeatureEntry> {
        self.groups.iter().flat_map(|group| group.entries.iter())
    }

    pub fn all_ids(&self) -> BTreeSet<u64> {
        self.all_entries()
            .flat_map(|entry| entry.ids.iter().copied())
            .collect()
    }

    pub fn total_entries(&self) -> usize {
        self.groups.iter().map(|group| group.entries.len()).sum()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeatureGroup {
    pub path: Vec<String>,
    pub entries: Vec<FeatureEntry>,
}

impl FeatureGroup {
    pub fn label(&self) -> String {
        self.path.join(" / ")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeatureEntry {
    pub ids: Vec<u64>,
    pub description: String,
    pub group_path: Vec<String>,
    pub source_url: String,
    pub first_seen_at: DateTime<Utc>,
}

impl FeatureEntry {
    pub fn id_label(&self) -> String {
        self.ids
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(",")
    }

    pub fn matches_query(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return true;
        }

        self.id_label().contains(&query)
            || self.description.to_lowercase().contains(&query)
            || self
                .group_path
                .iter()
                .any(|part| part.to_lowercase().contains(&query))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseNote {
    pub detected_at: DateTime<Utc>,
    pub source_updated_at: Option<String>,
    pub http_last_modified: Option<String>,
    pub content_hash: String,
    pub added_entries: Vec<FeatureEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ViveToolInstall {
    pub version: String,
    pub asset_name: String,
    pub download_url: String,
    pub exe_path: String,
    pub installed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QueryResult {
    pub id: u64,
    pub status: FeatureStatus,
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum FeatureStatus {
    Active,
    NotActive,
    Default,
    Unknown,
    RebootMayBeRequired,
}

impl FeatureStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::NotActive => "Not Active",
            Self::Default => "Default",
            Self::Unknown => "Unknown",
            Self::RebootMayBeRequired => "Reboot May Be Required",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OperationLog {
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub ids: Vec<u64>,
    pub restore_point_requested: bool,
    pub pre_query: Vec<QueryResult>,
    pub enable_stdout: String,
    pub enable_stderr: String,
    pub enable_exit_code: Option<i32>,
    pub post_query: Vec<QueryResult>,
}
