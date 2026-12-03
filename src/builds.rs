//! Kept Ares builds (`docs/ares-builds.md` Phase B).
//!
//! Ares always runs from a copy in the build store, never from the program
//! the user builds into: rebuilding Ares then cannot change the binary under
//! a running or restarting Easy-Ares, and an earlier build stays available
//! to switch back to. The configured program (`settings.ares.binary`) is
//! where new builds are found; Easy-Ares reports one and the user switches.
//!
//! Layout: `<builds>/<id>/ares` (read-only copy), `<builds>/<id>/build.json`
//! (identity and bookkeeping) and `<builds>/index.json` (active and previous
//! build, and each configuration's last known good build). The parsed help
//! of a build stays in `<state>/capabilities/<id>.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::capabilities::BuildIdentity;
use crate::util::now_secs;

/// Builds kept regardless of use: the newest this many.
pub const KEEP_RECENT: usize = 5;
/// A build is proven once a model has been loaded on it this long without
/// Ares crashing (or at a requested stop after a load).
pub const STABLE_SECS: u64 = 300;

/// A saved configuration as the build store sees it.
#[derive(Debug, Clone, Default)]
pub struct Saved {
    pub id: String,
    /// The build it is pinned to; empty when it follows the Settings build.
    pub build: String,
}

pub fn saved(configs: &[crate::store::Config]) -> Vec<Saved> {
    configs
        .iter()
        .map(|c| Saved {
            id: c.id.clone(),
            build: c.ares_build.trim().to_owned(),
        })
        .collect()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BuildRecord {
    pub id: String,
    pub sha256: String,
    pub size: u64,
    pub raw_version: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(default)]
    pub date: Option<String>,
    /// Where the build was copied from.
    pub source_path: String,
    pub imported_at: u64,
    /// When a configuration first ran on it without a crash.
    #[serde(default)]
    pub proven_at: Option<u64>,
    #[serde(default)]
    pub last_used_at: Option<u64>,
    /// Times Ares exited on its own while running this build.
    #[serde(default)]
    pub crashes: u32,
    #[serde(default)]
    pub last_crash_at: Option<u64>,
    /// A disabled build is kept but not offered for switching.
    #[serde(default = "enabled_default")]
    pub enabled: bool,
    #[serde(default)]
    pub label: String,
}

fn enabled_default() -> bool {
    true
}

