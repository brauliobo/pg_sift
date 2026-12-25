//! Stub backend compiled when Cargo feature `vulkan` is disabled (default).
//!
//! Forces `sift.gpu` to `off`, emits at most one session NOTICE when a user
//! sets `sift.gpu = auto|on`, and always routes execution back to the CPU engine.

use crate::backend::{GpuExecOutcome, VkBackend};
use crate::guc::{GpuGucConfig, GpuNoticeState};
use crate::vk_types::{SiftVkKey, VkCaps, VkJob, VkResult, VkStatus};

/// Zero-dependency stub backend used when `--features vulkan` is not enabled.
#[derive(Clone, Debug, Default)]
pub struct StubVkBackend {
    caps: VkCaps,
}

impl StubVkBackend {
    pub fn new() -> Self {
        Self::default()
    }

    /// Evaluates a request when Vulkan support is not compiled in:
    /// always returns `GpuExecOutcome::FallbackCpu` and emits a once-per-session NOTICE
    /// if the user explicitly enabled `sift.gpu = auto|on`.
    pub fn try_gpu_agg(cfg: &GpuGucConfig, notice_state: &mut GpuNoticeState) -> GpuExecOutcome {
        let notice = if cfg.mode.is_enabled() {
            notice_state
                .emit_once(
                    "sift.gpu is disabled in this build (compile with --features vulkan); using CPU",
                )
                .map(str::to_owned)
        } else {
            None
        };
        GpuExecOutcome::FallbackCpu {
            status: VkStatus::Fail,
            notice,
        }
    }
}

impl VkBackend for StubVkBackend {
    fn caps(&self) -> &VkCaps {
        &self.caps
    }

    fn is_usable(&self) -> bool {
        false
    }

    fn resident_batch(&self, _keys: &[SiftVkKey], out: &mut [bool]) -> u32 {
        out.fill(false);
        0
    }

    fn run_job(&mut self, _job: &VkJob) -> VkResult {
        VkResult {
            status: VkStatus::Fail,
            ..VkResult::default()
        }
    }
}
