use sift_pg_base::zero::FromZeros;
#[cfg(feature = "host-pg")]
pub mod exec;
use crate::abi::consts::SIFT_AGG_SCALE_DATUM;
use crate::guard;
use crate::plan::abi::scope::{
    CScopeSpec, CSiftScopeMemberWeight, CSiftScopeWeights, plain_agg_col,
};
use crate::plan::consts::{C_COLLATION_OID_WORD as C_COLLATION_OID, SCOPE_TOPK_MAX_KEYS};
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{
    PG_LOCK_NO_LOCK, bms_count, bms_is_member, cost_snapshot, cstr_to_pg, expr_type_mod_coll,
    guc_snapshot, lappend, list_len, list_nth, pg_alloc_typed, pg_free, scope_pg_call, u2p,
};
use crate::plan::scope::plan_path::emit::sift_agg_scope_parts_kept;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CAggAcc;
use sift_pg_agg_abi::acc::{CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::agg::CSiftAggScanStats;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
use sift_scope_plan::scan::{
    ScanGroupCell, ScanRunVerdict, eval_scan_groups, member_pairs_count, scale_fsum_cols,
    scale_i64_to_i128, scan_begin_parallel_cfg, scan_run_verdict, scan_weight_mode,
    sorted_member_contains, source_scan_price, use_hash_filter as scan_use_hash_filter,
    weigh_rows_sorted, weight_capacity as scan_weight_cap,
};
const SIFT_AGG_FSUM_COUNT_MASK: u64 = (1u64 << 48) - 1;
pub use sift_pg_base::abi::agg_types::CScopeMemberArrays as CSiftScopeMembers;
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
    keys: *mut sift_abi::handles::ScanKeyData,
    nkeys: c_int,
    table_quals: u64,
    rtkeys: *mut sift_abi::handles::IndexRuntimeKeyInfo,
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
    Ok(tail::compare_values(cmp_finfo, C_COLLATION_OID, a, b)? as i32)
}
pub fn weight_entry(
    w: *const CSiftScopeWeights,
    value: u64,
) -> Result<*mut CSiftScopeMemberWeight, SiftError> {
    unsafe {
        let wt = &*w;
        let hash = if wt.hash.is_null() {
            fmix64(value) as u32
        } else {
            tail::hash_value(wt.hash.cast(), value)? as u32
        };
        let mut i = hash & wt.mask;
        loop {
            let e = &*wt.entries.add(i as usize);
            if e.count == 0 {
                break;
            }
            let eq = if wt.hash.is_null() {
                e.member == value
            } else {
                scope_cmp((wt.cmp) as usize as u64, e.member, value)? == 0
            };
            if eq {
                break;
            }
            i = (i + 1) & wt.mask;
        }
        Ok(wt.entries.add(i as usize))
    }
}
pub fn weight_lookup_nonbyval(w: *const CSiftScopeWeights, val: u64) -> Result<u32, SiftError> {
    let e = weight_entry(w, val)?;
    Ok(unsafe { (*e).count })
}
pub unsafe fn sift_agg_scope_weight_str(
    w: *const CSiftScopeWeights,
    s: *const c_char,
    len: c_int,
) -> u32 {
    unsafe {
        scope_pg_call(0, || {
            let td = tail::text_with_len(s.cast_mut().cast(), len as u64)?;
            let cnt = (*weight_entry(w, (td) as usize as u64)?).count;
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
    unsafe { ((*v.valid.add(idx) >> (row & 63)) & 1) != 0 }
}
fn vec_int_at(v: &CSiftVec, row: u16) -> i64 {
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
    unsafe {
        let (wt, mv) = (&*w, &*member);
        if !wt.sorted.is_null() {
            if !vec_valid_at(mv, row) {
                return Ok(0);
            }
            let s = guard::opt_slice(wt.sorted, wt.nsorted as usize);
            return Ok(u32::from(sorted_member_contains(s, vec_int_at(mv, row))));
        }
        let dr = crate::plan::scope::pg::exec::host_operation(
            crate::plan::scope::pg::exec::HostOperation::Fold,
            member.cast_mut().cast(),
            u64::from(row),
            [u64::from(wt.col.typid), 0, 8],
        )?;
        if dr[1] != 0 {
            return Ok(0);
        }
        let cnt = (*weight_entry(w, dr[0])?).count;
        if !wt.byval && mv.r#type != SVEC_DATUM {
            pg_free(dr[0] as usize as *mut sift_abi::PgNode)?;
        }
        Ok(cnt)
    }
}
pub fn scan_weigh_rows(
    w: *const CSiftScopeWeights,
    member: *const CSiftVec,
    bs: *const CSiftBatchSel,
    weight: *mut u32,
    active: *mut CSiftBatchSel,
) -> Result<u32, SiftError> {
    unsafe {
        let (wt, mv, bsel) = (&*w, &*member, &*bs);
        *active = FromZeros::new_zeroed();
        (*active).n_raw = bsel.n_raw;
        let n_raw = bsel.n_raw as usize;
        let w_sl = guard::opt_slice_mut(weight, n_raw);
        let a_mask = &mut (*active).mask;
        if !wt.sorted.is_null() && (mv.r#type == SVEC_I64 || mv.r#type == SVEC_I32) {
            let sorted = guard::opt_slice(wt.sorted, wt.nsorted as usize);
            let mv_valid = if mv.all_valid {
                &[]
            } else {
                guard::opt_slice(mv.valid, (n_raw + 63) / 64)
            };
            let (na, mx) = if mv.r#type == SVEC_I64 {
                let vals = guard::opt_slice(mv.data.cast::<i64>(), n_raw);
                weigh_rows_sorted(sift_scope_plan::scan::WeighRowsSortedArgs {
                    sorted,
                    n_raw: bsel.n_raw,
                    bs_mask: &bsel.mask,
                    all_valid: mv.all_valid,
                    member_valid: mv_valid,
                    member_vals_i64: vals,
                    member_vals_i32: &[],
                    weight: w_sl,
                    active_mask: a_mask,
                })
            } else {
                let vals = guard::opt_slice(mv.data.cast::<i32>(), n_raw);
                weigh_rows_sorted(sift_scope_plan::scan::WeighRowsSortedArgs {
                    sorted,
                    n_raw: bsel.n_raw,
                    bs_mask: &bsel.mask,
                    all_valid: mv.all_valid,
                    member_valid: mv_valid,
                    member_vals_i64: &[],
                    member_vals_i32: vals,
                    weight: w_sl,
                    active_mask: a_mask,
                })
            };
            (*active).n_active = na;
            return Ok(mx);
        }
        let (mut max_w, mut n_act) = (0u32, 0u16);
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
        (*active).n_active = n_act;
        Ok(max_w)
    }
}
fn scale_agg_cell(
    a: *const CSiftAggCall,
    acc: *mut CAggAcc,
    v: *const CSiftVec,
    r: u16,
    extra: u32,
) -> Result<(), SiftError> {
    unsafe {
        let (ac, acc_r, vec_r) = (&*a, &mut *acc, &*v);
        let fl = crate::plan::scope::pg::exec::host_operation(
            crate::plan::scope::pg::exec::HostOperation::Fold,
            a.cast_mut().cast(),
            (acc.cast::<c_void>()) as usize as u64,
            [
                (v.cast_mut().cast::<c_void>()) as usize as u64,
                u64::from(r),
            ],
        )?[0];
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
                    let _ = crate::plan::scope::pg::exec::host_operation(
                        crate::plan::scope::pg::exec::HostOperation::Fold,
                        a.cast_mut().cast(),
                        (acc.cast::<c_void>()) as usize as u64,
                        [
                            (v.cast_mut().cast::<c_void>()) as usize as u64,
                            u64::from(r),
                            1,
                        ],
                    )?;
                } else {
                    acc_r.aux = i64::from(extra);
                }
            }
            return Ok(());
        }
        if vec_r.r#type == SVEC_F64 {
            let mut cols = [0i64; 3];
            let fr = crate::plan::scope::pg::exec::host_operation(
                crate::plan::scope::pg::exec::HostOperation::Fold,
                a.cast_mut().cast(),
                (acc.cast::<c_void>()) as usize as u64,
                [
                    (v.cast_mut().cast::<c_void>()) as usize as u64,
                    u64::from(r),
                    2,
                    (cols.as_mut_ptr().cast::<c_void>()) as usize as u64,
                ],
            )?;
            if (fr[1] as i64) >= 0 {
                scale_fsum_cols(&mut cols, extra);
                let _ = crate::plan::scope::pg::exec::host_operation(
                    crate::plan::scope::pg::exec::HostOperation::Fold,
                    a.cast_mut().cast(),
                    (acc.cast::<c_void>()) as usize as u64,
                    [
                        (v.cast_mut().cast::<c_void>()) as usize as u64,
                        u64::from(r),
                        3,
                        (cols.as_ptr().cast_mut().cast::<c_void>()) as usize as u64,
                    ],
                )?;
            }
            acc_r.n = (((acc_r.n as u64) & !SIFT_AGG_FSUM_COUNT_MASK) | u64::from(extra)) as i64;
        } else if sum_wide {
            let mut step = CAggAcc::default();
            step.n = 1;
            let _ = crate::plan::scope::pg::exec::host_operation(
                crate::plan::scope::pg::exec::HostOperation::Fold,
                a.cast_mut().cast(),
                ((&raw mut step).cast::<c_void>()) as usize as u64,
                [
                    (v.cast_mut().cast::<c_void>()) as usize as u64,
                    u64::from(r),
                    4,
                ],
            )?;
            let fold = |into: *mut sift_abi::PgNode, from: *const sift_abi::PgNode| {
                let operands = [v as usize as u64, u64::from(r), 5, from as usize as u64];
                let kind = crate::plan::scope::pg::exec::HostOperation::Fold;
                crate::plan::scope::pg::exec::host_operation(
                    kind,
                    a.cast_mut().cast(),
                    into as usize as u64,
                    operands,
                )
            };
            let mut m = extra;
            while m != 0 {
                if (m & 1) != 0 {
                    fold(acc.cast(), (&raw const step).cast())?;
                }
                if m > 1 {
                    let dbl = step;
                    fold((&raw mut step).cast(), (&raw const dbl).cast())?;
                }
                m >>= 1;
            }
        } else {
            let val = crate::plan::scope::pg::exec::host_operation(
                crate::plan::scope::pg::exec::HostOperation::Fold,
                a.cast_mut().cast(),
                (acc.cast::<c_void>()) as usize as u64,
                [
                    (v.cast_mut().cast::<c_void>()) as usize as u64,
                    u64::from(r),
                    7,
                ],
            )?[0] as i64;
            let (lo, hi) = scale_i64_to_i128(val, extra);
            let _ = crate::plan::scope::pg::exec::host_operation(
                crate::plan::scope::pg::exec::HostOperation::Fold,
                a.cast_mut().cast(),
                (acc.cast::<c_void>()) as usize as u64,
                [
                    (v.cast_mut().cast::<c_void>()) as usize as u64,
                    u64::from(r),
                    6,
                    lo,
                    hi as u64,
                ],
            )?;
            acc_r.n = i64::from(extra);
        }
        Ok(())
    }
}
pub fn scan_fold_scaled(
    group: *mut sift_abi::PgNode,
    extra_bs: *const CSiftBatchSel,
    last_row: u16,
    weight: *const u32,
    keys: *const *mut CSiftVec,
    args: *const *mut CSiftVec,
) -> Result<(), SiftError> {
    unsafe {
        let sp_ptr = crate::plan::scope::pg::exec::host_operation(
            crate::plan::scope::pg::exec::HostOperation::Group,
            group,
            4,
            [],
        )?[0] as usize as *mut sift_abi::PgNode;
        let spec = &*sp_ptr.cast::<CSiftAggSpec>();
        let naggs = spec.naggs.max(0) as usize;
        let exact_fl = (guc_snapshot()?.0 & 16) != 0;
        let total_cells = (usize::from(last_row) + 1) * naggs;
        let mut cells: Vec<CAggAcc> = vec![FromZeros::new_zeroed(); total_cells.max(1)];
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
                    let is_f64 = nodes::type_class(u64::from(agg.arg.typid))?[0] == 3;
                    if scan_weight_mode(agg.kind, is_f64, exact_fl) as u8 == 1 {
                        let arg_v = *args.add(j);
                        scale_agg_cell(agg_ptr, &mut cells[row_base + j], arg_v, r, w_extra)?;
                    }
                }
            }
        }
        let _ = crate::plan::scope::pg::exec::host_operation(
            crate::plan::scope::pg::exec::HostOperation::Group,
            group,
            6,
            [
                (extra_bs.cast_mut().cast::<c_void>()) as usize as u64,
                (keys.cast_mut().cast::<c_void>()) as usize as u64,
                (args.cast_mut().cast::<c_void>()) as usize as u64,
                (cells.as_ptr().cast_mut().cast::<c_void>()) as usize as u64,
            ],
        )?;
        Ok(())
    }
}
