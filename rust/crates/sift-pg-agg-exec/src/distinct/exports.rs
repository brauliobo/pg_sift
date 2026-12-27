//! C-ABI exports for `RsDistinct` (`src/agg/distinct/ffi.h`).

use crate::spill::set::{sift_rs_spill_drop, spill_get};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;

use crate::c_host::sift_host_free;
use crate::host::sift_rs_bsort_next_raw;
use crate::host::{sift_bsort_end, sift_bsort_spilled_bytes};
use crate::shared::plan_order_bsort::CSiftBlockSort;

use crate::distinct::exact::{
    CSiftDistinctFullStats, DIST_MIN_BUDGET, DIST_NO_PART, DIST_PACK_MAX, DIST_RESET_CAP,
    RsDistinct, SIFT_DIST_CACHE_BYTES, dist_group_bytes, dist_unpack,
};
use crate::par::distinct::CSiftDistCache;

#[inline]
pub fn next_staged<'a, T>(items: &'a [T], pos: &mut usize) -> Option<&'a T> {
    let e = items.get(*pos)?;
    *pos += 1;
    Some(e)
}

#[derive(Debug)]
pub struct SpillReadBuf {
    pub ptr: *mut u8,
    pub cap: u32,
}

impl SpillReadBuf {
    pub fn new() -> Self {
        Self {
            ptr: ptr::null_mut(),
            cap: 0,
        }
    }

    pub unsafe fn next_rec(
        &mut self,
        spill: *mut c_void,
        part: u32,
    ) -> Result<Option<(u64, &[u8])>, sift_host::SiftError> {
        let (mut tag, mut len, mut found, mut _ci) = (0u64, 0u32, false, false);
        // SAFETY: reads next spilled record into `self.ptr`/`self.cap`.
        unsafe {
            spill_get(
                spill,
                part,
                &mut tag,
                &mut self.ptr,
                &mut self.cap,
                &mut len,
                &mut found,
                &mut _ci,
            )
        }?;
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
            // SAFETY: frees host buffer allocated by `spill_get`.
            unsafe { sift_host_free(self.ptr) };
        }
    }
}

#[derive(Debug)]
pub struct BsortGuard(pub *mut CSiftBlockSort);

impl BsortGuard {
    pub unsafe fn next_raw<'a>(&self) -> Result<Option<&'a [u8]>, sift_host::SiftError> {
        let (mut rptr, mut rlen, mut has_row) = (ptr::null(), 0u32, false);
        // SAFETY: streams next sorted record from active `CSiftBlockSort`.
        unsafe {
            sift_pg_base::host_result!(sift_rs_bsort_next_raw(
                self.0,
                &mut rptr,
                &mut rlen,
                &mut has_row
            ))
        }?;
        if !has_row {
            return Ok(None);
        }
        // SAFETY: `rptr` covers `rlen` readable bytes.
        Ok(Some(unsafe { slice::from_raw_parts(rptr, rlen as usize) }))
    }

    pub unsafe fn spilled_bytes(&self) -> u64 {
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
            unsafe { crate::spill::set::sift_rs_spill_drop_mem(d.spill) };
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

pub(crate) unsafe fn distinct_add(
    p: *mut c_void,
    slot: u32,
    key: *const u8,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `p` is valid.
    let d = unsafe { &mut *p.cast::<RsDistinct>() };
    let bytes = if len > 0 {
        // SAFETY: `key` covers `len`.
        unsafe { slice::from_raw_parts(key, len as usize) }
    } else {
        &[]
    };
    d.add_key(slot, bytes)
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

pub(crate) unsafe fn distinct_finish(p: *mut c_void) -> Result<(), sift_host::SiftError> {
    // SAFETY: `p` is valid.
    let d = unsafe { &mut *p.cast::<RsDistinct>() };
    d.finish_all()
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

pub unsafe extern "C" fn dist_packed_cmp(
    a: *const u8,
    alen: u32,
    _ak0: u64,
    b: *const u8,
    blen: u32,
    _bk0: u64,
    arg: *mut c_void,
) -> c_int {
    // SAFETY: `arg` points to `RsDistinct`.
    // SAFETY: `a` covers `alen` readable bytes.
    // SAFETY: `b` covers `blen` readable bytes.
    let (d, sa, sb) = unsafe {
        (
            &*arg.cast::<RsDistinct>(),
            slice::from_raw_parts(a, alen as usize),
            slice::from_raw_parts(b, blen as usize),
        )
    };
    let mut ua = [0u8; DIST_PACK_MAX];
    let mut ub = [0u8; DIST_PACK_MAX];
    let ka = dist_unpack(sa, &mut ua);
    let kb = dist_unpack(sb, &mut ub);
    if d.key_set.is_null() {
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
