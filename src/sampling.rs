//! Built-in sampling templates: the settings a model's makers recommend for
//! each way of using it, such as thinking or instruct (non-thinking) mode.
//!
//! A template sets sampling and thinking options of a configuration. It is
//! never part of a recommendation; a new configuration
//! starts from the model's first template, and the editor offers the others.
//! Templates are matched to a model by the name in its GGUF metadata, or by
//! its file name.

use serde::Serialize;
use serde_json::{Value, json};

#[derive(Debug, Clone, Serialize)]
pub struct Template {
    pub id: &'static str,
    pub name: &'static str,
    pub summary: &'static str,
    /// Where the values come from.
    pub source: &'static str,
    pub options: Vec<(&'static str, Value)>,
}

/// One model family's templates; the first is the default for a new
/// configuration.
struct Family {
    /// Matched against the model's name with everything but letters and
    /// digits removed, lower case.
    names: &'static [&'static str],
    templates: fn() -> Vec<Template>,
}

const QWEN38_27B_SOURCE: &str = "Qwen3.8 27B model card, recommended sampling";
const QWEN38_FLASH_NEXT_SOURCE: &str = "Qwen3.8 Flash-Next model card, recommended sampling";

fn qwen38_27b() -> Vec<Template> {
    qwen38_thinking_and_instruct(QWEN38_27B_SOURCE)
}

/// Flash-Next's card gives the same two settings as the 27B's.
fn qwen38_flash_next() -> Vec<Template> {
    qwen38_thinking_and_instruct(QWEN38_FLASH_NEXT_SOURCE)
}

fn qwen38_thinking_and_instruct(source: &'static str) -> Vec<Template> {
    vec![
        Template {
            id: "thinking",
            name: "Thinking",
            summary: "The model thinks before it answers. Best for reasoning, code and hard questions.",
            source,
            options: vec![
                ("reasoning", json!("on")),
                ("temperature", json!(1.0)),
                ("top-p", json!(0.95)),
                ("top-k", json!(20)),
                ("min-p", json!(0.0)),
                ("presence-penalty", json!(0.0)),
                ("repeat-penalty", json!(1.0)),
            ],
        },
        Template {
            id: "instruct",
            name: "Instruct (non-thinking)",
            summary: "The model answers at once, without thinking. Faster replies for chat and simple tasks.",
            source,
            options: vec![
                ("reasoning", json!("off")),
                ("temperature", json!(0.7)),
                ("top-p", json!(0.8)),
                ("top-k", json!(20)),
                ("min-p", json!(0.0)),
                ("presence-penalty", json!(1.5)),
                ("repeat-penalty", json!(1.0)),
            ],
        },
    ]
}

const MUSE_GLIMMER_SOURCE: &str =
    "Muse Glimmer 1.5 GGUF metadata (general.sampling): the makers' generation settings";

/// Muse Glimmer 1.5 30B: one setting for everything. It thinks by its chat
/// template's reasoning effort, not by Ares' reasoning switch, so the
/// template leaves thinking alone.
fn muse_glimmer() -> Vec<Template> {
    vec![Template {
        id: "recommended",
        name: "Recommended",
        summary: "The makers' settings for every use: chat, reasoning and code.",
        source: MUSE_GLIMMER_SOURCE,
        options: vec![
            ("temperature", json!(1.0)),
            ("top-p", json!(0.95)),
            ("top-k", json!(64)),
        ],
    }]
}

const MISTRAL5_NANO_SOURCE: &str = "Mistral 5 Nano model card, recommended sampling";

/// Mistral 5 Nano always thinks, by its template's effort (low, high, max).
fn mistral5_nano() -> Vec<Template> {
    vec![Template {
        id: "recommended",
        name: "Recommended",
        summary: "The makers' settings for every use: chat, reasoning and code.",
        source: MISTRAL5_NANO_SOURCE,
        options: vec![
            ("temperature", json!(1.0)),
            ("top-p", json!(1.0)),
            ("min-p", json!(0.005)),
        ],
    }]
}

const FAMILIES: &[Family] = &[
    Family {
        names: &["qwen3827b"],
        templates: qwen38_27b,
    },
    Family {
        names: &["qwen38flashnext"],
        templates: qwen38_flash_next,
    },
    Family {
        names: &["museglimmer1530b"],
        templates: muse_glimmer,
    },
    Family {
        names: &["nemochonknano95b", "mistral5nano"],
        templates: mistral5_nano,
    },
];

