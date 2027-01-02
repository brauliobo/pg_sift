use crate::f2::consts::SEC_GRANULE_TSTRIDE;
use crate::f2::manifest::col_delta_idx::CColView;
use crate::f2::manifest::col_delta_overlay::CSiftColDeltaGranMap;
use crate::f2::manifest::common::SIFT_CD_ATT_TID_REMAP;
use crate::f2::storage::abi::structs::{CSiftColSchema, CSiftPart};
use crate::f2::storage::build::scan::op_dispatch::scan_mask_intersect;
use crate::f2::storage::build::scan::sparse_run::{emit_deferred_batch, emit_rows_mask, load_decode_payload};
use crate::f2::storage::build::scan::types::{
    CGranuleView, CPartPreds, CScanPgInfo, CSiftLazyGranule, FLG_HAS_SINK, FLG_HEAP_DECIDE, FLG_SINK_MAYBE,
    FLG_TIDS_UNNEEDED, GSTAT_BYTES_COMP, GSTAT_DIRTY, GSTAT_POINT_ROWS, SIFT_CFILT_WORDS, SIFT_DV_MASK_WORDS,
    SIFT_POINT_ROWS_MAX, SIFT_SEL_SLACK, STAT_LATE_SKIPPED, STAT_STRIDES_PRUNED, V_MAYBE, V_NO, V_YES, load_dead_mask,
    sift_scan_pg_gran_stat, sift_scan_pg_pdel_has, sift_scan_pg_stat,
};
use crate::f2::storage::build::scan::{
    load_pred_chunks_impl, scan_emit_impl, scan_sink_bitmap_impl, sift_f2_scan_active_rows, sift_f2_scan_bitmap_answers,
};
use crate::f2::storage::col_delta::srv_scan::sift_cdi_map_granule;
use crate::f2::storage::common::pg_alloc_cur;
use crate::f2::storage::l0::delvec::CDvGran;
use crate::f2::storage::l0::zone_verdict::SiftZone;
use crate::f2::storage::part::base::api::sift_part_section;
use crate::f2::storage::part::pin_scan::sift_f2_exc_has;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr::from_ref;
use sift_abi::format::SIFT_GRANULE_ROWS;
use sift_abi::{HostF2Scan, HostPendingIndex, HostRel, HostSnap};
use sift_f2_l0::scan_algo::{
    active_bitmap_init, apply_residual_verdicts, extract_mask_rows, filter_pdel_from_masks, filter_pdel_live_only,
    subtract_dead_mask, time_stride_prune,
};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::McxtRef;
use sift_pg_table::types::CSiftColDeltaPartMap;
use sift_vec::rows::count_rows;
const HEAP_DECIDE_ROWS: u32 = 64;
#[repr(C)]
#[derive(Debug)]
pub struct F2DeferredLoadCtx {
    pub rel: *mut sift_abi::HostRel,
    pub s: *mut sift_abi::HostF2Scan,
    pub part: *const CSiftPart,
    pub pp: *const CPartPreds,
    pub schema: *const CSiftColSchema,
    pub lg: *mut CSiftLazyGranule,
    pub v: *const CGranuleView,
    pub g: u32,
    pub views: *mut CColView,
    pub live: *const u64,
    pub maybe: *const u64,
    pub n: c_int,
    pub has_cdi: bool,
    pub gcx: *mut sift_abi::HostMemCtx,
    pub outer_cx: *mut sift_abi::HostMemCtx,
}
#[repr(C)]
#[derive(Debug)]
pub struct F2GroupLoadCtx {
    pub rel: *mut sift_abi::HostRel,
    pub schema: *const CSiftColSchema,
    pub lg: *mut CSiftLazyGranule,
    pub v: *const CGranuleView,
    pub n: c_int,
}
#[inline]
pub(crate) fn gran_remaps(gm: Option<&CSiftColDeltaGranMap>) -> bool {
    gm.is_some_and(|g| (g.attnum_bloom & crate::f2::manifest::col_delta::cd_att_bit(SIFT_CD_ATT_TID_REMAP)) != 0)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_run_granule_impl(
    rel: &HostRel,
    s: &HostF2Scan,
    schema: &CSiftColSchema,
    part: &CSiftPart,
    pp: &CPartPreds,
    dg: Option<&CDvGran>,
    px: Option<&HostPendingIndex>,
    snap: Option<&HostSnap>,
    gcx: McxtRef<'_>,
    g: u32,
    lg: &mut CSiftLazyGranule,
    decided: &mut [bool],
    exceptions: &[bool],
    mask: Option<&[u64]>,
    mut ncand: c_int,
    cand: &mut [u16],
    mut pend_hit: bool,
    stride_zone: Option<&SiftZone>,
    outer_cx: McxtRef<'_>,
) -> Result<(), SiftError> {
    unsafe {
        let rec_sl = opt_slice(lg.rec.cast::<u8>(), lg.gd.data_len as usize);
        let mut v: CGranuleView = super::op_dispatch_ops::scan_granule_open_part(rel, part, rec_sl, &lg.gd)?;
        let n = c_int::from(lg.gd.nrows);
        let nu = n.max(0) as usize;
        let nwords = nu.div_ceil(64);
        let mut dead = [0u64; SIFT_DV_MASK_WORDS];
        let mut active = [0u64; SIFT_CFILT_WORDS + 2];
        let mut sink_live = [0u64; SIFT_CFILT_WORDS + 2];
        let mut sink_maybe = [0u64; SIFT_CFILT_WORDS + 2];
        let info = CScanPgInfo::load(s);
        if ncand >= 0 && !info.cands.is_null() {
            let chunk = (*(*info.cands).pred).col + 1;
            let bytes = super::op_dispatch_ops::scan_lazy_granule_load(rel, lg, &[chunk])?;
            sift_scan_pg_gran_stat(s, GSTAT_BYTES_COMP, bytes);
            let (vn, vk) = super::op_dispatch_ops::scan_point_cands_verify(s, &v, &mut cand[..ncand as usize])?;
            ncand = vn;
            decided[vk as usize] = true;
            sift_scan_pg_gran_stat(s, GSTAT_POINT_ROWS, ncand.max(0) as u64);
        }
        let cands_opt = (ncand >= 0).then(|| &cand[..ncand as usize]);
        active_bitmap_init(cands_opt, nu, &mut active[..nwords]);
        if let Some(m) = mask {
            scan_mask_intersect(Some(m), &mut active[..nwords], nu);
        }
        if let Some(sz) = stride_zone {
            if !sift_part_section(part, SEC_GRANULE_TSTRIDE).is_null()
                && !sift_f2_exc_has(pp.exc, pp.nexc, g, pp.stride_leaf)
                && !((sz.min_bits as i64) >= pp.stride_lo && (sz.max_bits as i64) <= pp.stride_hi)
            {
                let (strides_ptr, nstrides) = super::op_dispatch::scan_read_tstride(rel, part, g, n)?;
                let strides = opt_slice(strides_ptr, nstrides.max(0) as usize);
                let pruned = if strides.len() <= 64 {
                    let mut pairs = [(0i64, 0i64); 64];
                    for (dst, st) in pairs.iter_mut().zip(strides) {
                        *dst = (st.time_min, st.time_max);
                    }
                    time_stride_prune(&pairs[..strides.len()], pp.stride_lo, pp.stride_hi, &mut active[..nwords])
                } else {
                    let pairs: Vec<(i64, i64)> = strides.iter().map(|st| (st.time_min, st.time_max)).collect();
                    time_stride_prune(&pairs, pp.stride_lo, pp.stride_hi, &mut active[..nwords])
                };
                sift_scan_pg_stat(STAT_STRIDES_PRUNED, pruned);
                crate::c::sift_host_free(strides_ptr);
            }
        } else {
            (crate::host::bindings().agg.sift_f2_scan_stride_mask)(rel, part, pp, g, n, &mut active[..nwords])?;
        }
        let gm = sift_cdi_map_granule(pp.cd_map.cast(), g).cast::<CSiftColDeltaGranMap>().as_ref();
        let has_cdi = gm.is_some();
        let need_tids = !(info.flag(FLG_TIDS_UNNEEDED) && !pend_hit && !has_cdi);
        let (mut tids, mut any_dead, dv_done, mut live) = super::op_dispatch_ops::scan_bridge_probe_and_filter(
            rel,
            s,
            pp.cd_map.cast::<CSiftColDeltaPartMap>().as_ref(),
            pp,
            g,
            lg,
            &mut v,
            dg,
            px,
            pend_hit,
            snap,
            &mut active[..nwords],
            &mut dead,
            exceptions,
            decided,
        )?;
        if live == 0 {
            sift_scan_pg_stat(STAT_LATE_SKIPPED, 1);
            return Ok(());
        }
        if info.rowwin_hi != 0 {
            live = (crate::host::bindings().agg.sift_f2_scan_window)(s, &mut active[..nwords]);
            if live == 0 {
                return Ok(());
            }
        }
        let few =
            info.flag(FLG_HEAP_DECIDE) && !info.bridge.is_null() && count_rows(&active[..nwords]) <= HEAP_DECIDE_ROWS;
        if sift_f2_scan_bitmap_answers(s, decided, pend_hit, few) {
            return scan_sink_bitmap_impl(s, schema, dg, snap, &active[..nwords], n);
        }
        let all_decided = decided[..info.npreds.max(0) as usize].iter().all(|&d| d);
        if !dv_done {
            any_dead = load_dead_mask(dg, snap, &mut dead)?;
        }
        if any_dead {
            sift_scan_pg_gran_stat(s, GSTAT_DIRTY, nu as u64);
        }
        if any_dead && !dv_done {
            live = subtract_dead_mask(&mut active[..nwords], &dead[..nwords], nwords);
            if live == 0 {
                sift_scan_pg_stat(STAT_LATE_SKIPPED, 1);
                return Ok(());
            }
        }
        let nc = schema.ncols().max(1);
        let views_ptr = pg_alloc_cur(nc * size_of::<CColView>(), true)?.cast::<CColView>();
        let views = opt_slice_mut(views_ptr, nc);
        let nw_s = nwords.max(1);
        let emit_def = |lg_r: &mut CSiftLazyGranule,
                        gv_r: &mut CGranuleView,
                        views_r: &mut [CColView],
                        tids_p: *mut u64,
                        live_s: &[u64],
                        maybe_s: &[u64]| {
            let tid_opt = (!tids_p.is_null()).then(|| opt_slice(tids_p, nu));
            emit_deferred_batch(
                rel, s, part, pp, schema, lg_r, gv_r, g, views_r, tid_opt, live_s, maybe_s, n, has_cdi, gcx, outer_cx,
            )
        };
        if few {
            let hv = if (info.sink_leaves.is_null() || info.nsink_leaves == 0) && all_decided {
                V_YES as c_int
            } else {
                V_MAYBE as c_int
            };
            let _outer = sift_pg_base::pg::PgMcxtGuard::switch_to(outer_cx);
            if info.flag(FLG_HAS_SINK) {
                if hv == V_MAYBE as i32 && !info.flag(FLG_SINK_MAYBE) {
                    super::op_dispatch_ops::scan_sink_verdict(s, V_MAYBE as i32, &mut sink_live, &mut sink_maybe, 0)?;
                }
                if hv == V_YES as i32 {
                    sink_live[..nwords].copy_from_slice(&active[..nwords]);
                } else {
                    sink_maybe[..nwords].copy_from_slice(&active[..nwords]);
                }
                return emit_def(lg, &mut v, views, tids, &sink_live[..nw_s], &sink_maybe[..nw_s]);
            } else if hv != V_NO as i32 {
                let tids_sl = opt_slice(tids, nu);
                for (w, &word) in active[..nwords].iter().enumerate() {
                    let mut bits = word;
                    while bits != 0 {
                        let r = w * 64 + bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        scan_emit_impl(s, schema, tids_sl[r], hv, Some(views), r as c_int)?;
                    }
                }
            }
            return Ok(());
        }
        let mut arows = [0u16; SIFT_POINT_ROWS_MAX + SIFT_SEL_SLACK];
        let run_payload = |lg_r: &mut CSiftLazyGranule,
                           gv_r: &CGranuleView,
                           mask_s: &[u64],
                           nlive: u32,
                           ar: &mut [u16],
                           views_r: &mut [CColView],
                           want_tids: bool,
                           tids_r: &mut *mut u64|
         -> Result<bool, SiftError> {
            let (hit, new_tids) =
                load_decode_payload(rel, s, schema, lg_r, gv_r, mask_s, nlive, n, ar, views_r, want_tids, gm, px, gcx)?;
            if want_tids {
                *tids_r = new_tids;
            }
            Ok(hit)
        };
        if all_decided {
            let payload_tids = need_tids && tids.is_null();
            pend_hit |= run_payload(lg, &v, &active[..nwords], live, &mut arows, views, payload_tids, &mut tids)?;
            let _outer = sift_pg_base::pg::PgMcxtGuard::switch_to(outer_cx);
            if info.flag(FLG_HAS_SINK) {
                sink_live[..nwords].copy_from_slice(&active[..nwords]);
                if pend_hit
                    && !dv_done
                    && let Some(px_ref) = px
                {
                    let ts = opt_slice(tids, nu);
                    filter_pdel_live_only(&mut sink_live[..nwords], ts, nwords, |tid| {
                        sift_scan_pg_pdel_has(px_ref, tid)
                    });
                }
                return emit_def(lg, &mut v, views, tids, &sink_live[..nw_s], &sink_maybe[..nw_s]);
            }
            return emit_rows_mask(
                s,
                schema,
                views,
                opt_slice(tids, nu),
                &active[..nwords],
                None,
                n,
                pend_hit && !dv_done,
                px,
            );
        }
        load_pred_chunks_impl(rel, s, schema, lg, decided)?;
        let nrows = sift_f2_scan_active_rows(&active[..nwords], live, n, &mut arows[..SIFT_POINT_ROWS_MAX]);
        let rows_opt = (nrows > 0).then(|| &arows[..nrows as usize]);
        super::op_dispatch_ops::scan_decode_views(&info, schema, &v, Some(decided), n, rows_opt, views)?;
        if let Some(gm_ref) = gm {
            let gl = F2GroupLoadCtx { rel: rel.as_ptr(), schema, lg, v: &v, n };
            super::op_dispatch_ops::scan_cdi_patch_granule(schema, gcx, gm_ref, views, None, n, &gl)?;
            pend_hit |= gran_remaps(Some(gm_ref)) && px.is_some();
        }
        let mut act_rows = [0u16; SIFT_GRANULE_ROWS];
        let mut verdicts = [0u8; SIFT_GRANULE_ROWS];
        let nact = extract_mask_rows(&active[..nwords], None, &[], nu, |_| false, &mut act_rows, None);
        for i in 0..nact {
            verdicts[i] = (crate::host::bindings().agg.sift_f2_row_verdict)(
                &*from_ref(schema).cast(),
                s,
                views,
                decided,
                c_int::from(act_rows[i]),
            )? as u8;
        }
        let mut res_active = [0u64; SIFT_CFILT_WORDS + 2];
        let (res_n, has_maybe) = apply_residual_verdicts(
            &act_rows[..nact],
            &verdicts[..nact],
            nwords,
            &mut sink_live[..nwords],
            &mut sink_maybe[..nwords],
            &mut res_active[..nwords],
        );
        if res_n == 0 {
            sift_scan_pg_stat(STAT_LATE_SKIPPED, 1);
            return Ok(());
        }
        let payload_tids = (need_tids || pend_hit || has_maybe) && tids.is_null();
        pend_hit |= run_payload(lg, &v, &res_active[..nwords], res_n, &mut arows, views, payload_tids, &mut tids)?;
        let _outer = sift_pg_base::pg::PgMcxtGuard::switch_to(outer_cx);
        if pend_hit
            && !dv_done
            && let Some(px_ref) = px
        {
            let ts = opt_slice(tids, nu);
            filter_pdel_from_masks(
                &mut res_active[..nwords],
                &mut sink_live[..nwords],
                Some(&mut sink_maybe[..nwords]),
                ts,
                nwords,
                |tid| sift_scan_pg_pdel_has(px_ref, tid),
            );
        }
        if info.flag(FLG_HAS_SINK) {
            if !info.flag(FLG_SINK_MAYBE) {
                for w in 0..nwords {
                    let word = sink_maybe[w];
                    if word != 0 {
                        let r = (w * 64 + word.trailing_zeros() as usize) as c_int;
                        super::op_dispatch_ops::scan_sink_verdict(
                            s,
                            V_MAYBE as i32,
                            &mut sink_live,
                            &mut sink_maybe,
                            r,
                        )?;
                    }
                }
            }
            return emit_def(lg, &mut v, views, tids, &sink_live[..nw_s], &sink_maybe[..nw_s]);
        }
        emit_rows_mask(
            s,
            schema,
            views,
            opt_slice(tids, nu),
            &res_active[..nwords],
            Some(&sink_live[..nwords]),
            n,
            false,
            None,
        )
    }
}
