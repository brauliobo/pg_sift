use super::pg_leaf::{debug1_str, sift_host_current_mcxt, sift_pg_mcxt_allocated};

pub(crate) fn sift_f2b_hook_log_dirty_chunks(total: u32, dirty: u32, visits: u32) {
    debug1_str(&format!("scope dirty chunks: total={total} dirty={dirty} visits={visits}"));
}

pub(crate) fn sift_f2b_hook_log_pub_live() {
    if cfg!(feature = "testing") {
        // SAFETY: reads current memory context allocation bytes.
        let live = unsafe { sift_pg_mcxt_allocated(sift_host_current_mcxt()) };
        debug1_str(&format!("scope publication live={live}"));
    }
}

pub(crate) fn sift_f2b_hook_log_pair_sort(
    rows: u64,
    passes: u32,
    reads: u64,
    writes: u64,
    comparisons: u64,
    is_members: bool,
) {
    let stream = if is_members { "members" } else { "keys" };
    debug1_str(&format!(
        "scope pair sort: rows={rows} passes={passes} read={reads} written={writes} comparisons={comparisons} stream={stream}"
    ));
}
