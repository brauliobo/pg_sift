//! Complete Rust migration of `src/col/f2/agg/two_scope/pg_bridge.c`:
//! two-level scope eligibility, plan binding, collection, and top-level
//! `sift_agg_two_scope_eligible` / `sift_agg_two_scope_level` exports.

#![allow(missing_debug_implementations)]

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;

use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::pg::USECS_PER_DAY;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::two_scope::{
    DaySpan, SIFT_SCOPE_LIST_ENUM_MAX, ScopeMonthWindowC, intersect_day_spans,
    month_bounds_for_ent_month, window_from_days,
};

#[allow(unused_imports)]
pub(super) use crate::abi::consts::SAGG_SRC_ATTR;
#[allow(unused_imports)]
pub(super) use crate::abi::consts::SAGG_SRC_DIM;
#[allow(unused_imports)]
pub(super) use crate::abi::consts::SAGG_SRC_ELEM;
pub(super) use crate::f2::scope::common::DATEVAL_NOBEGIN;
pub(super) use crate::f2::scope::common::DATEVAL_NOEND;
use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SLA_BINS, scope_month_first};

use crate::agg1_exec_ffi::abi::CSiftAggCol;
use crate::agg2_planner_ffi::star_abi::CSiftStarDim;
use crate::f2::cube::abi::SiftScopeL2RootC;
use crate::f2::scope::exec::core::SiftScopeDimSetC;
use crate::f2::scope::exec::ext::sift_f2_scope_select_dim;
use crate::f2::scope::store::delta_serve::CSiftScopeQueryNeeds;
use crate::f2::scope::store::list_meas_exec::CSiftScopeListMeasures;
use crate::f2::scope::store::state::CSiftScopeListMeasure;
use crate::f2_part_l0_ffi::zone_verdict::SiftColPred;
use crate::f2_storage::cube::{SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeDimC};
use crate::f2d_storage_ffi::abi_structs::CSiftF2Store;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;

use crate::f2::scope::exec::run::abi::{
    CPgInterval, CSiftF2ScopeCfg, DIST_FALLBACK_MAX_MEMBERS, SIFT_SMETA_ENTITY_MONTH,
};
use crate::f2::scope::exec::run::dim_fetch::read_cube;
use crate::f2::scope::exec::run::pg_leaf::{
    PV_TWO_DIM, PV_TWO_FLAT, PV_TWO_PERIOD, PV_TWO_SPAN, PV_TWO_STAGE, f2s_pg_phase_visit,
    pg_mcxt_reset, scope_entity_month_cube, scope_view, scube_dset_ids, scube_free, scube_merge,
};
use crate::f2::scope::legacy_r3::check_interrupts;

use super::exec_emit::TwoSpoolBuf;
use super::{
    TwoEmitGroupC, TwoScopeCollectDescC, TwoScopeDimFilterC, sift_rs_two_scope_build_flat_group,
    sift_rs_two_scope_collect_dim_groups, sift_rs_two_scope_collector_drop,
    sift_rs_two_scope_cube_slots_exact, sift_rs_two_scope_ent_month_match,
};

#[allow(unused_imports)]
pub use crate::f2::consts::STWO_KEY_RDIM_PAY;
pub const STWO_KEY_MONTH: u8 = 3;
pub const STWO_KEY_ATTR: u8 = 5;
#[allow(unused_imports)]
pub use crate::f2::consts::STWO_KEY_CONST;
#[allow(unused_imports)]
pub use crate::f2::consts::STWO_KEY_SPINE;

