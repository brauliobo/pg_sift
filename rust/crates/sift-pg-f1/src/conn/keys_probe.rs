use crate::conn::pg::probe::{SiftConnProbeC, SiftConnProbeScanC, conn_scan_pairs_rs, has_row};
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_f1_store::conn_keys_probe_records::{KeySet, KeySetBuilder, KeyStats, PROBE_SEEN_MAX};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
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
pub unsafe fn sift_rs_conn_keyset_load(
    cx: &HostMemCtx,
    parent: *mut c_void,
    key: i16,
    snap: Option<&sift_abi::HostSnap>,
    limit: usize,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let scan = |each: &mut dyn FnMut(i64)| {
            let mut pair = |key, _| {
                each(key);
                Ok(())
            };
            conn_scan_pairs_rs(
                parent.cast(),
                0,
                key,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                snap.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                &mut pair,
            )
        };
        let mut stats = KeyStats::default();
        scan(&mut |key| stats.add(key))?;
        if stats.bytes() > limit as u64 {
            return Ok(ptr::null_mut());
        }
        let mut keys = KeySetBuilder::new(&stats);
        scan(&mut |key| keys.add(key))?;
        Ok(crate::pg::mcxt::pg_own_box(cx.as_ptr(), keys.finish())?.0.cast())
    }
}
/// # Safety
/// `set` is a set of `sift_rs_conn_keyset_load`.
pub unsafe fn sift_conn_keyset_has_one(set: *const sift_abi::handles::SiftConnKeySet, k: i64) -> bool {
    unsafe { &*set.cast::<KeySet>() }.has_one(k)
}
/// The answers of a probe, kept for keys that come again.
pub(crate) type SeenKeys = HashMap<i64, bool>;
/// # Safety
/// `cx` outlives the use of the map.
pub(crate) unsafe fn new_seen_keys(cx: &HostMemCtx) -> Result<*mut SeenKeys, SiftError> {
    Ok(unsafe { crate::pg::mcxt::pg_own_box(cx.as_ptr(), SeenKeys::with_capacity(1024)) }?.0)
}
/// Sets `one` for each row to whether the parent has a row with its key. A null key has none.
///
/// # Safety
/// `scan` is open on the live probe `probe`; `keys` and `nulls`, when it is not null, have a value for each row of `one`.
pub(crate) unsafe fn probe_rows(
    probe: &SiftConnProbeC,
    scan: &mut SiftConnProbeScanC,
    keys: *const i64,
    nulls: *const u64,
    one: &mut [bool],
) -> Result<(), SiftError> {
    unsafe {
        let (seen, nulls) = (&mut *probe.seen.cast::<SeenKeys>(), opt_slice(nulls, one.len().div_ceil(64)));
        for (row, (&key, one)) in opt_slice(keys, one.len()).iter().zip(one).enumerate() {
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
