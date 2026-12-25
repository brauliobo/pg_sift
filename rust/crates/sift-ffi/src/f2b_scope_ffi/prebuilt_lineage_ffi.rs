//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/prebuilt.c`
//! - `src/col/f2/scope/lineage.c`

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::lineage_remap_ffi::CSiftLineageGranMap;
use super::pack_open::CSiftManifestScopeRef;
use super::refresh_budget::CSiftF2PartDiff;
use super::{host_palloc, host_pfree, status_to_err};
use crate::ffi_guard;

const SIFT_CRC32C_POLY: u32 = 0x82F6_3B78;
const SIFT_LINEAGE_MAGIC: u32 = 1_397_509_703;
const SIFT_LINEAGE_VERSION: u16 = 1;
const SIFT_LINEAGE_MAX_EVENTS: u16 = 64;
const SIFT_LINEAGE_MAX_FOLDED: u32 = 4096;
const SIFT_LINEAGE_ROW_DEL: u16 = 1;
const SIFT_LINEAGE_ROW_DELTA: u16 = 2;
const SIFT_LINEAGE_F_PURE: u32 = 1;
const SIFT_LINEAGE_F_GRANULE_MAP: u32 = 2;
const SIFT_LINEAGE_F_FOLDED_DEL: u32 = 4;
const SIFT_LINEAGE_F_FOLDED_DELTA: u32 = 8;
const SIFT_LINEAGE_F_OVERFLOW: u32 = 16;

#[cfg(feature = "testing")]
static FAST_FLIP_STATS: [core::sync::atomic::AtomicI64; 3] =
    [const { core::sync::atomic::AtomicI64::new(0) }; 3];

/// Exact C ABI layout of `SiftLineageLogHdr` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLineageLogHdr {
    pub magic: u32,
    pub version: u16,
    pub nevents: u16,
    pub next_seq: u64,
}

/// Exact C ABI layout of `SiftLineageEventHdr` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLineageEventHdr {
    pub seq: u64,
    pub pad_hi: u64,
    pub part_id: u64,
    pub flags: u32,
    pub nold: u16,
    pub nnew: u16,
    pub nmap: u16,
    pub nfolded_del: u16,
    pub nfolded_upd: u16,
    pub pad: u16,
}

/// Exact C ABI layout of `SiftLineagePartRef` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLineagePartRef {
    pub part_gen: u64,
    pub ngranules: u32,
    pub pad: u32,
    pub rest: [u64; 2],
}

/// Exact C ABI layout of `SiftLineageFoldedRow` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLineageFoldedRow {
    pub old_gen: u64,
    pub tid: u64,
    pub old_granule: u32,
    pub old_row: u16,
    pub flags: u16,
}

/// Exact C ABI layout of `SiftLineageEvent` (96 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLineageEvent {
    pub hdr: CSiftLineageEventHdr,
    pub old_parts: *mut CSiftLineagePartRef,
    pub extra_fields: [u64; 3],
    pub new_parts: *mut CSiftLineagePartRef,
    pub gran_map: *mut CSiftLineageGranMap,
    pub folded: *mut CSiftLineageFoldedRow,
}

/// Exact C ABI layout of `SiftLineageLog` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLineageLog {
    pub hdr: CSiftLineageLogHdr,
    pub nevents: u32,
    pub pad: u32,
    pub events: *mut CSiftLineageEvent,
    pub raw: *mut u8,
}

/// Exact C ABI layout of `SiftLineageFoldBuf` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLineageFoldBuf {
    pub cx: *mut HostMemCtx,
    pub rows: *mut CSiftLineageFoldedRow,
    pub n: u32,
    pub cap: u32,
    pub ndel: u32,
    pub nupd: u32,
    pub overflow: bool,
    pub pad: [u8; 7],
}

const _: () = assert!(size_of::<CSiftLineageLogHdr>() == 16);
const _: () = assert!(size_of::<CSiftLineageEventHdr>() == 40);
const _: () = assert!(size_of::<CSiftLineagePartRef>() == 32);
const _: () = assert!(size_of::<CSiftLineageFoldedRow>() == 24);
const _: () = assert!(size_of::<CSiftLineageEvent>() == 96);
const _: () = assert!(size_of::<CSiftLineageLog>() == 40);
const _: () = assert!(size_of::<CSiftLineageFoldBuf>() == 40);

