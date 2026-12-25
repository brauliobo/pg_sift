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
use crate::r3_f2_gp_ffi::scan_ffi::types::{
    CGranuleView, CPartPreds, CScanOp, CScanPgInfo, CSiftLazyGranule, FLG_HAS_CD, FLG_HAS_SINK,
    FLG_HEAP_DECIDE, FLG_KEYS_IN_OR_MULTI, FLG_SINK_DEFERRED, FLG_SINK_MAYBE, FLG_TID_RANGE,
    FLG_TIDS_UNNEEDED, GSTAT_BYTES_COMP, GSTAT_BYTES_DEC, GSTAT_DIRTY, GSTAT_POINT_ROWS,
    SIFT_CFILT_WORDS, SIFT_COL_TID_IDX, SIFT_DV_MASK_WORDS, SIFT_POINT_ROWS_MAX, SIFT_SEL_SLACK,
    STAT_LATE_SKIPPED, STAT_STRIDES_PRUNED, V_MAYBE, V_NO, V_YES, pg_op, rel_key_sig,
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

unsafe fn slab_href_wanted(
    rel: *mut c_void,
    info: &CScanPgInfo,
    e: *const CSiftPartitionEntry,
    l0_head: u32,
) -> Result<bool, SiftError> {
    let mut n = 0u32;
    let mut refs_ptr: *mut CL0HeapRef = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    let st =
        unsafe { sift_r3_l0_href_refs(rel, (*e).part_id, l0_head, &mut n, &mut refs_ptr, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let refs = unsafe { crate::guard::opt_slice(refs_ptr, n as usize) };
    let tids: Vec<u64> = refs.iter().map(|r| r.ctid.to_u64()).collect();
    let blks: Vec<u32> = refs
        .iter()
        .map(|r| (u32::from(r.ctid.bi_hi) << 16) | u32::from(r.ctid.bi_lo))
        .collect();
    if !refs_ptr.is_null() {
        unsafe { scope_free(refs_ptr.cast()) };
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
                unsafe {
                    (sift_tidbridge_probe_tid(info.bridge.cast(), tid, &mut score) as i32)
                        != SIFT_TIDPROBE_NO
                }
            }
        },
    ))
}

unsafe fn slab_batch_chain_wanted(
    rel: *mut c_void,
    info: &CScanPgInfo,
    e: *const CSiftPartitionEntry,
    l0_head: u32,
) -> Result<bool, SiftError> {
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
                let mut bd: CSiftPartDesc = unsafe { zeroed() };
                bd.part_gen = u64::MAX;
                bd.key_lo.copy_from_slice(lo);
                bd.key_hi.copy_from_slice(hi);
                unsafe {
                    sift_f2_part_overlaps(
                        (&bd as *const CSiftPartDesc).cast(),
                        info.keys_ptr.cast(),
                    )
                }
            },
        );
        blk = op.g0;
        if any {
            break;
        }
    }
    Ok(any)
}

