//! L0 slab pruning, deferred leaf loading, and two-stage late-materialization
//! granule execution (`sift_f2_slab_wanted`, `sift_f2_scan_run_granule`).

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_l0::scan_algo::{
    active_bitmap_init, active_rows_sparse, apply_residual_verdicts, collect_unloaded_leaf_chunks,
    compute_deferred_active_mask, extract_mask_rows, filter_pdel_from_masks, filter_pdel_live_only,
    slab_batch_page_has_overlap, slab_href_any_wanted, subtract_dead_mask, time_stride_prune,
};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;

use crate::f2_part_l0_ffi::zone_verdict::SiftZone;
use crate::f2_storage::col_delta::srv_scan::{sift_cdi_map_granule, sift_cdi_map_patch};
use crate::f2_storage::col_delta::{McxtGuard, run_pg, run_pg_out};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2Rel, CSiftPart, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::err_from_buf;
use crate::f2d_storage_ffi::f2_root_ffi::sift_f2_spec_key_sig;
use crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_has;
use crate::f2d_storage_ffi::prune_ffi::{sift_f2_l0_bounds_wanted, sift_f2_part_overlaps};
use crate::f2e_f2agg_ffi::scan_chunk_filter::sift_f2_colview_decoded_bytes;
use crate::f2e_f2agg_ffi::scan_verdict::{
    sift_f2_heap_verdict, sift_f2_row_verdict, sift_f2_scan_few_rows, sift_f2_scan_rows_to,
    sift_f2_scan_window,
};
use crate::flip7_core_root::tidbridge_probe::sift_tidbridge_probe_tid;
use crate::r3_f2_fm_ffi::col_delta_idx::CColView;
use crate::r3_f2_fm_ffi::col_delta_idx::patch::exports::{
    sift_cdi_gran_group_leaves, sift_rs_cdi_schema_parent,
};
use crate::r3_f2_fm_ffi::col_delta_idx::patch::sift_rs_cdi_remap_tids;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_gp_ffi::l0_ffi::hot::sift_r3_l0_slab_is_dir;
use crate::r3_f2_gp_ffi::l0_ffi::href_fetch::{sift_r3_l0_href_refs, sift_r3_l0_slab_is_href};
use crate::r3_f2_gp_ffi::proj_scan_ffi::CTimeStride;
use crate::r3_f2_gp_ffi::scan_ffi::sparse_run::{
    emit_deferred_batch, emit_rows_mask, load_decode_payload,
};
use crate::r3_f2_gp_ffi::scan_ffi::types::{
    CGranuleView, CPartPreds, CScanOp, CScanPgInfo, CSiftLazyGranule, FLG_HAS_CD, FLG_HAS_SINK,
    FLG_HEAP_DECIDE, FLG_KEYS_IN_OR_MULTI, FLG_SINK_DEFERRED, FLG_SINK_MAYBE, FLG_TID_RANGE,
    FLG_TIDS_UNNEEDED, GSTAT_BYTES_COMP, GSTAT_BYTES_DEC, GSTAT_DIRTY, GSTAT_POINT_ROWS,
    SIFT_CFILT_WORDS, SIFT_COL_TID_IDX, SIFT_DV_MASK_WORDS, SIFT_POINT_ROWS_MAX, SIFT_SEL_SLACK,
    STAT_LATE_SKIPPED, STAT_STRIDES_PRUNED, V_MAYBE, V_NO, V_YES, load_dead_mask, pg_op,
    sift_scan_pg_gran_stat, sift_scan_pg_misc_cb, sift_scan_pg_pdel_has, sift_scan_pg_stat,
};
use crate::r3_f2_gp_ffi::scan_ffi::{
    load_payload_chunks_impl, load_pred_chunks_impl, scan_emit_impl, scan_sink_bitmap_impl,
    sift_f2_scan_active_rows, sift_f2_scan_bitmap_answers,
};
use crate::r3_f2_gp_ffi::scope_free;
use crate::r3_f2_gp_ffi::uniq_ffi::CL0HeapRef;
use crate::r3_f2_pc_ffi::pg_alloc_cur;

