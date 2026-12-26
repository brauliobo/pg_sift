//! Rust-side dispatcher for Format 2.0 store scan/filter/view ops (30, 31, 32),
//! replacing `store_pg_op_scan` in `src/host_pg/f2_store_pg_scan.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::col::{
    SIFT_COLOP_CONTAINS, SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_ICONTAINS,
    SIFT_COLOP_IN, SIFT_COLOP_ISNULL, SIFT_COLOP_LE, SIFT_COLOP_LT, SIFT_COLOP_NE,
    SIFT_COLOP_NOTIN, SIFT_COLOP_NOTNULL, SIFT_COLOP_PREFIX, SIFT_COLOP_SUFFIX,
};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi_structs::{CSiftPart, CSiftPartitionEntry};
use crate::f2d_storage_ffi::compact_core_ffi::pg_try::{part_has_col_delta, pg_try};

use super::op_dispatch::{
    CSiftPendDelIndex, pin_slot_attach, pin_slot_detach, sift_f2st_phase_visit,
};
use super::types::{
    CStorePgOp, PG_INVALID_BLOCK, SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_TAIL_BACKED,
    pg_alloc0, store_op_c,
};
use super::types_scan::{CSiftDynStats, CSiftPartDict, CSiftStoreScan, CSiftStoreScanOpts};

/// Mirror of `SiftScanRowMask` (`src/core/scan_types.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
struct CSiftScanRowMask {
    rows: unsafe extern "C" fn(*const c_void, u64, u32) -> *const u64,
    arg: *const c_void,
}

/// Full mirror of `SiftParPartRef` (`src/core/f2/par_part.h`, 456 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
struct CParPartRefFull {
    _hdr: [u8; 16],
    _desc: [u8; 312],
    part_id: u64,
    manifest_gen: u64,
    manifest_ver: u64,
    col_delta: [u64; 4],
    l0_slab_blk: u32,
    pend_del_blk: u32,
    g_base: u32,
    entry_flags: u32,
    manifest_blk: u32,
    l0_head: u32,
    pd_head: u32,
    key_lo: [u8; 40],
    cd_view_off: u32,
}
const _: () = assert!(size_of::<CParPartRefFull>() == 456);

use crate::f2d_storage_ffi::f2_storage_api::{sift_dyn_find_subcol, sift_dyn_part_attno};
use crate::f2d_storage_ffi::stor_pg::gbuf_pg::sift_f2_gbuf_open_sliced;
use crate::r3_f2as_ffi::trampolines_ext::{
    sift_f2_scan_sink, sift_f2_scan_sink_maybe, sift_store_prefetch_advance,
    sift_store_prefetch_close, sift_store_prefetch_morsel, sift_store_prefetch_window,
};

#[inline]
unsafe fn sift_col_delta_view_tail(view: *const c_void, entry: *const c_void) -> *const c_void {
    unsafe {
        crate::r3_tbl2_ffi::pg_leaf::cd_disk::sift_col_delta_view_tail(view.cast(), entry.cast())
            .cast()
    }
}

#[inline]
unsafe fn sift_col_delta_patch_widened(
    gb: *const c_void,
    attnum: i16,
    scale: u8,
    isnull: *mut bool,
    s: *mut *const c_char,
    slen: *mut u32,
) {
    unsafe {
        crate::r3_tbl2_ffi::pg_leaf::cd_fold::sift_col_delta_patch_widened(
            gb.cast(),
            attnum,
            scale,
            isnull,
            s,
            slen,
        );
    }
}

#[inline]
unsafe fn sift_dyn_part_stats(p: *const c_void) -> CSiftDynStats {
    let s = unsafe { crate::f2d_storage_ffi::f2_storage_api::sift_dyn_part_stats(p) };
    // SAFETY: layout-identical 56-byte `#[repr(C)]` mirrors of `SiftDynStats`.
    unsafe { ptr::read((&raw const s).cast()) }
}

#[inline]
unsafe fn sift_dyn_subcol_zone(p: *const c_void, subcol: c_int, g: u32) -> *const c_void {
    unsafe { crate::f2d_storage_ffi::f2_storage_api::sift_dyn_subcol_zone(p, subcol, g).cast() }
}

