use super::locate::*;
use super::slab_view::sift_f2_slab_locate_tid;
use crate::f2::storage::abi::base::{CGranuleDesc, pg_free};
use crate::f2::storage::abi::structs::{CSiftF2PartPin, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::{
    corrupt_data_err, err_from_buf, pg_mcxt_delete, pg_mcxt_reset, pg_rs_call_out,
};
use crate::f2::storage::part::base::read::sift_part_section;
use crate::f2::storage::root::cache::{
    CSiftPlanSnapshot, sift_f2_manifest_meta, sift_plan_cache_get,
};
use crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try;
use crate::f2::storage::root::tail::prims::{
    SIFT_PARTENTRY_TAIL_BACKED, partentry_disk_tail_blk, sift_f2s3_chk_mcxt_create_try,
    sift_f2s3_tail_mcxt_alloc_in_try,
};
use crate::guard::{opt_slice, run_ffi};
use crate::host::sift_host_mcxt_register_cb;
use crate::storage::root::scan::loc::GranuleVisitor;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_ROW_PACK;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::tid_locate::{
    GranSlotC, GranuleDescC, build_gran_interval_from_gdir, pack_order_key, point_granule,
    query_gran_interval, validate_dedup_hash_hits_gdir,
};
use sift_host::SiftError;
struct PinMeta {
    ng: u32,
    gdir: *const CGranuleDesc,
    tid_min: u64,
    tid_max: u64,
    nrows: u64,
    ext_flags: u8,
    part: *const sift_pg_col::host::types::CSiftPart,
}
unsafe fn read_pin_meta(pin: *const CSiftF2PartPin) -> PinMeta {
    unsafe {
        let mut m: PinMeta = core::mem::zeroed();
        sift_f2s3_loc_pin_meta(SiftF2s3LocPinMetaArgs {
            pin,
            ng_out: &mut m.ng,
            gdir_out: &mut m.gdir,
            tid_min_out: &mut m.tid_min,
            tid_max_out: &mut m.tid_max,
            nrows_out: &mut m.nrows,
            ext_flags_out: &mut m.ext_flags,
            part_out: &mut m.part,
        });
        m
    }
}
unsafe fn try_tid_dir_grans(
    rel: *mut HostRel,
    pin: *mut CSiftF2PartPin,
    tid: u64,
    build: bool,
) -> Result<Option<Vec<u32>>, SiftError> {
    unsafe {
        let mut gptr = ptr::null_mut();
        let mut ng: c_int = 0;
        let mut ok = false;
        let mut eb = SiftErrBuf::default();
        crate::f2::storage::common::check_eb(
            sift_f2s3_loc_tid_dir_grans_try(SiftF2s3LocTidDirGransTryArgs {
                rel,
                pin,
                tid,
                build,
                gids_out: &mut gptr,
                n_out: &mut ng,
                ok_out: &mut ok,
                err: &mut eb,
            }),
            &eb,
        )?;
        if !ok {
            return Ok(None);
        }
        let v = opt_slice(gptr, usize::try_from(ng).unwrap_or(0)).to_vec();
        if !gptr.is_null() {
            pg_free(gptr);
        }
        Ok(Some(v))
    }
}
unsafe fn gran_index(pin: *mut CSiftF2PartPin) -> Result<*const CGranIntervalIdx, SiftError> {
    unsafe {
        let cur = sift_f2s3_loc_pin_gidx(&mut *pin, ptr::null_mut());
        if !cur.is_null() {
            return Ok(cur.cast());
        }
        let pm = read_pin_meta(pin);
        let (ng, gdir) = (pm.ng, pm.gdir);
        let cx = (*pin).cx.cast::<u8>();
        let leaves = ng.max(1).next_power_of_two();
        let (mut ix_p, mut sl_p, mut mx_p) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        for (dst, sz, zero) in [
            (&mut ix_p, size_of::<CGranIntervalIdx>(), false),
            (
                &mut sl_p,
                (ng.max(1) as usize) * size_of::<GranSlotC>(),
                false,
            ),
            (&mut mx_p, (leaves as usize) * 2 * size_of::<u64>(), true),
        ] {
            sift_f2s3_tail_mcxt_alloc_in_try(cx.cast(), sz, zero, dst)?;
        }
        let gd = opt_slice(gdir.cast::<GranuleDescC>(), ng as usize);
        let slots = core::slice::from_raw_parts_mut(sl_p.cast::<GranSlotC>(), ng as usize);
        let tree = core::slice::from_raw_parts_mut(mx_p.cast::<u64>(), (leaves as usize) * 2);
        build_gran_interval_from_gdir(gd, slots, tree, leaves);
        let ix = ix_p.cast::<CGranIntervalIdx>();
        {
            *ix = CGranIntervalIdx {
                n: ng as c_int,
                slots: sl_p.cast(),
                leaves,
                max: mx_p.cast(),
            };
            let _ = sift_f2s3_loc_pin_gidx(&mut *pin, ix.cast());
            sift_f2s3_loc_pin_uncache_if_over(pin);
        }
        Ok(ix)
    }
}
unsafe fn part_granules(
    rel: *mut HostRel,
    pin: *mut CSiftF2PartPin,
    lo: u64,
    hi: u64,
    range: *const c_void,
) -> Result<Vec<u32>, SiftError> {
    unsafe {
        if lo == hi {
            if let Some(v) = try_tid_dir_grans(rel, pin, lo, false)? {
                return Ok(v);
            }
        }
        let ix = &*gran_index(pin)?;
        let len = usize::try_from(ix.n).unwrap_or(0);
        let mut out = vec![0u32; len];
        let sl = opt_slice(ix.slots, len);
        let tree = opt_slice(ix.max, (ix.leaves as usize) * 2);
        let mut n = query_gran_interval(sl, tree, ix.leaves, lo, hi, &mut out);
        out.truncate(n);
        if !range.is_null() && n > GRAN_DIR_CANDIDATES {
            let mut ni = n as c_int;
            (sift_f2s3_loc_filter_key_marks_try(rel, pin, range, out.as_mut_ptr(), &mut ni))?;
            n = usize::try_from(ni).unwrap_or(0);
            out.truncate(n);
        }
        if lo == hi && n > GRAN_DIR_CANDIDATES {
            if let Some(v) = try_tid_dir_grans(rel, pin, lo, true)? {
                return Ok(v);
            }
        }
        Ok(out)
    }
}
struct VisitDescArgs<'a0, 'a1, 'a2> {
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    entry: &'a0 CSiftPartitionEntry,
    desc: &'a1 CSiftPartDesc,
    tail: *const c_void,
    lo: u64,
    hi: u64,
    one_block: bool,
    load_fn: *const c_void,
    visitor: GranuleVisitor<'a2>,
    range: *const c_void,
    packed_fn: *const c_void,
    packed_arg: *mut c_void,
}
unsafe fn visit_desc(
    VisitDescArgs {
        rel,
        store,
        entry,
        desc,
        tail,
        lo,
        hi,
        one_block,
        load_fn,
        visitor,
        range,
        packed_fn,
        packed_arg,
    }: VisitDescArgs<'_, '_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        #[cfg(feature = "testing")]
        if let GranuleVisitor::Point(a) = visitor {
            a.parts.set(a.parts.get() + 1);
        }
        let packed = !packed_fn.is_null() && (desc.ext_flags & SIFT_PART_EXT_ROW_PACK) != 0;
        if load_fn.is_null() && !packed {
            return Ok(false);
        }
        let mut eb = SiftErrBuf::default();
        let mut pin = ptr::null_mut();
        let st =
            sift_f2s3_loc_pin_open_try(rel, store, desc, entry.part_id as u32, &mut pin, &mut eb);
        sift_pg_base::pg::error::check_status(st, &eb)?;
        let res = (|| -> Result<bool, SiftError> {
            let pm = read_pin_meta(pin);
            let (ng, gdir, tmin, tmax, _nrows, eflags, part_p) = (
                pm.ng,
                pm.gdir,
                pm.tid_min,
                pm.tid_max,
                pm.nrows,
                pm.ext_flags,
                pm.part,
            );
            let in_part = tmax >= lo && tmin <= hi;
            let point = lo == hi;
            let hashed = point && !sift_part_section(part_p, SEC_TID_HASH).is_null();
            let candidate = if in_part && point && !packed && ng <= GRAN_INDEX_MIN_GRANULES {
                let mut tidx = ptr::null();
                let st = sift_f2s3_loc_tidx_try(rel, pin, &mut tidx, &mut eb);
                sift_pg_base::pg::error::check_status(st, &eb)?;
                point_granule(opt_slice(tidx, ng as usize), lo)
            } else {
                -2
            };
            let possible = in_part && candidate != -1;
            let (mut stop, mut cached_hit) = (false, false);
            if candidate >= 0 && hashed {
                let st = sift_f2s3_loc_gcache_has_try(
                    rel,
                    store,
                    pin,
                    candidate as u32,
                    load_fn,
                    &mut cached_hit,
                    &mut eb,
                );
                sift_pg_base::pg::error::check_status(st, &eb)?;
            }
            if candidate >= 0 && (!hashed || cached_hit) {
                (sift_f2s3_loc_visit_gran_try(SiftF2s3LocVisitGranTryArgs {
                    rel,
                    store,
                    pin,
                    entry,
                    tail,
                    g: candidate as u32,
                    lo,
                    hi,
                    one_block,
                    load_fn,
                    visitor,
                    stop_out: &mut stop,
                }))?;
                return Ok(stop);
            }
            if possible && (hashed || (!load_fn.is_null() && ng > GRAN_INDEX_MIN_GRANULES)) {
                let gids = if hashed {
                    let mut hits_ptr = ptr::null_mut();
                    let mut nhits: c_int = 0;
                    let st = sift_f2s3_loc_hash_find_try(
                        rel,
                        pin,
                        lo,
                        &mut hits_ptr,
                        &mut nhits,
                        &mut eb,
                    );
                    sift_pg_base::pg::error::check_status(st, &eb)?;
                    let nh = usize::try_from(nhits).unwrap_or(0);
                    let hits = opt_slice(hits_ptr, nh);
                    let gd = opt_slice(gdir.cast::<GranuleDescC>(), ng as usize);
                    let mut out = vec![0u32; nh];
                    let ok_n = validate_dedup_hash_hits_gdir(hits, gd, &mut out);
                    let mut packed_taken = false;
                    let pk_st = if ok_n.is_ok()
                        && !packed_fn.is_null()
                        && (eflags & SIFT_PART_EXT_ROW_PACK) != 0
                    {
                        sift_f2s3_loc_packed_call_try(
                            packed_fn,
                            pin,
                            entry,
                            hits_ptr,
                            nhits,
                            packed_arg,
                            &mut packed_taken,
                            &mut eb,
                        )
                    } else {
                        SiftStatus::Ok
                    };
                    if !hits_ptr.is_null() {
                        pg_free(hits_ptr);
                    }
                    let n_dedup = ok_n.map_err(|_| {
                        corrupt_data_err(
                            "sift: an address hash entry names a row outside its granule",
                        )
                    })?;
                    sift_pg_base::pg::error::check_status(pk_st, &eb)?;
                    if packed_taken {
                        return Ok(true);
                    }
                    out.truncate(n_dedup);
                    out
                } else {
                    part_granules(rel, pin, lo, hi, range)?
                };
                for g in gids {
                    (sift_f2s3_loc_visit_gran_try(SiftF2s3LocVisitGranTryArgs {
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
                        stop_out: &mut stop,
                    }))?;
                    if stop {
                        break;
                    }
                }
            } else if possible {
                for g in 0..ng {
                    (sift_f2s3_loc_visit_gran_try(SiftF2s3LocVisitGranTryArgs {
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
                        stop_out: &mut stop,
                    }))?;
                    if stop {
                        break;
                    }
                }
            }
            Ok(stop)
        })();
        sift_f2s3_loc_pin_release(pin);
        res
    }
}
/* ---- Direct C-ABI entrypoints ---- */
unsafe extern "C" fn tid_scan_drop_cb(arg: *mut c_void) {
    if !arg.is_null() {
        unsafe { drop(Box::from_raw(arg.cast::<TidScan>())) };
    }
}
pub unsafe fn tid_scan_open_res(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut TidScan, SiftError> {
    unsafe {
        let view =
            super::slab_view::view_matching_res(rel, store, ptr::null(), ptr::null_mut(), cx)?;
        let (index, owned_index) = if (*view).slabs_in_memory {
            acquire_tid_index(rel, &*view, cx)?
        } else {
            (ptr::null_mut(), None)
        };
        let raw = Box::into_raw(Box::new(TidScan {
            rel,
            store: store.cast(),
            view,
            index,
            _owned_index: owned_index,
        }));
        let mut ceb = SiftErrBuf::default();
        let st = sift_host_mcxt_register_cb(cx, tid_scan_drop_cb, raw.cast(), &mut ceb);
        if st != SiftStatus::Ok {
            drop(Box::from_raw(raw));
            return Err(err_from_buf(st, &ceb));
        }
        Ok(raw)
    }
}
pub unsafe fn sift_f2_tid_scan_view(scan: *const sift_abi::handles::SiftAggScan) -> *const c_void {
    unsafe { (*scan.cast::<TidScan>()).view.cast() }
}
pub unsafe fn tid_scan_visit_res(
    sc: &TidScan,
    lo: u64,
    hi: u64,
    load: *const c_void,
    cb: *const c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let mut pins = ptr::null_mut();
        let mut ceb = SiftErrBuf::default();
        crate::f2::storage::common::check_eb(
            sift_f2s3_chk_mcxt_create_try(c"sift f2 visit".as_ptr(), &mut pins, &mut ceb),
            &ceb,
        )?;
        let vres = (|| -> Result<(), SiftError> {
            let (ix_ptr, _owned) = if !sc.index.is_null() {
                (sc.index, None)
            } else {
                acquire_tid_index(sc.rel, &*sc.view, pins)?
            };
            let (ix, view, one_block) = (&*ix_ptr, &*sc.view, (lo >> 16) == (hi >> 16));
            let mut err_res = Ok(());
            let _ = ix.visit(lo, hi, |slot| {
                let (pi, pj) = (slot.partition as usize, slot.part as usize);
                let (entry, desc, tail) = (
                    &*view.partitions.add(pi),
                    &*(*view.partlists.add(pi)).parts.add(pj),
                    sift_f2s3_loc_tail_at(sc.view, slot.partition),
                );
                match visit_desc(VisitDescArgs {
                    rel: sc.rel,
                    store: sc.store.cast(),
                    entry: entry,
                    desc: desc,
                    tail: tail,
                    lo: lo,
                    hi: hi,
                    one_block: one_block,
                    load_fn: load,
                    visitor: GranuleVisitor::Scan { callback: cb, arg },
                    range: ptr::null(),
                    packed_fn: ptr::null(),
                    packed_arg: ptr::null_mut(),
                }) {
                    Ok(stop) => stop,
                    Err(e) => {
                        err_res = Err(e);
                        true
                    }
                }
            });
            err_res
        })();
        pg_mcxt_delete(pins);
        vres
    }
}
pub unsafe fn visit_granules_res(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    lo: u64,
    hi: u64,
    cb: *const c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let mut cx = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        crate::f2::storage::common::check_eb(
            sift_f2s3_chk_mcxt_create_try(c"sift f2 tid scan".as_ptr(), &mut cx, &mut eb),
            &eb,
        )?;
        let scan_res = tid_scan_open_res(rel, store, cx);
        let res = match scan_res {
            Ok(scan) => {
                let load = sift_f2s3_loc_gbuf_load_fn();
                tid_scan_visit_res(&*scan, lo, hi, load, cb, arg)
            }
            Err(e) => Err(e),
        };
        pg_mcxt_delete(cx);
        res
    }
}
pub unsafe fn sift_f2_locate_ordinal(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    entry: *const CSiftPartitionEntry,
    desc: *const CSiftPartDesc,
    granule: u32,
    row: u16,
    loc: *mut CSiftF2Loc,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, false, |out| {
            sift_f2s3_loc_ordinal_try(SiftF2s3LocOrdinalTryArgs {
                rel,
                store,
                entry,
                desc,
                granule,
                row,
                loc,
                found_out: out,
            })
        })
    }
}
pub unsafe fn sift_f2_locate_order(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    tid: u64,
) -> u64 {
    unsafe {
        pg_rs_call_out(rel, u64::MAX, |out, eb| {
            run_ffi(eb, || {
                let mut pins = ptr::null_mut();
                let mut ceb = SiftErrBuf::default();
                crate::f2::storage::common::check_eb(
                    sift_f2s3_chk_mcxt_create_try(c"sift f2 visit".as_ptr(), &mut pins, &mut ceb),
                    &ceb,
                )?;
                let v = sift_plan_cache_get(rel, pins);
                let ores = (|| -> Result<u64, SiftError> {
                    let (ix_ptr, _owned) = acquire_tid_index(rel, &*v, pins)?;
                    let (ix, view) = (&*ix_ptr, &*v);
                    let mut key = u64::MAX;
                    let mut err_res = Ok(());
                    let _ = ix.visit(tid, tid, |slot| {
                        let (pi, pj) = (slot.partition as usize, slot.part as usize);
                        let entry = &*view.partitions.add(pi);
                        let desc = &*(*view.partlists.add(pi)).parts.add(pj);
                        let mut pin = ptr::null_mut();
                        let st = sift_f2s3_loc_pin_open_try(
                            rel,
                            store,
                            desc,
                            entry.part_id as u32,
                            &mut pin,
                            &mut ceb,
                        );
                        if st != SiftStatus::Ok {
                            err_res = Err(err_from_buf(st, &ceb));
                            return true;
                        }
                        let (mut ng, mut gdir, mut tmin, mut tmax) =
                            (0u32, ptr::null(), 0u64, 0u64);
                        let (mut nrows, mut eflags, mut part_p) = (0u64, 0u8, ptr::null());
                        sift_f2s3_loc_pin_meta(SiftF2s3LocPinMetaArgs {
                            pin,
                            ng_out: &mut ng,
                            gdir_out: &mut gdir,
                            tid_min_out: &mut tmin,
                            tid_max_out: &mut tmax,
                            nrows_out: &mut nrows,
                            ext_flags_out: &mut eflags,
                            part_out: &mut part_p,
                        });
                        let in_part = tmax >= tid && tmin <= tid;
                        let indexed = ng > GRAN_INDEX_MIN_GRANULES;
                        let found = if in_part && indexed {
                            match part_granules(rel, pin, tid, tid, ptr::null()) {
                                Ok(gids) => {
                                    if !gids.is_empty() {
                                        key = pack_order_key(slot.partition, slot.part, gids[0]);
                                        true
                                    } else {
                                        false
                                    }
                                }
                                Err(e) => {
                                    err_res = Err(e);
                                    true
                                }
                            }
                        } else if in_part {
                            key = pack_order_key(slot.partition, slot.part, 0);
                            true
                        } else {
                            false
                        };
                        sift_f2s3_loc_pin_release(pin);
                        found
                    });
                    err_res?;
                    Ok(key)
                })();
                pg_mcxt_delete(pins);
                *out = ores?;
                Ok(())
            })
        })
    }
}
pub(super) struct SiftF2s3LocIndexedProbeRsArgs<'a0, 'a1> {
    pub(super) rel: *mut HostRel,
    pub(super) store: *mut sift_pg_table::types::CSiftF2Store,
    pub(super) v: *const CSiftPlanSnapshot,
    pub(super) ix: &'a0 mut TidIndex,
    pub(super) tid: u64,
    pub(super) load_fn: *const c_void,
    pub(super) visitor: GranuleVisitor<'a1>,
    pub(super) packed_fn: *const c_void,
    pub(super) packed_arg: *mut c_void,
    pub(super) stable: bool,
    pub(super) try_slabs: bool,
    pub(super) loc: *mut CSiftF2Loc,
    pub(super) found_out: &'a1 mut bool,
}
pub(super) unsafe fn sift_f2s3_loc_indexed_probe_rs(
    SiftF2s3LocIndexedProbeRsArgs {
        rel,
        store,
        v,
        ix,
        tid,
        load_fn,
        visitor,
        packed_fn,
        packed_arg,
        stable,
        try_slabs,
        loc,
        found_out,
    }: SiftF2s3LocIndexedProbeRsArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (view, mut found) = (&*v, false);
        if !stable || ix.matches(view) {
            let mut err_res = Ok(());
            let mut hint = None;
            let mut hit_slot = None;
            if ix.slots.len() + ix.loose.len() > 1
                && let Some((hpi, hpj)) = ix.last_slot
            {
                let (pi, pj) = (hpi as usize, hpj as usize);
                if pi < usize::try_from(view.npartitions).unwrap_or(0) {
                    let pl = &*view.partlists.add(pi);
                    if pj < usize::try_from(pl.nparts).unwrap_or(0) {
                        let desc = &*pl.parts.add(pj);
                        if desc.tid_max == 0 || (desc.tid_min <= tid && desc.tid_max >= tid) {
                            hint = Some((hpi, hpj));
                            let entry = &*view.partitions.add(pi);
                            let tail = sift_f2s3_loc_tail_at(v, hpi);
                            found = visit_desc(VisitDescArgs {
                                rel,
                                store,
                                entry,
                                desc,
                                tail,
                                lo: tid,
                                hi: tid,
                                one_block: true,
                                load_fn,
                                visitor,
                                range: ptr::null(),
                                packed_fn,
                                packed_arg,
                            })?;
                        }
                    }
                }
            }
            if !found {
                found = ix.visit(tid, tid, |slot| {
                    if hint == Some((slot.partition, slot.part)) {
                        return false;
                    }
                    let (pi, pj) = (slot.partition as usize, slot.part as usize);
                    let entry = &*view.partitions.add(pi);
                    let desc = &*(*view.partlists.add(pi)).parts.add(pj);
                    let tail = sift_f2s3_loc_tail_at(v, slot.partition);
                    match visit_desc(VisitDescArgs {
                        rel,
                        store,
                        entry,
                        desc,
                        tail,
                        lo: tid,
                        hi: tid,
                        one_block: true,
                        load_fn,
                        visitor,
                        range: ptr::null(),
                        packed_fn,
                        packed_arg,
                    }) {
                        Ok(true) => {
                            hit_slot = Some((slot.partition, slot.part));
                            true
                        }
                        Ok(false) => false,
                        Err(e) => {
                            err_res = Err(e);
                            true
                        }
                    }
                });
                err_res?;
                if let Some(s) = hit_slot {
                    ix.last_slot = Some(s);
                }
            }
        } else {
            let np = usize::try_from(view.npartitions).unwrap_or(0);
            'cand: for i in 0..np {
                let mut ceb = SiftErrBuf::default();
                let st = sift_f2_pg_check_interrupts_try(&mut ceb);
                sift_pg_base::pg::error::check_status(st, &ceb)?;
                let list = &*view.partlists.add(i);
                let entry = &*view.partitions.add(i);
                for j in 0..usize::try_from(list.nparts).unwrap_or(0) {
                    let d = &*list.parts.add(j);
                    if d.tid_max == 0 || (d.tid_min <= tid && d.tid_max >= tid) {
                        if visit_desc(VisitDescArgs {
                            rel,
                            store,
                            entry,
                            desc: d,
                            tail: ptr::null(),
                            lo: tid,
                            hi: tid,
                            one_block: true,
                            load_fn,
                            visitor,
                            range: ptr::null(),
                            packed_fn,
                            packed_arg,
                        })? {
                            found = true;
                            break 'cand;
                        }
                    }
                }
            }
        }
        if !found && try_slabs {
            let np = usize::try_from(view.npartitions).unwrap_or(0);
            let mut any = false;
            let mut ceb = SiftErrBuf::default();
            let use_cache = !stable;
            if use_cache && ix.slabs.len() != np {
                ix.slabs = vec![SlabEnv::default(); np];
            }
            'outer: for pass in 0..2 {
                if pass == 1 && (!any || !use_cache) {
                    break;
                }
                for i in 0..np {
                    let st = sift_f2_pg_check_interrupts_try(&mut ceb);
                    sift_pg_base::pg::error::check_status(st, &ceb)?;
                    let entry = &*view.partitions.add(i);
                    let has_head = if (entry.flags & SIFT_PARTENTRY_TAIL_BACKED) != 0 {
                        partentry_disk_tail_blk(entry) != INVALID_BLOCK_NUMBER
                    } else {
                        entry.l0_slab_blk != INVALID_BLOCK_NUMBER
                    };
                    if !has_head {
                        continue;
                    }
                    let mut fresh = SlabEnv::default();
                    let env = if use_cache {
                        &mut ix.slabs[i]
                    } else {
                        &mut fresh
                    };
                    let mut in_range = false;
                    let st = sift_f2s3_loc_slab_env_try(SiftF2s3LocSlabEnvTryArgs {
                        rel,
                        store,
                        snap_ver: view.manifest_version,
                        entry,
                        l0_head_inout: &mut env.l0_head,
                        appends_inout: &mut env.appends,
                        l0_known_inout: &mut env.l0_known,
                        head_inout: &mut env.head,
                        stamp_inout: &mut env.stamp,
                        tid_min_inout: &mut env.tid_min,
                        tid_max_inout: &mut env.tid_max,
                        known_inout: &mut env.known,
                        tid,
                        refresh: pass == 1,
                        in_range_out: &mut in_range,
                        err: &mut ceb,
                    });
                    sift_pg_base::pg::error::check_status(st, &ceb)?;
                    if env.l0_head == INVALID_BLOCK_NUMBER {
                        continue;
                    }
                    any = true;
                    if in_range
                        && sift_f2_slab_locate_tid(rel, store, entry, env.l0_head, tid, loc.cast())
                    {
                        found = true;
                        break 'outer;
                    }
                }
            }
        }
        *found_out = found;
        let _ = (sift_f2_manifest_meta, pg_mcxt_reset);
        Ok(())
    }
}
unsafe fn with_visit_pins(
    rel: *mut HostRel,
    f: impl FnOnce(*mut c_void, &mut SiftErrBuf) -> Result<bool, SiftError>,
) -> bool {
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            run_ffi(eb, || {
                let mut pins = ptr::null_mut();
                let mut ceb = SiftErrBuf::default();
                crate::f2::storage::common::check_eb(
                    sift_f2s3_chk_mcxt_create_try(c"sift f2 visit".as_ptr(), &mut pins, &mut ceb),
                    &ceb,
                )?;
                let res = f(pins.cast(), &mut ceb);
                pg_mcxt_delete(pins);
                *out = res?;
                Ok(())
            })
        })
    }
}
#[derive(Debug)]
pub struct SiftF2LocatePublishedIfArgs {
    pub rel: *mut HostRel,
    pub store: *mut sift_pg_table::types::CSiftF2Store,
    pub tid: u64,
    pub live_only: bool,
    pub range: *const c_void,
    pub accept: *const c_void,
    pub remap: *const c_void,
    pub arg: *mut c_void,
    pub loc: *mut CSiftF2Loc,
}
pub unsafe fn sift_f2_locate_published_if(args: SiftF2LocatePublishedIfArgs) -> bool {
    let rel = args.rel;
    unsafe {
        with_visit_pins(rel, |pins, ceb| {
            locate_published_in_pins(pins.cast(), args, ceb)
        })
    }
}
pub unsafe fn sift_f2_locate_published_if_in(
    pins: *mut sift_abi::HostMemCtx,
    args: SiftF2LocatePublishedIfArgs,
) -> bool {
    if pins.is_null() {
        return unsafe { sift_f2_locate_published_if(args) };
    }
    struct LocatePinsResetGuard(*mut sift_abi::HostMemCtx);
    impl Drop for LocatePinsResetGuard {
        fn drop(&mut self) {
            unsafe { pg_mcxt_reset(self.0) };
        }
    }
    let rel = args.rel;
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            run_ffi(eb, || {
                let _rg = LocatePinsResetGuard(pins);
                let mut ceb = SiftErrBuf::default();
                *out = locate_published_in_pins(pins, args, &mut ceb)?;
                Ok(())
            })
        })
    }
}
unsafe fn locate_published_in_pins(
    pins: *mut sift_abi::HostMemCtx,
    SiftF2LocatePublishedIfArgs {
        rel,
        store,
        tid,
        live_only,
        range,
        accept,
        remap,
        arg,
        loc,
    }: SiftF2LocatePublishedIfArgs,
    ceb: &mut SiftErrBuf,
) -> Result<bool, SiftError> {
    unsafe {
        let mut found = false;
        let st = crate::storage::root::scan::loc::loc_point_rs(
            crate::storage::root::scan::loc::LocPointRsArgs {
                pins: pins.cast(),
                rel,
                store,
                tid,
                live_only,
                published: true,
                range,
                xc: ptr::null_mut(),
                accept,
                remap,
                check: ptr::null(),
                packed: ptr::null_mut(),
                arg,
                loc,
                version: ptr::null_mut(),
                found_out: &mut found,
                err: ceb,
            },
        );
        crate::f2::storage::common::check_eb(st, ceb)?;
        Ok(found)
    }
}
#[derive(Debug)]
pub struct SiftF2LocateReadInArgs {
    pub pins: *mut sift_abi::HostMemCtx,
    pub rel: *mut HostRel,
    pub store: *mut sift_pg_table::types::CSiftF2Store,
    pub tid: u64,
    pub live: *mut c_void,
    pub remap: *const c_void,
    pub arg: *mut c_void,
    pub loc: *mut CSiftF2Loc,
}
pub unsafe fn sift_f2_locate_read_in(
    SiftF2LocateReadInArgs {
        pins,
        rel,
        store,
        tid,
        live,
        remap,
        arg,
        loc,
    }: SiftF2LocateReadInArgs,
) -> bool {
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            crate::storage::root::scan::loc::loc_point_rs(
                crate::storage::root::scan::loc::LocPointRsArgs {
                    pins: pins.cast(),
                    rel,
                    store,
                    tid,
                    live_only: true,
                    published: false,
                    range: ptr::null(),
                    xc: live,
                    accept: ptr::null(),
                    remap,
                    check: ptr::null(),
                    packed: ptr::null_mut(),
                    arg,
                    loc,
                    version: ptr::null_mut(),
                    found_out: out,
                    err: eb,
                },
            )
        })
    }
}
pub use super::locate::{LocateCheckedPackedResArgs, locate_checked_packed_res};
