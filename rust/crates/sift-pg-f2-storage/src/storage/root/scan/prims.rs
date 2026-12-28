use crate::f2::storage::abi::base::{CGranuleDesc, CRelFileLocator};
use crate::f2::storage::abi::structs::{CSiftF2PartPin, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::l0::delvec::CChainStamp;
use crate::f2::storage::root::cache::CSiftPlanSnapshot;
use crate::f2::storage::root::scan::locate::CSiftF2Loc;
use crate::storage::root::scan::loc::GranuleVisitor;
pub(super) use crate::storage::root::scan::pin_prims::*;
use core::ffi::{c_int, c_void};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::tid_locate::{TidHashHitC, TidIndexEntryC};
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
pub(super) unsafe fn sift_f2s3_slab_rel_loc(rel: *mut HostRel, loc_out: &mut CRelFileLocator) {
    unsafe {
        let loc = crate::f2::manifest::pg_io::sift_f2_pg_rel_locator(rel);
        core::ptr::copy_nonoverlapping(loc, loc_out, 1);
    }
}
pub(super) use crate::storage::root::scan::slab::slab_build_part_rs as sift_f2s3_slab_build_part_try;
pub(super) use crate::storage::root::scan::slab::slab_read_rs as sift_f2s3_slab_read_try;
pub(super) unsafe fn sift_f2s3_slab_free_rb(rb: *mut c_void) {
    unsafe { crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_free(rb.cast()) };
}
pub(super) use crate::storage::root::scan::slab::slab_hydrated_rs as sift_f2s3_slab_hydrated_try;
pub(super) use crate::storage::root::scan::slab::slab_locate_rs as sift_f2s3_slab_locate_try;
pub(super) unsafe fn sift_f2s3_slab_tail_head(snap: *const CSiftPlanSnapshot, idx: c_int) -> u32 {
    unsafe {
        if (*snap).tails.is_null() {
            sift_abi::pg::INVALID_BLOCK_NUMBER
        } else {
            let tv = (*snap).tails.add(idx as usize);
            (*tv).l0_head
        }
    }
}
pub(super) use crate::storage::root::scan::morsel::par_morsel_begin_rs as sift_f2s3_par_morsel_begin_try;
pub(super) use crate::storage::root::scan::par_host::par_plan_build_rs as sift_f2s3_par_plan_build_try;
pub(super) use crate::storage::root::scan::par_host::par_plan_stream_rs as sift_f2s3_par_plan_stream_try;
pub(super) use crate::storage::root::scan::par_host::par_stream_fixed_rs as sift_f2s3_par_stream_fixed;
pub(super) use crate::storage::root::scan::par_host::par_stream_parts_rs as sift_f2s3_par_stream_parts_try;
pub(super) use crate::storage::root::scan::par_host::par_stream_ref_rs as sift_f2s3_par_stream_ref_try;
pub(super) use crate::storage::root::scan::slab::slab_flush_part_rs as sift_f2s3_slab_flush_part_try;
pub(super) unsafe fn sift_f2s3_par_morsel_set_view(scan: *mut c_void, view: *const u64) {
    unsafe { crate::storage::root::scan::morsel::par_morsel_set_view_rs(scan, view) };
}
pub(super) unsafe fn sift_f2s3_par_morsel_set_cdview(
    scan: *mut c_void,
    read_fn: *const c_void,
    arg: *mut c_void,
) {
    unsafe { crate::storage::root::scan::morsel::par_morsel_set_cdview_rs(scan, read_fn, arg) };
}
pub(super) use crate::storage::root::scan::morsel::par_morsel_run_rs as sift_f2s3_par_morsel_run_try;
pub(super) unsafe fn sift_f2s3_loc_pin_gidx(
    pin: &mut CSiftF2PartPin,
    set_val: *mut c_void,
) -> *mut c_void {
    if !set_val.is_null() {
        pin.gidx = set_val;
    }
    pin.gidx
}
pub(super) struct SiftF2s3LocPinMetaArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub(super) pin: *const CSiftF2PartPin,
    pub(super) ng_out: &'a0 mut u32,
    pub(super) gdir_out: &'a1 mut *const CGranuleDesc,
    pub(super) tid_min_out: &'a2 mut u64,
    pub(super) tid_max_out: &'a3 mut u64,
    pub(super) nrows_out: &'a4 mut u64,
    pub(super) ext_flags_out: &'a5 mut u8,
    pub(super) part_out: &'a6 mut *const sift_pg_col::host::types::CSiftPart,
}
pub(super) unsafe fn sift_f2s3_loc_pin_meta(
    SiftF2s3LocPinMetaArgs {
        pin,
        ng_out,
        gdir_out,
        tid_min_out,
        tid_max_out,
        nrows_out,
        ext_flags_out,
        part_out,
    }: SiftF2s3LocPinMetaArgs<'_, '_, '_, '_, '_, '_, '_>,
) {
    unsafe {
        *ng_out = (*(*pin).part).hdr.ngranules;
        *gdir_out = (*pin).gdir;
        *tid_min_out = (*pin).tid_min;
        *tid_max_out = (*pin).tid_max;
        *nrows_out = (*pin).desc.nrows;
        *ext_flags_out = (*(&raw const (*pin).desc).cast::<CSiftPartDesc>()).ext_flags;
        *part_out = (*pin).part;
    }
}
pub(super) struct SiftF2s3LocTidDirGransTryArgs<'a0, 'a1, 'a2, 'a3> {
    pub(super) rel: *mut HostRel,
    pub(super) pin: *mut CSiftF2PartPin,
    pub(super) tid: u64,
    pub(super) build: bool,
    pub(super) gids_out: &'a0 mut *mut u32,
    pub(super) n_out: &'a1 mut c_int,
    pub(super) ok_out: &'a2 mut bool,
    pub(super) err: &'a3 mut SiftErrBuf,
}
pub(super) unsafe fn sift_f2s3_loc_tid_dir_grans_try(
    SiftF2s3LocTidDirGransTryArgs {
        rel,
        pin,
        tid,
        build,
        gids_out,
        n_out,
        ok_out,
        err,
    }: SiftF2s3LocTidDirGransTryArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2::storage::part::tid::sift_rs_f2_tid_dir_granules(
                rel,
                pin.cast(),
                tid,
                build,
                gids_out,
                n_out,
                ok_out,
            )
        })
    }
}
pub(super) unsafe fn sift_f2s3_loc_filter_key_marks_try(
    rel: *mut HostRel,
    pin: *mut CSiftF2PartPin,
    range: *const c_void,
    gids: *mut u32,
    n_inout: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let metadata_out = sift_pg_base::guard::host_out(core::ptr::null_mut(), |output, eb| {
            f2e_loc_rel(rel, output, eb)
        })?;
        let f = metadata_out;
        if f.is_null() {
            return Ok(());
        }
        let mut km_raw = core::ptr::null();
        crate::f2::storage::part::marks::sift_rs_part_key_marks(rel, (*pin).part, f, &mut km_raw)?;
        if km_raw.is_null() {
            return Ok(());
        }
        let km = &*km_raw.cast::<crate::f2::storage::compact::hybrid::emit::CSiftKeyMarks>();
        let mut plan: crate::f2::storage::abi::structs::CSiftKeyPlan = FromZeros::new_zeroed();
        if !crate::f2::storage::part::prune::sift_f2_key_range_plan(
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
            if crate::f2::storage::meta::key_plan_probe::sift_key_plan_overlaps(
                (&raw const plan).cast(),
                klo,
                khi,
                km.key_bytes,
            ) {
                *gids.add(kept) = g;
                kept += 1;
            }
        }
        *n_inout = kept as i32;
        Ok(())
    }
}
pub(super) unsafe fn sift_f2s3_loc_pin_open_try(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    desc: *const CSiftPartDesc,
    part_id: u32,
    pin_out: &mut *mut CSiftF2PartPin,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut p = core::ptr::null_mut();
    let st = unsafe {
        crate::f2::storage::l0::gbuf::pin_cache::sift_r3_pin_open(
            rel,
            store,
            desc.cast(),
            part_id,
            false,
            &mut p,
            err,
        )
    };
    *pin_out = p.cast();
    st
}
pub(super) unsafe fn sift_f2s3_loc_pin_release(pin: *mut CSiftF2PartPin) {
    unsafe { crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_release(pin.cast()) };
}
pub(super) unsafe fn sift_f2s3_loc_hash_find_try(
    rel: *mut HostRel,
    pin: *mut CSiftF2PartPin,
    tid: u64,
    hits_out: *mut *mut TidHashHitC,
    nhits_out: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2::storage::part::tid::sift_rs_tid_hash_find(
                rel,
                (*pin).part,
                (*pin).desc.nrows,
                tid,
                (&raw mut (*pin).tid_hash).cast(),
                hits_out.cast(),
                nhits_out,
            )
        })
    }
}
pub(super) unsafe fn sift_f2s3_loc_tidx_try(
    rel: *mut HostRel,
    pin: *mut CSiftF2PartPin,
    tidx_out: &mut *const TidIndexEntryC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut out = core::ptr::null();
    let st = unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2::storage::l0::gbuf::gbuf::sift_r3_pin_tidx(rel, pin.cast(), &mut out)
        })
    };
    *tidx_out = out.cast();
    st
}
pub(super) unsafe fn sift_f2s3_loc_gcache_has_try(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    pin: *mut CSiftF2PartPin,
    g: u32,
    load_fn: *const c_void,
    has_out: &mut bool,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let is_gc = load_fn == (crate::host::sift_f2_gcache_get as *const c_void);
        *has_out = is_gc && crate::host::sift_rs_f2_gcache_has(rel, store, pin.cast(), g);
    }
    SiftStatus::Ok
}
pub(super) struct SiftF2s3LocVisitGranTryArgs<'a0, 'a1> {
    pub(super) rel: *mut HostRel,
    pub(super) store: *mut sift_pg_table::types::CSiftF2Store,
    pub(super) pin: *mut CSiftF2PartPin,
    pub(super) entry: *const CSiftPartitionEntry,
    pub(super) tail: *const c_void,
    pub(super) g: u32,
    pub(super) lo: u64,
    pub(super) hi: u64,
    pub(super) one_block: bool,
    pub(super) load_fn: *const c_void,
    pub(super) visitor: GranuleVisitor<'a0>,
    pub(super) stop_out: &'a1 mut bool,
}
pub(super) unsafe fn sift_f2s3_loc_visit_gran_try(
    SiftF2s3LocVisitGranTryArgs {
        rel,
        store,
        pin,
        entry,
        tail,
        g,
        lo,
        hi,
        one_block,
        load_fn,
        visitor,
        stop_out,
    }: SiftF2s3LocVisitGranTryArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *stop_out = false;
        let gd = &*(*pin).gdir.add(g as usize);
        if load_fn.is_null() || gd.tid_max < lo || gd.tid_min > hi {
            return Ok(());
        }
        if one_block {
            let mut tidx = core::ptr::null();
            { crate::f2::storage::l0::gbuf::gbuf::sift_r3_pin_tidx(rel, pin.cast(), &mut tidx) }?;
            let te = &*tidx.cast::<TidIndexEntryC>().add(g as usize);
            if (te.blk_bloom & sift_f2_part::tid_locate::tid_block_bit(lo)) == 0 {
                return Ok(());
            }
        }
        let buffer = sift_pg_base::guard::host_out(core::ptr::null_mut(), |output, eb| {
            f2e_loc_load(rel, store, pin.cast(), g, load_fn.cast_mut(), output, eb)
        })?;
        let gb = buffer;
        struct GbufDrop(*mut c_void);
        impl Drop for GbufDrop {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe { crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_unref(self.0) };
                }
            }
        }
        let _gd = GbufDrop(gb);
        match visitor {
            GranuleVisitor::Point(arg) => {
                *stop_out =
                    crate::storage::root::scan::loc::loc_cb_inner(gb, pin.cast(), g, entry, arg)?;
            }
            GranuleVisitor::Scan { callback, arg } => {
                host_result!(f2e_loc_visit(
                    gb,
                    entry.cast_mut().cast(),
                    tail.cast_mut(),
                    arg,
                    callback.cast_mut(),
                    stop_out
                ))?;
            }
        }
        Ok(())
    }
}
pub(super) struct SiftF2s3LocOrdinalTryArgs {
    pub(super) rel: *mut HostRel,
    pub(super) store: *mut sift_pg_table::types::CSiftF2Store,
    pub(super) entry: *const CSiftPartitionEntry,
    pub(super) desc: *const CSiftPartDesc,
    pub(super) granule: u32,
    pub(super) row: u16,
    pub(super) loc: *mut CSiftF2Loc,
    pub(super) found_out: *mut bool,
}
pub(super) unsafe fn sift_f2s3_loc_ordinal_try(
    SiftF2s3LocOrdinalTryArgs {
        rel,
        store,
        entry,
        desc,
        granule,
        row,
        loc,
        found_out,
    }: SiftF2s3LocOrdinalTryArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pin_raw = sift_pg_base::guard::host_out(core::ptr::null_mut(), |output, eb| {
            crate::f2::storage::l0::gbuf::pin_cache::sift_r3_pin_open(
                rel,
                store,
                desc.cast(),
                (*entry).part_id as u32,
                false,
                output,
                eb,
            )
        })?;
        struct PinRel(*mut c_void);
        impl Drop for PinRel {
            fn drop(&mut self) {
                unsafe { crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_release(self.0) };
            }
        }
        let pg = PinRel(pin_raw);
        let pin = pg.0.cast::<CSiftF2PartPin>();
        if granule >= (*(*pin).part).hdr.ngranules
            || row >= (*(*pin).gdir.add(granule as usize)).nrows
        {
            return Err(sift_host::SiftError::new(
                sift_host::SiftErrorKind::CorruptData {
                    msg: "sift: a column delta names a row outside its granule".to_owned(),
                    detail: String::new(),
                },
            ));
        }
        let mut gb = core::ptr::null_mut();
        crate::host::sift_rs_f2_gcache_get(rel, store, pg.0, granule, &mut gb)?;
        (*loc).gb = gb;
        let dg = sift_pg_base::guard::result_out(core::ptr::null(), |out| {
            crate::f2::storage::l0::gbuf::dv::sift_r3_pin_dv_granule(rel, pg.0, granule, out)
        })?;
        if !dg.is_null() {
            let mut dead = false;
            crate::f2::storage::l0::delvec::dv_exports::sift_r3_dv_row_deleted(
                dg,
                row,
                core::ptr::null_mut(),
                &mut dead,
            )?;
            if dead {
                crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_unref(gb);
                core::ptr::write_bytes(loc, 0, 1);
            }
        }
        drop(pg);
        (*loc).entry = *entry;
        (*loc).row = row;
        *found_out = !(*loc).gb.is_null();
        Ok(())
    }
}
pub(super) struct SiftF2s3LocSlabEnvTryArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, 'a9> {
    pub(super) rel: *mut HostRel,
    pub(super) store: *const sift_pg_table::types::CSiftF2Store,
    pub(super) snap_ver: u64,
    pub(super) entry: *const CSiftPartitionEntry,
    pub(super) l0_head_inout: &'a0 mut u32,
    pub(super) appends_inout: &'a1 mut u64,
    pub(super) l0_known_inout: &'a2 mut bool,
    pub(super) head_inout: &'a3 mut u32,
    pub(super) stamp_inout: &'a4 mut CChainStamp,
    pub(super) tid_min_inout: &'a5 mut u64,
    pub(super) tid_max_inout: &'a6 mut u64,
    pub(super) known_inout: &'a7 mut bool,
    pub(super) tid: u64,
    pub(super) refresh: bool,
    pub(super) in_range_out: &'a8 mut bool,
    pub(super) err: &'a9 mut SiftErrBuf,
}
pub(super) unsafe fn sift_f2s3_loc_slab_env_try(
    SiftF2s3LocSlabEnvTryArgs {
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
    }: SiftF2s3LocSlabEnvTryArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    let st = unsafe {
        crate::storage::root::scan::loc::loc_slab_check_rs(
            crate::storage::root::scan::loc::LocSlabCheckRsArgs {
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
            },
        )
    };
    st
}
pub(super) use crate::storage::root::scan::loc::loc_point_rs as sift_f2s3_loc_point_try;
pub(super) unsafe fn sift_f2s3_loc_stage_flush_if_try(
    rel: *mut HostRel,
    tid: u64,
    staged_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        use crate::f2::storage::l0::ops::stage::stage_exports::{
            sift_r3_stage_flush, sift_r3_stage_holds_in,
        };
        let mut holds = false;
        let st = crate::guard::run_ffi(err, || sift_r3_stage_holds_in(rel, tid, tid, &mut holds));
        *staged_out = holds;
        if st == SiftStatus::Ok && holds {
            return crate::guard::run_ffi(err, || sift_r3_stage_flush(rel));
        }
        st
    }
}
pub(super) unsafe fn sift_f2s3_loc_tail_at(
    v: *const CSiftPlanSnapshot,
    part_idx: c_int,
) -> *const c_void {
    unsafe {
        if (*v).tails.is_null() {
            core::ptr::null()
        } else {
            (*v).tails.add(part_idx as usize).cast()
        }
    }
}
unsafe extern "C" {
    pub(super) fn sift_f2s3_slab_gate_reread_try(err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s3_slab_visit_keep();
    pub(super) fn sift_f2s3_par_visit_window();
    pub(super) fn sift_f2s3_loc_register_cache();
    pub(super) fn sift_f2s3_loc_rel_meta(
        rel: *mut HostRel,
        relid: *mut u32,
        relhash: *mut u32,
        is_index: *mut bool,
    );
    pub(super) fn sift_f2s3_loc_tid_limit() -> usize;
    pub(super) fn sift_f2s3_loc_pin_uncache_if_over(pin: *mut CSiftF2PartPin);
    pub(super) fn sift_f2s3_loc_packed_call_try(
        packed_fn: *const c_void,
        pin: *mut CSiftF2PartPin,
        entry: *const CSiftPartitionEntry,
        hits: *const TidHashHitC,
        nhits: c_int,
        arg: *mut c_void,
        taken_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s3_loc_gbuf_load_fn() -> *const c_void;
    pub(super) fn sift_f2s3_loc_visit_build();
    pub(super) fn sift_f2s3_loc_stress() -> bool;
    fn f2e_loc_visit(
        buffer: *mut c_void,
        entry: *mut c_void,
        tail: *mut c_void,
        arg: *mut c_void,
        visit: *mut c_void,
        stop: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_loc_load(
        rel: *mut HostRel,
        store: *mut sift_pg_table::types::CSiftF2Store,
        pin: *mut c_void,
        granule: u32,
        loader: *mut c_void,
        buffer: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_loc_rel(
        rel: *mut HostRel,
        metadata: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
