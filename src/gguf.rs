use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::Serialize;
use walkdir::WalkDir;

use crate::store::ModelSettings;
use crate::util::expand_path;

const GGUF_MAGIC: &[u8; 4] = b"GGUF";
const MAX_METADATA_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, Default, Serialize)]
pub struct GgufInfo {
    pub architecture: Option<String>,
    pub name: Option<String>,
    pub context_length: Option<u64>,
    pub block_count: Option<u64>,
    pub file_type: Option<u32>,
    pub tensor_count: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScannedModel {
    pub key: String,
    pub path: String,
    pub name: String,
    pub architecture: Option<String>,
    pub context_length: Option<u64>,
    pub quant: Option<String>,
    pub size_bytes: u64,
    pub split_count: u32,
    pub kind: String,
    pub modified: u64,
}

pub fn read_info(path: &Path) -> Result<GgufInfo> {
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_METADATA_BYTES).read_to_end(&mut bytes)?;
    parse_info(&bytes)
}

pub fn parse_info(bytes: &[u8]) -> Result<GgufInfo> {
    let mut r = Reader { bytes, pos: 0 };
    let magic = r.take(4).unwrap_or_default();
    if magic != GGUF_MAGIC {
        anyhow::bail!("not a GGUF file");
    }
    let version = r.u32().unwrap_or(0);
    if version < 2 {
        anyhow::bail!("unsupported GGUF version {version}");
    }
    let tensor_count = r.u64().unwrap_or(0);
    let kv_count = r.u64().unwrap_or(0);
    let mut info = GgufInfo {
        tensor_count,
        ..Default::default()
    };
    let mut architecture: Option<String> = None;
    let limit = kv_count.min(1_000_000);
    for _ in 0..limit {
        let Some(key) = r.string() else { break };
        let Some(kind) = r.u32() else { break };
        match key.as_str() {
            "general.architecture" => architecture = r.value_string(kind),
            "general.name" => info.name = r.value_string(kind),
            "general.file_type" => info.file_type = r.value_u32(kind),
            _ => {
                if let Some(arch) = &architecture {
                    if key == format!("{arch}.context_length") {
                        info.context_length = r.value_u64(kind);
                    } else if key == format!("{arch}.block_count") {
                        info.block_count = r.value_u64(kind);
                    } else {
                        r.skip_value(kind);
                    }
                } else {
                    r.skip_value(kind);
                }
            }
        }
        if r.pos >= bytes.len() {
            break;
        }
    }
    info.architecture = architecture;
    if info.context_length.is_none() {
        info.context_length = None;
    }
    Ok(info)
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        if end > self.bytes.len() {
            return None;
        }
        let out = &self.bytes[self.pos..end];
        self.pos = end;
        Some(out)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    fn u32(&mut self) -> Option<u32> {
        self.take(4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Option<u64> {
        self.take(8)
            .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
    }

    fn string(&mut self) -> Option<String> {
        let len = self.u64()? as usize;
        if len > 16 * 1024 * 1024 {
            return None;
        }
        let bytes = self.take(len)?;
        Some(String::from_utf8_lossy(bytes).into_owned())
    }

    fn value_string(&mut self, kind: u32) -> Option<String> {
        if kind == 8 {
            self.string()
        } else {
            self.skip_value(kind);
            None
        }
    }

    fn value_u32(&mut self, kind: u32) -> Option<u32> {
        match kind {
            0 => self.u8().map(u32::from),
            1 => self.u8().map(|v| v as i8 as u32),
            2 => self
                .take(2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]) as u32),
            3 => self
                .take(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]) as u32),
            4 => self.u32(),
            5 => self.u32(),
            7 => self.u8().map(u32::from),
            10 => self.u64().map(|v| v as u32),
            11 => self.u64().map(|v| v as u32),
            _ => {
                self.skip_value(kind);
                None
            }
        }
    }

    fn value_u64(&mut self, kind: u32) -> Option<u64> {
        match kind {
            0 => self.u8().map(u64::from),
            1 => self.u8().map(|v| v as i8 as u64),
            2 => self
                .take(2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]) as u64),
            3 => self
                .take(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]) as u64),
            4 => self.u32().map(u64::from),
            5 => self.u32().map(|v| v as i32 as u64),
            7 => self.u8().map(u64::from),
            10 => self.u64(),
            11 => self.u64().map(|v| v as i64 as u64),
            _ => {
                self.skip_value(kind);
                None
            }
        }
    }

    fn skip_value(&mut self, kind: u32) -> Option<()> {
        match kind {
            0 | 1 | 7 => self.take(1).map(|_| ()),
            2 | 3 => self.take(2).map(|_| ()),
            4..=6 => self.take(4).map(|_| ()),
            8 => self.string().map(|_| ()),
            9 => {
                let elem = self.u32()?;
                let count = self.u64()?;
                if count > 100_000_000 {
                    return None;
                }
                for _ in 0..count {
                    self.skip_value(elem)?;
                }
                Some(())
            }
            10..=12 => self.take(8).map(|_| ()),
            _ => None,
        }
    }
}

