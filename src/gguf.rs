use std::collections::{BTreeSet, HashMap};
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
    /// A model (not a drafter or projector) whose architecture Ares runs.
    pub ares_runs: bool,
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

/// The full header of one GGUF file: scalar metadata and the tensor table.
/// Used by the memory estimator; the scanner only needs [`GgufInfo`].
#[derive(Debug, Clone, Default, Serialize)]
pub struct GgufLayout {
    /// Numeric and boolean metadata as numbers, strings as strings. Arrays are
    /// recorded by length, under `<key>.len`.
    pub metadata: std::collections::BTreeMap<String, serde_json::Value>,
    /// The values of short integer and boolean arrays (at most
    /// [`MAX_INT_ARRAY`] long), such as a DFlash drafter's
    /// `dflash.target_layers` or Muse Glimmer's
    /// `attention.sliding_window_pattern` (booleans as 0 and 1).
    #[serde(skip)]
    pub int_arrays: std::collections::BTreeMap<String, Vec<u64>>,
    pub tensors: Vec<TensorInfo>,
    /// Bytes of tensor data in this file (file size minus the header).
    pub data_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TensorInfo {
    pub name: String,
    pub dims: Vec<u64>,
    pub kind: u32,
    /// Bytes this tensor takes in the file, from the distance to the next
    /// tensor's offset; exact without a table of type sizes.
    pub bytes: u64,
}

impl GgufLayout {
    pub fn architecture(&self) -> Option<&str> {
        self.metadata.get("general.architecture")?.as_str()
    }

    /// A numeric metadata value of the model's architecture, such as
    /// `block_count` for `qwen35.block_count`.
    pub fn arch_u64(&self, key: &str) -> Option<u64> {
        let arch = self.architecture()?;
        self.metadata.get(&format!("{arch}.{key}"))?.as_u64()
    }

    /// The same for a key that gives one value, or one for each layer: the
    /// largest (`attention.head_count_kv` is 0 for a recurrent layer).
    pub fn arch_u64_max(&self, key: &str) -> Option<u64> {
        let arch = self.architecture()?;
        self.arch_u64(key).or_else(|| {
            let values = self.int_arrays.get(&format!("{arch}.{key}"))?;
            values.iter().copied().max()
        })
    }

    /// A numeric metadata value by its full key.
    pub fn u64_key(&self, key: &str) -> Option<u64> {
        self.metadata.get(key)?.as_u64()
    }

    pub fn tensor(&self, name: &str) -> Option<&TensorInfo> {
        self.tensors.iter().find(|t| t.name == name)
    }

    pub fn tensor_bytes(&self) -> u64 {
        self.tensors.iter().map(|t| t.bytes).sum()
    }
}

/// Reads the header of a GGUF file, and of every part of a split model.
pub fn read_layout(path: &Path) -> Result<GgufLayout> {
    let parts = split_part_paths(path);
    let mut layout = read_one_layout(&parts[0])?;
    for part in &parts[1..] {
        let more = read_one_layout(part)?;
        layout.tensors.extend(more.tensors);
        layout.data_bytes += more.data_bytes;
    }
    Ok(layout)
}

/// All parts of a split model in order, or just `path`.
pub fn split_part_paths(path: &Path) -> Vec<PathBuf> {
    let Some((prefix, _, total)) = split_parts(path) else {
        return vec![path.to_path_buf()];
    };
    let dir = path.parent().unwrap_or(Path::new("."));
    let parts: Vec<PathBuf> = (1..=total)
        .map(|i| dir.join(format!("{prefix}-{i:05}-of-{total:05}.gguf")))
        .collect();
    if parts.iter().all(|p| p.exists()) {
        parts
    } else {
        vec![path.to_path_buf()]
    }
}

fn read_one_layout(path: &Path) -> Result<GgufLayout> {
    let file_len = std::fs::metadata(path)?.len();
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_METADATA_BYTES).read_to_end(&mut bytes)?;
    parse_layout(&bytes, file_len)
}

