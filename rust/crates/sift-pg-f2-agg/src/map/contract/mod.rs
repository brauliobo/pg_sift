pub(crate) use crate::leaf::ops::{
    sift_pg_map_exceeds_budget, sift_pg_map_filter_eq_str, sift_pg_map_load_part_dict,
    sift_pg_map_read_projected, sift_pg_map_where_eq_str,
};
use sift_pg_base::zero::FromZeros;
pub(crate) mod plan;
use crate::common::{err_failed, host_alloc_in};
use crate::map::abi::{CMapBind, CMapPreagg, CMapPreaggPart, CMapPreaggStored, cube_info};
use crate::map::dim::sift_agg_map_budget_note_reject;
use crate::map::emit::part::{
    sift_pg_map_cell_counts_read, sift_pg_map_force_agg, sift_pg_map_gran_live_dirty,
    sift_r3_pg_mcxt_switch,
};
use crate::map::emit::{
    CPreaggGranCount, MapBudgetDirRejectsRsArgs, map_budget_dir_rejects_rs, map_build_read_spec_rs,
    sift_pg_map_cell_count_get,
};
use crate::map_helpers::map_stored_slot;
use crate::preagg::cells::CSiftPreaggMeasure;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::scope::CSiftPreaggGroupHdr;
use crate::two::star_read::CSiftPreaggReadSpec;
use core::ffi::{c_int, c_void};
use core::ptr;
pub(crate) use plan::*;
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_f2_agg::map_preagg::contract_emit::{
    AGG_REFUSE_DERIVED_SHAPE, AGG_REFUSE_NO_MATCHING_CUBE, PlanMapAgg, SAGG_COUNT_ROWS,
    SAGG_COUNT_STAR, SAGG_GROUPING, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND,
    elem_cube_beats_raw_masked, elem_live_probe_work, enum_cube_ready, plan_cube_matches_map_core,
    select_best_plan_cube, single_key_map_indexqual_to_where, single_key_map_resolve_val_type,
    single_key_map_vread_for_typid,
};
use sift_f2_agg::map_preagg::kmap::{
    enum_aggs_count_only, enum_dict_all_collision_free, enum_hash_collision_free, enum_hash_count,
};
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::storage::abi::consts::SIFT_PAG_WIRE_SOA;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapCubeCoverage {
    pub dim_direct: bool,
    pub cal_aligned: bool,
    pub refuse: u32,
}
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
#[derive(Copy, Clone, Debug)]
pub struct CMapPartDict {
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const u8,
}
unsafe fn load_enum_dict<'a>(
    o: *const CSiftF2GranOffer,
    enum_leaf: c_int,
    err: *mut SiftErrBuf,
) -> Option<(&'a [u32], &'a [u8], *const c_void)> {
    unsafe {
        let mut dict = CMapPartDict {
            n: 0,
            off: ptr::null(),
            bytes: ptr::null(),
        };
        let mut raw_pd = ptr::null();
        if !sift_pg_map_load_part_dict(o, enum_leaf, &mut dict, &mut raw_pd, err) || err_failed(err)
        {
            return None;
        }
        let nd = dict.n as usize;
        let offs = opt_slice(dict.off, nd + 1);
        let blen = offs.get(nd).copied().unwrap_or(0) as usize;
        Some((offs, opt_slice(dict.bytes, blen), raw_pd))
    }
}
pub(crate) struct MapPlanMatchCubesRsArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) actx: &'a0 PlanAstCtx,
    pub(crate) cubes: &'a1 [CSiftPreaggCubeDesc],
    pub(crate) ncubes: c_int,
    pub(crate) want_kind: u8,
    pub(crate) elem_leaves: &'a2 [i32],
    pub(crate) nelem: c_int,
    pub(crate) dims: u64,
    pub(crate) fonly: u64,
    pub(crate) nn_col: c_int,
    pub(crate) plan_aggs: &'a3 [PlanMapAgg],
    pub(crate) matched_cube: *mut c_int,
    pub(crate) cov_out: *mut CMapCubeCoverage,
    pub(crate) err: *mut SiftErrBuf,
}
unsafe fn map_plan_match_cubes_rs(
    MapPlanMatchCubesRsArgs {
        actx,
        cubes,
        ncubes,
        want_kind,
        elem_leaves,
        nelem,
        dims,
        fonly,
        nn_col,
        plan_aggs,
        matched_cube,
        cov_out,
        err,
    }: MapPlanMatchCubesRsArgs<'_, '_, '_, '_>,
) -> bool {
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
            return_on_error!(err, false);
            if (cd.flags & SIFT_PCUBE_KIND) != want_kind || (is_map && cd.ndims < 1) {
                refuses[k] = AGG_REFUSE_DERIVED_SHAPE;
                continue;
            }
            let mut dd = true;
            if !plan_cube_ast_ok_rs(actx, cd, is_map, &mut dd, err) {
                return_on_error!(err, false);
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
            let (gr, co) = plan_cube_score_rs(actx, k, cd);
            grains[k] = gr;
            costs[k] = co;
        }
        match select_best_plan_cube(&matched, &refuses, &grains, &costs) {
            Ok(best) => {
                sift_pg_base::guard::write_opt(matched_cube, best as i32);
                if !cov_out.is_null() {
                    *cov_out = CMapCubeCoverage {
                        dim_direct: dim_directs[best],
                        cal_aligned: true,
                        refuse: 0,
                    };
                }
                true
            }
            Err(refuse) => {
                if !cov_out.is_null() {
                    (*cov_out).refuse = refuse;
                }
                false
            }
        }
    }
}
pub(crate) unsafe fn map_read_soa_gran_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    gran: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let mr = &mut *m;
        let (pb, ce) = (&mr.pb, mr.cur_cache);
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
        let mut rspec: CSiftPreaggReadSpec = FromZeros::new_zeroed();
        let _ = map_build_read_spec_rs(m, o, cd, &mut rspec, err);
        return_on_error!(err, false);
        let mut dir_rej = false;
        let _ = map_budget_dir_rejects_rs(MapBudgetDirRejectsRsArgs {
            ce,
            rel,
            pp: pb.pp.cast(),
            cube: pb.cube,
            slot,
            rspec: &rspec,
            out: &mut dir_rej,
            err,
        });
        if err_failed(err) || dir_rej {
            return false;
        }
        let (mut budget_exceeded, mut all_blocks, mut wlen) = (false, false, 0u64);
        let mut work = 0.0f64;
        rspec.budget_exceeded = &mut budget_exceeded;
        rspec.slice_wlen = &mut wlen;
        rspec.budget_work = &mut work;
        rspec.budget_all_blocks = &mut all_blocks;
        sift_pg_map_read_projected(rel, pb.pp.cast(), pb.cube, slot, &rspec, gran, err);
        return_on_error!(err, false);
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
pub(crate) unsafe fn map_dense_rejects_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    whole_out: &mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    if cd.is_null() {
        return false;
    }
    unsafe {
        let mr = &mut *m;
        let pb = &mr.pb;
        let pp = &*pb.pp.cast::<CMapPreaggPart>();
        let mut rspec: CSiftPreaggReadSpec = FromZeros::new_zeroed();
        let _ = map_build_read_spec_rs(m, o, cd, &mut rspec, err);
        return_on_error!(err, false);
        let whole = pp.wire_layout != SIFT_PAG_WIRE_SOA || rspec.bound_mask == 0;
        *whole_out = whole;
        if sift_pg_map_force_agg() || !whole || mr.cur_cache.is_null() || pb.stored.is_null() {
            return false;
        }
        let ce = mr.cur_cache;
        if (*ce).counts.is_null() {
            let st = &*pb.stored.cast::<CMapPreaggStored>();
            let old = sift_r3_pg_mcxt_switch((*ce).cx.cast());
            let cnts = sift_pg_map_cell_counts_read(st.index, pp.part.cast(), err);
            sift_r3_pg_mcxt_switch(old);
            return_on_error!(err, false);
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
        let row_elems = map_row_elems_rs(&*m, err);
        return_on_error!(err, false);
        let rows = (*o).nrows();
        let cdr = &*cd;
        let total_elems = ((rows as f64) * row_elems) as u64;
        !elem_cube_beats_raw_masked(
            cdr.ndims as usize,
            &cdr.dim_kind,
            rspec.dim_mask | rspec.bound_mask,
            gc.ncells,
            total_elems,
            rows,
            pb.has_dist,
        )
    }
}
pub(crate) unsafe fn map_live_budget_rejects_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    err: *mut SiftErrBuf,
) -> bool {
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
        return_on_error!(err, false);
        let mut rspec: CSiftPreaggReadSpec = FromZeros::new_zeroed();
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
        let _ = map_budget_dir_rejects_rs(MapBudgetDirRejectsRsArgs {
            ce: mr.cur_cache,
            rel,
            pp: pb.pp.cast(),
            cube: pb.cube,
            slot,
            rspec: &rspec,
            out: &mut dir_rej,
            err,
        });
        return_on_error!(err, false);
        if dir_rej {
            return true;
        }
        let base_rows = (*o).nrows();
        let live_probe = elem_live_probe_work(base_rows, live_dirty);
        let mut lspec = rspec;
        let (mut wlen, mut work, mut all_blocks) = (0u64, 0.0f64, false);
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
unsafe fn set_pb_enum(
    pb: *mut CMapBind,
    enum_nn: bool,
    enum_where: bool,
    enum_where_hash: u64,
    enum_group_col: c_int,
    enum_dict: *const c_void,
    hashes: Option<&[u64]>,
) {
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
                sift_pg_base::guard::write_slice(pbr.enum_hash, hs.as_ref());
            }
        }
        pbr.enum_direct = true;
    }
}
pub(crate) struct MapEnumBindRsArgs<'a0> {
    pub(crate) mode: u8,
    pub(crate) m: *const CMapPreagg,
    pub(crate) o: *const CSiftF2GranOffer,
    pub(crate) cd: *const CSiftPreaggCubeDesc,
    pub(crate) pb: *mut CMapBind,
    pub(crate) col: c_int,
    pub(crate) ectx: &'a0 CMapEnumBindCtx,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn map_enum_bind_rs(
    MapEnumBindRsArgs {
        mode,
        m,
        o,
        cd,
        pb,
        col,
        ectx,
        err,
    }: MapEnumBindRsArgs<'_>,
) -> bool {
    unsafe {
        if o.is_null() || cd.is_null() || m.is_null() || pb.is_null() {
            return false;
        }
        let (mr, or, cdr, ec) = (&*m, &*o, &*cd, &*ectx);
        if ec.enum_direct {
            return false;
        }
        let Some(need_nn) = enum_cube_ready(cdr.flags, cdr.bin_meas, ec.nn_col, ec.nn_meas) else {
            return false;
        };
        let na = ec.naggs.max(0) as usize;
        let (kinds, fclauses) = (opt_slice(ec.agg_kinds, na), opt_slice(ec.agg_fclause, na));
        let enum_leaf = c_int::from(cdr.enum_leaf);
        match mode {
            0 => {
                if ec.nfilters <= 0 || ec.nfilters > 64 {
                    return false;
                }
                let Some((offs, bytes, _)) = load_enum_dict(o, enum_leaf, err) else {
                    return false;
                };
                let mut clause_hash = [0u64; 64];
                for (f, slot) in clause_hash
                    .iter_mut()
                    .enumerate()
                    .take(ec.nfilters as usize)
                {
                    let (mut sp, mut slen) = (ptr::null(), 0u32);
                    if !sift_pg_map_filter_eq_str(
                        mr.spec.cast(),
                        o,
                        f as i32,
                        enum_leaf,
                        &mut sp,
                        &mut slen,
                        err,
                    ) || err_failed(err)
                    {
                        return false;
                    }
                    let val = opt_slice(sp, slen as usize);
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
                set_pb_enum(pb, need_nn, false, 0, -1, ptr::null(), Some(&agg_hashes));
                true
            }
            1 => {
                if col < 0
                    || !enum_aggs_count_only(kinds, SAGG_COUNT_STAR, SAGG_COUNT_ROWS, SAGG_GROUPING)
                {
                    return false;
                }
                let raw_leaf = *ec.elem_col_leaf.add(col as usize);
                if or.offer_leaf(raw_leaf) != enum_leaf {
                    return false;
                }
                let (mut sp, mut slen) = (ptr::null(), 0u32);
                if !sift_pg_map_where_eq_str(mr.eev, col, &mut sp, &mut slen, err)
                    || err_failed(err)
                {
                    return false;
                }
                let Some((offs, bytes, _)) = load_enum_dict(o, enum_leaf, err) else {
                    return false;
                };
                let val = opt_slice(sp, slen as usize);
                let Some(th) = enum_hash_collision_free(offs, bytes, val) else {
                    return false;
                };
                set_pb_enum(pb, need_nn, true, th, -1, ptr::null(), None);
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
                let raw_leaf = *ec.elem_col_leaf.add(col as usize);
                if or.offer_leaf(raw_leaf) != enum_leaf {
                    return false;
                }
                let Some((offs, bytes, raw_pd)) = load_enum_dict(o, enum_leaf, err) else {
                    return false;
                };
                if !enum_dict_all_collision_free(offs, bytes) {
                    return false;
                }
                set_pb_enum(pb, need_nn, false, 0, col, raw_pd, None);
                true
            }
            _ => false,
        }
    }
}
pub(crate) unsafe fn sift_agg_map_enum_hash_count(
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    th: u64,
    enum_nn: bool,
) -> u64 {
    if cd.is_null() || grp.is_null() {
        return 0;
    }
    unsafe {
        let cdr = &*cd;
        let base = grp.cast::<u8>();
        let enum_off = cdr.fact_offset() + 8 + (cdr.nmeasures as usize) * 48 + cdr.bins_size();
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
pub(crate) unsafe fn map_enum_count_rs(
    pb: *const CMapBind,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    j: c_int,
) -> u64 {
    if pb.is_null() || cd.is_null() || grp.is_null() {
        return 0;
    }
    unsafe {
        let pbr = &*pb;
        if j < 0 {
            if pbr.enum_nn && pbr.nn_meas >= 0 {
                let pm = grp
                    .byte_add(144 + (pbr.nn_meas as usize) * 48)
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
pub(crate) use crate::leaf::ops::sift_pg_map_elem_eval_open;

struct SingleKeyFilterMutCtx {
    orig_spec: *const sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec,
    val_jleaf: c_int,
    target_jmember: c_int,
}

#[inline]
fn col_is_single_key_val(
    c: &sift_pg_agg_exec::expr_str::CSiftAggCol,
    val_jleaf: c_int,
    target_jmember: c_int,
) -> bool {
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
        scale: if typid == sift_abi::pg::NUMERICOID {
            sift_pg_base::abi::consts::SIFT_AGG_SCALE_DATUM
        } else {
            0
        },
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
        let mp = sift_pg_f2_storage::storage::leaf::preaggregate::AggMemberPath::new(
            jmember,
            spec.cast_mut().cast(),
        )
        .query();
        let path = mp.arg0;
        if path.is_null() {
            return None;
        }
        let plen = crate::map::emit::part::sift_pg_map_list_len(path.cast());
        let out = if plen == 1 {
            let elem = crate::map::dim::init::sift_pg_map_list_nth(path.cast(), 0);
            let sv =
                sift_pg_f2_storage::storage::leaf::primitives::StrVal::new(elem.cast()).query();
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
    ctx: *mut c_void,
    st: *mut sift_abi::SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    use sift_pg_agg_plan::plan::unnest::host::{
        UNNEST_TAG_VAR, cb_finish, make_var, mutator_recurse, node_inspect,
    };
    unsafe {
        let res = (|| -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
            if n.is_null() {
                return Ok(ptr::null_mut());
            }
            let ni = node_inspect(n.cast())?;
            if ni.tag == UNNEST_TAG_VAR {
                let mc = &*ctx.cast::<SingleKeyFilterMutCtx>();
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
            mutator_recurse(
                n.cast(),
                (single_key_filter_mut_cb as *mut u8).cast(),
                ctx.cast(),
            )
        })();
        cb_finish(res.map(|p| p.cast()), n.cast(), st, err)
    }
}

/// Execution-time bridge for a non-unnest `SingleKeyMapSpec` query whose planner selected a
/// matching `unnest = 'col.*'` map preagg (e.g., Q09 `ratings ->> 'overall'` on
/// `reviews_ratings_day_preagg`). Synthesizes an equivalent `SAGG_E_EACH_TEXT` spec with
/// `elem_where` (`key = '<member>'`) in the current per-source memory context so `unnest_run`
/// routes through `sift_rs_map_preagg_try_granule` while preserving exact raw-fallback parity.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pg_map_single_key_bridge_spec(
    spec: *const sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec,
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) -> *const sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec {
    use core::mem::size_of;
    use sift_abi::agg::{SAGG_V_RAW, SCMP_EQ};
    use sift_abi::pg::{JSONBOID, TEXTOID};
    use sift_pg_agg_exec::abi::spec::{CSiftAggCall, CSiftAggExt, CSiftAggSpec, CSiftAggXElem};
    use sift_pg_agg_exec::expr_str::CSiftAggCol;
    use sift_pg_agg_plan::plan::abi::unnest::SAGG_V_TEXT;
    use sift_pg_agg_plan::plan::consts::SAGG_E_EACH_TEXT;
    use sift_pg_agg_plan::plan::unnest::path_filter::unnest_cmp_pred_inner;

    if spec.is_null() || heap.is_null() || index.is_null() {
        return ptr::null();
    }
    unsafe {
        let sr = &*spec;
        if sr.derived_preagg == 0
            || sr.jmembers.is_null()
            || (!sr.ext.is_null() && (*sr.ext).unnest)
        {
            return ptr::null();
        }
        let mut err = SiftErrBuf::zero();
        let mut first = ptr::null();
        let schema = crate::map::dim::init::sift_pg_map_host_schema(
            index.cast(),
            false,
            false,
            &mut first,
            &mut err,
        );
        if err_failed(&err) || schema.is_null() {
            return ptr::null();
        }
        let Some(sk) = detect_single_key_map_spec(spec, schema, &mut err) else {
            return ptr::null();
        };
        if err_failed(&err) {
            return ptr::null();
        }
        if !crate::map::bind::map_preagg_oid_matches_group_leaf(
            heap,
            index,
            sr.derived_preagg,
            sr.fact_quals,
            schema,
            sk.group_leaf,
            &mut err,
        ) || err_failed(&err)
        {
            return ptr::null();
        }
        let Some(key_bytes) = single_key_member_bytes(spec, sk.jmember) else {
            return ptr::null();
        };
        let val_jleaf = sk.value_leaf + 1;
        let naggs = sr.naggs.max(0) as usize;
        let nfcols = (sr.nfcols.max(0) as usize).min(sr.fcol.len());
        let nkeys = sr.nkeys.max(0) as usize;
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
        for a in opt_slice(sr.agg, naggs) {
            if !collect_ref(&a.arg) {
                return ptr::null();
            }
        }
        for fc in &sr.fcol[..nfcols] {
            if !collect_ref(fc) {
                return ptr::null();
            }
        }
        for k in opt_slice(sr.key, nkeys) {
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
            key_bytes.as_ptr().cast_mut().cast(),
        );
        if td.call(&mut err) != sift_abi::SiftStatus::Ok || err_failed(&err) {
            return ptr::null();
        }
        let text_datum = td.value0;
        let Ok(pred) = unnest_cmp_pred_inner(0, TEXTOID, SCMP_EQ, text_datum) else {
            return ptr::null();
        };
        let elem_where =
            crate::leaf::ops::sift_pg_map_list_append(ptr::null_mut(), pred.cast(), &mut err);
        if err_failed(&err) || elem_where.is_null() {
            return ptr::null();
        }

        let new_ext = host_alloc_in(ptr::null_mut::<HostMemCtx>(), size_of::<CSiftAggExt>(), 8, true)
            .cast::<CSiftAggExt>();
        let new_spec =
            host_alloc_in(ptr::null_mut::<HostMemCtx>(), size_of::<CSiftAggSpec>(), 8, true)
                .cast::<CSiftAggSpec>();
        if new_ext.is_null() || new_spec.is_null() {
            return ptr::null();
        }
        if !sr.ext.is_null() {
            *new_ext = *sr.ext;
        }
        (*new_ext).unnest = true;
        (*new_ext).elem = CSiftAggXElem::zero();
        (*new_ext).elem.r#fn = SAGG_E_EACH_TEXT;
        (*new_ext).elem.attno = val_attno;
        (*new_ext).elem.r#type = JSONBOID;
        (*new_ext).elem.group_leaf = sk.group_leaf;
        (*new_ext).elem.ncols = 2;
        (*new_ext).elem.col_leaf[0] = sk.key_leaf;
        (*new_ext).elem.col_leaf[1] = sk.value_leaf;
        (*new_ext).elem.col_type[0] = TEXTOID;
        (*new_ext).elem.col_type[1] = val_typid;
        (*new_ext).elem.vread =
            single_key_map_vread_for_typid(val_typid, TEXTOID, SAGG_V_RAW, SAGG_V_TEXT);
        (*new_ext).elem_where = elem_where.cast();

        *new_spec = *sr;
        (*new_spec).ext = new_ext;
        (*new_spec).jmembers = ptr::null_mut();

        if naggs > 0 {
            let new_aggs = host_alloc_in(
                ptr::null_mut::<HostMemCtx>(),
                naggs * size_of::<CSiftAggCall>(),
                8,
                false,
            )
            .cast::<CSiftAggCall>();
            if new_aggs.is_null() {
                return ptr::null();
            }
            ptr::copy_nonoverlapping(sr.agg, new_aggs, naggs);
            for j in 0..naggs {
                let a = &mut *new_aggs.add(j);
                if col_is_single_key_val(&a.arg, val_jleaf, sk.jmember) {
                    a.arg = elem_val_col(a.arg.typid);
                }
            }
            (*new_spec).agg = new_aggs;
        }
        if nkeys > 0 {
            let new_keys = host_alloc_in(
                ptr::null_mut::<HostMemCtx>(),
                nkeys * size_of::<CSiftAggCol>(),
                8,
                false,
            )
            .cast::<CSiftAggCol>();
            if new_keys.is_null() {
                return ptr::null();
            }
            ptr::copy_nonoverlapping(sr.key, new_keys, nkeys);
            for i in 0..nkeys {
                let k = &mut *new_keys.add(i);
                if col_is_single_key_val(k, val_jleaf, sk.jmember) {
                    *k = elem_val_col(k.typid);
                }
            }
            (*new_spec).key = new_keys;
        }
        let new_fcols = &mut (*new_spec).fcol;
        for fc in &mut new_fcols[..nfcols] {
            if col_is_single_key_val(fc, val_jleaf, sk.jmember) {
                *fc = elem_val_col(fc.typid);
            }
        }
        if !(*new_spec).indexqual.is_null() {
            let mut cl: sift_pg_agg_exec::filter_eval::CSiftClause = FromZeros::new_zeroed();
            let cx = sift_pg_agg_plan::plan::unnest::host::mcxt_current()
                .map(|p| p.cast())
                .unwrap_or(ptr::null_mut());
            let clause_bound = sift_pg_agg_plan::plan::s1::exports::sift_agg_clause_make(
                cx,
                (*new_spec).indexqual.cast(),
                new_spec.cast(),
                ptr::addr_of_mut!(cl).cast(),
                ptr::null_mut(),
            );
            let cur_nfcols = ((*new_spec).nfcols.max(0) as usize).min((*new_spec).fcol.len());
            let np = (cl.npred.max(0) as usize).min(cl.pred.len());
            let mut pred_srcs = Vec::with_capacity(np);
            for p in &cl.pred[..np] {
                let v = p.vec as usize;
                if v < cur_nfcols {
                    pred_srcs.push((*new_spec).fcol[v].src);
                } else {
                    pred_srcs.push(u32::MAX);
                }
            }
            match single_key_map_indexqual_to_where(
                true,
                !(*new_ext).r#where.is_null(),
                clause_bound,
                &pred_srcs,
                sift_pg_base::abi::SAGG_SRC_ATTR,
            ) {
                Ok(true) => {
                    (*new_ext).r#where = (*new_spec).indexqual.cast();
                    (*new_spec).indexqual = ptr::null_mut();
                }
                Ok(false) => {}
                Err(()) => {
                    return ptr::null();
                }
            }
        }
        if sr.nfilters > 0 && !sr.filter.is_null() {
            let mut mctx = SingleKeyFilterMutCtx {
                orig_spec: spec,
                val_jleaf,
                target_jmember: sk.jmember,
            };
            let mut mst = sift_abi::SiftStatus::Ok;
            let mut merr = SiftErrBuf::zero();
            let new_filter = single_key_filter_mut_cb(
                sr.filter.cast(),
                ptr::addr_of_mut!(mctx).cast(),
                &mut mst,
                &mut merr,
            );
            if mst != sift_abi::SiftStatus::Ok || err_failed(&merr) || new_filter.is_null() {
                return ptr::null();
            }
            (*new_spec).filter = new_filter;
        }

        let eev = sift_pg_map_elem_eval_open((*new_ext).elem_where.cast(), &mut err);
        if err_failed(&err) || eev.is_null() {
            return ptr::null();
        }
        let mut dims = 0u64;
        if !map_preagg_spec_ok_rs(new_spec, eev, &mut dims, &mut err) || err_failed(&err) {
            return ptr::null();
        }
        new_spec
    }
}