impl BuildRecord {
    /// "Ares 0a8ffef (7f4937ccfc16)", as the rest of the dashboard names a build.
    pub fn name(&self) -> String {
        let what = self
            .commit
            .clone()
            .or_else(|| self.version.clone())
            .unwrap_or_else(|| "build".into());
        format!("Ares {what} ({})", self.id)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Index {
    active: Option<String>,
    previous: Option<String>,
    /// Configuration id → the last build it ran on without a crash.
    #[serde(default)]
    last_good: BTreeMap<String, String>,
    /// Configuration id → the builds it has loaded on, newest first.
    #[serde(default)]
    verified: BTreeMap<String, Vec<String>>,
    /// Configuration id → its last load that failed, while no load on that
    /// build has worked since.
    #[serde(default)]
    failed: BTreeMap<String, Failure>,
}

/// Builds kept per configuration in `verified`.
const VERIFIED_KEPT: usize = 8;

/// A configuration that failed to load on a build.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Failure {
    pub build: String,
    pub reason: String,
    pub at: u64,
}

/// The Ares process currently running from a stored build.
#[derive(Debug)]
struct Run {
    build: String,
    loaded: BTreeSet<String>,
    first_loaded_at: Option<u64>,
    proven: bool,
}

struct Inner {
    index: Index,
    records: BTreeMap<String, BuildRecord>,
    run: Option<Run>,
}

pub struct Builds {
    dir: PathBuf,
    inner: Mutex<Inner>,
    import_lock: tokio::sync::Mutex<()>,
}

/// Why a build was not deleted.
#[derive(Debug)]
pub enum DeleteRefusal {
    NotFound,
    Active,
    /// Configurations whose last known good build it is; delete with force.
    Needed(Vec<String>),
    /// Configurations that run on it; choose another build for them first.
    Pinned(Vec<String>),
}

impl Builds {
    pub fn open(dir: PathBuf) -> Self {
        let index: Index = std::fs::read_to_string(dir.join("index.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let mut records = BTreeMap::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.join("ares").is_file() {
                    continue;
                }
                if let Some(record) = std::fs::read_to_string(path.join("build.json"))
                    .ok()
                    .and_then(|text| serde_json::from_str::<BuildRecord>(&text).ok())
                {
                    records.insert(record.id.clone(), record);
                }
            }
        }
        Self {
            dir,
            inner: Mutex::new(Inner {
                index,
                records,
                run: None,
            }),
            import_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn binary_path(&self, id: &str) -> PathBuf {
        self.dir.join(id).join("ares")
    }

    pub fn active(&self) -> Option<BuildRecord> {
        let inner = self.inner.lock().unwrap();
        let id = inner.index.active.as_ref()?;
        inner.records.get(id).cloned()
    }

    pub fn active_id(&self) -> Option<String> {
        self.active().map(|r| r.id)
    }

    pub fn previous_id(&self) -> Option<String> {
        let inner = self.inner.lock().unwrap();
        let id = inner.index.previous.as_ref()?;
        inner.records.contains_key(id).then(|| id.clone())
    }

    pub fn get(&self, id: &str) -> Option<BuildRecord> {
        self.inner.lock().unwrap().records.get(id).cloned()
    }

    /// Stored builds, newest first.
    pub fn list(&self) -> Vec<BuildRecord> {
        let mut list: Vec<BuildRecord> = self
            .inner
            .lock()
            .unwrap()
            .records
            .values()
            .cloned()
            .collect();
        list.sort_by_key(|r| std::cmp::Reverse((r.imported_at, r.id.clone())));
        list
    }

    /// The saved configurations (of `saved`) whose last known good build is `id`.
    pub fn needed_by(&self, id: &str, saved: &[Saved]) -> Vec<String> {
        let inner = self.inner.lock().unwrap();
        saved
            .iter()
            .filter(|c| inner.index.last_good.get(&c.id).map(String::as_str) == Some(id))
            .map(|c| c.id.clone())
            .collect()
    }

    /// The saved configurations pinned to build `id`.
    pub fn pinned_by(id: &str, saved: &[Saved]) -> Vec<String> {
        saved
            .iter()
            .filter(|c| c.build == id)
            .map(|c| c.id.clone())
            .collect()
    }

    /// The build Ares started from last, while it runs.
    pub fn running_id(&self) -> Option<String> {
        self.inner
            .lock()
            .unwrap()
            .run
            .as_ref()
            .map(|r| r.build.clone())
    }

    /// Configurations that failed to load, with Ares' reason, on the build
    /// Ares runs now. Returns true when a failure is new.
    pub fn observe_failed(&self, failed: &[(String, String)]) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let Some(build) = inner.run.as_ref().map(|r| r.build.clone()) else {
            return false;
        };
        let mut changed = false;
        for (id, reason) in failed {
            let known = inner.index.failed.get(id);
            if known.is_some_and(|f| f.build == build && &f.reason == reason) {
                continue;
            }
            inner.index.failed.insert(
                id.clone(),
                Failure {
                    build: build.clone(),
                    reason: reason.clone(),
                    at: now_secs(),
                },
            );
            changed = true;
        }
        if changed {
            let _ = self.save_index(&inner.index);
        }
        changed
    }

    /// Whether the configuration has loaded on the build.
    pub fn verified_on(&self, config: &str, build: &str) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.index.last_good.get(config).map(String::as_str) == Some(build)
            || inner
                .index
                .verified
                .get(config)
                .is_some_and(|list| list.iter().any(|b| b == build))
    }

    /// The configuration's last failed load, if no load on that build has
    /// worked since.
    pub fn failure(&self, config: &str) -> Option<Failure> {
        self.inner.lock().unwrap().index.failed.get(config).cloned()
    }

