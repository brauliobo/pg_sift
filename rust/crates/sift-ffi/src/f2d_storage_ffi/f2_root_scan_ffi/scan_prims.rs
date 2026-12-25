//! Thin `F2rCall` opcode wrappers for `f2_root_scan_ffi`
//! (`slab_view`, `par`, `locate`, `pin_win`).

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_part::tid_locate::{TidHashHitC, TidIndexEntryC};

pub(super) use super::pin_prims::*;
use crate::f2d_storage_ffi::abi::{CGranuleDesc, CRelFileLocator};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2PartPin, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::f2_cache_ffi::CSiftPlanSnapshot;
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate::CSiftF2Loc;
use crate::r3_f2_gp_ffi::delvec_ffi::CChainStamp;

// ---- slab_view ops (80..89) ----

pub(super) unsafe fn sift_f2s3_slab_rel_loc(rel: *mut c_void, loc_out: *mut CRelFileLocator) {
    unsafe {
        let loc = crate::f2_fsm_manifest_ffi::pg_io::sift_f2_pg_rel_locator(rel);
        core::ptr::copy_nonoverlapping(loc.cast::<CRelFileLocator>(), loc_out, 1);
    }
}

pub(super) unsafe fn sift_f2s3_slab_read_try(
    rel: *mut c_void,
    store: *const c_void,
    part_id: u64,
    head: u32,
    limit: c_int,
    tid: u64,
    rb_out: *mut *mut c_void,
    nrows_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::slab_host::slab_read_rs(
            rel, store, part_id, head, limit, tid, rb_out, nrows_out, err,
        )
    }
}

pub(super) unsafe fn sift_f2s3_slab_build_part_try(
    rel: *mut c_void,
    store: *const c_void,
    part_id: u64,
    rb: *mut c_void,
    copy_first: bool,
    d_out: *mut CSiftPartDesc,
    part_out: *mut *mut CSiftPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::slab_host::slab_build_part_rs(
            rel, store, part_id, rb, copy_first, d_out, part_out, err,
        )
    }
}

pub(super) unsafe fn sift_f2s3_slab_free_rb(rb: *mut c_void) {
    unsafe { crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::sift_rowbuf_free(rb.cast()) };
}

pub(super) unsafe fn sift_f2s3_slab_gate_reread_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = F2rCall::new();
    unsafe { c.e(84, err) }
}

pub(super) unsafe fn sift_f2s3_slab_locate_try(
    rel: *mut c_void,
    store: *const c_void,
    e: *const CSiftPartitionEntry,
    l0_head: u32,
    tid: u64,
    loc_out: *mut c_void,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::slab_host::slab_locate_rs(rel, store, e, l0_head, tid, loc_out, found_out, err)
    }
}

pub(super) unsafe fn sift_f2s3_slab_hydrated_try(
    rel: *mut c_void,
    mcxt: *mut c_void,
    match_fn: *const c_void,
    arg: *mut c_void,
    flush_stage: bool,
    snap_out: *mut *const CSiftPlanSnapshot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::slab_host::slab_hydrated_rs(rel, mcxt, match_fn, arg, flush_stage, snap_out, err)
    }
}

pub(super) unsafe fn sift_f2s3_slab_tail_head(snap: *const CSiftPlanSnapshot, idx: c_int) -> u32 {
    unsafe {
        if (*snap).tails.is_null() {
            sift_abi::pg::INVALID_BLOCK_NUMBER
        } else {
            let tv = (*snap)
                .tails
                .cast::<crate::f2_fsm_manifest_ffi::CSiftPartTailView>()
                .add(idx as usize);
            (*tv).l0_head
        }
    }
}

pub(super) unsafe fn sift_f2s3_slab_flush_part_try(
    rel: *mut c_void,
    store: *const c_void,
    e: *const CSiftPartitionEntry,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::slab_host::slab_flush_part_rs(rel, store, e, ok_out, err) }
}

pub(super) unsafe fn sift_f2s3_slab_visit_keep() {
    let mut c = F2rCall::new();
    unsafe { c.e_void(89) };
}

// ---- par ops (90..99) ----

pub(super) unsafe fn sift_f2s3_par_stream_fixed() -> usize {
    unsafe { super::par_host::par_stream_fixed_rs() }
}

pub(super) unsafe fn sift_f2s3_par_visit_window() {
    let mut c = F2rCall::new();
    unsafe { c.e_void(91) };
}

