//! What this machine has, for recommendations (`docs/recommendations.md`):
//! GPUs from `nvidia-smi`, CPU features and RAM from `/proc`, free space and
//! drive type for a folder, and the installed Ares build. Every probe is
//! best effort: a part that cannot be read is `None` or empty, never an
//! error, and the recommendation then leaves out what depends on it.

use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Default, Serialize)]
pub struct Gpu {
    pub index: u32,
    pub uuid: String,
    pub name: String,
    pub vram_total: u64,
    pub vram_reserved: u64,
    pub vram_used: u64,
    /// "8.9"
    pub compute_capability: String,
    pub driver: String,
    pub display_active: bool,
    pub pcie_gen: Option<u32>,
    pub pcie_width: Option<u32>,
    /// Ares has CUDA code for this card's class ([`CUDA_CLASSES`]); any other
    /// card runs through Vulkan.
    pub ares_supported: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Cpu {
    pub model: String,
    pub logical_cores: u32,
    pub physical_cores: u32,
    pub avx2: bool,
    pub avx512f: bool,
    /// AVX-VNNI or AVX-512 VNNI: Flash-Next computes experts on the CPU with it.
    pub vnni: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Ram {
    pub total: u64,
    pub available: u64,
    pub swap_total: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Storage {
    pub path: String,
    pub free: Option<u64>,
    pub rotational: Option<bool>,
    pub device: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AresInfo {
    pub binary: String,
    pub build: Option<crate::capabilities::BuildIdentity>,
    pub error: Option<String>,
    /// At least one GPU Ares runs on.
    pub supported: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Hardware {
    pub gpus: Vec<Gpu>,
    pub gpu_error: Option<String>,
    pub cpu: Cpu,
    pub ram: Ram,
    pub storage: Storage,
    pub ares: AresInfo,
    /// A hash of the stable parts (GPUs, driver, Ares build, architecture),
    /// for profile keys and provenance; not of free memory or temperature.
    pub fingerprint: String,
    pub warnings: Vec<String>,
    pub read_at: u64,
}

impl Hardware {
    /// What a model may use of VRAM at most: the first GPU's size. Multi-GPU
    /// plans are not recommended yet.
    pub fn vram_total(&self) -> u64 {
        self.gpus.first().map_or(0, |g| g.vram_total)
    }
}

/// The classes an Ares release has CUDA code for (`RELEASE_CUDA_ARCHS` in its
/// release workflow): Turing (RTX 20, GTX 16), A100, Ampere (RTX 30), Ada
/// (RTX 40) and Blackwell (RTX 50).
const CUDA_CLASSES: &[&str] = &["7.5", "8.0", "8.6", "8.9", "12.0"];

/// The share of a GPU's memory Ares may use when Settings sets no VRAM limit.
/// Without a limit Ares plans by its own rules, which keep a sixteenth of the
/// card for a display and another for other programs: about 12 GiB of a 16 GiB
/// card, too little for models that fit with a limit.
pub const DEFAULT_VRAM_PERCENT: u64 = 92;

static DEFAULT_VRAM: OnceLock<Option<String>> = OnceLock::new();

/// `--vram` when Settings sets no limit: [`DEFAULT_VRAM_PERCENT`] of each GPU's
/// memory, in MiB. One size when the GPUs are alike, else one per GPU by its
/// index. None without a GPU.
pub fn default_vram_for(gpus: &[Gpu]) -> Option<String> {
    let share = |gpu: &Gpu| (gpu.vram_total >> 20) * DEFAULT_VRAM_PERCENT / 100;
    let gpus: Vec<&Gpu> = gpus.iter().filter(|gpu| share(gpu) > 0).collect();
    let first = share(gpus.first()?);
    if gpus.iter().all(|gpu| share(gpu) == first) {
        return Some(format!("{first}M"));
    }
    let each: Vec<String> = gpus
        .iter()
        .map(|gpu| format!("{}:{}M", gpu.index, share(gpu)))
        .collect();
    Some(each.join(","))
}

/// Reads the GPUs once, at launch, for [`default_vram`]. Blocking: it runs
/// `nvidia-smi`.
pub fn init_default_vram() -> Option<&'static str> {
    DEFAULT_VRAM
        .get_or_init(|| read_gpus().ok().and_then(|gpus| default_vram_for(&gpus)))
        .as_deref()
}

/// The VRAM limit for Ares when Settings sets none, as read at launch. None
/// before [`init_default_vram`] and on a machine without an NVIDIA GPU.
pub fn default_vram() -> Option<&'static str> {
    DEFAULT_VRAM.get().and_then(Option::as_deref)
}

fn mib(text: &str) -> u64 {
    text.trim().parse::<u64>().unwrap_or(0) * 1024 * 1024
}

/// GPUs from `nvidia-smi`. Blocking.
pub fn read_gpus() -> Result<Vec<Gpu>, String> {
    let output = std::process::Command::new("nvidia-smi")
        .args([
            "--query-gpu=index,uuid,name,memory.total,memory.reserved,memory.used,compute_cap,driver_version,display_active,pcie.link.gen.max,pcie.link.width.max",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .map_err(|e| format!("nvidia-smi: {e}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    Ok(parse_gpus(&String::from_utf8_lossy(&output.stdout)))
}

pub fn parse_gpus(csv: &str) -> Vec<Gpu> {
    csv.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split(',').map(str::trim).collect();
            if f.len() < 9 {
                return None;
            }
            let compute = f[6].to_owned();
            Some(Gpu {
                index: f[0].parse().unwrap_or(0),
                uuid: f[1].to_owned(),
                name: f[2].to_owned(),
                vram_total: mib(f[3]),
                vram_reserved: mib(f[4]),
                vram_used: mib(f[5]),
                ares_supported: CUDA_CLASSES.contains(&compute.as_str()),
                compute_capability: compute,
                driver: f[7].to_owned(),
                display_active: f[8].eq_ignore_ascii_case("enabled"),
                pcie_gen: f.get(9).and_then(|v| v.parse().ok()),
                pcie_width: f.get(10).and_then(|v| v.parse().ok()),
            })
        })
        .collect()
}

pub fn parse_cpuinfo(text: &str) -> Cpu {
    let mut cpu = Cpu::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        match key {
            "processor" => cpu.logical_cores += 1,
            "model name" if cpu.model.is_empty() => cpu.model = value.to_owned(),
            "cpu cores" if cpu.physical_cores == 0 => {
                cpu.physical_cores = value.parse().unwrap_or(0);
            }
            "flags" if !cpu.avx2 && !cpu.avx512f => {
                let flags: Vec<&str> = value.split_whitespace().collect();
                cpu.avx2 = flags.contains(&"avx2");
                cpu.avx512f = flags.contains(&"avx512f");
                cpu.vnni = flags.contains(&"avx_vnni") || flags.contains(&"avx512_vnni");
            }
            _ => {}
        }
    }
    cpu
}

pub fn parse_meminfo(text: &str) -> Ram {
    let kib = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|rest| {
                rest.trim()
                    .trim_end_matches("kB")
                    .trim()
                    .parse::<u64>()
                    .ok()
            })
            .unwrap_or(0)
            * 1024
    };
    Ram {
        total: kib("MemTotal:"),
        available: kib("MemAvailable:"),
        swap_total: kib("SwapTotal:"),
    }
}

/// Free space and drive type of the filesystem holding `path` (or its
/// nearest existing parent).
pub fn read_storage(path: &Path) -> Storage {
    let mut existing = path.to_path_buf();
    while !existing.exists() {
        if !existing.pop() {
            break;
        }
    }
    let mut storage = Storage {
        path: path.to_string_lossy().into_owned(),
        ..Default::default()
    };
    if let Ok(c) = std::ffi::CString::new(existing.to_string_lossy().as_bytes()) {
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut stat) } == 0 {
            storage.free = Some(stat.f_bavail as u64 * stat.f_frsize as u64);
        }
    }
    // The mount with the longest matching prefix names the block device.
    if let Ok(mounts) = std::fs::read_to_string("/proc/mounts") {
        let target = existing.canonicalize().unwrap_or(existing);
        let best = mounts
            .lines()
            .filter_map(|l| {
                let mut parts = l.split_whitespace();
                Some((parts.next()?, parts.next()?))
            })
            .filter(|(_, mount)| target.starts_with(mount))
            .max_by_key(|(_, mount)| mount.len());
        if let Some((source, _)) = best
            && let Some(name) = source.strip_prefix("/dev/")
        {
            storage.device = Some(name.to_owned());
            storage.rotational = rotational(name);
        }
    }
    storage
}

