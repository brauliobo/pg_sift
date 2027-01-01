use sift_abi::acc::Acc;
use sift_pg_agg_exec::views::{SelView, VecView};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::zero::FromZeros;
#[cfg(feature = "host-pg")]
mod cells;
#[cfg(feature = "host-pg")]
pub mod exec;
use crate::abi::consts::SIFT_AGG_SCALE_DATUM;
use crate::guard;
use crate::plan::abi::scope::{CScopeSpec, CSiftScopeMemberWeight, CSiftScopeWeights, plain_agg_col};
use crate::plan::consts::{C_COLLATION_OID_WORD as C_COLLATION_OID, SCOPE_TOPK_MAX_KEYS};
use crate::plan::node::datum::vec_datum_res;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{
    cost_snapshot, expr_type_mod_coll, guc_snapshot, list_first, list_len, list_nth, p2u, pg_alloc_typed, pg_free,
    scope_pg_call, u2p,
};
use core::ffi::c_char;
use core::ptr;
use sift_abi::agg::{SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::{CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::agg::CSiftAggScanStats;
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
use sift_scope_plan::scan::{
    ScanGroupCell, ScanRunVerdict, ScanSerialReason, eval_scan_groups, member_pairs_count, scale_fsum_cols,
    scale_i64_to_i128, scan_begin_parallel_cfg, scan_weight_mode, sorted_member_contains, source_scan_price,
    use_hash_filter as scan_use_hash_filter, weigh_rows_sorted, weight_capacity as scan_weight_cap,
};
const SIFT_AGG_FSUM_COUNT_MASK: u64 = (1u64 << 48) - 1;
pub use sift_pg_base::abi::agg_types::CScopeMemberArrays as CSiftScopeMembers;
const EMPTY_MEMBERS: CSiftScopeMembers = CSiftScopeMembers { n: 0, member: ptr::null_mut(), nkeys: ptr::null_mut() };
fn scope_cmp(cmp_finfo: u64, a: u64, b: u64) -> Result<i32, SiftError> {
    Ok(tail::compare_values(cmp_finfo, C_COLLATION_OID, a, b)? as i32)
}
unsafe fn weight_slot(
    w: &CSiftScopeWeights,
    entries: &[CSiftScopeMemberWeight],
    value: u64,
) -> Result<usize, SiftError> {
    let hash = if w.hash.is_null() {
        sift_abi::hash::fmix64(value) as u32
    } else {
        tail::hash_value(unsafe { PgRef::from_raw(w.hash.cast()) }, value)? as u32
    };
    let mut i = hash & w.mask;
    loop {
        let e = &entries[i as usize];
        if e.count == 0 {
            return Ok(i as usize);
        }
        let found =
            if w.hash.is_null() { e.member == value } else { scope_cmp(w.cmp as usize as u64, e.member, value)? == 0 };
        if found {
            return Ok(i as usize);
        }
        i = (i + 1) & w.mask;
    }
}
pub(super) unsafe fn weight_lookup(w: &CSiftScopeWeights, value: u64) -> Result<u32, SiftError> {
    unsafe {
        let entries = guard::opt_slice(w.entries, w.mask as usize + 1);
        Ok(entries[weight_slot(w, entries, value)?].count)
    }
}
pub unsafe fn sift_agg_scope_weight_str(w: &CSiftScopeWeights, bytes: &[u8]) -> u32 {
    unsafe {
        scope_pg_call(0, || {
            let td = tail::text_with_len(PgRef::from_raw(bytes.as_ptr().cast_mut().cast()), bytes.len() as u64)?;
            let count = weight_lookup(w, td as usize as u64)?;
            pg_free(td)?;
            Ok(count)
        })
    }
}
pub unsafe fn row_weight(wt: &CSiftScopeWeights, mv: VecView<'_>, row: u16) -> Result<u32, SiftError> {
    unsafe {
        if !wt.sorted.is_null() {
            if !mv.is_valid(row as usize) {
                return Ok(0);
            }
            let s = guard::opt_slice(wt.sorted, wt.nsorted as usize);
            return Ok(u32::from(sorted_member_contains(s, mv.int_at(row as usize))));
        }
        let (value, is_null) = vec_datum_res(mv.raw(), row, wt.col.typid, 0)?;
        if is_null {
            return Ok(0);
        }
        let cnt = weight_lookup(wt, value)?;
        if !wt.byval && mv.ty() != SVEC_DATUM {
            pg_free(crate::pg::node_ptr(value))?;
        }
        Ok(cnt)
    }
}
pub(super) unsafe fn scan_weigh_rows(
    wt: &CSiftScopeWeights,
    mv: &CSiftVec,
    bsel: &CSiftBatchSel,
    w_sl: &mut [u32; sift_vec::VEC_LEN],
    active: &mut CSiftBatchSel,
) -> Result<u32, SiftError> {
    unsafe {
        active.n_raw = bsel.n_raw;
        let mv = VecView::with_len(mv, bsel.n_raw as usize);
        let rows = SelView::new(bsel).iter_active();
        if !wt.sorted.is_null() && matches!(mv.ty(), SVEC_I64 | SVEC_I32) {
            let sorted = guard::opt_slice(wt.sorted, wt.nsorted as usize);
            let valid = |r| mv.is_valid(r);
            active.n_active = if mv.ty() == SVEC_I64 {
                weigh_rows_sorted(sorted, rows, valid, mv.i64s(), w_sl, &mut active.mask)
            } else {
                weigh_rows_sorted(sorted, rows, valid, mv.i32s(), w_sl, &mut active.mask)
            };
            return Ok(u32::from(active.n_active != 0));
        }
        let (mut max_w, mut n_act) = (0u32, 0u16);
        for row in rows {
            let rw = row_weight(wt, mv, row as u16)?;
            w_sl[row] = rw;
            if rw != 0 {
                active.mask[row >> 6] |= 1u64 << (row & 63);
                n_act += 1;
                max_w = max_w.max(rw);
            }
        }
        active.n_active = n_act;
        Ok(max_w)
    }
}
fn scale_agg_cell(
    ac: &CSiftAggCall,
    acc_r: &mut Acc,
    v: Option<&CSiftVec>,
    r: u16,
    extra: u32,
) -> Result<(), SiftError> {
    let fl = cells::flags(ac, v, r)?;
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
                cells::set_nan(acc_r)?;
            } else {
                acc_r.aux = i64::from(extra);
            }
        }
        return Ok(());
    }
    let vec_r = v.ok_or_else(|| SiftError::invariant("missing aggregate input for a valid scope row"))?;
    if vec_r.ty() == SVEC_F64 {
        let mut cols = [0i64; 3];
        if cells::fsum_add(ac, acc_r, vec_r, r, &mut cols)? >= 0 {
            scale_fsum_cols(&mut cols, extra);
            cells::fsum_set(acc_r, &cols)?;
        }
        acc_r.n = (((acc_r.n as u64) & !SIFT_AGG_FSUM_COUNT_MASK) | u64::from(extra)) as i64;
    } else if sum_wide {
        let mut step = Acc::default();
        step.n = 1;
        cells::add_row(&mut step, vec_r, r)?;
        let mut m = extra;
        while m != 0 {
            if (m & 1) != 0 {
                cells::combine(acc_r, &step)?;
            }
            if m > 1 {
                let dbl = step;
                cells::combine(&mut step, &dbl)?;
            }
            m >>= 1;
        }
    } else {
        let val = cells::narrow_int(vec_r, r)?;
        let (lo, hi) = scale_i64_to_i128(val, extra);
        cells::set_i128(acc_r, lo, hi)?;
        acc_r.n = i64::from(extra);
    }
    Ok(())
}
pub(super) fn scaled_cells<'a>(
    spec: &CSiftAggSpec,
    extra: &CSiftBatchSel,
    last_row: u16,
    weight: &[u32],
    argument: impl Fn(usize) -> Option<&'a CSiftVec>,
    exact: bool,
) -> Result<Vec<Acc>, SiftError> {
    let naggs = spec.calls.len();
    let total_cells = (usize::from(last_row) + 1) * naggs;
    let mut cells = vec![Acc::default(); total_cells.max(1)];
    for row in SelView::new(extra).iter_active() {
        for (j, agg) in spec.calls.iter().enumerate() {
            let is_float = nodes::type_class(u64::from(agg.arg.typid))?[0] == 3;
            if scan_weight_mode(agg.kind, is_float, exact) == sift_scope_plan::scan::ScanWeightMode::Scalable {
                scale_agg_cell(agg, &mut cells[row * naggs + j], argument(j), row as u16, weight[row] - 1)?;
            }
        }
    }
    Ok(cells)
}
