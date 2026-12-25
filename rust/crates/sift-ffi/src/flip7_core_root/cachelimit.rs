//! Host RAM / cgroup cache auto-cap calculation replacing `src/core/cachelimit.c`.

use core::ffi::c_int;
use std::sync::OnceLock;

const CACHE_AUTO_MIN_KB: u64 = 256;

use crate::r3_core_ffi::core_entry_pg_ops::flip7_sysconf_ram_bytes as sift_flip7_sysconf_ram_bytes;

#[cfg(target_os = "linux")]
fn read_cgroup_mem_limit(path: &str) -> u64 {
    let Ok(text) = std::fs::read_to_string(path) else {
        return 0;
    };
    let trimmed = text.trim();
    if trimmed.starts_with("max") {
        return 0;
    }
    let digits_end = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_end == 0 {
        return 0;
    }
    match trimmed[..digits_end].parse::<u64>() {
        Ok(v) if v >= (16u64 << 20) => v,
        _ => 0,
    }
}

/// Returns effective host RAM bytes (minimum of `sysconf` physical RAM and cgroup limit).
pub(crate) fn sift_cache_host_ram_bytes() -> u64 {
    static CACHED_RAM: OnceLock<u64> = OnceLock::new();
    *CACHED_RAM.get_or_init(|| {
        // SAFETY: `sift_flip7_sysconf_ram_bytes` is an infallible C helper calling `sysconf`.
        let mut ram = unsafe { sift_flip7_sysconf_ram_bytes() };
        #[cfg(target_os = "linux")]
        {
            let mut cg = read_cgroup_mem_limit("/sys/fs/cgroup/memory.max");
            if cg == 0 {
                cg = read_cgroup_mem_limit("/sys/fs/cgroup/memory/memory.limit_in_bytes");
            }
            if cg > 0 && (ram == 0 || cg < ram) {
                ram = cg;
            }
        }
        ram
    })
}

/// Computes auto-capped per-backend cache limit in KiB given default KiB, host RAM, and `max_connections`.
pub fn sift_cache_auto_cap_kb(default_kb: c_int, ram_bytes: u64, max_conns: c_int) -> c_int {
    if default_kb <= 0 || ram_bytes == 0 || max_conns <= 0 {
        return default_kb;
    }
    let per_conn_kb = (ram_bytes / 4) / (max_conns as u64) / 1024;
    if per_conn_kb >= (default_kb as u64) {
        return default_kb;
    }
    let floor = (default_kb as u64).min(CACHE_AUTO_MIN_KB);
    per_conn_kb.max(floor) as c_int
}
