//! Direct Rust cutover for `src/col/f2/agg/map_preagg_contract.c`
//! backed by `#![forbid(unsafe_code)]` `sift_f2_agg::map_preagg::contract_emit`.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_pg_map_exceeds_budget, sift_pg_map_filter_eq_str, sift_pg_map_load_part_dict,
    sift_pg_map_read_projected, sift_pg_map_where_eq_str,
};
pub(crate) mod plan;
pub(crate) use plan::*;

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_f2_agg::map_preagg::contract_emit::{
    AGG_REFUSE_DERIVED_SHAPE, AGG_REFUSE_NO_MATCHING_CUBE, PlanMapAgg, SAGG_COUNT_ROWS,
    SAGG_COUNT_STAR, SAGG_GROUPING, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND, elem_cube_beats_raw,
    elem_live_probe_work, enum_cube_ready, plan_cube_matches_map_core, select_best_plan_cube,
};
use sift_f2_agg::map_preagg::kmap::{
    enum_aggs_count_only, enum_dict_all_collision_free, enum_hash_collision_free, enum_hash_count,
};

use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::map_abi::{
    CMapBind, CMapPreagg, CMapPreaggPart, CMapPreaggStored, cube_info,
};
use crate::f2e_f2agg_ffi::map_dim_ffi::sift_agg_map_budget_note_reject;
use crate::f2e_f2agg_ffi::map_emit_ffi::part::{
    sift_pg_map_cell_counts_read, sift_pg_map_force_agg, sift_pg_map_gran_live_dirty,
    sift_r3_pg_mcxt_switch,
};
use crate::f2e_f2agg_ffi::map_emit_ffi::{
    CPreaggGranCount, map_budget_dir_rejects_rs, map_build_read_spec_rs, sift_pg_map_cell_count_get,
};
use crate::f2e_f2agg_ffi::map_helpers::map_stored_slot;
use crate::f2e_f2agg_ffi::preagg_cells::CSiftPreaggMeasure;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::f2e_f2agg_ffi::preagg_scope::CSiftPreaggGroupHdr;
use crate::f2e_f2agg_ffi::two_preagg_star_read::CSiftPreaggReadSpec;
use crate::guard::opt_slice;
use crate::r3_f2as_ffi::err_failed;

