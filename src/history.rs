//! Undo for saved state (`docs/auto-tune.md` section 11): a revision of a
//! configuration at every save, a trash for deleted ones, and the preset of
//! each earlier apply. Kept in the state folder, apart from the settings
//! file, and bounded: 20 revisions per configuration, 30 days in the trash,
//! 5 applies.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::store::{Applied, Config};
use crate::util::now_secs;

pub const REVISIONS_KEPT: usize = 20;
pub const TRASH_DAYS: u64 = 30;
pub const APPLIES_KEPT: usize = 5;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Revision {
    pub at: u64,
    /// create, edit, favorite, recommended, reset, copy, restore, undo
    pub action: String,
    pub config_id: String,
    /// Counts up per configuration; never reused.
    pub revision: u64,
    pub config: Config,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrashEntry {
    pub deleted_at: u64,
    pub was_active: bool,
    pub config: Config,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppliedSnapshot {
    /// Counts up; never reused.
    pub id: u64,
    pub at: u64,
    /// The preset Ares ran before this apply replaced it.
    pub preset: String,
    pub applied: Option<Applied>,
    pub active: Option<String>,
    /// The configurations in that preset, for the list.
    pub config_ids: Vec<String>,
    /// The Ares build that ran it; undo switches back to it when it is kept.
    #[serde(default)]
    pub build: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Files {
    revisions: Vec<Revision>,
    trash: Vec<TrashEntry>,
    applied: Vec<AppliedSnapshot>,
}

pub struct History {
    dir: PathBuf,
    inner: Mutex<Files>,
}

fn read_json<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> T {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// `config-history.jsonl`: one revision per line, so a damaged line loses
/// only itself.
fn read_revisions(path: &Path) -> Vec<Revision> {
    std::fs::read_to_string(path)
        .map(|text| {
            text.lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect()
        })
        .unwrap_or_default()
}

impl History {
    pub fn open(state_dir: &Path) -> Self {
        let files = Files {
            revisions: read_revisions(&state_dir.join("config-history.jsonl")),
            trash: read_json(&state_dir.join("trash.json")),
            applied: read_json(&state_dir.join("applied-history.json")),
        };
        let history = Self {
            dir: state_dir.to_path_buf(),
            inner: Mutex::new(files),
        };
        history.purge_trash();
        history
    }

    fn save_revisions(&self, revisions: &[Revision]) -> Result<()> {
        let mut text = String::new();
        for revision in revisions {
            text.push_str(&serde_json::to_string(revision)?);
            text.push('\n');
        }
        crate::util::atomic_write(&self.dir.join("config-history.jsonl"), text.as_bytes())
            .context("writing config-history.jsonl")
    }

    fn save_json<T: Serialize>(&self, name: &str, value: &T) -> Result<()> {
        crate::util::atomic_write(
            &self.dir.join(name),
            serde_json::to_string_pretty(value)?.as_bytes(),
        )
        .with_context(|| format!("writing {name}"))
    }

    // -- revisions ---------------------------------------------------------

    /// Records a saved configuration. A save that changed nothing (the same
    /// configuration as the latest revision, timestamps aside) is not kept.
    pub fn record(&self, action: &str, config: &Config) -> Result<Option<u64>> {
        let mut files = self.inner.lock().unwrap();
        let latest = files
            .revisions
            .iter()
            .filter(|r| r.config_id == config.id)
            .max_by_key(|r| r.revision);
        if let Some(latest) = latest
            && same_config(&latest.config, config)
        {
            return Ok(None);
        }
        let revision = latest.map_or(1, |r| r.revision + 1);
        files.revisions.push(Revision {
            at: now_secs(),
            action: action.into(),
            config_id: config.id.clone(),
            revision,
            config: config.clone(),
        });
        // Keep the newest REVISIONS_KEPT of each configuration.
        let mut seen: BTreeMap<String, usize> = BTreeMap::new();
        let mut kept: Vec<Revision> = Vec::new();
        for r in files.revisions.iter().rev() {
            let count = seen.entry(r.config_id.clone()).or_default();
            if *count < REVISIONS_KEPT {
                *count += 1;
                kept.push(r.clone());
            }
        }
        kept.reverse();
        files.revisions = kept;
        self.save_revisions(&files.revisions)?;
        Ok(Some(revision))
    }

    /// Revisions of one configuration, newest first.
    pub fn revisions(&self, config_id: &str) -> Vec<Revision> {
        let files = self.inner.lock().unwrap();
        let mut list: Vec<Revision> = files
            .revisions
            .iter()
            .filter(|r| r.config_id == config_id)
            .cloned()
            .collect();
        list.sort_by_key(|r| std::cmp::Reverse(r.revision));
        list
    }

    pub fn revision(&self, config_id: &str, revision: u64) -> Option<Revision> {
        self.revisions(config_id)
            .into_iter()
            .find(|r| r.revision == revision)
    }

    // -- trash -------------------------------------------------------------

    pub fn trash(&self, config: &Config, was_active: bool) -> Result<()> {
        let mut files = self.inner.lock().unwrap();
        files.trash.retain(|t| t.config.id != config.id);
        files.trash.push(TrashEntry {
            deleted_at: now_secs(),
            was_active,
            config: config.clone(),
        });
        self.save_json("trash.json", &files.trash)
    }

    pub fn trashed(&self) -> Vec<TrashEntry> {
        let mut list = self.inner.lock().unwrap().trash.clone();
        list.sort_by_key(|t| std::cmp::Reverse(t.deleted_at));
        list
    }

    /// Takes a configuration out of the trash.
    pub fn untrash(&self, id: &str) -> Result<Option<TrashEntry>> {
        let mut files = self.inner.lock().unwrap();
        let Some(index) = files.trash.iter().position(|t| t.config.id == id) else {
            return Ok(None);
        };
        let entry = files.trash.remove(index);
        self.save_json("trash.json", &files.trash)?;
        Ok(Some(entry))
    }

    /// Deletes trash older than TRASH_DAYS.
    pub fn purge_trash(&self) {
        let mut files = self.inner.lock().unwrap();
        let cutoff = now_secs().saturating_sub(TRASH_DAYS * 86_400);
        let before = files.trash.len();
        files.trash.retain(|t| t.deleted_at >= cutoff);
        if files.trash.len() != before
            && let Err(error) = self.save_json("trash.json", &files.trash)
        {
            tracing::warn!("purging the trash: {error:#}");
        }
    }

    // -- applies -----------------------------------------------------------

    /// Keeps what Ares ran before an apply replaced it.
    pub fn record_apply(
        &self,
        preset: String,
        applied: Option<Applied>,
        active: Option<String>,
        build: Option<String>,
    ) -> Result<u64> {
        let mut files = self.inner.lock().unwrap();
        let id = files.applied.iter().map(|a| a.id).max().unwrap_or(0) + 1;
        let config_ids = applied
            .as_ref()
            .map(|a| a.configs.iter().map(|c| c.id.clone()).collect())
            .unwrap_or_default();
        files.applied.push(AppliedSnapshot {
            id,
            at: now_secs(),
            preset,
            applied,
            active,
            config_ids,
            build,
        });
        let excess = files.applied.len().saturating_sub(APPLIES_KEPT);
        files.applied.drain(..excess);
        self.save_json("applied-history.json", &files.applied)?;
        Ok(id)
    }

    /// Earlier applies, newest first.
    pub fn applies(&self) -> Vec<AppliedSnapshot> {
        let mut list = self.inner.lock().unwrap().applied.clone();
        list.sort_by_key(|a| std::cmp::Reverse(a.id));
        list
    }

    pub fn apply_snapshot(&self, id: u64) -> Option<AppliedSnapshot> {
        self.applies().into_iter().find(|a| a.id == id)
    }
}

/// The same configuration, timestamps aside.
fn same_config(a: &Config, b: &Config) -> bool {
    let strip = |c: &Config| {
        let mut c = c.clone();
        c.created_at = 0;
        c.updated_at = 0;
        serde_json::to_value(c).unwrap_or_default()
    };
    strip(a) == strip(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(id: &str, context: u64) -> Config {
        let mut c = Config {
            id: id.into(),
            ..Default::default()
        };
        c.options
            .insert("context".into(), serde_json::json!(context));
        c
    }

    #[test]
    fn revisions_are_bounded_and_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(dir.path());
        for n in 0..25 {
            history.record("edit", &config("a", 1000 + n)).unwrap();
        }
        history.record("edit", &config("b", 1)).unwrap();
        // An unchanged save is not a revision.
        assert_eq!(history.record("edit", &config("b", 1)).unwrap(), None);

        let reopened = History::open(dir.path());
        let a = reopened.revisions("a");
        assert_eq!(a.len(), REVISIONS_KEPT);
        assert_eq!(a[0].revision, 25, "newest first");
        assert_eq!(a[0].config.options["context"], 1024);
        assert_eq!(reopened.revisions("b").len(), 1);
    }

    #[test]
    fn the_trash_restores_and_purges() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(dir.path());
        history.trash(&config("a", 1), true).unwrap();
        let reopened = History::open(dir.path());
        assert_eq!(reopened.trashed().len(), 1);
        let entry = reopened.untrash("a").unwrap().unwrap();
        assert!(entry.was_active);
        assert!(reopened.trashed().is_empty());

        // Entries older than 30 days go at the next open.
        let mut old = Files::default();
        old.trash.push(TrashEntry {
            deleted_at: now_secs() - 31 * 86_400,
            was_active: false,
            config: config("old", 1),
        });
        std::fs::write(
            dir.path().join("trash.json"),
            serde_json::to_string(&old.trash).unwrap(),
        )
        .unwrap();
        assert!(History::open(dir.path()).trashed().is_empty());
    }

    #[test]
    fn applies_keep_the_last_five() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::open(dir.path());
        for n in 0..7 {
            history
                .record_apply(format!("[m{n}]\n"), None, Some("m".into()), None)
                .unwrap();
        }
        let list = History::open(dir.path()).applies();
        assert_eq!(list.len(), APPLIES_KEPT);
        assert_eq!(list[0].preset, "[m6]\n");
        assert_eq!(list[0].id, 7);
    }
}
