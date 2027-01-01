use crate::conn::pg::probe::{SiftConnProbeC, SiftConnProbeScanC, conn_scan_pairs_rs, has_row};
use sift_abi::HostMemCtx;
use sift_f1_store::conn_keys_probe_records::{KeySet, KeySetBuilder, KeyStats, PROBE_SEEN_MAX};
use sift_host::SiftError;
use std::collections::HashMap;
pub fn sift_conn_keys_sort_unique(a: &mut [i64], n: u32) -> u32 {
    if n == 0 {
        return 0;
    }
    let sl = a;
    sl.sort_unstable();
    let mut k = 0usize;
    for i in 0..sl.len() {
        if k == 0 || sl[i] != sl[k - 1] {
            sl[k] = sl[i];
            k += 1;
        }
    }
    k as u32
}
/// The keys of `parent`, or null when they need more than `limit` bytes.
///
/// # Safety
/// `parent` is open, `snap` a live snapshot, and `cx` outlives the use of the set.
pub unsafe fn sift_rs_conn_keyset_load<'a>(
    cx: &'a HostMemCtx,
    parent: &sift_abi::HostRel,
    key: i16,
    snap: Option<&sift_abi::HostSnap>,
    limit: usize,
) -> Result<Option<&'a KeySet>, SiftError> {
    unsafe {
        let scan = |each: &mut dyn FnMut(i64)| {
            let mut pair = |key, _| {
                each(key);
                Ok(())
            };
            conn_scan_pairs_rs(Some(parent), 0, key, None, 0, None, snap, &mut pair)
        };
        let mut stats = KeyStats::default();
        scan(&mut |key| stats.add(key))?;
        if stats.bytes() > limit as u64 {
            return Ok(None);
        }
        let mut keys = KeySetBuilder::new(&stats);
        scan(&mut |key| keys.add(key))?;
        Ok(Some(&*crate::pg::mcxt::pg_own_box(cx.as_ptr(), keys.finish())?.0))
    }
}
pub(crate) type SeenKeys = HashMap<i64, bool>;
/// Sets `one` for each row to whether the parent has a row with its key. A null key has none.
///
/// # Safety
/// `scan` is open on the live probe `probe`; `keys` and `nulls`, when it is not null, have a value for each row of `one`.
pub(crate) unsafe fn probe_rows(
    probe: &mut SiftConnProbeC,
    scan: &mut SiftConnProbeScanC,
    keys: &[i64],
    nulls: &[u64],
    one: &mut [bool],
) -> Result<(), SiftError> {
    unsafe {
        let mut cache = probe.seen;
        let seen = cache.as_mut();
        for (row, (&key, one)) in keys.iter().zip(one).enumerate() {
            *one = if nulls.get(row / 64).is_some_and(|word| (word >> (row % 64)) & 1 != 0) {
                false
            } else if let Some(&known) = seen.get(&key) {
                known
            } else {
                let found = has_row(probe, scan, key)?;
                if seen.len() >= PROBE_SEEN_MAX {
                    seen.clear();
                }
                seen.insert(key, found);
                found
            };
        }
        Ok(())
    }
}