use crate::f2::storage::abi::consts::SIFT_PAG_WIRE_SOA;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapCubeCoverage {
    pub dim_direct: bool,
    pub cal_aligned: bool,
    pub refuse: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapEnumBindCtx {
    pub nn_col: i32,
    pub nn_meas: i32,
    pub nfilters: i32,
    pub naggs: i32,
    pub elem_col_leaf: *const i32,
    pub agg_kinds: *const u32,
    pub agg_fclause: *const i32,
    pub ev_is_strview: bool,
    pub has_eev: bool,
    pub enum_direct: bool,
    pub enum_group_col: i32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapPartDict {
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const u8,
}

#[inline]
const fn pag_bins_size(cd: &CSiftPreaggCubeDesc) -> usize {
    if cd.bin_meas != 0 { 24 } else { 0 }
}

#[inline]
const fn pag_fact_off(cd: &CSiftPreaggCubeDesc) -> usize {
    144 + (cd.nmeasures as usize) * 48 + pag_bins_size(cd)
}

unsafe fn load_enum_dict<'a>(
    o: *const CSiftF2GranOffer,
    enum_leaf: c_int,
    err: *mut SiftErrBuf,
) -> Option<(&'a [u32], &'a [u8], *const c_void)> {
    let mut dict = CMapPartDict {
        n: 0,
        off: ptr::null(),
        bytes: ptr::null(),
    };
    let mut raw_pd: *const c_void = ptr::null();
    // SAFETY: `sift_pg_map_load_part_dict` is `SIFT_HOST_TRY`-wrapped.
    if !unsafe { sift_pg_map_load_part_dict(o, enum_leaf, &mut dict, &mut raw_pd, err) }
        || err_failed(err)
    {
        return None;
    }
    let nd = dict.n as usize;
    // SAFETY: `dict.off` covers `nd + 1` and `dict.bytes` covers `off[nd]`.
    unsafe {
        let offs = opt_slice(dict.off, nd + 1);
        let blen = offs.get(nd).copied().unwrap_or(0) as usize;
        Some((offs, opt_slice(dict.bytes, blen), raw_pd))
    }
}

/// Evaluates all candidate cubes for `sift_agg_map_preagg_plan_match`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
unsafe fn map_plan_match_cubes_rs(
    actx: &PlanAstCtx,
    cubes: *const CSiftPreaggCubeDesc,
    ncubes: c_int,
    want_kind: u8,
    elem_leaves: *const i32,
    nelem: c_int,
    dims: u64,
    fonly: u64,
    nn_col: c_int,
    plan_aggs: &[PlanMapAgg],
    matched_cube: *mut c_int,
    cov_out: *mut CMapCubeCoverage,
    err: *mut SiftErrBuf,
) -> bool {
    let nc = ncubes.max(0) as usize;
    let ne = nelem.max(0) as usize;
    // SAFETY: caller provides slices matching `nc`, `ne`.
    let (cs, eleaves) = unsafe { (opt_slice(cubes, nc), opt_slice(elem_leaves, ne)) };
    let is_map = want_kind == SIFT_PCUBE_ELEMENTS;

    let mut matched = vec![false; nc];
    let mut refuses = vec![AGG_REFUSE_DERIVED_SHAPE; nc];
    let mut dim_directs = vec![true; nc];
    let mut grains = vec![255u8; nc];
    let mut costs = vec![f64::MAX; nc];

    for (k, cd) in cs.iter().enumerate() {
        if err_failed(err) {
            return false;
        }
        if (cd.flags & SIFT_PCUBE_KIND) != want_kind || (is_map && cd.ndims < 1) {
            refuses[k] = AGG_REFUSE_DERIVED_SHAPE;
            continue;
        }
        let mut dd = true;
        // SAFETY: `actx` and `cd` are live.
        if !unsafe { plan_cube_ast_ok_rs(actx, cd, is_map, &mut dd, err) } {
            if err_failed(err) {
                return false;
            }
            refuses[k] = AGG_REFUSE_DERIVED_SHAPE;
            continue;
        }
        refuses[k] = AGG_REFUSE_NO_MATCHING_CUBE;
        if !plan_cube_matches_map_core(
            &cube_info(cd),
            want_kind,
            eleaves,
            dims,
            fonly,
            nn_col,
            plan_aggs,
        ) {
            continue;
        }
        matched[k] = true;
        dim_directs[k] = dd;
        // SAFETY: `actx` and `cd` are valid.
        let (gr, co) = unsafe { plan_cube_score_rs(actx, k, cd) };
        grains[k] = gr;
        costs[k] = co;
    }

    match select_best_plan_cube(&matched, &refuses, &grains, &costs) {
        Ok(best) => {
            // SAFETY: out pointers checked non-null.
            unsafe {
                if !matched_cube.is_null() {
                    *matched_cube = best as c_int;
                }
                if !cov_out.is_null() {
                    *cov_out = CMapCubeCoverage {
                        dim_direct: dim_directs[best],
                        cal_aligned: true,
                        refuse: 0,
                    };
                }
            }
            true
        }
        Err(refuse) => {
            if !cov_out.is_null() {
                // SAFETY: `cov_out` is writable.
                unsafe { (*cov_out).refuse = refuse };
            }
            false
        }
    }
}

/// Pure Rust equivalent of `sift_agg_map_read_soa_gran`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn map_read_soa_gran_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    gran: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `m`, `o`, `cd`, `gran` valid.
    unsafe {
        let mr = &mut *m;
        let pb = &mr.pb;
        let ce = mr.cur_cache;
        let rel = if !pb.stored.is_null() {
            (*pb.stored.cast::<CMapPreaggStored>()).index
        } else {
            (*o).rel
        };
        let slot = map_stored_slot(pb.record, (*o).g);
        let part_nbytes = if !pb.record.is_null() {
            (*pb.record).part.nbytes
        } else {
            0
        };
        let mut rspec: CSiftPreaggReadSpec = core::mem::zeroed();
        let _ = map_build_read_spec_rs(m, o, cd, &mut rspec, err);
        if err_failed(err) {
            return false;
        }
        let mut dir_rej = false;
        let _ = map_budget_dir_rejects_rs(
            ce,
            rel,
            pb.pp.cast(),
            pb.cube,
            slot,
            &rspec,
            &mut dir_rej,
            err,
        );
        if err_failed(err) || dir_rej {
            return false;
        }
        let mut budget_exceeded = false;
        let mut all_blocks = false;
        let mut wlen = 0u64;
        let mut work = 0.0f64;
        rspec.budget_exceeded = &mut budget_exceeded;
        rspec.slice_wlen = &mut wlen;
        rspec.budget_work = &mut work;
        rspec.budget_all_blocks = &mut all_blocks;
        sift_pg_map_read_projected(rel, pb.pp.cast(), pb.cube, slot, &rspec, gran, err);
        if err_failed(err) {
            return false;
        }
        if budget_exceeded {
            sift_agg_map_budget_note_reject(
                ce,
                part_nbytes,
                wlen,
                work,
                rspec.bound_mask,
                all_blocks,
                pb.has_dist,
            );
            return false;
        }
        true
    }
}

