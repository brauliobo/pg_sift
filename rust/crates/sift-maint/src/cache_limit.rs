//! Pure host memory / cgroup cache auto-cap sizing helpers.

use core::ffi::c_int;

pub const CACHE_AUTO_MIN_KB: u64 = 256;

pub fn parse_cgroup_mem_limit(text: &str) -> u64 {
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

#[cfg(target_os = "linux")]
pub fn read_cgroup_mem_limit(path: &str) -> u64 {
    let Ok(text) = std::fs::read_to_string(path) else {
        return 0;
    };
    parse_cgroup_mem_limit(&text)
}

pub fn effective_host_ram_bytes(sysconf_ram: u64) -> u64 {
    #[cfg(target_os = "linux")]
    {
        let mut cg = read_cgroup_mem_limit("/sys/fs/cgroup/memory.max");
        if cg == 0 {
            cg = read_cgroup_mem_limit("/sys/fs/cgroup/memory/memory.limit_in_bytes");
        }
        if cg > 0 && (sysconf_ram == 0 || cg < sysconf_ram) {
            return cg;
        }
    }
    sysconf_ram
}

pub fn sift_cache_auto_cap_kb(default_kb: c_int, ram_bytes: u64, max_conns: c_int) -> c_int {
    if default_kb <= 0 || ram_bytes == 0 || max_conns <= 0 {
        return default_kb;
    }
    let per_conn_kb = (ram_bytes / 4) / (max_conns as u64) / 1024;
    if per_conn_kb >= (default_kb as u64) {
        return default_kb;
    }
    let floor = (default_kb as u64).min(CACHE_AUTO_MIN_KB);
    per_conn_kb.max(floor) as i32
}
