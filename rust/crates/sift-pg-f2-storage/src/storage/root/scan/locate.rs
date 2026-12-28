//! Format 2 TID interval-tree cache and point/range locator
//! (replaces `src/host_pg/f2_root_pg_locate.c`).
use crate::f2::storage::abi::base::CRelFileLocator;
use crate::f2::storage::common::err_from_buf;
use crate::f2::storage::root::cache::CSiftPlanSnapshot;
use crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try;
use crate::f2::storage::root::stor::stor_mcxt_alloc_zero;
use crate::host::{
    sift_cache_create_context, sift_host_mcxt_register_cb, sift_r3_gp_chunk_context,
};
use crate::host::{sift_cache_limit_bytes, sift_cache_tick, sift_cache_used_in_xact};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::tid_locate::{GranSlotC, TidSlotC, build_tid_index_slots, fill_tid_slots_tree};
use sift_host::SiftError;
use std::collections::HashMap;
pub(super) const GRAN_INDEX_MIN_GRANULES: u32 = 16;
pub(super) const GRAN_DIR_CANDIDATES: usize = 4;
const TID_INDEX_MAX: usize = 64;
pub(super) use crate::abi::consts::SEC_TID_HASH;
#[derive(Copy, Clone, Eq, PartialEq, Hash)]
struct LocateLocKey(u32, u32, u32);
impl LocateLocKey {
    fn of(l: CRelFileLocator) -> Self {
        Self(l.spc_oid, l.db_oid, l.rel_number)
    }
}
pub(crate) use sift_pg_table::types::{SlabEnv, TidIndex};
unsafe fn free_cached_index(p: *mut TidIndex) {
    unsafe {
        let cx = sift_r3_gp_chunk_context(p.cast());
        ptr::drop_in_place(p);
        crate::host::sift_cache_delete_context(cx.cast());
    }
}
struct TidCache {
    registered: bool,
    by_loc: HashMap<LocateLocKey, *mut TidIndex>,
    lru: Vec<*mut TidIndex>,
}
impl TidCache {
    fn new() -> Self {
        Self {
            registered: false,
            by_loc: HashMap::new(),
            lru: Vec::new(),
        }
    }
    fn touch(&mut self, p: *mut TidIndex) {
        if self.lru.last() == Some(&p) {
            return;
        }
        if let Some(pos) = self.lru.iter().position(|&x| x == p) {
            self.lru.remove(pos);
        }
        self.lru.push(p);
    }
    fn drop_entry(&mut self, p: *mut TidIndex) {
        if let Some(pos) = self.lru.iter().position(|&x| x == p) {
            self.lru.remove(pos);
        }
        let key = LocateLocKey::of(unsafe { (*p).locator });
        if self.by_loc.get(&key).copied() == Some(p) {
            self.by_loc.remove(&key);
        }
        unsafe { free_cached_index(p) };
    }
}
sift_pg_base::pg_backend_local! {
    static TIDS: RefCell<TidCache> = RefCell::new(TidCache::new());
}
pub use crate::f2::storage::col_delta::CSiftF2Loc;
pub use sift_pg_table::types::TidScan;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CGranIntervalIdx {
    pub(super) n: c_int,
    pub(super) slots: *mut GranSlotC,
    pub(super) leaves: u32,
    pub(super) max: *mut u64,
}
pub(super) use crate::storage::root::scan::prims::{
    SiftF2s3LocOrdinalTryArgs, SiftF2s3LocPinMetaArgs, SiftF2s3LocSlabEnvTryArgs,
    SiftF2s3LocTidDirGransTryArgs, SiftF2s3LocVisitGranTryArgs, sift_f2s3_loc_filter_key_marks_try,
    sift_f2s3_loc_gbuf_load_fn, sift_f2s3_loc_gcache_has_try, sift_f2s3_loc_hash_find_try,
    sift_f2s3_loc_ordinal_try, sift_f2s3_loc_packed_call_try, sift_f2s3_loc_pin_gidx,
    sift_f2s3_loc_pin_meta, sift_f2s3_loc_pin_open_try, sift_f2s3_loc_pin_release,
    sift_f2s3_loc_pin_uncache_if_over, sift_f2s3_loc_point_try, sift_f2s3_loc_register_cache,
    sift_f2s3_loc_rel_meta, sift_f2s3_loc_slab_env_try, sift_f2s3_loc_stage_flush_if_try,
    sift_f2s3_loc_stress, sift_f2s3_loc_tail_at, sift_f2s3_loc_tid_dir_grans_try,
    sift_f2s3_loc_tid_limit, sift_f2s3_loc_tidx_try, sift_f2s3_loc_visit_build,
    sift_f2s3_loc_visit_gran_try,
};
pub extern "C" fn sift_f2s3_loc_cache_count_rs() -> c_int {
    TIDS.with(|c| c.borrow().by_loc.len() as i32)
}
fn tid_victim(force: bool) -> *mut TidIndex {
    let stress = unsafe { sift_f2s3_loc_stress() };
    TIDS.with(|c| {
        let st = c.borrow();
        let len = st.lru.len();
        for (idx, &p) in st.lru.iter().enumerate() {
            let ix = unsafe { &*p };
            if ix.visits > 0 {
                continue;
            }
            if !force
                && !stress
                && idx + 1 == len
                && sift_cache_used_in_xact(ix.tick)
                && ix.bytes <= sift_cache_limit_bytes() / 4
            {
                return ptr::null_mut();
            }
            return p;
        }
        ptr::null_mut()
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_loc_oldest_rs(_ctx: *mut c_void) -> u64 {
    let v = tid_victim(false);
    if v.is_null() {
        u64::MAX
    } else {
        unsafe { (*v).tick }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_loc_evict_one_rs(_ctx: *mut c_void) -> bool {
    let v = tid_victim(false);
    if v.is_null() {
        return false;
    }
    TIDS.with(|c| c.borrow_mut().drop_entry(v));
    true
}
pub unsafe fn f2_locate_invalidate(relid: u32) {
    TIDS.with(|c| {
        let mut st = c.borrow_mut();
        if relid == 0 {
            let mut keep = Vec::new();
            let all = core::mem::take(&mut st.lru);
            st.by_loc.clear();
            for p in all {
                let ix = unsafe { &mut *p };
                if ix.visits == 0 {
                    unsafe { free_cached_index(p) };
                } else {
                    ix.manifest_version = u64::MAX;
                    st.by_loc.insert(LocateLocKey::of(ix.locator), p);
                    keep.push(p);
                }
            }
            st.lru = keep;
            return;
        }
        let matches: Vec<*mut TidIndex> = st
            .lru
            .iter()
            .copied()
            .filter(|&p| unsafe { (*p).relid == relid })
            .collect();
        for p in matches {
            let ix = unsafe { &mut *p };
            if ix.visits == 0 {
                st.drop_entry(p);
            } else {
                ix.manifest_version = u64::MAX;
            }
        }
    });
}
pub unsafe fn f2_locate_forget(locator: *const c_void) {
    if locator.is_null() {
        return;
    }
    let key = LocateLocKey::of(unsafe { *locator.cast::<CRelFileLocator>() });
    TIDS.with(|c| {
        let mut st = c.borrow_mut();
        if let Some(p) = st.by_loc.get(&key).copied() {
            if unsafe { (*p).visits > 0 } {
                unsafe { (*p).manifest_version = u64::MAX };
            } else {
                st.drop_entry(p);
            }
        }
    });
}
pub unsafe fn f2_locate_invalidate_hits(hashvalue: u32) {
    let relids: Vec<u32> = TIDS.with(|c| {
        c.borrow()
            .lru
            .iter()
            .filter_map(|&p| {
                let ix = unsafe { &*p };
                (ix.relhash == hashvalue).then_some(ix.relid)
            })
            .collect()
    });
    for rid in relids {
        unsafe { f2_locate_invalidate(rid) };
    }
}
unsafe fn build_tid_index(
    rel: *mut HostRel,
    v: &CSiftPlanSnapshot,
) -> Result<Box<TidIndex>, SiftError> {
    unsafe { sift_f2s3_loc_visit_build() };
    let np = usize::try_from(v.npartitions).unwrap_or(0);
    let mut partitions = Vec::with_capacity(np);
    let mut raw = Vec::new();
    let mut eb = SiftErrBuf::default();
    for i in 0..np {
        let st = unsafe { sift_f2_pg_check_interrupts_try(&mut eb) };
        sift_pg_base::pg::error::check_status(st, &eb)?;
        let e = unsafe { &*v.partitions.add(i) };
        partitions.push((e.part_id, e.manifest_gen));
        let pl = unsafe { &*v.partlists.add(i) };
        let nparts = usize::try_from(pl.nparts).unwrap_or(0);
        // SAFETY: `pl.parts` covers the input range.
        for (j, d) in unsafe { sift_pg_base::guard::opt_slice(pl.parts, nparts) }
            .iter()
            .enumerate()
        {
            raw.push(TidSlotC {
                tid_min: d.tid_min,
                tid_max: d.tid_max,
                partition: i as i32,
                part: j as i32,
            });
        }
    }
    let mut slots = vec![
        TidSlotC {
            tid_min: 0,
            tid_max: 0,
            partition: 0,
            part: 0,
        };
        raw.len()
    ];
    let mut loose = slots.clone();
    let (ns, nl) = build_tid_index_slots(&raw, &mut slots, &mut loose);
    slots.truncate(ns);
    loose.truncate(nl);
    let leaves = (ns.max(1) as u32).next_power_of_two();
    let mut tree_max = vec![0u64; (leaves as usize) * 2];
    fill_tid_slots_tree(&slots, leaves, &mut tree_max);
    let mut relid = 0u32;
    let mut relhash = 0u32;
    let mut is_idx = false;
    unsafe { sift_f2s3_loc_rel_meta(rel, &mut relid, &mut relhash, &mut is_idx) };
    let bytes = size_of::<TidIndex>()
        + partitions.len() * 16
        + (slots.len() + loose.len()) * size_of::<TidSlotC>()
        + tree_max.len() * 8;
    Ok(Box::new(TidIndex {
        locator: v.locator,
        relid,
        relhash,
        manifest_version: v.manifest_version,
        partitions,
        slots,
        loose,
        tree_leaves: leaves,
        tree_max,
        slabs: Vec::new(),
        last_slot: None,
        tick: sift_cache_tick(),
        visits: 0,
        bytes,
    }))
}
unsafe extern "C" fn tid_visit_done_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    let ix = unsafe { &mut *arg.cast::<TidIndex>() };
    ix.visits = ix.visits.saturating_sub(1);
    if ix.visits == 0 {
        ix.tick = sift_cache_tick();
    }
}
pub(super) unsafe fn acquire_tid_index(
    rel: *mut HostRel,
    v: &CSiftPlanSnapshot,
    mcxt: *mut sift_abi::HostMemCtx,
) -> Result<(*mut TidIndex, Option<Box<TidIndex>>), SiftError> {
    if TIDS.with(|c| !c.borrow().registered) {
        unsafe { sift_f2s3_loc_register_cache() };
        TIDS.with(|c| c.borrow_mut().registered = true);
    }
    if v.slabs_in_memory || sift_cache_limit_bytes() == 0 {
        let mut owned = unsafe { build_tid_index(rel, v)? };
        let ptr = &raw mut *owned;
        return Ok((ptr, Some(owned)));
    }
    let key = LocateLocKey::of(v.locator);
    let existing = TIDS.with(|c| c.borrow().by_loc.get(&key).copied());
    if let Some(p) = existing {
        let ix = unsafe { &mut *p };
        if ix.manifest_version != v.manifest_version && ix.visits == 0 && ix.matches(v) {
            ix.manifest_version = v.manifest_version;
            ix.slabs.clear();
        }
        if ix.manifest_version == v.manifest_version {
            ix.tick = sift_cache_tick();
            ix.visits += 1;
            TIDS.with(|c| c.borrow_mut().touch(p));
            let mut eb = SiftErrBuf::default();
            let st =
                unsafe { sift_host_mcxt_register_cb(mcxt, tid_visit_done_cb, p.cast(), &mut eb) };
            if st != SiftStatus::Ok {
                ix.visits -= 1;
                return Err(err_from_buf(st, &eb));
            }
            return Ok((p, None));
        }
        if ix.visits > 0 {
            let mut owned = unsafe { build_tid_index(rel, v)? };
            let ptr = &raw mut *owned;
            return Ok((ptr, Some(owned)));
        }
        TIDS.with(|c| c.borrow_mut().drop_entry(p));
    }
    let mut built = unsafe { build_tid_index(rel, v)? };
    if built.bytes > sift_cache_limit_bytes() {
        let ptr = &raw mut *built;
        return Ok((ptr, Some(built)));
    }
    let max_entries = unsafe { sift_f2s3_loc_tid_limit() }.max(1);
    while TIDS.with(|c| c.borrow().by_loc.len()) >= max_entries {
        if unsafe { !sift_f2s3_loc_evict_one_rs(ptr::null_mut()) } {
            break;
        }
    }
    built.visits = 1;
    let cx = unsafe { sift_cache_create_context(c"sift cache f2 tid index".as_ptr()) };
    let p = unsafe { stor_mcxt_alloc_zero(cx, size_of::<TidIndex>()) }
        .inspect_err(|_| unsafe { crate::host::sift_cache_delete_context(cx) })?
        .cast::<TidIndex>();
    unsafe { p.write(*built) };
    TIDS.with(|c| {
        let mut st = c.borrow_mut();
        st.by_loc.insert(key, p);
        st.touch(p);
    });
    let mut eb = SiftErrBuf::default();
    let st = unsafe { sift_host_mcxt_register_cb(mcxt, tid_visit_done_cb, p.cast(), &mut eb) };
    if st != SiftStatus::Ok {
        unsafe { (*p).visits -= 1 };
        return Err(err_from_buf(st, &eb));
    }
    let _ = TID_INDEX_MAX;
    Ok((p, None))
}
pub use super::locate_ops::*;
use crate::f2::storage::common::{pg_mcxt_delete, pg_rs_call_out};
use crate::f2::storage::root::tail::prims::sift_f2s3_chk_mcxt_create_try;
use crate::guard::run_ffi;
#[derive(Debug)]
pub struct LocateCheckedPackedResArgs {
    pub rel: *mut HostRel,
    pub store: *mut sift_pg_table::types::CSiftF2Store,
    pub tid: u64,
    pub check: *const c_void,
    pub arg: *mut c_void,
    pub packed: *mut c_void,
    pub loc: *mut CSiftF2Loc,
    pub version: *mut u64,
}
pub unsafe fn locate_checked_packed_res(
    LocateCheckedPackedResArgs {
        rel,
        store,
        tid,
        check,
        arg,
        packed,
        loc,
        version,
    }: LocateCheckedPackedResArgs,
) -> Result<bool, SiftError> {
    let mut pins = ptr::null_mut();
    let mut ceb = SiftErrBuf::default();
    crate::f2::storage::common::check_eb(
        unsafe { sift_f2s3_chk_mcxt_create_try(c"sift f2 visit".as_ptr(), &mut pins, &mut ceb) },
        &ceb,
    )?;
    let res = (|| -> Result<bool, SiftError> {
        let mut staged = false;
        crate::f2::storage::common::check_eb(
            unsafe { sift_f2s3_loc_stage_flush_if_try(rel, tid, &mut staged, &mut ceb) },
            &ceb,
        )?;
        let pk = if staged { ptr::null_mut() } else { packed };
        let mut found = false;
        let st = unsafe {
            sift_f2s3_loc_point_try(crate::storage::root::scan::loc::LocPointRsArgs {
                pins: pins.cast(),
                rel,
                store,
                tid,
                live_only: false,
                published: false,
                range: ptr::null(),
                xc: ptr::null_mut(),
                accept: ptr::null(),
                remap: ptr::null(),
                check,
                packed: pk,
                arg,
                loc,
                version,
                found_out: &mut found,
                err: &mut ceb,
            })
        };
        crate::f2::storage::common::check_eb(st, &ceb)?;
        Ok(found)
    })();
    unsafe { pg_mcxt_delete(pins) };
    res
}
#[derive(Debug)]
pub struct SiftF2LocateCheckedPackedArgs {
    pub rel: *mut HostRel,
    pub store: *mut sift_pg_table::types::CSiftF2Store,
    pub tid: u64,
    pub check: *const c_void,
    pub arg: *mut c_void,
    pub packed: *mut c_void,
    pub loc: *mut CSiftF2Loc,
    pub version: *mut u64,
}
pub unsafe fn sift_f2_locate_checked_packed(
    SiftF2LocateCheckedPackedArgs {
        rel,
        store,
        tid,
        check,
        arg,
        packed,
        loc,
        version,
    }: SiftF2LocateCheckedPackedArgs,
) -> bool {
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            run_ffi(eb, || {
                *out = locate_checked_packed_res(LocateCheckedPackedResArgs {
                    rel,
                    store,
                    tid,
                    check,
                    arg,
                    packed,
                    loc,
                    version,
                })?;
                Ok(())
            })
        })
    }
}
pub unsafe fn sift_f2_locate_checked(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    tid: u64,
    check: *const c_void,
    arg: *mut c_void,
    loc: *mut CSiftF2Loc,
    version: *mut u64,
) -> bool {
    unsafe {
        sift_f2_locate_checked_packed(SiftF2LocateCheckedPackedArgs {
            rel,
            store,
            tid,
            check,
            arg,
            packed: ptr::null_mut(),
            loc,
            version,
        })
    }
}
/// A `TidIndex` over the intervals `[i, ends[i]]`, for the lookups of the scaling gate.
///
/// # Safety
/// `ends` holds `n` entries.
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_tid_index_new(ends: *const u64, n: u32) -> *mut c_void {
    let ends = unsafe { core::slice::from_raw_parts(ends, n as usize) };
    let slots: Vec<TidSlotC> = ends
        .iter()
        .enumerate()
        .map(|(i, &tid_max)| TidSlotC {
            tid_min: i as u64,
            tid_max,
            partition: 0,
            part: i as i32,
        })
        .collect();
    let tree_leaves = n.max(1).next_power_of_two();
    let mut tree_max = vec![0u64; tree_leaves as usize * 2];
    fill_tid_slots_tree(&slots, tree_leaves, &mut tree_max);
    let ix = TidIndex {
        locator: CRelFileLocator::default(),
        relid: 0,
        relhash: 0,
        manifest_version: 0,
        partitions: Vec::new(),
        slots,
        loose: Vec::new(),
        tree_leaves,
        tree_max,
        slabs: Vec::new(),
        last_slot: None,
        tick: 0,
        visits: 0,
        bytes: 0,
    };
    Box::into_raw(Box::new(ix)).cast()
}
/// # Safety
/// `ix` came from `sift_test_tid_index_new`.
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_tid_index_visit(ix: *const c_void, lo: u64, hi: u64) -> u32 {
    let mut hits = 0;
    unsafe { &*ix.cast::<TidIndex>() }.visit(lo, hi, |_| {
        hits += 1;
        false
    });
    hits
}
/// # Safety
/// `ix` came from `sift_test_tid_index_new` and is not used again.
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_test_tid_index_free(ix: *mut c_void) {
    drop(unsafe { Box::from_raw(ix.cast::<TidIndex>()) });
}
