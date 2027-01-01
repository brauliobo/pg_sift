use crate::f2::storage::abi::base::{CGranuleDesc, CRelFileLocator};
use crate::f2::storage::abi::structs::{CSiftF2PartPin, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::meta::key_marks::HeldKeyMarks;
use crate::f2::storage::root::cache::CSiftPlanSnapshot;
use crate::f2::storage::root::scan::locate::CSiftF2Loc;
use crate::storage::root::scan::loc::GranuleVisitor;
pub(super) use crate::storage::root::scan::pin_prims::*;
use core::ffi::{c_int, c_void};
use core::ptr::{self, NonNull};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::tid_locate::{TidHashHitC, TidIndexEntryC};
use sift_pg_table::types::CSiftF2Store;
pub(super) struct LocPinMeta {
    pub(super) ng: u32,
    pub(super) gdir: *const CGranuleDesc,
    pub(super) tid_min: u64,
    pub(super) tid_max: u64,
    pub(super) nrows: u64,
    pub(super) ext_flags: u8,
    pub(super) part: *const sift_pg_col::host::types::CSiftPart,
}
pub(super) fn sift_f2s3_slab_rel_loc(rel: &HostRel, loc_out: &mut CRelFileLocator) {
    *loc_out = sift_pg_base::pg::RelFields::locator(rel);
}
pub(super) use crate::storage::root::scan::slab::slab_hydrated_rs as sift_f2s3_slab_hydrated_try;
pub(super) use crate::storage::root::scan::slab::slab_locate_rs as sift_f2s3_slab_locate_try;
pub(super) unsafe fn sift_f2s3_slab_tail_head(snap: &CSiftPlanSnapshot, idx: c_int) -> u32 {
    unsafe {
        if snap.tails.is_null() {
            sift_abi::pg::INVALID_BLOCK_NUMBER
        } else {
            let tv = snap.tails.add(idx as usize);
            (*tv).l0_head
        }
    }
}
pub(super) use super::morsel::par_morsel_set_cdview_rs as sift_f2s3_par_morsel_set_cdview;
pub(super) use crate::storage::root::scan::morsel::par_morsel_begin_rs as sift_f2s3_par_morsel_begin_try;
pub(super) use crate::storage::root::scan::par_host::par_plan_build_rs as sift_f2s3_par_plan_build_try;
pub(super) use crate::storage::root::scan::par_host::par_plan_stream_rs as sift_f2s3_par_plan_stream_try;
pub(super) use crate::storage::root::scan::par_host::par_stream_fixed_rs as sift_f2s3_par_stream_fixed;
pub(super) use crate::storage::root::scan::par_host::par_stream_parts_rs as sift_f2s3_par_stream_parts_try;
pub(super) use crate::storage::root::scan::par_host::par_stream_ref_rs as sift_f2s3_par_stream_ref_try;
pub(super) use crate::storage::root::scan::slab::slab_flush_part_rs as sift_f2s3_slab_flush_part_try;
pub(super) unsafe fn sift_f2s3_par_morsel_set_tids_unneeded(scan: &sift_abi::HostIndexScan, tids_unneeded: bool) {
    unsafe { crate::storage::root::scan::morsel::par_morsel_set_tids_unneeded_rs(scan, tids_unneeded) };
}
pub(super) use crate::storage::root::scan::morsel::par_morsel_run_rs as sift_f2s3_par_morsel_run_try;

pub(super) unsafe fn sift_f2s3_loc_pin_meta(pin: &CSiftF2PartPin) -> LocPinMeta {
    unsafe {
        LocPinMeta {
            ng: (*pin.part).hdr().ngranules,
            gdir: pin.gdir,
            tid_min: pin.tid_min,
            tid_max: pin.tid_max,
            nrows: pin.desc.nrows,
            ext_flags: (*(&raw const pin.desc).cast::<CSiftPartDesc>()).ext_flags,
            part: pin.part,
        }
    }
}

pub(crate) use crate::f2::storage::part::tid::sift_rs_f2_tid_dir_granules;
pub(super) unsafe fn sift_f2s3_loc_filter_key_marks_try(
    rel: &HostRel,
    pin: &CSiftF2PartPin,
    range: Option<&crate::storage::part::prune::CF2KeyRange>,
    gids: &mut Vec<u32>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let metadata_out =
            sift_pg_base::guard::host_out(core::ptr::null_mut(), |output, eb| f2e_loc_rel(rel.as_ptr(), output, eb))?;
        let f = metadata_out;
        if f.is_null() {
            return Ok(());
        }
        let marks = crate::f2::storage::part::marks::sift_rs_part_key_marks(rel, pin.part, f.cast())?;
        let Some(km) = marks.and_then(HeldKeyMarks::get) else { return Ok(()) };
        let mut plan: crate::f2::storage::abi::structs::CSiftKeyPlan = sift_pg_base::zero::FromZeros::new_zeroed();
        let range_ptr = range.map_or(ptr::null(), ptr::from_ref);
        if !crate::f2::storage::part::prune::sift_f2_key_range_plan(f, range_ptr.cast(), (&raw mut plan).cast()) {
            return Ok(());
        }
        let highest = [0xffu8; 40];
        let mut kept = 0usize;
        for i in 0..gids.len() {
            let g = gids[i];
            let low = km.lo(g);
            let next = || (g + 1 < km.ngranules()).then(|| km.lo(g + 1));
            let high = km.hi(g).or_else(next).unwrap_or(&highest[..low.len()]);
            if crate::f2::storage::meta::key_plan_probe::sift_key_plan_overlaps((&raw const plan).cast(), low, high) {
                gids[kept] = g;
                kept += 1;
            }
        }
        gids.truncate(kept);
        Ok(())
    }
}
pub(super) unsafe fn sift_f2s3_loc_pin_open_try(
    rel: &HostRel,
    store: &CSiftF2Store,
    desc: &CSiftPartDesc,
    part_id: u32,
) -> Result<LocPinGuard, sift_host::SiftError> {
    let p = sift_pg_base::guard::host_out(core::ptr::null_mut(), |out, err| unsafe {
        crate::f2::storage::l0::gbuf::pin_cache::sift_r3_pin_open(
            rel.as_ptr(),
            ptr::from_ref(store).cast_mut(),
            ptr::from_ref(desc).cast(),
            part_id,
            false,
            out,
            err,
        )
    })?;
    NonNull::new(p.cast()).map(LocPinGuard).ok_or_else(|| sift_host::SiftError::invariant("pin open returned null"))
}
pub(super) struct LocPinGuard(NonNull<CSiftF2PartPin>);
impl LocPinGuard {
    pub(super) unsafe fn as_mut(&mut self) -> &mut CSiftF2PartPin {
        unsafe { self.0.as_mut() }
    }
}
impl Drop for LocPinGuard {
    fn drop(&mut self) {
        unsafe { crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_release(self.0.as_ptr().cast()) };
    }
}
pub(super) struct GranuleBuffer(NonNull<c_void>);
impl GranuleBuffer {
    pub(super) fn as_ptr(&self) -> *mut c_void {
        self.0.as_ptr()
    }
}
impl Drop for GranuleBuffer {
    fn drop(&mut self) {
        unsafe { crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_unref(self.as_ptr()) };
    }
}
pub(super) unsafe fn sift_f2s3_loc_hash_find_try(
    rel: &HostRel,
    pin: &mut CSiftF2PartPin,
    tid: u64,
) -> Result<(*mut TidHashHitC, c_int), sift_host::SiftError> {
    unsafe {
        let mut hits: *mut TidHashHitC = ptr::null_mut();
        let mut nhits: c_int = 0;
        crate::f2::storage::part::tid::sift_rs_tid_hash_find(
            rel,
            pin.part,
            pin.desc.nrows,
            tid,
            (&raw mut pin.tid_hash).cast(),
            (&raw mut hits).cast(),
            &mut nhits,
        )?;
        Ok((hits, nhits))
    }
}
pub(super) unsafe fn sift_f2s3_loc_tidx_try(
    rel: &HostRel,
    pin: &mut CSiftF2PartPin,
) -> Result<*const TidIndexEntryC, sift_host::SiftError> {
    let mut out = core::ptr::null();
    unsafe { crate::f2::storage::l0::gbuf::gbuf::sift_r3_pin_tidx(rel.as_ptr(), ptr::from_mut(pin).cast(), &mut out) }?;
    Ok(out.cast())
}
pub(super) unsafe fn sift_f2s3_loc_gcache_has_try(
    rel: &HostRel,
    store: &CSiftF2Store,
    pin: &CSiftF2PartPin,
    g: u32,
    load_fn: Option<super::GranuleLoader>,
) -> Result<bool, sift_host::SiftError> {
    let mut has = false;
    sift_pg_base::guard::call_host(|_err| {
        unsafe {
            let is_gc = matches!(load_fn, Some(super::GranuleLoader::Cache));
            has = is_gc
                && crate::host::sift_rs_f2_gcache_has(
                    rel.as_ptr(),
                    ptr::from_ref(store).cast_mut(),
                    ptr::from_ref(pin).cast_mut().cast(),
                    g,
                );
        }
        SiftStatus::Ok
    })?;
    Ok(has)
}