/// Pure Rust equivalent of `sift_agg_map_dense_rejects`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn map_dense_rejects_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    whole_out: *mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    if cd.is_null() {
        return false;
    }
    // SAFETY: `m`, `o`, `cd` valid.
    unsafe {
        let mr = &mut *m;
        let pb = &mr.pb;
        let pp = &*pb.pp.cast::<CMapPreaggPart>();
        let mut rspec: CSiftPreaggReadSpec = core::mem::zeroed();
        let _ = map_build_read_spec_rs(m, o, cd, &mut rspec, err);
        if err_failed(err) {
            return false;
        }
        let whole = pp.wire_layout != SIFT_PAG_WIRE_SOA || rspec.bound_mask == 0;
        if !whole_out.is_null() {
            *whole_out = whole;
        }
        if sift_pg_map_force_agg() || !whole || mr.cur_cache.is_null() || pb.stored.is_null() {
            return false;
        }
        let ce = mr.cur_cache;
        if (*ce).counts.is_null() {
            let st = &*pb.stored.cast::<CMapPreaggStored>();
            let old = sift_r3_pg_mcxt_switch((*ce).cx.cast());
            let cnts = sift_pg_map_cell_counts_read(st.index, pp.part, err);
            sift_r3_pg_mcxt_switch(old);
            if err_failed(err) {
                return false;
            }
            (*ce).counts = cnts;
        }
        let mut gc = CPreaggGranCount {
            ncells: 0,
            min_block_cells: 0,
            prunable_dim_mask: 0,
        };
        if !sift_pg_map_cell_count_get(
            (*ce).counts,
            pb.cube,
            map_stored_slot(pb.record, (*o).g),
            &mut gc,
        ) {
            return false;
        }
        let row_elems = map_row_elems_rs(m, err);
        if err_failed(err) {
            return false;
        }
        let rows = (*o).nrows();
        let cdr = &*cd;
        let total_elems = ((rows as f64) * row_elems) as u64;
        !elem_cube_beats_raw(
            cdr.ndims as usize,
            &cdr.dim_kind,
            gc.ncells,
            total_elems,
            rows,
            pb.has_dist,
        )
    }
}

