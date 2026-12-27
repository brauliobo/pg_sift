//! Always-available `sift.gpu*` GUC configuration and once-per-session NOTICE
//! throttling mirroring `src/agg/gpu/scan.h` and `src/agg/gpu.c`.

/// Execution mode for `sift.gpu` (`off`, `auto`, `on`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum GpuMode {
    #[default]
    Off = 0,
    Auto = 1,
    On = 2,
}

impl GpuMode {
    /// Parses a PostgreSQL enum value (`off`, `auto`, `on`, case-insensitive).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "0" | "false" => Some(Self::Off),
            "auto" => Some(Self::Auto),
            "on" | "1" | "true" => Some(Self::On),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::On => "on",
        }
    }

    #[inline]
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }

    /// `sift.gpu = on` permits software Vulkan implementations (e.g. llvmpipe).
    #[inline]
    pub const fn allow_software(self) -> bool {
        matches!(self, Self::On)
    }
}

/// Default minimum rows threshold for `sift.gpu_min_rows`.
pub const SIFT_GPU_DEFAULT_MIN_ROWS: u64 = 100_000;
/// Default device chunk cache ceiling in MiB (`sift.gpu_cache_mb`).
pub const SIFT_GPU_DEFAULT_CACHE_MB: u32 = 512;
/// Cooldown after a failed Vulkan open before retrying (`SIFT_VK_RETRY_MS`).
pub const SIFT_VK_RETRY_MS: u64 = 30_000;

/// Snapshot of the four `sift.gpu*` GUC settings (`src/agg/gpu/scan.h`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GpuGucConfig {
    pub mode: GpuMode,
    pub min_rows: u64,
    pub device: String,
    pub cache_mb: u32,
}

impl Default for GpuGucConfig {
    fn default() -> Self {
        Self {
            mode: GpuMode::Off,
            min_rows: SIFT_GPU_DEFAULT_MIN_ROWS,
            device: String::new(),
            cache_mb: SIFT_GPU_DEFAULT_CACHE_MB,
        }
    }
}

impl GpuGucConfig {
    pub fn with_mode(mode: GpuMode) -> Self {
        Self {
            mode,
            ..Self::default()
        }
    }

    #[inline]
    pub const fn cache_bytes(&self) -> u64 {
        (self.cache_mb as u64) << 20
    }

    /// True if `vulkan` feature is compiled into this crate.
    #[inline]
    pub const fn vulkan_compiled_in() -> bool {
        cfg!(feature = "vulkan")
    }

    /// Effective mode after enforcing build-time feature gating:
    /// when `vulkan` is disabled, `sift.gpu` is always forced to `Off`.
    #[inline]
    pub const fn effective_mode(&self) -> GpuMode {
        if Self::vulkan_compiled_in() {
            self.mode
        } else {
            GpuMode::Off
        }
    }
}

/// Tracks once-per-session NOTICE emission and 30 s failure retry cooldown.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GpuNoticeState {
    notified: bool,
    last_notice: Option<String>,
    last_fail_ms: Option<u64>,
}

impl GpuNoticeState {
    pub const fn new() -> Self {
        Self {
            notified: false,
            last_notice: None,
            last_fail_ms: None,
        }
    }

    /// Records a fallback/disabled notice, returning `Some(&str)` at most once
    /// per session so repeated queries never spam PostgreSQL logs.
    pub fn emit_once(&mut self, msg: impl Into<String>) -> Option<&str> {
        if self.notified {
            return None;
        }
        self.notified = true;
        self.last_notice = Some(msg.into());
        self.last_notice.as_deref()
    }

    /// Records a device failure timestamp (`now_ms`) and emits a one-time notice.
    pub fn record_failure(&mut self, now_ms: u64, reason: impl Into<String>) -> Option<&str> {
        self.last_fail_ms = Some(now_ms);
        self.emit_once(reason)
    }

    /// Returns `true` if the device is currently within the 30 s retry cooldown.
    #[inline]
    pub fn in_retry_cooldown(&self, now_ms: u64) -> bool {
        self.last_fail_ms
            .is_some_and(|t| now_ms.saturating_sub(t) < SIFT_VK_RETRY_MS)
    }

    #[inline]
    pub fn last_notice(&self) -> Option<&str> {
        self.last_notice.as_deref()
    }
}