#[inline]
unsafe fn list_free(list: *mut c_void) {
    unsafe { crate::f2::storage::compact::exec_core::f2cv_vac_op::list_free(list) };
}

#[inline]
unsafe fn sift_cfilt_compile(cp: *mut c_void, def: *const c_void, p: *const c_void) -> bool {
    unsafe { crate::r3_col_ffi::gran_tramps::sift_cfilt_compile(cp, def, p) }
}

#[inline]
unsafe fn sift_granule_filter_compressed_live_ex(
    v: *const c_void,
    cp: *const c_void,
    live: *const u64,
    out_mask: *mut u64,
    recheck_mask: *mut u64,
    has_recheck: *mut bool,
) -> c_int {
    unsafe {
        crate::r3_col_ffi::gran_tramps::sift_granule_filter_compressed_live_ex(
            v,
            cp,
            live,
            out_mask,
            recheck_mask,
            has_recheck,
        )
    }
}

#[inline]
unsafe fn sift_part_dict_load(
    rel: *mut c_void,
    part: *const c_void,
    col: c_int,
    kind: c_int,
) -> *const CSiftPartDict {
    (unsafe { crate::r3_col_ffi::gran_tramps_b::sift_part_dict_load(rel, part, col, kind) }).cast()
}

#[inline]
unsafe fn sift_dict_pred_prepare(
    p: *const c_void,
    n: u32,
    off: *const u32,
    bytes: *const c_char,
) -> *mut c_void {
    unsafe { crate::r3_col_ffi::gran_tramps::sift_dict_pred_prepare(p, n, off, bytes) }
}

#[inline]
unsafe fn sift_fsst_pred_prepare(fsst: *const c_void, p: *const c_void) -> *mut c_void {
    unsafe { crate::r3_col_ffi::gran_tramps::sift_fsst_pred_prepare(fsst, p) }
}

#[inline]
unsafe fn sift_granule_exc_payload(
    v: *const c_void,
    col: c_int,
    i: c_int,
    len: *mut u32,
) -> *const c_char {
    unsafe { crate::r3_col_ffi::gran_tramps::sift_granule_exc_payload(v.cast(), col, i, len) }
}

#[inline]
unsafe fn sift_granule_str_codes(
    v: *const c_void,
    col: c_int,
    codes: *mut u32,
    isnull: *mut bool,
    dict: *mut c_void,
) -> bool {
    unsafe { crate::r3_col_ffi::gran_tramps_b::sift_granule_str_codes(v, col, codes, isnull, dict) }
}

#[inline]
unsafe fn sift_granule_tags(v: *const c_void, col: c_int, tag: *mut u8) -> c_int {
    unsafe { crate::r3_col_ffi::gran_tramps_b::sift_granule_tags(v, col, tag) }
}

#[inline]
pub(crate) fn colop_prior(op: c_int, unit: f64, null_pass: f64) -> (f64, f64) {
    let op_u = op as u32;
    if op_u == SIFT_COLOP_ISNULL {
        return (null_pass, 0.1);
    }
    if op_u == SIFT_COLOP_NOTNULL {
        return (1.0 - null_pass, 0.1);
    }
    if op_u == SIFT_COLOP_CONTAINS || op_u == SIFT_COLOP_ICONTAINS || op_u == SIFT_COLOP_SUFFIX {
        return (0.2, 15.0);
    }
    let pass = match op_u {
        x if x == SIFT_COLOP_EQ => 0.1,
        x if x == SIFT_COLOP_IN || x == SIFT_COLOP_PREFIX => 0.2,
        x if x == SIFT_COLOP_LT
            || x == SIFT_COLOP_LE
            || x == SIFT_COLOP_GT
            || x == SIFT_COLOP_GE =>
        {
            0.5
        }
        x if x == SIFT_COLOP_NE || x == SIFT_COLOP_NOTIN => 0.9,
        _ => 0.5,
    };
    (pass, unit)
}

#[inline]
pub(crate) fn skip_kind_is_bloom(sk: c_int) -> bool {
    sk == 4 || sk == 5
}

pub(crate) fn dispatch_scan_op(op: c_int, a: &mut CStorePgOp) -> Result<(), SiftError> {
    match op {
        30 => dispatch_op30(a),
        31 => dispatch_op31(a),
        32 => dispatch_op32(a),
        _ => store_op_c(op, a),
    }
}

