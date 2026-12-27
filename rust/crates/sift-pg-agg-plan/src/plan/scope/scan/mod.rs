//! Rust executor & weight-folding host replacing `src/host_pg/agg_plan_scope_scan.c`.
//!
//! Owns `ScopeScanRt` inside PG's `es_query_cxt` via `sift_rs_own`, ensuring
//! zero memory leaks even on query abort (`ereport(ERROR)`).
#![allow(dead_code)]

#[cfg(feature = "host-pg")]
pub mod exec;

use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::agg::{SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_scope_plan::scan::ScanGroupCell;
use sift_scope_plan::scan::ScanRunVerdict;
use sift_scope_plan::scan::eval_scan_groups;
use sift_scope_plan::scan::member_pairs_count;
use sift_scope_plan::scan::scale_fsum_cols;
use sift_scope_plan::scan::scale_i64_to_i128;
use sift_scope_plan::scan::scan_begin_parallel_cfg;
use sift_scope_plan::scan::scan_run_verdict;
use sift_scope_plan::scan::scan_weight_mode;
use sift_scope_plan::scan::sorted_member_contains;
use sift_scope_plan::scan::source_scan_price;
use sift_scope_plan::scan::use_hash_filter as scan_use_hash_filter;
use sift_scope_plan::scan::weigh_rows_sorted;
use sift_scope_plan::scan::weight_capacity as scan_weight_cap;

use crate::plan::abi::scope::{
    CScopeSpec, CSiftScopeMemberWeight, CSiftScopeWeights, plain_agg_col,
};
use crate::plan::scope::pg_leaf::{
    PG_LOCK_ACCESS_SHARE, PG_LOCK_NO_LOCK, bms_count, bms_is_member, cat, cost_snapshot,
    cstr_to_pg, exec, expr_type_mod_coll, guc_snapshot, lappend, list_len, list_nth, p2u, pg,
    pg_alloc_typed, pg_free, scope_pg_call, u2p,
};
use crate::plan::scope::plan_path::emit::sift_agg_scope_parts_kept;
use sift_pg_agg_abi::acc::CAggAcc;
use sift_pg_agg_abi::acc::{CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::agg::CSiftAggScanStats;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};

use crate::abi::consts::SIFT_AGG_SCALE_DATUM;
use crate::plan::consts::C_COLLATION_OID_WORD as C_COLLATION_OID;
use crate::plan::consts::SCOPE_TOPK_MAX_KEYS;
const SIFT_AGG_FSUM_COUNT_MASK: u64 = (1u64 << 48) - 1;

pub use sift_pg_f2_storage::host::CScopeMemberArrays as CSiftScopeMembers;
const EMPTY_MEMBERS: CSiftScopeMembers = CSiftScopeMembers {
    n: 0,
    member: ptr::null_mut(),
    nkeys: ptr::null_mut(),
};

#[derive(Copy, Clone, Debug)]
pub struct ScopeScanSource {
    spec: *mut CScopeSpec,
    scan_spec: *mut CSiftAggSpec,
    ops: u64,
    rel: u64,
    heap: u64,
    keys: *mut c_void,
    nkeys: c_int,
    table_quals: u64,
    rtkeys: *mut c_void,
    nrt: c_int,
    router: u64,
    members: CSiftScopeMembers,
    parts: f64,
    pairs: i64,
    open: f64,
    body: f64,
    out: f64,
    part_cost: f64,
}

impl Default for ScopeScanSource {
    fn default() -> Self {
        Self {
            spec: ptr::null_mut(),
            scan_spec: ptr::null_mut(),
            ops: 0,
            rel: 0,
            heap: 0,
            keys: ptr::null_mut(),
            nkeys: 0,
            table_quals: 0,
            rtkeys: ptr::null_mut(),
            nrt: 0,
            router: 0,
            members: EMPTY_MEMBERS,
            parts: 0.0,
            pairs: 0,
            open: 0.0,
            body: 0.0,
            out: 0.0,
            part_cost: 0.0,
        }
    }
}

#[derive(Debug)]
pub struct ScopeScanRt {
    sources: Vec<ScopeScanSource>,
    nsources: usize,
    key: u64,
    key_type: u32,
    started: bool,
    serial_why: *const c_char,
    par_workers: i32,
    workers: i32,
    serial_because: *const c_char,
    gcx: u64,
    group: u64,
    groups: *mut u64,
    scope_keys: *mut u64,
    key_at: i64,
    stats: CSiftAggScanStats,
    members: i64,
    nscope_keys: i64,
    join: f64,
    pairs: f64,
    fallback: *const c_char,
}

unsafe extern "C" fn drop_scope_scan_rt(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: allocated by `Box::into_raw` in `scan_begin`.
        drop(unsafe { Box::from_raw(ptr.cast::<ScopeScanRt>()) });
    }
}

