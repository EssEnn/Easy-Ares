//! Files that moved: a model, image projector, drafter or other file a
//! configuration names that no longer exists, found again by its file name in
//! the model folders.
//!
//! Moving a model to another folder otherwise leaves its configurations
//! pointing at nothing, and every apply checks every configuration's files.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;
use walkdir::WalkDir;

use crate::store::{Config, FileData, ModelSettings};
use crate::util::expand_path;

/// Options that list files.
const FILE_LISTS: &[&str] = &["drafters", "lora"];
/// Option keys that hold one file path.
const FILE_OPTIONS: &[&str] = &["mmproj", "draft-vocab", "ngram-table", "chat-template-file"];

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Moved {
    pub config: String,
    /// `model`, or the option key (`mmproj`, `drafters`, ...).
    pub field: String,
    /// The path as the configuration has it.
    pub from: String,
    /// The one file of that name in the model folders; `None` when there is
    /// none or more than one.
    pub to: Option<String>,
    /// Every file of that name in the model folders.
    pub found: Vec<String>,
}

/// The missing files of every configuration, and where each one is now.
pub fn find(data: &FileData) -> Vec<Moved> {
    let base = PathBuf::from(&data.ares.working_dir);
    let mut missing = Vec::new();
    for config in &data.configs {
        for (field, value) in file_fields(config) {
            if !value.trim().is_empty() && !expand_path(&value, Some(&base)).is_file() {
                missing.push((config.id.clone(), field, value));
            }
        }
    }
    if missing.is_empty() {
        return Vec::new();
    }
    let index = index_folders(&data.models);
    missing
        .into_iter()
        .map(|(config, field, from)| {
            let name = Path::new(from.trim())
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let found: Vec<String> = index.get(&name).cloned().unwrap_or_default();
            let to = (found.len() == 1).then(|| found[0].clone());
            Moved {
                config,
                field,
                from,
                to,
                found,
            }
        })
        .collect()
}