/// Pure Rust equivalent of `sift_agg_map_live_budget_rejects`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn map_live_budget_rejects_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `m`, `o`, `cd` valid.
    unsafe {
        let mr = &mut *m;
        let pb = &mr.pb;
        let live_dirty = sift_pg_map_gran_live_dirty(
            pb.stored,
            pb.record,
            o,
            pb.cd_att_bloom,
            pb.cd_inputs,
            err,
        );
        if err_failed(err) {
            return false;
        }
        let mut rspec: CSiftPreaggReadSpec = core::mem::zeroed();
        let _ = map_build_read_spec_rs(m, o, cd, &mut rspec, err);
        if err_failed(err) || rspec.max_stored_work <= 0.0 {
            return false;
        }
        let rel = if !pb.stored.is_null() {
            (*pb.stored.cast::<CMapPreaggStored>()).index
        } else {
            (*o).rel
        };
        let slot = map_stored_slot(pb.record, (*o).g);
        let mut dir_rej = false;
        let _ = map_budget_dir_rejects_rs(
            mr.cur_cache,
            rel,
            pb.pp.cast(),
            pb.cube,
            slot,
            &rspec,
            &mut dir_rej,
            err,
        );
        if err_failed(err) {
            return false;
        }
        if dir_rej {
            return true;
        }
        let base_rows = (*o).nrows();
        let live_probe = elem_live_probe_work(base_rows, live_dirty);
        let mut lspec = rspec;
        let mut wlen = 0u64;
        let mut work = 0.0f64;
        let mut all_blocks = false;
        lspec.bound_mask = 0;
        lspec.max_stored_work = (rspec.max_stored_work - live_probe).max(0.001);
        lspec.slice_wlen = &mut wlen;
        lspec.budget_work = &mut work;
        lspec.budget_all_blocks = &mut all_blocks;
        if !sift_pg_map_exceeds_budget(rel, pb.pp.cast(), pb.cube, slot, &lspec, err)
            || err_failed(err)
        {
            return false;
        }
        if work >= rspec.max_stored_work && rspec.bound_mask == 0 {
            let part_nbytes = if !pb.record.is_null() {
                (*pb.record).part.nbytes
            } else {
                0
            };
            sift_agg_map_budget_note_reject(
                mr.cur_cache,
                part_nbytes,
                wlen,
                work,
                0,
                true,
                pb.has_dist,
            );
        }
        true
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn set_pb_enum(
    pb: *mut CMapBind,
    enum_nn: bool,
    enum_where: bool,
    enum_where_hash: u64,
    enum_group_col: c_int,
    enum_dict: *const c_void,
    hashes: Option<&[u64]>,
) {
    // SAFETY: `pb` valid; allocation uses `host_alloc_in` in CurrentMemoryContext.
    unsafe {
        let pbr = &mut *pb;
        pbr.enum_nn = enum_nn;
        if enum_where {
            pbr.enum_where = true;
            pbr.enum_where_hash = enum_where_hash;
        }
        if enum_group_col >= 0 {
            pbr.enum_group_col = enum_group_col;
            pbr.enum_dict = enum_dict;
        }
        if let Some(hs) = hashes
            && !hs.is_empty()
        {
            if pbr.enum_hash.is_null() {
                pbr.enum_hash = host_alloc_in(ptr::null_mut::<HostMemCtx>(), hs.len() * 8, 8, true)
                    .cast::<u64>();
            }
            if !pbr.enum_hash.is_null() {
                ptr::copy_nonoverlapping(hs.as_ptr(), pbr.enum_hash, hs.len());
            }
        }
        pbr.enum_direct = true;
    }
}

/// Direct Rust implementation of `sift_agg_map_enum_{filters,where,group}_bind`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn map_enum_bind_rs(
    mode: u8,
    m: *const CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut CMapBind,
    col: c_int,
    ectx: *const CMapEnumBindCtx,
    err: *mut SiftErrBuf,
) -> bool {
    if o.is_null() || cd.is_null() || ectx.is_null() || m.is_null() || pb.is_null() {
        return false;
    }
    // SAFETY: pointers checked non-null.
    let (mr, or, cdr, ec) = unsafe { (&*m, &*o, &*cd, &*ectx) };
    if ec.enum_direct {
        return false;
    }
    let Some(need_nn) = enum_cube_ready(cdr.flags, cdr.bin_meas, ec.nn_col, ec.nn_meas) else {
        return false;
    };
    let na = ec.naggs.max(0) as usize;
    // SAFETY: `agg_kinds` and `agg_fclause` cover `na`.
    let (kinds, fclauses) = unsafe { (opt_slice(ec.agg_kinds, na), opt_slice(ec.agg_fclause, na)) };
    let enum_leaf = c_int::from(cdr.enum_leaf);

    match mode {
        0 => {
            if ec.nfilters <= 0 || ec.nfilters > 64 {
                return false;
            }
            // SAFETY: `o` valid.
            let Some((offs, bytes, _)) = (unsafe { load_enum_dict(o, enum_leaf, err) }) else {
                return false;
            };
            let mut clause_hash = [0u64; 64];
            for (f, slot) in clause_hash
                .iter_mut()
                .enumerate()
                .take(ec.nfilters as usize)
            {
                let mut sp = ptr::null();
                let mut slen = 0u32;
                // SAFETY: `sift_pg_map_filter_eq_str` is `SIFT_HOST_TRY`-wrapped.
                if !unsafe {
                    sift_pg_map_filter_eq_str(
                        mr.spec.cast(),
                        o,
                        f as c_int,
                        enum_leaf,
                        &mut sp,
                        &mut slen,
                        err,
                    )
                } || err_failed(err)
                {
                    return false;
                }
                // SAFETY: `sp` covers `slen` bytes.
                let val = unsafe { opt_slice(sp, slen as usize) };
                let Some(th) = enum_hash_collision_free(offs, bytes, val) else {
                    return false;
                };
                *slot = th;
            }
            let mut agg_hashes = vec![0u64; na];
            for j in 0..na {
                let fc = fclauses[j];
                if fc > 0 && (fc as usize) <= 64 {
                    agg_hashes[j] = clause_hash[(fc - 1) as usize];
                }
            }
            // SAFETY: `pb` valid.
            unsafe {
                set_pb_enum(pb, need_nn, false, 0, -1, ptr::null(), Some(&agg_hashes));
            }
            true
        }
        1 => {
            if col < 0
                || !enum_aggs_count_only(kinds, SAGG_COUNT_STAR, SAGG_COUNT_ROWS, SAGG_GROUPING)
            {
                return false;
            }
            // SAFETY: `elem_col_leaf` covers `col`.
            let raw_leaf = unsafe { *ec.elem_col_leaf.add(col as usize) };
            // SAFETY: `or.offer_leaf` reads physical leaf mapping.
            if unsafe { or.offer_leaf(raw_leaf) } != enum_leaf {
                return false;
            }
            let mut sp = ptr::null();
            let mut slen = 0u32;
            // SAFETY: `sift_pg_map_where_eq_str` is `SIFT_HOST_TRY`-wrapped.
            if !unsafe { sift_pg_map_where_eq_str(mr.eev, col, &mut sp, &mut slen, err) }
                || err_failed(err)
            {
                return false;
            }
            // SAFETY: `o` valid.
            let Some((offs, bytes, _)) = (unsafe { load_enum_dict(o, enum_leaf, err) }) else {
                return false;
            };
            // SAFETY: `sp` covers `slen` bytes.
            let val = unsafe { opt_slice(sp, slen as usize) };
            let Some(th) = enum_hash_collision_free(offs, bytes, val) else {
                return false;
            };
            // SAFETY: `pb` valid.
            unsafe {
                set_pb_enum(pb, need_nn, true, th, -1, ptr::null(), None);
            }
            true
        }
        2 => {
            if ec.enum_group_col >= 0
                || ec.has_eev
                || ec.nfilters > 0
                || !ec.ev_is_strview
                || col < 0
                || !enum_aggs_count_only(kinds, SAGG_COUNT_STAR, SAGG_COUNT_ROWS, SAGG_GROUPING)
            {
                return false;
            }
            // SAFETY: `elem_col_leaf` covers `col`.
            let raw_leaf = unsafe { *ec.elem_col_leaf.add(col as usize) };
            // SAFETY: `or.offer_leaf` reads physical leaf mapping.
            if unsafe { or.offer_leaf(raw_leaf) } != enum_leaf {
                return false;
            }
            // SAFETY: `o` valid.
            let Some((offs, bytes, raw_pd)) = (unsafe { load_enum_dict(o, enum_leaf, err) }) else {
                return false;
            };
            if !enum_dict_all_collision_free(offs, bytes) {
                return false;
            }
            // SAFETY: `pb` valid.
            unsafe {
                set_pb_enum(pb, need_nn, false, 0, col, raw_pd, None);
            }
            true
        }
        _ => false,
    }
}