use super::lineage_rt::{
    sift_f2b_hook_commit_lineage_cas_run, sift_f2b_hook_fold_buf_grow,
    sift_f2b_hook_foreach_summary_run, sift_f2b_hook_lineage_abort_run,
    sift_f2b_hook_lineage_attach_run, sift_f2b_hook_lineage_has_folded_run,
    sift_f2b_hook_lineage_prepare_run, sift_f2b_hook_lineage_prune_run,
    sift_f2b_hook_lineage_read_run, sift_f2b_hook_lineage_retired_lossless_run,
    sift_f2b_hook_scope_dependents_run,
};

use super::flip_rt::{sift_f2b_hook_prebuildable_run, sift_f2b_hook_validate_one_run};

/* ---- 1. prebuilt.c ---- */

#[inline]
fn gf2_matrix_times(mat: &[u32; 32], mut vec: u32) -> u32 {
    let mut sum = 0u32;
    let mut i = 0usize;
    while vec != 0 {
        if (vec & 1) != 0 {
            sum ^= mat[i];
        }
        vec >>= 1;
        i += 1;
    }
    sum
}

#[inline]
fn gf2_matrix_square(square: &mut [u32; 32], mat: &[u32; 32]) {
    for (dst, &m) in square.iter_mut().zip(mat.iter()) {
        *dst = gf2_matrix_times(mat, m);
    }
}

/// Shift a CRC32C difference across `len` trailing zero bytes in O(log len) over GF(2).
pub(crate) fn sift_rs_f2b_crc32c_shift_zeros(mut delta: u32, mut len: u64) -> u32 {
    if delta == 0 || len == 0 {
        return delta;
    }
    let mut even = [0u32; 32];
    let mut odd = [0u32; 32];
    odd[0] = SIFT_CRC32C_POLY;
    let mut row = 1u32;
    for slot in odd.iter_mut().skip(1) {
        *slot = row;
        row <<= 1;
    }
    gf2_matrix_square(&mut even, &odd);
    gf2_matrix_square(&mut odd, &even);
    loop {
        gf2_matrix_square(&mut even, &odd);
        if (len & 1) != 0 {
            delta = gf2_matrix_times(&even, delta);
        }
        len >>= 1;
        if len == 0 {
            break;
        }
        gf2_matrix_square(&mut odd, &even);
        if (len & 1) != 0 {
            delta = gf2_matrix_times(&odd, delta);
        }
        len >>= 1;
        if len == 0 {
            break;
        }
    }
    delta
}

#[cfg(feature = "testing")]
/// Records fast-flip telemetry from `prebuilt` fast-flip path.
pub(crate) fn sift_rs_f2b_fast_flip_note(spans: i64, bytes: i64) {
    use core::sync::atomic::Ordering::Relaxed;
    FAST_FLIP_STATS[0].fetch_add(1, Relaxed);
    FAST_FLIP_STATS[1].fetch_add(spans, Relaxed);
    FAST_FLIP_STATS[2].fetch_add(bytes, Relaxed);
}

#[cfg(feature = "testing")]
/// Reads and optionally resets fast-flip stats for `sift_test_f2_fast_flip_stats`.
///
/// # Safety
/// `out` must point to 3 writable `i64` values.
pub(crate) unsafe fn sift_rs_f2b_fast_flip_stats_get(reset: bool, out: *mut i64) {
    use core::sync::atomic::Ordering::Relaxed;
    let vals = if reset {
        [
            FAST_FLIP_STATS[0].swap(0, Relaxed),
            FAST_FLIP_STATS[1].swap(0, Relaxed),
            FAST_FLIP_STATS[2].swap(0, Relaxed),
        ]
    } else {
        [
            FAST_FLIP_STATS[0].load(Relaxed),
            FAST_FLIP_STATS[1].load(Relaxed),
            FAST_FLIP_STATS[2].load(Relaxed),
        ]
    };
    // SAFETY: `out` has 3 writable `i64` elements.
    unsafe {
        *out = vals[0];
        *out.add(1) = vals[1];
        *out.add(2) = vals[2];
    }
}

