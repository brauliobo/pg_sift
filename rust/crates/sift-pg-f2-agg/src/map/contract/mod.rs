use crate::leaf::ops::{sift_pg_map_filter_eq_str, sift_pg_map_load_part_dict, sift_pg_map_where_eq_str};
pub(crate) use crate::preagg::cells::view::StoredCell;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::preagg::types::SiftPreaggReadSpec;
use sift_pg_f2_storage::storage::preagg::v2_read::section::PreaggSection;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
pub(crate) mod plan;
pub(crate) mod single_key;
use crate::common::err_failed;
use crate::map::abi::{CMapBind, CMapPreagg, cube_info};
use crate::map::dim::sift_agg_map_budget_note_reject;
use crate::map::emit::part::{sift_pg_map_cell_counts_read, sift_pg_map_force_agg};
use crate::map::emit::{
    CPreaggGranCount, map_budget_dir_rejects_rs, map_build_read_spec_rs, sift_pg_map_cell_count_get,
};
use crate::map_helpers::map_stored_slot;
use crate::preagg::elem::dicts::sift_agg_preagg_find_meas;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;

use core::ffi::c_int;
use core::ptr;
pub(crate) use plan::*;
use sift_abi::SiftErrBuf;
use sift_abi::agg::SVEC_STRVIEW;
use sift_f2_agg::bound_agg::BoundAgg;
use sift_f2_agg::map_preagg::contract_emit::{
    AGG_REFUSE_DERIVED_SHAPE, AGG_REFUSE_NO_MATCHING_CUBE, PlanMapAgg, SAGG_COUNT_ROWS, SAGG_COUNT_STAR, SAGG_GROUPING,
    SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND, elem_cube_beats_raw_masked, elem_live_probe_work, enum_cube_ready,
    plan_cube_matches_map_core, select_best_plan_cube, single_key_map_indexqual_to_where,
    single_key_map_resolve_val_type, single_key_map_vread_for_typid,
};
use sift_f2_agg::map_preagg::kmap::{enum_dict_all_collision_free, enum_hash_collision_free, enum_hash_count};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::McxtOps;
use sift_pg_f2_storage::storage::abi::consts::SIFT_PAG_WIRE_SOA;
use sift_pg_f2_storage::storage::store::types_scan::CSiftPartDict;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapCubeCoverage {
    pub dim_direct: bool,
    pub cal_aligned: bool,
    pub refuse: u32,
}
unsafe fn load_enum_dict<'a>(
    o: &GranuleOffer<'_>,
    enum_leaf: c_int,
) -> Result<Option<(&'a [u32], &'a [u8], &'a CSiftPartDict)>, sift_host::SiftError> {
    unsafe {
        let Some(dict) = sift_pg_map_load_part_dict(o, enum_leaf)? else {
            return Ok(None);
        };
        let nd = dict.n as usize;
        let offs = opt_slice(dict.off, nd + 1);
        let blen = offs.get(nd).copied().unwrap_or(0) as usize;
        Ok(Some((offs, opt_slice(dict.bytes.cast(), blen), dict)))
    }
}
unsafe fn map_plan_match_cubes_rs(
    actx: &PlanAstCtx,
    cubes: &[CSiftPreaggCubeDesc],
    ncubes: c_int,
    want_kind: u8,
    elem_leaves: &[i32],
    nelem: c_int,
    dims: u64,
    fonly: u64,
    nn_col: c_int,
    plan_aggs: &[PlanMapAgg],
    matched_cube: *mut c_int,
    cov_out: *mut CMapCubeCoverage,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let nc = (ncubes.max(0) as usize).min(cubes.len());
        let ne = (nelem.max(0) as usize).min(elem_leaves.len());
        let (cs, eleaves) = (&cubes[..nc], &elem_leaves[..ne]);
        let is_map = want_kind == SIFT_PCUBE_ELEMENTS;
        let mut matched = vec![false; nc];
        let mut refuses = vec![AGG_REFUSE_DERIVED_SHAPE; nc];
        let mut dim_directs = vec![true; nc];
        let mut grains = vec![255u8; nc];
        let mut costs = vec![f64::MAX; nc];
        for (k, cd) in cs.iter().enumerate() {
            if (cd.flags & SIFT_PCUBE_KIND) != want_kind || (is_map && cd.ndims < 1) {
                refuses[k] = AGG_REFUSE_DERIVED_SHAPE;
                continue;
            }
            let mut dd = true;
            if !plan_cube_ast_ok_rs(actx, cd, is_map, &mut dd)? {
                refuses[k] = AGG_REFUSE_DERIVED_SHAPE;
                continue;
            }
            refuses[k] = AGG_REFUSE_NO_MATCHING_CUBE;
            if !plan_cube_matches_map_core(&cube_info(cd), want_kind, eleaves, dims, fonly, nn_col, plan_aggs) {
                continue;
            }
            matched[k] = true;
            dim_directs[k] = dd;
            let (gr, co) = plan_cube_score_rs(actx, k, cd);
            grains[k] = gr;
            costs[k] = co;
        }
        Ok(match select_best_plan_cube(&matched, &refuses, &grains, &costs) {
            Ok(best) => {
                sift_pg_base::guard::write_opt(matched_cube, best as i32);
                if !cov_out.is_null() {
                    *cov_out = CMapCubeCoverage { dim_direct: dim_directs[best], cal_aligned: true, refuse: 0 };
                }
                true
            }
            Err(refuse) => {
                if !cov_out.is_null() {
                    (*cov_out).refuse = refuse;
                }
                false
            }
        })
    }
}
pub(crate) unsafe fn map_read_soa_gran_rs(
    mr: &mut CMapPreagg<'_>,
    or: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    gran: &mut CPreaggGran,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut rspec: SiftPreaggReadSpec = FromZeros::new_zeroed();
        map_build_read_spec_rs(mr, or, cd, &mut rspec)?;
        let (pb, ce) = (&mr.pb, mr.cur_cache);
        let rel = if !pb.stored.is_null() { (*pb.stored).index } else { or.rel() };
        let slot = map_stored_slot(pb.record.as_ref(), or.g());
        let part_nbytes = pb.record.as_ref().map_or(0, |r| r.part.nbytes);
        let dir_rej = map_budget_dir_rejects_rs(ce, rel, pb.pp.cast(), pb.cube, slot, &rspec)?;
        if dir_rej {
            return Ok(false);
        }
        let (mut budget_exceeded, mut all_blocks, mut wlen) = (false, false, 0u64);
        let mut work = 0.0f64;
        rspec.budget_exceeded = &mut budget_exceeded;
        rspec.slice_wlen = &mut wlen;
        rspec.budget_work = &mut work;
        rspec.budget_all_blocks = &mut all_blocks;
        let read = PreaggSection::new(rel, pb.pp.cast()).granule(pb.cube, slot, true, Some(&rspec));
        *gran = read?;
        if budget_exceeded {
            sift_agg_map_budget_note_reject(ce, part_nbytes, wlen, work, rspec.bound_mask, all_blocks, pb.has_dist);
            return Ok(false);
        }
        Ok(true)
    }
}
pub(crate) unsafe fn map_dense_rejects_rs(
    mr: &mut CMapPreagg<'_>,
    or: &GranuleOffer<'_>,
    cdr: &CSiftPreaggCubeDesc,
    whole_out: &mut bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut rspec: SiftPreaggReadSpec = FromZeros::new_zeroed();
        map_build_read_spec_rs(mr, or, cdr, &mut rspec)?;
        let pb = &mr.pb;
        let pp = &*pb.pp;
        let whole = pp.wire_layout != SIFT_PAG_WIRE_SOA || rspec.bound_mask == 0;
        *whole_out = whole;
        if sift_pg_map_force_agg() || !whole || mr.cur_cache.is_null() || pb.stored.is_null() {
            return Ok(false);
        }
        let Some(ce) = mr.cur_cache.as_mut() else {
            return Ok(false);
        };
        if ce.counts.is_null() {
            let st = &*pb.stored;
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ce.cx.cast());
            let cnts = sift_pg_map_cell_counts_read(st.index, pp.part.cast())?;
            drop(_old_mcxt);
            ce.counts = cnts;
        }
        let mut gc = CPreaggGranCount { ncells: 0, min_block_cells: 0, prunable_dim_mask: 0 };
        if !sift_pg_map_cell_count_get(ce.counts, pb.cube, map_stored_slot(pb.record.as_ref(), or.g()), &mut gc) {
            return Ok(false);
        }
        let row_elems = map_row_elems_rs(mr)?;
        let rows = or.nrows();
        let total_elems = ((rows as f64) * row_elems) as u64;
        Ok(!elem_cube_beats_raw_masked(
            cdr.ndims as usize,
            &cdr.dim_kind,
            rspec.dim_mask | rspec.bound_mask,
            gc.ncells,
            total_elems,
            rows,
            pb.has_dist,
        ))
    }
}
pub(crate) unsafe fn map_live_budget_rejects_rs(
    mr: &mut CMapPreagg<'_>,
    or: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let live_dirty = crate::map::bound::map_gran_live_dirty_or_err(&mr.pb, or)?;
        let mut rspec: SiftPreaggReadSpec = FromZeros::new_zeroed();
        map_build_read_spec_rs(mr, or, cd, &mut rspec)?;
        let pb = &mr.pb;
        if rspec.max_stored_work <= 0.0 {
            return Ok(false);
        }
        let rel = if !pb.stored.is_null() { (*pb.stored).index } else { or.rel() };
        let slot = map_stored_slot(pb.record.as_ref(), or.g());
        let dir_rej = map_budget_dir_rejects_rs(mr.cur_cache, rel, pb.pp.cast(), pb.cube, slot, &rspec)?;
        if dir_rej {
            return Ok(true);
        }
        let base_rows = or.nrows();
        let live_probe = elem_live_probe_work(base_rows, live_dirty);
        let mut lspec = rspec;
        let (mut wlen, mut work, mut all_blocks) = (0u64, 0.0f64, false);
        lspec.bound_mask = 0;
        lspec.max_stored_work = (rspec.max_stored_work - live_probe).max(0.001);
        lspec.slice_wlen = &mut wlen;
        lspec.budget_work = &mut work;
        lspec.budget_all_blocks = &mut all_blocks;
        let exceeds = PreaggSection::new(rel, pb.pp.cast()).exceeds_budget(pb.cube, slot, &lspec);
        if !exceeds? {
            return Ok(false);
        }
        if work >= rspec.max_stored_work && rspec.bound_mask == 0 {
            let part_nbytes = pb.record.as_ref().map_or(0, |r| r.part.nbytes);
            sift_agg_map_budget_note_reject(mr.cur_cache, part_nbytes, wlen, work, 0, true, pb.has_dist);
        }
        Ok(true)
    }
}
/// Whether the few values that the cells of `cd` count can answer the run, and whether they must count the rows with a
/// measure.
unsafe fn enum_needs_measure(
    mr: &CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    pb: &CMapBind,
) -> Option<bool> {
    if pb.enum_direct {
        return None;
    }
    let nn_meas = if mr.nn_col >= 0 {
        unsafe { sift_agg_preagg_find_meas(cd, o.leaf(mr.run.ext().elem.col_leaf[mr.nn_col as usize])) }
    } else {
        -1
    };
    enum_cube_ready(cd.flags, cd.bin_meas, mr.nn_col, nn_meas)
}
fn only_counts_rows(mr: &CMapPreagg<'_>) -> bool {
    mr.run.aggs().iter().all(|a| matches!(a.kind, SAGG_COUNT_STAR | SAGG_COUNT_ROWS | SAGG_GROUPING))
}
fn reads_enum_leaf(mr: &CMapPreagg<'_>, o: &GranuleOffer<'_>, cd: &CSiftPreaggCubeDesc, col: c_int) -> bool {
    o.leaf(mr.run.ext().elem.col_leaf[col as usize]) == c_int::from(cd.enum_leaf)
}
/// Answers each filter `value = 'text'` from the few values that the cells count.
pub(crate) unsafe fn bind_enum_filters(
    mr: &CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    pb: &mut CMapBind,
    aggs: &mut [BoundAgg],
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let spec = mr.run.spec();
        let enum_leaf = c_int::from(cd.enum_leaf);
        let Some(need_nn) = enum_needs_measure(mr, o, cd, pb).filter(|_| (1..=64).contains(&spec.nfilters)) else {
            return Ok(false);
        };
        let Some((offs, bytes, _)) = load_enum_dict(o, enum_leaf)? else {
            return Ok(false);
        };
        let mut clause_hash = [0u64; 64];
        for (f, slot) in clause_hash.iter_mut().enumerate().take(spec.nfilters as usize) {
            let text = sift_pg_map_filter_eq_str(spec, o, f as i32, enum_leaf)?;
            let Some(hash) = text.and_then(|text| enum_hash_collision_free(offs, bytes, text)) else {
                return Ok(false);
            };
            *slot = hash;
        }
        for (agg, a) in aggs.iter_mut().zip(mr.run.aggs()) {
            agg.enum_hash = if (1..=64).contains(&a.fclause) { clause_hash[(a.fclause - 1) as usize] } else { 0 };
        }
        (pb.enum_direct, pb.enum_nn) = (true, need_nn);
        Ok(true)
    }
}
/// Answers `WHERE value = 'text'` from the few values that the cells count.
pub(crate) unsafe fn bind_enum_where(
    mr: &CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    pb: &mut CMapBind,
    col: c_int,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let Some(need_nn) = enum_needs_measure(mr, o, cd, pb).filter(|_| only_counts_rows(mr)) else {
            return Ok(false);
        };
        if !reads_enum_leaf(mr, o, cd, col) {
            return Ok(false);
        }
        let Some(text) = sift_pg_map_where_eq_str(mr.eev, col)? else {
            return Ok(false);
        };
        let Some((offs, bytes, _)) = load_enum_dict(o, c_int::from(cd.enum_leaf))? else {
            return Ok(false);
        };
        let Some(hash) = enum_hash_collision_free(offs, bytes, text) else {
            return Ok(false);
        };
        (pb.enum_direct, pb.enum_nn) = (true, need_nn);
        (pb.enum_where, pb.enum_where_hash) = (true, hash);
        Ok(true)
    }
}
/// Answers `GROUP BY value` from the few values that the cells count.
pub(crate) unsafe fn bind_enum_group(
    mr: &CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    pb: &mut CMapBind,
    col: c_int,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let Some(need_nn) = enum_needs_measure(mr, o, cd, pb).filter(|_| only_counts_rows(mr)) else {
            return Ok(false);
        };
        if pb.enum_group_col >= 0 || mr.ev[col as usize].ty() != SVEC_STRVIEW || !reads_enum_leaf(mr, o, cd, col) {
            return Ok(false);
        }
        let Some((offs, bytes, dict)) = load_enum_dict(o, c_int::from(cd.enum_leaf))? else {
            return Ok(false);
        };
        if !enum_dict_all_collision_free(offs, bytes) {
            return Ok(false);
        }
        (pb.enum_direct, pb.enum_nn) = (true, need_nn);
        (pb.enum_group_col, pb.enum_dict) = (col, ptr::from_ref(dict).cast());
        Ok(true)
    }
}
pub(crate) fn sift_agg_map_enum_hash_count(cell: StoredCell<'_>, th: u64, enum_nn: bool) -> u64 {
    let values = cell.values();
    enum_hash_count(&values.hash, &values.rows, enum_nn.then(|| cell.values_with_measure()).as_ref(), th)
}
pub(crate) fn map_enum_count(pb: &CMapBind, cell: StoredCell<'_>, filtered: Option<&BoundAgg>) -> u64 {
    if let Some(agg) = filtered {
        sift_agg_map_enum_hash_count(cell, agg.enum_hash, pb.enum_nn)
    } else if pb.enum_nn && pb.nn_meas >= 0 {
        cell.measure(pb.nn_meas).count_nonnull
    } else {
        cell.row_count
    }
}
pub(crate) use crate::leaf::ops::sift_pg_map_elem_eval_open;

