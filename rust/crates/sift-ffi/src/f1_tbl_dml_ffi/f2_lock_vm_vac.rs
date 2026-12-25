//! C-ABI FFI cutover for Format 2 vacuum chunk ordering (`vac_order.c`),
//! VM span planning / orphan sweep / bitmap helpers (`vm/{pg,orphan,clear}.c`),
//! 3-tier lock helpers (`lock/*`), DDL `F2ColMap` (`ddl.c`), and wide-blob
//! validation (`blob.c`), backed by `#![forbid(unsafe_code)]` `sift-table-am`
//! and `sift-table-f2`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::dir_substrate::wire::SIFT_BOUND_BYTES;
use sift_host::SiftError;
use sift_table_am::vac_order::{VacPartMeta, order_vac_chunks};
use sift_table_am::vm_plan::{
    SIFT_TBL_OFFMASK_WORDS, SIFT_VM_WORDS_PER_PAGE, VmGapRange, vm_compute_orphan_gaps,
    vm_orphan_gap_contains, vm_orphan_reaped_check, vm_words_mark,
};
use sift_table_f2::blob::BlobRef;
use sift_table_f2::ddl::{ColMapMode, SIFT_TBL_F2_MAX_COLS};
use sift_table_f2::lock::{
    LockConflictMatrix, LockTupleMode, esc_coarse_modes, esc_intent_modes, esc_modes_conflict,
    spec_range_key,
};
use sift_table_f2::vacuum::DeadTidRunStage;

use crate::f1_tbl_dml_ffi::host_alloc_in;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};

// ============================================================================
// 1. O(N log N) Vacuum Chunk Ordering (replaces `src/table/f2/vac_order.c`)
// ============================================================================

/// C-ABI prefix of `SiftPartDesc` matching `src/core/f2/manifest/manifest.h` (312 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartDesc {
    pub part_gen: u64,
    pub _hdr_and_dv: [u8; 24],
    pub min_xid: u64,
    pub _xid_rows_dead: [u8; 32],
    pub nbytes: u64,
    pub key_lo: [u8; SIFT_BOUND_BYTES],
    pub key_hi: [u8; SIFT_BOUND_BYTES],
    pub _tail: [u8; 152],
}

const _: () = assert!(size_of::<CSiftPartDesc>() == 312);
const _: () = assert!(offset_of!(CSiftPartDesc, part_gen) == 0);
const _: () = assert!(offset_of!(CSiftPartDesc, min_xid) == 32);
const _: () = assert!(offset_of!(CSiftPartDesc, nbytes) == 72);
const _: () = assert!(offset_of!(CSiftPartDesc, key_lo) == 80);
const _: () = assert!(offset_of!(CSiftPartDesc, key_hi) == 120);

/// C-ABI `SiftVacHeld` matching `src/table/f2/vac_order.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftVacHeld {
    pub part: i32,
    pub _pad: i32,
    pub oldest: u64,
}

const _: () = assert!(size_of::<CSiftVacHeld>() == 16);
const _: () = assert!(offset_of!(CSiftVacHeld, part) == 0);
const _: () = assert!(offset_of!(CSiftVacHeld, oldest) == 8);

#[inline]
fn cmp_ordering_to_c(ord: core::cmp::Ordering) -> c_int {
    match ord {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Equal => 0,
        core::cmp::Ordering::Greater => 1,
    }
}

/// `qsort` comparator ordering `const SiftPartDesc *` pointers by `(min_xid, part_gen)`
/// (`sift_vac_by_age`).
///
/// # Safety
/// `a` and `b` must each point to a valid `const CSiftPartDesc *`.
pub unsafe extern "C" fn sift_vac_by_age(a: *const c_void, b: *const c_void) -> c_int {
    // SAFETY: caller guarantees `a` and `b` point to valid `const CSiftPartDesc *` pointers.
    let (x, y) = unsafe {
        let xp = *(a.cast::<*const CSiftPartDesc>());
        let yp = *(b.cast::<*const CSiftPartDesc>());
        (&*xp, &*yp)
    };
    cmp_ordering_to_c(
        x.min_xid
            .cmp(&y.min_xid)
            .then_with(|| x.part_gen.cmp(&y.part_gen)),
    )
}

