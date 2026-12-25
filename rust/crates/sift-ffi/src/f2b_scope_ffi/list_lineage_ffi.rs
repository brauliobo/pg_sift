//! Thin FFI shims bridging `list_meas.c` row folding/exactness,
//! `lineage_handoff.c` V3 run replay, `sibling_preagg.c` map-granule assembly,
//! and `build_fused.c` layout/clustering to `#![forbid(unsafe_code)]`
//! `sift-f2-scope-store`.

use core::ffi::{c_char, c_void};
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::fuse_plan::fuse_clustering_decide;
use sift_f2_scope_store::list_meas::{
    LIST_ENUM_MAX, MEAS_ASIDE, check_list_slab_exact, fold_list_row_range,
};
use sift_f2_scope_store::sibling_preagg_exec::step_preagg_gran_record;

use super::map_cells::CSiftStrCell;
use super::scope_state_ffi::opt_slice;
use crate::ffi_guard;

#[inline]
pub(super) unsafe fn opt_some_slice<'a, T>(p: *const T, n: usize) -> Option<&'a [T]> {
    if p.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `p` spans `n` elements when non-null.
        Some(unsafe { slice::from_raw_parts(p, n) })
    }
}

/* ---- 1. list_meas.c row folding & slab exactness ---- */

/// Per-enum-leaf decoded column view passed from `decode_one_list` in `list_meas.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ListEnumLeafFfi {
    pub phys: i32,
    pub is_code: bool,
    pub pad: [u8; 3],
    pub code: *const u32,
    pub cnull: *const bool,
    pub cells: *const CSiftStrCell,
    pub tags: *const u8,
    pub target_code: [i32; LIST_ENUM_MAX],
}

/// Folds all `nrows` of one list measure inside `decode_one_list` in safe Rust.
///
/// # Safety
/// All non-null input/output slices must be valid for their counts.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_list_fold_granule(
    nrows: u32,
    at: *const u16,
    eoff: *const u32,
    nelem: u32,
    ptags: *const u8,
    vtags: *const u8,
    vnull: *const bool,
    is_float: bool,
    fvals: *const f64,
    ivals: *const i64,
    el: *const ListEnumLeafFfi,
    nel: u32,
    el_of_enum: *const i32,
    enum_vals: *const *const c_char,
    enum_lens: *const u32,
    nenums: u32,
    want_avg: bool,
    want_cnt: bool,
    want_enum: *const bool,
    avg_meas: *mut i64,
    avg_nl: *mut u8,
    cnt_meas: *mut i64,
    cnt_nl: *mut u8,
    enum_meas: *const *mut i64,
    enum_nl: *const *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nr = nrows as usize;
        let ne = nelem as usize;
        let nen = (nenums as usize).min(LIST_ENUM_MAX);
        // SAFETY: borrows all decoded granule arrays and output column slices.
        unsafe {
            let at_sl = if at.is_null() {
                None
            } else {
                Some(slice::from_raw_parts(at, nr))
            };
            let vnull_sl = opt_slice(vnull, ne);
            let vtags_sl = if vtags.is_null() {
                None
            } else {
                Some(slice::from_raw_parts(vtags, ne))
            };
            let fvals_sl = if is_float { opt_slice(fvals, ne) } else { &[] };
            let ivals_sl = if !is_float { opt_slice(ivals, ne) } else { &[] };
            let el_sl = opt_slice(el, nel as usize);
            let el_map = opt_slice(el_of_enum, nen);
            let ev_ptrs = opt_slice(enum_vals, nen);
            let ev_lens = opt_slice(enum_lens, nen);
            let want_en = opt_slice(want_enum, nen);
            let em_ptrs = opt_slice(enum_meas, nen);
            let enl_ptrs = opt_slice(enum_nl, nen);

            for i in 0..nr {
                let row = at_sl.map_or(i, |a| usize::from(a[i]));
                let parent_aside = !ptags.is_null() && *ptags.add(row) != 0;
                let e0 = *eoff.add(row) as usize;
                let e1 = *eoff.add(row + 1) as usize;
                let folded = fold_list_row_range(
                    e0,
                    e1,
                    parent_aside,
                    vnull_sl,
                    vtags_sl,
                    is_float,
                    fvals_sl,
                    ivals_sl,
                    |e| {
                        el_sl.iter().any(|d| {
                            d.phys < 0
                                || (!d.tags.is_null()
                                    && !sift_f2_scope_store::list_meas::path_tag_exact(
                                        *d.tags.add(e),
                                    ))
                        })
                    },
                    nen,
                    |j, e| {
                        let k = el_map[j];
                        if k < 0 {
                            return false;
                        }
                        let d = &el_sl[k as usize];
                        if d.is_code {
                            !*d.cnull.add(e)
                                && d.target_code[j] >= 0
                                && *d.code.add(e) == d.target_code[j] as u32
                        } else {
                            let cell = &*d.cells.add(e);
                            let len_j = ev_lens[j];
                            !cell.isnull
                                && cell.len == len_j
                                && (len_j == 0
                                    || opt_slice(cell.p, len_j as usize)
                                        == opt_slice(ev_ptrs[j].cast::<u8>(), len_j as usize))
                        }
                    },
                );
                if folded.aside {
                    if want_avg {
                        *avg_nl.add(i) = MEAS_ASIDE;
                    }
                    if want_cnt {
                        *cnt_nl.add(i) = MEAS_ASIDE;
                    }
                    for j in 0..nen {
                        if want_en[j] {
                            *enl_ptrs[j].add(i) = MEAS_ASIDE;
                        }
                    }
                } else if folded.cnt > 0 {
                    if want_avg {
                        *avg_meas.add(i) = folded.avg_bits;
                        *avg_nl.add(i) = 0;
                    }
                    if want_cnt {
                        *cnt_meas.add(i) = folded.cnt as i64;
                        *cnt_nl.add(i) = 0;
                    }
                    for j in 0..nen {
                        if want_en[j] {
                            *em_ptrs[j].add(i) = folded.ecnt[j] as i64;
                            *enl_ptrs[j].add(i) = 0;
                        }
                    }
                }
            }
        }
        Ok(())
    })
}

