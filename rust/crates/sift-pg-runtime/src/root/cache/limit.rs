use std::sync::OnceLock;

use crate::crt::entry::sysconf_ram_bytes;

pub use sift_maint::cache_limit::sift_cache_auto_cap_kb;

pub(crate) fn sift_cache_host_ram_bytes() -> u64 {
    static CACHED_RAM: OnceLock<u64> = OnceLock::new();
    *CACHED_RAM
        .get_or_init(|| sift_maint::cache_limit::effective_host_ram_bytes(sysconf_ram_bytes()))
}