/// Replaces `sift_f2_scope_prebuildable` (`src/col/f2/scope/prebuilt.c`).
///
/// # Safety
/// `rel`, `ok_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_prebuildable(
    rel: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: checks whether any scope on `rel` is prebuildable.
            unsafe { sift_f2b_hook_prebuildable_run(rel, ok_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_validate_one` (`src/col/f2/scope/prebuilt.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_validate_one(
    heap: *mut c_void,
    rel: *mut c_void,
    store: *mut c_void,
    base: *const c_void,
    mr: *const c_void,
    snap: *mut c_void,
    ref_out: *mut CSiftManifestScopeRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: validates, fast-flips, patches, or rebuilds prebuilt summary.
            unsafe { sift_f2b_hook_validate_one_run(heap, rel, store, base, mr, snap, ref_out, eb) }
        })
    })
}

/* ---- 2. lineage.c ---- */

/// Replaces `sift_f2s_lineage_fold_add` (`src/col/f2/scope/lineage.c`).
///
/// # Safety
/// `buf` may be null or a valid `SiftLineageFoldBuf` pointer; `err` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_lineage_fold_add(
    buf: *mut CSiftLineageFoldBuf,
    old_gen: u64,
    tid: u64,
    old_granule: u32,
    old_row: u16,
    flags: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if buf.is_null() {
            return Ok(());
        }
        // SAFETY: `buf` is non-null.
        let b = unsafe { &mut *buf };
        if (flags & SIFT_LINEAGE_ROW_DEL) != 0 {
            b.ndel += 1;
        }
        if (flags & SIFT_LINEAGE_ROW_DELTA) != 0 {
            b.nupd += 1;
        }
        if b.overflow {
            return Ok(());
        }
        if b.n >= SIFT_LINEAGE_MAX_FOLDED {
            b.overflow = true;
            return Ok(());
        }
        if b.n == b.cap {
            let cap = SIFT_LINEAGE_MAX_FOLDED.min(32u32.max(b.cap * 2));
            let bytes = (cap as usize) * size_of::<CSiftLineageFoldedRow>();
            let mut new_rows: *mut CSiftLineageFoldedRow = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: allocates or repallocs in `b.cx` (or `CurrentMemoryContext`).
                unsafe { sift_f2b_hook_fold_buf_grow(b.cx, b.rows, bytes, &mut new_rows, eb) }
            })?;
            b.rows = new_rows;
            b.cap = cap;
        }
        // SAFETY: `b.n < b.cap`.
        unsafe {
            *b.rows.add(b.n as usize) = CSiftLineageFoldedRow {
                old_gen,
                tid,
                old_granule,
                old_row,
                flags,
            };
        }
        b.n += 1;
        Ok(())
    })
}

