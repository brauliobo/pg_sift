use super::locate::*;
use super::slab_view::sift_f2_slab_locate_tid;
use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::abi::structs::{CSiftF2PartPin, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::{corrupt_data_err, pg_mcxt_delete, pg_mcxt_reset, pg_rs_call_out};
use crate::f2::storage::part::base::api::sift_part_section;
use crate::f2::storage::root::cache::{CSiftPlanSnapshot, sift_f2_manifest_meta, sift_plan_cache_get};
use crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try;
use crate::f2::storage::root::tail::prims::{
    SIFT_PARTENTRY_TAIL_BACKED, partentry_disk_tail_blk, sift_f2s3_chk_mcxt_create_try,
    sift_f2s3_tail_mcxt_alloc_in_try,
};
use crate::guard::{opt_slice, run_ffi};
use crate::storage::root::scan::loc::GranuleVisitor;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_ROW_PACK;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::tid_locate::{
    GranSlotC, GranuleDescC, build_gran_interval_from_gdir, pack_order_key, point_granule, query_gran_interval,
    validate_dedup_hash_hits_gdir,
};
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_table::types::CSiftF2Store;
unsafe fn try_tid_dir_grans(
    rel: &HostRel,
    pin: &mut CSiftF2PartPin,
    tid: u64,
    build: bool,
) -> Result<Option<Vec<u32>>, SiftError> {
    unsafe {
        let mut gptr = ptr::null_mut();
        let mut ng: c_int = 0;
        let mut ok = false;
        sift_rs_f2_tid_dir_granules(rel, ptr::from_mut(pin), tid, build, &mut gptr, &mut ng, &mut ok)?;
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
unsafe fn gran_index(pin: &mut CSiftF2PartPin) -> Result<*const CGranIntervalIdx, SiftError> {
    unsafe {
        let cur = pin.gidx;
        if !cur.is_null() {
            return Ok(cur.cast());
        }
        let pm = sift_f2s3_loc_pin_meta(pin);
        let (ng, gdir) = (pm.ng, pm.gdir);
        let cx = pin.cx.cast::<u8>();
        let leaves = ng.max(1).next_power_of_two();
        let (mut ix_p, mut sl_p, mut mx_p) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        for (dst, sz, zero) in [
            (&mut ix_p, size_of::<CGranIntervalIdx>(), false),
            (&mut sl_p, (ng.max(1) as usize) * size_of::<GranSlotC>(), false),
            (&mut mx_p, (leaves as usize) * 2 * size_of::<u64>(), true),
        ] {
            sift_f2s3_tail_mcxt_alloc_in_try(cx.cast(), sz, zero, dst)?;
        }
        let gd = {
            let ptr: *const GranuleDescC = gdir.cast();
            opt_slice(ptr, ng as usize)
        };
        let slots = {
            let ptr: *mut GranSlotC = sl_p.cast();
            sift_pg_base::guard::opt_slice_mut(ptr, ng as usize)
        };
        let tree = {
            let ptr: *mut u64 = mx_p.cast();
            sift_pg_base::guard::opt_slice_mut(ptr, (leaves as usize) * 2)
        };
        build_gran_interval_from_gdir(gd, slots, tree, leaves);
        let ix = ix_p.cast::<CGranIntervalIdx>();
        {
            *ix = CGranIntervalIdx { n: ng as c_int, slots: sl_p.cast(), leaves, max: mx_p.cast() };
            pin.gidx = ix.cast();
            sift_f2s3_loc_pin_uncache_if_over(ptr::from_mut(pin));
        }
        Ok(ix)
    }
}
unsafe fn part_granules(
    rel: &HostRel,
    pin: &mut CSiftF2PartPin,
    lo: u64,
    hi: u64,
    range: Option<&crate::storage::part::prune::CF2KeyRange>,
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
        let n = query_gran_interval(sl, tree, ix.leaves, lo, hi, &mut out);
        out.truncate(n);
        if range.is_some() && out.len() > GRAN_DIR_CANDIDATES {
            sift_f2s3_loc_filter_key_marks_try(rel, pin, range, &mut out)?;
        }
        if lo == hi && out.len() > GRAN_DIR_CANDIDATES {
            if let Some(v) = try_tid_dir_grans(rel, pin, lo, true)? {
                return Ok(v);
            }
        }
        Ok(out)
    }
}

unsafe fn visit_desc(
    rel: &HostRel,
    store: &CSiftF2Store,
    entry: &CSiftPartitionEntry,
    desc: &CSiftPartDesc,
    tail: Option<&sift_pg_table::types::CSiftPartTailView>,
    lo: u64,
    hi: u64,
    one_block: bool,
    load_fn: Option<super::GranuleLoader>,
    visitor: GranuleVisitor<'_>,
    range: Option<&crate::storage::part::prune::CF2KeyRange>,
    packed_hit: super::HostCallback,
) -> Result<bool, SiftError> {
    unsafe {
        #[cfg(feature = "testing")]
        if let GranuleVisitor::Point(a) = visitor {
            a.parts.set(a.parts.get() + 1);
        }
        let packed = !packed_hit.function.is_null() && (desc.ext_flags & SIFT_PART_EXT_ROW_PACK) != 0;
        if load_fn.is_none() && !packed {
            return Ok(false);
        }
        let mut eb = SiftErrBuf::default();
        let mut guard = sift_f2s3_loc_pin_open_try(rel, store, desc, entry.part_id as u32)?;
        let pin = guard.as_mut();
        let pm = sift_f2s3_loc_pin_meta(pin);
        let (ng, gdir, tmin, tmax, _nrows, eflags, part_p) =
            (pm.ng, pm.gdir, pm.tid_min, pm.tid_max, pm.nrows, pm.ext_flags, pm.part);
        let in_part = tmax >= lo && tmin <= hi;
        let point = lo == hi;
        let hashed = point && !sift_part_section(part_p, SEC_TID_HASH).is_null();
        let candidate = if in_part && point && !packed && ng <= GRAN_INDEX_MIN_GRANULES {
            let tidx = sift_f2s3_loc_tidx_try(rel, pin)?;
            point_granule(opt_slice(tidx, ng as usize), lo)
        } else {
            -2
        };
        let possible = in_part && candidate != -1;
        let mut stop = false;
        let cached_hit = if candidate >= 0 && hashed {
            sift_f2s3_loc_gcache_has_try(rel, store, pin, candidate as u32, load_fn)?
        } else {
            false
        };
        if candidate >= 0 && (!hashed || cached_hit) {
            stop = sift_f2s3_loc_visit_gran_try(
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
                visitor,
            )?;
            return Ok(stop);
        }
        if possible && (hashed || (load_fn.is_some() && ng > GRAN_INDEX_MIN_GRANULES)) {
            let gids = if hashed {
                let (hits_ptr, nhits) = sift_f2s3_loc_hash_find_try(rel, pin, lo)?;
                let nh = usize::try_from(nhits).unwrap_or(0);
                let hits = opt_slice(hits_ptr, nh);
                let gd = {
                    let ptr: *const GranuleDescC = gdir.cast();
                    opt_slice(ptr, ng as usize)
                };
                let mut out = vec![0u32; nh];
                let ok_n = validate_dedup_hash_hits_gdir(hits, gd, &mut out);
                let mut packed_taken = false;
                let pk_st = if ok_n.is_ok() && !packed_hit.function.is_null() && (eflags & SIFT_PART_EXT_ROW_PACK) != 0
                {
                    sift_f2s3_loc_packed_call_try(
                        packed_hit.function,
                        ptr::from_mut(pin),
                        entry,
                        hits_ptr,
                        nhits,
                        packed_hit.argument,
                        &mut packed_taken,
                        &mut eb,
                    )
                } else {
                    SiftStatus::Ok
                };
                if !hits_ptr.is_null() {
                    pg_free(hits_ptr);
                }
                let n_dedup =
                    ok_n.map_err(|_| corrupt_data_err("sift: an address hash entry names a row outside its granule"))?;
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
                stop =
                    sift_f2s3_loc_visit_gran_try(rel, store, pin, entry, tail, g, lo, hi, one_block, load_fn, visitor)?;
                if stop {
                    break;
                }
            }
        } else if possible {
            for g in 0..ng {
                stop =
                    sift_f2s3_loc_visit_gran_try(rel, store, pin, entry, tail, g, lo, hi, one_block, load_fn, visitor)?;
                if stop {
                    break;
                }
            }
        }
        Ok(stop)
    }
}
/* ---- Direct C-ABI entrypoints ---- */
pub unsafe fn tid_scan_open_res(
    rel: &HostRel,
    store: *mut CSiftF2Store,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut TidScan<'_>, SiftError> {
    unsafe {
        let view = super::slab_view::view_matching_res(rel, store, ptr::null(), ptr::null_mut(), cx)?;
        let (index, owned_index) = if (*view).slabs_in_memory {
            acquire_tid_index(rel, &*view, McxtRef::from_raw(cx))?
        } else {
            (ptr::null_mut(), None)
        };
        let (raw, _slot) = sift_pg_base::pg::mcxt::pg_own_box(
            cx,
            TidScan { rel, store: store.cast(), view, index, _owned_index: owned_index },
        )?;
        Ok(raw)
    }
}
pub unsafe fn sift_f2_tid_scan_view(scan: *const sift_abi::handles::SiftAggScan) -> *const c_void {
    unsafe { (*scan.cast::<TidScan<'_>>()).view.cast() }
}
pub unsafe fn tid_scan_visit_res(
    sc: &TidScan<'_>,
    lo: u64,
    hi: u64,
    load: *const c_void,
    cb: *const c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let mut pins = ptr::null_mut();
        sift_pg_base::host_result!(sift_f2s3_chk_mcxt_create_try(c"sift f2 visit".as_ptr(), &mut pins))?;
        let vres = (|| -> Result<(), SiftError> {
            let (ix_ptr, _owned) = if !sc.index.is_null() {
                (sc.index, None)
            } else {
                acquire_tid_index(sc.rel, &*sc.view, McxtRef::from_raw(pins))?
            };
            let (ix, view, one_block) = (&*ix_ptr, &*sc.view, (lo >> 16) == (hi >> 16));
            let mut err_res = Ok(());
            let loader = if load.is_null() {
                None
            } else if load == (crate::host::sift_f2_gcache_get as *const u8).cast() {
                Some(super::GranuleLoader::Cache)
            } else {
                Some(super::GranuleLoader::Host(load.cast_mut()))
            };
            let _ = ix.visit(lo, hi, |slot| {
                let (pi, pj) = (slot.partition as usize, slot.part as usize);
                let desc = match view.part_at(sc.rel, pi, pj) {
                    Ok(Some(d)) => d,
                    Ok(None) => return false,
                    Err(e) => {
                        err_res = Err(e);
                        return true;
                    }
                };
                let (entry, tail) = (&*view.partitions.add(pi), sift_f2s3_loc_tail_at(view, slot.partition));
                match visit_desc(
                    sc.rel,
                    &*sc.store.cast(),
                    entry,
                    &desc,
                    tail,
                    lo,
                    hi,
                    one_block,
                    loader,
                    GranuleVisitor::Scan(super::HostCallback::from_raw(cb, arg)),
                    None,
                    super::HostCallback::default(),
                ) {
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
    rel: &HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    lo: u64,
    hi: u64,
    cb: *const c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let mut cx = ptr::null_mut();
        sift_pg_base::host_result!(sift_f2s3_chk_mcxt_create_try(c"sift f2 tid scan".as_ptr(), &mut cx))?;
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
    rel: &HostRel,
    store: *mut CSiftF2Store,
    entry: *const CSiftPartitionEntry,
    desc: *const CSiftPartDesc,
    granule: u32,
    row: u16,
    loc: *mut CSiftF2Loc,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), false, |out| {
            *out = sift_f2s3_loc_ordinal_try(rel, &*store, &*entry, &*desc, granule, row, &mut *loc)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_f2_locate_order(rel: &HostRel, store: *mut CSiftF2Store, tid: u64) -> u64 {
    unsafe {
        pg_rs_call_out(rel.as_ptr(), u64::MAX, |out, eb| {
            run_ffi(eb, || {
                let mut pins = ptr::null_mut();
                sift_pg_base::host_result!(sift_f2s3_chk_mcxt_create_try(c"sift f2 visit".as_ptr(), &mut pins))?;
                let v = sift_plan_cache_get(rel.as_ptr(), pins);
                let ores = (|| -> Result<u64, SiftError> {
                    let (ix_ptr, _owned) = acquire_tid_index(rel, &*v, McxtRef::from_raw(pins))?;
                    let (ix, view) = (&*ix_ptr, &*v);
                    let mut key = u64::MAX;
                    let mut err_res = Ok(());
                    let _ = ix.visit(tid, tid, |slot| {
                        let (pi, pj) = (slot.partition as usize, slot.part as usize);
                        let entry = &*view.partitions.add(pi);
                        let desc = match view.part_at(rel, pi, pj) {
                            Ok(Some(d)) => d,
                            Ok(None) => return false,
                            Err(e) => {
                                err_res = Err(e);
                                return true;
                            }
                        };
                        let mut guard = match sift_f2s3_loc_pin_open_try(rel, &*store, &desc, entry.part_id as u32) {
                            Ok(p) => p,
                            Err(e) => {
                                err_res = Err(e);
                                return true;
                            }
                        };
                        let pin = guard.as_mut();
                        let pm = sift_f2s3_loc_pin_meta(pin);
                        let in_part = pm.tid_max >= tid && pm.tid_min <= tid;
                        let indexed = pm.ng > GRAN_INDEX_MIN_GRANULES;
                        if in_part && indexed {
                            match part_granules(rel, pin, tid, tid, None) {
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
                        }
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

pub(super) unsafe fn sift_f2s3_loc_indexed_probe_rs(
    rel: &HostRel,
    store: &CSiftF2Store,
    view: &CSiftPlanSnapshot,
    ix: &mut TidIndex,
    tid: u64,
    load_fn: Option<super::GranuleLoader>,
    visitor: GranuleVisitor<'_>,
    packed_hit: super::HostCallback,
    stable: bool,
    try_slabs: bool,
    loc: &mut CSiftF2Loc,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut found = false;
        if !stable || ix.matches(view) {
            let mut err_res = Ok(());
            let mut hint = None;
            let mut hit_slot = None;
            if ix.slots.len() + ix.loose.len() > 1
                && let Some((hpi, hpj)) = ix.last_slot
            {
                let (pi, pj) = (hpi as usize, hpj as usize);
                if let Some(desc) = view.part_at(rel, pi, pj)?
                    && (desc.tid_max == 0 || (desc.tid_min <= tid && desc.tid_max >= tid))
                {
                    hint = Some((hpi, hpj));
                    let entry = &*view.partitions.add(pi);
                    let tail = sift_f2s3_loc_tail_at(view, hpi);
                    found =
                        visit_desc(rel, store, entry, &desc, tail, tid, tid, true, load_fn, visitor, None, packed_hit)?;
                }
            }
            if !found {
                found = ix.visit(tid, tid, |slot| {
                    if hint == Some((slot.partition, slot.part)) {
                        return false;
                    }
                    let (pi, pj) = (slot.partition as usize, slot.part as usize);
                    let entry = &*view.partitions.add(pi);
                    let desc = match view.part_at(rel, pi, pj) {
                        Ok(Some(d)) => d,
                        Ok(None) => return false,
                        Err(e) => {
                            err_res = Err(e);
                            return true;
                        }
                    };
                    let tail = sift_f2s3_loc_tail_at(view, slot.partition);
                    match visit_desc(rel, store, entry, &desc, tail, tid, tid, true, load_fn, visitor, None, packed_hit)
                    {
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
            let np = view.npartitions();
            'cand: for i in 0..np {
                sift_pg_base::pg::check_interrupts()?;
                let entry = &*view.partitions.add(i);
                let hit = view.try_visit_parts(rel, i, |d| {
                    if d.tid_max == 0 || (d.tid_min <= tid && d.tid_max >= tid) {
                        if visit_desc(rel, store, entry, d, None, tid, tid, true, load_fn, visitor, None, packed_hit)? {
                            return Ok(core::ops::ControlFlow::Break(()));
                        }
                    }
                    Ok(core::ops::ControlFlow::Continue(()))
                })?;
                if hit.is_break() {
                    found = true;
                    break 'cand;
                }
            }
        }
        if !found && try_slabs {
            let np = usize::try_from(view.npartitions).unwrap_or(0);
            let mut any = false;
            let use_cache = !stable;
            if use_cache && ix.slabs.len() != np {
                ix.slabs = vec![SlabEnv::default(); np];
            }
            'outer: for pass in 0..2 {
                if pass == 1 && (!any || !use_cache) {
                    break;
                }
                for i in 0..np {
                    sift_pg_base::host_result!(sift_f2_pg_check_interrupts_try())?;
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
                    let env = if use_cache { &mut ix.slabs[i] } else { &mut fresh };
                    let in_range = sift_f2s3_loc_slab_env_try(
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
                    )?;
                    if env.l0_head == INVALID_BLOCK_NUMBER {
                        continue;
                    }
                    any = true;
                    if in_range && sift_f2_slab_locate_tid(rel, store, entry, env.l0_head, tid, loc) {
                        found = true;
                        break 'outer;
                    }
                }
            }
        }
        let _ = (sift_f2_manifest_meta, pg_mcxt_reset);
        Ok(found)
    }
}
#[derive(Debug)]
pub struct SiftF2LocatePublishedIfArgs<'a> {
    pub rel: &'a HostRel,
    pub store: *mut sift_pg_table::types::CSiftF2Store,
    pub tid: u64,
    pub live_only: bool,
    pub range: *const c_void,
    pub accept: *const c_void,
    pub remap: *const c_void,
    pub arg: *mut c_void,
    pub loc: *mut CSiftF2Loc,
}
pub unsafe fn sift_f2_locate_published_if(args: SiftF2LocatePublishedIfArgs<'_>) -> bool {
    unsafe {
        pg_rs_call_out(args.rel.as_ptr(), false, |out, eb| {
            run_ffi(eb, || {
                let mut pins = ptr::null_mut();
                sift_pg_base::host_result!(sift_f2s3_chk_mcxt_create_try(c"sift f2 visit".as_ptr(), &mut pins))?;
                let res = locate_published_in_pins(McxtRef::from_raw(pins), args);
                pg_mcxt_delete(pins);
                *out = res?;
                Ok(())
            })
        })
    }
}
pub unsafe fn sift_f2_locate_published_if_in(
    pins: *mut sift_abi::HostMemCtx,
    args: SiftF2LocatePublishedIfArgs<'_>,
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
        pg_rs_call_out(rel.as_ptr(), false, |out, eb| {
            run_ffi(eb, || {
                let _rg = LocatePinsResetGuard(pins);
                *out = locate_published_in_pins(McxtRef::from_raw(pins), args)?;
                Ok(())
            })
        })
    }
}
unsafe fn locate_published_in_pins(
    pins: McxtRef<'_>,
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
    }: SiftF2LocatePublishedIfArgs<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        crate::storage::root::scan::loc::loc_point_rs(
            pins,
            rel,
            &*store,
            tid,
            live_only,
            true,
            range.cast::<crate::storage::part::prune::CF2KeyRange>().as_ref(),
            super::PointCallbacks { accept, remap, argument: arg, ..Default::default() },
            &mut *loc,
            None,
        )
    }
}

pub unsafe fn sift_f2_locate_read_in(
    pins: *mut sift_abi::HostMemCtx,
    rel: &HostRel,
    store: *mut CSiftF2Store,
    tid: u64,
    live: *mut c_void,
    remap: *const c_void,
    arg: *mut c_void,
    loc: *mut CSiftF2Loc,
) -> bool {
    unsafe {
        pg_rs_call_out(rel.as_ptr(), false, |out, eb| {
            crate::guard::run_ffi(eb, || {
                *out = crate::storage::root::scan::loc::loc_point_rs(
                    McxtRef::from_raw(pins),
                    rel,
                    &*store,
                    tid,
                    true,
                    false,
                    None,
                    super::PointCallbacks { live, remap, argument: arg, ..Default::default() },
                    &mut *loc,
                    None,
                )?;
                Ok(())
            })
        })
    }
}
pub use super::locate::{LocateCheckedPackedResArgs, locate_checked_packed_res};