#[inline]
fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51afd7ed558ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ceb9fe1a85ec53);
    k ^ (k >> 33)
}

fn scope_cmp(cmp_finfo: u64, a: u64, b: u64) -> Result<i32, SiftError> {
    Ok(cat(4, 0, 8, 0, &[cmp_finfo, C_COLLATION_OID, a, b])?[0] as i32)
}

pub fn weight_entry(
    w: *const CSiftScopeWeights,
    value: u64,
) -> Result<*mut CSiftScopeMemberWeight, SiftError> {
    // SAFETY: `w` is valid readable `CSiftScopeWeights`.
    let wt = unsafe { &*w };
    let hash = if wt.hash.is_null() {
        fmix64(value) as u32
    } else {
        cat(4, 0, 7, 0, &[p2u(wt.hash), C_COLLATION_OID, value])?[0] as u32
    };
    let mut i = hash & wt.mask;
    loop {
        // SAFETY: `i <= wt.mask`, table has at least one empty slot.
        let e = unsafe { &*wt.entries.add(i as usize) };
        if e.count == 0 {
            break;
        }
        let eq = if wt.hash.is_null() {
            e.member == value
        } else {
            scope_cmp(p2u(wt.cmp), e.member, value)? == 0
        };
        if eq {
            break;
        }
        i = (i + 1) & wt.mask;
    }
    Ok(unsafe { wt.entries.add(i as usize) })
}

pub fn weight_lookup_nonbyval(w: *const CSiftScopeWeights, val: u64) -> Result<u32, SiftError> {
    let e = weight_entry(w, val)?;
    Ok(unsafe { (*e).count })
}

/// Rust-internal helper `sift_agg_scope_weight_str` (called from `f2e_f2agg_ffi/preagg_scope.rs`).
///
/// # Safety
/// `w` and `s` must be valid pointers.
pub unsafe fn sift_agg_scope_weight_str(
    w: *const CSiftScopeWeights,
    s: *const c_char,
    len: c_int,
) -> u32 {
    unsafe {
        scope_pg_call(0, || {
            let td = cat(4, p2u(s), 2, 0, &[len as u64])?[0];
            let cnt = (*weight_entry(w, td)?).count;
            pg_free(td)?;
            Ok(cnt)
        })
    }
}

fn vec_valid_at(v: &CSiftVec, row: u16) -> bool {
    if v.all_valid {
        return true;
    }
    let idx = (row >> 6) as usize;
    // SAFETY: `v.valid` covers all rows when `!all_valid`.
    unsafe { ((*v.valid.add(idx) >> (row & 63)) & 1) != 0 }
}

fn vec_int_at(v: &CSiftVec, row: u16) -> i64 {
    // SAFETY: `v.data` matches `v.r#type`.
    unsafe {
        match v.r#type {
            SVEC_I64 => *v.data.cast::<i64>().add(row as usize),
            SVEC_I32 => i64::from(*v.data.cast::<i32>().add(row as usize)),
            _ => i64::from(*v.data.cast::<i16>().add(row as usize)),
        }
    }
}

