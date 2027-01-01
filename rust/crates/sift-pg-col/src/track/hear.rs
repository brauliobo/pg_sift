use core::cell::RefCell;
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::{INVALID_OID, NAMEDATALEN};
pub use sift_col_api::track_hear_wire_types::{
    CHear, CHearWant, HEAR_EVENT_0, HEAR_EVENT_1, ReindexPair, SHARE_ROW_EXCLUSIVE_LOCK,
};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::{OpenRel, PgSlice};
const HEAR_BOTH: c_int = HEAR_EVENT_0 | HEAR_EVENT_1;
const PARENT_LOCK_TRIES: c_int = 20;
const PARENT_LOCK_NAP_US: i64 = 10_000;
pub use crate::abi::consts::ACCESS_EXCLUSIVE_LOCK;
/// C-ABI mirror of `HearTrig` in `src/col/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CHearTrig {
    pub oid: u32,
    pub relid: u32,
    pub name: [u8; NAMEDATALEN],
    pub events: c_int,
    pub shape: bool,
    pub ok: bool,
    pub origin: bool,
    pub witness: u32,
    pub frozen: bool,
}
/// C-ABI mirror of `HearPlan` in `src/col/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CHearPlan {
    pub make: *mut sift_abi::PgList,
    pub enable: *mut sift_abi::PgList,
    pub drop: *mut sift_abi::PgList,
    pub bad: bool,
}
/// C-ABI mirror of `SiftSwapOrigin` in `src/col/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSwapOrigin {
    pub origin: u32,
    pub ric: bool,
    pub in_service: bool,
    pub tracks_addresses: bool,
    pub ctid: bool,
    pub whole: bool,
    pub h: [CHear; 2],
    pub per_event_shape: bool,
    pub first_trigger: u32,
}
sift_pg_base::from_zeros!(CSiftSwapOrigin);
const _: () = assert!(core::mem::size_of::<CHearTrig>() == 88);
const _: () = assert!(core::mem::size_of::<CHearPlan>() == 32);
const _: () = assert!(core::mem::size_of::<CSiftSwapOrigin>() == 52);
#[derive(Clone, Debug)]
pub struct HearSwapState {
    pub origin: u32,
    pub copy: u32,
    pub triggers: Vec<u32>,
}
sift_pg_base::pg_backend_local! {
    pub static HEAR_SWAPS: RefCell<Vec<HearSwapState>> = const { RefCell::new(Vec::new()) };
    pub static HEAR_SWAP_REGISTERED: RefCell<bool> = const { RefCell::new(false) };
    pub static REINDEX_PAIRS: RefCell<Vec<ReindexPair>> = const { RefCell::new(Vec::new()) };
}
#[inline]
fn pg_hash_combine(a: u32, b: u32) -> u32 {
    a ^ b.wrapping_add(0x9e37_79b9).wrapping_add(a << 6).wrapping_add(a >> 2)
}
#[inline]
fn hear_event(e: c_int) -> c_int {
    1 << e
}
pub use crate::track::host::{
    sift_r3_th_cci, sift_r3_th_close_rel_share, sift_r3_th_create_trigger, sift_r3_th_drop_trigger,
    sift_r3_th_enable_trigger, sift_r3_th_is_binary_upgrade, sift_r3_th_open_copy_origin,
    sift_r3_th_register_swap_xact, sift_r3_th_repack_origin_oid, sift_r3_th_subscribed, sift_r3_th_swap_pre_commit_one,
    sift_r3_th_track_function, sift_r3_th_unregister_swap_xact, th_depend_index, th_lock_not_avail,
    th_may_make_heap_check, th_ric_find_origin,
};
use crate::track::host::{
    sift_r3_th_find_trigs, sift_r3_th_lock_to_arm_heap, sift_r3_th_usleep, th_out_of_service, th_track_ctid,
    th_tracks_addresses,
};
pub fn collect_hear_tables(heapoid: u32, row: bool) -> Result<Vec<u32>, SiftError> {
    unsafe {
        let mut tables = vec![heapoid];
        if row {
            return Ok(tables);
        }
        let mut queue = std::collections::VecDeque::from([heapoid]);
        while let Some(cur) = queue.pop_front() {
            let (mut raw, mut n) = (ptr::null_mut(), 0);
            host_result!(crate::leaves::access::sift_cm_th_direct_parents(u64::from(cur), &mut raw, &mut n))?;
            if let Some(parents) =
                PgSlice::from_raw(ptr::slice_from_raw_parts_mut(raw.cast::<u32>(), n.max(0) as usize))
            {
                for &p in parents.iter() {
                    if !tables.contains(&p) {
                        tables.push(p);
                        queue.push_back(p);
                    }
                }
            }
        }
        Ok(tables)
    }
}
pub fn drop_triggers_and_cci(index: &HostRel, trigs: &[CHearTrig]) -> Result<(), SiftError> {
    unsafe {
        for tp in trigs {
            (host_result!(sift_r3_th_drop_trigger(index.as_ptr(), tp.oid)))?;
        }
        sift_r3_th_cci()
    }
}
pub fn sift_rs_col_hear_witness(trigs: &[CHearTrig], event: c_int) -> u32 {
    let mask = hear_event(event);
    let mut entries: Vec<(u32, u32, u32)> =
        trigs.iter().filter_map(|t| ((t.events & mask) != 0).then_some((t.relid, t.oid, t.witness))).collect();
    sift_host::sort::sort_by_key(&mut entries[..], |&(relid, oid, _)| (relid, oid));
    let (mut w, mut first) = (0u32, true);
    for (_, _, witness) in entries {
        w = if first { witness } else { pg_hash_combine(w, witness) };
        first = false;
    }
    w
}
pub fn tracks_addresses(index: &HostRel) -> Result<bool, SiftError> {
    unsafe { th_tracks_addresses(index) }
}
pub fn track_ctid(index: &HostRel) -> Result<bool, SiftError> {
    unsafe { th_track_ctid(index) }
}
pub fn sift_rs_col_hear_read(heapoid: u32, index: &HostRel, trigs: &[CHearTrig]) -> Result<[CHear; 2], SiftError> {
    let row = track_ctid(index)?;
    let addrs = tracks_addresses(index)?;
    let tables = collect_hear_tables(heapoid, row)?;
    let mut h = [CHear::default(); 2];
    for e in 0..2 {
        let mask = hear_event(e);
        let want_ev = if addrs { HEAR_BOTH } else { mask };
        let mine = || trigs.iter().filter(|t| t.events & mask != 0);
        let count = mine().count();
        let mut whole = count == tables.len();
        let mut frozen = count != 0;
        let (mut ok, mut enabled, mut any_origin) = (true, true, false);
        for t in mine() {
            whole &= tables.contains(&t.relid);
            frozen &= t.frozen;
            ok &= t.ok && t.events == want_ev;
            enabled &= t.ok || t.origin;
            any_origin |= t.origin;
        }
        for &tbl in &tables {
            let on = mine().filter(|t| t.relid == tbl).count();
            whole &= on == 1;
        }
        h[e as usize] = CHear {
            n: count as c_int,
            whole,
            ok: whole && ok,
            origin: whole && enabled && any_origin,
            witness: sift_rs_col_hear_witness(trigs, e),
            frozen,
        };
    }
    Ok(h)
}
pub fn lock_briefly_impl(relid: u32, mode: c_int) -> Result<bool, SiftError> {
    unsafe {
        for tries in 0..=PARENT_LOCK_TRIES {
            let got = sift_pg_base::guard::host_out(false, |output, eb| {
                crate::am::relation_access::sift_r3_lock_conditional_oid_try(relid, mode, output, eb)
            })?;
            if got {
                return Ok(true);
            }
            if tries == PARENT_LOCK_TRIES {
                return Ok(false);
            }
            sift_r3_th_usleep(PARENT_LOCK_NAP_US);
            sift_pg_base::pg::check_interrupts()?;
        }
        Ok(false)
    }
}
pub fn sift_rs_col_hear_find(index: &HostRel, row: bool) -> Result<Vec<CHearTrig>, SiftError> {
    let list = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        sift_r3_th_find_trigs(index.as_ptr(), row, output, eb)
    })?;
    // SAFETY: the host returns a fresh list of plain trigger records, copied before freeing it.
    unsafe {
        let trigs = sift_pg_base::pg::list_iter::<CHearTrig>(list).map(|t| *t).collect();
        sift_pg_base::pg::externs::list_free_deep(list.cast());
        Ok(trigs)
    }
}
pub fn lock_all_other(heap: &HostRel, index: &HostRel) -> Result<bool, SiftError> {
    let heap_oid = heap.oid();
    let trigs = sift_rs_col_hear_find(index, false)?;
    for tp in &trigs {
        let relid = tp.relid;
        if relid != heap_oid && !lock_briefly_impl(relid, ACCESS_EXCLUSIVE_LOCK)? {
            return Ok(false);
        }
    }
    let tables = collect_hear_tables(heap_oid, track_ctid(index)?)?;
    for tbl in tables {
        if tbl != heap_oid && !lock_briefly_impl(tbl, SHARE_ROW_EXCLUSIVE_LOCK)? {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn lock_to_arm(heap: &HostRel, relid: u32) -> Result<bool, SiftError> {
    unsafe {
        let heap_oid = heap.oid();
        if relid != heap_oid {
            return lock_briefly_impl(relid, SHARE_ROW_EXCLUSIVE_LOCK);
        }
        host_result!(sift_r3_th_lock_to_arm_heap(heap.as_ptr(), relid))?;
        Ok(true)
    }
}
pub fn ric_origin_oid(index: &HostRel) -> u32 {
    let copy_oid = index.oid();
    REINDEX_PAIRS.with(|cell| cell.borrow().iter().find(|p| p.copy == copy_oid).map_or(INVALID_OID, |p| p.origin))
}
pub fn out_of_service(rel: &HostRel) -> Result<bool, SiftError> {
    unsafe { th_out_of_service(rel) }
}
pub fn heard_whole(heap: &HostRel, orig: &sift_abi::HostRel) -> Result<bool, SiftError> {
    if out_of_service(orig)? {
        return Ok(false);
    }
    let heap_oid = heap.oid();
    let trigs = sift_rs_col_hear_find(orig, track_ctid(orig)?)?;
    let h = sift_rs_col_hear_read(heap_oid, orig, &trigs)?;
    Ok(h[0].whole && h[1].whole)
}
pub fn sift_rs_col_hear_all_ok(trigs: &[CHearTrig], event: c_int) -> (u32, bool) {
    let mask = hear_event(event);
    (sift_rs_col_hear_witness(trigs, event), trigs.iter().all(|t| t.events & mask == 0 || t.ok))
}
pub unsafe fn sift_rs_col_open_heap_briefly(index: &HostRel, mode: c_int, what: &CStr) -> Result<OpenRel, SiftError> {
    unsafe {
        let heapid = sift_r3_th_index_heap_oid(index.as_ptr());
        if !lock_briefly_impl(heapid, mode)? {
            let iname = index.name();
            let what_s = what.to_string_lossy();
            let msg =
                sift_pg_base::cstr::cstring_lossy(format!("could not lock the table of index \"{iname}\" to {what_s}"));
            th_lock_not_avail(
                &msg,
                c"A statement holds it, and this one holds the index, which that statement may be waiting for.",
                c"Run the statement again.",
            )?;
            return Err(SiftError::invariant("missing heap lock"));
        }
        let raw = sift_pg_base::guard::host_out(ptr::null_mut(), |out, eb| {
            crate::pg_prim::sift_cpg_table_open(heapid, 0, out, eb)
        })?;
        OpenRel::from_open(raw).ok_or_else(|| SiftError::invariant("missing locked heap"))
    }
}
pub unsafe fn sift_rs_col_hear_create(heap: &HostRel, index: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let heap_oid = heap.oid();
        let tables = collect_hear_tables(heap_oid, track_ctid(index)?)?;
        let addrs = tracks_addresses(index)?;
        let nslots = if addrs { 1 } else { 2 };
        for tbl in tables {
            for slot in 0..nslots {
                let ev = if addrs { HEAR_BOTH } else { hear_event(slot) };
                host_result!(sift_r3_th_create_trigger(tbl, index.as_ptr(), ev))?;
            }
        }
        Ok(())
    }
}
pub fn sift_rs_col_hear_drop_all(index: &HostRel) -> Result<(), SiftError> {
    let trigs = sift_rs_col_hear_find(index, false)?;
    drop_triggers_and_cci(index, &trigs)
}
#[derive(Debug)]
pub struct HearPlan<T = CHearTrig> {
    pub make: Vec<CHearWant>,
    pub enable: Vec<T>,
    pub drop: Vec<T>,
    pub bad: bool,
}
pub fn sift_rs_col_hear_plan<T: Copy + core::borrow::Borrow<CHearTrig>>(
    heap: &HostRel,
    index: &HostRel,
    trigs: &[T],
) -> Result<HearPlan<T>, SiftError> {
    let tables = collect_hear_tables(heap.oid(), track_ctid(index)?)?;
    let addrs = tracks_addresses(index)?;
    let mut plan = HearPlan { make: Vec::new(), enable: Vec::new(), drop: Vec::new(), bad: false };
    for &tbl in &tables {
        for slot in 0..if addrs { 1 } else { 2 } {
            let mut on = 0;
            let want = if addrs { HEAR_BOTH } else { hear_event(slot) };
            for &entry in trigs {
                let t = entry.borrow();
                if t.relid != tbl || t.events & want == 0 {
                    continue;
                }
                if !t.shape || t.events != want {
                    if slot == 0 || t.events & HEAR_EVENT_0 == 0 {
                        plan.drop.push(entry);
                    }
                } else {
                    on += 1;
                    if t.origin {
                        plan.enable.push(entry);
                    } else {
                        plan.bad |= !t.ok;
                    }
                }
            }
            if on == 0 {
                plan.make.push(CHearWant { relid: tbl, events: want });
            }
            plan.bad |= on > 1;
        }
    }
    for &entry in trigs {
        if !tables.contains(&entry.borrow().relid) {
            plan.drop.push(entry);
        }
    }
    Ok(plan)
}
pub unsafe extern "C" fn sift_col_hear_plan_empty(plan: *const CHearPlan) -> bool {
    if plan.is_null() {
        return true;
    }
    let p = unsafe { &*plan };
    p.make.is_null() && p.enable.is_null() && p.drop.is_null()
}
pub use crate::pg_prim::sift_cpg_rel_indrelid as sift_r3_th_index_heap_oid;
pub use crate::pg_prim::sift_cpg_rel_name as sift_r3_th_rel_name;
pub use crate::pg_prim::sift_cpg_rel_oid as sift_r3_th_rel_oid;