pub(super) unsafe fn sift_f2s3_loc_visit_gran_try(
    rel: &HostRel,
    store: &CSiftF2Store,
    pin: &mut CSiftF2PartPin,
    entry: &CSiftPartitionEntry,
    tail: Option<&sift_pg_table::types::CSiftPartTailView>,
    g: u32,
    lo: u64,
    hi: u64,
    one_block: bool,
    load_fn: Option<super::GranuleLoader>,
    visitor: GranuleVisitor<'_>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let gd = &*pin.gdir.add(g as usize);
        let Some(load_nn) = load_fn else {
            return Ok(false);
        };
        if gd.tid_max < lo || gd.tid_min > hi {
            return Ok(false);
        }
        if one_block {
            let mut tidx = core::ptr::null();
            crate::f2::storage::l0::gbuf::gbuf::sift_r3_pin_tidx(rel.as_ptr(), ptr::from_mut(pin).cast(), &mut tidx)?;
            let te = &*tidx.cast::<TidIndexEntryC>().add(g as usize);
            if (te.blk_bloom & sift_f2_part::tid_locate::tid_block_bit(lo)) == 0 {
                return Ok(false);
            }
        }
        let buffer = sift_pg_base::guard::host_out(core::ptr::null_mut(), |output, eb| {
            f2e_loc_load(
                rel.as_ptr(),
                ptr::from_ref(store).cast_mut(),
                ptr::from_mut(pin).cast(),
                g,
                match load_nn {
                    super::GranuleLoader::Cache => (crate::host::sift_f2_gcache_get as *const u8).cast_mut().cast(),
                    super::GranuleLoader::Host(f) => f,
                },
                output,
                eb,
            )
        })?;
        let gb = buffer;
        let held = NonNull::new(gb).map(GranuleBuffer);
        let mut stop = false;
        match visitor {
            GranuleVisitor::Point(arg) => {
                if let Some(gb_nn) = held.as_ref() {
                    stop = crate::storage::root::scan::loc::loc_cb_inner(gb_nn, pin, g, entry, arg)?;
                }
            }
            GranuleVisitor::Scan(callback) => {
                crate::guard::call_host(|eb| {
                    f2e_loc_visit(
                        gb,
                        crate::host::input_ptr(ptr::from_ref(entry)),
                        tail.map_or(ptr::null_mut(), |t| ptr::from_ref(t).cast_mut().cast()),
                        callback.argument,
                        callback.function.cast_mut(),
                        &mut stop,
                        eb,
                    )
                })?;
            }
        }
        Ok(stop)
    }
}