fn dispatch_op30(a: &mut CStorePgOp) -> Result<(), SiftError> {
    match a.n0 {
        6 => {
            store_op_c(30, a)?;
            let rel = a.p0;
            let snap = a.p1;
            let mut n: c_int = 0;
            let np = &raw mut n;
            let dead = unsafe {
                pg_try(move || {
                    crate::r3_f2_gp_ffi::l0_ffi::stage_api::sift_stage_dead(rel, snap, np)
                })?
            };
            a.p2 = dead.cast();
            a.n1 = n;
            Ok(())
        }
        5 => {
            unsafe { sift_f2st_phase_visit(1) };
            if a.p0.is_null() {
                a.p2 = ptr::null_mut();
                return Ok(());
            }
            let px = pg_alloc0(ptr::null_mut(), size_of::<CSiftPendDelIndex>())?
                .cast::<CSiftPendDelIndex>();
            // SAFETY: `px` is freshly zero-allocated.
            unsafe {
                let fn_ptr: unsafe extern "C" fn(*mut c_void, u64) -> bool =
                    *(&raw const a.p0).cast();
                (*px).lookup = Some(fn_ptr);
                (*px).arg = a.p1;
                (*px).tid_max = u64::MAX;
                (*px).blk_bloom = u64::MAX;
            }
            a.p2 = px.cast();
            Ok(())
        }
        13 => {
            unsafe { pin_slot_attach(a.p0.cast(), a.p1.cast(), a.p2.cast()) };
            Ok(())
        }
        14 => {
            unsafe { pin_slot_detach(a.p0.cast()) };
            Ok(())
        }
        _ => {
            let ap: *mut CStorePgOp = a;
            unsafe {
                pg_try(move || {
                    let a = &mut *ap;
                    match a.n0 {
                        0 => {
                            a.b0 = crate::r3_tbl2_ffi::tbl_f2_api_cache::sift_tbl_f2_vis_row(
                                a.p0,
                                a.p1,
                                a.u0 as u16,
                                a.p2,
                            );
                        }
                        1 => {
                            let _ = crate::r3_tbl2_ffi::tbl_f2_api_cache::sift_tbl_f2_vis_granule(
                                a.p0,
                                a.p1,
                                ptr::null(),
                                a.p2.cast(),
                            );
                        }
                        2 => {
                            a.p3 = if a.b0 {
                                crate::r3_tbl2_ffi::tbl_f2_api_cache::sift_tbl_f2_pending_index_head(
                                    a.p0,
                                    a.u0,
                                    a.u1 as u32,
                                    a.p1,
                                )
                            } else {
                                crate::f2d_storage_ffi::f2_root_ffi::sift_f2_pending_index_head(
                                    a.p0,
                                    a.u0,
                                    a.u1 as u32,
                                    a.p1,
                                    a.p2,
                                )
                            };
                        }
                        3 => {
                            crate::r3_f2_gp_ffi::del_ops_ffi::pend::stamp::sift_pdel_idx_release(
                                a.p0.cast(),
                                a.p1.cast(),
                            );
                        }
                        4 => {
                            a.p2 = crate::f2d_storage_ffi::f2_root_ffi::sift_f2_staged_index(
                                a.p0.cast(),
                                a.n1,
                            );
                        }
                        7 => {
                            crate::r3_tbl2_ffi::tbl_f2_api_cache::sift_tbl_f2_predicate_scan(
                                a.p0, a.p1,
                            );
                            crate::r3_tbl2_ffi::tbl_f2_api_cache::sift_tbl_f2_vis_begin(
                                a.p2, a.p0, a.p1,
                            );
                        }
                        8 => {
                            let mut sc: f32 = 0.0;
                            a.n1 = crate::flip7_core_root::tidbridge_probe::sift_tidbridge_probe_tid(
                                a.p0.cast(),
                                a.u0,
                                &mut sc,
                            ) as c_int;
                            a.d0 = f64::from(sc);
                        }
                        9 => {
                            a.b0 =
                                crate::flip7_core_root::tidbridge_probe::sift_tidbridge_granule_may_match(
                                    a.p0.cast(),
                                    a.u0,
                                    a.u1,
                                    a.u2,
                                );
                        }
                        10 => {
                            a.b0 = crate::f2_store::cube::scope::sift_scope_router_wants(
                                a.p0.cast(),
                                a.u0,
                                a.u1 as u32,
                            );
                        }
                        11 => {
                            a.p2 = crate::r3_f2_gp_ffi::gbuf_ffi::dv::sift_f2_pin_dv_granule(
                                a.p0,
                                a.p1,
                                a.u0 as u32,
                            )
                            .cast_mut()
                            .cast();
                        }
                        12 => {
                            a.p2 =
                                crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_f2_pin_tidx(a.p0, a.p1)
                                    .cast_mut();
                        }
                        15 => {
                            a.b0 =
                                crate::f2d_storage_ffi::f2_root_scan_ffi::pin_win::sift_pin_win_take_table(
                                    a.p0.cast(),
                                    a.p1,
                                    a.p2,
                                    a.p3,
                                    a.p4.cast(),
                                    a.u0 as u32,
                                    a.b1,
                                    a.p5,
                                    a.u1 as *mut c_void,
                                );
                        }
                        16 => {
                            crate::f2d_storage_ffi::f2_root_scan_ffi::pin_win::sift_pin_win_table_preds(
                                a.p0.cast(),
                                a.p1,
                                a.p2,
                                a.n1,
                            );
                        }
                        _ => {}
                    }
                })
            }
        }
    }
}