pub(super) const SIFT_TWO_EXT_MAGIC: u32 = 0x5457_4F32;
pub(super) use crate::f2::scope::common::SIFT_AGG_MAX_KEYS;
pub(super) use crate::f2::scope::common::SIFT_STAR_MAX_DIMS;
pub(super) use crate::f2::scope::common::SIFT_STAR_MAX_KEYS;
pub(super) const SIFT_TWO_CELLS_MAX_AGGS: usize = 64;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_PREAGG_VQUAL_MAX_SPANS;
pub(super) const TWO_SCOPE_MAX_DIM_FILTERS: usize = 16;
pub(super) const SIFT_AGG_JOINED_DIM: i32 = 16;
#[allow(unused_imports)]
pub(super) use crate::abi::consts::SAGG_J_INNER_EQUI;
#[allow(unused_imports)]
pub(super) use crate::abi::consts::SAGG_J_RANGE_SMALL;
#[allow(unused_imports)]
pub(super) use crate::abi::consts::SAGG_J_SEMI_EQUI;
pub(super) use crate::f2::scope::common::SIFT_SDIM_DICT;
pub(super) use crate::f2::scope::common::SIFT_SDIM_INT;
pub(super) const SIFT_MUNIT_MONTH: u32 = 0;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_DATEBIN_MONTH;
pub(super) const SIFT_SCOPE_READY: i64 = 0;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_PAG_MONTH_DAY_MAX;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_PAG_MONTH_DAY_MIN;
pub(super) use crate::f2::scope::common::SIFT_SERVE_DELTA_CUBE;
pub(super) const STWO_AGG_FACT_COUNT: u32 = 1;
pub(super) const STWO_AGG_FACT_NONNULL: u32 = 3;
pub(super) const STWO_AGG_FACT_AVG: u32 = 4;
pub(super) const STWO_AGG_ELEM_CNT_STAR: u32 = 8;
pub(super) const STWO_AGG_BIN_COUNT: u32 = 10;
pub(super) const STWO_AGG_DIST_ATTR: u32 = 11;
pub(super) const STWO_AGG_GROUPING: u32 = 12;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftTwoAggMap {
    pub src: u32,
    pub ecol: c_int,
    pub inner_key: c_int,
    pub has_bin: bool,
    pub map_only_bin: bool,
    pub bin: crate::f2::scope::unnest::core::SiftTwoBinPredC,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftTwoCellsPlan {
    pub inner_elem_dims: u64,
    pub outer_dims: u64,
    pub key_ecol: [c_int; SIFT_AGG_MAX_KEYS],
    pub month_key_idx: c_int,
    pub rewrite_dist_id: u64,
    pub naggs: c_int,
    pub agg: [CSiftTwoAggMap; SIFT_TWO_CELLS_MAX_AGGS],
}

#[allow(unused_imports)]
pub use crate::f2::agg::two::core::abi::CSiftTwoKeyPlan;

#[repr(C)]
pub struct CSiftTwoExtPlan {
    pub base: CSiftTwoCellsPlan,
    pub magic: u32,
    pub keys: [CSiftTwoKeyPlan; SIFT_AGG_MAX_KEYS],
    pub n_spine_keys: c_int,
    pub spine_keys: [CSiftTwoKeyPlan; SIFT_STAR_MAX_KEYS],
    pub has_month: bool,
    pub month_shifted: bool,
    pub month_unit: u32,
    pub month_date_col: CSiftAggCol,
    pub month_date_rcol: c_int,
    pub month_iv_pay: c_int,
    pub month_const_iv: CPgInterval,
    pub mapped_elem_quals: *mut c_void,
    pub mapped_elem_where_cols: u64,
    pub mapped_elem_multi_in_cols: u64,
    pub elem_where_cols: u64,
    pub elem_where_multi_cols: u64,
    pub elem_notnull_cols: u64,
    pub filter_ecol: c_int,
    pub agg_fclause: [c_int; SIFT_TWO_CELLS_MAX_AGGS],
    pub mapping_entity_dim: c_int,
    pub lookup_dims: u32,
    pub lookup_group_pay: [u32; SIFT_STAR_MAX_DIMS],
    pub lookup_common_pay: [u32; SIFT_STAR_MAX_DIMS],
    pub bail_no_cube: bool,
    pub data_bailed: *mut bool,
    pub jexpr_keys: *mut c_void,
    pub derive_mask: u32,
    pub spine_hash: *mut c_void,
    pub arm_desc: *mut c_void,
    pub outer_inputs: *const c_void,
    pub spine_cell_keys: *const c_void,
    pub nconsts: c_int,
    pub consts: [*const c_void; SIFT_AGG_MAX_KEYS + SIFT_STAR_MAX_KEYS],
    pub _tail_pad: [u8; 6592 - 5984],
}

#[derive(Copy, Clone, Default)]
pub struct KeySlotBind {
    pub dim: i32,
    pub is_str: bool,
}

#[derive(Copy, Clone, Default)]
pub struct AggSlotPlan {
    pub bin_mask: u8,
    pub enum_idx: i8,
    pub need_bins: bool,
    pub is_dist_ent: bool,
}

#[derive(Copy, Clone)]
pub(super) struct DimFilter {
    pub(super) dim: i32,
    pub(super) pred_idx: usize,
    pub(super) is_str: bool,
    pub(super) str_code: i64,
    pub(super) str_missing: bool,
    pub(super) set: SiftScopeDimSetC,
}

pub struct TwoScopePlan {
    pub outer_spec: *const CSiftAggSpec,
    pub ext: *const CSiftTwoExtPlan,
    pub inner_spec: *const CSiftAggSpec,
    pub store: *const CSiftF2Store,
    pub index: *mut c_void,
    pub ord: i32,
    pub excl_col: i32,
    pub rdim_idx: i32,
    pub rdim: *const CSiftStarDim,
    pub scope_dim: *const CSiftStarDim,
    pub lm: *const CSiftScopeListMeasure,
    pub list_copy: CSiftScopeListMeasures,
    pub cfg: CSiftF2ScopeCfg,
    pub measures: SiftMeasMaskC,
    pub list_need_mask: u32,
    pub dim_mask: u32,
    pub used_enum_mask: u32,
    pub need_bins: bool,
    pub need_minmax: bool,
    pub need_dist_ent: bool,
    pub has_month_key: bool,
    pub months: Vec<i32>,
    pub scratch: *mut c_void,
    pub stage: TwoSpoolBuf,
    pub val_ecol: i32,
    pub preds: *const SiftColPred,
    pub npred: usize,
    pub(super) dflt: Vec<DimFilter>,
    pub(super) base_spans: Vec<DaySpan>,
    pub kbind: [KeySlotBind; SIFT_AGG_MAX_KEYS],
    pub skbind: [KeySlotBind; SIFT_STAR_MAX_KEYS],
    pub aplan: [AggSlotPlan; SIFT_TWO_CELLS_MAX_AGGS],
}

#[inline]
pub(super) fn mm_set(m: &mut SiftMeasMaskC, slot: u32) {
    let w = (slot / 64) as usize;
    if w < m.w.len() {
        m.w[w] |= 1u64 << (slot & 63);
    }
}

#[inline]
pub(super) const fn mm_test(m: SiftMeasMaskC, slot: u32) -> bool {
    let w = (slot / 64) as usize;
    w < m.w.len() && ((m.w[w] >> (slot & 63)) & 1) != 0
}

pub(super) fn find_scope_dim(cfg: &CSiftF2ScopeCfg, leaf: i32) -> i32 {
    for d in 0..usize::from(cfg.shape.ndims).min(SIFT_SCOPE_DIMS_CAP) {
        let k = cfg.dim_desc[d].kind;
        if cfg.dim_leaf[d] == leaf && (k == SIFT_SDIM_INT || k == SIFT_SDIM_DICT) {
            return d as i32;
        }
    }
    -1
}

fn make_collect_desc(
    tp: &TwoScopePlan,
    period_row: u32,
    month_bucket: i32,
) -> TwoScopeCollectDescC {
    let lm = unsafe { &*tp.lm };
    let outer = unsafe { &*tp.outer_spec };
    let ext = unsafe { &*tp.ext };
    let mut d = TwoScopeCollectDescC {
        avg_slot: i32::from(lm.avg_slot),
        cnt_slot: i32::from(lm.cnt_slot),
        nenums: i32::from(lm.nenums),
        enum_slots: [0; SIFT_SCOPE_LIST_ENUM_MAX],
        list_need_mask: tp.list_need_mask,
        used_enum_mask: tp.used_enum_mask,
        out_dim_mask: 0,
        str_out_dim_mask: 0,
        need_bins: tp.need_bins,
        need_minmax: tp.need_minmax,
        period_row,
        month_bucket,
    };
    for e in 0..usize::from(lm.nenums).min(SIFT_SCOPE_LIST_ENUM_MAX) {
        d.enum_slots[e] = i32::from(lm.enums[e].slot);
    }
    let mut add_binds = |binds: &[KeySlotBind]| {
        for b in binds {
            if b.dim >= 0 {
                let bit = 1u32 << (b.dim as u32);
                d.out_dim_mask |= bit;
                if b.is_str {
                    d.str_out_dim_mask |= bit;
                }
            }
        }
    };
    add_binds(&tp.kbind[..(outer.nkeys.max(0) as usize)]);
    add_binds(&tp.skbind[..(ext.n_spine_keys.max(0) as usize)]);
    d
}

unsafe fn stage_members(
    tp: &mut TwoScopePlan,
    g: &mut TwoEmitGroupC,
    mut ids: &[i64],
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe { f2s_pg_phase_visit(PV_TWO_STAGE) };
    let hdr_sz = offset_of!(TwoEmitGroupC, cnt);
    while !ids.is_empty() {
        let take = ids.len().min(SIFT_VEC_LEN);
        g.neids = take as u32;
        let hb = unsafe { slice::from_raw_parts((g as *const TwoEmitGroupC).cast::<u8>(), hdr_sz) };
        unsafe { tp.stage.write_bytes(hb, err)? };
        let ib =
            unsafe { slice::from_raw_parts(ids.as_ptr().cast::<u8>(), take * size_of::<i64>()) };
        unsafe { tp.stage.write_bytes(ib, err)? };
        ids = &ids[take..];
    }
    Ok(())
}

unsafe fn ent_month_fallback_ok(
    sc: *const c_void,
    c: &SiftScopeCubeAccC,
    spans: &[DaySpan],
) -> Option<(i32, i32)> {
    let sv = unsafe { scope_view(sc) };
    let meta = unsafe { &*sv.meta };
    if sv.nchanged != 0
        || (meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) == 0
        || meta.entity_month.len == 0
        || sv.any_dirty()
        || !sv.added.is_null()
        || c.shape.ndsets == 0
        || c.dset[0].is_null()
        || unsafe { (*c.dset[0]).overflow || (*c.dset[0]).n > DIST_FALLBACK_MAX_MEMBERS }
    {
        return None;
    }
    month_bounds_for_ent_month(spans)
}

unsafe fn collect_dim_groups(
    tp: &mut TwoScopePlan,
    sc: *mut c_void,
    c: &SiftScopeCubeAccC,
    spans: &[DaySpan],
    period_row: u32,
    month_bucket: i32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe { f2s_pg_phase_visit(PV_TWO_DIM) };
    let mut sd: *const SiftScopeDimC = ptr::null();
    let mut nk = 0u32;
    let mut rdims = [0u8; 4];
    let mut dim_slot = [-1i32; SIFT_SCOPE_DIMS_CAP];
    if !unsafe {
        sift_f2_scope_select_dim(
            c,
            -1,
            tp.dim_mask,
            &mut sd,
            &mut nk,
            rdims.as_mut_ptr(),
            dim_slot.as_mut_ptr(),
        )
    } {
        return Ok(false);
    }
    let avg_slot = unsafe { (*tp.lm).avg_slot };
    if tp.need_bins
        && (!c.shape.dim_bins
            || !mm_test(c.shape.bin_meas, u32::from(avg_slot))
            || (unsafe { (*c.leaf.add(usize::from(avg_slot))).zflags } & SIFT_SLA_BINS) == 0)
    {
        return Ok(false);
    }
    let ng_in = unsafe { (*sd).ngroups };
    let raw_half = crate::r3_core_ffi::memtrack::sift_mem_raw_bytes(0) / 2;
    let cap_lim = raw_half.min(0x3fff_ffff) / (size_of::<TwoEmitGroupC>() + 5 * size_of::<u32>());
    if (ng_in as usize) > cap_lim {
        return Ok(false);
    }
    let desc = make_collect_desc(tp, period_row, month_bucket);
    let mut flts: Vec<TwoScopeDimFilterC> = Vec::with_capacity(tp.dflt.len());
    for df in &tp.dflt {
        let pr = unsafe { &*tp.preds.add(df.pred_idx) };
        flts.push(TwoScopeDimFilterC {
            dim: df.dim,
            op: pr.op,
            is_str: df.is_str,
            ival: if pr.nvals > 0 {
                unsafe { (*pr.vals).v.i }
            } else {
                0
            },
            str_code: df.str_code,
            str_missing: df.str_missing,
            set_vals: df.set.vals,
            set_n: df.set.n,
            set_has_null: df.set.has_null,
            set_missing: df.set.missing,
            set_empty: df.set.empty,
        });
    }
    let mut groups: Vec<TwoEmitGroupC> =
        vec![unsafe { core::mem::zeroed() }; (ng_in as usize).max(1)];
    let mut ngroups = 0u32;
    let mut handle: *mut c_void = ptr::null_mut();
    let ok_col = unsafe {
        sift_rs_two_scope_collect_dim_groups(
            c,
            sd,
            nk,
            dim_slot.as_ptr(),
            &desc,
            flts.as_ptr(),
            flts.len() as i32,
            groups.as_mut_ptr(),
            &mut ngroups,
            if tp.need_dist_ent {
                &mut handle
            } else {
                ptr::null_mut()
            },
        )
    };
    if !ok_col {
        unsafe { sift_rs_two_scope_collector_drop(handle) };
        return Ok(false);
    }
    let ng = ngroups as usize;
    if ng > 0 {
        let gb = unsafe {
            slice::from_raw_parts(
                groups.as_ptr().cast::<u8>(),
                ng * size_of::<TwoEmitGroupC>(),
            )
        };
        if let Err(s) = unsafe { tp.stage.write_bytes(gb, err) } {
            unsafe { sift_rs_two_scope_collector_drop(handle) };
            return Err(s);
        }
    }
    if !tp.need_dist_ent || ng == 0 {
        unsafe { sift_rs_two_scope_collector_drop(handle) };
        return Ok(true);
    }
    let Some((mo_lo, mo_hi)) = (unsafe { ent_month_fallback_ok(sc, c, spans) }) else {
        unsafe { sift_rs_two_scope_collector_drop(handle) };
        return Ok(false);
    };
    let sv = unsafe { scope_view(sc) };
    let mut nent = 0u32;
    let ids_p = unsafe { scube_dset_ids(c, 0, &mut nent) };
    let ids = unsafe { crate::guard::opt_slice(ids_p, nent as usize) };
    let mut ret = Ok(true);
    for (ei, &eid) in ids.iter().enumerate() {
        if let Err(s) = check_interrupts(err) {
            ret = Err(s);
            break;
        }
        let mut ec: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
        let got = match unsafe {
            scope_entity_month_cube(
                sv.meta,
                eid,
                mo_lo,
                mo_hi,
                true,
                tp.excl_col == 0,
                c.shape,
                &mut ec,
                err,
            )
        } {
            Ok(g) => g,
            Err(s) => {
                ret = Err(s);
                break;
            }
        };
        if !got {
            continue;
        }
        let mut esd: *const SiftScopeDimC = ptr::null();
        let mut enk = 0u32;
        let mut erdims = [0u8; 4];
        let mut edim_slot = [-1i32; SIFT_SCOPE_DIMS_CAP];
        if !unsafe {
            sift_f2_scope_select_dim(
                &ec,
                -1,
                tp.dim_mask,
                &mut esd,
                &mut enk,
                erdims.as_mut_ptr(),
                edim_slot.as_mut_ptr(),
            )
        } || (unsafe { (*ec.leaf.add(usize::from(avg_slot))).zflags }
            & sift_f2_cube::shape::SIFT_SLA_SKIP)
            != 0
        {
            unsafe { scube_free(&mut ec) };
            ret = Ok(false);
            break;
        }
        let eng = unsafe { (*esd).ngroups };
        let mut matched = vec![0u32; (eng as usize).max(1)];
        let mut nmatched = 0u32;
        let mok = unsafe {
            sift_rs_two_scope_ent_month_match(
                handle,
                &ec,
                esd,
                enk,
                edim_slot.as_ptr(),
                i32::from(avg_slot),
                flts.as_ptr(),
                flts.len() as i32,
                (ei + 1) as u32,
                matched.as_mut_ptr(),
                &mut nmatched,
            )
        };
        unsafe { scube_free(&mut ec) };
        if !mok {
            ret = Ok(false);
            break;
        }
        for &mi in &matched[..(nmatched as usize)] {
            if let Err(s) = unsafe { stage_members(tp, &mut groups[mi as usize], &[eid], err) } {
                ret = Err(s);
                break;
            }
        }
        if ret.is_err() {
            break;
        }
    }
    unsafe { sift_rs_two_scope_collector_drop(handle) };
    ret
}

unsafe fn collect_flat_group(
    tp: &mut TwoScopePlan,
    sc: *mut c_void,
    c: &SiftScopeCubeAccC,
    spans: &[DaySpan],
    period_row: u32,
    month_bucket: i32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe { f2s_pg_phase_visit(PV_TWO_FLAT) };
    let desc = make_collect_desc(tp, period_row, month_bucket);
    let sv = unsafe { scope_view(sc) };
    let mut g: TwoEmitGroupC = unsafe { core::mem::zeroed() };
    let rc = unsafe {
        sift_rs_two_scope_build_flat_group(c, &desc, tp.need_dist_ent, sv.dset_filter_meas, &mut g)
    };
    if rc < 0 {
        return Ok(false);
    }
    if rc == 0 {
        return Ok(true);
    }
    let gb =
        unsafe { slice::from_raw_parts((&raw const g).cast::<u8>(), size_of::<TwoEmitGroupC>()) };
    unsafe { tp.stage.write_bytes(gb, err)? };
    if rc == 2 || rc == 3 {
        let mut n = 0u32;
        let ids_p = unsafe { scube_dset_ids(c, if rc == 2 { 0 } else { 1 }, &mut n) };
        let ids = unsafe { crate::guard::opt_slice(ids_p, n as usize) };
        unsafe { stage_members(tp, &mut g, ids, err)? };
    } else if rc == 4 {
        let Some((mo_lo, mo_hi)) = (unsafe { ent_month_fallback_ok(sc, c, spans) }) else {
            return Ok(false);
        };
        let avg_slot = usize::from(unsafe { (*tp.lm).avg_slot });
        let mut n = 0u32;
        let ids_p = unsafe { scube_dset_ids(c, 0, &mut n) };
        let ids = unsafe { crate::guard::opt_slice(ids_p, n as usize) };
        for &eid in ids {
            check_interrupts(err)?;
            let mut ec: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
            if !unsafe {
                scope_entity_month_cube(
                    sv.meta,
                    eid,
                    mo_lo,
                    mo_hi,
                    true,
                    tp.excl_col == 0,
                    c.shape,
                    &mut ec,
                    err,
                )?
            } {
                continue;
            }
            let lf = unsafe { &*ec.leaf.add(avg_slot) };
            if (lf.zflags & sift_f2_cube::shape::SIFT_SLA_SKIP) != 0 {
                unsafe { scube_free(&mut ec) };
                return Ok(false);
            }
            let has_nn = ec.row_count > lf.nnull;
            unsafe { scube_free(&mut ec) };
            if has_nn {
                unsafe { stage_members(tp, &mut g, &[eid], err)? };
            }
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
unsafe fn collect_span_cube(
    tp: &mut TwoScopePlan,
    sc: *mut c_void,
    root: *const SiftScopeL2RootC,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    spans: &[DaySpan],
    period_row: u32,
    month_bucket: i32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe { f2s_pg_phase_visit(PV_TWO_SPAN) };
    let desc = make_collect_desc(tp, period_row, month_bucket);
    unsafe { pg_mcxt_reset(tp.scratch) };
    let mut acc: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
    let mut have = false;
    for &sp in spans {
        let w = if tp.cfg.time_leaf >= 0 {
            window_from_days(sp, tp.cfg.time_unit)
        } else {
            ScopeMonthWindowC::default()
        };
        if w.empty {
            continue;
        }
        if w.ranged && w.has_lo && !w.hi_max && i64::from(w.last) - i64::from(w.first) >= 600 {
            if have {
                unsafe { scube_free(&mut acc) };
            }
            return Ok(false);
        }
        let mut c: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
        let mut inexact = false;
        let has = match unsafe { read_cube(sc, root, key, *q, &w, &mut c, &mut inexact, err) } {
            Ok(h) => h,
            Err(s) => {
                if have {
                    unsafe { scube_free(&mut acc) };
                }
                return Err(s);
            }
        };
        if inexact || (has && !unsafe { sift_rs_two_scope_cube_slots_exact(&c, &desc) }) {
            if has {
                unsafe { scube_free(&mut c) };
            }
            if have {
                unsafe { scube_free(&mut acc) };
            }
            return Ok(false);
        }
        if !has {
            continue;
        }
        if !have {
            acc = c;
            have = true;
        } else {
            let mres = unsafe { scube_merge(&mut acc, &c, err) };
            unsafe { scube_free(&mut c) };
            if let Err(s) = mres {
                unsafe { scube_free(&mut acc) };
                return Err(s);
            }
        }
    }
    if !have {
        return Ok(true);
    }
    let res = if tp.dim_mask != 0 {
        unsafe { collect_dim_groups(tp, sc, &acc, spans, period_row, month_bucket, err) }
    } else {
        unsafe { collect_flat_group(tp, sc, &acc, spans, period_row, month_bucket, err) }
    };
    unsafe { scube_free(&mut acc) };
    res
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn collect_period(
    tp: &mut TwoScopePlan,
    sc: *mut c_void,
    root: *const SiftScopeL2RootC,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    spans: &[DaySpan],
    period_row: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe { f2s_pg_phase_visit(PV_TWO_PERIOD) };
    if !tp.has_month_key {
        return unsafe { collect_span_cube(tp, sc, root, key, q, spans, period_row, 0, err) };
    }
    let mut i = 0usize;
    let nmonths = tp.months.len();
    for &sp in spans {
        let w = window_from_days(sp, tp.cfg.time_unit);
        if w.has_lo {
            i += tp.months[i..].partition_point(|&m| m < w.first);
        }
        while i < nmonths && (!w.ranged || w.hi_max || tp.months[i] <= w.last) {
            let m = tp.months[i];
            i += 1;
            let ms = DaySpan {
                lo: scope_month_first(m) / USECS_PER_DAY,
                hi: (scope_month_first(m + 1) / USECS_PER_DAY) - 1,
            };
            if ms.lo < SIFT_PAG_MONTH_DAY_MIN || ms.hi > SIFT_PAG_MONTH_DAY_MAX {
                return Ok(false);
            }
            let mut ok_d = false;
            let _ = unsafe {
                crate::f2e_f2agg_ffi::preagg_elem_month::plan::sift_agg_preagg_month_start_date(
                    m, &mut ok_d,
                )
            };
            if !ok_d {
                return Ok(false);
            }
            let Some(isect) = intersect_day_spans(spans, &[ms], SIFT_PREAGG_VQUAL_MAX_SPANS) else {
                return Ok(false);
            };
            if !unsafe { collect_span_cube(tp, sc, root, key, q, &isect, period_row, m, err)? } {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