use sift_abi::format::SIFT_GRANULE_ROWS;
const SIFT_TIDPROBE_NO: c_int = 0;
const INVALID_BLK: u32 = u32::MAX;
const SEC_GRANULE_TSTRIDE: u16 = SiftSectionTag::SecGranuleTstride as u16;
const SIFT_L0_SLAB_HDR: usize = 40;
const SIFT_L0_COMPACT_HDR: usize = 16;
const SIFT_L0_BATCH_BYTES_OFF: usize = 4;
const SIFT_L0_BATCH_FLAGS_OFF: usize = 2;
const SIFT_L0_BATCH_KEY_LO_OFF: usize = 16;
const SIFT_L0_BATCH_KEY_HI_OFF: usize = 56;
const SIFT_L0_BATCH_ROW_COMPACT: u16 = 1;

#[repr(C)]
struct F2DeferredLoadCtx {
    rel: *mut c_void,
    s: *mut c_void,
    part: *const CSiftPart,
    pp: *const CPartPreds,
    schema: *const CSiftColSchema,
    lg: *mut CSiftLazyGranule,
    v: *const CGranuleView,
    g: u32,
    views: *mut CColView,
    live: *const u64,
    maybe: *const u64,
    n: c_int,
    has_cdi: bool,
    gcx: *mut c_void,
    outer_cx: *mut c_void,
}

#[repr(C)]
struct F2GroupLoadCtx {
    rel: *mut c_void,
    schema: *const CSiftColSchema,
    lg: *mut CSiftLazyGranule,
    v: *const CGranuleView,
    views: *mut CColView,
    n: c_int,
}