/// Mirror of `SiftPartReadPage` (`src/col/f2/part/format.h`, 8208 bytes).
#[repr(C)]
struct CSiftPartReadPage {
    part: *const c_void,
    block: u32,
    data: [u8; 8192],
}
const _: () = assert!(size_of::<CSiftPartReadPage>() == 8208);

fn dispatch_op31(a: &mut CStorePgOp) -> Result<(), SiftError> {
    match a.n0 {
        19 | 21 | 30 => store_op_c(31, a),
        20 => {
            let l = a.p0;
            unsafe { pg_try(move || list_free(l)) }
        }
        12 => {
            let rp = pg_alloc0(a.p1, size_of::<CSiftPartReadPage>())?;
            // SAFETY: `a.p0` is a valid `CSiftPart`.
            unsafe {
                let part = &mut *a.p0.cast::<CSiftPart>();
                part.read_page = rp;
                part.read_page_mask = 0;
            }
            Ok(())
        }
        22 => {
            unsafe { sift_f2st_phase_visit(if a.n1 == 0 { 2 } else { 3 }) };
            Ok(())
        }
        29 => {
            let items = super::op_spec::pg_list_ptrs(a.p0)?;
            if items.is_empty() {
                return Ok(());
            }
            let n = items.len();
            let parent = a.p1;
            let ptrs = items.as_ptr();
            unsafe {
                pg_try(move || {
                    for i in 0..n {
                        crate::r3_f2_gp_ffi::del_ops_ffi::pend::stamp::sift_pdel_idx_release(
                            (*ptrs.add(i)).cast(),
                            parent.cast(),
                        );
                    }
                })
            }
        }
        _ => dispatch_op31_try(a),
    }
}