pub(super) unsafe fn sift_f2s3_par_stream_ref_try(
    stream: *mut c_void,
    r: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::par_host::par_stream_ref_rs(stream, r, err) }
}

pub(super) unsafe fn sift_f2s3_par_stream_parts_try(
    rel: *mut c_void,
    snap: *mut c_void,
    bytes: usize,
    min_bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    match_fn: *const c_void,
    visit: *const c_void,
    state: *mut c_void,
    peak_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::par_host::par_stream_parts_rs(
            rel, snap, bytes, min_bytes, emit, arg, match_fn, visit, state, peak_out, err,
        )
    }
}

pub(super) unsafe fn sift_f2s3_par_plan_build_try(
    scan: *mut c_void,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::par_host::par_plan_build_rs(scan, out, err) }
}

pub(super) unsafe fn sift_f2s3_par_plan_stream_try(
    scan: *mut c_void,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    peak_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::par_host::par_plan_stream_rs(scan, bytes, emit, arg, peak_out, err) }
}

pub(super) unsafe fn sift_f2s3_par_morsel_begin_try(
    scan: *mut c_void,
    sink: *const c_void,
    arg: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
    staged: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::morsel_host::par_morsel_begin_rs(scan, sink, arg, leaves, nleaves, staged, err)
    }
}

pub(super) unsafe fn sift_f2s3_par_morsel_set_view(scan: *mut c_void, view: *const u64) {
    unsafe { super::morsel_host::par_morsel_set_view_rs(scan, view) };
}

pub(super) unsafe fn sift_f2s3_par_morsel_set_cdview(
    scan: *mut c_void,
    read_fn: *const c_void,
    arg: *mut c_void,
) {
    unsafe { super::morsel_host::par_morsel_set_cdview_rs(scan, read_fn, arg) };
}

pub(super) unsafe fn sift_f2s3_par_morsel_run_try(
    scan: *mut c_void,
    r: *const c_void,
    first: u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::morsel_host::par_morsel_run_rs(scan, r, first, n, err) }
}

// ---- locate ops (100..118) ----

pub(super) unsafe fn sift_f2s3_loc_register_cache() {
    let mut c = F2rCall::new();
    unsafe { c.e_void(100) };
}

pub(super) unsafe fn sift_f2s3_loc_rel_meta(
    rel: *mut c_void,
    relid: *mut u32,
    relhash: *mut u32,
    is_index: *mut bool,
) {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    unsafe {
        c.e_void(101);
        *relid = c.u[0] as u32;
        *relhash = c.u[1] as u32;
        *is_index = c.b[0];
    }
}

pub(super) unsafe fn sift_f2s3_loc_tid_limit() -> usize {
    let mut c = F2rCall::new();
    unsafe { c.e_void(102) };
    c.u[0] as usize
}

pub(super) unsafe fn sift_f2s3_loc_pin_gidx(
    pin: *mut CSiftF2PartPin,
    set_val: *mut c_void,
) -> *mut c_void {
    unsafe {
        if !set_val.is_null() {
            (*pin).gidx = set_val;
        }
        (*pin).gidx
    }
}

pub(super) unsafe fn sift_f2s3_loc_pin_uncache_if_over(pin: *mut CSiftF2PartPin) {
    let mut c = F2rCall::new();
    c.p[0] = pin.cast();
    unsafe { c.e_void(103) };
}

pub(super) unsafe fn sift_f2s3_loc_pin_meta(
    pin: *const CSiftF2PartPin,
    ng_out: *mut u32,
    gdir_out: *mut *const CGranuleDesc,
    tid_min_out: *mut u64,
    tid_max_out: *mut u64,
    nrows_out: *mut u64,
    ext_flags_out: *mut u8,
    part_out: *mut *const c_void,
) {
    unsafe {
        *ng_out = (*(*pin).part).hdr.ngranules;
        *gdir_out = (*pin).gdir;
        *tid_min_out = (*pin).tid_min;
        *tid_max_out = (*pin).tid_max;
        *nrows_out = (*pin).desc.nrows;
        *ext_flags_out = (*(&raw const (*pin).desc).cast::<CSiftPartDesc>()).ext_flags;
        *part_out = (*pin).part.cast();
    }
}