pub fn quant_from_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy().to_ascii_uppercase();
    const TOKENS: &[&str] = &[
        "IQ1_S", "IQ1_M", "IQ2_XXS", "IQ2_XS", "IQ2_S", "IQ3_XXS", "IQ3_XS", "IQ3_S", "IQ4_NL",
        "IQ4_XS", "Q2_K", "Q3_K", "Q4_K", "Q5_K", "Q6_K", "Q8_K", "Q4_0", "Q4_1", "Q5_0", "Q5_1",
        "Q8_0", "MXFP4", "NVFP4", "BF16", "F16", "F32", "TQ1_0", "TQ2_0", "Q1_0", "Q2_0",
    ];
    TOKENS
        .iter()
        .find(|t| name.contains(**t))
        .map(|s| s.to_string())
}

pub fn file_type_name(file_type: u32) -> Option<&'static str> {
    Some(match file_type {
        0 => "F32",
        1 => "F16",
        2 => "Q4_0",
        3 => "Q4_1",
        7 => "Q8_0",
        8 => "Q5_0",
        9 => "Q5_1",
        10 => "Q2_K",
        11 => "Q3_K_S",
        12 => "Q3_K_M",
        13 => "Q3_K_L",
        14 => "Q4_K_S",
        15 => "Q4_K_M",
        16 => "Q5_K_S",
        17 => "Q5_K_M",
        18 => "Q6_K",
        19 => "IQ2_XXS",
        20 => "IQ2_XS",
        21 => "Q2_K_S",
        22 => "IQ3_XS",
        23 => "IQ3_XXS",
        24 => "IQ1_S",
        25 => "IQ4_NL",
        26 => "IQ3_S",
        27 => "IQ2_S",
        28 => "IQ4_XS",
        29 => "IQ1_M",
        30 => "BF16",
        _ => return None,
    })
}

fn split_parts(path: &Path) -> Option<(String, u32, u32)> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    let stem = name.strip_suffix(".gguf").unwrap_or(&name);
    let marker = "-of-";
    let pos = stem.rfind(marker)?;
    let (left, right) = stem.split_at(pos);
    let total: u32 = right.trim_start_matches(marker).parse().ok()?;
    let dash = left.rfind('-')?;
    let (prefix, index) = left.split_at(dash);
    let index: u32 = index.trim_start_matches('-').parse().ok()?;
    Some((prefix.to_owned(), index, total))
}

