//! Thin FFI boundary for `src/agg/par/win_pg.c` backed by `#![forbid(unsafe_code)]`
//! `sift_agg_exec::par::win_slots::ParWinSlotRing`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::par::win_slots::{ParWinSlotRing, par_win_wanted};

use crate::agg::exec::common::opt_slice;

/// C-ABI mirror of `SiftParWinItem` (`src/agg/par/winpart.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CParWinItem {
    pub n: u32,
    pub nparts: u32,
    pub pstart: *const u32,
    pub tag: *const u64,
    pub ord: *const *const i64,
    pub ord_null: *const *const u8,
    pub arg: *const *const i64,
    pub arg_null: *const *const u8,
    pub perm: *mut u32,
    pub tmp: *mut u32,
    pub peer: *mut u8,
    pub otag: *mut u64,
    pub res: *mut c_void,
    pub res_nulls: *mut bool,
}

/// Checks whether a window plan qualifies for parallel thread-pool execution (`sift_agg_par_win_wanted`).
///
/// # Safety
/// Pointer arrays must cover their declared counts when count > 0.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_par_win_wanted(
    has_winx: bool,
    partsort: bool,
    mode: u32,
    topk_active: bool,
    needs_frame_buf: bool,
    pool_threads: c_int,
    n_part: c_int,
    part_types: *const u32,
    n_ord: c_int,
    ord_types: *const u32,
    nfuncs: c_int,
    func_ok: *const bool,
    func_range_frame: *const bool,
) -> bool {
    // SAFETY: caller guarantees array slices cover their declared counts.
    unsafe {
        par_win_wanted(
            has_winx,
            partsort,
            mode,
            topk_active,
            needs_frame_buf,
            pool_threads,
            opt_slice(part_types, n_part.max(0) as usize),
            opt_slice(ord_types, n_ord.max(0) as usize),
            opt_slice(func_ok, nfuncs.max(0) as usize),
            opt_slice(func_range_frame, nfuncs.max(0) as usize),
        )
    }
}

/// Wrapper storing `ParWinSlotRing` plus per-slot pointer tables for C `SiftParWinItem`.
#[derive(Debug)]
struct RsParWinRing {
    ring: ParWinSlotRing,
    ord_ptrs: Vec<Vec<*const i64>>,
    ord_null_ptrs: Vec<Vec<*const u8>>,
    arg_ptrs: Vec<Vec<*const i64>>,
    arg_null_ptrs: Vec<Vec<*const u8>>,
}

/// Creates a Rust-owned `RsParWinRing` handle.
///
/// # Safety
/// `has_arg` must cover `nfuncs` entries when `nfuncs > 0`.
pub(crate) unsafe fn sift_rs_par_win_ring_new(
    nslots: u32,
    n_part: c_int,
    n_ord: c_int,
    nfuncs: c_int,
    has_arg: *const bool,
) -> *mut c_void {
    let ns = nslots as usize;
    let np = n_part.max(0) as usize;
    let no = n_ord.max(0) as usize;
    let nf = nfuncs.max(0) as usize;
    let ha = if nf == 0 || has_arg.is_null() {
        Vec::new()
    } else {
        // SAFETY: `has_arg` covers `nf` elements.
        unsafe { slice::from_raw_parts(has_arg, nf).to_vec() }
    };
    let ring = ParWinSlotRing::new(ns, np, no, ha);
    let state = Box::new(RsParWinRing {
        ring,
        ord_ptrs: (0..ns).map(|_| vec![ptr::null(); no]).collect(),
        ord_null_ptrs: (0..ns).map(|_| vec![ptr::null(); no]).collect(),
        arg_ptrs: (0..ns).map(|_| vec![ptr::null(); nf]).collect(),
        arg_null_ptrs: (0..ns).map(|_| vec![ptr::null(); nf]).collect(),
    });
    Box::into_raw(state).cast()
}

/// Drops a `RsParWinRing` handle.
///
/// # Safety
/// `p` must be null or returned by `sift_rs_par_win_ring_new`.
pub(crate) unsafe extern "C" fn sift_rs_par_win_ring_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created via `Box::into_raw`.
        drop(unsafe { Box::from_raw(p.cast::<RsParWinRing>()) });
    }
}