/// Replaces `sift_f2s_lineage_parse_bytes` (`src/col/f2/scope/lineage.c`).
///
/// # Safety
/// `raw` must cover `len` bytes; `log` and `ok_out` and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_lineage_parse_bytes(
    raw: *mut u8,
    len: u64,
    log: *mut CSiftLineageLog,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: zeroes `log` and sets `*ok_out = false`.
        unsafe {
            ptr::write_bytes(log, 0, 1);
            *ok_out = false;
        }
        let hdr_sz = size_of::<CSiftLineageLogHdr>() as u64;
        if len < hdr_sz {
            return Ok(());
        }
        let mut hdr = CSiftLineageLogHdr::default();
        // SAFETY: `len >= hdr_sz`.
        unsafe {
            ptr::copy_nonoverlapping(raw, &raw mut hdr as *mut u8, hdr_sz as usize);
        }
        if hdr.magic != SIFT_LINEAGE_MAGIC
            || hdr.version != SIFT_LINEAGE_VERSION
            || hdr.nevents > SIFT_LINEAGE_MAX_EVENTS
        {
            return Ok(());
        }
        if hdr.nevents == 0 {
            if hdr_sz != len {
                return Ok(());
            }
            // SAFETY: writes empty parsed log.
            unsafe {
                (*log).hdr = hdr;
                (*log).raw = raw;
                *ok_out = true;
            }
            return Ok(());
        }
        let nev = usize::from(hdr.nevents);
        let events =
            host_palloc(nev * size_of::<CSiftLineageEvent>(), true)? as *mut CSiftLineageEvent;
        let valid_ev_flags = SIFT_LINEAGE_F_PURE
            | SIFT_LINEAGE_F_GRANULE_MAP
            | SIFT_LINEAGE_F_FOLDED_DEL
            | SIFT_LINEAGE_F_FOLDED_DELTA
            | SIFT_LINEAGE_F_OVERFLOW;
        let mut off = hdr_sz;
        let mut prev_seq = 0u64;
        let mut valid = true;
        let ev_hdr_sz = size_of::<CSiftLineageEventHdr>() as u64;
        for i in 0..nev {
            if len - off < ev_hdr_sz {
                valid = false;
                break;
            }
            let mut eh = CSiftLineageEventHdr::default();
            // SAFETY: `off + ev_hdr_sz <= len`.
            unsafe {
                ptr::copy_nonoverlapping(
                    raw.add(off as usize),
                    &raw mut eh as *mut u8,
                    ev_hdr_sz as usize,
                );
            }
            off += ev_hdr_sz;
            let nfolded = u32::from(eh.nfolded_del) + u32::from(eh.nfolded_upd);
            if (eh.flags & !valid_ev_flags) != 0
                || eh.pad != 0
                || eh.seq >= hdr.next_seq
                || (i > 0 && eh.seq <= prev_seq)
                || eh.nold == 0
                || nfolded > SIFT_LINEAGE_MAX_FOLDED
                || ((eh.flags & SIFT_LINEAGE_F_PURE) != 0
                    && ((eh.flags
                        & (SIFT_LINEAGE_F_FOLDED_DEL
                            | SIFT_LINEAGE_F_FOLDED_DELTA
                            | SIFT_LINEAGE_F_OVERFLOW))
                        != 0
                        || nfolded != 0))
                || (((eh.flags & SIFT_LINEAGE_F_GRANULE_MAP) != 0) != (eh.nmap != 0))
                || (eh.nfolded_del > 0 && (eh.flags & SIFT_LINEAGE_F_FOLDED_DEL) == 0)
                || (eh.nfolded_upd > 0 && (eh.flags & SIFT_LINEAGE_F_FOLDED_DELTA) == 0)
            {
                valid = false;
                break;
            }
            prev_seq = eh.seq;
            let old_bytes = u64::from(eh.nold) * size_of::<CSiftLineagePartRef>() as u64;
            let new_bytes = u64::from(eh.nnew) * size_of::<CSiftLineagePartRef>() as u64;
            let map_bytes = u64::from(eh.nmap) * size_of::<CSiftLineageGranMap>() as u64;
            let fold_bytes = u64::from(nfolded) * size_of::<CSiftLineageFoldedRow>() as u64;
            let need = old_bytes + new_bytes + map_bytes + fold_bytes;
            if need > len - off {
                valid = false;
                break;
            }
            // SAFETY: offsets are bounds-checked above.
            let old_parts = unsafe { raw.add(off as usize) as *mut CSiftLineagePartRef };
            off += old_bytes;
            let new_parts = if eh.nnew > 0 {
                // SAFETY: bounds-checked above.
                unsafe { raw.add(off as usize) as *mut CSiftLineagePartRef }
            } else {
                ptr::null_mut()
            };
            off += new_bytes;
            let gran_map = if eh.nmap > 0 {
                // SAFETY: bounds-checked above.
                unsafe { raw.add(off as usize) as *mut CSiftLineageGranMap }
            } else {
                ptr::null_mut()
            };
            off += map_bytes;
            let folded = if nfolded > 0 {
                // SAFETY: bounds-checked above.
                unsafe { raw.add(off as usize) as *mut CSiftLineageFoldedRow }
            } else {
                ptr::null_mut()
            };
            off += fold_bytes;

            // Validate entries via unaligned reads (`raw` may have arbitrary alignment).
            let check_refs = |ptr: *const CSiftLineagePartRef, cnt: u16| -> bool {
                (0..usize::from(cnt)).all(|j| {
                    // SAFETY: `j < cnt`, within validated event slice.
                    unsafe { ptr::read_unaligned(ptr.add(j)) }.pad == 0
                })
            };
            if !check_refs(old_parts, eh.nold) || !check_refs(new_parts, eh.nnew) {
                valid = false;
                break;
            }
            for j in 0..usize::from(eh.nmap) {
                // SAFETY: `j < eh.nmap`.
                let gm = unsafe { ptr::read_unaligned(gran_map.add(j)) };
                if gm.flags != 0 || gm.ngranules == 0 {
                    valid = false;
                    break;
                }
            }
            if !valid {
                break;
            }
            let (mut seen_del, mut seen_upd) = (0u32, 0u32);
            for j in 0..(nfolded as usize) {
                // SAFETY: `j < nfolded`.
                let fr = unsafe { ptr::read_unaligned(folded.add(j)) };
                if fr.flags == SIFT_LINEAGE_ROW_DEL {
                    seen_del += 1;
                } else if fr.flags == SIFT_LINEAGE_ROW_DELTA {
                    seen_upd += 1;
                } else {
                    valid = false;
                    break;
                }
            }
            if !valid
                || seen_del != u32::from(eh.nfolded_del)
                || seen_upd != u32::from(eh.nfolded_upd)
            {
                valid = false;
                break;
            }
            // SAFETY: `i < nev`.
            unsafe {
                let ev = &mut *events.add(i);
                ev.hdr = eh;
                ev.old_parts = old_parts;
                ev.new_parts = new_parts;
                ev.gran_map = gran_map;
                ev.folded = folded;
            }
        }
        if !valid || off != len {
            // SAFETY: frees allocated events array on failure.
            unsafe { host_pfree(events as *mut c_void) };
            return Ok(());
        }
        // SAFETY: populates parsed log.
        unsafe {
            (*log).hdr = hdr;
            (*log).nevents = u32::from(hdr.nevents);
            (*log).events = events;
            (*log).raw = raw;
            *ok_out = true;
        }
        Ok(())
    })
}