#[inline]
unsafe fn gran_remaps(gm: *const c_void) -> bool {
    if gm.is_null() {
        return false;
    }
    let bloom = unsafe {
        (*gm.cast::<crate::r3_f2_fm_ffi::col_delta_overlay::CSiftColDeltaGranMap>()).attnum_bloom
    };
    (bloom & crate::f2_storage::col_delta::cd_att_bit(0)) != 0
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn scan_run_granule_impl(
    rel: *mut c_void,
    s: *mut c_void,
    schema: *const CSiftColSchema,
    part: *const CSiftPart,
    pp: *const CPartPreds,
    dg: *const c_void,
    px: *const c_void,
    snap: *mut c_void,
    gcx: *mut c_void,
    g: u32,
    lg: *mut CSiftLazyGranule,
    decided: *mut bool,
    exceptions: *const bool,
    mask: *const u64,
    mut ncand: c_int,
    cand: *const u16,
    mut pend_hit: bool,
    stride_zone: *const SiftZone,
    outer_cx: *mut c_void,
) -> Result<(), SiftError> {
    let mut v: CGranuleView = unsafe { zeroed() };
    let mut gop = CScanOp {
        rel,
        part,
        lg,
        gv: &raw mut v,
        ..Default::default()
    };
    pg_op(11, &mut gop)?;
    let n = c_int::from(unsafe { (*lg).gd.nrows });
    let nu = n.max(0) as usize;
    let nwords = nu.div_ceil(64);
    let mut dead = [0u64; SIFT_DV_MASK_WORDS];
    let mut active = [0u64; SIFT_CFILT_WORDS + 2];
    let mut sink_live = [0u64; SIFT_CFILT_WORDS + 2];
    let mut sink_maybe = [0u64; SIFT_CFILT_WORDS + 2];
    let info = unsafe { CScanPgInfo::load(s) };
    if ncand >= 0 && !info.cands.is_null() {
        let chunk = unsafe { (*(*info.cands).pred).col } + 1;
        let mut lop = CScanOp {
            rel,
            lg,
            p0: (&chunk as *const c_int).cast_mut().cast(),
            n: 1,
            b0: false,
            ..Default::default()
        };
        pg_op(9, &mut lop)?;
        unsafe { sift_scan_pg_gran_stat(s, GSTAT_BYTES_COMP, lop.u0) };
        let mut vop = CScanOp {
            s,
            gv: &raw mut v,
            p0: cand.cast_mut().cast(),
            n: ncand,
            ..Default::default()
        };
        pg_op(59, &mut vop)?;
        ncand = vop.n;
        unsafe {
            *decided.add(vop.k as usize) = true;
            sift_scan_pg_gran_stat(s, GSTAT_POINT_ROWS, ncand.max(0) as u64);
        }
    }
    let cands_opt = if ncand >= 0 {
        Some(unsafe { crate::guard::opt_slice(cand, ncand as usize) })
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
        unsafe { sift_scan_pg_misc_cb(11, &mut iop) };
    }
    let ppr = unsafe { &*pp };
    if !stride_zone.is_null() {
        let sz = unsafe { &*stride_zone };
        if !unsafe { sift_part_section(part.cast(), SEC_GRANULE_TSTRIDE) }.is_null()
            && !unsafe { sift_f2_exc_has(ppr.exc, ppr.nexc, g, ppr.stride_leaf) }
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
            let strides = unsafe {
                crate::guard::opt_slice(sop.p0.cast::<CTimeStride>(), sop.n.max(0) as usize)
            };
            let pairs: Vec<(i64, i64)> = strides
                .iter()
                .map(|st| (st.time_min, st.time_max))
                .collect();
            let pruned =
                time_stride_prune(&pairs, ppr.stride_lo, ppr.stride_hi, &mut active[..nwords]);
            unsafe {
                sift_scan_pg_stat(STAT_STRIDES_PRUNED, pruned);
                crate::c_host::sift_host_free(sop.p0);
            }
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
    let gm = unsafe { sift_cdi_map_granule(ppr.cd_map.cast(), g) };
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
        unsafe { sift_scan_pg_stat(STAT_LATE_SKIPPED, 1) };
        return Ok(());
    }
    if info.rowwin_hi != 0 {
        live = unsafe { sift_f2_scan_window(s, active.as_mut_ptr(), n) };
        if live == 0 {
            return Ok(());
        }
    }
    let few = info.flag(FLG_HEAP_DECIDE)
        && !info.bridge.is_null()
        && unsafe { sift_f2_scan_few_rows(active.as_ptr(), n) };
    if unsafe { sift_f2_scan_bitmap_answers(s, decided, pend_hit, few) } {
        return unsafe { scan_sink_bitmap_impl(s, schema, dg, snap, active.as_ptr(), n) };
    }
    let dec_sl = unsafe { crate::guard::opt_slice(decided, info.npreds.max(0) as usize) };
    let all_decided = dec_sl.iter().all(|&d| d);
    if !dv_done {
        any_dead = unsafe { load_dead_mask(dg, snap, &mut dead)? };
    }
    if any_dead {
        unsafe { sift_scan_pg_gran_stat(s, GSTAT_DIRTY, nu as u64) };
    }
    if any_dead && !dv_done {
        live = subtract_dead_mask(&mut active[..nwords], &dead[..nwords], nwords);
        if live == 0 {
            unsafe { sift_scan_pg_stat(STAT_LATE_SKIPPED, 1) };
            return Ok(());
        }
    }
    let views = pg_alloc_cur(
        (unsafe { (*schema).ncols }.max(1) as usize) * size_of::<CColView>(),
        true,
    )?
    .cast::<CColView>();
    if few {
        let hv = unsafe { sift_f2_heap_verdict(s, decided) } as c_int;
        unsafe { crate::f2_storage::col_delta::sift_cd_pg_mcxt_op(2, outer_cx) };
        if info.flag(FLG_HAS_SINK) {
            if hv == V_MAYBE && !info.flag(FLG_SINK_MAYBE) {
                let mut sop = CScanOp {
                    s,
                    k: V_MAYBE,
                    p0: sink_live.as_mut_ptr().cast(),
                    p1: sink_maybe.as_mut_ptr().cast(),
                    n: 0,
                    ..Default::default()
                };
                pg_op(46, &mut sop)?;
            }
            if hv == V_YES {
                sink_live[..nwords].copy_from_slice(&active[..nwords]);
            } else {
                sink_maybe[..nwords].copy_from_slice(&active[..nwords]);
            }
            return unsafe {
                emit_deferred_batch(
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
                )
            };
        } else if hv != V_NO {
            for (w, &word) in active[..nwords].iter().enumerate() {
                let mut bits = word;
                while bits != 0 {
                    let r = w * 64 + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    unsafe { scan_emit_impl(s, schema, *tids.add(r), hv, views, r as c_int)? };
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
                       tids_r: &mut *mut u64| unsafe {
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
                let ts = unsafe { crate::guard::opt_slice(tids, nu) };
                filter_pdel_live_only(&mut sink_live[..nwords], ts, nwords, |tid| unsafe {
                    sift_scan_pg_pdel_has(px, tid)
                });
            }
            return unsafe {
                emit_deferred_batch(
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
                )
            };
        }
        return unsafe {
            emit_rows_mask(
                s,
                schema,
                views,
                tids,
                &active[..nwords],
                None,
                n,
                pend_hit && !dv_done,
                px,
            )
        };
    }
    unsafe { load_pred_chunks_impl(rel, s, schema, lg, decided)? };
    let nrows = unsafe { sift_f2_scan_active_rows(active.as_ptr(), live, n, arows.as_mut_ptr()) };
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
        pend_hit |= unsafe { gran_remaps(gm.cast()) } && !px.is_null();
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
        verdicts[i] = unsafe {
            sift_f2_row_verdict(
                schema.cast(),
                s,
                views.cast(),
                decided,
                c_int::from(act_rows[i]),
            )
        } as u8;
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
        unsafe { sift_scan_pg_stat(STAT_LATE_SKIPPED, 1) };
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
        let ts = unsafe { crate::guard::opt_slice(tids, nu) };
        filter_pdel_from_masks(
            &mut res_active[..nwords],
            &mut sink_live[..nwords],
            Some(&mut sink_maybe[..nwords]),
            ts,
            nwords,
            |tid| unsafe { sift_scan_pg_pdel_has(px, tid) },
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
                        k: V_MAYBE,
                        p0: sink_live.as_mut_ptr().cast(),
                        p1: sink_maybe.as_mut_ptr().cast(),
                        n: r,
                        ..Default::default()
                    };
                    pg_op(46, &mut sop)?;
                }
            }
        }
        return unsafe {
            emit_deferred_batch(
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
            )
        };
    }
    unsafe {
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

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_scan_run_granule`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scan_run_granule(
    rel: *mut c_void,
    s: *mut c_void,
    schema: *const CSiftColSchema,
    part: *const CSiftPart,
    pp: *const CPartPreds,
    dg: *const c_void,
    px: *const c_void,
    snap: *mut c_void,
    gcx: *mut c_void,
    g: u32,
    lg: *mut CSiftLazyGranule,
    decided: *mut bool,
    exceptions: *const bool,
    mask: *const u64,
    ncand: c_int,
    cand: *const u16,
    pend_hit: bool,
    stride_zone: *const SiftZone,
    outer_cx: *mut c_void,
) {
    run_pg(rel, || {
        // SAFETY: caller upholds valid pointers.
        unsafe {
            scan_run_granule_impl(
                rel,
                s,
                schema,
                part,
                pp,
                dg,
                px,
                snap,
                gcx,
                g,
                lg,
                decided,
                exceptions,
                mask,
                ncand,
                cand,
                pend_hit,
                stride_zone,
                outer_cx,
            )
        }
    });
}