/// Clears slot `slot_idx` for a fresh fill cycle.
///
/// # Safety
/// `p` must be a valid `RsParWinRing` handle.
pub(crate) unsafe fn sift_rs_par_win_slot_clear(p: *mut c_void, slot_idx: u32) {
    // SAFETY: `p` is valid and `slot_idx < nslots`.
    let st = unsafe { &mut *p.cast::<RsParWinRing>() };
    st.ring.slots[slot_idx as usize].clear_for_fill();
}

/// Shrinks slot `slot_idx` if it grew past `2 * target`.
///
/// # Safety
/// `p` must be a valid `RsParWinRing` handle.
pub(crate) unsafe fn sift_rs_par_win_slot_shrink(p: *mut c_void, slot_idx: u32, target: u32) {
    // SAFETY: `p` is valid and `slot_idx < nslots`.
    let st = unsafe { &mut *p.cast::<RsParWinRing>() };
    st.ring.slots[slot_idx as usize].shrink_if_oversized(target as usize);
}

/// Checks if `(part_vals, part_nulls)` begins a new partition.
///
/// # Safety
/// `p`, `part_vals[..n_part]`, and `part_nulls[..n_part]` must be valid.
pub(crate) unsafe fn sift_rs_par_win_starts_part(
    p: *const c_void,
    part_vals: *const i64,
    part_nulls: *const u8,
) -> bool {
    // SAFETY: `p` and slices are valid.
    let (st, pv, pn) = unsafe {
        let st = &*p.cast::<RsParWinRing>();
        (
            st,
            slice::from_raw_parts(part_vals, st.ring.n_part),
            slice::from_raw_parts(part_nulls, st.ring.n_part),
        )
    };
    st.ring.starts_partition(pv, pn)
}

/// Records the start of a new partition on `slot_idx` and updates `prev`.
///
/// # Safety
/// `p`, `part_vals[..n_part]`, and `part_nulls[..n_part]` must be valid.
pub(crate) unsafe fn sift_rs_par_win_start_part(
    p: *mut c_void,
    slot_idx: u32,
    part_vals: *const i64,
    part_nulls: *const u8,
) {
    // SAFETY: `p` and slices are valid.
    let (st, pv, pn) = unsafe {
        let st = &mut *p.cast::<RsParWinRing>();
        let np = st.ring.n_part;
        (
            st,
            slice::from_raw_parts(part_vals, np),
            slice::from_raw_parts(part_nulls, np),
        )
    };
    st.ring.slots[slot_idx as usize].start_partition();
    st.ring.set_partition_key(pv, pn);
}

/// Pushes one row into `slot_idx` and returns `true` when `part_bytes > max_part_bytes` (must spill).
///
/// # Safety
/// All arrays must cover `n_ord` / `nfuncs`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_par_win_push_row(
    p: *mut c_void,
    slot_idx: u32,
    tag: u64,
    ord_vals: *const i64,
    ord_nulls: *const u8,
    arg_vals: *const i64,
    arg_nulls: *const u8,
    row_bytes_step: u64,
    max_part_bytes: u64,
) -> bool {
    // SAFETY: `p` and input slices cover `n_ord` / `nfuncs`.
    let (st, ov, on, av, an) = unsafe {
        let st = &mut *p.cast::<RsParWinRing>();
        let no = st.ring.n_ord;
        let nf = st.ring.nfuncs;
        (
            st,
            if no == 0 {
                &[]
            } else {
                slice::from_raw_parts(ord_vals, no)
            },
            if no == 0 {
                &[]
            } else {
                slice::from_raw_parts(ord_nulls, no)
            },
            if nf == 0 {
                &[]
            } else {
                slice::from_raw_parts(arg_vals, nf)
            },
            if nf == 0 {
                &[]
            } else {
                slice::from_raw_parts(arg_nulls, nf)
            },
        )
    };
    st.ring.slots[slot_idx as usize].push_row(tag, ov, on, av, an, &st.ring.has_arg);
    st.ring.rows_in += 1;
    st.ring.part_bytes += row_bytes_step;
    st.ring.part_bytes > max_part_bytes
}

type SpillRowCb = unsafe extern "C" fn(
    *mut c_void,
    u64,
    *const i64,
    *const u8,
    *const i64,
    *const u8,
    *mut SiftErrBuf,
) -> SiftStatus;

