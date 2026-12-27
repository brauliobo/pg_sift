//! L0 slab pruning, deferred leaf loading, and two-stage late-materialization
//! granule execution (`sift_f2_slab_wanted`, `sift_f2_scan_run_granule`).

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_f2_l0::scan_algo::{
    active_bitmap_init, apply_residual_verdicts, extract_mask_rows, filter_pdel_from_masks,
    filter_pdel_live_only, subtract_dead_mask, time_stride_prune,
};
use sift_host::SiftError;

use crate::f2::manifest::col_delta_idx::CColView;
use crate::f2::storage::abi::structs::{CSiftColSchema, CSiftPart};
use crate::f2::storage::build::proj_scan::CTimeStride;
use crate::f2::storage::build::scan::sparse_run::{
    emit_deferred_batch, emit_rows_mask, load_decode_payload,
};
use crate::f2::storage::build::scan::types::{
    CGranuleView, CPartPreds, CScanOp, CScanPgInfo, CSiftLazyGranule, FLG_HAS_SINK,
    FLG_HEAP_DECIDE, FLG_SINK_MAYBE, FLG_TIDS_UNNEEDED, GSTAT_BYTES_COMP, GSTAT_DIRTY,
    GSTAT_POINT_ROWS, SIFT_CFILT_WORDS, SIFT_DV_MASK_WORDS, SIFT_POINT_ROWS_MAX, SIFT_SEL_SLACK,
    STAT_LATE_SKIPPED, STAT_STRIDES_PRUNED, V_MAYBE, V_NO, V_YES, load_dead_mask, pg_op,
    sift_scan_pg_gran_stat, sift_scan_pg_misc_cb, sift_scan_pg_pdel_has, sift_scan_pg_stat,
};
use crate::f2::storage::build::scan::{
    load_pred_chunks_impl, scan_emit_impl, scan_sink_bitmap_impl, sift_f2_scan_active_rows,
    sift_f2_scan_bitmap_answers,
};
use crate::f2::storage::col_delta::srv_scan::sift_cdi_map_granule;
use crate::f2::storage::common::pg_alloc_cur;
use crate::f2::storage::l0::zone_verdict::SiftZone;
use crate::f2::storage::part::base::read::sift_part_section;
use crate::f2::storage::part::pin_scan::sift_f2_exc_has;
use crate::host::{
    sift_f2_heap_verdict, sift_f2_row_verdict, sift_f2_scan_few_rows, sift_f2_scan_window,
};

use crate::f2::consts::SEC_GRANULE_TSTRIDE;
use sift_abi::format::SIFT_GRANULE_ROWS;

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
    pub views: *mut CColView,
    pub n: c_int,
}

