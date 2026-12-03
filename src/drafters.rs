//! The drafters a model can use, for the editor's Drafters list: the MTP
//! block built into the model file and the drafter files in the model
//! folders, each marked whether it was made for this model.
//!
//! An MTP drafter file has the architecture `<model architecture>-mtp`, so
//! it matches exactly. A DFlash drafter (`dflash`) does not say which model
//! it was made for; it is listed with the others, not as a match.

use std::path::Path;

use serde::Serialize;

use crate::gguf::ScannedModel;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Drafters {
    /// The model file's architecture, when it could be read.
    pub architecture: Option<String>,
    /// The MTP block inside the model file, when it has one.
    pub mtp_block: Option<MtpBlock>,
    /// Drafter files in the model folders, matching ones first.
    pub files: Vec<DrafterFile>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MtpBlock {
    pub bytes: u64,
    pub layers: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DrafterFile {
    pub path: String,
    pub name: String,
    pub architecture: Option<String>,
    /// `mtp` or `dflash`.
    pub kind: &'static str,
    pub size_bytes: u64,
    /// Made for this model: an MTP block of its architecture.
    pub matches: bool,
}

/// The drafters for the model at `model`, from what the model folders hold.
pub fn for_model(model: &Path, scanned: &[ScannedModel]) -> Drafters {
    let facts = crate::memory::model_facts(model).ok();
    let architecture = facts
        .as_ref()
        .map(|f| f.architecture.clone())
        .filter(|a| !a.is_empty());
    let mtp_block = facts
        .as_ref()
        .filter(|f| f.mtp_bytes > 0)
        .map(|f| MtpBlock {
            bytes: f.mtp_bytes,
            layers: f.mtp_attention_layers.max(1),
        });
    Drafters {
        files: drafter_files(architecture.as_deref(), scanned),
        architecture,
        mtp_block,
    }
}

/// The scanned drafter files, those made for `architecture` first.
pub fn drafter_files(architecture: Option<&str>, scanned: &[ScannedModel]) -> Vec<DrafterFile> {
    let wanted = architecture.map(|a| format!("{a}-mtp"));
    let mut files: Vec<DrafterFile> = scanned
        .iter()
        .filter(|m| m.kind == "drafter")
        .map(|m| {
            let arch = m.architecture.as_deref().unwrap_or_default();
            DrafterFile {
                path: m.path.clone(),
                name: Path::new(&m.path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| m.name.clone()),
                architecture: m.architecture.clone(),
                kind: if arch.contains("dflash") {
                    "dflash"
                } else {
                    "mtp"
                },
                size_bytes: m.size_bytes,
                matches: wanted.as_deref() == Some(arch),
            }
        })
        .collect();
    files.sort_by(|a, b| b.matches.cmp(&a.matches).then(a.path.cmp(&b.path)));
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scanned(path: &str, arch: &str, kind: &str) -> ScannedModel {
        ScannedModel {
            key: path.into(),
            path: path.into(),
            name: path.into(),
            architecture: Some(arch.into()),
            context_length: None,
            quant: None,
            size_bytes: 100,
            split_count: 1,
            kind: kind.into(),
            modified: 0,
        }
    }

    #[test]
    fn only_drafters_of_the_architecture_match() {
        let all = [
            scanned("/m/q35.gguf", "qwen35", "model"),
            scanned("/m/z-q35-mtp.gguf", "qwen35-mtp", "drafter"),
            scanned("/m/a-q4-mtp.gguf", "qwen4exp-mtp", "drafter"),
            scanned("/m/b-dflash.gguf", "dflash", "drafter"),
        ];
        let files = drafter_files(Some("qwen35"), &all);
        let summary: Vec<_> = files
            .iter()
            .map(|f| (f.name.as_str(), f.kind, f.matches))
            .collect();
        assert_eq!(
            summary,
            [
                ("z-q35-mtp.gguf", "mtp", true),
                ("a-q4-mtp.gguf", "mtp", false),
                ("b-dflash.gguf", "dflash", false),
            ]
        );
    }

    #[test]
    fn nothing_matches_an_unknown_model() {
        let all = [scanned("/m/q35-mtp.gguf", "qwen35-mtp", "drafter")];
        assert!(drafter_files(None, &all).iter().all(|f| !f.matches));
    }
}