/// Pure Rust equivalent of `sift_agg_map_enum_hash_count`.
///
/// # Safety
/// `cd` and `grp` must be valid pointers to a per-fact enum cube cell.
pub(crate) unsafe fn sift_agg_map_enum_hash_count(
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    th: u64,
    enum_nn: bool,
) -> u64 {
    if cd.is_null() || grp.is_null() {
        return 0;
    }
    // SAFETY: `cd` and `grp` are valid and hold per-fact enum section.
    unsafe {
        let cdr = &*cd;
        let base = grp.cast::<u8>();
        let enum_off = pag_fact_off(cdr) + 8 + (cdr.nmeasures as usize) * 48 + pag_bins_size(cdr);
        let hashes = &*base.add(enum_off).cast::<[u64; 4]>();
        let cnts = &*base.add(enum_off + 32).cast::<[u32; 4]>();
        let nn = if enum_nn {
            Some(&*base.add(enum_off + 48).cast::<[u32; 4]>())
        } else {
            None
        };
        enum_hash_count(hashes, cnts, nn, th)
    }
}

/// Pure Rust equivalent of `sift_agg_map_enum_count`.
///
/// # Safety
/// `pb`, `cd`, and `grp` must be valid pointers.
pub(crate) unsafe fn map_enum_count_rs(
    pb: *const CMapBind,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    j: c_int,
) -> u64 {
    if pb.is_null() || cd.is_null() || grp.is_null() {
        return 0;
    }
    // SAFETY: pointers checked non-null.
    unsafe {
        let pbr = &*pb;
        if j < 0 {
            if pbr.enum_nn && pbr.nn_meas >= 0 {
                let pm = grp
                    .cast::<u8>()
                    .add(144 + (pbr.nn_meas as usize) * 48)
                    .cast::<CSiftPreaggMeasure>();
                (*pm).count_nonnull
            } else {
                (*grp).row_count
            }
        } else {
            let th = *pbr.enum_hash.add(j as usize);
            sift_agg_map_enum_hash_count(cd, grp, th, pbr.enum_nn)
        }
    }
}

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::sift_pg_map_elem_eval_open;
