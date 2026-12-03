//! Whether a configuration runs on an Ares build, and the migration that
//! makes it run when Ares renamed or removed an option it uses
//! (docs/ares-builds.md §8).

use serde::Serialize;
use serde_json::Value;

use crate::capabilities::Build;
use crate::options::{ChangeKind, OptionChange};
use crate::store::Config;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    /// It has loaded on the build.
    Verified,
    /// The build takes every option it uses; it has not loaded there yet.
    Compatible,
    /// It uses options the build lacks, and every one has a known fix.
    NeedsMigration,
    /// It uses an option the build lacks with no known fix.
    Incompatible,
    /// It failed to load on the build, and has not loaded there since.
    Failed,
}

impl Status {
    /// Whether the build can run the configuration as it is saved.
    pub fn runs(self) -> bool {
        matches!(self, Status::Verified | Status::Compatible | Status::Failed)
    }
}

/// One proposed change of a configuration, accepted or not by the user.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Migration {
    /// The option as the configuration has it; also the id to accept.
    pub key: String,
    /// `renamed` or `removed`.
    pub kind: &'static str,
    /// The new key, for a rename.
    pub to: Option<String>,
    pub value: Value,
    pub since_commit: &'static str,
    pub note: &'static str,
}

/// A note on an option the configuration uses whose meaning changed.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Note {
    pub key: String,
    pub since_commit: &'static str,
    pub note: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct Compat {
    pub config: String,
    pub build: String,
    pub build_name: String,
    pub status: Status,
    /// Options of the configuration the build does not take.
    pub missing: Vec<String>,
    pub migrations: Vec<Migration>,
    pub notes: Vec<Note>,
    /// Ares' reason, for `failed`.
    pub failure: Option<String>,
}

/// What the build can do with the configuration. `verified` and `failure`
/// come from the build store for this configuration on this build.
pub fn check(
    config: &Config,
    build_id: &str,
    build: &Build,
    verified: bool,
    failure: Option<String>,
    changes: &[OptionChange],
) -> Compat {
    let missing = crate::capabilities::unsupported_options(config, build);
    let migrations: Vec<Migration> = missing
        .iter()
        .filter_map(|key| {
            let change = changes
                .iter()
                .rev()
                .find(|c| c.key == key && c.kind != ChangeKind::Meaning)?;
            let (kind, to) = match change.kind {
                ChangeKind::Renamed(to) => ("renamed", Some(to.to_owned())),
                _ => ("removed", None),
            };
            Some(Migration {
                key: key.clone(),
                kind,
                to,
                value: config.options.get(key).cloned().unwrap_or(Value::Null),
                since_commit: change.since_commit,
                note: change.note,
            })
        })
        .collect();
    let notes = changes
        .iter()
        .filter(|c| c.kind == ChangeKind::Meaning && config.options.contains_key(c.key))
        .map(|c| Note {
            key: c.key.to_owned(),
            since_commit: c.since_commit,
            note: c.note,
        })
        .collect();
    let status = if !missing.is_empty() {
        if migrations.len() == missing.len() {
            Status::NeedsMigration
        } else {
            Status::Incompatible
        }
    } else if failure.is_some() {
        Status::Failed
    } else if verified {
        Status::Verified
    } else {
        Status::Compatible
    };
    Compat {
        config: config.id.clone(),
        build: build_id.to_owned(),
        build_name: build.identity.label(),
        status,
        missing,
        migrations,
        notes,
        failure: if status == Status::Failed {
            failure
        } else {
            None
        },
    }
}

/// Applies the accepted migrations (by key) to the configuration. A rename
/// moves the value to the new key unless the configuration already sets
/// it; a removal drops the option. Returns the keys it changed.
pub fn migrate(config: &mut Config, migrations: &[Migration], accept: &[String]) -> Vec<String> {
    let mut done = Vec::new();
    for migration in migrations.iter().filter(|m| accept.contains(&m.key)) {
        let Some(value) = config.options.remove(&migration.key) else {
            continue;
        };
        if let Some(to) = &migration.to {
            config.options.entry(to.clone()).or_insert(value);
        }
        done.push(migration.key.clone());
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capabilities::BuildIdentity;
    use serde_json::json;

    fn build_without(missing: &[&str]) -> Build {
        let help = std::fs::read_to_string("tests/fixtures/ares-help/0a8ffef.txt").unwrap();
        let mut capabilities = crate::capabilities::parse_help(&help);
        capabilities
            .flags
            .retain(|name, _| !missing.contains(&name.as_str()));
        Build {
            identity: BuildIdentity::default(),
            capabilities,
        }
    }

    fn config(options: &[(&str, Value)]) -> Config {
        Config {
            id: "chat".into(),
            name: "Chat".into(),
            model: "/m.gguf".into(),
            options: options
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
            ..Config::default()
        }
    }

    const CHANGES: &[OptionChange] = &[
        OptionChange {
            key: "window",
            since_commit: "abc1234",
            kind: ChangeKind::Renamed("queue"),
            note: "renamed",
        },
        OptionChange {
            key: "watchdog",
            since_commit: "abc1234",
            kind: ChangeKind::Removed,
            note: "gone",
        },
        OptionChange {
            key: "context",
            since_commit: "abc1234",
            kind: ChangeKind::Meaning,
            note: "now counts tokens differently",
        },
    ];

    #[test]
    fn statuses_follow_the_options_the_build_takes() {
        let full = build_without(&[]);
        let chat = config(&[("context", json!(8192))]);
        let compatible = check(&chat, "b", &full, false, None, CHANGES);
        assert_eq!(compatible.status, Status::Compatible);
        assert_eq!(compatible.notes.len(), 1, "a note on context");
        assert_eq!(
            check(&chat, "b", &full, true, None, &[]).status,
            Status::Verified
        );
        let failed = check(&chat, "b", &full, true, Some("no room".into()), &[]);
        assert_eq!(failed.status, Status::Failed);
        assert_eq!(failed.failure.as_deref(), Some("no room"));

        let lacking = build_without(&["window", "watchdog", "queue"]);
        let fixable = config(&[("window", json!(4)), ("watchdog", json!(600))]);
        let compat = check(&fixable, "b", &lacking, true, None, CHANGES);
        assert_eq!(compat.status, Status::NeedsMigration);
        assert_eq!(compat.migrations.len(), 2);
        assert!(!compat.status.runs());

        let unknown = config(&[("window", json!(4)), ("queue", json!(8))]);
        let compat = check(&unknown, "b", &lacking, false, None, CHANGES);
        assert_eq!(compat.status, Status::Incompatible, "queue has no fix");
        assert_eq!(compat.migrations.len(), 1);
    }

    #[test]
    fn accepted_migrations_rename_and_remove_only_what_was_accepted() {
        let lacking = build_without(&["window", "watchdog"]);
        let mut chat = config(&[("window", json!(4)), ("watchdog", json!(600))]);
        let compat = check(&chat, "b", &lacking, false, None, CHANGES);
        let done = migrate(&mut chat, &compat.migrations, &["window".into()]);
        assert_eq!(done, ["window"]);
        assert_eq!(chat.options.get("queue"), Some(&json!(4)));
        assert!(!chat.options.contains_key("window"));
        assert_eq!(
            chat.options.get("watchdog"),
            Some(&json!(600)),
            "not accepted"
        );
        migrate(&mut chat, &compat.migrations, &["watchdog".into()]);
        assert!(!chat.options.contains_key("watchdog"));
        assert_eq!(
            check(&chat, "b", &lacking, false, None, CHANGES).status,
            Status::Compatible
        );
    }
}
