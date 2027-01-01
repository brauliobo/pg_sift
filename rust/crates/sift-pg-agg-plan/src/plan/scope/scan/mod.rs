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
    cost_snapshot, expr_type_mod_coll, guc_snapshot, list_first, list_len, list_nth, p2u, scope_pg_call, u2p,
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
fn weight_slot(
    hash: crate::pg::NodeOpt<'_>,
    cmp: u64,
    entries: &[CSiftScopeMemberWeight],
    value: u64,
) -> Result<usize, SiftError> {
    let mask = entries.len() - 1;
    let code = match hash {
        Some(_) => tail::hash_value(hash, value)?,
        None => sift_abi::hash::fmix64(value),
    };
    let mut i = code as usize & mask;
    loop {
        let e = &entries[i];
        if e.count == 0 || if hash.is_some() { scope_cmp(cmp, e.member, value)? == 0 } else { e.member == value } {
            return Ok(i);
        }
        i = (i + 1) & mask;
    }
}
#[derive(Debug)]
pub(super) struct WeightTable<'a> {
    entries: &'a [CSiftScopeMemberWeight],
    hash: crate::pg::NodeOpt<'a>,
    cmp: u64,
}
impl<'a> WeightTable<'a> {
    pub(super) unsafe fn borrow(w: &'a CSiftScopeWeights) -> Self {
        Self {
            entries: unsafe { guard::opt_slice(w.entries, w.mask as usize + 1) },
            hash: unsafe { PgRef::from_raw(w.hash.cast()) },
            cmp: w.cmp as u64,
        }
    }
    pub(super) fn lookup(&self, value: u64) -> Result<u32, SiftError> {
        Ok(self.entries[weight_slot(self.hash, self.cmp, self.entries, value)?].count)
    }
}
pub unsafe fn sift_agg_scope_weight_str(w: &CSiftScopeWeights, bytes: &[u8]) -> u32 {
    unsafe {
        scope_pg_call(0, || {
            let td = crate::plan::host::pg::text_with_len(bytes.as_ptr().cast_mut().cast(), bytes.len() as i64)?;
            let count = WeightTable::borrow(w).lookup(td as usize as u64)?;
            crate::plan::host::pg::free(td)?;
            Ok(count)
        })
    }
}
#[derive(Debug)]
enum Lookup<'a> {
    Sorted(&'a [i64]),
    Table(WeightTable<'a>, u32, bool),
}
#[derive(Debug)]
pub struct MemberWeights<'a> {
    member: VecView<'a>,
    lookup: Lookup<'a>,
}
impl<'a> MemberWeights<'a> {
    /// # Safety
    /// The scan owns the matching column, weight storage and type operators for the entire borrow.
    pub unsafe fn bind(w: &'a CSiftScopeWeights, member: VecView<'a>) -> Self {
        let lookup = if w.sorted.is_null() {
            Lookup::Table(unsafe { WeightTable::borrow(w) }, w.col.typid, w.byval)
        } else {
            Lookup::Sorted(unsafe { guard::opt_slice(w.sorted, w.nsorted as usize) })
        };
        Self { member, lookup }
    }
    pub fn row_weight(&self, row: usize) -> Result<u32, SiftError> {
        let mv = self.member;
        assert!(row < mv.len());
        match &self.lookup {
            Lookup::Sorted(s) => Ok(u32::from(mv.is_valid(row) && sorted_member_contains(s, mv.int_at(row)))),
            Lookup::Table(table, typid, byval) => {
                let (value, is_null) = vec_datum_res(mv.raw(), row as u16, *typid, 0)?;
                if is_null {
                    return Ok(0);
                }
                let count = table.lookup(value)?;
                if !byval && mv.ty() != SVEC_DATUM && value != 0 {
                    crate::plan::host::pg::free(crate::pg::node_ptr(value))?;
                }
                Ok(count)
            }
        }
    }
    pub(super) fn scan_weigh_rows(
        &self,
        bs: SelView<'_>,
        weights: &mut [u32; sift_vec::VEC_LEN],
        active: &mut CSiftBatchSel,
    ) -> Result<u32, SiftError> {
        active.n_raw = bs.n_raw() as u16;
        let rows = bs.iter_active();
        let mv = self.member;
        if let Lookup::Sorted(sorted) = self.lookup
            && matches!(mv.ty(), SVEC_I64 | SVEC_I32)
        {
            let valid = |r| mv.is_valid(r);
            active.n_active = if mv.ty() == SVEC_I64 {
                weigh_rows_sorted(sorted, rows, valid, mv.i64s(), weights, &mut active.mask)
            } else {
                weigh_rows_sorted(sorted, rows, valid, mv.i32s(), weights, &mut active.mask)
            };
            return Ok(u32::from(active.n_active != 0));
        }
        let mut max = 0;
        for row in rows {
            let count = self.row_weight(row)?;
            weights[row] = count;
            if count != 0 {
                active.mask[row >> 6] |= 1u64 << (row & 63);
                active.n_active += 1;
                max = max.max(count);
            }
        }
        Ok(max)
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