struct SingleKeyFilterMutCtx {
    orig_spec: *const sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec,
    val_jleaf: c_int,
    target_jmember: c_int,
}

#[inline]
fn col_is_single_key_val(c: &sift_pg_agg_exec::expr_str::CSiftAggCol, val_jleaf: c_int, target_jmember: c_int) -> bool {
    c.src == sift_pg_base::abi::SAGG_SRC_ATTR
        && c.derive == 0
        && !c.jtype
        && c.jleaf == val_jleaf
        && c.jmember == target_jmember
}

#[inline]
fn elem_val_col(typid: u32) -> sift_pg_agg_exec::expr_str::CSiftAggCol {
    sift_pg_agg_exec::expr_str::CSiftAggCol {
        attno: sift_pg_base::abi::consts::SIFT_AGG_ELEM_VATT + 1,
        typid,
        scale: if typid == sift_abi::pg::NUMERICOID { sift_pg_base::abi::consts::SIFT_AGG_SCALE_DATUM } else { 0 },
        collid: 0,
        src: crate::consts::SAGG_SRC_ELEM,
        dim: 0,
        slot: 1,
        derive: 0,
        jleaf: 0,
        jmember: 0,
        jtype: false,
        jsonb_cast: false,
        jint: false,
    }
}

unsafe fn single_key_member_bytes(
    spec: *const sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec,
    jmember: c_int,
) -> Option<Vec<u8>> {
    if jmember <= 0 {
        return None;
    }
    unsafe {
        let mp =
            sift_pg_f2_storage::storage::leaf::preaggregate::AggMemberPath::new(jmember, crate::common::host_arg(spec))
                .query();
        let path = mp.arg0;
        if path.is_null() {
            return None;
        }
        let plen = crate::map::emit::part::sift_pg_map_list_len(path.cast());
        let out = if plen == 1 {
            let elem = crate::map::dim::init::sift_pg_map_list_nth(path.cast(), 0);
            let sv = sift_pg_f2_storage::storage::leaf::primitives::StrVal::new(elem.cast()).query();
            if sv.arg0.is_null() {
                None
            } else {
                let bytes = core::ffi::CStr::from_ptr(sv.arg0.cast()).to_bytes();
                (!bytes.is_empty()).then(|| bytes.to_vec())
            }
        } else {
            None
        };
        crate::map::dim::sift_pg_map_list_free(path.cast());
        out
    }
}