fn row_weight(
    w: *const CSiftScopeWeights,
    member: *const CSiftVec,
    row: u16,
) -> Result<u32, SiftError> {
    // SAFETY: `w` and `member` are valid readable pointers.
    let (wt, mv) = unsafe { (&*w, &*member) };
    if !wt.sorted.is_null() {
        if !vec_valid_at(mv, row) {
            return Ok(0);
        }
        let s = unsafe { crate::guard::opt_slice(wt.sorted, wt.nsorted as usize) };
        return Ok(u32::from(sorted_member_contains(s, vec_int_at(mv, row))));
    }
    let dr = exec(
        4,
        p2u(member),
        u64::from(row),
        1,
        &[u64::from(wt.col.typid), 0, 8],
    )?;
    if dr[1] != 0 {
        return Ok(0);
    }
    let cnt = unsafe { (*weight_entry(w, dr[0])?).count };
    if !wt.byval && mv.r#type != SVEC_DATUM {
        pg_free(dr[0])?;
    }
    Ok(cnt)
}

pub fn scan_weigh_rows(
    w: *const CSiftScopeWeights,
    member: *const CSiftVec,
    bs: *const CSiftBatchSel,
    weight: *mut u32,
    active: *mut CSiftBatchSel,
) -> Result<u32, SiftError> {
    // SAFETY: all pointers are valid per caller contract.
    let (wt, mv, bsel) = unsafe { (&*w, &*member, &*bs) };
    unsafe {
        *active = MaybeUninit::zeroed().assume_init();
        (*active).n_raw = bsel.n_raw;
    }
    let n_raw = bsel.n_raw as usize;
    let w_sl = unsafe { crate::guard::opt_slice_mut(weight, n_raw) };
    let a_mask = unsafe { &mut (*active).mask };
    if !wt.sorted.is_null() && (mv.r#type == SVEC_I64 || mv.r#type == SVEC_I32) {
        let sorted = unsafe { crate::guard::opt_slice(wt.sorted, wt.nsorted as usize) };
        let mv_valid = if mv.all_valid {
            &[]
        } else {
            unsafe { crate::guard::opt_slice(mv.valid, (n_raw + 63) / 64) }
        };
        let (na, mx) = if mv.r#type == SVEC_I64 {
            let vals = unsafe { crate::guard::opt_slice(mv.data.cast::<i64>(), n_raw) };
            weigh_rows_sorted(
                sorted,
                bsel.n_raw,
                &bsel.mask,
                mv.all_valid,
                mv_valid,
                vals,
                &[],
                w_sl,
                a_mask,
            )
        } else {
            let vals = unsafe { crate::guard::opt_slice(mv.data.cast::<i32>(), n_raw) };
            weigh_rows_sorted(
                sorted,
                bsel.n_raw,
                &bsel.mask,
                mv.all_valid,
                mv_valid,
                &[],
                vals,
                w_sl,
                a_mask,
            )
        };
        unsafe { (*active).n_active = na };
        return Ok(mx);
    }
    let mut max_w = 0u32;
    let mut n_act = 0u16;
    for row in 0..bsel.n_raw {
        if ((bsel.mask[(row >> 6) as usize] >> (row & 63)) & 1) != 0 {
            let rw = row_weight(w, member, row)?;
            w_sl[row as usize] = rw;
            if rw != 0 {
                a_mask[(row >> 6) as usize] |= 1u64 << (row & 63);
                n_act += 1;
                max_w = max_w.max(rw);
            }
        }
    }
    unsafe { (*active).n_active = n_act };
    Ok(max_w)
}

