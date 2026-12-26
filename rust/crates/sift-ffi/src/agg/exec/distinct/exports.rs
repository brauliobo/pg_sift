//! C-ABI exports for `RsDistinct` (`src/agg/distinct/distinct.h`).

use crate::agg::exec::spill::set::{sift_rs_spill_drop, sift_rs_spill_get};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_free;
use crate::r3_apc_ffi::bsort::{CSiftBlockSort, sift_bsort_end, sift_bsort_spilled_bytes};
use crate::r3_apc_ffi::bsort_cursor::sift_rs_bsort_next_raw;

use crate::agg::exec::distinct::exact::{
    CSiftDistinctFullStats, DIST_MIN_BUDGET, DIST_NO_PART, DIST_PACK_MAX, DIST_RESET_CAP,
    GroupHashFn, KeyEqualSafeFn, RsDistinct, SIFT_DIST_CACHE_BYTES, dist_group_bytes, dist_unpack,
};
use crate::agg::exec::par::distinct::CSiftDistCache;

pub(crate) fn key_equal_with(
    equal_fn: Option<KeyEqualSafeFn>,
    equal_arg: *mut c_void,
    a: &[u8],
    b: &[u8],
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if a == b {
        return Ok(true);
    }
    if let Some(eq_fn) = equal_fn {
        let mut eq = false;
        // SAFETY: `eq_fn` wraps PG equality inside `SIFT_HOST_TRY`.
        let st = unsafe {
            eq_fn(
                equal_arg,
                a.as_ptr(),
                a.len() as u32,
                b.as_ptr(),
                b.len() as u32,
                &mut eq,
                err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        return Ok(eq);
    }
    Ok(false)
}

#[inline]
pub(crate) fn next_staged<'a, T>(items: &'a [T], pos: &mut usize) -> Option<&'a T> {
    let e = items.get(*pos)?;
    *pos += 1;
    Some(e)
}

pub(crate) struct SpillReadBuf {
    pub(crate) ptr: *mut u8,
    pub(crate) cap: u32,
}

impl SpillReadBuf {
    pub(crate) fn new() -> Self {
        Self {
            ptr: ptr::null_mut(),
            cap: 0,
        }
    }

    pub(crate) unsafe fn next_rec(
        &mut self,
        spill: *mut c_void,
        part: u32,
        err: *mut SiftErrBuf,
    ) -> Result<Option<(u64, &[u8])>, SiftStatus> {
        let (mut tag, mut len, mut found, mut _ci) = (0u64, 0u32, false, false);
        // SAFETY: reads next spilled record into `self.ptr`/`self.cap`.
        let st = unsafe {
            sift_rs_spill_get(
                spill,
                part,
                &mut tag,
                &mut self.ptr,
                &mut self.cap,
                &mut len,
                &mut found,
                &mut _ci,
                err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        if !found {
            return Ok(None);
        }
        // SAFETY: `self.ptr` covers `len` readable bytes on `found`.
        Ok(Some((tag, unsafe {
            slice::from_raw_parts(self.ptr, len as usize)
        })))
    }
}

impl Drop for SpillReadBuf {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: frees host buffer allocated by `sift_rs_spill_get`.
            unsafe { sift_host_free(self.ptr.cast()) };
        }
    }
}

pub(crate) struct BsortGuard(pub(crate) *mut CSiftBlockSort);

impl BsortGuard {
    pub(crate) unsafe fn next_raw<'a>(
        &self,
        err: *mut SiftErrBuf,
    ) -> Result<Option<&'a [u8]>, SiftStatus> {
        let (mut rptr, mut rlen, mut has_row) = (ptr::null(), 0u32, false);
        // SAFETY: streams next sorted record from active `CSiftBlockSort`.
        let st = unsafe { sift_rs_bsort_next_raw(self.0, &mut rptr, &mut rlen, &mut has_row, err) };
        if !st.is_ok() {
            return Err(st);
        }
        if !has_row {
            return Ok(None);
        }
        // SAFETY: `rptr` covers `rlen` readable bytes.
        Ok(Some(unsafe { slice::from_raw_parts(rptr, rlen as usize) }))
    }

    pub(crate) unsafe fn spilled_bytes(&self) -> u64 {
        // SAFETY: `self.0` is a live `CSiftBlockSort`.
        unsafe { sift_bsort_spilled_bytes(self.0) }
    }
}

impl Drop for BsortGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: destroys initialized `CSiftBlockSort`.
            unsafe { sift_bsort_end(self.0) };
        }
    }
}

/// Creates a `RsDistinct` handle (`sift_rs_distinct_create`).
///
/// # Safety
/// `cx` must be valid.
pub unsafe extern "C" fn sift_rs_distinct_create(
    cx: *mut HostMemCtx,
    budget: u64,
    has_emit: bool,
) -> *mut c_void {
    Box::into_raw(Box::new(RsDistinct::new(cx, 0, budget, has_emit))).cast()
}