unsafe extern "C" fn single_key_filter_mut_cb(
    n: *mut sift_abi::PgNode,
    ctx: *mut SingleKeyFilterMutCtx,
    st: *mut sift_abi::SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut sift_abi::PgNode {
    use sift_pg_agg_plan::plan::unnest::host::{UNNEST_TAG_VAR, cb_finish, make_var, mutator_recurse, node_inspect};
    unsafe {
        let body = || -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
            if n.is_null() {
                return Ok(ptr::null_mut());
            }
            let ni = node_inspect(n.cast())?;
            if ni.tag == UNNEST_TAG_VAR {
                let mc = &*ctx;
                let col = sift_pg_f2_scope::scope::unnest::run::host::sift_agg_spec_vatt_col(
                    mc.orig_spec,
                    ni.i32s[1],
                    ni.u32s[0],
                    0,
                );
                if col_is_single_key_val(&col, mc.val_jleaf, mc.target_jmember) {
                    return make_var(
                        ni.i32s[0] as u32,
                        sift_pg_base::abi::consts::SIFT_AGG_ELEM_VATT + 1,
                        ni.u32s[0],
                        ni.i32s[3],
                        ni.u32s[1],
                        ni.i32s[2] as u32,
                    );
                }
                return Ok(n);
            }
            mutator_recurse(n.cast(), (single_key_filter_mut_cb as *mut u8).cast(), ctx.cast())
        };
        cb_finish(body, n.cast(), st, err)
    }
}