pub fn parse_layout(bytes: &[u8], file_len: u64) -> Result<GgufLayout> {
    let mut r = Reader { bytes, pos: 0 };
    if r.take(4) != Some(GGUF_MAGIC.as_slice()) {
        anyhow::bail!("not a GGUF file");
    }
    let version = r.u32().unwrap_or(0);
    if version < 2 {
        anyhow::bail!("unsupported GGUF version {version}");
    }
    let tensor_count = r.u64().unwrap_or(0).min(1_000_000);
    let kv_count = r.u64().unwrap_or(0).min(1_000_000);
    let mut layout = GgufLayout::default();
    for _ in 0..kv_count {
        let key = r
            .string()
            .ok_or_else(|| anyhow::anyhow!("metadata is cut short"))?;
        let kind = r
            .u32()
            .ok_or_else(|| anyhow::anyhow!("metadata is cut short"))?;
        let value = r
            .value_json(kind)
            .ok_or_else(|| anyhow::anyhow!("metadata value of '{key}' is unreadable"))?;
        match value {
            JsonValue::Scalar(value) => {
                layout.metadata.insert(key, value);
            }
            JsonValue::ArrayLen(len) => {
                layout.metadata.insert(format!("{key}.len"), len.into());
            }
            JsonValue::Ints(values) => {
                layout
                    .metadata
                    .insert(format!("{key}.len"), (values.len() as u64).into());
                layout.int_arrays.insert(key, values);
            }
        }
    }
    let mut raw = Vec::with_capacity(tensor_count as usize);
    for _ in 0..tensor_count {
        let name = r
            .string()
            .ok_or_else(|| anyhow::anyhow!("tensor table is cut short"))?;
        let n_dims = r.u32().unwrap_or(0).min(8);
        let dims: Vec<u64> = (0..n_dims).filter_map(|_| r.u64()).collect();
        let kind = r.u32().unwrap_or(0);
        let offset = r.u64().unwrap_or(0);
        raw.push((name, dims, kind, offset));
    }
    let alignment = layout
        .metadata
        .get("general.alignment")
        .and_then(serde_json::Value::as_u64)
        .filter(|a| *a > 0)
        .unwrap_or(32);
    let data_start = (r.pos as u64).div_ceil(alignment) * alignment;
    layout.data_bytes = file_len.saturating_sub(data_start);
    let mut order: Vec<usize> = (0..raw.len()).collect();
    order.sort_by_key(|&i| raw[i].3);
    let mut sizes = vec![0u64; raw.len()];
    for (n, &i) in order.iter().enumerate() {
        let end = order
            .get(n + 1)
            .map(|&next| raw[next].3)
            .unwrap_or(layout.data_bytes);
        sizes[i] = end.saturating_sub(raw[i].3);
    }
    layout.tensors = raw
        .into_iter()
        .zip(sizes)
        .map(|((name, dims, kind, _), bytes)| TensorInfo {
            name,
            dims,
            kind,
            bytes,
        })
        .collect();
    Ok(layout)
}

/// Integer arrays up to this long keep their values.
pub const MAX_INT_ARRAY: u64 = 1024;

enum JsonValue {
    Scalar(serde_json::Value),
    ArrayLen(u64),
    Ints(Vec<u64>),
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