/// Checks slab exactness for one list measure in safe Rust (`list_slab_exact`).
///
/// # Safety
/// All non-null slices must be valid for their counts.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_list_slab_exact(
    nrows: u32,
    estart: *const u32,
    ptags: *const u8,
    vtags: *const u8,
    vnull: *const bool,
    is_float: bool,
    fvals: *const f64,
    row_ok: *const bool,
    enum_tags: *const *const u8,
    nenum_tags: u32,
) -> bool {
    let nr = nrows as usize;
    if nr == 0 || estart.is_null() {
        return true;
    }
    // SAFETY: borrows slab slices for exactness check.
    unsafe {
        let es = slice::from_raw_parts(estart, nr + 1);
        let ne = es[nr] as usize;
        let pt = if ptags.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(ptags, nr))
        };
        let vt = if vtags.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(vtags, ne))
        };
        let vn = opt_slice(vnull, ne);
        let fv = if is_float { opt_slice(fvals, ne) } else { &[] };
        let rok = if row_ok.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(row_ok, nr))
        };
        let et_ptrs = opt_slice(enum_tags, nenum_tags as usize);
        check_list_slab_exact(
            nr,
            es,
            pt,
            vt,
            vn,
            is_float,
            fv,
            |r| rok.is_none_or(|s| s[r]),
            |e| {
                et_ptrs.iter().any(|&p| {
                    !p.is_null() && !sift_f2_scope_store::list_meas::path_tag_exact(*p.add(e))
                })
            },
        )
    }
}