/// Scan the configured directories for GGUF files.
pub fn scan(settings: &ModelSettings) -> Vec<ScannedModel> {
    let mut groups: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for dir in &settings.directories {
        let dir = expand_path(dir, None);
        if !dir.is_dir() {
            continue;
        }
        let walker = WalkDir::new(&dir)
            .max_depth(settings.scan_depth.max(1))
            .follow_links(settings.follow_symlinks);
        for entry in walker.into_iter().filter_map(std::result::Result::ok) {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("gguf") {
                continue;
            }
            let key = if settings.group_split_files {
                split_parts(path)
                    .map(|(prefix, _, _)| format!("{}::{}", dir.display(), prefix))
                    .unwrap_or_else(|| path.to_string_lossy().into_owned())
            } else {
                path.to_string_lossy().into_owned()
            };
            groups.entry(key).or_default().push(path.to_path_buf());
        }
    }

    let mut out = Vec::new();
    for (key, mut paths) in groups {
        paths.sort_by(|a, b| {
            let ai = split_parts(a).map(|(_, i, _)| i).unwrap_or(0);
            let bi = split_parts(b).map(|(_, i, _)| i).unwrap_or(0);
            ai.cmp(&bi)
        });
        let first = &paths[0];
        let info = read_info(first).unwrap_or_default();
        let split_count = split_parts(first).map(|(_, _, total)| total).unwrap_or(1);
        let size_bytes = paths
            .iter()
            .filter_map(|p| std::fs::metadata(p).ok().map(|m| m.len()))
            .sum();
        let modified = paths
            .iter()
            .filter_map(|p| std::fs::metadata(p).ok().and_then(|m| m.modified().ok()))
            .max()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let arch = info.architecture.clone();
        let kind = if first
            .file_name()
            .is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().contains("mmproj"))
            || arch.as_deref().is_some_and(|a| a.contains("clip"))
        {
            "projector"
        } else if arch
            .as_deref()
            .is_some_and(|a| a.ends_with("-mtp") || a.contains("dflash"))
        {
            "drafter"
        } else {
            "model"
        };
        let name = info.name.clone().unwrap_or_else(|| {
            let stem = first
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            split_parts(first).map(|(p, _, _)| p).unwrap_or(stem)
        });
        let quant = quant_from_name(first)
            .or_else(|| info.file_type.and_then(file_type_name).map(str::to_owned));
        out.push(ScannedModel {
            key,
            path: first.to_string_lossy().into_owned(),
            name,
            architecture: arch,
            context_length: info.context_length,
            quant,
            size_bytes,
            split_count,
            kind: kind.into(),
            modified,
        });
    }
    out.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_string(out: &mut Vec<u8>, value: &str) {
        out.extend_from_slice(&(value.len() as u64).to_le_bytes());
        out.extend_from_slice(value.as_bytes());
    }

    #[test]
    fn parses_a_metadata_header() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"GGUF");
        bytes.extend_from_slice(&3u32.to_le_bytes());
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes.extend_from_slice(&4u64.to_le_bytes());
        push_string(&mut bytes, "general.architecture");
        bytes.extend_from_slice(&8u32.to_le_bytes());
        push_string(&mut bytes, "qwen35");
        push_string(&mut bytes, "general.name");
        bytes.extend_from_slice(&8u32.to_le_bytes());
        push_string(&mut bytes, "Qwen Test");
        push_string(&mut bytes, "qwen35.context_length");
        bytes.extend_from_slice(&4u32.to_le_bytes());
        bytes.extend_from_slice(&32768u32.to_le_bytes());
        push_string(&mut bytes, "qwen35.block_count");
        bytes.extend_from_slice(&4u32.to_le_bytes());
        bytes.extend_from_slice(&32u32.to_le_bytes());
        let info = parse_info(&bytes).unwrap();
        assert_eq!(info.architecture.as_deref(), Some("qwen35"));
        assert_eq!(info.name.as_deref(), Some("Qwen Test"));
        assert_eq!(info.context_length, Some(32768));
        assert_eq!(info.block_count, Some(32));
    }

    #[test]
    fn reads_split_names() {
        let path = Path::new("/models/Qwen-00002-of-00004.gguf");
        assert_eq!(split_parts(path), Some(("Qwen".to_string(), 2, 4)));
    }
}