/// Replaces `sift_f2s_lineage_free` (`src/col/f2/scope/lineage.c`).
///
/// # Safety
/// `log` may be null or a valid `SiftLineageLog` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_lineage_free(log: *mut CSiftLineageLog) {
    if log.is_null() {
        return;
    }
    // SAFETY: frees `events` and `raw` if allocated and zeroes `log`.
    unsafe {
        host_pfree((*log).events as *mut c_void);
        host_pfree((*log).raw as *mut c_void);
        ptr::write_bytes(log, 0, 1);
    }
}

/// Replaces `sift_f2s_lineage_read` (`src/col/f2/scope/lineage.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_lineage_read(
    rel: *mut c_void,
    log: *mut CSiftLineageLog,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: reads transform/lineage log inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_lineage_read_run(rel, log, ok_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_lineage_prepare` (`src/col/f2/scope/lineage.c`).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_lineage_prepare(
    rel: *mut c_void,
    part_id: u64,
    inputs: *const u8,
    stride: usize,
    nold: i32,
    outputs: *const c_void,
    nnew: i32,
    pure_granule_order: bool,
    dead_dropped: u64,
    aborted_dropped: u64,
    folded_deltas: bool,
    fold_buf: *const CSiftLineageFoldBuf,
    prep_out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: captures transform draft and prepares batch inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_lineage_prepare_run(
                    rel,
                    part_id,
                    inputs,
                    stride,
                    nold,
                    outputs,
                    nnew,
                    pure_granule_order,
                    dead_dropped,
                    aborted_dropped,
                    folded_deltas,
                    fold_buf,
                    prep_out,
                    eb,
                )
            }
        })
    })
}

/// Replaces `sift_f2s_lineage_attach_run` / `sift_f2s_lineage_attach` (`src/col/f2/scope/lineage.c`).
///
/// # Safety
/// All pointers must be valid (`draft` and `fold_buf` may be null).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_lineage_attach_run(
    rel: *mut c_void,
    part_id: u64,
    draft: *mut c_void,
    inputs: *const u8,
    stride: usize,
    nold: i32,
    outputs: *const c_void,
    nnew: i32,
    pure_granule_order: bool,
    dead_dropped: u64,
    aborted_dropped: u64,
    folded_deltas: bool,
    fold_buf: *const CSiftLineageFoldBuf,
    prep: *mut c_void,
    edit: *mut c_void,
    rel_ext: *mut *mut c_void,
    nrel: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: attaches prepared lineage event to manifest edit inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_lineage_attach_run(
                    rel,
                    part_id,
                    draft,
                    inputs,
                    stride,
                    nold,
                    outputs,
                    nnew,
                    pure_granule_order,
                    dead_dropped,
                    aborted_dropped,
                    folded_deltas,
                    fold_buf,
                    prep,
                    edit,
                    rel_ext,
                    nrel,
                    eb,
                )
            }
        })
    })
}

/// Replaces `sift_f2s_lineage_abort` (`src/col/f2/scope/lineage.c`).
///
/// # Safety
/// `rel` and `err` must be valid (`prep` may be null).
pub(crate) unsafe fn sift_rs_f2b_lineage_abort(
    rel: *mut c_void,
    prep: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if prep.is_null() {
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: aborts prepared transform inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_lineage_abort_run(rel, prep, eb) }
        })
    })
}

/// Replaces `sift_f2s_lineage_has_folded` (`src/col/f2/scope/lineage.c`).
///
/// # Safety
/// `rel`, `retired`, `folded_out`, and `err` must be valid (`rows` may be null).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_lineage_has_folded(
    rel: *mut c_void,
    retired: *const u64,
    nretired: u32,
    deltas_only: bool,
    rows: *mut u64,
    folded_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if nretired == 0 {
            // SAFETY: writes output.
            unsafe { *folded_out = false };
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: scans transform/lineage log for folded events.
            unsafe {
                sift_f2b_hook_lineage_has_folded_run(
                    rel,
                    retired,
                    nretired,
                    deltas_only,
                    rows,
                    folded_out,
                    eb,
                )
            }
        })
    })
}

/// Replaces `sift_f2s_lineage_retired_lossless` (`src/col/f2/scope/lineage.c`).
///
/// # Safety
/// All pointers must be valid (`diff` and `parts` may be null).
pub(crate) unsafe fn sift_rs_f2b_lineage_retired_lossless(
    rel: *mut c_void,
    diff: *const CSiftF2PartDiff,
    parts: *const c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if diff.is_null() {
            // SAFETY: writes output.
            unsafe { *ok_out = false };
            return Ok(());
        }
        // SAFETY: `diff` is non-null.
        let d = unsafe { &*diff };
        if d.nretired == 0 || d.nadded == 0 {
            // SAFETY: writes output.
            unsafe { *ok_out = false };
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: verifies lossless coverage via inline events + lineage log.
            unsafe { sift_f2b_hook_lineage_retired_lossless_run(rel, diff, parts, ok_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_scope_dependents` (`src/col/f2/scope/lineage.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_scope_dependents(
    rel: *mut c_void,
    list_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: collects dependent scope index OIDs.
            unsafe { sift_f2b_hook_scope_dependents_run(rel, list_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_foreach_summary` (`src/col/f2/scope/lineage.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_foreach_summary(
    rel: *mut c_void,
    func: Option<unsafe extern "C" fn(*const c_void, *mut c_void)>,
    arg: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: visits all local and derived scope summaries.
            unsafe { sift_f2b_hook_foreach_summary_run(rel, func, arg, ok_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_commit_lineage_cas` (`src/col/f2/scope/lineage.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_commit_lineage_cas(
    rel: *mut c_void,
    new_ref: *mut CSiftManifestScopeRef,
    old_ref: *const CSiftManifestScopeRef,
    rel_ext: *mut c_void,
    nrel: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: commits lineage CAS edit inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_commit_lineage_cas_run(rel, new_ref, old_ref, rel_ext, nrel, eb)
            }
        })
    })
}

/// Replaces `sift_f2s_lineage_prune` (`src/col/f2/scope/lineage.c`).
///
/// # Safety
/// `rel` and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_lineage_prune(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: prunes unreferenced lineage events inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_f2b_hook_lineage_prune_run(rel, &mut eb) };
        let _ = slice::from_raw_parts::<u8>;
        status_to_err(st, &eb)
    })
}