pub(super) unsafe fn sift_f2s3_loc_ordinal_try(
    rel: &HostRel,
    store: &CSiftF2Store,
    entry: &CSiftPartitionEntry,
    desc: &CSiftPartDesc,
    granule: u32,
    row: u16,
    loc: &mut CSiftF2Loc,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let pin_raw = sift_pg_base::guard::host_out(core::ptr::null_mut(), |output, eb| {
            crate::f2::storage::l0::gbuf::pin_cache::sift_r3_pin_open(
                rel.as_ptr(),
                ptr::from_ref(store).cast_mut(),
                ptr::from_ref(desc).cast(),
                entry.part_id as u32,
                false,
                output,
                eb,
            )
        })?;
        struct PinRel(*mut c_void);
        impl Drop for PinRel {
            fn drop(&mut self) {
                unsafe { crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_release(self.0.cast()) };
            }
        }
        let pg = PinRel(pin_raw);
        let pin = pg.0.cast::<CSiftF2PartPin>();
        if granule >= (*(*pin).part).hdr().ngranules || row >= (*(*pin).gdir.add(granule as usize)).nrows {
            return Err(sift_host::SiftError::corrupt_data("sift: a column delta names a row outside its granule"));
        }
        let mut gb = core::ptr::null_mut();
        crate::host::sift_rs_f2_gcache_get(rel.as_ptr(), ptr::from_ref(store).cast_mut(), pg.0, granule, &mut gb)?;
        loc.gb = gb;
        let dg = sift_pg_base::guard::result_out(core::ptr::null(), |out| {
            crate::f2::storage::l0::gbuf::dv::sift_r3_pin_dv_granule(rel.as_ptr(), pg.0, granule, out)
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
                *loc = sift_pg_base::zero::FromZeros::new_zeroed();
            }
        }
        drop(pg);
        loc.entry = *entry;
        loc.row = row;
        Ok(!loc.gb.is_null())
    }
}

