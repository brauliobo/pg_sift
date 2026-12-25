//! Format 2 granule interval lookup, TID scan, and point-locate execution.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::format::SIFT_PART_EXT_ROW_PACK;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_part::tid_locate::{
    GranSlotC, GranuleDescC, build_gran_interval_from_gdir, pack_order_key, point_granule,
    query_gran_interval, validate_dedup_hash_hits_gdir,
};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::{CGranuleDesc, pg_free};
use crate::f2d_storage_ffi::abi_structs::{CSiftF2PartPin, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2d_storage_ffi::f2_cache_ffi::{
    CSiftPlanSnapshot, sift_f2_manifest_meta, sift_plan_cache_get,
};
use crate::f2d_storage_ffi::f2_tail_ffi::prims::{
    SIFT_PARTENTRY_TAIL_BACKED, partentry_disk_tail_blk, sift_f2s3_chk_mcxt_create_try,
    sift_f2s3_tail_mcxt_alloc_in_try,
};
use crate::f2d_storage_ffi::pg_prims::sift_f2_pg_check_interrupts_try;
use crate::f2d_storage_ffi::{corrupt_data_err, err_from_buf};
use crate::guard::{opt_slice, run_ffi};
use crate::r3_aex_ffi::sift_host_mcxt_register_cb;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_mcxt_reset, pg_rs_call, pg_rs_call_out};

use super::locate::*;
use super::slab_view::{sift_f2_slab_locate_tid, sift_f2_view};

struct PinMeta {
    ng: u32,
    gdir: *const CGranuleDesc,
    tid_min: u64,
    tid_max: u64,
    nrows: u64,
    ext_flags: u8,
    part: *const c_void,
}

unsafe fn read_pin_meta(pin: *const CSiftF2PartPin) -> PinMeta {
    let mut m: PinMeta = unsafe { core::mem::zeroed() };
    unsafe {
        sift_f2s3_loc_pin_meta(
            pin,
            &mut m.ng,
            &mut m.gdir,
            &mut m.tid_min,
            &mut m.tid_max,
            &mut m.nrows,
            &mut m.ext_flags,
            &mut m.part,
        );
    }
    m
}

unsafe fn try_tid_dir_grans(
    rel: *mut c_void,
    pin: *mut CSiftF2PartPin,
    tid: u64,
    build: bool,
) -> Result<Option<Vec<u32>>, SiftError> {
    let mut gptr = ptr::null_mut();
    let mut ng: c_int = 0;
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    crate::f2d_storage_ffi::check_eb(
        unsafe {
            sift_f2s3_loc_tid_dir_grans_try(
                rel, pin, tid, build, &mut gptr, &mut ng, &mut ok, &mut eb,
            )
        },
        &eb,
    )?;
    if !ok {
        return Ok(None);
    }
    let v = unsafe { opt_slice(gptr, usize::try_from(ng).unwrap_or(0)) }.to_vec();
    if !gptr.is_null() {
        unsafe { pg_free(gptr.cast()) };
    }
    Ok(Some(v))
}