/// Drops a `RsDistinct` handle (`sift_rs_distinct_drop`).
///
/// # Safety
/// `p` must be null or returned by `sift_rs_distinct_create`.
pub unsafe extern "C" fn sift_rs_distinct_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created via `Box::into_raw`.
        drop(unsafe { Box::from_raw(p.cast::<RsDistinct>()) });
    }
}

/// Drops a `RsDistinct` handle's Rust heap memory (including nested `RsSpillSet` and caches)
/// without calling `BufFileClose` (safe during transaction abort or `proc_exit_inprogress`).
///
/// # Safety
/// `p` must be null or returned by `sift_rs_distinct_create`.
pub unsafe extern "C" fn sift_rs_distinct_drop_mem(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created via `Box::into_raw`; detach `HostBufFile` pointers before drop.
        let mut d = unsafe { Box::from_raw(p.cast::<RsDistinct>()) };
        if !d.spill.is_null() {
            // SAFETY: frees nested `RsSpillSet` Rust memory without closing PG `BufFile`s.
            unsafe { crate::agg::exec::spill::set::sift_rs_spill_drop_mem(d.spill) };
            d.spill = ptr::null_mut();
        }
        drop(d);
    }
}

/// Updates the memory budget (`sift_rs_distinct_set_budget`).
///
/// # Safety
/// `p` must be valid.
pub unsafe extern "C" fn sift_rs_distinct_set_budget(p: *mut c_void, budget: u64) {
    // SAFETY: `p` is valid.
    unsafe { (*p.cast::<RsDistinct>()).budget = budget.max(DIST_MIN_BUDGET) };
}

/// Configures group key hash & safe equality callbacks (`sift_rs_distinct_group_keys`).
///
/// # Safety
/// `p` must be valid.
pub unsafe extern "C" fn sift_rs_distinct_group_keys(
    p: *mut c_void,
    group_hash: Option<GroupHashFn>,
    equal_fn: Option<KeyEqualSafeFn>,
    equal_arg: *mut c_void,
) {
    // SAFETY: `p` is valid.
    let d = unsafe { &mut *p.cast::<RsDistinct>() };
    d.group_hash = group_hash;
    d.equal_fn = equal_fn;
    d.equal_arg = equal_arg;
}

/// Configures valued slots bitmask (`sift_rs_distinct_visit_values`).
///
/// # Safety
/// `p` must be valid; `slots` covers `nwords` when non-null.
pub unsafe extern "C" fn sift_rs_distinct_visit_values(
    p: *mut c_void,
    slots: *const u64,
    nwords: u32,
    has_visit: bool,
) {
    // SAFETY: `p` is valid.
    let d = unsafe { &mut *p.cast::<RsDistinct>() };
    d.value_slots.clear();
    if !slots.is_null() && nwords > 0 {
        // SAFETY: `slots` covers `nwords`.
        d.value_slots
            .extend_from_slice(unsafe { slice::from_raw_parts(slots, nwords as usize) });
    }
    d.has_value_visit = has_visit;
}

/// Adds a key to `slot` (`sift_rs_distinct_add`).
///
/// # Safety
/// `p`, `key` (when `len > 0`), and `err` must be valid.
pub unsafe extern "C" fn sift_rs_distinct_add(
    p: *mut c_void,
    slot: u32,
    key: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is valid.
    let d = unsafe { &mut *p.cast::<RsDistinct>() };
    let bytes = if len > 0 {
        // SAFETY: `key` covers `len`.
        unsafe { slice::from_raw_parts(key, len as usize) }
    } else {
        &[]
    };
    d.add_key(slot, bytes, err)
}

/// Resets `RsDistinct` for reuse across partitions (`sift_rs_distinct_reset`).
///
/// # Safety
/// `p` must be valid.
pub unsafe extern "C" fn sift_rs_distinct_reset(p: *mut c_void) {
    // SAFETY: `p` is valid.
    let d = unsafe { &mut *p.cast::<RsDistinct>() };
    if !d.spill.is_null() {
        // SAFETY: drops owned spill set.
        unsafe { sift_rs_spill_drop(d.spill) };
        d.spill = ptr::null_mut();
    }
    d.resident = DIST_NO_PART;
    for c in &mut d.cache {
        *c = CSiftDistCache {
            hash: 0,
            tag: 0,
            len1: 0,
            bytes: [0; SIFT_DIST_CACHE_BYTES],
        };
    }
    d.finished = false;
    if d.tab.len() > DIST_RESET_CAP {
        d.tab = Vec::new();
    } else {
        d.tab.fill(None);
    }
    d.nent = 0;
    d.arena_bytes = 0;
    d.count.fill(0);
    d.st = CSiftDistinctFullStats::default();
    d.group_emits.clear();
    d.group_pos = 0;
    d.value_emits.clear();
    d.value_pos = 0;
}

