use super::mm_test;
use super::two_level::{
    InnerCol, ST_AGGREF, ST_BOOLEXPR, ST_OPEXPR, ST_VAR, addr_ptr, resolve_sub_var,
};
use crate::guard::opt_slice_mut;
use crate::plan::abi::scope::{CScopePlan, pg_regrow_array, plain_agg_col};
use crate::plan::consts::OID_INT8;
use crate::plan::scope::pg::{cat, nodes};
use crate::plan::scope::pg_leaf::{list_first, list_len, list_nth, strip_relabel, tag};
use crate::plan::scope::plan_driver::sift_rs_scope_plan_add_col;
use core::ptr;
use sift_abi::agg::{SAGG_AVG, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use sift_abi::pg::FLOAT8OID;
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CSiftAggCall;

const LC_ATT_PF_VAL_BASE: i32 = 200;
const LC_ATT_PF_FACT_COUNT: i32 = 210;
const LC_ATT_PF_DISTINCT_MEMBER: i32 = 211;
const LC_ATT_PF_BIN_BASE: i32 = 220;
const LC_ATT_ELEM_VAL_NN_BASE: i32 = 300;

#[repr(C)]
struct SiftScopeOptionsC {
    member: i16,
    time: i16,
    _pad0: u32,
    dims: *const core::ffi::c_char,
    measures: *const core::ffi::c_char,
    topk: i32,
    _pad1: u32,
    ring_cols: *const core::ffi::c_char,
    predicate: *mut sift_abi::PgList,
    spec: *const u8,
}

unsafe extern "C" {
    fn sift_scope_am_options(index: *mut sift_abi::HostRel, options: *mut SiftScopeOptionsC);
}

fn parse_measure_bins(measures: &str, path: &str) -> Option<[f64; 2]> {
    let mut rest = measures;
    while !rest.is_empty() {
        let trimmed = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
        if trimmed.is_empty() {
            break;
        }
        let mut depth = 0usize;
        let mut end = trimmed.len();
        for (i, b) in trimmed.bytes().enumerate() {
            match b {
                b'[' => depth += 1,
                b']' => depth = depth.saturating_sub(1),
                b',' if depth == 0 => {
                    end = i;
                    break;
                }
                _ => {}
            }
        }
        let entry = trimmed[..end].trim();
        rest = &trimmed[end..];
        let Some((lhs, rhs)) = entry.split_once(':') else {
            continue;
        };
        let lhs_t = lhs.trim();
        let path_ok = lhs_t == path
            || lhs_t
                .strip_suffix(path)
                .is_some_and(|pref| pref.ends_with('.'));
        if !path_ok {
            continue;
        }
        let rhs = rhs.trim();
        let inner = rhs.strip_prefix('[')?.strip_suffix(']')?;
        let (a, b) = inner.split_once(',')?;
        let c0: f64 = a.trim().parse().ok()?;
        let c1: f64 = b.trim().parse().ok()?;
        if c0.is_finite() && c1.is_finite() && c0 < c1 {
            return Some([c0, c1]);
        }
    }
    None
}

fn pf_bin_cuts(p: *const CScopePlan, vidx: u8) -> Result<Option<[f64; 2]>, SiftError> {
    let pl = unsafe { &*p };
    let gi = usize::from(pl.spec.lc_group_idx);
    if gi >= usize::from(pl.layout.nlist_cubes) || usize::from(vidx) >= 2 {
        return Ok(None);
    }
    let raw_vleaf = pl.layout.list_cubes[gi].val_leaf[usize::from(vidx)];
    let ci = cat::tail::schema_col(p.cast(), 0, u64::from(raw_vleaf))?;
    if !pl.summary.is_null() && ci[2] != 0 {
        let val_path = unsafe { crate::guard::cstr_or_empty(addr_ptr(ci[2])) };
        let mut opts = SiftScopeOptionsC {
            member: 0,
            time: 0,
            _pad0: 0,
            dims: ptr::null(),
            measures: ptr::null(),
            topk: 0,
            _pad1: 0,
            ring_cols: ptr::null(),
            predicate: ptr::null_mut(),
            spec: ptr::null(),
        };
        unsafe { sift_scope_am_options(pl.summary.cast(), &mut opts) };
        if !opts.measures.is_null() {
            let ms = unsafe { crate::guard::cstr_or_empty(opts.measures) };
            if let Some(cuts) = parse_measure_bins(ms, val_path) {
                return Ok(Some(cuts));
            }
        }
    }
    let vleaf = i32::from(raw_vleaf) + 1;
    let nmeas = (pl.layout.nmeas.max(0) as usize).min(pl.layout.meas_path.len());
    for m in 0..nmeas {
        if pl.layout.meas_path[m] == vleaf && mm_test(&pl.layout.bin_meas.w, m as u32) {
            let cuts = pl.layout.bin_cut[m];
            if cuts[0].is_finite() && cuts[1].is_finite() && cuts[0] < cuts[1] {
                return Ok(Some(cuts));
            }
        }
    }
    Ok(None)
}

fn match_pf_bin_atom(
    p: *const CScopePlan,
    node: u64,
    sub_rti: u64,
    cols: &[InnerCol],
) -> Result<Option<(u8, u8)>, SiftError> {
    let (t, bare) = strip_relabel(node)?;
    if t != ST_OPEXPR {
        return Ok(None);
    }
    let op = nodes::op_expr_fields(bare)?;
    if list_len(op.0)? != 2 {
        return Ok(None);
    }
    let lhs = list_first(op.0)?;
    let rhs = list_nth(op.0, 1)?;
    let mut cval = 0.0f64;
    let (vidx, swapped) = if let Some(InnerCol::FactAvg(v)) = resolve_sub_var(lhs, sub_rti, cols)?
        && crate::plan::scope::lookup_map::map_each::const_double(addr_ptr(rhs), &mut cval)?
    {
        (v, false)
    } else if let Some(InnerCol::FactAvg(v)) = resolve_sub_var(rhs, sub_rti, cols)?
        && crate::plan::scope::lookup_map::map_each::const_double(addr_ptr(lhs), &mut cval)?
    {
        (v, true)
    } else {
        return Ok(None);
    };
    let Some(cuts) = pf_bin_cuts(p, vidx)? else {
        return Ok(None);
    };
    let strat = nodes::operator_strategy(op.1, nodes::btree_family(u64::from(FLOAT8OID))?)? as i32;
    let strat = if swapped {
        match strat {
            1 => 5,
            2 => 4,
            4 => 2,
            5 => 1,
            s => s,
        }
    } else {
        strat
    };
    let ci = if cval == cuts[0] {
        0
    } else if cval == cuts[1] {
        1
    } else {
        return Ok(None);
    };
    let mask = match (strat, ci) {
        (1, 0) => 0x01,
        (1, 1) => 0x07,
        (2, 0) => 0x03,
        (2, 1) => 0x0F,
        (3, 0) => 0x02,
        (3, 1) => 0x08,
        (4, 0) => 0x1E,
        (4, 1) => 0x18,
        (5, 0) => 0x1C,
        (5, 1) => 0x10,
        _ => return Ok(None),
    };
    Ok(Some((vidx, mask)))
}

fn match_pf_bin_pred(
    p: *const CScopePlan,
    pred: u64,
    sub_rti: u64,
    cols: &[InnerCol],
) -> Result<Option<(u8, u8)>, SiftError> {
    let (t, bare) = strip_relabel(pred)?;
    if t == ST_BOOLEXPR {
        let be = nodes::boolexpr_args_fields(bare)?;
        if be.1 != 0 {
            return Ok(None);
        }
        let args = crate::plan::scope::pg_leaf::list_ptrs(be.0);
        if args.len() == 0 {
            return Ok(None);
        }
        let mut cur_v: Option<u8> = None;
        let mut mask = 0x1Fu8;
        for arg in args {
            let Some((v, m)) = match_pf_bin_pred(p, arg, sub_rti, cols)? else {
                return Ok(None);
            };
            if let Some(prev) = cur_v {
                if prev != v {
                    return Ok(None);
                }
            } else {
                cur_v = Some(v);
            }
            mask &= m;
        }
        return Ok(cur_v.filter(|_| mask != 0).map(|v| (v, mask)));
    }
    match_pf_bin_atom(p, bare, sub_rti, cols)
}

unsafe fn compile_outer_agg(
    p: *mut CScopePlan,
    agg: *mut sift_abi::PgNode,
    sub_rti: u64,
    cols: &[InnerCol],
    val_nn_mask: u8,
) -> Result<bool, SiftError> {
    unsafe {
        let af = nodes::aggref_args_fields(agg)?;
        let restype = af.2 as u32;
        let has_distinct = (af.3 & 1) != 0;
        let has_order = (af.3 & 2) != 0;
        let is_star = (af.3 & 4) != 0;
        if has_order {
            return Ok(false);
        }
        let mut call: CSiftAggCall = sift_pg_base::zero::FromZeros::new_zeroed();
        call.restype = restype;
        if af.1 != 0 {
            let Some((vidx, bmask)) = match_pf_bin_pred(p, af.1, sub_rti, cols)? else {
                return Ok(false);
            };
            if !is_star {
                if list_len(af.0)? != 1 {
                    return Ok(false);
                }
                let ak = cat::tail::unfiltered_aggregate_kind(agg)?;
                let kind = ak.1 as u32;
                let arg = nodes::target_entry_fields(list_first(af.0)?)?.0;
                let arg_col = resolve_sub_var(arg, sub_rti, cols)?;
                if has_distinct {
                    if ak.0 == 0
                        || kind != SAGG_COUNT_DISTINCT
                        || !matches!(arg_col, Some(InnerCol::FactId))
                    {
                        return Ok(false);
                    }
                } else if ak.0 == 0
                    || kind != SAGG_COUNT
                    || (!matches!(arg_col, Some(InnerCol::FactAvg(v)) if v == vidx)
                        && !matches!(arg_col, Some(InnerCol::FactId)))
                {
                    return Ok(false);
                }
            } else if has_distinct {
                return Ok(false);
            }
            call.kind = SAGG_COUNT;
            call.arg = plain_agg_col(
                LC_ATT_PF_BIN_BASE + i32::from(vidx) * 32 + i32::from(bmask),
                OID_INT8,
                0,
            );
            call.fclause = i32::from(has_distinct);
        } else if is_star {
            call.kind = SAGG_COUNT;
            call.arg = plain_agg_col(LC_ATT_PF_FACT_COUNT, OID_INT8, 0);
            call.fclause = 0;
        } else {
            if list_len(af.0)? != 1 {
                return Ok(false);
            }
            let ak = cat::tail::unfiltered_aggregate_kind(agg)?;
            if ak.0 == 0 {
                return Ok(false);
            }
            let kind = ak.1 as u32;
            let arg = nodes::target_entry_fields(list_first(af.0)?)?.0;
            let Some(ic) = resolve_sub_var(arg, sub_rti, cols)? else {
                return Ok(false);
            };
            match (kind, has_distinct, ic) {
                (
                    SAGG_AVG | SAGG_SUM | SAGG_MIN | SAGG_MAX | SAGG_COUNT,
                    false,
                    InnerCol::FactAvg(vidx),
                ) => {
                    call.kind = kind;
                    call.arg = plain_agg_col(LC_ATT_PF_VAL_BASE + i32::from(vidx), FLOAT8OID, 0);
                    call.fclause = 0;
                }
                (SAGG_SUM, false, InnerCol::ElemCount { fclause }) => {
                    call.kind = SAGG_SUM;
                    let att = if val_nn_mask != 0 {
                        LC_ATT_ELEM_VAL_NN_BASE + (val_nn_mask.trailing_zeros() as i32)
                    } else {
                        -1
                    };
                    call.arg = plain_agg_col(att, OID_INT8, 0);
                    call.fclause = fclause;
                }
                (SAGG_COUNT_DISTINCT, true, InnerCol::FactId)
                | (SAGG_COUNT, false, InnerCol::FactId) => {
                    call.kind = SAGG_COUNT;
                    call.arg = plain_agg_col(LC_ATT_PF_FACT_COUNT, OID_INT8, 0);
                    call.fclause = i32::from(has_distinct);
                }
                (SAGG_COUNT_DISTINCT, true, InnerCol::MemberId) => {
                    call.kind = SAGG_COUNT;
                    call.arg = plain_agg_col(LC_ATT_PF_DISTINCT_MEMBER, OID_INT8, 0);
                    call.fclause = 0;
                }
                _ => return Ok(false),
            }
        }
        let pl = &mut *p;
        pg_regrow_array(&mut pl.spec.agg, pl.spec.naggs, &mut pl.cap_aggs, 16);
        let idx = pl.spec.naggs;
        opt_slice_mut(pl.spec.agg, (idx + 1).max(0) as usize)[idx as usize] = call;
        pl.spec.naggs += 1;
        sift_rs_scope_plan_add_col(p, agg, idx);
        Ok(true)
    }
}

pub(super) unsafe fn walk_outer_expr(
    p: *mut CScopePlan,
    node: u64,
    sub_rti: u64,
    cols: &[InnerCol],
    val_nn_mask: u8,
) -> Result<bool, SiftError> {
    unsafe { walk_outer_expr_ex(p, node, sub_rti, cols, val_nn_mask, &mut |_| Ok(false)) }
}

pub(super) unsafe fn walk_outer_expr_ex<F>(
    p: *mut CScopePlan,
    node: u64,
    sub_rti: u64,
    cols: &[InnerCol],
    val_nn_mask: u8,
    on_extra_var: &mut F,
) -> Result<bool, SiftError>
where
    F: FnMut(u64) -> Result<bool, SiftError>,
{
    unsafe {
        if node == 0 {
            return Ok(true);
        }
        let t = tag(node)?;
        if t == ST_AGGREF {
            return compile_outer_agg(p, addr_ptr(node), sub_rti, cols, val_nn_mask);
        }
        if t == ST_VAR {
            let pl = &*p;
            return match resolve_sub_var(node, sub_rti, cols)? {
                Some(InnerCol::LcStr(sidx)) => Ok(
                    pl.spec.lc_group_str[..usize::from(pl.spec.lc_ngroup_strs)].contains(&sidx),
                ),
                Some(InnerCol::FactDim(_)) => Ok(pl.spec.ngroup_dims > 0),
                Some(InnerCol::Period(_)) => Ok(pl.spec.nperiods > 0),
                Some(InnerCol::Month) => Ok(pl.spec.by_month),
                Some(InnerCol::Const(_)) | None => on_extra_var(node),
                _ => Ok(false),
            };
        }
        let kids = cat::walk_expr_children(node)?;
        for item in crate::plan::scope::pg_leaf::list_ptrs(kids) {
            if !walk_outer_expr_ex(p, item, sub_rti, cols, val_nn_mask, on_extra_var)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