/// Puts the new paths of `moves` that belong to `config` into it. Returns
/// whether anything changed.
pub fn apply(config: &mut Config, moves: &[Moved]) -> bool {
    let mut changed = false;
    for moved in moves.iter().filter(|m| m.config == config.id) {
        let Some(to) = &moved.to else { continue };
        match moved.field.as_str() {
            "model" if config.model == moved.from => {
                config.model = to.clone();
                changed = true;
            }
            key if FILE_LISTS.contains(&key) => match config.options.get_mut(key) {
                Some(Value::Array(items)) => {
                    for item in items.iter_mut() {
                        if item.as_str() == Some(moved.from.as_str()) {
                            *item = Value::String(to.clone());
                            changed = true;
                        }
                    }
                }
                Some(Value::String(text)) => {
                    let joined = text
                        .split(',')
                        .map(|part| {
                            if part.trim() == moved.from {
                                to.clone()
                            } else {
                                part.trim().to_string()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(",");
                    if joined != *text {
                        *text = joined;
                        changed = true;
                    }
                }
                _ => {}
            },
            key => {
                if let Some(value) = config.options.get_mut(key)
                    && value.as_str() == Some(moved.from.as_str())
                {
                    *value = Value::String(to.clone());
                    changed = true;
                }
            }
        }
    }
    changed
}

/// Every file path a configuration names, with the field it is in.
fn file_fields(config: &Config) -> Vec<(String, String)> {
    let mut out = vec![("model".to_string(), config.model.clone())];
    for key in FILE_OPTIONS {
        if let Some(value) = config.options.get(*key).and_then(Value::as_str) {
            out.push((key.to_string(), value.to_string()));
        }
    }
    for key in FILE_LISTS {
        let files: Vec<String> = match config.options.get(*key) {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
            Some(Value::String(text)) => text.split(',').map(|s| s.trim().to_string()).collect(),
            _ => Vec::new(),
        };
        for file in files {
            if !file.is_empty() && !crate::options::is_drafter_kind(&file) {
                out.push((key.to_string(), file));
            }
        }
    }
    out
}

/// File name to the paths of every file with that name in the model folders.
fn index_folders(settings: &ModelSettings) -> HashMap<String, Vec<String>> {
    let mut index: HashMap<String, Vec<String>> = HashMap::new();
    for dir in &settings.directories {
        let dir = expand_path(dir, None);
        if !dir.is_dir() {
            continue;
        }
        let walker = WalkDir::new(&dir)
            .max_depth(settings.scan_depth.max(1))
            .follow_links(settings.follow_symlinks);
        for entry in walker.into_iter().filter_map(Result::ok) {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path().to_string_lossy().into_owned();
            let name = entry.file_name().to_string_lossy().into_owned();
            let paths = index.entry(name).or_default();
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    for paths in index.values_mut() {
        paths.sort();
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config(id: &str, model: &str) -> Config {
        Config {
            id: id.into(),
            name: id.into(),
            model: model.into(),
            ..Config::default()
        }
    }

    #[test]
    fn a_moved_model_projector_and_drafter_are_found_and_updated() {
        let dir = tempfile::tempdir().unwrap();
        let models = dir.path().join("models");
        let now = models.join("Qwen3.8-27B");
        std::fs::create_dir_all(&now).unwrap();
        for name in ["q.gguf", "mmproj.gguf", "mtp.gguf"] {
            std::fs::write(now.join(name), b"x").unwrap();
        }
        // A file of the same name in two folders cannot be chosen for the user.
        std::fs::create_dir_all(models.join("a")).unwrap();
        std::fs::create_dir_all(models.join("b")).unwrap();
        std::fs::write(models.join("a/twice.gguf"), b"x").unwrap();
        std::fs::write(models.join("b/twice.gguf"), b"x").unwrap();

        let old = |name: &str| models.join(name).to_string_lossy().into_owned();
        let mut moved = config("qwen", &old("q.gguf"));
        moved
            .options
            .insert("mmproj".into(), json!(old("mmproj.gguf")));
        moved
            .options
            .insert("drafters".into(), json!(["mtp", "dflash", old("mtp.gguf")]));
        let ambiguous = config("twice", &old("twice.gguf"));
        let gone = config("gone", &old("nowhere.gguf"));

        let mut data = FileData::default();
        data.models.directories = vec![models.to_string_lossy().into_owned()];
        data.configs = vec![moved, ambiguous, gone];

        let moves = find(&data);
        assert_eq!(moves.len(), 5, "{moves:#?}");
        let to = |config: &str, field: &str| {
            moves
                .iter()
                .find(|m| m.config == config && m.field == field)
                .unwrap()
                .to
                .clone()
        };
        let new = |name: &str| now.join(name).to_string_lossy().into_owned();
        assert_eq!(to("qwen", "model"), Some(new("q.gguf")));
        assert_eq!(to("qwen", "mmproj"), Some(new("mmproj.gguf")));
        assert_eq!(to("qwen", "drafters"), Some(new("mtp.gguf")));
        assert_eq!(to("twice", "model"), None);
        assert_eq!(
            moves
                .iter()
                .find(|m| m.config == "twice")
                .unwrap()
                .found
                .len(),
            2
        );
        assert_eq!(to("gone", "model"), None);

        let mut fixed = data.configs[0].clone();
        assert!(apply(&mut fixed, &moves));
        assert_eq!(fixed.model, new("q.gguf"));
        assert_eq!(fixed.options["mmproj"], json!(new("mmproj.gguf")));
        assert_eq!(
            fixed.options["drafters"],
            json!(["mtp", "dflash", new("mtp.gguf")])
        );
        let mut untouched = data.configs[1].clone();
        assert!(!apply(&mut untouched, &moves));

        data.configs[0] = fixed;
        assert!(find(&data).iter().all(|m| m.config != "qwen"));
    }
}
