//! Rust-owned slab-range check and point-locate retry/range loop
//! (replaces `op 114` and `op 115` in `f2_root_pg_ext.c`).

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2_fsm_manifest_ffi::mf_io::CSiftStructRead;
use crate::f2_fsm_manifest_ffi::mf_rt_read::{
    find_key_ver_inner, mf_read_meta_inner, struct_read_end_inner, struct_read_push_inner,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftF2PartPin, CSiftPartitionEntry};
use crate::f2d_storage_ffi::f2_cache_ffi::CSiftPlanSnapshot;
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate::CSiftF2Loc;
use crate::f2d_storage_ffi::f2_root_scan_ffi::locate_ops::sift_f2s3_loc_indexed_probe_rs;
use crate::f2d_storage_ffi::f2_root_scan_ffi::scan_prims::{
    sift_f2s3_loc_filter_key_marks_try, sift_f2s3_loc_pin_open_try, sift_f2s3_loc_pin_release,
    sift_f2s3_loc_visit_gran_try,
};
use crate::guard::{host_try, run_ffi};
use crate::r3_f2_gp_ffi::delvec_ffi::CChainStamp;
use crate::r3_f2_pc_ffi::pg_mcxt_reset;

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
                let mut ac = F2rCall::new();
                ac.p[0] = rel;
                ac.u[0] = e.part_id;
                host_try(|eb| ac.e(114, eb))?;
                let in_rec = ac.b[1];
                let ap = ac.u[2];
                if !*l0_known_inout || in_rec || *appends_inout != ap {
                    let mut tv = crate::f2_fsm_manifest_ffi::CSiftPartTailView::none(true);
                    crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_captured_inner(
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
                    crate::r3_f2_gp_ffi::l0_ffi::slab::sift_r3_l0_slab_stamp(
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
                let mut ec = F2rCall::new();
                ec.i[0] = 0;
                ec.p[0] = store.cast_mut();
                host_try(|eb| ec.e(80, eb))?;
                let spec = ec.p[1];
                let (mut tmin, mut tmax) = (0u64, 0u64);
                host_try(|eb| {
                    crate::r3_f2_gp_ffi::l0_ffi::slab::sift_r3_l0_slab_tid_bounds(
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
                    crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_f2_gbuf_unref((*self.loc).gb);
                }
                ptr::write_bytes(self.loc, 0, 1);
            }
            pg_mcxt_reset(self.pins);
            let mut uc = F2rCall::new();
            uc.p[0] = self.rel;
            uc.b[0] = self.guarded;
            uc.e_void(63);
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
                    crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_r3_gbuf_row_next(
                        gb, a.tid, r, &mut nxt, eb,
                    )
                })?;
                if nxt < 0 {
                    break;
                }
                r = nxt;
                let mut dg = ptr::null();
                host_try(|eb| {
                    crate::r3_f2_gp_ffi::gbuf_ffi::dv::sift_r3_pin_dv_granule(
                        a.rel, pin_p, gran_id, &mut dg, eb,
                    )
                })?;
                let mut dead = false;
                if !dg.is_null() {
                    host_try(|eb| {
                        crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_r3_dv_row_deleted(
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
                        let mut ac = F2rCall::new();
                        ac.i[0] = 2;
                        ac.p[0] = gb;
                        ac.p[1] = entry.cast_mut().cast();
                        ac.i[1] = i64::from(r);
                        ac.p[2] = a.arg;
                        ac.p[3] = a.accept.cast_mut();
                        host_try(|eb| ac.e(111, eb))?;
                        ac.b[0]
                    };
                    if ok {
                        row = r;
                        break;
                    }
                }
            }
        } else {
            host_try(|eb| {
                crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_r3_gbuf_row_next(
                    gb, a.tid, -1, &mut row, eb,
                )
            })?;
        }
        if row < 0 {
            return Ok(false);
        }
        (*a.loc).entry = *entry;
        (*a.loc).gb = crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_f2_gbuf_ref(gb);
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
            let mut ic = F2rCall::new();
            ic.i[0] = 0;
            ic.p[0] = rel;
            host_try(|eb| ic.e(115, eb))?;
            let guarded = ic.b[0];
            let is_index = ic.b[1];
            let gcache_get_fn =
                crate::r3_tbl2_ffi::tbl_f2_api_cache::sift_f2_gcache_get as *const c_void;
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

            let mut vc = F2rCall::new();
            vc.i[0] = 1;
            vc.p[0] = rel;
            vc.p[1] = pins;
            host_try(|eb| vc.e(115, eb))?;
            let mut v: *const CSiftPlanSnapshot = vc.p[2].cast();
            let mut cv = (*v).manifest_version;
            let mut found = false;

            if !packed.is_null() {
                let mut pc = F2rCall::new();
                pc.i[0] = 2;
                pc.p[0] = packed;
                pc.u[0] = cv;
                pc.e_void(115);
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
                        pc.p[1],
                        pc.p[2],
                        false,
                        false,
                        loc,
                        &mut taken,
                        eb,
                    )
                })?;
                let mut pf = F2rCall::new();
                pf.i[0] = 3;
                pf.p[0] = packed;
                pf.e_void(115);
                found = taken && pf.b[0];
            }

            if !found {
                for att in 0..2u32 {
                    found = false;
                    if att != 0 {
                        let mut rc = F2rCall::new();
                        rc.i[0] = 1;
                        rc.p[0] = rel;
                        rc.p[1] = pins;
                        rc.b[0] = true;
                        host_try(|eb| rc.e(115, eb))?;
                        v = rc.p[2].cast();
                    }
                    if !range.is_null() {
                        let mut rc = F2rCall::new();
                        rc.i[0] = 4;
                        rc.e_void(115);
                        let mut end_i: c_int = 0;
                        let first_i = crate::f2d_storage_ffi::prune_ffi::sift_f2_key_partitions(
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
                                if !crate::f2d_storage_ffi::prune_ffi::sift_f2_key_range_meets(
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

                    // Remap + check + gates via thin op 115 sub 9, version validation in Rust
                    let mut post = F2rCall::new();
                    post.i[0] = 9;
                    post.p[0] = rel;
                    post.p[1] = v.cast_mut().cast();
                    post.p[2] = (&raw const sr.0).cast_mut().cast();
                    post.p[3] = loc.cast();
                    post.p[4] = remap.cast_mut();
                    post.p[5] = check.cast_mut();
                    post.p[6] = arg;
                    post.u[0] = tid;
                    post.i[1] = i64::from(att);
                    post.b[0] = found;
                    post.b[1] = published;
                    host_try(|eb| post.e(115, eb))?;
                    found = post.b[0];
                    cv = (*v).manifest_version;
                    let mut ok = if published {
                        found
                            && crate::f2_fsm_manifest_ffi::mf_rt_read::recheck_version_inner(&sr.0)?
                                == cv
                    } else if found && remap.is_null() {
                        check.is_null()
                            || crate::f2_fsm_manifest_ffi::mf_rt_read::entry_current_inner(
                                rel,
                                (&raw const (*loc).entry).cast(),
                                cv,
                                &mut cv,
                            )?
                    } else {
                        crate::f2d_storage_ffi::f2_root_rel_ffi::meta_ops::read_meta_inner(rel)?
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
                        crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::sift_f2_gbuf_unref((*loc).gb);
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