/// Finishes `RsDistinct` and stages all group/value emits (`sift_rs_distinct_finish`).
///
/// # Safety
/// `p` and `err` must be valid.
pub unsafe extern "C" fn sift_rs_distinct_finish(
    p: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is valid.
    let d = unsafe { &mut *p.cast::<RsDistinct>() };
    d.finish_all(err)
}

/// Pops next staged group count emit (`sift_rs_distinct_next_group`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_distinct_next_group(
    p: *mut c_void,
    slot_out: *mut u32,
    prefix_out: *mut *const u8,
    plen_out: *mut u32,
    count_out: *mut u64,
) -> bool {
    // SAFETY: `p` is valid.
    let d = unsafe { &mut *p.cast::<RsDistinct>() };
    let Some(e) = next_staged(&d.group_emits, &mut d.group_pos) else {
        return false;
    };
    // SAFETY: outputs are writable.
    unsafe {
        *slot_out = e.slot;
        *prefix_out = e.prefix.as_ptr();
        *plen_out = e.prefix.len() as u32;
        *count_out = e.count;
    }
    true
}

/// Pops next staged value emit (`sift_rs_distinct_next_value`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_distinct_next_value(
    p: *mut c_void,
    slot_out: *mut u32,
    key_out: *mut *const u8,
    len_out: *mut u32,
) -> bool {
    // SAFETY: `p` is valid.
    let d = unsafe { &mut *p.cast::<RsDistinct>() };
    let Some(e) = next_staged(&d.value_emits, &mut d.value_pos) else {
        return false;
    };
    // SAFETY: outputs are writable.
    unsafe {
        *slot_out = e.slot;
        *key_out = e.key.as_ptr();
        *len_out = e.key.len() as u32;
    }
    true
}

/// Returns ungrouped count for `slot` (`sift_rs_distinct_count`).
///
/// # Safety
/// `p` must be valid.
pub unsafe extern "C" fn sift_rs_distinct_count(p: *const c_void, slot: u32) -> u64 {
    // SAFETY: `p` is valid.
    let d = unsafe { &*p.cast::<RsDistinct>() };
    d.count.get(slot as usize).copied().unwrap_or(0)
}

/// Returns current bytes held (`sift_rs_distinct_bytes`).
///
/// # Safety
/// `p` must be valid.
pub unsafe extern "C" fn sift_rs_distinct_bytes(p: *const c_void) -> u64 {
    // SAFETY: `p` is valid.
    unsafe { (*p.cast::<RsDistinct>()).bytes_used() }
}

/// Returns pointer to `SiftDistinctStats` (`sift_rs_distinct_stats`).
///
/// # Safety
/// `p` must be valid.
pub unsafe extern "C" fn sift_rs_distinct_stats(p: *const c_void) -> *const CSiftDistinctFullStats {
    // SAFETY: `p` is valid.
    unsafe { &(*p.cast::<RsDistinct>()).st }
}

pub(crate) unsafe extern "C" fn dist_packed_cmp(
    a: *const u8,
    alen: u32,
    _ak0: u64,
    b: *const u8,
    blen: u32,
    _bk0: u64,
    arg: *mut c_void,
) -> c_int {
    // SAFETY: `arg` points to `RsDistinct`.
    let d = unsafe { &*arg.cast::<RsDistinct>() };
    // SAFETY: `a` covers `alen` readable bytes.
    let sa = unsafe { slice::from_raw_parts(a, alen as usize) };
    // SAFETY: `b` covers `blen` readable bytes.
    let sb = unsafe { slice::from_raw_parts(b, blen as usize) };
    let mut ua = [0u8; DIST_PACK_MAX];
    let mut ub = [0u8; DIST_PACK_MAX];
    let ka = dist_unpack(sa, &mut ua);
    let kb = dist_unpack(sb, &mut ub);
    if d.equal_fn.is_none() {
        return ka.cmp(kb) as c_int;
    }
    let c = ka[..4].cmp(&kb[..4]);
    if c != core::cmp::Ordering::Equal {
        return c as c_int;
    }
    let gla = if d.has_emit {
        dist_group_bytes(&ka[4..])
    } else {
        0
    };
    let glb = if d.has_emit {
        dist_group_bytes(&kb[4..])
    } else {
        0
    };
    let ha = d.group_hash_of(&ka[4..4 + gla]);
    let hb = d.group_hash_of(&kb[4..4 + glb]);
    if ha != hb {
        return if ha < hb { -1 } else { 1 };
    }
    let va = &ka[4 + gla..];
    let vb = &kb[4 + glb..];
    let vc = va.cmp(vb);
    if vc != core::cmp::Ordering::Equal {
        return vc as c_int;
    }
    ka[4..4 + gla].cmp(&kb[4..4 + glb]) as c_int
}