/// Spills the trailing oversized partition of `slot_idx` via `SIFT_HOST_TRY`-wrapped `cb`
/// and truncates it from the slot.
///
/// # Safety
/// `p` and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_par_win_spill_trailing(
    p: *mut c_void,
    slot_idx: u32,
    cb_ctx: *mut c_void,
    cb: SpillRowCb,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is a valid `RsParWinRing` handle.
    let st = unsafe { &mut *p.cast::<RsParWinRing>() };
    let no = st.ring.n_ord;
    let nf = st.ring.nfuncs;
    let slot = &mut st.ring.slots[slot_idx as usize];
    let from = slot.pstart[slot.nparts - 1] as usize;
    let end = slot.n;
    let mut ov = [0i64; 64];
    let mut on = [0u8; 64];
    let mut av = [0i64; 64];
    let mut an = [0u8; 64];
    for j in from..end {
        for k in 0..no {
            ov[k] = slot.ord[k][j];
            on[k] = slot.ord_null[k][j];
        }
        for f in 0..nf {
            if st.ring.has_arg[f] {
                av[f] = slot.arg[f][j];
                an[f] = slot.arg_null[f][j];
            }
        }
        // SAFETY: invokes `SIFT_HOST_TRY`-wrapped C `sift_par_win_spill_put` trampoline.
        let r = unsafe {
            cb(
                cb_ctx,
                slot.tag[j],
                ov.as_ptr(),
                on.as_ptr(),
                av.as_ptr(),
                an.as_ptr(),
                err,
            )
        };
        if !r.is_ok() {
            return r;
        }
    }
    let _ = slot.truncate_trailing_partition();
    SiftStatus::Ok
}

/// Seals `slot_idx`, populates `item_out` pointers, and returns `slot.n`.
///
/// # Safety
/// `p` and `item_out` must be valid pointers.
pub(crate) unsafe fn sift_rs_par_win_seal_slot(
    p: *mut c_void,
    slot_idx: u32,
    item_out: *mut CParWinItem,
) -> u32 {
    // SAFETY: `p` and `item_out` are valid.
    let st = unsafe { &mut *p.cast::<RsParWinRing>() };
    let idx = slot_idx as usize;
    let nf = st.ring.nfuncs;
    let no = st.ring.n_ord;
    let slot = &mut st.ring.slots[idx];
    slot.seal(nf);
    for k in 0..no {
        st.ord_ptrs[idx][k] = slot.ord[k].as_ptr();
        st.ord_null_ptrs[idx][k] = slot.ord_null[k].as_ptr();
    }
    for f in 0..nf {
        if st.ring.has_arg[f] {
            st.arg_ptrs[idx][f] = slot.arg[f].as_ptr();
            st.arg_null_ptrs[idx][f] = slot.arg_null[f].as_ptr();
        } else {
            st.arg_ptrs[idx][f] = ptr::null();
            st.arg_null_ptrs[idx][f] = ptr::null();
        }
    }
    // SAFETY: `item_out` is writable.
    unsafe {
        *item_out = CParWinItem {
            n: slot.n as u32,
            nparts: slot.nparts as u32,
            pstart: slot.pstart.as_ptr(),
            tag: slot.tag.as_ptr(),
            ord: st.ord_ptrs[idx].as_ptr(),
            ord_null: st.ord_null_ptrs[idx].as_ptr(),
            arg: st.arg_ptrs[idx].as_ptr(),
            arg_null: st.arg_null_ptrs[idx].as_ptr(),
            perm: slot.perm.as_mut_ptr(),
            tmp: slot.tmp.as_mut_ptr(),
            peer: slot.peer.as_mut_ptr(),
            otag: slot.otag.as_mut_ptr(),
            res: slot.res_raw.as_mut_ptr().cast(),
            res_nulls: slot.res_nulls.as_mut_ptr(),
        };
    }
    slot.n as u32
}

/// Returns current buffered row count in `slot_idx`.
///
/// # Safety
/// `p` must be a valid `RsParWinRing` handle.
pub(crate) unsafe fn sift_rs_par_win_slot_n(p: *const c_void, slot_idx: u32) -> u32 {
    // SAFETY: `p` is valid.
    let state = unsafe { &*p.cast::<RsParWinRing>() };
    state.ring.slots[slot_idx as usize].n as u32
}