fn normalize(text: &str) -> String {
    text.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Whether a model's metadata name or file name names one of `patterns`
/// (letters and digits only, lower case, such as `qwen3827b`).
pub fn names_model(name: Option<&str>, file_name: &str, patterns: &[&str]) -> bool {
    let candidates = [name.map(normalize), Some(normalize(file_name))];
    candidates.iter().flatten().any(|text| {
        patterns.iter().any(|pattern| {
            // "27b" must not also match "270b".
            text.match_indices(pattern).any(|(at, _)| {
                !text[at + pattern.len()..].starts_with(|c: char| c.is_ascii_digit())
            })
        })
    })
}

/// The templates for a model, from its metadata name or file name. Empty
/// when none is known; the first is the default.
pub fn templates_for(name: Option<&str>, file_name: &str) -> Vec<Template> {
    FAMILIES
        .iter()
        .find(|family| names_model(name, file_name, family.names))
        .map(|family| (family.templates)())
        .unwrap_or_default()
}

/// Whether the model file at `path` names one of `patterns`
/// ([`names_model`]), by its metadata name or its file name.
pub fn path_names_model(path: &std::path::Path, patterns: &[&str]) -> bool {
    let name = crate::memory::model_facts(path)
        .ok()
        .and_then(|facts| facts.name.clone());
    let file = path
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default();
    names_model(name.as_deref(), &file, patterns)
}

/// The templates for the model file at `path`.
pub fn templates_for_path(path: &std::path::Path) -> Vec<Template> {
    let name = crate::memory::model_facts(path)
        .ok()
        .and_then(|facts| facts.name.clone());
    let file = path
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default();
    templates_for(name.as_deref(), &file)
}

/// Every option key a template may set: sampling and thinking only.
#[cfg(test)]
const TEMPLATE_KEYS: &[&str] = &[
    "reasoning",
    "temperature",
    "top-p",
    "top-k",
    "min-p",
    "presence-penalty",
    "repeat-penalty",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_27b_has_thinking_first_and_instruct() {
        let list = templates_for(Some("Qwen3.8-27B"), "Qwen3.8-27B-UD-IQ3_XXS.gguf");
        let ids: Vec<&str> = list.iter().map(|t| t.id).collect();
        assert_eq!(ids, ["thinking", "instruct"]);
        let instruct = &list[1];
        let get = |k: &str| {
            instruct
                .options
                .iter()
                .find(|(key, _)| *key == k)
                .unwrap()
                .1
                .clone()
        };
        assert_eq!(get("temperature"), json!(0.7));
        assert_eq!(get("top-p"), json!(0.8));
        assert_eq!(get("presence-penalty"), json!(1.5));
        assert_eq!(get("reasoning"), json!("off"));
        // Matched by file name when the metadata has no name.
        assert_eq!(templates_for(None, "qwen3.8-27b-q4_k_m.gguf").len(), 2);
        assert!(templates_for(Some("Qwen3.8-270B"), "x.gguf").is_empty());
    }

    #[test]
    fn mistral_5_nano_has_its_makers_settings() {
        let list = templates_for(
            Some("NemoChonk-Nano-95B-A7B-Preview"),
            "NemoChonk-Nano-95B-A7B-Preview-UD-Q4_K_XL-00001-of-00002.gguf",
        );
        assert_eq!(list.len(), 1);
        assert!(list[0].options.contains(&("min-p", json!(0.005))));
        assert_eq!(templates_for(None, "mistral-5-nano.gguf").len(), 1);
    }

    #[test]
    fn flash_next_has_the_same_two_from_its_own_card() {
        let list = templates_for(
            Some("Qwen3.8 Flash Next"),
            "Qwen3.8-Flash-Next-UD-IQ4_XS-00001-of-00004.gguf",
        );
        let ids: Vec<&str> = list.iter().map(|t| t.id).collect();
        assert_eq!(ids, ["thinking", "instruct"]);
        assert_eq!(list[0].source, QWEN38_FLASH_NEXT_SOURCE);
        let thinking = &list[0].options;
        assert!(thinking.contains(&("temperature", json!(1.0))));
        assert!(thinking.contains(&("top-p", json!(0.95))));
        assert!(list[1].options.contains(&("presence-penalty", json!(1.5))));
        // Matched by file name when the metadata has no name.
        assert_eq!(
            templates_for(None, "Qwen3.8-Flash-Next-Q4_K_M.gguf").len(),
            2
        );
    }

    #[test]
    fn muse_glimmer_has_its_makers_settings_and_leaves_thinking_alone() {
        let list = templates_for(
            Some("Muse-Glimmer-1.5-30B"),
            "Muse-Glimmer-1.5-30B-UD-IQ3_M.gguf",
        );
        let ids: Vec<&str> = list.iter().map(|t| t.id).collect();
        assert_eq!(ids, ["recommended"]);
        let options = &list[0].options;
        assert!(options.contains(&("temperature", json!(1.0))));
        assert!(options.contains(&("top-p", json!(0.95))));
        assert!(options.contains(&("top-k", json!(64))));
        assert!(!options.iter().any(|(key, _)| *key == "reasoning"));
        assert_eq!(
            templates_for(None, "muse-glimmer-1.5-30b-Q4_K_M.gguf").len(),
            1
        );
    }

    #[test]
    fn other_models_have_none_and_templates_only_set_sampling() {
        assert!(templates_for(Some("Llama 4 Scout"), "Llama-4-Scout.gguf").is_empty());
        for family in FAMILIES {
            for template in (family.templates)() {
                for (key, _) in &template.options {
                    assert!(TEMPLATE_KEYS.contains(key), "{key}");
                    assert!(
                        crate::options::OPTIONS.iter().any(|o| o.key == *key),
                        "{key} is not in the option catalog"
                    );
                }
            }
        }
    }
}