/// `qsort` comparator ordering `SiftVacHeld` entries by `(oldest, part)` (`sift_vac_by_held`).
///
/// # Safety
/// `a` and `b` must each point to a valid `CSiftVacHeld`.
pub unsafe extern "C" fn sift_vac_by_held(a: *const c_void, b: *const c_void) -> c_int {
    // SAFETY: caller guarantees `a` and `b` point to valid `CSiftVacHeld` structs.
    let (x, y) = unsafe { (&*a.cast::<CSiftVacHeld>(), &*b.cast::<CSiftVacHeld>()) };
    cmp_ordering_to_c(x.oldest.cmp(&y.oldest).then_with(|| x.part.cmp(&y.part)))
}

/// O(N log N) chunk ordering attaching each small overlapping stray part (`nbytes < 16 KiB`)
/// to its oldest overlapping host (`sift_vac_order_chunks`).
///
/// # Safety
/// When `n > 0`, `chosen` must point to `n` valid readable/writable `*const CSiftPartDesc`
/// pointers (each non-null), and `attached` must point to `n` writable `bool` slots.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vac_order_chunks(
    chosen: *mut *const CSiftPartDesc,
    n: c_int,
    attached: *mut bool,
) {
    if n <= 0 || chosen.is_null() || attached.is_null() {
        return;
    }
    let len = n as usize;
    // SAFETY: caller guarantees `chosen` and `attached` each hold `len` elements.
    let (chosen_slice, attached_slice) = unsafe {
        (
            slice::from_raw_parts_mut(chosen, len),
            slice::from_raw_parts_mut(attached, len),
        )
    };

    let aged: Vec<*const CSiftPartDesc> = chosen_slice.to_vec();
    let metas: Vec<VacPartMeta> = aged
        .iter()
        .enumerate()
        .map(|(age, &p)| {
            // SAFETY: each entry in `chosen` is a valid non-null `CSiftPartDesc` pointer.
            let desc = unsafe { &*p };
            VacPartMeta {
                age,
                nbytes: desc.nbytes,
                key_lo: desc.key_lo,
                key_hi: desc.key_hi,
            }
        })
        .collect();

    let out = order_vac_chunks(&metas);
    for (k, (&src_idx, &is_att)) in out.order.iter().zip(out.attached.iter()).enumerate() {
        chosen_slice[k] = aged[src_idx];
        attached_slice[k] = is_att;
    }
}

// ============================================================================
// 2. Visibility Map Planning, Orphan Sweep & Bitmap (`vm/pg.c`, `vm/orphan.c`)
// ============================================================================

/// C-ABI `Span` matching `src/table/f2/vm/int.h` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSpan {
    pub lo: u64,
    pub hi: u64,
    pub xid: u32,
    pub part_id: u32,
    pub part: *const c_void,
}

const _: () = assert!(size_of::<CSpan>() == 32);

/// C-ABI `Spans` matching `src/table/f2/vm/int.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSpans {
    pub v: *mut CSpan,
    pub n: i32,
    pub cap: i32,
}

const _: () = assert!(size_of::<CSpans>() == 16);

/// `(lo, hi)` of `n` spans at `v`.
///
/// # Safety
/// `v` must be null or readable for `n` elements.
unsafe fn span_ranges(v: *const CSpan, n: c_int) -> Vec<(u64, u64)> {
    // SAFETY: caller contract.
    unsafe { opt_slice(v, n.max(0) as usize) }
        .iter()
        .map(|s| (s.lo, s.hi))
        .collect()
}

