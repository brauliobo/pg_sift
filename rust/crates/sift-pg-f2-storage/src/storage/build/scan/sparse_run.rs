use crate::f2::consts::INVALID_BLK;
use crate::f2::manifest::col_delta_idx::CColView;
use crate::f2::manifest::col_delta_idx::patch::exports::{sift_cdi_gran_group_leaves, sift_rs_cdi_schema_parent};
use crate::f2::manifest::col_delta_idx::patch::sift_rs_cdi_remap_tids;
use crate::f2::manifest::col_delta_overlay::CSiftColDeltaGranMap;
use crate::f2::storage::abi::consts::{
    SIFT_L0_BATCH_BYTES_OFF, SIFT_L0_BATCH_FLAGS_OFF, SIFT_L0_BATCH_KEY_HI_OFF, SIFT_L0_BATCH_KEY_LO_OFF,
    SIFT_L0_BATCH_ROW_COMPACT, SIFT_L0_COMPACT_HDR, SIFT_L0_SLAB_HDR, SIFT_TIDPROBE_NO,
};
use crate::f2::storage::abi::structs::{
    CSiftColSchema, CSiftPart, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::op_dispatch::scan_col_flags;
use crate::f2::storage::build::scan::sparse_gran::{F2DeferredLoadCtx, F2GroupLoadCtx, gran_remaps};
use crate::f2::storage::build::scan::types::{
    CGranuleView, CPartPreds, CScanPgInfo, CSiftLazyGranule, FLG_HAS_CD, FLG_HAS_SINK, FLG_KEYS_IN_OR_MULTI,
    FLG_SINK_DEFERRED, FLG_TID_RANGE, GSTAT_BYTES_DEC, SIFT_COL_TID_IDX, SIFT_POINT_ROWS_MAX, SIFT_SEL_SLACK, V_MAYBE,
    V_YES, rel_key_sig, sift_scan_pg_gran_stat, sift_scan_pg_pdel_has,
};
use crate::f2::storage::build::scan::{load_payload_chunks_impl, scan_emit_impl, sift_f2_scan_active_rows};
use crate::f2::storage::col_delta::srv_scan::{sift_cdi_map_granule, sift_cdi_map_patch};
use crate::f2::storage::col_delta::{run_pg, run_pg_out};
use crate::f2::storage::common::pg_alloc_cur;
use crate::f2::storage::l0::ops::shard_dir::walk::{SlabKind, SlabRefs};
use crate::f2::storage::part::prune::{sift_f2_l0_bounds_wanted, sift_f2_part_overlaps};
use crate::guard::opt_slice;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr::{self, from_ref};
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{HostF2Scan, HostPendingIndex, HostRel};
use sift_f2_l0::scan_algo::{
    active_rows_sparse, collect_unloaded_leaf_chunks, compute_deferred_active_mask, extract_mask_rows,
    slab_batch_page_has_overlap, slab_href_any_wanted,
};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_probe_tid;
use sift_vec::rows::rows_end;
fn slab_href_wanted(rel: &HostRel, s: &HostF2Scan, e: &CSiftPartitionEntry, l0_head: u32) -> Result<bool, SiftError> {
    let info = CScanPgInfo::load(s);
    unsafe {
        let slab = SlabRefs::read(rel, e.part_id as u32, l0_head)?;
        let (tids, blks) = (slab.tids(), slab.refs.iter().map(|r| r.ctid.block()).collect::<Vec<_>>());
        Ok(slab_href_any_wanted(&tids, &blks, info.flag(FLG_TID_RANGE), info.tid_lo, info.tid_hi, |tid| {
            if info.bridge.is_null() {
                true
            } else {
                let mut score = 0.0f32;
                (sift_tidbridge_probe_tid(info.bridge.cast(), tid, &mut score) as i32) != SIFT_TIDPROBE_NO
            }
        }))
    }
}
fn slab_batch_chain_wanted(
    rel: &HostRel,
    s: &HostF2Scan,
    e: &CSiftPartitionEntry,
    l0_head: u32,
) -> Result<bool, SiftError> {
    let info = CScanPgInfo::load(s);
    let mut blk = l0_head;
    let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
    let mut any = false;
    while blk != INVALID_BLK {
        let (bad, link_blk, used, nbatches) =
            super::op_dispatch::scan_read_l0_slab_page(rel, e.part_id as u32, blk, &mut page_buf)?;
        if bad {
            return Ok(true);
        }
        any = slab_batch_page_has_overlap(
            &page_buf[..used as usize],
            used as usize,
            nbatches.max(0) as usize,
            SIFT_L0_SLAB_HDR,
            SIFT_L0_COMPACT_HDR,
            SIFT_L0_BATCH_BYTES_OFF,
            SIFT_L0_BATCH_FLAGS_OFF,
            SIFT_L0_BATCH_KEY_LO_OFF,
            SIFT_L0_BATCH_KEY_HI_OFF,
            SIFT_L0_BATCH_ROW_COMPACT,
            |lo, hi| {
                let mut bd: CSiftPartDesc = FromZeros::new_zeroed();
                bd.part_gen = u64::MAX;
                bd.key_lo.copy_from_slice(lo);
                bd.key_hi.copy_from_slice(hi);
                unsafe { sift_f2_part_overlaps((&raw const bd).cast(), info.keys_ptr.cast()) }
            },
        );
        blk = link_blk;
        if any {
            break;
        }
    }
    Ok(any)
}
pub(crate) fn slab_wanted_impl(
    rel: &HostRel,
    s: &HostF2Scan,
    e: &CSiftPartitionEntry,
    tv: Option<&CSiftPartTailView>,
) -> Result<bool, SiftError> {
    let l0_head = tv.map_or(INVALID_BLK, |t| t.l0_head);
    let info = CScanPgInfo::load(s);
    let key_sig = rel_key_sig(rel);
    let tv_ptr = tv.map_or(ptr::null(), |t| from_ref(t).cast());
    if !unsafe { sift_f2_l0_bounds_wanted(tv_ptr, info.keys_ptr.cast(), info.time_ptr.cast(), key_sig) } {
        return Ok(false);
    }
    let kind = SlabKind::of(rel, e.part_id as u32, l0_head)?;
    if kind.directory {
        return Ok(true);
    }
    if (info.flag(FLG_TID_RANGE) || !info.bridge.is_null()) && kind.refs {
        return slab_href_wanted(rel, s, e, l0_head);
    }
    if info.flag(FLG_KEYS_IN_OR_MULTI) && !kind.refs {
        return slab_batch_chain_wanted(rel, s, e, l0_head);
    }
    Ok(true)
}
pub unsafe extern "C" fn sift_f2_slab_wanted(
    rel: *mut HostRel,
    s: *const HostF2Scan,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
) -> bool {
    unsafe {
        let open = sift_pg_base::pg::held(rel);

        run_pg_out(Some(open), false, || slab_wanted_impl(open, &*s, &*e, tv.as_ref()))
    }
}
pub(crate) unsafe fn sift_rs_scan_deferred_load_leaves(
    ctx: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
    mask: *const u64,
    n: c_int,
) {
    unsafe {
        let d = &*ctx.cast::<F2DeferredLoadCtx>();
        run_pg(d.rel.as_ref(), || {
            if nleaves <= 0 {
                return Ok(());
            }
            let _mg = sift_pg_base::pg::PgMcxtGuard::switch(d.gcx);
            let (rel_ref, s_ref, schema_ref, lg_ref, gv_ref) = (&*d.rel, &*d.s, &*d.schema, &mut *d.lg, &*d.v);
            let nc_sch = schema_ref.ncols();
            let views_sl = opt_slice_mut(d.views, nc_sch.max(1));
            let mut leaf_vec: Vec<c_int> = opt_slice(leaves, nleaves.max(0) as usize).to_vec();
            let mut full_decode = false;
            let gm = if d.has_cdi { sift_cdi_map_granule((*d.pp).cd_map.cast(), d.g) } else { ptr::null() };
            if !gm.is_null() {
                let has_children =
                    crate::f2::storage::abi::ColSchemaRef::from_ref(schema_ref).cols().iter().any(|c| c.parent >= 0);
                if has_children {
                    let parent = sift_rs_cdi_schema_parent(
                        schema_ref,
                        <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(d.gcx),
                    )?;
                    let mut extra = vec![0i32; nc_sch];
                    let nextra = sift_cdi_gran_group_leaves(gm, parent, &mut extra);
                    if nextra > 0 {
                        leaf_vec.extend_from_slice(&extra[..nextra as usize]);
                        full_decode = true;
                    }
                }
            }
            let mut arows = [0u16; SIFT_POINT_ROWS_MAX + SIFT_SEL_SLACK];
            let mut nrows = 0i32;
            if !full_decode {
                let nu = d.n.max(0) as usize;
                let nw = nu.div_ceil(64);
                let m_opt = if !mask.is_null() && n == d.n { Some(opt_slice(mask, nw)) } else { None };
                let l_opt = if d.live.is_null() { None } else { Some(opt_slice(d.live, nw)) };
                let mb_opt = if d.maybe.is_null() { None } else { Some(opt_slice(d.maybe, nw)) };
                let mut active = [0u64; 130];
                let (has_m, use_keep, cnt) = compute_deferred_active_mask(m_opt, l_opt, mb_opt, nu, &mut active);
                if has_m && cnt > 0 {
                    let eff = if use_keep {
                        &active[..]
                    } else if let Some(m) = m_opt {
                        m
                    } else {
                        l_opt.unwrap_or(&active[..])
                    };
                    nrows = active_rows_sparse(eff, cnt, nu, &mut arows[..SIFT_POINT_ROWS_MAX]) as i32;
                }
            }
            let rows_opt = (nrows > 0).then(|| &arows[..nrows as usize]);
            let rows_ptr = if nrows > 0 { arows.as_ptr() } else { ptr::null() };
            let loaded = opt_slice(lg_ref.loaded, nc_sch + 1);
            let chunks = collect_unloaded_leaf_chunks(
                &leaf_vec,
                |leaf| leaf < nc_sch && !views_sl[leaf].isnull.is_null(),
                loaded,
            );
            if !chunks.is_empty() {
                super::filters::load_framed(s_ref, rel_ref, lg_ref, &chunks, rows_opt)?;
            }
            let info = CScanPgInfo::load(s_ref);
            let mut any_decoded = false;
            let mut decoded_bloom = 0u64;
            for &leaf in &leaf_vec {
                if leaf < 0 {
                    continue;
                }
                let lu = leaf as usize;
                let (_, _, has_path) = scan_col_flags(schema_ref, leaf, None);
                if views_sl[lu].isnull.is_null() {
                    let mut want_dict = false;
                    if !info.sink_dict.is_null() {
                        for j in 0..info.nsink_leaves.max(0) as usize {
                            if *info.sink_leaves.add(j) == leaf && *info.sink_dict.add(j) {
                                want_dict = true;
                                break;
                            }
                        }
                    }
                    super::op_dispatch_ops::scan_decode_view(
                        schema_ref, gv_ref, views_sl, leaf, d.n, want_dict, has_path, rows_opt,
                    )?;
                    if !info.grans.is_null() {
                        let bdec = (crate::host::bindings().agg.sift_f2_colview_decoded_bytes)(
                            &views_sl[lu],
                            d.n,
                            rows_ptr,
                            nrows,
                        );
                        sift_scan_pg_gran_stat(s_ref, GSTAT_BYTES_DEC, bdec);
                    }
                    any_decoded = true;
                    decoded_bloom |= crate::manifest::col_delta::cd_att_bit((leaf + 1) as i16);
                } else if has_path && views_sl[lu].xpay.is_null() {
                    super::op_dispatch_ops::scan_decode_view(
                        schema_ref, gv_ref, views_sl, leaf, d.n, false, true, rows_opt,
                    )?;
                }
            }
            if any_decoded && !gm.is_null() && (full_decode || ((*gm).attnum_bloom & decoded_bloom) != 0) {
                let _ = sift_cdi_map_patch(
                    (*d.pp).cd_map.cast::<sift_pg_table::types::CSiftColDeltaPartMap>().as_ref(),
                    schema_ref,
                    d.g,
                    views_sl,
                    d.n,
                    &*d.gcx,
                );
            }
            Ok(())
        });
    }
}
pub(crate) unsafe fn sift_rs_scan_group_load_leaves(ctx: *mut c_void, leaves: *const c_int, nleaves: c_int) {
    unsafe {
        let g = &*ctx.cast::<F2GroupLoadCtx>();
        run_pg(g.rel.as_ref(), || {
            let (rel_ref, schema_ref, lg_ref, gv_ref) = (&*g.rel, &*g.schema, &mut *g.lg, &*g.v);
            let nc = schema_ref.ncols_raw();
            let views_sl = opt_slice_mut(g.views, nc.max(1) as usize);
            let ls = opt_slice(leaves, nleaves.max(0) as usize);
            let mut chunks = Vec::new();
            for &leaf in ls {
                if leaf >= 0
                    && leaf < nc
                    && views_sl[leaf as usize].isnull.is_null()
                    && !(*lg_ref.loaded.add((leaf + 1) as usize))
                {
                    chunks.push(leaf + 1);
                }
            }
            if !chunks.is_empty() {
                super::op_dispatch_ops::scan_lazy_granule_load(rel_ref, lg_ref, &chunks)?;
            }
            for &leaf in ls {
                if leaf >= 0 && leaf < nc && views_sl[leaf as usize].isnull.is_null() {
                    super::op_dispatch_ops::scan_decode_view(
                        schema_ref, gv_ref, views_sl, leaf, g.n, false, false, None,
                    )?;
                }
            }
            Ok(())
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn load_decode_payload(
    rel: &HostRel,
    s: &HostF2Scan,
    schema: &CSiftColSchema,
    lg: &mut CSiftLazyGranule,
    v: &CGranuleView,
    mask: &[u64],
    nlive: u32,
    n: c_int,
    arows: &mut [u16],
    views: &mut [CColView],
    payload_tids: bool,
    gm: Option<&CSiftColDeltaGranMap>,
    px: Option<&HostPendingIndex>,
    gcx: McxtRef<'_>,
) -> Result<(bool, *mut u64), SiftError> {
    let info = CScanPgInfo::load(s);
    let defer = info.flag(FLG_HAS_SINK) && info.flag(FLG_SINK_DEFERRED);
    let nrows = if defer { 0 } else { sift_f2_scan_active_rows(mask, nlive, n, arows) };
    let rows_opt = (nrows > 0).then(|| &arows[..nrows as usize]);
    let mut hit = false;
    if defer {
        if payload_tids && !unsafe { *lg.loaded.add(SIFT_COL_TID_IDX as usize) } {
            super::op_dispatch_ops::scan_lazy_granule_load(rel, lg, &[SIFT_COL_TID_IDX])?;
        }
    } else {
        unsafe { load_payload_chunks_impl(rel, s, lg, payload_tids)? };
        super::op_dispatch_ops::scan_decode_views(s, schema, v, None, n, rows_opt, views)?;
    }
    let mut tids_out = ptr::null_mut();
    if payload_tids {
        let nu = n.max(1) as usize;
        tids_out = pg_alloc_cur(nu * size_of::<u64>(), false)?.cast();
        let lim = if info.rowwin_fwd && !info.flag(FLG_HAS_CD) {
            rows_end(&mask[..(n.max(0) as usize).div_ceil(64)]) as c_int
        } else {
            n
        };
        super::op_dispatch_ops::scan_granule_tids_head(v, lim, unsafe { opt_slice_mut(tids_out, nu) })?;
    }
    if let Some(gm_ref) = gm {
        if defer {
            if payload_tids {
                unsafe { sift_rs_cdi_remap_tids(from_ref(gm_ref).cast(), tids_out, n)? };
            }
            hit = gran_remaps(Some(gm_ref)) && px.is_some();
        } else {
            let mut gl = F2GroupLoadCtx { rel: rel.as_ptr(), schema, lg, v, views: views.as_mut_ptr(), n };
            let tids_opt = payload_tids.then(|| unsafe { opt_slice_mut(tids_out, n.max(1) as usize) });
            super::op_dispatch_ops::scan_cdi_patch_granule(schema, gcx, gm_ref, views, tids_opt, n, Some(&mut gl))?;
            hit = gran_remaps(Some(gm_ref)) && px.is_some();
        }
    }
    Ok((hit, tids_out))
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_deferred_batch(
    rel: &HostRel,
    s: &HostF2Scan,
    part: &CSiftPart,
    pp: &CPartPreds,
    schema: &CSiftColSchema,
    lg: &mut CSiftLazyGranule,
    v: &mut CGranuleView,
    g: u32,
    views: &mut [CColView],
    tids: Option<&[u64]>,
    sink_live: &[u64],
    sink_maybe: &[u64],
    n: c_int,
    has_cdi: bool,
    gcx: McxtRef<'_>,
    outer_cx: McxtRef<'_>,
) -> Result<(), SiftError> {
    let mut dctx = F2DeferredLoadCtx {
        rel: rel.as_ptr(),
        s: s.as_ptr(),
        part,
        pp,
        schema,
        lg,
        v,
        g,
        views: views.as_mut_ptr(),
        live: sink_live.as_ptr(),
        maybe: sink_maybe.as_ptr(),
        n,
        has_cdi,
        gcx: gcx.as_ptr(),
        outer_cx: outer_cx.as_ptr(),
    };
    super::op_dispatch_ops::scan_emit_batch(s, views, tids, sink_live, sink_maybe, &mut dctx, n, has_cdi)
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_rows_mask(
    s: &HostF2Scan,
    schema: &CSiftColSchema,
    views: &[CColView],
    tids: &[u64],
    mask: &[u64],
    live_mask: Option<&[u64]>,
    n: c_int,
    check_pdel: bool,
    px: Option<&HostPendingIndex>,
) -> Result<(), SiftError> {
    let nr = n.max(0) as usize;
    let mut rows = [0u16; SIFT_GRANULE_ROWS];
    let mut yes = [false; SIFT_GRANULE_ROWS];
    let cnt = extract_mask_rows(
        mask,
        live_mask,
        tids,
        nr,
        |tid| check_pdel && px.is_some_and(|p| sift_scan_pg_pdel_has(p, tid)),
        &mut rows,
        Some(&mut yes),
    );
    for i in 0..cnt {
        let r = rows[i] as usize;
        scan_emit_impl(s, schema, tids[r], if yes[i] { V_YES as i32 } else { V_MAYBE as i32 }, Some(views), r as i32)?;
    }
    Ok(())
}