    pub fn last_good(&self, config: &str) -> Option<String> {
        self.inner
            .lock()
            .unwrap()
            .index
            .last_good
            .get(config)
            .cloned()
    }

    /// The program Ares runs for capability checks: the active stored build,
    /// or the configured program while none is stored yet.
    pub fn current_binary(&self, configured: &str) -> String {
        match self.active_id() {
            Some(id) if self.binary_path(&id).is_file() => {
                self.binary_path(&id).to_string_lossy().into_owned()
            }
            _ => configured.to_owned(),
        }
    }

    fn save_index(&self, index: &Index) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        crate::util::atomic_write(
            &self.dir.join("index.json"),
            serde_json::to_string_pretty(index)?.as_bytes(),
        )
        .context("writing the builds index")
    }

    fn save_record(&self, record: &BuildRecord) -> Result<()> {
        crate::util::atomic_write(
            &self.dir.join(&record.id).join("build.json"),
            serde_json::to_string_pretty(record)?.as_bytes(),
        )
        .with_context(|| format!("writing build.json of {}", record.id))
    }

    /// Copies the program at `source` into the store, unless that build is
    /// already there, and returns its record.
    pub async fn import(
        &self,
        source: &str,
        working_dir: &str,
        state_dir: &Path,
    ) -> Result<BuildRecord> {
        let _guard = self.import_lock.lock().await;
        let build = crate::capabilities::probe(source, working_dir, state_dir).await?;
        let identity = build.identity.clone();
        if let Some(record) = self.get(&identity.id)
            && self.binary_path(&identity.id).is_file()
        {
            return Ok(record);
        }
        let dir = self.dir.clone();
        let copy = identity.clone();
        tokio::task::spawn_blocking(move || copy_build(&dir, &copy))
            .await
            .context("copying the Ares build")??;
        let record = BuildRecord {
            id: identity.id.clone(),
            sha256: identity.sha256.clone(),
            size: identity.size,
            raw_version: identity.raw_version.clone(),
            version: identity.version.clone(),
            commit: identity.commit.clone(),
            date: identity.date.clone(),
            source_path: identity.path.clone(),
            imported_at: now_secs(),
            enabled: true,
            ..BuildRecord::default()
        };
        self.save_record(&record)?;
        self.inner
            .lock()
            .unwrap()
            .records
            .insert(record.id.clone(), record.clone());
        Ok(record)
    }

    /// The stored binary Ares starts from, and its build id: `wanted` (the
    /// build of the configuration Ares runs for), else the active build.
    /// With neither (first run, or another program chosen in Settings), the
    /// configured program is stored and becomes active. The copy is checked
    /// against its hash before every start.
    pub async fn run_binary(
        &self,
        configured: &str,
        working_dir: &str,
        state_dir: &Path,
        saved: &[Saved],
        wanted: Option<&str>,
    ) -> Result<(PathBuf, String)> {
        let id = match (wanted, self.active_id()) {
            (Some(id), _) if self.active_id().as_deref() != Some(id) => {
                let record = self.get(id).with_context(|| {
                    format!(
                        "Ares build {id} is not stored any more; choose another build for the \
                         configurations that use it"
                    )
                })?;
                if !self.binary_path(id).is_file() {
                    anyhow::bail!("the stored copy of {} is missing", record.name());
                }
                id.to_owned()
            }
            (_, Some(id)) if self.binary_path(&id).is_file() => id,
            _ => {
                let record = self.import(configured, working_dir, state_dir).await?;
                self.set_active(&record.id)?;
                self.prune(saved);
                record.id
            }
        };
        let record = self
            .get(&id)
            .context("the active Ares build has no record")?;
        let path = self.binary_path(&id);
        let check = path.clone();
        let sha256 = tokio::task::spawn_blocking(move || crate::capabilities::sha256_file(&check))
            .await
            .context("checking the Ares build")?
            .with_context(|| format!("reading {}", path.display()))?;
        if sha256 != record.sha256 {
            anyhow::bail!(
                "the stored copy of {} does not match its hash; it was changed or damaged. \
                 Switch to another build, or delete this one in Settings → Ares builds",
                record.name()
            );
        }
        Ok((path, id))
    }

    /// Makes `id` the build Ares starts from; the one before becomes previous.
    pub fn set_active(&self, id: &str) -> Result<()> {
        let mut inner = self.inner.lock().unwrap();
        if inner.index.active.as_deref() != Some(id) {
            inner.index.previous = inner.index.active.take();
            inner.index.active = Some(id.to_owned());
        }
        self.save_index(&inner.index)
    }

    /// Another program was chosen in Settings: the next start stores it and
    /// runs it.
    pub fn clear_active(&self) -> Result<()> {
        let mut inner = self.inner.lock().unwrap();
        if let Some(active) = inner.index.active.take() {
            inner.index.previous = Some(active);
        }
        self.save_index(&inner.index)
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<Option<BuildRecord>> {
        self.edit(id, |r| r.enabled = enabled)
    }

    pub fn set_label(&self, id: &str, label: &str) -> Result<Option<BuildRecord>> {
        let label = label.trim().chars().take(80).collect::<String>();
        self.edit(id, |r| r.label = label)
    }

    fn edit(&self, id: &str, f: impl FnOnce(&mut BuildRecord)) -> Result<Option<BuildRecord>> {
        let record = {
            let mut inner = self.inner.lock().unwrap();
            let Some(record) = inner.records.get_mut(id) else {
                return Ok(None);
            };
            f(record);
            record.clone()
        };
        self.save_record(&record)?;
        Ok(Some(record))
    }

    /// Deletes a stored build. The active one is refused, and one that a
    /// saved configuration last ran on needs `force`.
    pub fn delete(
        &self,
        id: &str,
        saved: &[Saved],
        force: bool,
    ) -> Result<std::result::Result<(), DeleteRefusal>> {
        if self.get(id).is_none() {
            return Ok(Err(DeleteRefusal::NotFound));
        }
        if self.active_id().as_deref() == Some(id) {
            return Ok(Err(DeleteRefusal::Active));
        }
        let pinned = Self::pinned_by(id, saved);
        if !pinned.is_empty() {
            return Ok(Err(DeleteRefusal::Pinned(pinned)));
        }
        let needed = self.needed_by(id, saved);
        if !needed.is_empty() && !force {
            return Ok(Err(DeleteRefusal::Needed(needed)));
        }
        self.remove(id)?;
        Ok(Ok(()))
    }

    fn remove(&self, id: &str) -> Result<()> {
        let dir = self.dir.join(id);
        if dir.exists() {
            std::fs::remove_dir_all(&dir).with_context(|| format!("deleting {}", dir.display()))?;
        }
        let mut inner = self.inner.lock().unwrap();
        inner.records.remove(id);
        inner.index.last_good.retain(|_, b| b != id);
        if inner.index.previous.as_deref() == Some(id) {
            inner.index.previous = None;
        }
        self.save_index(&inner.index)
    }

    /// Deletes builds beyond the newest KEEP_RECENT that are neither active
    /// nor a saved configuration's last known good build.
    pub fn prune(&self, saved: &[Saved]) -> Vec<String> {
        let doomed = {
            let inner = self.inner.lock().unwrap();
            prune_candidates(&inner.records, &inner.index, saved)
        };
        for id in &doomed {
            if let Err(error) = self.remove(id) {
                tracing::warn!("removing an old Ares build: {error:#}");
            }
        }
        doomed
    }

    // -- the running build ---------------------------------------------------

    /// Ares started from build `id`.
    pub fn run_started(&self, id: &str) {
        let record = {
            let mut inner = self.inner.lock().unwrap();
            inner.run = Some(Run {
                build: id.to_owned(),
                loaded: BTreeSet::new(),
                first_loaded_at: None,
                proven: false,
            });
            inner.records.get_mut(id).map(|r| {
                r.last_used_at = Some(now_secs());
                r.clone()
            })
        };
        if let Some(record) = record
            && let Err(error) = self.save_record(&record)
        {
            tracing::warn!("{error:#}");
        }
    }

    /// The configurations loaded so far by the Ares running now.
    pub fn run_loaded(&self) -> Vec<String> {
        let inner = self.inner.lock().unwrap();
        inner
            .run
            .as_ref()
            .map(|r| r.loaded.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// The configurations Ares reports as loaded now. Returns true when the
    /// build became proven or a configuration's last good build changed.
    pub fn observe_loaded(&self, loaded: &[String]) -> bool {
        self.observe_at(loaded, now_secs())
    }

    fn observe_at(&self, loaded: &[String], now: u64) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let Some(run) = inner.run.as_mut() else {
            return false;
        };
        if !loaded.is_empty() && run.first_loaded_at.is_none() {
            run.first_loaded_at = Some(now);
        }
        let mut fresh: Vec<String> = Vec::new();
        for id in loaded {
            if run.loaded.insert(id.clone()) {
                fresh.push(id.clone());
            }
        }
        if !fresh.is_empty() {
            let build = run.build.clone();
            for id in &fresh {
                let list = inner.index.verified.entry(id.clone()).or_default();
                list.retain(|b| b != &build);
                list.insert(0, build.clone());
                list.truncate(VERIFIED_KEPT);
                if inner.index.failed.get(id).is_some_and(|f| f.build == build) {
                    inner.index.failed.remove(id);
                }
            }
            let _ = self.save_index(&inner.index);
        }
        let Some(run) = inner.run.as_mut() else {
            return false;
        };
        let stable = run
            .first_loaded_at
            .is_some_and(|at| now.saturating_sub(at) >= STABLE_SECS);
        if !run.proven && stable {
            run.proven = true;
            drop(inner);
            self.mark_proven(now);
            return true;
        }
        if run.proven && !fresh.is_empty() {
            let build = run.build.clone();
            for id in fresh {
                inner.index.last_good.insert(id, build.clone());
            }
            let _ = self.save_index(&inner.index);
            return true;
        }
        false
    }

    /// Ares exited. A requested stop after a load proves the build; an exit
    /// Ares was not asked for counts as a crash and proves nothing.
    pub fn run_ended(&self, requested: bool) -> bool {
        let now = now_secs();
        let mut inner = self.inner.lock().unwrap();
        let Some(run) = inner.run.take() else {
            return false;
        };
        if !requested {
            let record = inner.records.get_mut(&run.build).map(|r| {
                r.crashes += 1;
                r.last_crash_at = Some(now);
                r.clone()
            });
            drop(inner);
            if let Some(record) = record {
                let _ = self.save_record(&record);
            }
            return true;
        }
        if !run.proven && !run.loaded.is_empty() {
            inner.run = Some(Run {
                proven: true,
                ..run
            });
            drop(inner);
            self.mark_proven(now);
            self.inner.lock().unwrap().run = None;
            return true;
        }
        false
    }

    fn mark_proven(&self, now: u64) {
        let mut inner = self.inner.lock().unwrap();
        let Some(run) = inner.run.as_ref() else {
            return;
        };
        let build = run.build.clone();
        let loaded: Vec<String> = run.loaded.iter().cloned().collect();
        for id in loaded {
            inner.index.last_good.insert(id, build.clone());
        }
        let record = inner.records.get_mut(&build).map(|r| {
            r.proven_at.get_or_insert(now);
            r.clone()
        });
        let _ = self.save_index(&inner.index);
        drop(inner);
        if let Some(record) = record {
            let _ = self.save_record(&record);
        }
    }
}

fn prune_candidates(
    records: &BTreeMap<String, BuildRecord>,
    index: &Index,
    saved: &[Saved],
) -> Vec<String> {
    let mut newest: Vec<&BuildRecord> = records.values().collect();
    newest.sort_by_key(|r| std::cmp::Reverse((r.imported_at, r.id.clone())));
    let mut keep: BTreeSet<&str> = newest
        .iter()
        .take(KEEP_RECENT)
        .map(|r| r.id.as_str())
        .collect();
    if let Some(active) = &index.active {
        keep.insert(active);
    }
    for config in saved {
        if let Some(build) = index.last_good.get(&config.id) {
            keep.insert(build);
        }
        if !config.build.is_empty() {
            keep.insert(&config.build);
        }
    }
    records
        .keys()
        .filter(|id| !keep.contains(id.as_str()))
        .cloned()
        .collect()
}

/// Copies the binary into `<dir>/<id>/ares`: to a temporary file, checked
/// against the hash, made read-only, then renamed into place. Blocking.
fn copy_build(dir: &Path, identity: &BuildIdentity) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let target = dir.join(&identity.id);
    std::fs::create_dir_all(&target).with_context(|| format!("creating {}", target.display()))?;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    let temp = target.join(".ares.partial");
    std::fs::copy(&identity.path, &temp)
        .with_context(|| format!("copying {} into the build store", identity.path))?;
    let sha256 = crate::capabilities::sha256_file(&temp)?;
    if sha256 != identity.sha256 {
        let _ = std::fs::remove_file(&temp);
        anyhow::bail!(
            "{} changed while it was being copied; build it again or wait until the build finishes",
            identity.path
        );
    }
    std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o555))?;
    std::fs::rename(&temp, target.join("ares"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, at: u64) -> BuildRecord {
        BuildRecord {
            id: id.into(),
            sha256: format!("{id}0000"),
            imported_at: at,
            enabled: true,
            ..BuildRecord::default()
        }
    }

    /// A store with fake builds on disk, without running any of them.
    fn store_with(ids: &[(&str, u64)]) -> (tempfile::TempDir, Builds) {
        let dir = tempfile::tempdir().unwrap();
        for (id, at) in ids {
            let path = dir.path().join(id);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("ares"), b"x").unwrap();
            std::fs::write(
                path.join("build.json"),
                serde_json::to_string(&record(id, *at)).unwrap(),
            )
            .unwrap();
        }
        let builds = Builds::open(dir.path().to_path_buf());
        (dir, builds)
    }

    fn saved_config(id: &str, build: &str) -> Saved {
        Saved {
            id: id.into(),
            build: build.into(),
        }
    }

    #[test]
    fn a_pinned_build_is_kept_and_cannot_be_deleted() {
        let ids: Vec<(String, u64)> = (1..=7).map(|n| (format!("b{n}"), n)).collect();
        let refs: Vec<(&str, u64)> = ids.iter().map(|(i, n)| (i.as_str(), *n)).collect();
        let (_dir, builds) = store_with(&refs);
        builds.set_active("b7").unwrap();
        let saved = [saved_config("old", "b1"), saved_config("new", "")];
        assert_eq!(builds.prune(&saved), vec!["b2".to_string()]);
        assert!(matches!(
            builds.delete("b1", &saved, true).unwrap(),
            Err(DeleteRefusal::Pinned(c)) if c == ["old"]
        ));
    }

    #[test]
    fn retention_keeps_the_newest_the_active_and_what_configs_need() {
        let ids: Vec<(String, u64)> = (1..=8).map(|n| (format!("b{n}"), n)).collect();
        let refs: Vec<(&str, u64)> = ids.iter().map(|(i, n)| (i.as_str(), *n)).collect();
        let (_dir, builds) = store_with(&refs);
        builds.set_active("b1").unwrap();
        {
            let mut inner = builds.inner.lock().unwrap();
            inner.index.last_good.insert("chat".into(), "b2".into());
            // A configuration that no longer exists protects nothing.
            inner.index.last_good.insert("gone".into(), "b3".into());
        }
        let removed = builds.prune(&[saved_config("chat", "")]);
        assert_eq!(removed, vec!["b3".to_string()]);
        let kept: BTreeSet<String> = builds.list().into_iter().map(|r| r.id).collect();
        let expected: BTreeSet<String> = ["b1", "b2", "b4", "b5", "b6", "b7", "b8"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(kept, expected);
        assert!(!builds.dir().join("b3").exists());
        // The index survives a reopen.
        let reopened = Builds::open(builds.dir().to_path_buf());
        assert_eq!(reopened.active_id().as_deref(), Some("b1"));
        assert_eq!(reopened.last_good("chat").as_deref(), Some("b2"));
    }

    #[test]
    fn a_build_is_proven_by_a_stable_run_or_a_requested_stop_after_a_load() {
        let (_dir, builds) = store_with(&[("a", 1), ("b", 2), ("c", 3)]);

        // Five minutes with a model loaded.
        builds.run_started("a");
        assert!(!builds.observe_at(&["chat".into()], 1000));
        assert!(!builds.observe_at(&["chat".into()], 1000 + STABLE_SECS - 1));
        assert!(builds.observe_at(&["chat".into()], 1000 + STABLE_SECS));
        assert!(builds.get("a").unwrap().proven_at.is_some());
        assert_eq!(builds.last_good("chat").as_deref(), Some("a"));
        // A model swapped in later on a proven run is good on it at once.
        assert!(builds.observe_at(&["code".into()], 2000));
        assert_eq!(builds.last_good("code").as_deref(), Some("a"));
        builds.run_ended(true);

        // A crash proves nothing and is counted.
        builds.run_started("b");
        builds.observe_at(&["chat".into()], 3000);
        builds.run_ended(false);
        let b = builds.get("b").unwrap();
        assert!(b.proven_at.is_none());
        assert_eq!(b.crashes, 1);
        assert_eq!(builds.last_good("chat").as_deref(), Some("a"));

        // A requested stop after a load proves it; one without a load does not.
        builds.run_started("c");
        builds.run_ended(true);
        assert!(builds.get("c").unwrap().proven_at.is_none());
        builds.run_started("c");
        builds.observe_at(&["chat".into()], 4000);
        builds.observe_at(&[], 4010);
        builds.run_ended(true);
        assert!(builds.get("c").unwrap().proven_at.is_some());
        assert_eq!(builds.last_good("chat").as_deref(), Some("c"));
    }

    #[test]
    fn loads_and_failures_are_recorded_per_build() {
        let (_dir, builds) = store_with(&[("a", 1), ("b", 2)]);
        builds.run_started("a");
        builds.observe_at(&["chat".into()], 1000);
        // Loaded counts as verified at once, before the build is proven.
        assert!(builds.verified_on("chat", "a"));
        assert!(!builds.verified_on("chat", "b"));
        builds.run_ended(true);

        builds.run_started("b");
        let why = "the model cannot be set up".to_string();
        assert!(builds.observe_failed(&[("chat".into(), why.clone())]));
        assert!(!builds.observe_failed(&[("chat".into(), why.clone())]));
        let failure = builds.failure("chat").unwrap();
        assert_eq!(
            (failure.build.as_str(), failure.reason.as_str()),
            ("b", why.as_str())
        );
        // A load that works on that build clears it.
        builds.observe_at(&["chat".into()], 2000);
        assert!(builds.failure("chat").is_none());
        assert!(builds.verified_on("chat", "b"));
        let reopened = Builds::open(builds.dir().to_path_buf());
        assert!(reopened.verified_on("chat", "a") && reopened.verified_on("chat", "b"));
    }

    #[test]
    fn deleting_refuses_the_active_build_and_asks_about_needed_ones() {
        let (_dir, builds) = store_with(&[("a", 1), ("b", 2)]);
        builds.set_active("a").unwrap();
        builds
            .inner
            .lock()
            .unwrap()
            .index
            .last_good
            .insert("chat".into(), "b".into());
        let saved = vec![saved_config("chat", "")];
        assert!(matches!(
            builds.delete("a", &saved, true).unwrap(),
            Err(DeleteRefusal::Active)
        ));
        assert!(matches!(
            builds.delete("b", &saved, false).unwrap(),
            Err(DeleteRefusal::Needed(c)) if c == ["chat"]
        ));
        assert!(builds.delete("b", &saved, true).unwrap().is_ok());
        assert!(builds.get("b").is_none());
        assert!(builds.last_good("chat").is_none());
    }
}