unsafe fn gran_index(pin: *mut CSiftF2PartPin) -> Result<*const CGranIntervalIdx, SiftError> {
    let cur = unsafe { sift_f2s3_loc_pin_gidx(pin, ptr::null_mut()) };
    if !cur.is_null() {
        return Ok(cur.cast());
    }
    let pm = unsafe { read_pin_meta(pin) };
    let (ng, gdir) = (pm.ng, pm.gdir);
    let cx = unsafe { (*pin).cx.cast::<c_void>() };
    let leaves = ng.max(1).next_power_of_two();
    let mut eb = SiftErrBuf::zeroed();
    let mut ix_p = ptr::null_mut();
    let mut sl_p = ptr::null_mut();
    let mut mx_p = ptr::null_mut();
    for (dst, sz, zero) in [
        (&mut ix_p, size_of::<CGranIntervalIdx>(), false),
        (
            &mut sl_p,
            (ng.max(1) as usize) * size_of::<GranSlotC>(),
            false,
        ),
        (&mut mx_p, (leaves as usize) * 2 * size_of::<u64>(), true),
    ] {
        let st = unsafe { sift_f2s3_tail_mcxt_alloc_in_try(cx, sz, zero, dst, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    }
    let gd = unsafe { opt_slice(gdir.cast::<GranuleDescC>(), ng as usize) };
    let slots = unsafe { core::slice::from_raw_parts_mut(sl_p.cast::<GranSlotC>(), ng as usize) };
    let tree =
        unsafe { core::slice::from_raw_parts_mut(mx_p.cast::<u64>(), (leaves as usize) * 2) };
    build_gran_interval_from_gdir(gd, slots, tree, leaves);
    let ix = ix_p.cast::<CGranIntervalIdx>();
    unsafe {
        *ix = CGranIntervalIdx {
            n: ng as c_int,
            slots: sl_p.cast(),
            leaves,
            max: mx_p.cast(),
        };
        let _ = sift_f2s3_loc_pin_gidx(pin, ix.cast());
        sift_f2s3_loc_pin_uncache_if_over(pin);
    }
    Ok(ix)
}

unsafe fn part_granules(
    rel: *mut c_void,
    pin: *mut CSiftF2PartPin,
    lo: u64,
    hi: u64,
    range: *const c_void,
) -> Result<Vec<u32>, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    if lo == hi {
        if let Some(v) = unsafe { try_tid_dir_grans(rel, pin, lo, false)? } {
            return Ok(v);
        }
    }
    let ix = unsafe { &*gran_index(pin)? };
    let len = usize::try_from(ix.n).unwrap_or(0);
    let mut out = vec![0u32; len];
    let sl = unsafe { opt_slice(ix.slots, len) };
    let tree = unsafe { opt_slice(ix.max, (ix.leaves as usize) * 2) };
    let mut n = query_gran_interval(sl, tree, ix.leaves, lo, hi, &mut out);
    out.truncate(n);
    if !range.is_null() && n > GRAN_DIR_CANDIDATES {
        let mut ni = n as c_int;
        let st = unsafe {
            sift_f2s3_loc_filter_key_marks_try(rel, pin, range, out.as_mut_ptr(), &mut ni, &mut eb)
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        n = usize::try_from(ni).unwrap_or(0);
        out.truncate(n);
    }
    if lo == hi && n > GRAN_DIR_CANDIDATES {
        if let Some(v) = unsafe { try_tid_dir_grans(rel, pin, lo, true)? } {
            return Ok(v);
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
unsafe fn visit_desc(
    rel: *mut c_void,
    store: *mut c_void,
    entry: &CSiftPartitionEntry,
    desc: &CSiftPartDesc,
    tail: *const c_void,
    lo: u64,
    hi: u64,
    one_block: bool,
    load_fn: *const c_void,
    cb_fn: *const c_void,
    arg: *mut c_void,
    range: *const c_void,
    packed_fn: *const c_void,
    packed_arg: *mut c_void,
) -> Result<bool, SiftError> {
    let packed = !packed_fn.is_null() && (desc.ext_flags & SIFT_PART_EXT_ROW_PACK) != 0;
    if load_fn.is_null() && !packed {
        return Ok(false);
    }
    let mut eb = SiftErrBuf::zeroed();
    let mut pin = ptr::null_mut();
    let st = unsafe {
        sift_f2s3_loc_pin_open_try(rel, store, desc, entry.part_id as u32, &mut pin, &mut eb)
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let res = (|| -> Result<bool, SiftError> {
        let pm = unsafe { read_pin_meta(pin) };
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
        let hashed = point && unsafe { !sift_part_section(part_p, SEC_TID_HASH).is_null() };
        let candidate = if in_part && point && !packed && ng <= GRAN_INDEX_MIN_GRANULES {
            let mut tidx = ptr::null();
            let st = unsafe { sift_f2s3_loc_tidx_try(rel, pin, &mut tidx, &mut eb) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            point_granule(unsafe { opt_slice(tidx, ng as usize) }, lo)
        } else {
            -2
        };
        let possible = in_part && candidate != -1;
        let mut stop = false;
        let mut cached_hit = false;
        if candidate >= 0 && hashed {
            let st = unsafe {
                sift_f2s3_loc_gcache_has_try(
                    rel,
                    store,
                    pin,
                    candidate as u32,
                    load_fn,
                    &mut cached_hit,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
        if candidate >= 0 && (!hashed || cached_hit) {
            let st = unsafe {
                sift_f2s3_loc_visit_gran_try(
                    rel,
                    store,
                    pin,
                    entry,
                    tail,
                    candidate as u32,
                    lo,
                    hi,
                    one_block,
                    load_fn,
                    cb_fn,
                    arg,
                    &mut stop,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            return Ok(stop);
        }
        if possible && (hashed || (!load_fn.is_null() && ng > GRAN_INDEX_MIN_GRANULES)) {
            let gids = if hashed {
                let mut hits_ptr = ptr::null_mut();
                let mut nhits: c_int = 0;
                let st = unsafe {
                    sift_f2s3_loc_hash_find_try(rel, pin, lo, &mut hits_ptr, &mut nhits, &mut eb)
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                let nh = usize::try_from(nhits).unwrap_or(0);
                let hits = unsafe { opt_slice(hits_ptr, nh) };
                let gd = unsafe { opt_slice(gdir.cast::<GranuleDescC>(), ng as usize) };
                let mut out = vec![0u32; nh];
                let ok_n = validate_dedup_hash_hits_gdir(hits, gd, &mut out);
                let mut packed_taken = false;
                let pk_st = if ok_n.is_ok()
                    && !packed_fn.is_null()
                    && (eflags & SIFT_PART_EXT_ROW_PACK) != 0
                {
                    unsafe {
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
                    }
                } else {
                    SiftStatus::Ok
                };
                if !hits_ptr.is_null() {
                    unsafe { pg_free(hits_ptr.cast()) };
                }
                let n_dedup = ok_n.map_err(|_| {
                    corrupt_data_err("sift: an address hash entry names a row outside its granule")
                })?;
                if pk_st != SiftStatus::Ok {
                    return Err(err_from_buf(pk_st, &eb));
                }
                if packed_taken {
                    return Ok(true);
                }
                out.truncate(n_dedup);
                out
            } else {
                unsafe { part_granules(rel, pin, lo, hi, range)? }
            };
            for g in gids {
                let st = unsafe {
                    sift_f2s3_loc_visit_gran_try(
                        rel, store, pin, entry, tail, g, lo, hi, one_block, load_fn, cb_fn, arg,
                        &mut stop, &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                if stop {
                    break;
                }
            }
        } else if possible {
            for g in 0..ng {
                let st = unsafe {
                    sift_f2s3_loc_visit_gran_try(
                        rel, store, pin, entry, tail, g, lo, hi, one_block, load_fn, cb_fn, arg,
                        &mut stop, &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                if stop {
                    break;
                }
            }
        }
        Ok(stop)
    })();
    unsafe { sift_f2s3_loc_pin_release(pin) };
    res
}

/* ---- Direct C-ABI entrypoints ---- */

unsafe extern "C" fn tid_scan_drop_cb(arg: *mut c_void) {
    if !arg.is_null() {
        unsafe { drop(Box::from_raw(arg.cast::<TidScan>())) };
    }
}

pub(crate) unsafe fn tid_scan_open_res(
    rel: *mut c_void,
    store: *mut c_void,
    cx: *mut c_void,
) -> Result<*mut TidScan, SiftError> {
    let view = unsafe {
        super::slab_view::view_matching_res(rel, store, ptr::null(), ptr::null_mut(), cx)?
    };
    let (index, owned_index) = if unsafe { (*view).slabs_in_memory } {
        unsafe { acquire_tid_index(rel, &*view, cx)? }
    } else {
        (ptr::null_mut(), None)
    };
    let raw = Box::into_raw(Box::new(TidScan {
        rel,
        store,
        view,
        index,
        _owned_index: owned_index,
    }));
    let mut ceb = SiftErrBuf::zeroed();
    let st = unsafe {
        sift_host_mcxt_register_cb(
            cx.cast::<HostMemCtx>(),
            tid_scan_drop_cb,
            raw.cast(),
            &mut ceb,
        )
    };
    if st != SiftStatus::Ok {
        unsafe { drop(Box::from_raw(raw)) };
        return Err(err_from_buf(st, &ceb));
    }
    Ok(raw)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_tid_scan_open(
    rel: *mut c_void,
    store: *mut c_void,
    cx: *mut c_void,
) -> *mut TidScan {
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            run_ffi(eb, || {
                *out = tid_scan_open_res(rel, store, cx)?;
                Ok(())
            })
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_tid_scan_view(scan: *const c_void) -> *const c_void {
    unsafe { (*scan.cast::<TidScan>()).view.cast() }
}

pub(crate) unsafe fn tid_scan_visit_res(
    sc: &TidScan,
    lo: u64,
    hi: u64,
    load: *const c_void,
    cb: *const c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    let mut pins = ptr::null_mut();
    let mut ceb = SiftErrBuf::zeroed();
    crate::f2d_storage_ffi::check_eb(
        unsafe { sift_f2s3_chk_mcxt_create_try(c"sift f2 visit".as_ptr(), &mut pins, &mut ceb) },
        &ceb,
    )?;
    let vres = (|| -> Result<(), SiftError> {
        let (ix_ptr, _owned) = if !sc.index.is_null() {
            (sc.index, None)
        } else {
            unsafe { acquire_tid_index(sc.rel, &*sc.view, pins)? }
        };
        let (ix, view, one_block) = unsafe { (&*ix_ptr, &*sc.view, (lo >> 16) == (hi >> 16)) };
        let mut err_res = Ok(());
        let _ = ix.visit(lo, hi, |slot| {
            let (pi, pj) = (slot.partition as usize, slot.part as usize);
            let (entry, desc, tail) = unsafe {
                (
                    &*view.partitions.add(pi),
                    &*(*view.partlists.add(pi)).parts.add(pj),
                    sift_f2s3_loc_tail_at(sc.view, slot.partition),
                )
            };
            match unsafe {
                visit_desc(
                    sc.rel,
                    sc.store,
                    entry,
                    desc,
                    tail,
                    lo,
                    hi,
                    one_block,
                    load,
                    cb,
                    arg,
                    ptr::null(),
                    ptr::null(),
                    ptr::null_mut(),
                )
            } {
                Ok(stop) => stop,
                Err(e) => {
                    err_res = Err(e);
                    true
                }
            }
        });
        err_res
    })();
    unsafe { pg_mcxt_delete(pins) };
    vres
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_tid_scan_visit(
    scan: *const TidScan,
    lo: u64,
    hi: u64,
    load: *const c_void,
    cb: *const c_void,
    arg: *mut c_void,
) {
    let sc = unsafe { &*scan };
    unsafe {
        pg_rs_call(sc.rel, |eb| {
            run_ffi(eb, || tid_scan_visit_res(sc, lo, hi, load, cb, arg))
        })
    };
}

pub(crate) unsafe fn visit_granules_res(
    rel: *mut c_void,
    store: *mut c_void,
    lo: u64,
    hi: u64,
    cb: *const c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    let mut cx = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    crate::f2d_storage_ffi::check_eb(
        unsafe { sift_f2s3_chk_mcxt_create_try(c"sift f2 tid scan".as_ptr(), &mut cx, &mut eb) },
        &eb,
    )?;
    let scan_res = unsafe { tid_scan_open_res(rel, store, cx) };
    let res = match scan_res {
        Ok(scan) => {
            let load = unsafe { sift_f2s3_loc_gbuf_load_fn() };
            let r = unsafe { tid_scan_visit_res(&*scan, lo, hi, load, cb, arg) };
            r
        }
        Err(e) => Err(e),
    };
    unsafe { pg_mcxt_delete(cx) };
    res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_visit_granules(
    rel: *mut c_void,
    store: *mut c_void,
    lo: u64,
    hi: u64,
    cb: *const c_void,
    arg: *mut c_void,
) {
    unsafe {
        pg_rs_call(rel, |eb| {
            run_ffi(eb, || visit_granules_res(rel, store, lo, hi, cb, arg))
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_locate_ordinal(
    rel: *mut c_void,
    store: *mut c_void,
    entry: *const CSiftPartitionEntry,
    desc: *const CSiftPartDesc,
    granule: u32,
    row: u16,
    loc: *mut CSiftF2Loc,
) -> bool {
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            sift_f2s3_loc_ordinal_try(rel, store, entry, desc, granule, row, loc, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_locate_order(
    rel: *mut c_void,
    store: *mut c_void,
    tid: u64,
) -> u64 {
    unsafe {
        pg_rs_call_out(rel, u64::MAX, |out, eb| {
            run_ffi(eb, || {
                let mut pins = ptr::null_mut();
                let mut ceb = SiftErrBuf::zeroed();
                crate::f2d_storage_ffi::check_eb(
                    sift_f2s3_chk_mcxt_create_try(c"sift f2 visit".as_ptr(), &mut pins, &mut ceb),
                    &ceb,
                )?;
                let v = sift_plan_cache_get(rel, pins);
                let ores = (|| -> Result<u64, SiftError> {
                    let (ix_ptr, _owned) = acquire_tid_index(rel, &*v, pins)?;
                    let ix = &*ix_ptr;
                    let view = &*v;
                    let mut key = u64::MAX;
                    let mut err_res = Ok(());
                    let _ = ix.visit(tid, tid, |slot| {
                        let pi = slot.partition as usize;
                        let pj = slot.part as usize;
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
                        let mut ng = 0u32;
                        let mut gdir = ptr::null();
                        let mut tmin = 0u64;
                        let mut tmax = 0u64;
                        let mut nrows = 0u64;
                        let mut eflags = 0u8;
                        let mut part_p = ptr::null();
                        sift_f2s3_loc_pin_meta(
                            pin,
                            &mut ng,
                            &mut gdir,
                            &mut tmin,
                            &mut tmax,
                            &mut nrows,
                            &mut eflags,
                            &mut part_p,
                        );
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

/// Rust-backed indexed-part & slab probe invoked by C `locate_point` retry loop.
///
/// # Safety
/// All pointers match `sift_f2_locate_*` caller contracts.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_loc_indexed_probe_rs(
    rel: *mut c_void,
    store: *mut c_void,
    v: *const CSiftPlanSnapshot,
    pins: *mut c_void,
    tid: u64,
    load_fn: *const c_void,
    cb_fn: *const c_void,
    arg: *mut c_void,
    packed_fn: *const c_void,
    packed_arg: *mut c_void,
    stable: bool,
    try_slabs: bool,
    loc: *mut CSiftF2Loc,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let view = &*v;
            let (ix_ptr, _owned) = acquire_tid_index(rel, view, pins)?;
            let ix = &mut *ix_ptr;
            let mut found = false;
            if !stable || ix.matches(view) {
                let mut err_res = Ok(());
                found = ix.visit(tid, tid, |slot| {
                    let pi = slot.partition as usize;
                    let pj = slot.part as usize;
                    let entry = &*view.partitions.add(pi);
                    let desc = &*(*view.partlists.add(pi)).parts.add(pj);
                    let tail = sift_f2s3_loc_tail_at(v, slot.partition);
                    match visit_desc(
                        rel,
                        store,
                        entry,
                        desc,
                        tail,
                        tid,
                        tid,
                        true,
                        load_fn,
                        cb_fn,
                        arg,
                        ptr::null(),
                        packed_fn,
                        packed_arg,
                    ) {
                        Ok(stop) => stop,
                        Err(e) => {
                            err_res = Err(e);
                            true
                        }
                    }
                });
                err_res?;
            } else {
                let np = usize::try_from(view.npartitions).unwrap_or(0);
                'cand: for i in 0..np {
                    let mut ceb = SiftErrBuf::zeroed();
                    let st = sift_f2_pg_check_interrupts_try(&mut ceb);
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                    let list = &*view.partlists.add(i);
                    let entry = &*view.partitions.add(i);
                    for j in 0..usize::try_from(list.nparts).unwrap_or(0) {
                        let d = &*list.parts.add(j);
                        if d.tid_max == 0 || (d.tid_min <= tid && d.tid_max >= tid) {
                            if visit_desc(
                                rel,
                                store,
                                entry,
                                d,
                                ptr::null(),
                                tid,
                                tid,
                                true,
                                load_fn,
                                cb_fn,
                                arg,
                                ptr::null(),
                                packed_fn,
                                packed_arg,
                            )? {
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
                let mut ceb = SiftErrBuf::zeroed();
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
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &ceb));
                        }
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
                        let st = sift_f2s3_loc_slab_env_try(
                            rel,
                            store,
                            view.manifest_version,
                            entry,
                            &mut env.l0_head,
                            &mut env.appends,
                            &mut env.l0_known,
                            &mut env.head,
                            &mut env.stamp,
                            &mut env.tid_min,
                            &mut env.tid_max,
                            &mut env.known,
                            tid,
                            pass == 1,
                            &mut in_range,
                            &mut ceb,
                        );
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &ceb));
                        }
                        if env.l0_head == INVALID_BLOCK_NUMBER {
                            continue;
                        }
                        any = true;
                        if in_range
                            && sift_f2_slab_locate_tid(
                                rel,
                                store,
                                entry,
                                env.l0_head,
                                tid,
                                loc.cast(),
                            )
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
        })
    }
}

unsafe fn with_visit_pins(
    rel: *mut c_void,
    f: impl FnOnce(*mut c_void, &mut SiftErrBuf) -> Result<bool, SiftError>,
) -> bool {
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            run_ffi(eb, || {
                let mut pins = ptr::null_mut();
                let mut ceb = SiftErrBuf::zeroed();
                crate::f2d_storage_ffi::check_eb(
                    sift_f2s3_chk_mcxt_create_try(c"sift f2 visit".as_ptr(), &mut pins, &mut ceb),
                    &ceb,
                )?;
                let res = f(pins, &mut ceb);
                pg_mcxt_delete(pins);
                *out = res?;
                Ok(())
            })
        })
    }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_locate_published_if(
    rel: *mut c_void,
    store: *mut c_void,
    tid: u64,
    live_only: bool,
    range: *const c_void,
    accept: *const c_void,
    remap: *const c_void,
    arg: *mut c_void,
    loc: *mut CSiftF2Loc,
) -> bool {
    unsafe {
        with_visit_pins(rel, |pins, ceb| {
            let mut found = false;
            let st = sift_f2s3_loc_point_try(
                pins,
                rel,
                store,
                tid,
                live_only,
                true,
                range,
                ptr::null_mut(),
                accept,
                remap,
                ptr::null(),
                ptr::null_mut(),
                arg,
                loc,
                ptr::null_mut(),
                &mut found,
                ceb,
            );
            crate::f2d_storage_ffi::check_eb(st, ceb)?;
            Ok(found)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_locate_published(
    rel: *mut c_void,
    store: *mut c_void,
    tid: u64,
    loc: *mut CSiftF2Loc,
) -> bool {
    let mut id = 0u32;
    let mut h = 0u32;
    let mut is_idx = false;
    unsafe { sift_f2s3_loc_rel_meta(rel, &mut id, &mut h, &mut is_idx) };
    unsafe {
        sift_f2_locate_published_if(
            rel,
            store,
            tid,
            is_idx,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
            loc,
        )
    }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_locate_read_in(
    pins: *mut c_void,
    rel: *mut c_void,
    store: *mut c_void,
    tid: u64,
    live: *mut c_void,
    remap: *const c_void,
    arg: *mut c_void,
    loc: *mut CSiftF2Loc,
) -> bool {
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            sift_f2s3_loc_point_try(
                pins,
                rel,
                store,
                tid,
                true,
                false,
                ptr::null(),
                live,
                ptr::null(),
                remap,
                ptr::null(),
                ptr::null_mut(),
                arg,
                loc,
                ptr::null_mut(),
                out,
                eb,
            )
        })
    }
}

pub(crate) use super::locate::locate_checked_packed_res;
