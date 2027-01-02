use crate::f2::manifest::mf::rt_read::{StructReadGuard, find_key_ver_inner, mf_read_meta_inner};
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_TAIL_BACKED;
use crate::f2::storage::abi::structs::{CSiftF2PartPin, CSiftPartitionEntry};
use crate::f2::storage::common::pg_mcxt_reset;
use crate::f2::storage::l0::ops::shard_dir::walk::slab_stamp;
use crate::f2::storage::l0::ops::slab::slab_addresses;
use crate::f2::storage::root::cache::CSiftPlanSnapshot;
use crate::f2::storage::root::scan::locate::{CSiftF2Loc, SlabEnv, acquire_tid_index, with_address_room};
use crate::f2::storage::root::scan::locate_ops::sift_f2s3_loc_indexed_probe_rs;
use crate::f2::storage::root::scan::prims::{
    sift_f2s3_loc_filter_key_marks_try, sift_f2s3_loc_pin_open_try, sift_f2s3_loc_visit_gran_try,
};
use crate::f2::storage::root::scan::slab::slab_reads;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[cfg(feature = "testing")]
use sift_pg_base::host_result;
use sift_pg_base::pg::McxtRef;
use sift_pg_table::types::CSiftF2Store;
sift_pg_base::pg_backend_local! {
    static LAST_LOC_PART_GEN: Cell<u64> = const { Cell::new(0) };
}

/// Whether the slab of a partition may hold the row at `tid`; `changed` asks only of a slab that has changed since the
/// last question.
///
/// # Safety
/// `store` must be that of the open relation `rel`.
pub(super) unsafe fn slab_may_hold(
    rel: &HostRel,
    store: &CSiftF2Store,
    snap_ver: u64,
    entry: &CSiftPartitionEntry,
    env: &mut SlabEnv,
    tid: u64,
    changed: bool,
) -> Result<bool, SiftError> {
    if !changed && env.addresses.as_ref().is_some_and(|known| !known.may_hold(tid)) {
        return Ok(false);
    }
    let part_id = entry.part_id as u32;
    // SAFETY: the caller promises it.
    unsafe {
        if (entry.flags & SIFT_PARTENTRY_TAIL_BACKED) == 0 {
            env.l0_head = entry.l0_slab_blk;
        } else {
            let mut in_recovery = false;
            let appends = sift_pg_base::guard::host_out(0, |output, eb| {
                f2e_loc_appends(rel.as_ptr(), part_id, &mut in_recovery, output, eb)
            })?;
            if !env.l0_known || in_recovery || env.appends != appends {
                let mut tail = crate::f2::manifest::common::CSiftPartTailView::none(true);
                let disk_entry = &*ptr::from_ref(entry).cast();
                crate::f2::manifest::mf::rt_tail::part_tail_read_captured_inner(rel, disk_entry, snap_ver, &mut tail)?;
                (env.appends, env.l0_head, env.l0_known) = (appends, tail.l0_head, true);
            }
        }
        let head = env.l0_head;
        if head == INVALID_BLOCK_NUMBER {
            return Ok(false);
        }
        if let Some(known) = env.addresses.as_ref().filter(|known| known.head == head) {
            if !changed {
                return Ok(known.may_hold(tid));
            }
            let now = slab_stamp(rel, part_id, head)?;
            if (now.lsn, now.count, now.pages) == (known.stamp.lsn, known.stamp.count, known.stamp.pages) {
                return Ok(false);
            }
        }
        env.addresses = None;
        let spec = slab_reads(store)?.spec;
        let addresses = with_address_room(|room| slab_addresses(rel, entry.part_id, head, spec, room))?;
        Ok(env.addresses.insert(addresses).may_hold(tid))
    }
}
struct LocOuterGuard<'a> {
    rel: &'a HostRel,
    pins: *mut c_void,
    loc: *mut CSiftF2Loc,
    guarded: bool,
    done: bool,
}
impl Drop for LocOuterGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            if !self.done {
                if !(*self.loc).gb.is_null() {
                    crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_unref(&*(*self.loc).gb.cast());
                }
                *self.loc = sift_pg_base::zero::FromZeros::new_zeroed();
            }
            pg_mcxt_reset(self.pins.cast());
            f2e_unguard(self.rel.as_ptr(), self.guarded);
        }
    }
}
pub(super) struct LocCbArg<'a, 'ctx> {
    #[cfg(feature = "testing")]
    pub parts: core::cell::Cell<u64>,
    #[cfg(feature = "testing")]
    granules: core::cell::Cell<u64>,
    pub rel: &'a HostRel,
    pub tid: u64,
    pub loc: *mut CSiftF2Loc,
    pub live_only: bool,
    lookup: super::PointLookup<'ctx>,
}
pub(super) enum GranuleVisitor<'a, 'ctx> {
    Point(&'a LocCbArg<'a, 'ctx>),
    Scan(&'a mut sift_pg_table::types::ScanVisitor<'a>),
}
pub(super) unsafe fn loc_cb_inner(
    gb: &super::prims::GranuleBuffer,
    pin_p: &mut CSiftF2PartPin,
    gran_id: u32,
    entry: &CSiftPartitionEntry,
    a: &LocCbArg<'_, '_>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        #[cfg(feature = "testing")]
        a.granules.set(a.granules.get() + 1);
        let mut row: c_int = -1;
        if a.live_only {
            let mut r: c_int = -1;
            loop {
                let nxt = crate::f2::storage::l0::gbuf::gbuf::sift_r3_gbuf_row_next(gb.data(), a.tid, r)?;
                if nxt < 0 {
                    break;
                }
                r = nxt;
                let mut dead = false;
                if let Some(dg) = crate::storage::l0::gbuf::dv::sift_r3_pin_dv_granule(a.rel, pin_p, gran_id)? {
                    let mut validation = match &a.lookup {
                        super::PointLookup::Validation(state) => Some(state.borrow_mut()),
                        _ => None,
                    };
                    let xc = validation.as_mut().map(|state| &mut *ptr::from_mut(state.xid_cache()).cast());
                    dead = crate::storage::l0::delvec::dv_exports::sift_dv_row_deleted(&*dg, r as u16, xc);
                }
                if !dead {
                    let ok = match &a.lookup {
                        super::PointLookup::Published(cur) => cur.accepts(&*gb.handle().as_ptr().cast(), entry, r)?,
                        _ => true,
                    };
                    if ok {
                        row = r;
                        break;
                    }
                }
            }
        } else {
            row = crate::f2::storage::l0::gbuf::gbuf::sift_r3_gbuf_row_next(gb.data(), a.tid, -1)?;
        }
        if row < 0 {
            return Ok(false);
        }
        (*a.loc).entry = *entry;
        crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_ref(gb.data());
        (*a.loc).gb = gb.handle().as_ptr().cast();
        (*a.loc).row = row as u16;
        Ok(true)
    }
}