fn scale_agg_cell(
    a: *const CSiftAggCall,
    acc: *mut CAggAcc,
    v: *const CSiftVec,
    r: u16,
    extra: u32,
) -> Result<(), SiftError> {
    // SAFETY: `a`, `acc`, `v` are valid pointers.
    let (ac, acc_r, vec_r) = unsafe { (&*a, &mut *acc, &*v) };
    let fl = exec(4, p2u(a), p2u(acc), 1, &[p2u(v), u64::from(r), 0])?[0];
    let takes_nan = (fl & 1) != 0;
    let sum_wide = (fl & 2) != 0;
    let nan_row = (fl & 4) != 0;
    let valid = (fl & 8) != 0;
    if ac.kind == 0 || (valid && ac.kind == 1) {
        acc_r.n = i64::from(extra);
        return Ok(());
    }
    if !valid {
        if takes_nan && nan_row {
            if sum_wide {
                let _ = exec(4, p2u(a), p2u(acc), 1, &[p2u(v), u64::from(r), 1])?;
            } else {
                acc_r.aux = i64::from(extra);
            }
        }
        return Ok(());
    }
    if vec_r.r#type == SVEC_F64 {
        let mut cols = [0i64; 3];
        let fr = exec(
            4,
            p2u(a),
            p2u(acc),
            1,
            &[p2u(v), u64::from(r), 2, p2u(cols.as_mut_ptr())],
        )?;
        if (fr[1] as i64) >= 0 {
            scale_fsum_cols(&mut cols, extra);
            let _ = exec(
                4,
                p2u(a),
                p2u(acc),
                1,
                &[p2u(v), u64::from(r), 3, p2u(cols.as_ptr())],
            )?;
        }
        acc_r.n = (((acc_r.n as u64) & !SIFT_AGG_FSUM_COUNT_MASK) | u64::from(extra)) as i64;
    } else if sum_wide {
        let mut step: CAggAcc = unsafe { MaybeUninit::zeroed().assume_init() };
        step.n = 1;
        let _ = exec(4, p2u(a), p2u(&mut step), 1, &[p2u(v), u64::from(r), 4])?;
        let mut m = extra;
        while m != 0 {
            if (m & 1) != 0 {
                let _ = exec(
                    4,
                    p2u(a),
                    p2u(acc),
                    1,
                    &[p2u(v), u64::from(r), 5, p2u(&step)],
                )?;
            }
            if m > 1 {
                let dbl = step;
                let _ = exec(
                    4,
                    p2u(a),
                    p2u(&mut step),
                    1,
                    &[p2u(v), u64::from(r), 5, p2u(&dbl)],
                )?;
            }
            m >>= 1;
        }
    } else {
        let val = exec(4, p2u(a), p2u(acc), 1, &[p2u(v), u64::from(r), 7])?[0] as i64;
        let (lo, hi) = scale_i64_to_i128(val, extra);
        let _ = exec(
            4,
            p2u(a),
            p2u(acc),
            1,
            &[p2u(v), u64::from(r), 6, lo, hi as u64],
        )?;
        acc_r.n = i64::from(extra);
    }
    Ok(())
}

pub fn scan_fold_scaled(
    group: *mut c_void,
    extra_bs: *const CSiftBatchSel,
    last_row: u16,
    weight: *const u32,
    keys: *const *mut CSiftVec,
    args: *const *mut CSiftVec,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let sp_ptr = exec(4, p2u(group), 4, 0, &[])?[0];
        let spec = &*u2p::<CSiftAggSpec>(sp_ptr);
        let naggs = spec.naggs.max(0) as usize;
        let exact_fl = (guc_snapshot()?.0 & 16) != 0;
        let total_cells = (usize::from(last_row) + 1) * naggs;
        let mut cells: Vec<CAggAcc> = vec![MaybeUninit::zeroed().assume_init(); total_cells.max(1)];
        let ebs = &*extra_bs;
        let nblocks = (usize::from(ebs.n_raw) + 63) / 64;
        for block in 0..nblocks {
            let mut rem = ebs.mask[block];
            while rem != 0 {
                let r = (block * 64 + rem.trailing_zeros() as usize) as u16;
                rem &= rem - 1;
                let row_base = usize::from(r) * naggs;
                let w_extra = (*weight.add(usize::from(r))) - 1;
                for j in 0..naggs {
                    let agg_ptr = spec.agg.add(j);
                    let agg = &*agg_ptr;
                    let is_f64 = pg(6, u64::from(agg.arg.typid), 0, 60)?[0] == 3;
                    if scan_weight_mode(agg.kind, is_f64, exact_fl) as u8 == 1 {
                        let arg_v = *args.add(j);
                        scale_agg_cell(agg_ptr, &mut cells[row_base + j], arg_v, r, w_extra)?;
                    }
                }
            }
        }
        let _ = exec(
            4,
            p2u(group),
            6,
            0,
            &[p2u(extra_bs), p2u(keys), p2u(args), p2u(cells.as_ptr())],
        )?;
        Ok(())
    }
}