pub(crate) unsafe fn slab_wanted_impl(
    rel: *mut c_void,
    s: *const c_void,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
) -> Result<bool, SiftError> {
    let l0_head = if tv.is_null() {
        INVALID_BLK
    } else {
        unsafe { (*tv).l0_head }
    };
    let info = unsafe { CScanPgInfo::load(s) };
    let key_sig = unsafe { rel_key_sig(rel) };
    if !unsafe {
        sift_f2_l0_bounds_wanted(
            tv.cast(),
            info.keys_ptr.cast(),
            info.time_ptr.cast(),
            key_sig,
        )
    } {
        return Ok(false);
    }
    let pid = unsafe { (*e).part_id };
    let mut is_dir = false;
    let mut eb1 = SiftErrBuf::zeroed();
    let st1 = unsafe { sift_r3_l0_slab_is_dir(rel, pid, l0_head, &mut is_dir, &mut eb1) };
    if st1 != SiftStatus::Ok {
        return Err(err_from_buf(st1, &eb1));
    }
    if is_dir {
        return Ok(true);
    }
    let mut is_href = false;
    let mut eb2 = SiftErrBuf::zeroed();
    let st2 = unsafe { sift_r3_l0_slab_is_href(rel, pid, l0_head, &mut is_href, &mut eb2) };
    if st2 != SiftStatus::Ok {
        return Err(err_from_buf(st2, &eb2));
    }
    if (info.flag(FLG_TID_RANGE) || !info.bridge.is_null()) && is_href {
        return unsafe { slab_href_wanted(rel, &info, e, l0_head) };
    }
    if info.flag(FLG_KEYS_IN_OR_MULTI) && !is_href {
        return unsafe { slab_batch_chain_wanted(rel, &info, e, l0_head) };
    }
    Ok(true)
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_slab_wanted`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_slab_wanted(
    rel: *mut c_void,
    s: *const c_void,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
) -> bool {
    run_pg_out(rel, false, || {
        // SAFETY: caller upholds valid pointers.
        unsafe { slab_wanted_impl(rel, s, e, tv) }
    })
}

/// # Safety
/// Deferred leaf loader callback installed on `SiftF2Batch.load_leaves`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scan_deferred_load_leaves(
    ctx: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
    mask: *const u64,
    n: c_int,
) {
    let d = unsafe { &*ctx.cast::<F2DeferredLoadCtx>() };
    run_pg(d.rel, || {
        if nleaves <= 0 {
            return Ok(());
        }
        let _mg = unsafe { McxtGuard::switch_to(d.gcx) };
        let nc_sch = unsafe { (*d.schema).ncols }.max(0) as usize;
        let mut leaf_vec: Vec<c_int> =
            unsafe { crate::guard::opt_slice(leaves, nleaves as usize) }.to_vec();
        let mut full_decode = false;
        if d.has_cdi {
            let gm = unsafe { sift_cdi_map_granule((*d.pp).cd_map.cast(), d.g) };
            if !gm.is_null() {
                let mut parent = ptr::null_mut();
                let mut peb = SiftErrBuf::zeroed();
                let pst = unsafe {
                    sift_rs_cdi_schema_parent(d.schema.cast(), d.gcx.cast(), &mut parent, &mut peb)
                };
                if pst != SiftStatus::Ok {
                    return Err(err_from_buf(pst, &peb));
                }
                let mut extra = vec![0i32; nc_sch];
                let nextra = unsafe {
                    sift_cdi_gran_group_leaves(
                        gm.cast(),
                        parent,
                        nc_sch as c_int,
                        extra.as_mut_ptr(),
                        nc_sch as c_int,
                    )
                };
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
                Some(unsafe { crate::guard::opt_slice(mask, nw) })
            } else {
                None
            };
            let l_opt = if d.live.is_null() {
                None
            } else {
                Some(unsafe { crate::guard::opt_slice(d.live, nw) })
            };
            let mb_opt = if d.maybe.is_null() {
                None
            } else {
                Some(unsafe { crate::guard::opt_slice(d.maybe, nw) })
            };
            let mut active = [0u64; 130];
            let (has_m, any_set, cnt) =
                compute_deferred_active_mask(m_opt, l_opt, mb_opt, nu, &mut active);
            if has_m && any_set {
                nrows = active_rows_sparse(&active, cnt, nu, &mut arows[..SIFT_POINT_ROWS_MAX])
                    as c_int;
            }
        }
        let rows_ptr = if nrows > 0 {
            arows.as_ptr()
        } else {
            ptr::null()
        };
        let loaded = unsafe { crate::guard::opt_slice((*d.lg).loaded, nc_sch + 1) };
        let chunks = collect_unloaded_leaf_chunks(
            &leaf_vec,
            |leaf| leaf < nc_sch && !unsafe { (*d.views.add(leaf)).isnull }.is_null(),
            loaded,
        );
        if !chunks.is_empty() {
            let mut lop = CScanOp {
                rel: d.rel,
                s: d.s,
                lg: d.lg,
                p0: chunks.as_ptr().cast_mut().cast(),
                n: chunks.len() as c_int,
                p1: rows_ptr.cast_mut().cast(),
                k: nrows,
                b0: true,
                ..Default::default()
            };
            pg_op(9, &mut lop)?;
        }
        let info = unsafe { CScanPgInfo::load(d.s) };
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
            unsafe { sift_scan_pg_misc_cb(5, &mut mop) };
            if unsafe { (*d.views.add(lu)).isnull }.is_null() {
                let mut want_dict = false;
                if !info.sink_dict.is_null() {
                    for j in 0..info.nsink_leaves.max(0) as usize {
                        if unsafe { *info.sink_leaves.add(j) == leaf && *info.sink_dict.add(j) } {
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
                    let bdec = unsafe {
                        sift_f2_colview_decoded_bytes(d.views.add(lu).cast(), d.n, rows_ptr, nrows)
                    };
                    unsafe { sift_scan_pg_gran_stat(d.s, GSTAT_BYTES_DEC, bdec) };
                }
                any_decoded = true;
            } else if mop.b1 && unsafe { (*d.views.add(lu)).xpay }.is_null() {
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
            unsafe {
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
        }
        Ok(())
    });
}

/// # Safety
/// Group-leaf loader callback for `sift_cdi_patch_granule`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scan_group_load_leaves(
    ctx: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
) {
    let g = unsafe { &*ctx.cast::<F2GroupLoadCtx>() };
    run_pg(g.rel, || {
        let nc = unsafe { (*g.schema).ncols };
        let ls = unsafe { crate::guard::opt_slice(leaves, nleaves.max(0) as usize) };
        let mut chunks = Vec::new();
        for &leaf in ls {
            if leaf >= 0
                && leaf < nc
                && unsafe { (*g.views.add(leaf as usize)).isnull }.is_null()
                && !unsafe { *(*g.lg).loaded.add((leaf + 1) as usize) }
            {
                chunks.push(leaf + 1);
            }
        }
        if !chunks.is_empty() {
            let mut lop = CScanOp {
                rel: g.rel,
                lg: g.lg,
                p0: chunks.as_ptr().cast_mut().cast(),
                n: chunks.len() as c_int,
                b0: false,
                ..Default::default()
            };
            pg_op(9, &mut lop)?;
        }
        for &leaf in ls {
            if leaf >= 0 && leaf < nc && unsafe { (*g.views.add(leaf as usize)).isnull }.is_null() {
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn load_decode_payload(
    rel: *mut c_void,
    s: *mut c_void,
    info: &CScanPgInfo,
    schema: *const CSiftColSchema,
    lg: *mut CSiftLazyGranule,
    v: *const CGranuleView,
    mask: *const u64,
    nlive: u32,
    n: c_int,
    arows: &mut [u16],
    views: *mut CColView,
    payload_tids: bool,
    tids_out: &mut *mut u64,
    gm: *const c_void,
    px: *const c_void,
    gcx: *mut c_void,
    outer_cx: *mut c_void,
) -> Result<bool, SiftError> {
    let defer = info.flag(FLG_HAS_SINK) && info.flag(FLG_SINK_DEFERRED);
    let nrows = if defer {
        0
    } else {
        unsafe { sift_f2_scan_active_rows(mask, nlive, n, arows.as_mut_ptr()) }
    };
    let rows_ptr = if nrows > 0 {
        arows.as_ptr()
    } else {
        ptr::null()
    };
    let mut hit = false;
    if defer {
        if payload_tids && !unsafe { *(*lg).loaded.add(SIFT_COL_TID_IDX as usize) } {
            let chunk = SIFT_COL_TID_IDX;
            let mut lop = CScanOp {
                rel,
                lg,
                p0: (&chunk as *const c_int).cast_mut().cast(),
                n: 1,
                b0: false,
                ..Default::default()
            };
            pg_op(9, &mut lop)?;
        }
    } else {
        unsafe { load_payload_chunks_impl(rel, s, lg, payload_tids)? };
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
            unsafe { sift_f2_scan_rows_to(mask, n) }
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
                let mut reb = SiftErrBuf::zeroed();
                let st = unsafe { sift_rs_cdi_remap_tids(gm.cast(), *tids_out, n, &mut reb) };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &reb));
                }
            }
            hit = unsafe { gran_remaps(gm) } && !px.is_null();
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
            hit = unsafe { gran_remaps(gm) } && !px.is_null();
        }
    }
    unsafe { crate::f2_storage::col_delta::sift_cd_pg_mcxt_op(2, outer_cx) };
    Ok(hit)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn emit_deferred_batch(
    rel: *mut c_void,
    s: *mut c_void,
    part: *const CSiftPart,
    pp: *const CPartPreds,
    schema: *const CSiftColSchema,
    lg: *mut CSiftLazyGranule,
    v: *mut CGranuleView,
    g: u32,
    views: *mut CColView,
    tids: *mut u64,
    sink_live: *mut u64,
    sink_maybe: *mut u64,
    n: c_int,
    has_cdi: bool,
    gcx: *mut c_void,
    outer_cx: *mut c_void,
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn emit_rows_mask(
    s: *mut c_void,
    schema: *const CSiftColSchema,
    views: *const CColView,
    tids: *const u64,
    mask: &[u64],
    live_mask: Option<&[u64]>,
    n: c_int,
    check_pdel: bool,
    px: *const c_void,
) -> Result<(), SiftError> {
    let nr = n.max(0) as usize;
    let ts = unsafe { crate::guard::opt_slice(tids, nr) };
    let mut rows = [0u16; SIFT_GRANULE_ROWS];
    let mut yes = [false; SIFT_GRANULE_ROWS];
    let cnt = extract_mask_rows(
        mask,
        live_mask,
        ts,
        nr,
        |tid| check_pdel && !px.is_null() && unsafe { sift_scan_pg_pdel_has(px, tid) },
        &mut rows,
        Some(&mut yes),
    );
    for i in 0..cnt {
        let r = rows[i] as usize;
        unsafe {
            scan_emit_impl(
                s,
                schema,
                ts[r],
                if yes[i] { V_YES } else { V_MAYBE },
                views,
                r as c_int,
            )?
        };
    }
    Ok(())
}
