//! Rust-owned slab-range check and point-locate retry/range loop

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::manifest::mf_io::CSiftStructRead;
use crate::f2::manifest::mf_rt_read::{
    find_key_ver_inner, mf_read_meta_inner, struct_read_end_inner, struct_read_push_inner,
};
use crate::f2::storage::abi::structs::{CSiftF2PartPin, CSiftPartitionEntry};
use crate::f2::storage::common::pg_mcxt_reset;
use crate::f2::storage::l0::delvec::CChainStamp;
use crate::f2::storage::root::cache::CSiftPlanSnapshot;

use crate::f2::storage::root::scan::locate::CSiftF2Loc;
use crate::f2::storage::root::scan::locate_ops::sift_f2s3_loc_indexed_probe_rs;
use crate::f2::storage::root::scan::scan_prims::{
    sift_f2s3_loc_filter_key_marks_try, sift_f2s3_loc_pin_open_try, sift_f2s3_loc_pin_release,
    sift_f2s3_loc_visit_gran_try,
};
use crate::guard::{host_try, run_ffi};

use crate::f2::storage::abi::consts::SIFT_PARTENTRY_TAIL_BACKED;

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn loc_slab_check_rs(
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
    unsafe {
        run_ffi(err, || {
            let e = &*entry;
            let lh = if (e.flags & SIFT_PARTENTRY_TAIL_BACKED) == 0 {
                e.l0_slab_blk
            } else {
                let mut recovery_out = false;
                let mut ap = 0;
                host_try(|eb| {
                    f2e_loc_appends(rel, e.part_id as u32, &mut recovery_out, &mut ap, eb)
                })?;
                let in_rec = recovery_out;

                if !*l0_known_inout || in_rec || *appends_inout != ap {
                    let mut tv = crate::f2::manifest::common::CSiftPartTailView::none(true);
                    crate::f2::manifest::mf_rt_tail::part_tail_read_captured_inner(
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
                let mut cur: CChainStamp = zeroed();
                host_try(|eb| {
                    crate::f2::storage::l0::ops::slab::sift_r3_l0_slab_stamp(
                        rel, e.part_id, lh, &mut cur, eb,
                    )
                })?;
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
                let mut recovery_out = false;
                host_try(|eb| {
                    f2e_slab_info(
                        store.cast_mut(),
                        &mut spec,
                        &mut snapshot_out,
                        &mut recovery_out,
                        eb,
                    )
                })?;

                let (mut tmin, mut tmax) = (0u64, 0u64);
                host_try(|eb| {
                    crate::f2::storage::l0::ops::slab::sift_r3_l0_slab_tid_bounds(
                        rel,
                        e.part_id,
                        lh,
                        spec,
                        stamp_inout.cast(),
                        &mut tmin,
                        &mut tmax,
                        eb,
                    )
                })?;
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
    rel: *mut c_void,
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
            pg_mcxt_reset(self.pins);

            f2e_unguard(self.rel, self.guarded);
        }
    }
}

pub(super) struct LocCbArg {
    pub rel: *mut c_void,
    pub tid: u64,
    pub loc: *mut CSiftF2Loc,
    pub live_only: bool,
    pub xc: *mut c_void,
    pub accept: *const c_void,
    pub arg: *mut c_void,
}

pub(super) unsafe extern "C" fn loc_cb_sentinel(
    _gb: *mut c_void,
    _entry: *const CSiftPartitionEntry,
    _tail: *const c_void,
    _arg: *mut c_void,
) -> bool {
    false
}

pub(super) unsafe fn loc_cb_inner(
    gb: *mut c_void,
    pin_p: *mut c_void,
    gran_id: u32,
    entry: *const CSiftPartitionEntry,
    arg: *mut c_void,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let a = &*arg.cast::<LocCbArg>();
        let mut row: c_int = -1;
        if a.live_only {
            let mut r: c_int = -1;
            loop {
                let mut nxt: c_int = -1;
                host_try(|eb| {
                    crate::f2::storage::l0::gbuf::gbuf::sift_r3_gbuf_row_next(
                        gb, a.tid, r, &mut nxt, eb,
                    )
                })?;
                if nxt < 0 {
                    break;
                }
                r = nxt;
                let mut dg = ptr::null();
                host_try(|eb| {
                    crate::f2::storage::l0::gbuf::dv::sift_r3_pin_dv_granule(
                        a.rel, pin_p, gran_id, &mut dg, eb,
                    )
                })?;
                let mut dead = false;
                if !dg.is_null() {
                    host_try(|eb| {
                        crate::f2::storage::l0::delvec::dv_exports::sift_r3_dv_row_deleted(
                            dg,
                            r as u16,
                            a.xc.cast(),
                            &mut dead,
                            eb,
                        )
                    })?;
                }
                if !dead {
                    let ok = if a.accept.is_null() {
                        true
                    } else {
                        let mut accepted_out = false;
                        host_try(|eb| {
                            f2e_loc_accept(
                                gb,
                                entry.cast_mut().cast(),
                                r,
                                a.arg,
                                a.accept.cast_mut(),
                                &mut accepted_out,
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
            host_try(|eb| {
                crate::f2::storage::l0::gbuf::gbuf::sift_r3_gbuf_row_next(
                    gb, a.tid, -1, &mut row, eb,
                )
            })?;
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

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn loc_point_rs(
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
        run_ffi(err, || {
            *loc = zeroed();
            let mut guarded = false;
            let mut is_index = false;
            host_try(|eb| f2e_loc_begin(rel, &mut guarded, &mut is_index, eb))?;

            let is_index = is_index;
            let gcache_get_fn = crate::host::sift_f2_gcache_get as *const c_void;
            let loc_cb_fn = loc_cb_sentinel as *const c_void;
            let mut loc_arg = LocCbArg {
                rel,
                tid,
                loc,
                live_only,
                xc,
                accept,
                arg,
            };
            let loc_arg_ptr = (&raw mut loc_arg).cast::<c_void>();
            let mut outer = LocOuterGuard {
                rel,
                pins,
                loc,
                guarded,
                done: false,
            };

            let mut rd: CSiftStructRead = zeroed();
            struct_read_push_inner(rel, &mut rd, false)?;
            let sr = LocStructGuard(rd, true);

            let mut plan_out = ptr::null_mut();
            host_try(|eb| f2e_loc_plan(rel, pins, false, &mut plan_out, eb))?;
            let mut v: *const CSiftPlanSnapshot = plan_out.cast();
            let mut cv = (*v).manifest_version;
            let mut found = false;

            if !packed.is_null() {
                let mut hit_out = ptr::null_mut();
                let mut arg_out = ptr::null_mut();
                f2e_loc_packed(packed, cv, &mut hit_out, &mut arg_out);
                let mut taken = false;
                host_try(|eb| {
                    sift_f2s3_loc_indexed_probe_rs(
                        rel,
                        store,
                        v,
                        pins,
                        tid,
                        ptr::null(),
                        ptr::null(),
                        ptr::null_mut(),
                        hit_out,
                        arg_out,
                        false,
                        false,
                        loc,
                        &mut taken,
                        eb,
                    )
                })?;
                let mut found_out = false;
                f2e_loc_found(packed, &mut found_out);
                found = taken && found_out;
            }

            if !found {
                for att in 0..2u32 {
                    found = false;
                    if att != 0 {
                        let mut plan_out = ptr::null_mut();
                        host_try(|eb| f2e_loc_plan(rel, pins, true, &mut plan_out, eb))?;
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
                            host_try(|eb| crate::c_host::sift_host_check_interrupts(eb))?;
                            let entry = (*v).partitions.add(pi);
                            let pl = &*(*v).partlists.add(pi);
                            let parts = pl.parts;
                            let np = pl.nparts.max(0) as usize;
                            for j in 0..np {
                                if found {
                                    break;
                                }
                                let d = parts.add(j);
                                if (*d).tid_max != 0 && ((*d).tid_min > tid || (*d).tid_max < tid) {
                                    continue;
                                }
                                if !crate::f2::storage::part::prune::sift_f2_key_range_meets(
                                    d.cast(),
                                    range.cast(),
                                ) {
                                    continue;
                                }
                                let mut pin_ptr = ptr::null_mut();
                                host_try(|eb| {
                                    sift_f2s3_loc_pin_open_try(
                                        rel,
                                        store,
                                        d,
                                        (*entry).part_id as u32,
                                        &mut pin_ptr,
                                        eb,
                                    )
                                })?;
                                let pg = LocPinGuard(pin_ptr);
                                let ng = (*(*pg.0).part).hdr.ngranules;
                                if (*pg.0).tid_max >= tid && (*pg.0).tid_min <= tid {
                                    let mut gids = Vec::with_capacity(ng as usize);
                                    if ng <= 16 {
                                        gids.extend(0..ng);
                                    } else {
                                        for g in 0..ng {
                                            let gd = &*(*pg.0).gdir.add(g as usize);
                                            if gd.tid_min <= tid && gd.tid_max >= tid {
                                                gids.push(g);
                                            }
                                        }
                                        let mut n = gids.len() as c_int;
                                        if n > 4 && is_index {
                                            host_try(|eb| {
                                                sift_f2s3_loc_filter_key_marks_try(
                                                    rel,
                                                    pg.0,
                                                    range,
                                                    gids.as_mut_ptr(),
                                                    &mut n,
                                                    eb,
                                                )
                                            })?;
                                            gids.truncate(n.max(0) as usize);
                                        }
                                    }
                                    for &g in &gids {
                                        if found {
                                            break;
                                        }
                                        host_try(|eb| {
                                            sift_f2s3_loc_visit_gran_try(
                                                rel,
                                                store,
                                                pg.0,
                                                entry,
                                                ptr::null(),
                                                g,
                                                tid,
                                                tid,
                                                true,
                                                gcache_get_fn,
                                                loc_cb_fn,
                                                loc_arg_ptr,
                                                &mut found,
                                                eb,
                                            )
                                        })?;
                                    }
                                }
                            }
                        }
                    } else {
                        host_try(|eb| {
                            sift_f2s3_loc_indexed_probe_rs(
                                rel,
                                store,
                                v,
                                pins,
                                tid,
                                gcache_get_fn,
                                loc_cb_fn,
                                loc_arg_ptr,
                                ptr::null(),
                                ptr::null_mut(),
                                att != 0,
                                !published && remap.is_null(),
                                loc,
                                &mut found,
                                eb,
                            )
                        })?;
                    }

                    let mut result_out = false;
                    host_try(|eb| {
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
                            &mut result_out,
                            eb,
                        )
                    })?;
                    found = result_out;
                    cv = (*v).manifest_version;
                    let mut ok = if published {
                        found
                            && crate::f2::manifest::mf_rt_read::recheck_version_inner(&sr.0)? == cv
                    } else if found && remap.is_null() {
                        check.is_null()
                            || crate::f2::manifest::mf_rt_read::entry_current_inner(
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
            drop(sr);
            outer.done = true;
            *found_out = found;
            Ok(())
        })
    }
}

unsafe extern "C" {
    fn f2e_loc_finish(
        rel: *mut c_void,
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
        rel: *mut c_void,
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
        rel: *mut c_void,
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
        rel: *mut c_void,
        part_id: u32,
        recovery: *mut bool,
        appends: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

use super::slab_host::f2e_slab_info;
use crate::f2::storage::root::maint::sql_ffi::f2e_unguard;