/// `/sys/class/block/<partition>/../queue/rotational`, or the device's own.
fn rotational(name: &str) -> Option<bool> {
    let dev = std::fs::canonicalize(format!("/sys/class/block/{name}")).ok()?;
    for dir in [dev.join("queue"), dev.parent()?.join("queue")] {
        if let Ok(text) = std::fs::read_to_string(dir.join("rotational")) {
            return Some(text.trim() == "1");
        }
    }
    None
}

pub fn fingerprint(gpus: &[Gpu], ares_build: Option<&str>) -> String {
    let mut hasher = Sha256::new();
    for gpu in gpus {
        hasher.update(format!(
            "{}|{}|{}|{}|{};",
            gpu.name, gpu.uuid, gpu.vram_total, gpu.compute_capability, gpu.driver
        ));
    }
    hasher.update(ares_build.unwrap_or("no-ares"));
    hasher.update(std::env::consts::ARCH);
    hasher
        .finalize()
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The last reading, kept for half a minute.
static CACHE: Mutex<Option<(Instant, Hardware)>> = Mutex::new(None);

pub fn forget() {
    *CACHE.lock().unwrap() = None;
}

/// Whether a kept reading answers for this Ares program and storage path. A
/// reading taken before Ares was installed, or of another build, does not:
/// it names no build, or the wrong one, and its fingerprint differs.
fn reading_fits(hw: &Hardware, binary: Option<&str>, storage_path: &Path) -> bool {
    hw.storage.path == storage_path.to_string_lossy()
        && hw.ares.binary == binary.unwrap_or_default()
}

/// Reads the machine. `storage_path` is where the prompt cache would go.
pub async fn read(
    binary: Option<&str>,
    working_dir: &str,
    state_dir: &Path,
    storage_path: &Path,
) -> Hardware {
    if let Some((at, hw)) = CACHE.lock().unwrap().as_ref()
        && at.elapsed() < Duration::from_secs(30)
        && reading_fits(hw, binary, storage_path)
    {
        return hw.clone();
    }
    let storage_path = storage_path.to_path_buf();
    let mut hw = tokio::task::spawn_blocking(move || {
        let (gpus, gpu_error) = match read_gpus() {
            Ok(gpus) => (gpus, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        Hardware {
            gpus,
            gpu_error,
            cpu: std::fs::read_to_string("/proc/cpuinfo")
                .map(|t| parse_cpuinfo(&t))
                .unwrap_or_default(),
            ram: std::fs::read_to_string("/proc/meminfo")
                .map(|t| parse_meminfo(&t))
                .unwrap_or_default(),
            storage: read_storage(&storage_path),
            ..Default::default()
        }
    })
    .await
    .unwrap_or_default();
    hw.ares.binary = binary.unwrap_or_default().to_owned();
    match binary {
        Some(binary) => match crate::capabilities::probe(binary, working_dir, state_dir).await {
            Ok(build) => hw.ares.build = Some(build.identity.clone()),
            Err(error) => hw.ares.error = Some(format!("{error:#}")),
        },
        None => hw.ares.error = Some(crate::builds::NO_BUILD.to_owned()),
    }
    hw.ares.supported = hw.gpus.iter().any(|g| g.ares_supported);
    hw.fingerprint = fingerprint(&hw.gpus, hw.ares.build.as_ref().map(|b| b.id.as_str()));
    hw.warnings = warnings(&hw);
    hw.read_at = crate::util::now_secs();
    *CACHE.lock().unwrap() = Some((Instant::now(), hw.clone()));
    hw
}

pub fn warnings(hw: &Hardware) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(error) = &hw.gpu_error {
        out.push(format!(
            "No GPU reading ({error}): nothing hardware-specific can be recommended."
        ));
    }
    for gpu in hw.gpus.iter().filter(|g| !g.ares_supported) {
        out.push(format!(
            "{} (compute capability {}) is not a card Ares runs through CUDA (RTX 20 to RTX 50, GTX 16, A100): Ares runs it through Vulkan, or leaves it out beside a card it has CUDA code for.",
            gpu.name, gpu.compute_capability
        ));
    }
    if let Some(error) = &hw.ares.error {
        out.push(format!("The Ares program could not be checked: {error}"));
    }
    if hw.storage.rotational == Some(true) {
        out.push(format!(
            "{} is on a spinning disk: a prompt cache there is slow.",
            hw.storage.path
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_vram_limit_is_92_percent_of_each_gpu() {
        let gpu = |index: u32, mib: u64| Gpu {
            index,
            vram_total: mib << 20,
            ..Default::default()
        };
        // An RTX 4080: 16376 MiB.
        assert_eq!(default_vram_for(&[gpu(0, 16376)]), Some("15065M".into()));
        assert_eq!(
            default_vram_for(&[gpu(0, 16376), gpu(1, 16376)]),
            Some("15065M".into())
        );
        assert_eq!(
            default_vram_for(&[gpu(0, 16376), gpu(1, 24576)]),
            Some("0:15065M,1:22609M".into())
        );
        assert_eq!(default_vram_for(&[]), None);
        assert_eq!(default_vram_for(&[gpu(0, 0)]), None);
    }

    #[test]
    fn nvidia_smi_lines_parse() {
        let gpus = parse_gpus(
            "0, GPU-1d1d, NVIDIA GeForce RTX 4080, 16376, 381, 15606, 8.9, 620.73.04, Enabled, 4, 16\n\
             1, GPU-2e2e, Tesla V100, 16384, 0, 0, 7.0, 620.73.04, Disabled, [N/A], [N/A]\n\
             2, GPU-3f3f, NVIDIA GeForce RTX 5060 Ti, 16311, 0, 0, 12.0, 620.73.04, Disabled, 5, 8\n",
        );
        assert_eq!(gpus.len(), 3);
        assert!(gpus[2].ares_supported);
        assert_eq!(gpus[0].vram_total, 16376 << 20);
        assert!(gpus[0].ares_supported && gpus[0].display_active);
        assert_eq!(gpus[0].pcie_gen, Some(4));
        assert!(!gpus[1].ares_supported);
        assert_eq!(gpus[1].pcie_gen, None);
        let hw = Hardware {
            gpus,
            ..Default::default()
        };
        assert!(warnings(&hw).iter().any(|w| w.contains("Tesla V100")));
    }

    #[test]
    fn cpu_and_memory_parse() {
        let cpu = parse_cpuinfo(
            "processor\t: 0\nmodel name\t: Intel Core i9\ncpu cores\t: 8\nflags\t\t: fpu avx2 avx512f avx512_vnni\n\nprocessor\t: 1\n",
        );
        assert_eq!((cpu.logical_cores, cpu.physical_cores), (2, 8));
        assert!(cpu.avx2 && cpu.avx512f && cpu.vnni);
        let ram = parse_meminfo(
            "MemTotal:       65649000 kB\nMemAvailable:   52000000 kB\nSwapTotal: 0 kB\n",
        );
        assert_eq!(ram.total, 65_649_000 * 1024);
        assert_eq!(ram.available, 52_000_000 * 1024);
    }

    #[test]
    fn the_fingerprint_ignores_free_memory() {
        let gpu = |used| Gpu {
            name: "RTX 4080".into(),
            vram_total: 16 << 30,
            vram_used: used,
            compute_capability: "8.9".into(),
            ..Default::default()
        };
        assert_eq!(
            fingerprint(&[gpu(1 << 30)], Some("7f4937ccfc16")),
            fingerprint(&[gpu(9 << 30)], Some("7f4937ccfc16"))
        );
        assert_ne!(
            fingerprint(&[gpu(0)], Some("7f4937ccfc16")),
            fingerprint(&[gpu(0)], Some("b3f1c2d4e5f6"))
        );
    }

    #[test]
    fn a_kept_reading_answers_only_for_its_own_ares() {
        let storage = Path::new("/cache");
        // Read before Ares was installed: no program.
        let mut hw = Hardware::default();
        hw.storage.path = "/cache".into();
        assert!(reading_fits(&hw, None, storage));
        assert!(!reading_fits(&hw, Some("/builds/abc/ares"), storage));
        hw.ares.binary = "/builds/abc/ares".into();
        assert!(reading_fits(&hw, Some("/builds/abc/ares"), storage));
        // Another build, or another storage path.
        assert!(!reading_fits(&hw, Some("/builds/def/ares"), storage));
        assert!(!reading_fits(
            &hw,
            Some("/builds/abc/ares"),
            Path::new("/other")
        ));
    }
}
