use crate::f2::consts::INVALID_BLK;
use crate::f2::manifest::col_delta_idx::CColView;
use crate::f2::manifest::col_delta_idx::patch::exports::{
    sift_cdi_gran_group_leaves, sift_rs_cdi_schema_parent,
};
use crate::f2::manifest::col_delta_idx::patch::sift_rs_cdi_remap_tids;
use crate::f2::storage::abi::consts::{
    SIFT_L0_BATCH_BYTES_OFF, SIFT_L0_BATCH_FLAGS_OFF, SIFT_L0_BATCH_KEY_HI_OFF,
    SIFT_L0_BATCH_KEY_LO_OFF, SIFT_L0_BATCH_ROW_COMPACT, SIFT_L0_COMPACT_HDR, SIFT_L0_SLAB_HDR,
    SIFT_TIDPROBE_NO,
};
use crate::f2::storage::abi::structs::{
    CSiftColSchema, CSiftPart, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::sparse_gran::{
    F2DeferredLoadCtx, F2GroupLoadCtx, gran_remaps,
};
use crate::f2::storage::build::scan::types::{
    CGranuleView, CPartPreds, CScanOp, CScanPgInfo, CSiftLazyGranule, FLG_HAS_CD, FLG_HAS_SINK,
    FLG_KEYS_IN_OR_MULTI, FLG_SINK_DEFERRED, FLG_TID_RANGE, GSTAT_BYTES_DEC, SIFT_COL_TID_IDX,
    SIFT_POINT_ROWS_MAX, SIFT_SEL_SLACK, V_MAYBE, V_YES, pg_op, rel_key_sig,
    sift_scan_pg_gran_stat, sift_scan_pg_misc_cb, sift_scan_pg_pdel_has,
};
use crate::f2::storage::build::scan::{
    load_payload_chunks_impl, scan_emit_impl, sift_f2_scan_active_rows,
};
use crate::f2::storage::col_delta::srv_scan::{sift_cdi_map_granule, sift_cdi_map_patch};
use crate::f2::storage::col_delta::{McxtRestoreGuard, run_pg, run_pg_out};
use crate::f2::storage::common::{pg_alloc_cur, scope_free};
use crate::f2::storage::l0::ops::hot::sift_r3_l0_slab_is_dir;
use crate::f2::storage::l0::ops::href_fetch::{sift_r3_l0_href_refs, sift_r3_l0_slab_is_href};
use crate::f2::storage::part::prune::{sift_f2_l0_bounds_wanted, sift_f2_part_overlaps};
use crate::guard::opt_slice;
use crate::host::{sift_f2_colview_decoded_bytes, sift_f2_scan_rows_to};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_l0::scan_algo::{
    active_rows_sparse, collect_unloaded_leaf_chunks, compute_deferred_active_mask,
    extract_mask_rows, slab_batch_page_has_overlap, slab_href_any_wanted,
};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::tidbridge_probe::sift_tidbridge_probe_tid;
unsafe fn slab_href_wanted(
    rel: *mut HostRel,
    info: &CScanPgInfo,
    e: &CSiftPartitionEntry,
    l0_head: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let (mut n, mut refs_ptr) = (0u32, ptr::null_mut());
        (sift_r3_l0_href_refs(rel, e.part_id, l0_head, &mut n, &mut refs_ptr))?;
        let refs = opt_slice(refs_ptr, n as usize);
        let tids: Vec<u64> = refs.iter().map(|r| r.ctid.to_u64()).collect();
        let blks: Vec<u32> = refs
            .iter()
            .map(|r| (u32::from(r.ctid.bi_hi) << 16) | u32::from(r.ctid.bi_lo))
            .collect();
        if !refs_ptr.is_null() {
            scope_free(refs_ptr);
        }
        Ok(slab_href_any_wanted(
            &tids,
            &blks,
            info.flag(FLG_TID_RANGE),
            info.tid_lo,
            info.tid_hi,
            |tid| {
                if info.bridge.is_null() {
                    true
                } else {
                    let mut score = 0.0f32;
                    (sift_tidbridge_probe_tid(info.bridge.cast(), tid, &mut score) as i32)
                        != SIFT_TIDPROBE_NO
                }
            },
        ))
    }
}
unsafe fn slab_batch_chain_wanted(
    rel: *mut HostRel,
    info: &CScanPgInfo,
    e: *const CSiftPartitionEntry,
    l0_head: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let mut blk = l0_head;
        let mut page_buf = [0u8; SIFT_PAGE_PAYLOAD];
        let mut any = false;
        while blk != INVALID_BLK {
            let mut op = CScanOp {
                rel,
                e,
                g: blk,
                p0: page_buf.as_mut_ptr().cast(),
                ..Default::default()
            };
            pg_op(39, &mut op)?;
            if op.b0 {
                return Ok(true);
            }
            any = slab_batch_page_has_overlap(
                &page_buf[..op.u0 as usize],
                op.u0 as usize,
                op.n.max(0) as usize,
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
                    sift_f2_part_overlaps((&raw const bd).cast(), info.keys_ptr.cast())
                },
            );
            blk = op.g0;
            if any {
                break;
            }
        }
        Ok(any)
    }
}
pub(crate) unsafe fn slab_wanted_impl(
    rel: *mut HostRel,
    s: *const sift_abi::HostF2Scan,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
) -> Result<bool, SiftError> {
    unsafe {
        let l0_head = if tv.is_null() {
            INVALID_BLK
        } else {
            (*tv).l0_head
        };
        let info = CScanPgInfo::load(s);
        let key_sig = rel_key_sig(rel);
        if !sift_f2_l0_bounds_wanted(
            tv.cast(),
            info.keys_ptr.cast(),
            info.time_ptr.cast(),
            key_sig,
        ) {
            return Ok(false);
        }
        let (pid, mut is_dir) = ((*e).part_id, false);
        (sift_r3_l0_slab_is_dir(rel, pid, l0_head, &mut is_dir))?;
        if is_dir {
            return Ok(true);
        }
        let mut is_href = false;
        (sift_r3_l0_slab_is_href(rel, pid, l0_head, &mut is_href))?;
        if (info.flag(FLG_TID_RANGE) || !info.bridge.is_null()) && is_href {
            return slab_href_wanted(rel, &info, &*(e), l0_head);
        }
        if info.flag(FLG_KEYS_IN_OR_MULTI) && !is_href {
            return slab_batch_chain_wanted(rel, &info, e, l0_head);
        }
        Ok(true)
    }
}
pub unsafe extern "C" fn sift_f2_slab_wanted(
    rel: *mut HostRel,
    s: *const sift_abi::HostF2Scan,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
) -> bool {
    run_pg_out(rel, false, || unsafe { slab_wanted_impl(rel, s, e, tv) })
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
        run_pg(d.rel, || {
            if nleaves <= 0 {
                return Ok(());
            }
            let _mg = McxtRestoreGuard::switch_to(d.gcx);
            let nc_sch = (*d.schema).ncols.max(0) as usize;
            let mut leaf_vec: Vec<c_int> = opt_slice(leaves, nleaves as usize).to_vec();
            let mut full_decode = false;
            if d.has_cdi {
                let gm = sift_cdi_map_granule((*d.pp).cd_map.cast(), d.g);
                if !gm.is_null() {
                    let mut parent = ptr::null_mut();
                    sift_rs_cdi_schema_parent(&*d.schema, d.gcx, &mut parent)?;
                    let mut extra = vec![0i32; nc_sch];
                    let nextra = sift_cdi_gran_group_leaves(
                        gm,
                        parent,
                        nc_sch as i32,
                        opt_slice_mut(extra.as_mut_ptr(), (nc_sch as i32) as usize),
                        nc_sch as i32,
                    );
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
                let m_opt = if !mask.is_null() && n == d.n {
                    Some(opt_slice(mask, nw))
                } else {
                    None
                };
                let l_opt = if d.live.is_null() {
                    None
                } else {
                    Some(opt_slice(d.live, nw))
                };
                let mb_opt = if d.maybe.is_null() {
                    None
                } else {
                    Some(opt_slice(d.maybe, nw))
                };
                let mut active = [0u64; 130];
                let (has_m, any_set, cnt) =
                    compute_deferred_active_mask(m_opt, l_opt, mb_opt, nu, &mut active);
                if has_m && any_set {
                    nrows = active_rows_sparse(&active, cnt, nu, &mut arows[..SIFT_POINT_ROWS_MAX])
                        as i32;
                }
            }
            let rows_ptr = if nrows > 0 {
                arows.as_ptr()
            } else {
                ptr::null()
            };
            let loaded = opt_slice((*d.lg).loaded, nc_sch + 1);
            let chunks = collect_unloaded_leaf_chunks(
                &leaf_vec,
                |leaf| leaf < nc_sch && !(*d.views.add(leaf)).isnull.is_null(),
                loaded,
            );
            if !chunks.is_empty() {
                let mut lop = CScanOp {
                    rel: d.rel,
                    s: d.s,
                    lg: d.lg,
                    p0: chunks.as_ptr().cast_mut().cast(),
                    n: chunks.len() as i32,
                    p1: rows_ptr.cast_mut().cast(),
                    k: nrows,
                    b0: true,
                    ..Default::default()
                };
                pg_op(9, &mut lop)?;
            }
            let info = CScanPgInfo::load(d.s);
            let mut any_decoded = false;
            for &leaf in &leaf_vec {
                if leaf < 0 {
                    continue;
                }
                let lu = leaf as usize;
                let mut mop = CScanOp {
                    schema: d.schema,
                    k: leaf,
                    ..Default::default()
                };
                sift_scan_pg_misc_cb(5, &mut mop);
                if (*d.views.add(lu)).isnull.is_null() {
                    let mut want_dict = false;
                    if !info.sink_dict.is_null() {
                        for j in 0..info.nsink_leaves.max(0) as usize {
                            if *info.sink_leaves.add(j) == leaf && *info.sink_dict.add(j) {
                                want_dict = true;
                                break;
                            }
                        }
                    }
                    let mut dop = CScanOp {
                        schema: d.schema,
                        gv: d.v.cast_mut(),
                        p0: d.views.cast(),
                        k: leaf,
                        n: d.n,
                        b0: want_dict,
                        b1: mop.b1,
                        p1: rows_ptr.cast_mut().cast(),
                        g: nrows as u32,
                        ..Default::default()
                    };
                    pg_op(40, &mut dop)?;
                    if !info.grans.is_null() {
                        let bdec =
                            sift_f2_colview_decoded_bytes(d.views.add(lu), d.n, rows_ptr, nrows);
                        sift_scan_pg_gran_stat(d.s, GSTAT_BYTES_DEC, bdec);
                    }
                    any_decoded = true;
                } else if mop.b1 && (*d.views.add(lu)).xpay.is_null() {
                    let mut dop = CScanOp {
                        schema: d.schema,
                        gv: d.v.cast_mut(),
                        p0: d.views.cast(),
                        k: leaf,
                        n: d.n,
                        b0: false,
                        b1: true,
                        p1: rows_ptr.cast_mut().cast(),
                        g: nrows as u32,
                        ..Default::default()
                    };
                    pg_op(40, &mut dop)?;
                }
            }
            if any_decoded && d.has_cdi {
                let _ = sift_cdi_map_patch(
                    (*d.pp).cd_map.cast(),
                    d.schema,
                    d.g,
                    d.views,
                    ptr::null_mut(),
                    d.n,
                    d.gcx,
                );
            }
            Ok(())
        });
    }
}
pub(crate) unsafe fn sift_rs_scan_group_load_leaves(
    ctx: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
) {
    unsafe {
        let g = &*ctx.cast::<F2GroupLoadCtx>();
        run_pg(g.rel, || {
            let nc = (*g.schema).ncols;
            let ls = opt_slice(leaves, nleaves.max(0) as usize);
            let mut chunks = Vec::new();
            for &leaf in ls {
                if leaf >= 0
                    && leaf < nc
                    && ((*g.views.add(leaf as usize)).isnull).is_null()
                    && !(*(*g.lg).loaded.add((leaf + 1) as usize))
                {
                    chunks.push(leaf + 1);
                }
            }
            if !chunks.is_empty() {
                let mut lop = CScanOp {
                    rel: g.rel,
                    lg: g.lg,
                    p0: chunks.as_ptr().cast_mut().cast(),
                    n: chunks.len() as i32,
                    b0: false,
                    ..Default::default()
                };
                pg_op(9, &mut lop)?;
            }
            for &leaf in ls {
                if leaf >= 0 && leaf < nc && ((*g.views.add(leaf as usize)).isnull).is_null() {
                    let mut dop = CScanOp {
                        schema: g.schema,
                        gv: g.v.cast_mut(),
                        p0: g.views.cast(),
                        k: leaf,
                        n: g.n,
                        b0: false,
                        b1: false,
                        ..Default::default()
                    };
                    pg_op(40, &mut dop)?;
                }
            }
            Ok(())
        });
    }
}
pub(crate) struct LoadDecodePayloadArgs<'a0, 'a1, 'a2> {
    pub(crate) rel: *mut HostRel,
    pub(crate) s: *mut sift_abi::HostF2Scan,
    pub(crate) info: &'a0 CScanPgInfo,
    pub(crate) schema: *const CSiftColSchema,
    pub(crate) lg: *mut CSiftLazyGranule,
    pub(crate) v: *const CGranuleView,
    pub(crate) mask: *const u64,
    pub(crate) nlive: u32,
    pub(crate) n: c_int,
    pub(crate) arows: &'a1 mut [u16],
    pub(crate) views: *mut CColView,
    pub(crate) payload_tids: bool,
    pub(crate) tids_out: &'a2 mut *mut u64,
    pub(crate) gm: *const c_void,
    pub(crate) px: *const sift_abi::HostPendingIndex,
    pub(crate) gcx: *mut sift_abi::HostMemCtx,
    pub(crate) outer_cx: *mut sift_abi::HostMemCtx,
}
pub(crate) unsafe fn load_decode_payload(
    LoadDecodePayloadArgs {
        rel,
        s,
        info,
        schema,
        lg,
        v,
        mask,
        nlive,
        n,
        arows,
        views,
        payload_tids,
        tids_out,
        gm,
        px,
        gcx,
        outer_cx,
    }: LoadDecodePayloadArgs<'_, '_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        let defer = info.flag(FLG_HAS_SINK) && info.flag(FLG_SINK_DEFERRED);
        let nrows = if defer {
            0
        } else {
            sift_f2_scan_active_rows(mask, nlive, n, arows.as_mut_ptr())
        };
        let rows_ptr = if nrows > 0 {
            arows.as_ptr()
        } else {
            ptr::null()
        };
        let mut hit = false;
        if defer {
            if payload_tids && !(*(*lg).loaded.add(SIFT_COL_TID_IDX as usize)) {
                let chunk = SIFT_COL_TID_IDX;
                let mut lop = CScanOp {
                    rel,
                    lg,
                    p0: (&raw const chunk).cast_mut().cast(),
                    n: 1,
                    b0: false,
                    ..Default::default()
                };
                pg_op(9, &mut lop)?;
            }
        } else {
            load_payload_chunks_impl(rel, s, lg, payload_tids)?;
            let mut dop = CScanOp {
                s,
                schema,
                gv: v.cast_mut(),
                n,
                p1: rows_ptr.cast_mut().cast(),
                k: nrows,
                p2: views.cast(),
                b0: false,
                ..Default::default()
            };
            pg_op(41, &mut dop)?;
        }
        if payload_tids {
            *tids_out = pg_alloc_cur((n.max(1) as usize) * size_of::<u64>(), false)?.cast();
            let lim = if info.rowwin_fwd && !info.flag(FLG_HAS_CD) {
                sift_f2_scan_rows_to(mask, n)
            } else {
                n
            };
            let mut top = CScanOp {
                gv: v.cast_mut(),
                n: lim,
                p0: (*tids_out).cast(),
                ..Default::default()
            };
            pg_op(42, &mut top)?;
        }
        if !gm.is_null() {
            if defer {
                if payload_tids {
                    let mut reb = SiftErrBuf::default();
                    let st = crate::guard::run_ffi(&mut reb, || {
                        sift_rs_cdi_remap_tids(gm.cast(), *tids_out, n)
                    });
                    sift_pg_base::pg::error::check_status(st, &reb)?;
                }
                hit = gran_remaps(gm.cast()) && !px.is_null();
            } else {
                let mut gl = F2GroupLoadCtx {
                    rel,
                    schema,
                    lg,
                    v,
                    views,
                    n,
                };
                let mut pop = CScanOp {
                    schema,
                    cx: gcx,
                    p0: gm.cast_mut(),
                    p1: views.cast(),
                    p2: if payload_tids {
                        (*tids_out).cast()
                    } else {
                        ptr::null_mut()
                    },
                    n,
                    b0: true,
                    p3: (&raw mut gl).cast(),
                    ..Default::default()
                };
                pg_op(57, &mut pop)?;
                hit = gran_remaps(gm.cast()) && !px.is_null();
            }
        }
        crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(2, outer_cx);
        Ok(hit)
    }
}
pub(crate) struct EmitDeferredBatchArgs {
    pub(crate) v: *mut CGranuleView,
    pub(crate) g: u32,
    pub(crate) views: *mut CColView,
    pub(crate) tids: *mut u64,
    pub(crate) sink_live: *mut u64,
    pub(crate) sink_maybe: *mut u64,
    pub(crate) n: c_int,
    pub(crate) has_cdi: bool,
    pub(crate) gcx: *mut sift_abi::HostMemCtx,
    pub(crate) outer_cx: *mut sift_abi::HostMemCtx,
}
impl EmitDeferredBatchArgs {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        v: *mut CGranuleView,
        g: u32,
        views: *mut CColView,
        tids: *mut u64,
        sink_live: *mut u64,
        sink_maybe: *mut u64,
        n: c_int,
        has_cdi: bool,
        gcx: *mut sift_abi::HostMemCtx,
        outer_cx: *mut sift_abi::HostMemCtx,
    ) -> Self {
        Self {
            v,
            g,
            views,
            tids,
            sink_live,
            sink_maybe,
            n,
            has_cdi,
            gcx,
            outer_cx,
        }
    }
}
pub(crate) unsafe fn emit_deferred_batch(
    rel: *mut HostRel,
    s: *mut sift_abi::HostF2Scan,
    part: *const CSiftPart,
    pp: *const CPartPreds,
    schema: *const CSiftColSchema,
    lg: *mut CSiftLazyGranule,
    EmitDeferredBatchArgs {
        v,
        g,
        views,
        tids,
        sink_live,
        sink_maybe,
        n,
        has_cdi,
        gcx,
        outer_cx,
    }: EmitDeferredBatchArgs,
) -> Result<(), SiftError> {
    let mut dctx = F2DeferredLoadCtx {
        rel,
        s,
        part,
        pp,
        schema,
        lg,
        v,
        g,
        views,
        live: sink_live,
        maybe: sink_maybe,
        n,
        has_cdi,
        gcx,
        outer_cx,
    };
    let mut op = CScanOp {
        s,
        p0: views.cast(),
        p1: tids.cast(),
        p2: sink_live.cast(),
        p3: sink_maybe.cast(),
        p4: (&raw mut dctx).cast(),
        n,
        ..Default::default()
    };
    pg_op(43, &mut op)
}
pub(crate) struct EmitRowsMaskArgs {
    pub(crate) n: c_int,
    pub(crate) check_pdel: bool,
    pub(crate) px: *const sift_abi::HostPendingIndex,
}
impl EmitRowsMaskArgs {
    #[inline(always)]
    pub(crate) fn new(n: c_int, check_pdel: bool, px: *const sift_abi::HostPendingIndex) -> Self {
        Self { n, check_pdel, px }
    }
}

pub(crate) unsafe fn emit_rows_mask(
    s: *mut sift_abi::HostF2Scan,
    schema: *const CSiftColSchema,
    views: *const CColView,
    tids: &[u64],
    mask: &[u64],
    live_mask: Option<&[u64]>,
    EmitRowsMaskArgs { n, check_pdel, px }: EmitRowsMaskArgs,
) -> Result<(), SiftError> {
    unsafe {
        let nr = n.max(0) as usize;
        let ts = tids;
        let mut rows = [0u16; SIFT_GRANULE_ROWS];
        let mut yes = [false; SIFT_GRANULE_ROWS];
        let cnt = extract_mask_rows(
            mask,
            live_mask,
            ts,
            nr,
            |tid| check_pdel && !px.is_null() && sift_scan_pg_pdel_has(px, tid),
            &mut rows,
            Some(&mut yes),
        );
        for i in 0..cnt {
            let r = rows[i] as usize;
            scan_emit_impl(
                s,
                schema,
                ts[r],
                if yes[i] { V_YES as i32 } else { V_MAYBE as i32 },
                views,
                r as i32,
            )?;
        }
        Ok(())
    }
}