pub(super) unsafe fn sift_f2s3_loc_tid_dir_grans_try(
    rel: *mut c_void,
    pin: *mut CSiftF2PartPin,
    tid: u64,
    build: bool,
    gids_out: *mut *mut u32,
    n_out: *mut c_int,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2d_storage_ffi::tid_ffi::sift_rs_f2_tid_dir_granules(
            rel,
            pin.cast(),
            tid,
            build,
            gids_out,
            n_out,
            ok_out,
            err,
        )
    }
}

pub(super) unsafe fn sift_f2s3_loc_filter_key_marks_try(
    rel: *mut c_void,
    pin: *mut CSiftF2PartPin,
    range: *const c_void,
    gids: *mut u32,
    n_inout: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut fc = F2rCall::new();
            fc.p[0] = rel;
            crate::guard::host_try(|eb| fc.e(105, eb))?;
            let f = fc.p[1];
            if f.is_null() {
                return Ok(());
            }
            let mut km_raw = core::ptr::null();
            crate::guard::host_try(|eb| {
                crate::f2d_storage_ffi::marks_ffi::sift_rs_part_key_marks(
                    rel,
                    (*pin).part.cast(),
                    f,
                    &mut km_raw,
                    eb,
                )
            })?;
            if km_raw.is_null() {
                return Ok(());
            }
            let km = &*km_raw.cast::<crate::f2d_storage_ffi::hybrid_emit_ffi::CSiftKeyMarks>();
            let mut plan: crate::f2d_storage_ffi::abi_structs::CSiftKeyPlan = core::mem::zeroed();
            if !crate::f2d_storage_ffi::prune_ffi::sift_f2_key_range_plan(
                f,
                range.cast(),
                (&raw mut plan).cast(),
            ) {
                return Ok(());
            }
            let mk = [0xffu8; 40];
            let stride = usize::from(km.key_bytes) * if km.has_hi { 2 } else { 1 };
            let n = (*n_inout).max(0) as usize;
            let mut kept = 0usize;
            for i in 0..n {
                let g = *gids.add(i);
                let klo = km.base.add((g as usize) * stride);
                let khi = if km.has_hi {
                    klo.add(usize::from(km.key_bytes))
                } else if g + 1 < km.ngranules {
                    km.base.add(((g + 1) as usize) * stride)
                } else {
                    mk.as_ptr()
                };
                if crate::f2_storage::key_plan_probe::sift_key_plan_overlaps(
                    (&raw const plan).cast(),
                    klo,
                    khi,
                    km.key_bytes,
                ) {
                    *gids.add(kept) = g;
                    kept += 1;
                }
            }
            *n_inout = kept as c_int;
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_loc_pin_open_try(
    rel: *mut c_void,
    store: *mut c_void,
    desc: *const CSiftPartDesc,
    part_id: u32,
    pin_out: *mut *mut CSiftF2PartPin,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut p = core::ptr::null_mut();
    let st = unsafe {
        crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_r3_pin_open(
            rel,
            store,
            desc.cast(),
            part_id,
            false,
            &mut p,
            err,
        )
    };
    unsafe { *pin_out = p.cast() };
    st
}

pub(super) unsafe fn sift_f2s3_loc_pin_release(pin: *mut CSiftF2PartPin) {
    unsafe { crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_f2_pin_release(pin.cast()) };
}

pub(super) unsafe fn sift_f2s3_loc_hash_find_try(
    rel: *mut c_void,
    pin: *mut CSiftF2PartPin,
    tid: u64,
    hits_out: *mut *mut TidHashHitC,
    nhits_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2d_storage_ffi::tid_ffi::sift_rs_tid_hash_find(
            rel,
            (*pin).part.cast(),
            (*pin).desc.nrows,
            tid,
            (&raw mut (*pin).tid_hash).cast(),
            hits_out.cast(),
            nhits_out,
            err,
        )
    }
}

pub(super) unsafe fn sift_f2s3_loc_tidx_try(
    rel: *mut c_void,
    pin: *mut CSiftF2PartPin,
    tidx_out: *mut *const TidIndexEntryC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut out = core::ptr::null();
    let st = unsafe {
        crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_r3_pin_tidx(rel, pin.cast(), &mut out, err)
    };
    unsafe { *tidx_out = out.cast() };
    st
}

pub(super) unsafe fn sift_f2s3_loc_gcache_has_try(
    rel: *mut c_void,
    store: *mut c_void,
    pin: *mut CSiftF2PartPin,
    g: u32,
    load_fn: *const c_void,
    has_out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let is_gc =
            load_fn == (crate::r3_tbl2_ffi::tbl_f2_api_cache::sift_f2_gcache_get as *const c_void);
        *has_out = is_gc
            && crate::r3_tbl2_ffi::tbl_gcache::sift_rs_f2_gcache_has(rel, store, pin.cast(), g);
    }
    SiftStatus::Ok
}