fn dispatch_op31_try(a: &mut CStorePgOp) -> Result<(), SiftError> {
    let ap: *mut CStorePgOp = a;
    unsafe {
        pg_try(move || {
            let a = &mut *ap;
            match a.n0 {
                0 => {
                    a.p4 = sift_f2_gbuf_open_sliced(a.p0, a.p1, a.p2, a.u0 as u32, a.p3);
                }
                1 => {
                    crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_f2_gbuf_unref(a.p0);
                }
                2 => {
                    a.u0 = crate::r3_f2_gp_ffi::gbuf_ffi::slice::sift_f2_gbuf_ensure_chunks(
                        a.p0,
                        a.p1,
                        a.p2.cast(),
                        a.n1,
                    );
                }
                3 => {
                    a.p2 = crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_f2_gbuf_tids(a.p0)
                        .cast_mut()
                        .cast();
                }
                4 => {
                    crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_f2_gbuf_decode(a.p0, a.n1, a.n2);
                }
                5 => {
                    a.p3 = crate::r3_tbl2_ffi::cd_api_io::sift_col_delta_scan_begin(
                        a.p0, a.p1, a.p2, false,
                    )
                    .cast();
                }
                6 => {
                    a.p3 = crate::r3_tbl2_ffi::cd_api_io::sift_col_delta_scan_granule(
                        a.p0.cast(),
                        a.p1,
                        a.p2,
                        a.u0 as u32,
                    )
                    .cast_mut();
                }
                7 => {
                    crate::r3_tbl2_ffi::cd_api_io::sift_col_delta_scan_attach(
                        a.p0.cast(),
                        a.p1,
                        a.p2,
                    );
                }
                8 => {
                    a.p2 = sift_col_delta_view_tail(a.p0, a.p1).cast_mut();
                }
                9 => {
                    sift_col_delta_patch_widened(
                        a.p0,
                        a.n1 as i16,
                        a.n2 as u8,
                        a.p1.cast(),
                        a.p2.cast(),
                        a.p3.cast(),
                    );
                }
                10 => {
                    crate::r3_f2_fm_ffi::fm_entry_ffi::sift_cdi_patch_granule_att(
                        a.p0.cast(),
                        a.n1,
                        a.p1.cast(),
                        a.p2.cast(),
                        a.p3.cast(),
                        ptr::null_mut(),
                        a.n2,
                        a.p4.cast(),
                        a.p5,
                        a.u0 as *mut c_void,
                    );
                }
                11 => {
                    a.b0 = part_has_col_delta(a.p0, a.p1.cast());
                }
                13 => {
                    a.n1 = crate::f2d_storage_ffi::prune_ffi::sift_f2_granule_spans(
                        a.p0,
                        a.p1,
                        a.p2,
                        a.p3.cast(),
                        a.p4,
                        a.p5.cast(),
                        a.u0 as *mut sift_abi::HostMemCtx,
                    );
                }
                14 => {
                    a.p5 =
                        crate::f2d_storage_ffi::f2_root_scan_ffi::slab_view::sift_f2_view_matching(
                            a.p0, a.p1, a.p2, a.p3, a.p4,
                        )
                        .cast_mut()
                        .cast();
                }
                15 => {
                    let s = &mut *a.p0.cast::<CSiftStoreScan>();
                    let o = &*s.o;
                    s.f = crate::f2d_storage_ffi::marks_ffi::sift_f2_store_rel(o.store.cast());
                    s.psets = crate::f2e_f2agg_ffi::pred::set::sift_f2_pred_sets_new(
                        s.cx.cast(),
                        o.npreds,
                    )
                    .cast();
                    let ks_ok = crate::f2d_storage_ffi::prune_ffi::sift_f2_key_set(
                        o.rel,
                        (&raw const s.f).cast(),
                        o.preds,
                        o.npreds,
                        (&raw mut s.ks).cast(),
                    );
                    a.b0 = ks_ok
                        && crate::f2d_storage_ffi::prune_ffi::sift_f2_time_window(
                            (&raw const s.f).cast(),
                            o.preds,
                            o.npreds,
                            &raw mut s.tw,
                        );
                    let cols = (*(*o.store).schema).cols;
                    crate::f2d_storage_ffi::marks_ffi::sift_f2_key_plan(
                        (&raw const s.f).cast(),
                        cols.cast(),
                        o.preds,
                        o.npreds,
                        (&raw mut s.ks).cast(),
                        (&raw mut s.plan).cast(),
                    );
                }
                16 => {
                    let o = &*a.p0.cast::<CSiftStoreScanOpts>();
                    if !o.bridge.is_null() {
                        crate::r3_f2as_ffi::scan_fetch_part::sift_f2_scan_set_bridge(
                            o.scan,
                            o.bridge.cast(),
                            o.bridge_seen,
                            o.bridge_skipped,
                        );
                    }
                    if o.nskip_gens > 0 {
                        crate::r3_f2as_ffi::scan_fetch_part::sift_f2_scan_skip_parts(
                            o.scan,
                            o.skip_gens,
                            o.nskip_gens,
                        );
                    }
                    if o.emit_maybe {
                        sift_f2_scan_sink_maybe(o.scan, a.p1, a.p2, o.leaves, o.nleaves);
                    } else {
                        sift_f2_scan_sink(o.scan, a.p1, a.p2, o.leaves, o.nleaves);
                    }
                }
                17 => {
                    let r = &*a.p0.cast::<CParPartRefFull>();
                    let tail_backed = (r.entry_flags & SIFT_PARTENTRY_TAIL_BACKED) != 0;
                    let tv =
                        a.p1.cast::<crate::f2d_storage_ffi::abi_structs::CSiftPartTailView>();
                    *tv = zeroed();
                    (*tv).tail_blk = if tail_backed {
                        r.pend_del_blk
                    } else {
                        PG_INVALID_BLOCK
                    };
                    (*tv).l0_head = r.l0_head;
                    (*tv).pd_head = r.pd_head;
                    (*tv).col_delta = r.col_delta;
                    (*tv).tail_backed = tail_backed;
                    (*tv).has_col_delta = (r.entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
                    if !a.p2.is_null() {
                        crate::r3_tbl2_ffi::cd_api::sift_par_cdview_attach(
                            a.p2,
                            a.u0 as u32,
                            tv.cast(),
                        );
                    }
                    let e = a.p3.cast::<CSiftPartitionEntry>();
                    *e = zeroed();
                    (*e).part_id = r.part_id;
                    (*e).l0_slab_blk = r.l0_slab_blk;
                    (*e).pend_del_blk = r.pend_del_blk;
                    (*e).flags = r.entry_flags;
                    (*e).manifest_gen = r.manifest_gen;
                    (*e).manifest_blk = r.manifest_blk;
                    (*e).key_lo = r.key_lo;
                }
                18 => match a.n1 {
                    0 => sift_store_prefetch_window(a.p0, a.u0 as u32),
                    1 => sift_store_prefetch_morsel(a.p0, a.u0 as u32, a.u1 as u32),
                    2 => sift_store_prefetch_advance(a.p0, a.u0 as u32),
                    3 => sift_store_prefetch_close(a.p0),
                    _ => {
                        a.b0 =
                            crate::r3_f2as_ffi::store_ops_prefetch::sift_store_prefetch_was_offered(
                                a.p0,
                                a.u0 as u32,
                                &mut a.b1,
                            );
                    }
                },
                23 => {
                    let f: unsafe extern "C" fn(*mut c_void, *const c_void) =
                        *(&raw const a.p0).cast();
                    f(a.p1, a.p2);
                }
                24 => {
                    let f: unsafe extern "C" fn(*mut c_void, *const c_void) -> bool =
                        *(&raw const a.p0).cast();
                    a.b0 = f(a.p1, a.p2);
                }
                25 => {
                    let f: unsafe extern "C" fn(*mut c_void) = *(&raw const a.p0).cast();
                    f(a.p1);
                }
                26 => {
                    let rm = &*a.p0.cast::<CSiftScanRowMask>();
                    a.p2 = (rm.rows)(rm.arg, a.u0, a.u1 as u32).cast_mut().cast();
                }
                27 => {
                    let f: unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void) -> bool =
                        *(&raw const a.p0).cast();
                    a.b0 = f(a.p1, a.p2, a.p3);
                }
                28 => {
                    let f: unsafe extern "C" fn(*mut c_void, u32, *mut c_void) -> *mut c_void =
                        *(&raw const a.p0).cast();
                    a.p3 = f(a.p1, a.u0 as u32, a.p2);
                }
                _ => {}
            }
        })
    }
}