/// Folds a single slab row for `sift_f2s_list_slab` in safe Rust.
///
/// # Safety
/// All non-null slices must cover `e0..e1`; `val_out` and `isnull_out` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_list_slab_row(
    e0: u32,
    e1: u32,
    vnull: *const bool,
    vtags: *const u8,
    is_float: bool,
    fvals: *const f64,
    ivals: *const i64,
    kind: u8, // 0=avg, 1=cnt, 2=enum
    enum_tags: *const u8,
    enum_null: *const bool,
    enum_s: *const *const c_char,
    enum_slen: *const u32,
    target_val: *const c_char,
    target_len: u32,
    val_out: *mut i64,
    isnull_out: *mut u8,
) {
    // SAFETY: borrows element range slices and writes outputs.
    unsafe {
        let end = e1 as usize;
        let vn = opt_slice(vnull, end);
        let vt = opt_some_slice(vtags, end);
        let fv = if is_float { opt_slice(fvals, end) } else { &[] };
        let iv = if !is_float {
            opt_slice(ivals, end)
        } else {
            &[]
        };
        let tgt = opt_slice(target_val.cast::<u8>(), target_len as usize);
        let folded = fold_list_row_range(
            e0 as usize,
            end,
            false,
            vn,
            vt,
            is_float,
            fv,
            iv,
            |e| {
                kind == 2
                    && !enum_tags.is_null()
                    && !sift_f2_scope_store::list_meas::path_tag_exact(*enum_tags.add(e))
            },
            usize::from(kind == 2),
            |_j, e| {
                !*enum_null.add(e)
                    && *enum_slen.add(e) == target_len
                    && (target_len == 0
                        || opt_slice((*enum_s.add(e)).cast::<u8>(), target_len as usize) == tgt)
            },
        );
        if folded.aside {
            *val_out = 0;
            *isnull_out = MEAS_ASIDE;
        } else if folded.cnt == 0 {
            *val_out = 0;
            *isnull_out = 1;
        } else {
            *val_out = match kind {
                0 => folded.avg_bits,
                1 => folded.cnt as i64,
                _ => folded.ecnt[0] as i64,
            };
            *isnull_out = 0;
        }
    }
}

/* ---- 2. lineage_handoff.c V3 pure run replay ---- */

/* ---- 3. sibling_preagg.c validation & map-granule assembly ---- */

/// Validates and steps one derived granule-link record (`collect_part_records`).
///
/// # Safety
/// `take_out` and `bytes_out` must be valid writable pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_preagg_step_gran(
    g: u32,
    phys_hi: u32,
    desc_ngranules: u32,
    rec_granule: u32,
    rec_span: u32,
    rec_nbytes: u64,
    rec_part_ngranules: u32,
    take_out: *mut u32,
    bytes_out: *mut u64,
) -> bool {
    match step_preagg_gran_record(
        g,
        phys_hi,
        desc_ngranules,
        rec_granule,
        rec_span,
        rec_nbytes,
        rec_part_ngranules,
    ) {
        Some((take, bytes)) => {
            // SAFETY: output pointers are valid.
            unsafe {
                *take_out = take;
                *bytes_out = bytes;
            }
            true
        }
        None => false,
    }
}

/* ---- 4. build_fused.c clustering ---- */

/// Evaluates fused-build granule clustering heuristic (`fuse_clustering`).
///
/// # Safety
/// `first_key_cb` must use `SIFT_HOST_TRY`; `flags_out` and `err` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_fuse_clustering(
    want_flags: u32,
    member_leads_key: bool,
    nmembers: u32,
    nkeys: u32,
    total_rows: u64,
    gran_rows: u64,
    first_key_cb: unsafe extern "C" fn(*const c_void, u32, *mut i64, *mut SiftErrBuf) -> SiftStatus,
    cb_arg: *const c_void,
    flags_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let flags = fuse_clustering_decide(
            want_flags,
            member_leads_key,
            nmembers,
            nkeys,
            total_rows,
            gran_rows,
            |i| {
                let mut v = -1i64;
                let mut eb = SiftErrBuf::zeroed();
                // SAFETY: `first_key_cb` wraps PG calls in `SIFT_HOST_TRY`.
                let st = unsafe { first_key_cb(cb_arg, i, &mut v, &mut eb) };
                super::status_to_err(st, &eb)?;
                Ok::<_, sift_host::SiftError>(if v < 0 { None } else { Some(v as u32) })
            },
        )?;
        // SAFETY: `flags_out` is valid.
        unsafe { *flags_out = flags };
        Ok(())
    })
}