pub(super) unsafe fn sift_f2s3_loc_visit_gran_try(
    rel: *mut c_void,
    store: *mut c_void,
    pin: *mut CSiftF2PartPin,
    entry: *const CSiftPartitionEntry,
    tail: *const c_void,
    g: u32,
    lo: u64,
    hi: u64,
    one_block: bool,
    load_fn: *const c_void,
    cb_fn: *const c_void,
    arg: *mut c_void,
    stop_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *stop_out = false;
            let gd = &*(*pin).gdir.add(g as usize);
            if load_fn.is_null() || gd.tid_max < lo || gd.tid_min > hi {
                return Ok(());
            }
            if one_block {
                let mut tidx = core::ptr::null();
                crate::guard::host_try(|eb| {
                    crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_r3_pin_tidx(
                        rel,
                        pin.cast(),
                        &mut tidx,
                        eb,
                    )
                })?;
                let te = &*tidx.cast::<TidIndexEntryC>().add(g as usize);
                if (te.blk_bloom & sift_f2_part::tid_locate::tid_block_bit(lo)) == 0 {
                    return Ok(());
                }
            }
            let mut lc = F2rCall::new();
            lc.i[0] = 0;
            lc.p[0] = rel;
            lc.p[1] = store;
            lc.p[2] = pin.cast();
            lc.p[5] = load_fn.cast_mut();
            lc.u[0] = u64::from(g);
            crate::guard::host_try(|eb| lc.e(111, eb))?;
            let gb = lc.p[6];
            struct GbufDrop(*mut c_void);
            impl Drop for GbufDrop {
                fn drop(&mut self) {
                    if !self.0.is_null() {
                        unsafe { crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_f2_gbuf_unref(self.0) };
                    }
                }
            }
            let _gd = GbufDrop(gb);
            if cb_fn == (super::loc_host::loc_cb_sentinel as *const c_void) {
                *stop_out = super::loc_host::loc_cb_inner(gb, pin.cast(), g, entry, arg)?;
            } else {
                let mut cc = F2rCall::new();
                cc.i[0] = 1;
                cc.p[0] = gb;
                cc.p[1] = entry.cast_mut().cast();
                cc.p[2] = tail.cast_mut();
                cc.p[3] = arg;
                cc.p[4] = cb_fn.cast_mut();
                crate::guard::host_try(|eb| cc.e(111, eb))?;
                *stop_out = cc.b[0];
            }
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_loc_packed_call_try(
    packed_fn: *const c_void,
    pin: *mut CSiftF2PartPin,
    entry: *const CSiftPartitionEntry,
    hits: *const TidHashHitC,
    nhits: c_int,
    arg: *mut c_void,
    taken_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = packed_fn.cast_mut();
    c.p[1] = pin.cast();
    c.p[2] = entry.cast_mut().cast();
    c.p[3] = hits.cast_mut().cast();
    c.i[0] = i64::from(nhits);
    c.p[4] = arg;
    let st = unsafe { c.e(112, err) };
    unsafe { *taken_out = c.b[0] };
    st
}

pub(super) unsafe fn sift_f2s3_loc_ordinal_try(
    rel: *mut c_void,
    store: *mut c_void,
    entry: *const CSiftPartitionEntry,
    desc: *const CSiftPartDesc,
    granule: u32,
    row: u16,
    loc: *mut CSiftF2Loc,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut pin_raw = core::ptr::null_mut();
            crate::guard::host_try(|eb| {
                crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_r3_pin_open(
                    rel,
                    store,
                    desc.cast(),
                    (*entry).part_id as u32,
                    false,
                    &mut pin_raw,
                    eb,
                )
            })?;
            struct PinRel(*mut c_void);
            impl Drop for PinRel {
                fn drop(&mut self) {
                    unsafe {
                        crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_f2_pin_release(self.0)
                    };
                }
            }
            let pg = PinRel(pin_raw);
            let pin = pg.0.cast::<CSiftF2PartPin>();
            if granule >= (*(*pin).part).hdr.ngranules
                || row >= (*(*pin).gdir.add(granule as usize)).nrows
            {
                return Err(sift_host::SiftError::CorruptData {
                    msg: "sift: a column delta names a row outside its granule".to_owned(),
                    detail: String::new(),
                });
            }
            let mut gb = core::ptr::null_mut();
            crate::guard::host_try(|eb| {
                crate::r3_tbl2_ffi::tbl_gcache::sift_rs_f2_gcache_get(
                    rel, store, pg.0, granule, &mut gb, eb,
                )
            })?;
            (*loc).gb = gb;
            let mut dg = core::ptr::null();
            crate::guard::host_try(|eb| {
                crate::r3_f2_gp_ffi::gbuf_ffi::dv::sift_r3_pin_dv_granule(
                    rel, pg.0, granule, &mut dg, eb,
                )
            })?;
            if !dg.is_null() {
                let mut dead = false;
                crate::guard::host_try(|eb| {
                    crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_r3_dv_row_deleted(
                        dg,
                        row,
                        core::ptr::null_mut(),
                        &mut dead,
                        eb,
                    )
                })?;
                if dead {
                    crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_f2_gbuf_unref(gb);
                    core::ptr::write_bytes(loc, 0, 1);
                }
            }
            drop(pg);
            (*loc).entry = *entry;
            (*loc).row = row;
            *found_out = !(*loc).gb.is_null();
            Ok(())
        })
    }
}

