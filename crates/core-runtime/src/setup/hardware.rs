//! What the setup finds out about this computer, and what it recommends for it.

use std::process::Command;

use core_embed::{Device, detect_device};

const MEMORY_FOR_LARGE_MODEL_GB: u64 = 16;

pub(crate) struct Hardware {
    pub(crate) device: Device,
    gpu_problem: Option<String>,
    nvidia_card: Option<String>,
    memory_gb: Option<u64>,
    cpu_cores: usize,
}

impl Hardware {
    pub(crate) fn detect() -> Self {
        let (device, gpu_problem) = detect_device();
        Self {
            device,
            gpu_problem,
            nvidia_card: find_nvidia_card(),
            memory_gb: total_memory_gb(),
            cpu_cores: std::thread::available_parallelism().map_or(1, usize::from),
        }
    }

    fn has_gpu(&self) -> bool {
        self.device != Device::Cpu
    }

    pub(crate) fn recommended_model(&self) -> &'static str {
        let enough_memory = self
            .memory_gb
            .is_none_or(|memory_gb| memory_gb >= MEMORY_FOR_LARGE_MODEL_GB);
        if self.has_gpu() && enough_memory {
            "bge-m3"
        } else {
            "multilingual-e5-base"
        }
    }

    pub(crate) fn recommended_batch_size(&self) -> &'static str {
        if self.has_gpu() { "64" } else { "16" }
    }

    /// Lines to show before the questions.
    pub(crate) fn describe(&self) -> Vec<String> {
        let memory = self
            .memory_gb
            .map_or_else(String::new, |memory_gb| format!(", {memory_gb} GB memory"));
        let mut lines = vec![format!(
            "This computer: {} CPU cores{memory}, embedding runs on: {}",
            self.cpu_cores, self.device
        )];
        if let Some(card) = &self.nvidia_card {
            lines.push(format!("NVIDIA card: {card}"));
            if !self.has_gpu() && !cfg!(feature = "cuda") {
                lines.push(
                    "  This build can't use it. Build Corelamo with --features cuda.".to_owned(),
                );
            }
        }
        if let Some(problem) = &self.gpu_problem {
            lines.push(format!("  The GPU could not start: {problem}"));
        }
        lines
    }
}

fn find_nvidia_card() -> Option<String> {
    let output = Command::new("nvidia-smi")
        .args(["--query-gpu=name,memory.total", "--format=csv,noheader"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty())
}

#[cfg(unix)]
fn total_memory_gb() -> Option<u64> {
    // SAFETY: sysconf only reads a system value
    let (pages, page_size) = unsafe {
        (
            libc::sysconf(libc::_SC_PHYS_PAGES),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    let bytes = u64::try_from(pages)
        .ok()?
        .checked_mul(u64::try_from(page_size).ok()?)?;
    // rounded, because Linux reports a little less than what is installed
    Some((bytes + (1 << 29)) >> 30)
}

#[cfg(not(unix))]
fn total_memory_gb() -> Option<u64> {
    None
}