/// C-ABI `VmPartial` matching `src/table/f2/vm/int.h` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CVmPartial {
    pub vblock: u32,
    pub horizon: u32,
    pub frozen: bool,
    pub publish: bool,
    pub _pad: [u8; 2],
}

const _: () = assert!(size_of::<CVmPartial>() == 12);

/// C-ABI `SiftVmClearRange` matching `src/table/f2/vm/vm.h` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftVmClearRange {
    pub lo: u32,
    pub hi: u32,
}

const _: () = assert!(size_of::<CSiftVmClearRange>() == 8);

/// C-ABI `VmOrphanSweep` matching `src/table/f2/vm/int.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CVmOrphanSweep {
    pub entries: *const CVmPartial,
    pub n: u32,
    pub _pad0: u32,
    pub live: *mut u64,
    pub gaps: *mut CSiftVmClearRange,
    pub ngaps: i32,
    pub _pad1: i32,
}

const _: () = assert!(size_of::<CVmOrphanSweep>() == 40);
const _: () = assert!(offset_of!(CVmOrphanSweep, live) == 16);
const _: () = assert!(offset_of!(CVmOrphanSweep, gaps) == 24);
const _: () = assert!(offset_of!(CVmOrphanSweep, ngaps) == 32);

/// C-ABI `ItemPointerData` matching PostgreSQL `storage/itemptr.h` (6 bytes).
pub use sift_abi::ffi::CItemPointerData;

const _: () = assert!(size_of::<CItemPointerData>() == 6);

thread_local! {
    static VM_TID_SPANS: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
}

/// Computes uncovered vblock gaps below `limit` from sorted `clean` and `unfit` spans
/// (`sift_vm_orphan_gaps`).
///
/// # Safety
/// `sw`, `clean`, and `unfit` must be valid pointers; `clean.v` and `unfit.v` must be valid for
/// `clean.n` and `unfit.n` readable `CSpan` entries respectively.
pub unsafe extern "C" fn sift_vm_orphan_gaps(
    sw: *mut CVmOrphanSweep,
    clean: *const CSpans,
    unfit: *const CSpans,
    limit: u64,
) {
    if sw.is_null() || clean.is_null() || unfit.is_null() {
        return;
    }
    // SAFETY: caller guarantees `sw`, `clean`, and `unfit` are valid pointers with valid arrays.
    let (sw_ref, clean_ranges, unfit_ranges) = unsafe {
        let (clean_ref, unfit_ref) = (&*clean, &*unfit);
        (
            &mut *sw,
            span_ranges(clean_ref.v, clean_ref.n),
            span_ranges(unfit_ref.v, unfit_ref.n),
        )
    };
    let computed = vm_compute_orphan_gaps(&clean_ranges, &unfit_ranges, limit);
    let existing = sw_ref.ngaps.max(0) as usize;
    let total = existing + computed.len();
    let alloc_cap = total.max(1);
    // SAFETY: allocates in current host MemoryContext so C callers can `pfree(sw->gaps)`.
    let gaps = unsafe {
        host_alloc_in(
            ptr::null_mut(),
            alloc_cap * size_of::<CSiftVmClearRange>(),
            false,
        )
    }
    .cast::<CSiftVmClearRange>();
    if gaps.is_null() {
        sw_ref.gaps = ptr::null_mut();
        return;
    }
    // SAFETY: `gaps` has capacity `alloc_cap >= total`.
    let out = unsafe { slice::from_raw_parts_mut(gaps, alloc_cap) };
    for (i, g) in computed.iter().enumerate() {
        out[existing + i] = CSiftVmClearRange { lo: g.lo, hi: g.hi };
    }
    sw_ref.ngaps = total as i32;
    sw_ref.gaps = gaps;
}