pub(super) unsafe fn sift_f2s3_loc_slab_env_try(
    rel: *mut c_void,
    store: *const c_void,
    snap_ver: u64,
    entry: *const CSiftPartitionEntry,
    l0_head_inout: *mut u32,
    appends_inout: *mut u64,
    l0_known_inout: *mut bool,
    head_inout: *mut u32,
    stamp_inout: *mut CChainStamp,
    tid_min_inout: *mut u64,
    tid_max_inout: *mut u64,
    known_inout: *mut bool,
    tid: u64,
    refresh: bool,
    in_range_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe {
        super::loc_host::loc_slab_check_rs(
            rel,
            store,
            snap_ver,
            entry,
            l0_head_inout,
            appends_inout,
            l0_known_inout,
            head_inout,
            stamp_inout,
            tid_min_inout,
            tid_max_inout,
            known_inout,
            tid,
            refresh,
            in_range_out,
            err,
        )
    };
    st
}

pub(super) unsafe fn sift_f2s3_loc_point_try(
    pins: *mut c_void,
    rel: *mut c_void,
    store: *mut c_void,
    tid: u64,
    live_only: bool,
    published: bool,
    range: *const c_void,
    xc: *mut c_void,
    accept: *const c_void,
    remap: *const c_void,
    check: *const c_void,
    packed: *mut c_void,
    arg: *mut c_void,
    loc: *mut CSiftF2Loc,
    version: *mut u64,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::loc_host::loc_point_rs(
            pins, rel, store, tid, live_only, published, range, xc, accept, remap, check, packed,
            arg, loc, version, found_out, err,
        )
    }
}

pub(super) unsafe fn sift_f2s3_loc_stage_flush_if_try(
    rel: *mut c_void,
    tid: u64,
    staged_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::{
        sift_r3_stage_flush, sift_r3_stage_holds_in,
    };
    let mut holds = false;
    let st = unsafe { sift_r3_stage_holds_in(rel, tid, tid, &mut holds, err) };
    unsafe { *staged_out = holds };
    if st == SiftStatus::Ok && holds {
        return unsafe { sift_r3_stage_flush(rel, err) };
    }
    st
}

pub(super) unsafe fn sift_f2s3_loc_gbuf_load_fn() -> *const c_void {
    let mut c = F2rCall::new();
    unsafe { c.e_void(117) };
    c.p[0]
}

pub(super) unsafe fn sift_f2s3_loc_visit_build() {
    let mut c = F2rCall::new();
    unsafe { c.e_void(118) };
}

pub(super) unsafe fn sift_f2s3_loc_tail_at(
    v: *const CSiftPlanSnapshot,
    part_idx: c_int,
) -> *const c_void {
    unsafe {
        if (*v).tails.is_null() {
            core::ptr::null()
        } else {
            (*v).tails
                .cast::<crate::f2_fsm_manifest_ffi::CSiftPartTailView>()
                .add(part_idx as usize)
                .cast()
        }
    }
}

pub(super) unsafe fn sift_f2s3_loc_stress() -> bool {
    let mut c = F2rCall::new();
    unsafe { c.e_void(120) };
    c.b[0]
}