/// Execution-time bridge for a non-unnest `SingleKeyMapSpec` query whose planner selected a
/// matching `unnest = 'col.*'` map preagg (e.g., Q09 `ratings ->> 'overall'` on
/// `reviews_ratings_day_preagg`). Synthesizes an equivalent `SAGG_E_EACH_TEXT` spec with
/// `elem_where` (`key = '<member>'`) in the current per-source memory context so `unnest_run`
/// routes through `sift_rs_map_preagg_try_granule` while preserving exact raw-fallback parity.
pub unsafe fn sift_pg_map_single_key_bridge_spec(
    spec: *const sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) -> *const sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec {
    use sift_abi::agg::{SAGG_V_RAW, SCMP_EQ};
    use sift_abi::pg::{JSONBOID, TEXTOID};
    use sift_pg_agg_exec::abi::spec::{CSiftAggExt, CSiftAggSpec, CSiftAggXElem};
    use sift_pg_agg_exec::expr_str::CSiftAggCol;
    use sift_pg_agg_plan::plan::abi::unnest::SAGG_V_TEXT;
    use sift_pg_agg_plan::plan::consts::SAGG_E_EACH_TEXT;
    use sift_pg_agg_plan::plan::unnest::path_filter::unnest_cmp_pred_inner;

    if spec.is_null() || heap.is_null() || index.is_null() {
        return ptr::null();
    }
    unsafe {
        let sr = &*spec;
        if sr.derived_preagg == 0 || sr.jmembers.is_null() || (!sr.ext.is_null() && (*sr.ext).unnest) {
            return ptr::null();
        }
        let mut err = SiftErrBuf::zero();
        let mut first = ptr::null();
        let schema = crate::common::or_err(
            &mut err,
            crate::map::dim::init::sift_pg_map_host_schema(index.cast(), false, false, &mut first),
            ptr::null(),
        );
        if err_failed(&err) || schema.is_null() {
            return ptr::null();
        }
        let Some(sk) = crate::common::or_err(&mut err, detect_single_key_map_spec(spec, schema), None) else {
            return ptr::null();
        };
        if err_failed(&err) {
            return ptr::null();
        }
        if !crate::common::or_err(
            &mut err,
            crate::map::bind::map_preagg_oid_matches_group_leaf(
                heap,
                index,
                sr.derived_preagg,
                sr.fact_quals,
                schema,
                sk.group_leaf,
            ),
            false,
        ) || err_failed(&err)
        {
            return ptr::null();
        }
        let Some(key_bytes) = single_key_member_bytes(spec, sk.jmember) else {
            return ptr::null();
        };
        let val_jleaf = sk.value_leaf + 1;
        let nfcols = (sr.nfcols.max(0) as usize).min(sr.fcol.len());
        let mut val_attno: c_int = 0;
        let mut ref_typids: Vec<u32> = Vec::new();
        let mut collect_ref = |c: &CSiftAggCol| -> bool {
            if !col_is_single_key_val(c, val_jleaf, sk.jmember) {
                return true;
            }
            if c.attno <= 0 || (val_attno > 0 && val_attno != c.attno) {
                return false;
            }
            val_attno = c.attno;
            ref_typids.push(c.typid);
            true
        };
        for a in &*sr.calls {
            if !collect_ref(&a.arg) {
                return ptr::null();
            }
        }
        for fc in &sr.fcol[..nfcols] {
            if !collect_ref(fc) {
                return ptr::null();
            }
        }
        for k in &*sr.keys {
            if !collect_ref(k) {
                return ptr::null();
            }
        }
        if val_attno <= 0 {
            return ptr::null();
        }
        let Some(val_typid) = single_key_map_resolve_val_type(&ref_typids, TEXTOID) else {
            return ptr::null();
        };
        let mut td = sift_pg_f2_storage::storage::leaf::primitives::CstringToText::new(
            key_bytes.len() as c_int,
            crate::common::host_arg(key_bytes.as_ptr()),
        );
        if td.call(&mut err) != sift_abi::SiftStatus::Ok || err_failed(&err) {
            return ptr::null();
        }
        let text_datum = td.value0;
        let Ok(pred) = unnest_cmp_pred_inner(0, TEXTOID, SCMP_EQ, text_datum) else {
            return ptr::null();
        };
        let elem_where = crate::common::or_err(
            &mut err,
            crate::leaf::ops::sift_pg_map_list_append(ptr::null_mut(), pred.cast()),
            ptr::null_mut(),
        );
        if err_failed(&err) || elem_where.is_null() {
            return ptr::null();
        }

        use sift_pg_base::pg::{error::callback_result, mem::alloc_typed};
        let new_ext = callback_result(alloc_typed::<CSiftAggExt>(1, true));
        let new_spec = callback_result(alloc_typed::<CSiftAggSpec>(1, true));
        if new_ext.is_null() || new_spec.is_null() {
            return ptr::null();
        }
        let (ne, ns) = (&mut *new_ext, &mut *new_spec);
        if !sr.ext.is_null() {
            *ne = *sr.ext;
        }
        ne.unnest = true;
        ne.elem = CSiftAggXElem::zero();
        ne.elem.r#fn = SAGG_E_EACH_TEXT;
        ne.elem.attno = val_attno;
        ne.elem.r#type = JSONBOID;
        ne.elem.group_leaf = sk.group_leaf;
        ne.elem.ncols = 2;
        ne.elem.col_leaf[0] = sk.key_leaf;
        ne.elem.col_leaf[1] = sk.value_leaf;
        ne.elem.col_type[0] = TEXTOID;
        ne.elem.col_type[1] = val_typid;
        ne.elem.vread = single_key_map_vread_for_typid(val_typid, TEXTOID, SAGG_V_RAW, SAGG_V_TEXT);
        ne.elem_where = elem_where.cast();

        *ns = *sr;
        ns.ext = new_ext;
        ns.jmembers = ptr::null_mut();

        let context = sift_pg_base::pg::McxtRef::from_raw(ptr::null_mut());
        let Ok(new_calls) = context.alloc_slice(&sr.calls) else {
            return ptr::null();
        };
        for a in &mut *new_calls {
            if col_is_single_key_val(&a.arg, val_jleaf, sk.jmember) {
                a.arg = elem_val_col(a.arg.typid);
            }
        }
        let Ok(new_calls) = sift_pg_base::abi::counted::CountedArray::from_raw(new_calls.as_ptr(), new_calls.len())
        else {
            return ptr::null();
        };
        ns.calls = new_calls;
        let Ok(new_keys) = context.alloc_slice(&sr.keys) else {
            return ptr::null();
        };
        for k in &mut *new_keys {
            if col_is_single_key_val(k, val_jleaf, sk.jmember) {
                *k = elem_val_col(k.typid);
            }
        }
        let Ok(new_keys) = sift_pg_base::abi::counted::CountedArray::from_raw(new_keys.as_ptr(), new_keys.len()) else {
            return ptr::null();
        };
        ns.keys = new_keys;
        for fc in &mut ns.fcol[..nfcols] {
            if col_is_single_key_val(fc, val_jleaf, sk.jmember) {
                *fc = elem_val_col(fc.typid);
            }
        }
        if !ns.indexqual.is_null() {
            let mut cl: sift_pg_agg_exec::filter_eval::CSiftClause = FromZeros::new_zeroed();
            let cx = sift_pg_agg_plan::plan::unnest::host::mcxt_current().map(|p| p.cast()).unwrap_or(ptr::null_mut());
            let clause_bound = sift_pg_agg_plan::plan::s1::exports::sift_agg_clause_make(
                PgRef::from_raw(cx),
                PgRef::from_raw(ns.indexqual.cast()),
                PgRef::from_raw((ns as *mut CSiftAggSpec).cast()),
                PgRef::from_raw(ptr::addr_of_mut!(cl).cast()),
                None,
            );
            let cur_nfcols = (ns.nfcols.max(0) as usize).min(ns.fcol.len());
            let np = (cl.npred.max(0) as usize).min(cl.pred.len());
            let mut pred_srcs = Vec::with_capacity(np);
            for p in &cl.pred[..np] {
                let v = p.vec as usize;
                if v < cur_nfcols {
                    pred_srcs.push(ns.fcol[v].src);
                } else {
                    pred_srcs.push(u32::MAX);
                }
            }
            match single_key_map_indexqual_to_where(
                true,
                !ne.r#where.is_null(),
                clause_bound,
                &pred_srcs,
                sift_pg_base::abi::SAGG_SRC_ATTR,
            ) {
                Ok(true) => {
                    ne.r#where = ns.indexqual.cast();
                    ns.indexqual = ptr::null_mut();
                }
                Ok(false) => {}
                Err(()) => {
                    return ptr::null();
                }
            }
        }
        if sr.nfilters > 0 && !sr.filter.is_null() {
            let mut mctx = SingleKeyFilterMutCtx { orig_spec: spec, val_jleaf, target_jmember: sk.jmember };
            let mut mst = sift_abi::SiftStatus::Ok;
            let mut merr = SiftErrBuf::zero();
            let new_filter =
                single_key_filter_mut_cb(sr.filter.cast(), ptr::addr_of_mut!(mctx).cast(), &mut mst, &mut merr);
            if mst != sift_abi::SiftStatus::Ok || err_failed(&merr) || new_filter.is_null() {
                return ptr::null();
            }
            ns.filter = new_filter.cast();
        }

        let eev = crate::common::or_err(&mut err, sift_pg_map_elem_eval_open(ne.elem_where.cast()), ptr::null_mut());
        if err_failed(&err) || eev.is_null() {
            return ptr::null();
        }
        let mut dims = 0u64;
        if !crate::common::or_err(&mut err, map_preagg_spec_ok_rs(new_spec, eev, &mut dims), false) || err_failed(&err)
        {
            return ptr::null();
        }
        new_spec
    }
}
