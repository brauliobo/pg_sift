use crate::f2::manifest::mf::io::CSiftStructRead;
use crate::f2::manifest::mf::rt_read::{
    find_key_ver_inner, mf_read_meta_inner, struct_read_end_inner, struct_read_push_inner,
};
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_TAIL_BACKED;
use crate::f2::storage::abi::structs::{CSiftF2PartPin, CSiftPartitionEntry};
use crate::f2::storage::common::pg_mcxt_reset;
use crate::f2::storage::l0::delvec::CChainStamp;
use crate::f2::storage::root::cache::CSiftPlanSnapshot;
use crate::f2::storage::root::scan::locate::{CSiftF2Loc, acquire_tid_index};
use crate::f2::storage::root::scan::locate_ops::{
    SiftF2s3LocIndexedProbeRsArgs, sift_f2s3_loc_indexed_probe_rs,
};
use crate::f2::storage::root::scan::prims::{
    SiftF2s3LocVisitGranTryArgs, sift_f2s3_loc_filter_key_marks_try, sift_f2s3_loc_pin_open_try,
    sift_f2s3_loc_pin_release, sift_f2s3_loc_visit_gran_try,
};
use crate::guard::run_ffi;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
#[cfg(feature = "testing")]
use sift_pg_base::host_result;
use sift_pg_base::zero::FromZeros;
sift_pg_base::pg_backend_local! {
    static LAST_LOC_PART_GEN: Cell<u64> = const { Cell::new(0) };
}
pub(super) struct LocSlabCheckRsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8> {
    pub(super) rel: *mut HostRel,
    pub(super) store: *const sift_pg_table::types::CSiftF2Store,
    pub(super) snap_ver: u64,
    pub(super) entry: *const CSiftPartitionEntry,
    pub(super) l0_head_inout: &'a0 mut u32,
    pub(super) appends_inout: &'a1 mut u64,
    pub(super) l0_known_inout: &'a2 mut bool,
    pub(super) head_inout: &'a3 mut u32,
    pub(super) stamp_inout: *mut CChainStamp,
    pub(super) tid_min_inout: &'a4 mut u64,
    pub(super) tid_max_inout: &'a5 mut u64,
    pub(super) known_inout: &'a6 mut bool,
    pub(super) tid: u64,
    pub(super) refresh: bool,
    pub(super) in_range_out: &'a7 mut bool,
    pub(super) err: &'a8 mut SiftErrBuf,
}
pub(super) unsafe fn loc_slab_check_rs(
    LocSlabCheckRsArgs {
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
    }: LocSlabCheckRsArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let e = &*entry;
            let lh = if (e.flags & SIFT_PARTENTRY_TAIL_BACKED) == 0 {
                e.l0_slab_blk
            } else {
                let mut recovery_out = false;
                let ap = sift_pg_base::guard::host_out(0, |output, eb| {
                    f2e_loc_appends(rel, e.part_id as u32, &mut recovery_out, output, eb)
                })?;
                let in_rec = recovery_out;
                if !*l0_known_inout || in_rec || *appends_inout != ap {
                    let mut tv = crate::f2::manifest::common::CSiftPartTailView::none(true);
                    crate::f2::manifest::mf::rt_tail::part_tail_read_captured_inner(
                        rel,
                        &*entry.cast(),
                        snap_ver,
                        &mut tv,
                    )?;
                    *appends_inout = ap;
                    *l0_head_inout = tv.l0_head;
                    *l0_known_inout = true;
                }
                *l0_head_inout
            };
            *l0_head_inout = lh;
            if lh == INVALID_BLOCK_NUMBER {
                *in_range_out = false;
                return Ok(());
            }
            let mut need_bounds = !*known_inout || *head_inout != lh;
            if !need_bounds && refresh {
                let mut cur: CChainStamp = FromZeros::new_zeroed();
                crate::f2::storage::l0::ops::slab::sift_r3_l0_slab_stamp(
                    rel, e.part_id, lh, &mut cur,
                )?;
                let stp = &*stamp_inout;
                if stp.lsn == cur.lsn && stp.count == cur.count && stp.pages == cur.pages {
                    *in_range_out = false;
                    return Ok(());
                }
                need_bounds = true;
            }
            if need_bounds {
                let mut spec = ptr::null_mut();
                let mut snapshot_out = ptr::null_mut();
                sift_pg_base::guard::host_out(false, |output, eb| {
                    f2e_slab_info(store.cast_mut(), &mut spec, &mut snapshot_out, output, eb)
                })?;
                let (mut tmin, mut tmax) = (0u64, 0u64);
                crate::f2::storage::l0::ops::slab::sift_r3_l0_slab_tid_bounds(
                    rel,
                    e.part_id,
                    lh,
                    spec,
                    stamp_inout,
                    &mut tmin,
                    &mut tmax,
                )?;
                *tid_min_inout = tmin;
                *tid_max_inout = tmax;
                *head_inout = lh;
                *known_inout = true;
            }
            let tmax = *tid_max_inout;
            let tmin = *tid_min_inout;
            *in_range_out = tmax != 0 && tid >= tmin && tid <= tmax;
            Ok(())
        })
    }
}
struct LocStructGuard(CSiftStructRead, bool);
impl Drop for LocStructGuard {
    fn drop(&mut self) {
        if self.1 {
            struct_read_end_inner(&self.0);
        }
    }
}
struct LocPinGuard(*mut CSiftF2PartPin);
impl Drop for LocPinGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { sift_f2s3_loc_pin_release(self.0) };
        }
    }
}
struct LocOuterGuard {
    rel: *mut HostRel,
    pins: *mut c_void,
    loc: *mut CSiftF2Loc,
    guarded: bool,
    done: bool,
}
impl Drop for LocOuterGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.done {
                if !(*self.loc).gb.is_null() {
                    crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_unref((*self.loc).gb);
                }
                ptr::write_bytes(self.loc, 0, 1);
            }
            pg_mcxt_reset(self.pins.cast());
            f2e_unguard(self.rel, self.guarded);
        }
    }
}
pub(super) struct LocCbArg {
    #[cfg(feature = "testing")]
    pub parts: core::cell::Cell<u64>,
    #[cfg(feature = "testing")]
    granules: core::cell::Cell<u64>,
    pub rel: *mut HostRel,
    pub tid: u64,
    pub loc: *mut CSiftF2Loc,
    pub live_only: bool,
    pub xc: *mut c_void,
    pub accept: *const c_void,
    pub arg: *mut c_void,
}
#[derive(Clone, Copy)]
pub(super) enum GranuleVisitor<'a> {
    Point(&'a LocCbArg),
    Scan {
        callback: *const c_void,
        arg: *mut c_void,
    },
}
pub(super) unsafe fn loc_cb_inner(
    gb: *mut c_void,
    pin_p: *mut c_void,
    gran_id: u32,
    entry: *const CSiftPartitionEntry,
    a: &LocCbArg,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        #[cfg(feature = "testing")]
        a.granules.set(a.granules.get() + 1);
        let mut row: c_int = -1;
        if a.live_only {
            let mut r: c_int = -1;
            loop {
                let mut nxt: c_int = -1;
                crate::f2::storage::l0::gbuf::gbuf::sift_r3_gbuf_row_next(gb, a.tid, r, &mut nxt)?;
                if nxt < 0 {
                    break;
                }
                r = nxt;
                let dg = sift_pg_base::guard::result_out(ptr::null(), |output| {
                    crate::f2::storage::l0::gbuf::dv::sift_r3_pin_dv_granule(
                        a.rel, pin_p, gran_id, output,
                    )
                })?;
                let mut dead = false;
                if !dg.is_null() {
                    crate::f2::storage::l0::delvec::dv_exports::sift_r3_dv_row_deleted(
                        dg,
                        r as u16,
                        a.xc.cast(),
                        &mut dead,
                    )?;
                }
                if !dead {
                    let ok = if a.accept.is_null() {
                        true
                    } else {
                        let accepted_out = sift_pg_base::guard::host_out(false, |output, eb| {
                            f2e_loc_accept(
                                gb,
                                entry.cast_mut().cast(),
                                r,
                                a.arg,
                                a.accept.cast_mut(),
                                output,
                                eb,
                            )
                        })?;
                        accepted_out
                    };
                    if ok {
                        row = r;
                        break;
                    }
                }
            }
        } else {
            crate::f2::storage::l0::gbuf::gbuf::sift_r3_gbuf_row_next(gb, a.tid, -1, &mut row)?;
        }
        if row < 0 {
            return Ok(false);
        }
        (*a.loc).entry = *entry;
        (*a.loc).gb = crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_ref(gb);
        (*a.loc).row = row as u16;
        Ok(true)
    }
}
pub(crate) struct LocPointRsArgs {
    pub(crate) pins: *mut c_void,
    pub(crate) rel: *mut HostRel,
    pub(crate) store: *mut sift_pg_table::types::CSiftF2Store,
    pub(crate) tid: u64,
    pub(crate) live_only: bool,
    pub(crate) published: bool,
    pub(crate) range: *const c_void,
    pub(crate) xc: *mut c_void,
    pub(crate) accept: *const c_void,
    pub(crate) remap: *const c_void,
    pub(crate) check: *const c_void,
    pub(crate) packed: *mut c_void,
    pub(crate) arg: *mut c_void,
    pub(crate) loc: *mut CSiftF2Loc,
    pub(crate) version: *mut u64,
    pub(crate) found_out: *mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(super) unsafe fn loc_point_rs(
    LocPointRsArgs {
        pins,
        rel,
        store,
        tid,
        live_only,
        published,
        range,
        xc,
        accept,
        remap,
        check,
        packed,
        arg,
        loc,
        version,
        found_out,
        err,
    }: LocPointRsArgs,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            *loc = FromZeros::new_zeroed();
            let mut guarded = false;
            let is_index = sift_pg_base::guard::host_out(false, |output, eb| {
                f2e_loc_begin(rel, &mut guarded, output, eb)
            })?;
            let is_index = is_index;
            let gcache_get_fn = crate::host::sift_f2_gcache_get as *const c_void;
            #[cfg(feature = "testing")]
            let sleeps = sift_pg_base::pg::externs::SLEEP_COUNT.get();
            #[cfg(feature = "testing")]
            let mut usage = LocateUsage::default();
            #[cfg(feature = "testing")]
            host_result!(f2e_loc_usage(rel, &mut usage))?;
            #[cfg(feature = "testing")]
            let mut requests = 1;
            let loc_arg = LocCbArg {
                #[cfg(feature = "testing")]
                parts: Default::default(),
                #[cfg(feature = "testing")]
                granules: Default::default(),
                rel,
                tid,
                loc,
                live_only,
                xc,
                accept,
                arg,
            };
            let visitor = GranuleVisitor::Point(&loc_arg);
            let mut outer = LocOuterGuard {
                rel,
                pins,
                loc,
                guarded,
                done: false,
            };
            let mut rd: CSiftStructRead = FromZeros::new_zeroed();
            struct_read_push_inner(rel, &mut rd, false)?;
            let sr = LocStructGuard(rd, true);
            let plan_out = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                f2e_loc_plan(rel, pins, false, output, eb)
            })?;
            let mut v: *const CSiftPlanSnapshot = plan_out.cast();
            let mut cv = (*v).manifest_version;
            let mut found = false;
            let (index, _owned) = if range.is_null() || !packed.is_null() {
                acquire_tid_index(rel, &*v, pins.cast())?
            } else {
                (ptr::null_mut(), None)
            };
            if !packed.is_null() {
                let mut hit_out = ptr::null_mut();
                let mut arg_out = ptr::null_mut();
                f2e_loc_packed(packed, cv, &mut hit_out, &mut arg_out);
                let mut taken = false;
                sift_f2s3_loc_indexed_probe_rs(SiftF2s3LocIndexedProbeRsArgs {
                    rel,
                    store,
                    v,
                    ix: &mut *index,
                    tid,
                    load_fn: ptr::null(),
                    visitor,
                    packed_fn: hit_out,
                    packed_arg: arg_out,
                    stable: false,
                    try_slabs: false,
                    loc,
                    found_out: &mut taken,
                })?;
                let mut found_out = false;
                f2e_loc_found(packed, &mut found_out);
                found = taken && found_out;
            }
            if !found {
                for att in 0..2u32 {
                    found = false;
                    if att != 0 {
                        #[cfg(feature = "testing")]
                        {
                            requests += 1;
                        }
                        let plan_out =
                            sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                                f2e_loc_plan(rel, pins, true, output, eb)
                            })?;
                        v = plan_out.cast();
                    }
                    if !range.is_null() {
                        f2e_loc_candidates();
                        let mut end_i: c_int = 0;
                        let first_i = crate::f2::storage::part::prune::sift_f2_key_partitions(
                            (*v).partitions.cast(),
                            (*v).npartitions,
                            range.cast(),
                            &mut end_i,
                        );
                        let first = first_i.max(0) as usize;
                        let end = end_i.max(0) as usize;
                        for pi in first..end {
                            if found {
                                break;
                            }
                            sift_pg_base::pg::check_interrupts()?;
                            let entry = (*v).partitions.add(pi);
                            let pl = &*(*v).partlists.add(pi);
                            let parts = pl.parts;
                            let np = pl.nparts.max(0) as usize;
                            let hint_gen = LAST_LOC_PART_GEN.with(Cell::get);
                            let hint_j = if np > 1 && hint_gen != 0 {
                                (0..np).find(|&j| (*parts.add(j)).part_gen == hint_gen)
                            } else {
                                None
                            };
                            let probe_part = |j: usize| -> Result<bool, sift_host::SiftError> {
                                let d = parts.add(j);
                                if (*d).tid_max != 0 && ((*d).tid_min > tid || (*d).tid_max < tid) {
                                    return Ok(false);
                                }
                                if !crate::f2::storage::part::prune::sift_f2_key_range_meets(
                                    d.cast(),
                                    range.cast(),
                                ) {
                                    return Ok(false);
                                }
                                #[cfg(feature = "testing")]
                                loc_arg.parts.set(loc_arg.parts.get() + 1);
                                let pin_ptr = sift_pg_base::guard::host_out(
                                    ptr::null_mut(),
                                    |output, eb| {
                                        sift_f2s3_loc_pin_open_try(
                                            rel,
                                            store,
                                            d,
                                            (*entry).part_id as u32,
                                            output,
                                            eb,
                                        )
                                    },
                                )?;
                                let pg = LocPinGuard(pin_ptr);
                                let ng = (*(*pg.0).part).hdr.ngranules;
                                let mut hit = false;
                                if (*pg.0).tid_max >= tid && (*pg.0).tid_min <= tid {
                                    let visit_gran =
                                        |g: u32| -> Result<bool, sift_host::SiftError> {
                                            let mut stop = false;
                                            sift_f2s3_loc_visit_gran_try(
                                                SiftF2s3LocVisitGranTryArgs {
                                                    rel,
                                                    store,
                                                    pin: pg.0,
                                                    entry,
                                                    tail: ptr::null(),
                                                    g,
                                                    lo: tid,
                                                    hi: tid,
                                                    one_block: true,
                                                    load_fn: gcache_get_fn,
                                                    visitor,
                                                    stop_out: &mut stop,
                                                },
                                            )?;
                                            Ok(stop)
                                        };
                                    if ng <= 16 {
                                        for g in 0..ng {
                                            if visit_gran(g)? {
                                                hit = true;
                                                break;
                                            }
                                        }
                                    } else {
                                        let mut gids = Vec::with_capacity(ng as usize);
                                        for g in 0..ng {
                                            let gd = &*(*pg.0).gdir.add(g as usize);
                                            if gd.tid_min <= tid && gd.tid_max >= tid {
                                                gids.push(g);
                                            }
                                        }
                                        let mut n = gids.len() as i32;
                                        if n > 4 && is_index {
                                            sift_f2s3_loc_filter_key_marks_try(
                                                rel,
                                                pg.0,
                                                range,
                                                gids.as_mut_ptr(),
                                                &mut n,
                                            )?;
                                            gids.truncate(n.max(0) as usize);
                                        }
                                        for &g in &gids {
                                            if visit_gran(g)? {
                                                hit = true;
                                                break;
                                            }
                                        }
                                    }
                                    if hit {
                                        LAST_LOC_PART_GEN.with(|c| c.set((*d).part_gen));
                                    }
                                }
                                Ok(hit)
                            };
                            if let Some(hj) = hint_j {
                                found = probe_part(hj)?;
                            }
                            for j in 0..np {
                                if found {
                                    break;
                                }
                                if Some(j) == hint_j {
                                    continue;
                                }
                                found = probe_part(j)?;
                            }
                        }
                    } else {
                        sift_f2s3_loc_indexed_probe_rs(SiftF2s3LocIndexedProbeRsArgs {
                            rel,
                            store,
                            v,
                            ix: &mut *index,
                            tid,
                            load_fn: gcache_get_fn,
                            visitor,
                            packed_fn: ptr::null(),
                            packed_arg: ptr::null_mut(),
                            stable: att != 0,
                            try_slabs: !published && remap.is_null(),
                            loc,
                            found_out: &mut found,
                        })?;
                    }
                    let result_out = sift_pg_base::guard::host_out(false, |output, eb| {
                        f2e_loc_finish(
                            rel,
                            v.cast_mut().cast(),
                            (&raw const sr.0).cast_mut().cast(),
                            loc.cast(),
                            remap.cast_mut(),
                            check.cast_mut(),
                            arg,
                            tid,
                            att as i32,
                            found,
                            published,
                            output,
                            eb,
                        )
                    })?;
                    found = result_out;
                    cv = (*v).manifest_version;
                    let mut ok = if published {
                        found
                            && crate::f2::manifest::mf::rt_read::recheck_version_inner(&sr.0)? == cv
                    } else if found && remap.is_null() {
                        check.is_null()
                            || crate::f2::manifest::mf::rt_read::entry_current_inner(
                                rel,
                                (&raw const (*loc).entry).cast(),
                                cv,
                                &mut cv,
                            )?
                    } else {
                        crate::f2::storage::root::rel::meta_ops::read_meta_inner(rel)?
                            .manifest_version
                            == cv
                    };
                    if !ok && published && found && !range.is_null() && !(*loc).gb.is_null() {
                        let (_, now) = find_key_ver_inner(rel, Some(&(*loc).entry.key_lo), true)?;
                        ok = now.part_id == (*loc).entry.part_id
                            && now.key_lo == (*loc).entry.key_lo
                            && now.manifest_gen == (*loc).entry.manifest_gen;
                    }
                    if !ok && published && !found {
                        let m = mf_read_meta_inner(&sr.0, None)?;
                        ok = m.manifest_version == cv;
                    }
                    if (att != 0 && (range.is_null() || !found)) || ok {
                        break;
                    }
                    if !(*loc).gb.is_null() {
                        crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_unref((*loc).gb);
                    }
                    ptr::write_bytes(loc, 0, 1);
                    found = false;
                    if att != 0 {
                        break;
                    }
                }
                if found && !version.is_null() {
                    *version = cv;
                }
            }
            #[cfg(feature = "testing")]
            host_result!(f2e_loc_report(
                rel,
                &usage,
                found,
                requests,
                loc_arg.parts.get(),
                loc_arg.granules.get(),
                sift_pg_base::pg::externs::SLEEP_COUNT.get() - sleeps
            ))?;
            drop(sr);
            outer.done = true;
            *found_out = found;
            Ok(())
        })
    }
}
#[cfg(feature = "testing")]
#[derive(Default)]
#[repr(C)]
struct LocateUsage {
    blocks: i64,
    hits: i64,
    reads: i64,
    dirtied: i64,
    written: i64,
    temp_read: i64,
    temp_written: i64,
    wal: u64,
}
unsafe extern "C" {
    #[cfg(feature = "testing")]
    fn f2e_loc_usage(
        rel: *mut HostRel,
        usage: *mut LocateUsage,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[cfg(feature = "testing")]
    fn f2e_loc_report(
        rel: *mut HostRel,
        usage: *const LocateUsage,
        found: bool,
        requests: c_int,
        parts: u64,
        granules: u64,
        sleeps: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_loc_finish(
        rel: *mut HostRel,
        plan: *mut c_void,
        read: *mut c_void,
        loc: *mut c_void,
        remap: *mut c_void,
        check: *mut c_void,
        arg: *mut c_void,
        tid: u64,
        attempt: i32,
        found: bool,
        published: bool,
        result: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_loc_candidates();
    fn f2e_loc_plan(
        rel: *mut HostRel,
        pins: *mut c_void,
        retry: bool,
        plan: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_loc_found(packed: *mut c_void, found: *mut bool);
    fn f2e_loc_packed(
        packed: *mut c_void,
        version: u64,
        hit: *mut *mut c_void,
        arg: *mut *mut c_void,
    );
    fn f2e_loc_begin(
        rel: *mut HostRel,
        guarded: *mut bool,
        is_index: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_loc_accept(
        buffer: *mut c_void,
        entry: *mut c_void,
        row: i32,
        arg: *mut c_void,
        accept: *mut c_void,
        accepted: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_loc_appends(
        rel: *mut HostRel,
        part_id: u32,
        recovery: *mut bool,
        appends: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
use crate::f2::storage::root::maint::sql_ffi::f2e_unguard;
use crate::storage::root::scan::slab::f2e_slab_info;