#[inline]
pub(crate) unsafe fn gran_remaps(gm: *const c_void) -> bool {
    if gm.is_null() {
        return false;
    }
    let bloom = unsafe {
        (*gm.cast::<crate::f2::manifest::col_delta_overlay::CSiftColDeltaGranMap>()).attnum_bloom
    };
    (bloom & crate::f2::storage::col_delta::cd_att_bit(0)) != 0
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn scan_run_granule_impl(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    schema: *const CSiftColSchema,
    part: *const CSiftPart,
    pp: *const CPartPreds,
    dg: *const c_void,
    px: *const sift_abi::HostPendingIndex,
    snap: *mut sift_abi::HostSnap,
    gcx: *mut sift_abi::HostMemCtx,
    g: u32,
    lg: *mut CSiftLazyGranule,
    decided: *mut bool,
    exceptions: *const bool,
    mask: *const u64,
    mut ncand: c_int,
    cand: *const u16,
    mut pend_hit: bool,
    stride_zone: *const SiftZone,
    outer_cx: *mut sift_abi::HostMemCtx,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut v: CGranuleView = zeroed();
        let mut gop = CScanOp {
            rel,
            part,
            lg,
            gv: &raw mut v,
            ..Default::default()
        };
        pg_op(11, &mut gop)?;
        let n = c_int::from((*lg).gd.nrows);
        let nu = n.max(0) as usize;
        let nwords = nu.div_ceil(64);
        let mut dead = [0u64; SIFT_DV_MASK_WORDS];
        let mut active = [0u64; SIFT_CFILT_WORDS + 2];
        let mut sink_live = [0u64; SIFT_CFILT_WORDS + 2];
        let mut sink_maybe = [0u64; SIFT_CFILT_WORDS + 2];
        let info = CScanPgInfo::load(s);
        if ncand >= 0 && !info.cands.is_null() {
            let chunk = (*(*info.cands).pred).col + 1;
            let mut lop = CScanOp {
                rel,
                lg,
                p0: (&raw const chunk).cast_mut().cast(),
                n: 1,
                b0: false,
                ..Default::default()
            };
            pg_op(9, &mut lop)?;
            sift_scan_pg_gran_stat(s, GSTAT_BYTES_COMP, lop.u0);
            let mut vop = CScanOp {
                s,
                gv: &raw mut v,
                p0: cand.cast_mut().cast(),
                n: ncand,
                ..Default::default()
            };
            pg_op(59, &mut vop)?;
            ncand = vop.n;

            *decided.add(vop.k as usize) = true;
            sift_scan_pg_gran_stat(s, GSTAT_POINT_ROWS, ncand.max(0) as u64);
        }
        let cands_opt = if ncand >= 0 {
            Some(crate::guard::opt_slice(cand, ncand as usize))
        } else {
            None
        };
        active_bitmap_init(cands_opt, nu, &mut active[..nwords]);
        if !mask.is_null() {
            let mut iop = CScanOp {
                p0: mask.cast_mut().cast(),
                p1: active.as_mut_ptr().cast(),
                n,
                b0: false,
                ..Default::default()
            };
            sift_scan_pg_misc_cb(11, &mut iop);
        }
        let ppr = &*pp;
        if !stride_zone.is_null() {
            let sz = &*stride_zone;
            if !sift_part_section(part, SEC_GRANULE_TSTRIDE).is_null()
                && !sift_f2_exc_has(ppr.exc, ppr.nexc, g, ppr.stride_leaf)
                && !((sz.min_bits as i64) >= ppr.stride_lo && (sz.max_bits as i64) <= ppr.stride_hi)
            {
                let mut sop = CScanOp {
                    rel,
                    part,
                    g,
                    k: n,
                    b0: true,
                    ..Default::default()
                };
                pg_op(44, &mut sop)?;
                let strides =
                    crate::guard::opt_slice(sop.p0.cast::<CTimeStride>(), sop.n.max(0) as usize);
                let pairs: Vec<(i64, i64)> = strides
                    .iter()
                    .map(|st| (st.time_min, st.time_max))
                    .collect();
                let pruned =
                    time_stride_prune(&pairs, ppr.stride_lo, ppr.stride_hi, &mut active[..nwords]);

                sift_scan_pg_stat(STAT_STRIDES_PRUNED, pruned);
                crate::c_host::sift_host_free(sop.p0);
            }
        } else {
            let mut sop = CScanOp {
                rel,
                part,
                pp: pp.cast_mut(),
                g,
                n,
                p0: active.as_mut_ptr().cast(),
                b0: false,
                ..Default::default()
            };
            pg_op(44, &mut sop)?;
        }

        let need_tids = !(info.flag(FLG_TIDS_UNNEEDED) && !pend_hit);
        let gm = sift_cdi_map_granule(ppr.cd_map.cast(), g);
        let has_cdi = !gm.is_null();
        let mut bp = CScanOp {
            rel,
            s,
            pp: pp.cast_mut(),
            g,
            lg,
            gv: &raw mut v,
            dg,
            px,
            b2: pend_hit,
            snap,
            p0: ptr::null_mut(),
            p1: active.as_mut_ptr().cast(),
            p2: dead.as_mut_ptr().cast(),
            p3: exceptions.cast_mut().cast(),
            p4: decided.cast(),
            b0: false,
            b1: false,
            ..Default::default()
        };
        pg_op(45, &mut bp)?;
        let mut tids = bp.p0.cast::<u64>();
        let mut any_dead = bp.b0;
        let dv_done = bp.b1;
        let mut live = bp.u0 as u32;
        if live == 0 {
            sift_scan_pg_stat(STAT_LATE_SKIPPED, 1);
            return Ok(());
        }
        if info.rowwin_hi != 0 {
            live = sift_f2_scan_window(s, active.as_mut_ptr(), n);
            if live == 0 {
                return Ok(());
            }
        }
        let few = info.flag(FLG_HEAP_DECIDE)
            && !info.bridge.is_null()
            && sift_f2_scan_few_rows(active.as_ptr(), n);
        if sift_f2_scan_bitmap_answers(s, decided, pend_hit, few) {
            return scan_sink_bitmap_impl(s, schema, dg, snap, active.as_ptr(), n);
        }
        let dec_sl = crate::guard::opt_slice(decided, info.npreds.max(0) as usize);
        let all_decided = dec_sl.iter().all(|&d| d);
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
        let views = pg_alloc_cur(
            ((*schema).ncols.max(1) as usize) * size_of::<CColView>(),
            true,
        )?
        .cast::<CColView>();
        if few {
            let hv = sift_f2_heap_verdict(s, decided) as c_int;
            crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(2, outer_cx);
            if info.flag(FLG_HAS_SINK) {
                if hv == V_MAYBE as i32 && !info.flag(FLG_SINK_MAYBE) {
                    let mut sop = CScanOp {
                        s,
                        k: V_MAYBE as i32,
                        p0: sink_live.as_mut_ptr().cast(),
                        p1: sink_maybe.as_mut_ptr().cast(),
                        n: 0,
                        ..Default::default()
                    };
                    pg_op(46, &mut sop)?;
                }
                if hv == V_YES as i32 {
                    sink_live[..nwords].copy_from_slice(&active[..nwords]);
                } else {
                    sink_maybe[..nwords].copy_from_slice(&active[..nwords]);
                }
                return emit_deferred_batch(
                    rel,
                    s,
                    part,
                    pp,
                    schema,
                    lg,
                    &raw mut v,
                    g,
                    views,
                    tids,
                    sink_live.as_mut_ptr(),
                    sink_maybe.as_mut_ptr(),
                    n,
                    has_cdi,
                    gcx,
                    outer_cx,
                );
            } else if hv != V_NO as i32 {
                for (w, &word) in active[..nwords].iter().enumerate() {
                    let mut bits = word;
                    while bits != 0 {
                        let r = w * 64 + bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        scan_emit_impl(s, schema, *tids.add(r), hv, views, r as c_int)?;
                    }
                }
            }
            return Ok(());
        }
        let mut arows = [0u16; SIFT_POINT_ROWS_MAX + SIFT_SEL_SLACK];
        let run_payload = |gv_ref: &CGranuleView,
                           mask_p: *const u64,
                           nlive: u32,
                           ar: &mut [u16],
                           want_tids: bool,
                           tids_r: &mut *mut u64| {
            load_decode_payload(
                rel,
                s,
                &info,
                schema,
                lg,
                gv_ref,
                mask_p,
                nlive,
                n,
                ar,
                views,
                want_tids,
                tids_r,
                gm.cast(),
                px,
                gcx,
                outer_cx,
            )
        };
        if all_decided {
            let payload_tids = need_tids && tids.is_null();
            pend_hit |= run_payload(
                &v,
                active.as_ptr(),
                live,
                &mut arows,
                payload_tids,
                &mut tids,
            )?;
            if info.flag(FLG_HAS_SINK) {
                sink_live[..nwords].copy_from_slice(&active[..nwords]);
                if pend_hit && !dv_done && !px.is_null() {
                    let ts = crate::guard::opt_slice(tids, nu);
                    filter_pdel_live_only(&mut sink_live[..nwords], ts, nwords, |tid| {
                        sift_scan_pg_pdel_has(px, tid)
                    });
                }
                return emit_deferred_batch(
                    rel,
                    s,
                    part,
                    pp,
                    schema,
                    lg,
                    &raw mut v,
                    g,
                    views,
                    tids,
                    sink_live.as_mut_ptr(),
                    sink_maybe.as_mut_ptr(),
                    n,
                    has_cdi,
                    gcx,
                    outer_cx,
                );
            }
            return emit_rows_mask(
                s,
                schema,
                views,
                tids,
                &active[..nwords],
                None,
                n,
                pend_hit && !dv_done,
                px,
            );
        }
        load_pred_chunks_impl(rel, s, schema, lg, decided)?;
        let nrows = sift_f2_scan_active_rows(active.as_ptr(), live, n, arows.as_mut_ptr());
        let rows_ptr = if nrows > 0 {
            arows.as_ptr()
        } else {
            ptr::null()
        };
        let mut dop = CScanOp {
            s,
            schema,
            gv: &raw mut v,
            p0: decided.cast(),
            n,
            p1: rows_ptr.cast_mut().cast(),
            k: nrows,
            p2: views.cast(),
            b0: true,
            ..Default::default()
        };
        pg_op(41, &mut dop)?;
        if !gm.is_null() {
            let mut gl = F2GroupLoadCtx {
                rel,
                schema,
                lg,
                v: &v,
                views,
                n,
            };
            let mut pop = CScanOp {
                schema,
                cx: gcx,
                p0: gm.cast_mut().cast(),
                p1: views.cast(),
                p2: ptr::null_mut(),
                n,
                b0: true,
                p3: (&raw mut gl).cast(),
                ..Default::default()
            };
            pg_op(57, &mut pop)?;
            pend_hit |= gran_remaps(gm.cast()) && !px.is_null();
        }
        let mut act_rows = [0u16; SIFT_GRANULE_ROWS];
        let mut verdicts = [0u8; SIFT_GRANULE_ROWS];
        let nact = extract_mask_rows(
            &active[..nwords],
            None,
            &[],
            nu,
            |_| false,
            &mut act_rows,
            None,
        );
        for i in 0..nact {
            verdicts[i] =
                sift_f2_row_verdict(schema.cast(), s, views, decided, c_int::from(act_rows[i]))
                    as u8;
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
        pend_hit |= run_payload(
            &v,
            res_active.as_ptr(),
            res_n,
            &mut arows,
            payload_tids,
            &mut tids,
        )?;
        if pend_hit && !dv_done && !px.is_null() {
            let ts = crate::guard::opt_slice(tids, nu);
            filter_pdel_from_masks(
                &mut res_active[..nwords],
                &mut sink_live[..nwords],
                Some(&mut sink_maybe[..nwords]),
                ts,
                nwords,
                |tid| sift_scan_pg_pdel_has(px, tid),
            );
        }
        if info.flag(FLG_HAS_SINK) {
            if !info.flag(FLG_SINK_MAYBE) {
                for w in 0..nwords {
                    let word = sink_maybe[w];
                    if word != 0 {
                        let r = (w * 64 + word.trailing_zeros() as usize) as c_int;
                        let mut sop = CScanOp {
                            s,
                            k: V_MAYBE as i32,
                            p0: sink_live.as_mut_ptr().cast(),
                            p1: sink_maybe.as_mut_ptr().cast(),
                            n: r,
                            ..Default::default()
                        };
                        pg_op(46, &mut sop)?;
                    }
                }
            }
            return emit_deferred_batch(
                rel,
                s,
                part,
                pp,
                schema,
                lg,
                &raw mut v,
                g,
                views,
                tids,
                sink_live.as_mut_ptr(),
                sink_maybe.as_mut_ptr(),
                n,
                has_cdi,
                gcx,
                outer_cx,
            );
        }

        emit_rows_mask(
            s,
            schema,
            views,
            tids,
            &res_active[..nwords],
            Some(&sink_live[..nwords]),
            n,
            false,
            ptr::null(),
        )
    }
}