pub(super) unsafe fn loc_point_rs(
    pins: McxtRef<'_>,
    rel: &HostRel,
    store: &CSiftF2Store,
    tid: u64,
    live_only: bool,
    published: bool,
    range: Option<&crate::storage::part::prune::CF2KeyRange>,
    mut callbacks: super::PointCallbacks<'_, '_, '_>,
    loc: &mut CSiftF2Loc,
    version: Option<&mut u64>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        *loc = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut guarded = false;
        let is_index =
            sift_pg_base::guard::host_out(false, |output, eb| f2e_loc_begin(rel.as_ptr(), &mut guarded, output, eb))?;
        let gcache_get_fn = Some(super::GranuleLoader::Cache);
        #[cfg(feature = "testing")]
        let sleeps = sift_pg_base::pg::externs::SLEEP_COUNT.get();
        #[cfg(feature = "testing")]
        let mut usage = LocateUsage::default();
        #[cfg(feature = "testing")]
        host_result!(f2e_loc_usage(rel.as_ptr(), &mut usage))?;
        #[cfg(feature = "testing")]
        let mut requests = 1;
        let loc_ptr = ptr::from_mut(loc);
        let loc_arg = LocCbArg {
            #[cfg(feature = "testing")]
            parts: Default::default(),
            #[cfg(feature = "testing")]
            granules: Default::default(),
            rel,
            tid,
            loc: loc_ptr,
            live_only,
            lookup: callbacks.lookup,
        };

        let plain = matches!(&loc_arg.lookup, super::PointLookup::Plain);
        let mut outer = LocOuterGuard { rel, pins: pins.as_ptr().cast(), loc: loc_ptr, guarded, done: false };
        let sr = StructReadGuard::begin(rel)?;
        let plan_out = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            f2e_loc_plan(rel.as_ptr(), pins.as_ptr(), false, output, eb)
        })?;
        let mut v: *const CSiftPlanSnapshot = plan_out.cast();
        let mut cv = (*v).manifest_version;
        let mut found = false;
        let mut index =
            if range.is_none() || callbacks.packed.is_some() { Some(acquire_tid_index(rel, &*v, pins)?) } else { None };
        if let Some(packed) = callbacks.packed {
            let taken = sift_f2s3_loc_indexed_probe_rs(
                rel,
                store,
                &*v,
                index.as_mut().ok_or_else(|| sift_host::SiftError::invariant("missing tuple index"))?.index_mut(),
                tid,
                None,
                &loc_arg,
                Some(packed),
                false,
                false,
                &mut *loc_ptr,
            )?;
            found = taken && packed.found();
        }
        if !found {
            for att in 0..2u32 {
                found = false;
                if att != 0 {
                    #[cfg(feature = "testing")]
                    {
                        requests += 1;
                    }
                    let plan_out = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                        f2e_loc_plan(rel.as_ptr(), pins.as_ptr(), true, output, eb)
                    })?;
                    v = plan_out.cast();
                }
                if let Some(rng) = range {
                    f2e_loc_candidates();
                    let mut end_i: c_int = 0;
                    let first_i = crate::f2::storage::part::prune::sift_f2_key_partitions(
                        sift_pg_base::guard::opt_slice((*v).partitions().as_ptr().cast(), (*v).npartitions()),
                        Some(rng),
                        &mut end_i,
                    );
                    let first = first_i.max(0) as usize;
                    let end = end_i.max(0) as usize;
                    for pi in first..end {
                        if found {
                            break;
                        }
                        sift_pg_base::pg::check_interrupts()?;
                        let entry = &(*v).partitions()[pi];
                        let parts_vec = (*v).parts_vec(rel, pi)?;
                        let parts = parts_vec.as_ptr();
                        let np = parts_vec.len();
                        let hint_gen = LAST_LOC_PART_GEN.with(Cell::get);
                        let hint_j = if np > 1 && hint_gen != 0 {
                            (0..np).find(|&j| (*parts.add(j)).part_gen == hint_gen)
                        } else {
                            None
                        };
                        let probe_part = |j: usize| -> Result<bool, sift_host::SiftError> {
                            let d = &*parts.add(j);
                            if d.tid_max != 0 && (d.tid_min > tid || d.tid_max < tid) {
                                return Ok(false);
                            }
                            if !crate::f2::storage::part::prune::sift_f2_key_range_meets(d, rng) {
                                return Ok(false);
                            }
                            #[cfg(feature = "testing")]
                            loc_arg.parts.set(loc_arg.parts.get() + 1);
                            let mut guard = sift_f2s3_loc_pin_open_try(rel, store, d, entry.part_id as u32)?;
                            let pin = guard.as_mut();
                            let ng = pin.granules().len() as u32;
                            let mut hit = false;
                            if pin.tid_max >= tid && pin.tid_min <= tid {
                                let visit_gran =
                                    |pin: &mut CSiftF2PartPin, g: u32| -> Result<bool, sift_host::SiftError> {
                                        sift_f2s3_loc_visit_gran_try(
                                            rel,
                                            store,
                                            pin,
                                            entry,
                                            None,
                                            g,
                                            tid,
                                            tid,
                                            true,
                                            gcache_get_fn,
                                            &mut GranuleVisitor::Point(&loc_arg),
                                        )
                                    };
                                if ng <= 16 {
                                    for g in 0..ng {
                                        if visit_gran(pin, g)? {
                                            hit = true;
                                            break;
                                        }
                                    }
                                } else {
                                    let mut gids = Vec::with_capacity(ng as usize);
                                    for g in 0..ng {
                                        let gd = &pin.granules()[g as usize];
                                        if gd.tid_min <= tid && gd.tid_max >= tid {
                                            gids.push(g);
                                        }
                                    }
                                    if gids.len() > 4 && is_index {
                                        sift_f2s3_loc_filter_key_marks_try(rel, pin, Some(rng), &mut gids)?;
                                    }
                                    for &g in &gids {
                                        if visit_gran(pin, g)? {
                                            hit = true;
                                            break;
                                        }
                                    }
                                }
                                if hit {
                                    LAST_LOC_PART_GEN.with(|c| c.set(d.part_gen));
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
                    found = sift_f2s3_loc_indexed_probe_rs(
                        rel,
                        store,
                        &*v,
                        index
                            .as_mut()
                            .ok_or_else(|| sift_host::SiftError::invariant("missing tuple index"))?
                            .index_mut(),
                        tid,
                        gcache_get_fn,
                        &loc_arg,
                        None,
                        att != 0,
                        !published && plain,
                        &mut *loc_ptr,
                    )?;
                }
                if !found && !plain {
                    found = match &loc_arg.lookup {
                        super::PointLookup::Published(cur) => cur.remap(&*v, tid, &mut *loc_ptr)?,
                        super::PointLookup::Validation(state) => state.borrow_mut().contains(rel, &*v, tid)?,
                        super::PointLookup::Plain => false,
                    };
                    if att == 0 && !published {
                        sift_pg_base::host_result!(f2e_loc_gate(false))?;
                    }
                }
                if found && let Some(check) = callbacks.check.as_mut() {
                    (*loc_ptr).captured_version = (*v).manifest_version;
                    sift_pg_base::pg::pg_try_call(|| check(&*loc_ptr))??;
                    (*loc_ptr).captured_version = 0;
                }
                if att == 0 && published {
                    sift_pg_base::host_result!(f2e_loc_gate(true))?;
                }
                cv = (*v).manifest_version;
                let mut ok = if published {
                    found && crate::f2::manifest::mf::rt_read::recheck_version_inner(sr.as_ref())? == cv
                } else if found && plain {
                    callbacks.check.is_none()
                        || crate::f2::manifest::mf::rt_read::entry_current_inner(
                            rel,
                            Some(&*(&raw const (*loc_ptr).entry).cast()),
                            cv,
                            Some(&mut cv),
                        )?
                } else {
                    crate::f2::storage::root::rel::meta_ops::read_meta_inner(rel)?.manifest_version == cv
                };
                if !ok && published && found && range.is_some() && !(*loc_ptr).gb.is_null() {
                    let (_, now) = find_key_ver_inner(rel, Some(&(*loc_ptr).entry.key_lo), true)?;
                    ok = now.part_id == (*loc_ptr).entry.part_id
                        && now.key_lo == (*loc_ptr).entry.key_lo
                        && now.manifest_gen == (*loc_ptr).entry.manifest_gen;
                }
                if !ok && published && !found {
                    let m = mf_read_meta_inner(sr.as_ref())?;
                    ok = m.manifest_version == cv;
                }
                if (att != 0 && (range.is_none() || !found)) || ok {
                    break;
                }
                if !(*loc_ptr).gb.is_null() {
                    crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_unref(&*(*loc_ptr).gb.cast());
                }
                *loc_ptr = sift_pg_base::zero::FromZeros::new_zeroed();
                found = false;
                if att != 0 {
                    break;
                }
            }
            if found && let Some(ver_out) = version {
                *ver_out = cv;
            }
        }
        #[cfg(feature = "testing")]
        host_result!(f2e_loc_report(
            rel.as_ptr(),
            &usage,
            found,
            requests,
            loc_arg.parts.get(),
            loc_arg.granules.get(),
            sift_pg_base::pg::externs::SLEEP_COUNT.get() - sleeps
        ))?;
        drop(sr);
        outer.done = true;
        Ok(found)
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
    fn f2e_loc_usage(rel: *mut HostRel, usage: *mut LocateUsage, err: *mut SiftErrBuf) -> SiftStatus;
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
    fn f2e_loc_candidates();
}
sift_pg_base::pg_status! {
    fn f2e_loc_gate(published: bool);
    fn f2e_loc_plan(rel: *mut HostRel, pins: *mut sift_abi::HostMemCtx, retry: bool, plan: *mut *mut c_void);
    fn f2e_loc_begin(rel: *mut HostRel, guarded: *mut bool, is_index: *mut bool);
    fn f2e_loc_appends(rel: *mut HostRel, part_id: u32, recovery: *mut bool, appends: *mut u64);
}
use crate::f2::storage::root::maint::sql_ffi::f2e_unguard;