fn dispatch_op32(a: &mut CStorePgOp) -> Result<(), SiftError> {
    match a.n0 {
        31 | 32 => store_op_c(32, a),
        33 => {
            use crate::f2_store::tier::policy::{
                ERRCODE_FEATURE_NOT_SUPPORTED, PG_ERROR, pg_ereport,
            };
            if a.n1 == 0 {
                let col = if a.p0.is_null() {
                    ""
                } else {
                    unsafe { core::ffi::CStr::from_ptr(a.p0.cast()) }
                        .to_str()
                        .unwrap_or("")
                };
                pg_ereport(
                    PG_ERROR,
                    ERRCODE_FEATURE_NOT_SUPPORTED,
                    &format!(
                        "a part of the table holds column \"{col}\" in a form the aggregate does not read"
                    ),
                    Some(
                        "VACUUM (FREEZE) the table to rewrite its old parts, or run the statement with sift.enable_agg = off.",
                    ),
                )
            } else if a.n1 == 1 {
                pg_ereport(
                    PG_ERROR,
                    ERRCODE_FEATURE_NOT_SUPPORTED,
                    "a numeric NaN cannot be aggregated on the stored values",
                    Some("Run the statement with sift.enable_agg = off."),
                )
            } else {
                pg_ereport(
                    PG_ERROR,
                    ERRCODE_FEATURE_NOT_SUPPORTED,
                    "a qual of the aggregate cannot be decided on the stored values",
                    Some(
                        "Run the statement with sift.enable_agg = off: the heap decides such a qual.",
                    ),
                )
            }
        }
        1 => {
            let (pass, cost) = colop_prior(a.n1, a.d0, a.d1);
            // SAFETY: `a.p0` and `a.p1` are valid writable `f64` pointers.
            unsafe {
                *a.p0.cast::<f64>() = pass;
                *a.p1.cast::<f64>() = cost;
            }
            Ok(())
        }
        _ => {
            let ap: *mut CStorePgOp = a;
            unsafe {
                pg_try(move || {
                    let a = &mut *ap;
                    match a.n0 {
                        0 => a.b0 = sift_cfilt_compile(a.p0, a.p1, a.p2),
                        2 => crate::f2_store::meta::lazy::sift_lf_init(
                            a.p0.cast(),
                            a.p1.cast(),
                            a.p2,
                            a.p3.cast(),
                            a.n1,
                            false,
                        ),
                        3 => {
                            a.u0 = u64::from(
                                crate::f2_store::meta::lazy::sift_lf_granule(
                                    a.p0.cast(),
                                    a.u0 as u32,
                                    a.u1 as u32,
                                    a.p1.cast(),
                                )
                                .n_active,
                            );
                        }
                        4 => {
                            a.n1 = sift_granule_filter_compressed_live_ex(
                                a.p0,
                                a.p1,
                                a.p2.cast(),
                                a.p3.cast(),
                                a.p4.cast(),
                                &mut a.b0,
                            );
                        }
                        5 => {
                            a.p2 = sift_part_dict_load(a.p0, a.p1, a.n1, a.n2)
                                .cast_mut()
                                .cast();
                        }
                        6 => {
                            let dict = &*a.p1.cast::<CSiftPartDict>();
                            a.p2 = sift_dict_pred_prepare(a.p0, dict.n, dict.off, dict.bytes);
                        }
                        7 => {
                            let dict = &*a.p1.cast::<CSiftPartDict>();
                            a.p2 = sift_fsst_pred_prepare(dict.fsst, a.p0);
                        }
                        8 => {
                            a.p2 =
                                crate::f2d_storage_ffi::trampolines_api::sift_skip_open(a.p0, a.p1)
                                    .cast();
                        }
                        9 => {
                            a.p5 = crate::f2d_storage_ffi::trampolines_api::sift_skip_query(
                                a.p0.cast(),
                                a.p1,
                                a.p2.cast(),
                                a.p3.cast(),
                                a.p4,
                            )
                            .cast();
                        }
                        10 => {
                            let mut sk: c_int = 0;
                            a.n1 = crate::f2d_storage_ffi::trampolines_api::sift_skip_probe_kind(
                                a.p0,
                                a.p1,
                                a.p2.cast(),
                                a.p3.cast(),
                                a.u0 as u32,
                                a.b0,
                                &mut sk,
                            );
                            a.b1 = skip_kind_is_bloom(sk);
                        }
                        11 => {
                            a.p2 = crate::f2d_storage_ffi::trampolines_api::sift_f2_pin_point(
                                a.p0, a.p1,
                            )
                            .cast_mut();
                        }
                        12 => {
                            a.b0 = crate::f2d_storage_ffi::point_dir_ffi::ext::sift_point_dir_cands(
                                a.p0,
                                a.p1,
                                a.p2.cast(),
                                a.p3,
                                a.p4.cast(),
                                a.n1,
                                a.p5.cast(),
                                (a.u0 as *mut c_void).cast(),
                            );
                        }
                        13 => {
                            a.u1 = u64::from(
                                crate::f2d_storage_ffi::point_dir_ffi::ext::sift_point_cands_next(
                                    a.p0.cast(),
                                    a.u0 as u32,
                                ),
                            );
                        }
                        14 => {
                            a.n2 =
                                crate::f2d_storage_ffi::point_dir_ffi::ext::sift_point_cands_rows(
                                    a.p0.cast(),
                                    a.u0 as u32,
                                    a.p1.cast(),
                                    a.n1,
                                );
                        }
                        15 => {
                            a.n2 =
                                crate::f2d_storage_ffi::point_dir_ffi::ext::sift_point_cands_verify(
                                    a.p0.cast(),
                                    a.p1,
                                    a.p2.cast(),
                                    a.n1,
                                );
                        }
                        16 => {
                            crate::f2d_storage_ffi::marks_ffi::sift_f2_seed_filter(
                                a.p0,
                                a.p1,
                                a.p2,
                                a.p3.cast(),
                                a.n1,
                                a.p4,
                            );
                        }
                        17 => {
                            a.p2 = crate::f2d_storage_ffi::trampolines_api::sift_f2_pin_dyn(
                                a.p0, a.p1,
                            )
                            .cast_mut();
                        }
                        18 => {
                            *a.p1.cast::<CSiftDynStats>() = sift_dyn_part_stats(a.p0);
                            a.n1 = c_int::from(sift_dyn_part_attno(a.p0));
                        }
                        19 => {
                            a.n1 = sift_dyn_find_subcol(a.p0, a.p1.cast(), a.u0 as u32);
                        }
                        20 => {
                            a.p2 = sift_dyn_subcol_zone(a.p0, a.n1, a.u0 as u32).cast_mut();
                        }
                        21 => {
                            a.b0 = crate::f2e_f2agg_ffi::scan_zones::sift_f2_zone_admits(
                                a.p0,
                                a.p1.cast(),
                                a.p2,
                                a.p3.cast(),
                                a.u0 as u32,
                                a.u1 as u32,
                                a.p4,
                                a.n1,
                                a.p5.cast(),
                            );
                        }
                        22 => {
                            a.b0 =
                                crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_blocks_pred(
                                    a.p0,
                                    a.p1,
                                    a.p2,
                                    a.p3.cast(),
                                    a.p4.cast(),
                                    a.p5.cast(),
                                    a.n1,
                                    a.u0 as u32,
                                    a.n2,
                                );
                        }
                        23 => {
                            a.n2 = crate::f2e_f2agg_ffi::pred::eval::sift_f2_pred_row(
                                a.p0.cast(),
                                a.p1.cast(),
                                a.p2.cast(),
                                a.p3.cast(),
                                a.n1,
                            ) as c_int;
                        }
                        24 => {
                            a.b0 = crate::f2e_f2agg_ffi::pred::eval::sift_f2_pred_int_refuse(
                                a.p0.cast(),
                                a.p1.cast(),
                                a.p2.cast(),
                                a.n1,
                                a.p3.cast(),
                            );
                        }
                        25 => {
                            let mut len: u32 = 0;
                            a.p1 = sift_granule_exc_payload(a.p0, a.n1, a.n2, &mut len)
                                .cast_mut()
                                .cast();
                            a.u0 = u64::from(len);
                        }
                        26 => {
                            a.b0 =
                                sift_granule_str_codes(a.p0, a.n1, a.p1.cast(), a.p2.cast(), a.p3);
                        }
                        27 => {
                            let _ = sift_granule_tags(a.p0, a.n1, a.p1.cast());
                        }
                        28 => {
                            *a.p3.cast::<crate::f2e_f2agg_ffi::pred::CColView>() =
                                crate::f2d_storage_ffi::view_api::sift_f2_decode_view(
                                    a.p0.cast(),
                                    a.p1,
                                    a.n1,
                                    a.u0 as c_int,
                                    a.b0,
                                    a.p2.cast(),
                                    a.n2,
                                );
                        }
                        29 => {
                            crate::f2d_storage_ffi::view_api::sift_f2_decode_payloads(
                                a.p0,
                                a.n1,
                                a.p1.cast(),
                            );
                        }
                        30 => {
                            crate::f2d_storage_ffi::view_api::sift_f2_decode_elem_view(
                                a.p0.cast(),
                                a.p1,
                                a.n1,
                                a.p2.cast(),
                                a.n2,
                                a.p3.cast(),
                            );
                        }
                        _ => {}
                    }
                })
            }
        }
    }
}