/// Tests whether `blk` falls inside any gap of `sw` (`sift_vm_orphan_gap`).
///
/// # Safety
/// `sw` must be a valid readable `CVmOrphanSweep`.
pub unsafe extern "C" fn sift_vm_orphan_gap(sw: *const CVmOrphanSweep, blk: u32) -> bool {
    if sw.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `sw` is readable and `sw.gaps` has `ngaps` entries.
    let gaps_c = unsafe {
        let sw_ref = &*sw;
        opt_slice(sw_ref.gaps, sw_ref.ngaps.max(0) as usize)
    };
    let gaps: Vec<VmGapRange> = gaps_c.iter().map(|g| VmGapRange::new(g.lo, g.hi)).collect();
    vm_orphan_gap_contains(&gaps, blk)
}

/// Binary-searches sorted `entries[0..n]` for `vblock == blk` (`sift_vm_swept_find`).
///
/// # Safety
/// When `n > 0`, `entries` must point to `n` readable sorted `CVmPartial` entries.
pub unsafe extern "C" fn sift_vm_swept_find(entries: *const CVmPartial, n: u32, blk: u32) -> i32 {
    // SAFETY: null-safe slice conversion guarded by caller length.
    let slice = unsafe { opt_slice(entries, n as usize) };
    match slice.binary_search_by_key(&blk, |e| e.vblock) {
        Ok(idx) => idx as i32,
        Err(_) => -1,
    }
}

/// Tests whether an index tuple `itemptr` is orphaned/reaped according to `sw`
/// (`sift_vm_orphan_reaped`).
///
/// # Safety
/// `itemptr` and `sw` must be valid readable pointers; `sw.live` must have
/// `sw.n * SIFT_TBL_OFFMASK_WORDS` readable `u64` words.
pub unsafe extern "C" fn sift_vm_orphan_reaped(
    itemptr: *const CItemPointerData,
    sw: *const CVmOrphanSweep,
) -> bool {
    if itemptr.is_null() || sw.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `itemptr`, `sw`, and `sw`'s arrays are valid.
    let (blk, off, swept_idx, live_opt, gaps_c) = unsafe {
        let ip = &*itemptr;
        let sw_ref = &*sw;
        let blk = (u32::from(ip.bi_hi) << 16) | u32::from(ip.bi_lo);
        let entries = opt_slice(sw_ref.entries, sw_ref.n as usize);
        let swept_idx = entries.binary_search_by_key(&blk, |e| e.vblock).ok();
        let live_opt = if sw_ref.live.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(
                sw_ref.live,
                (sw_ref.n as usize) * SIFT_TBL_OFFMASK_WORDS,
            ))
        };
        let gaps_c = opt_slice(sw_ref.gaps, sw_ref.ngaps.max(0) as usize);
        (blk, ip.ip_posid, swept_idx, live_opt, gaps_c)
    };
    let gaps: Vec<VmGapRange> = if swept_idx.is_none() {
        gaps_c.iter().map(|g| VmGapRange::new(g.lo, g.hi)).collect()
    } else {
        Vec::new()
    };
    vm_orphan_reaped_check(blk, off, swept_idx, live_opt, &gaps)
}

/// Marks the even (all-visible) bits of `[lo, hi]` overlapping `[base, base + 32672)` in `words`
/// (`sift_vm_words_mark` backend).
///
/// # Safety
/// `words` must point to `1021` (`SIFT_VM_WORDS_PER_PAGE`) writable `u64` words.
pub(crate) unsafe fn sift_rs_vm_words_mark(words: *mut u64, base: u64, lo: u64, hi: u64) {
    // SAFETY: null-safe slice conversion for `SIFT_VM_WORDS_PER_PAGE` words.
    let w = unsafe { opt_slice_mut(words, SIFT_VM_WORDS_PER_PAGE) };
    vm_words_mark(w, base, lo, hi);
}

// ============================================================================
// 3. Format 2 Lock Manager, Wide Blob, DDL F2ColMap, and Dead-TID Helpers
// ============================================================================