pub(super) use crate::storage::root::scan::loc::loc_point_rs as sift_f2s3_loc_point_try;
pub(super) use crate::storage::root::scan::loc::loc_slab_check_rs as sift_f2s3_loc_slab_env_try;
pub(super) fn sift_f2s3_loc_stage_flush_if_try(rel: &HostRel, tid: u64) -> Result<bool, sift_host::SiftError> {
    unsafe {
        use crate::f2::storage::l0::ops::stage::stage_exports::{sift_r3_stage_flush, sift_r3_stage_holds_in};
        let mut holds = false;
        sift_r3_stage_holds_in(rel.as_ptr(), tid, tid, &mut holds)?;
        if holds {
            sift_r3_stage_flush(rel.as_ptr())?;
        }
        Ok(holds)
    }
}
pub(super) unsafe fn sift_f2s3_loc_tail_at(
    v: &CSiftPlanSnapshot,
    part_idx: c_int,
) -> Option<&sift_pg_table::types::CSiftPartTailView> {
    unsafe { (!v.tails.is_null()).then(|| &*v.tails.add(part_idx as usize)) }
}
sift_pg_base::pg_extern! {
    pub(super) fn sift_f2s3_slab_visit_keep();
    pub(super) fn sift_f2s3_par_visit_window();
    pub(super) fn sift_f2s3_loc_register_cache();
    pub(super) fn sift_f2s3_loc_rel_meta(rel: *mut HostRel, relid: *mut u32, relhash: *mut u32, is_index: *mut bool);
    pub(super) fn sift_f2s3_loc_tid_limit() -> usize;
    pub(super) fn sift_f2s3_loc_pin_uncache_if_over(pin: *mut CSiftF2PartPin);
    pub(super) fn sift_f2s3_loc_gbuf_load_fn() -> *const c_void;
    pub(super) fn sift_f2s3_loc_visit_build();
    pub(super) fn sift_f2s3_loc_stress() -> bool;
}
sift_pg_base::pg_status! {
    pub(super) fn sift_f2s3_slab_gate_reread_try();
    pub(super) fn sift_f2s3_loc_packed_call_try(packed_fn: *const c_void, pin: *mut CSiftF2PartPin, entry: *const CSiftPartitionEntry, hits: *const TidHashHitC, nhits: c_int, arg: *mut c_void, taken_out: *mut bool);
    fn f2e_loc_visit(buffer: *mut c_void, entry: *mut c_void, tail: *mut c_void, arg: *mut c_void, visit: *mut c_void, stop: *mut bool);
    fn f2e_loc_load(rel: *mut HostRel, store: *mut sift_pg_table::types::CSiftF2Store, pin: *mut c_void, granule: u32, loader: *mut c_void, buffer: *mut *mut c_void);
    fn f2e_loc_rel(rel: *mut HostRel, metadata: *mut *mut c_void);
}