    fn value_json(&mut self, kind: u32) -> Option<JsonValue> {
        use serde_json::Value;
        let scalar = |v: Value| Some(JsonValue::Scalar(v));
        match kind {
            0 => scalar(self.u8()?.into()),
            1 => scalar((self.u8()? as i8).into()),
            2 => scalar(u16::from_le_bytes(self.take(2)?.try_into().ok()?).into()),
            3 => scalar(i16::from_le_bytes(self.take(2)?.try_into().ok()?).into()),
            4 => scalar(self.u32()?.into()),
            5 => scalar((self.u32()? as i32).into()),
            6 => scalar(f32::from_le_bytes(self.take(4)?.try_into().ok()?).into()),
            7 => scalar((self.u8()? != 0).into()),
            8 => scalar(self.string()?.into()),
            9 => {
                let start = self.pos;
                let elem = u32::from_le_bytes(self.bytes.get(start..start + 4)?.try_into().ok()?);
                let count =
                    u64::from_le_bytes(self.bytes.get(start + 4..start + 12)?.try_into().ok()?);
                if matches!(elem, 0..=5 | 7 | 10 | 11) && count <= MAX_INT_ARRAY {
                    self.take(12)?;
                    let values = (0..count)
                        .map(|_| self.value_u64(elem))
                        .collect::<Option<Vec<u64>>>()?;
                    return Some(JsonValue::Ints(values));
                }
                self.skip_value(9)?;
                // Re-read the length from the array header just skipped.
                let len = u64::from_le_bytes(self.bytes[start + 4..start + 12].try_into().ok()?);
                Some(JsonValue::ArrayLen(len))
            }
            10 => scalar(self.u64()?.into()),
            11 => scalar((self.u64()? as i64).into()),
            12 => scalar(f64::from_le_bytes(self.take(8)?.try_into().ok()?).into()),
            _ => None,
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
        "IQ1_S", "IQ1_M", "IQ2_XXS", "IQ2_XS", "IQ2_S", "IQ2_M", "IQ3_XXS", "IQ3_XS", "IQ3_S",
        "IQ3_M", "IQ4_NL", "IQ4_XS", "Q2_K", "Q3_K", "Q4_K", "Q5_K", "Q6_K", "Q8_K", "Q4_0",
        "Q4_1", "Q5_0", "Q5_1", "Q8_0", "MXFP4", "NVFP4", "BF16", "F16", "F32", "TQ1_0", "TQ2_0",
        "Q1_0", "Q2_0",
    ];
    let token = TOKENS.iter().find(|t| name.contains(**t))?;
    // The size of a K quant is part of its name: Q4_K_M, Q6_K_XL.
    let rest = &name[name.find(token)? + token.len()..];
    let size = ["_XXL", "_XL", "_S", "_M", "_L"]
        .iter()
        .find(|size| token.ends_with("_K") && rest.starts_with(**size));
    Some(format!("{token}{}", size.unwrap_or(&"")))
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
        27 => "IQ3_M",
        28 => "IQ2_S",
        29 => "IQ2_M",
        30 => "IQ4_XS",
        31 => "IQ1_M",
        32 => "BF16",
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

/// What the parts of one split model share: their folder, name and count. The
/// same model in another folder is another copy, not more parts of this one.
fn split_key(path: &Path, prefix: &str, total: u32) -> String {
    let folder = path.parent().unwrap_or(Path::new(""));
    format!("{}::{prefix}::{total}", folder.display())
}

/// An MTP file as the model's makers publish it: of the model's architecture
/// (`qwen35`, `qwen4exp` or `nemochonk`), holding only the block. Only such a
/// file's tensors tell it from a model, so they are read for one-file models
/// of these alone.
fn own_mtp_file(path: &Path, arch: Option<&str>) -> bool {
    matches!(
        arch,
        Some("qwen35" | "qwen4exp" | crate::companions::NEMOCHONK)
    ) && split_parts(path).is_none()
        && crate::companions::layout(path).is_ok_and(|l| crate::companions::is_drafter_file(&l))
}

/// Scan the configured directories for GGUF files.
/// Folders where other programs keep GGUF files: LM Studio, Hugging Face's
/// downloads, llama.cpp's, and the browser's.
const USUAL_FOLDERS: &[&str] = &[
    "~/models",
    "~/.lmstudio/models",
    "~/.cache/lm-studio/models",
    "~/.cache/huggingface/hub",
    "~/.cache/llama.cpp",
    "~/Downloads",
];

/// The usual folders, outside the model folders of `settings`, that hold
/// models Ares runs, with how many.
pub fn elsewhere(settings: &ModelSettings) -> Vec<(String, usize)> {
    let real = |dir: &str| std::fs::canonicalize(expand_path(dir, None)).ok();
    let known: Vec<PathBuf> = settings
        .directories
        .iter()
        .filter_map(|d| real(d))
        .collect();
    USUAL_FOLDERS
        .iter()
        .filter(|dir| {
            real(dir).is_some_and(|path| !known.iter().any(|folder| path.starts_with(folder)))
        })
        .filter_map(|dir| {
            let only = ModelSettings {
                directories: vec![(*dir).to_owned()],
                ..settings.clone()
            };
            let runs = scan(&only).iter().filter(|m| m.ares_runs).count();
            (runs > 0).then(|| ((*dir).to_owned(), runs))
        })
        .collect()
}

pub fn scan(settings: &ModelSettings) -> Vec<ScannedModel> {
    // Sets: model folders may lie inside each other, and a file counts once.
    let mut groups: HashMap<String, BTreeSet<PathBuf>> = HashMap::new();
    let mut add = |path: &Path| {
        let key = if settings.group_split_files {
            split_parts(path)
                .map(|(prefix, _, total)| split_key(path, &prefix, total))
                .unwrap_or_else(|| path.to_string_lossy().into_owned())
        } else {
            path.to_string_lossy().into_owned()
        };
        groups.entry(key).or_default().insert(path.to_path_buf());
    };
    // Links to files, as Hugging Face's downloads are: each file once, and by
    // its own path when that is in a model folder too.
    let mut files: BTreeSet<PathBuf> = BTreeSet::new();
    let mut links: Vec<PathBuf> = Vec::new();
    for dir in &settings.directories {
        let dir = expand_path(dir, None);
        if !dir.is_dir() {
            continue;
        }
        let walker = WalkDir::new(&dir)
            .max_depth(settings.scan_depth.max(1))
            .follow_links(settings.follow_symlinks);
        for entry in walker.into_iter().filter_map(std::result::Result::ok) {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("gguf") {
                continue;
            }
            if entry.path_is_symlink() {
                links.push(path.to_path_buf());
            } else if entry.file_type().is_file() {
                files.insert(std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()));
                add(path);
            }
        }
    }
    links.sort();
    for path in links {
        // A broken link, or one to a folder, is no model.
        if let Ok(target) = std::fs::canonicalize(&path)
            && target.is_file()
            && files.insert(target)
        {
            add(&path);
        }
    }

    let mut out = Vec::new();
    for (key, paths) in groups {
        let mut paths: Vec<PathBuf> = paths.into_iter().collect();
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
            .is_some_and(|a| a.ends_with("-mtp") || a == "dflash")
            || own_mtp_file(first, arch.as_deref())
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
        let ares_runs =
            kind == "model" && arch.as_deref().is_some_and(crate::companions::ares_runs);
        out.push(ScannedModel {
            key,
            path: first.to_string_lossy().into_owned(),
            name,
            architecture: arch,
            context_length: info.context_length,
            quant,
            size_bytes,
            split_count,
            ares_runs,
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

    #[test]
    fn a_quant_is_read_from_the_file_name_whole() {
        let quant = |name: &str| quant_from_name(Path::new(name));
        assert_eq!(
            quant("Qwen4-35B-A3B-UD-Q6_K_XL-00001-of-00002.gguf").unwrap(),
            "Q6_K_XL"
        );
        assert_eq!(quant("dflash-Muse-Q4_K_M.gguf").unwrap(), "Q4_K_M");
        assert_eq!(quant("Muse-UD-IQ3_M.gguf").unwrap(), "IQ3_M");
        assert_eq!(quant("model-Q2_K.gguf").unwrap(), "Q2_K");
        assert_eq!(quant("Qwen3.8-27B-UD-IQ3_XXS.gguf").unwrap(), "IQ3_XXS");
        assert_eq!(quant("model.gguf"), None);
        assert_eq!(file_type_name(27), Some("IQ3_M"));
    }

    #[test]
    fn linked_files_are_found_once() {
        use std::os::unix::fs::symlink;
        let root =
            std::env::temp_dir().join(format!("easy-ares-links-{}", crate::util::random_token()));
        // As Hugging Face's downloads: the file is a blob without a name.
        let snapshot = |n: &str| root.join(format!("models--a--b/snapshots/{n}"));
        for folder in [
            root.join("blobs"),
            root.join("own"),
            snapshot("1"),
            snapshot("2"),
        ] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(root.join("blobs/abc"), [0u8; 50]).unwrap();
        symlink(root.join("blobs/abc"), snapshot("1").join("M-Q4_0.gguf")).unwrap();
        symlink(root.join("blobs/abc"), snapshot("2").join("M-Q4_0.gguf")).unwrap();
        symlink(root.join("blobs/gone"), snapshot("2").join("Gone.gguf")).unwrap();
        std::fs::write(root.join("own/Real-Q4_0.gguf"), [0u8; 70]).unwrap();
        symlink(
            root.join("own/Real-Q4_0.gguf"),
            root.join("own/A-link.gguf"),
        )
        .unwrap();
        let settings = ModelSettings {
            directories: vec![root.to_string_lossy().into_owned()],
            ..ModelSettings::default()
        };
        let mut found: Vec<(String, u64)> = scan(&settings)
            .into_iter()
            .map(|m| {
                let path = Path::new(&m.path).strip_prefix(&root).unwrap();
                (path.display().to_string(), m.size_bytes)
            })
            .collect();
        found.sort();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            found,
            [
                ("models--a--b/snapshots/1/M-Q4_0.gguf".to_owned(), 50),
                ("own/Real-Q4_0.gguf".to_owned(), 70),
            ]
        );
    }

    #[test]
    fn copies_of_a_split_model_are_models_of_their_own_size() {
        let root =
            std::env::temp_dir().join(format!("easy-ares-scan-{}", crate::util::random_token()));
        for folder in ["a", "b/UD-Q6"] {
            let folder = root.join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("Big-Q6_K-00001-of-00002.gguf"), [0u8; 300]).unwrap();
            std::fs::write(folder.join("Big-Q6_K-00002-of-00002.gguf"), [0u8; 200]).unwrap();
        }
        std::fs::write(root.join("a/Small-Q4_0.gguf"), [0u8; 70]).unwrap();
        // The second folder lies inside the first: its files are found twice.
        let settings = ModelSettings {
            directories: vec![
                root.to_string_lossy().into_owned(),
                root.join("a").to_string_lossy().into_owned(),
            ],
            ..ModelSettings::default()
        };
        let mut found: Vec<(String, u64, u32)> = scan(&settings)
            .into_iter()
            .map(|m| {
                let path = Path::new(&m.path).strip_prefix(&root).unwrap();
                (path.display().to_string(), m.size_bytes, m.split_count)
            })
            .collect();
        found.sort();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            found,
            [
                ("a/Big-Q6_K-00001-of-00002.gguf".to_owned(), 500, 2),
                ("a/Small-Q4_0.gguf".to_owned(), 70, 1),
                ("b/UD-Q6/Big-Q6_K-00001-of-00002.gguf".to_owned(), 500, 2),
            ]
        );
    }
}