/// Tests whether two `LockTupleMode` values conflict using `sift-table-f2::lock::LockConflictMatrix`.
pub(crate) fn sift_rs_f2_lock_modes_conflict(a: u8, b: u8) -> bool {
    let Some(ma) = LockTupleMode::from_u8(a) else {
        return false;
    };
    let Some(mb) = LockTupleMode::from_u8(b) else {
        return false;
    };
    LockConflictMatrix::conflicts(ma, mb)
}

/// Tests whether an escalated coarse lock mode conflicts with an intent lock mode using
/// `sift-table-f2::lock::{esc_coarse_modes, esc_intent_modes, esc_modes_conflict}`.
pub(crate) fn sift_rs_f2_lock_esc_conflicts(coarse_mode: u8, intent_mode: u8) -> bool {
    let Some(cm) = LockTupleMode::from_u8(coarse_mode) else {
        return false;
    };
    let Some(im) = LockTupleMode::from_u8(intent_mode) else {
        return false;
    };
    esc_modes_conflict(esc_coarse_modes(cm), esc_intent_modes(im))
}

/// Returns the staged-insert range key for a TID (`sift-table-f2::lock::spec_range_key`).
pub(crate) fn sift_rs_f2_lock_spec_range_key(tid: u64) -> u64 {
    spec_range_key(tid)
}

/// Validates a serialized `SiftTblBlobRef` byte slice via `sift-table-f2::blob::BlobRef::decode`.
///
/// # Safety
/// `bytes` must be valid for `len` readable bytes; `err` must be null or a valid `SiftErrBuf`.
pub(crate) unsafe fn sift_rs_f2_blob_validate_ref(
    bytes: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if bytes.is_null() {
            return Err(SiftError::CorruptOtherData {
                msg: "wide blob reference pointer is null".to_owned(),
                detail: String::new(),
            });
        }
        // SAFETY: caller guarantees `bytes` is valid for `len` bytes.
        let slice = unsafe { slice::from_raw_parts(bytes, len) };
        let _ = BlobRef::decode(slice)?;
        Ok(())
    })
}

/// Classifies the `F2ColMap` mapping mode between a current column and a stored physical column
/// (`sift-table-f2::ddl::ColMapMode`).
pub(crate) fn sift_rs_f2_ddl_col_map_mode(
    cur_kind: u8,
    cur_scale: u8,
    phys_kind: u8,
    phys_scale: u8,
    phys_present: bool,
) -> u8 {
    let _max_cols = SIFT_TBL_F2_MAX_COLS;
    let mode = if !phys_present {
        ColMapMode::Missing
    } else if cur_kind == phys_kind && cur_scale == phys_scale {
        ColMapMode::Direct
    } else if cur_kind == phys_kind {
        ColMapMode::WidenN64
    } else {
        ColMapMode::Recast
    };
    mode as u8
}

/// Returns the in-memory dead-TID stage count after staging `ntids` into
/// `sift-table-f2::vacuum::DeadTidRunStage`.
///
/// # Safety
/// When `ntids > 0`, `tids` must point to `ntids` readable `u64` values.
pub(crate) unsafe fn sift_rs_f2_vac_stage_dedup(
    tids: *const u64,
    ntids: usize,
    out: *mut u64,
) -> usize {
    if ntids == 0 || tids.is_null() || out.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `tids` holds `ntids` readable `u64`s.
    let raw = unsafe { slice::from_raw_parts(tids, ntids) };
    let mut stage = DeadTidRunStage::new(ntids.saturating_mul(16).max(4096));
    for &tid in raw {
        stage.push(tid);
    }
    let sorted = stage.finish_sorted();
    // SAFETY: caller guarantees `out` has capacity `>= ntids >= sorted.len()`.
    unsafe { ptr::copy_nonoverlapping(sorted.as_ptr(), out, sorted.len()) };
    sorted.len()
}
