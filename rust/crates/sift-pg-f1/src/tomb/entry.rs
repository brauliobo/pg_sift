use crate::lane::lane::{blocks_to_extents, lane_block_list};
use crate::lane::write::{OpenLanes, SealRule, f1lt_lane_refresh_rs, f1lt_seal_open_rs};
use crate::store::host::StoreCallback;
use crate::store::types::{CSiftExtent, CSiftSegEntry};
use crate::tomb::abi::CSiftTombLog;
use crate::tomb::iter::TombWalk;
use crate::tomb::runtime::{sift_rs_f1_tomb_sync, tomb_sync_hdr_inner};
use crate::tomb::tomb::CSiftTomb;
use crate::tomb::verdict::xid_state;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::pg::mem::alloc_slice_current;
use sift_pg_base::pg::pg_entry;
use sift_pg_base::pg_leaf;
/* ---- F1 Lane entrypoints ---- */
pub unsafe fn sift_lane_flag_sealed(index: &sift_abi::HostRel, entry: &CSiftSegEntry, whole: bool) {
    unsafe { pg_result(index.as_ptr(), || crate::lane::ops::f1lt_flag_chains_rs(index, entry, whole)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lane_seal(
    index: *mut sift_abi::HostRel,
    force: bool,
    hdrsize: usize,
    format: u16,
    flags: u16,
    limit: u32,
    has_records: unsafe extern "C" fn(*mut HostRel, *const CSiftSegEntry) -> bool,
) -> u64 {
    unsafe {
        pg_result_out(index, 0u64, |generation| {
            let has_records = |act: &CSiftSegEntry| {
                let call = has_records as *const () as *mut core::ffi::c_void;
                let mut entry = *act;
                let ask = pg_leaf!(StoreCallback; n0: 5, p0: call, p1: index, p2: ptr::from_mut(&mut entry)).try_run();
                ask.map(|answer| answer.b0)
            };
            *generation = sift_lane_seal_ex(&*index, force, hdrsize, format, flags, limit, &has_records)?.generation;
            Ok(())
        })
    }
}
pub fn sift_lane_seal_ex(
    index: &HostRel,
    force: bool,
    hdrsize: usize,
    format: u16,
    flags: u16,
    limit: u32,
    has_records: &dyn Fn(&CSiftSegEntry) -> Result<bool, SiftError>,
) -> Result<CSiftSegEntry, SiftError> {
    f1lt_seal_open_rs(index, hdrsize, format, flags, SealRule::When { force, limit, has_records })
}
pub unsafe extern "C" fn sift_lane_rotate(
    index: *mut sift_abi::HostRel,
    hdrsize: usize,
    format: u16,
    flags: u16,
) -> u64 {
    unsafe {
        pg_result_out(index, 0u64, |generation| {
            *generation = sift_lane_rotate_ex(&*index, hdrsize, format, flags)?.generation;
            Ok(())
        })
    }
}
pub fn sift_lane_rotate_ex(
    index: &HostRel,
    hdrsize: usize,
    format: u16,
    flags: u16,
) -> Result<CSiftSegEntry, SiftError> {
    f1lt_seal_open_rs(index, hdrsize, format, flags, SealRule::Now)
}
pub fn sift_lane_refresh(
    index: &HostRel,
    hash: u32,
    what: &str,
    hdrsize: usize,
    format: u16,
    flags: u16,
    make_room: &dyn Fn() -> Result<bool, SiftError>,
) -> Result<OpenLanes, SiftError> {
    let mut open = OpenLanes::default();
    f1lt_lane_refresh_rs(index, hash, what, hdrsize, format, flags, make_room, &mut open)?;
    Ok(open)
}
pub unsafe extern "C" fn sift_lane_blocks(
    index: *mut sift_abi::HostRel,
    entry: *const CSiftSegEntry,
    n: *mut c_int,
) -> *mut u32 {
    unsafe {
        pg_result_out(index, ptr::null_mut(), |out| {
            let blocks = lane_block_list(&*index, &*entry)?;
            *n = blocks.len() as c_int;
            *out = alloc_slice_current(&blocks)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_lane_extents(
    index: *mut sift_abi::HostRel,
    entry: *const CSiftSegEntry,
    n: *mut c_int,
) -> *mut CSiftExtent {
    unsafe {
        pg_result_out(index, ptr::null_mut(), |out| {
            let extents = blocks_to_extents(lane_block_list(&*index, &*entry)?, (*entry).header_blk);
            *n = extents.len() as c_int;
            *out = alloc_slice_current(&extents)?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_hot_pred(t: *const CSiftTombLog, key: u64, pred: *mut u64) -> bool {
    // SAFETY: C passes a live log and the place of the key.
    unsafe {
        pg_global::result_out(false, |found| {
            if let Some(older) = (*t).hot_pred(key)? {
                (*pred, *found) = (older, true);
            }
            Ok(())
        })
    }
}
/// The walk of the test function that lists deletion records.
pub(crate) unsafe extern "C" fn sift_tomb_walk_begin<'a>(t: *mut CSiftTombLog) -> *mut TombWalk<'a> {
    // SAFETY: the test passes a live log and does not change it before `sift_tomb_walk_end`.
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = Box::into_raw(Box::new(TombWalk::new(t.as_mut())?));
            Ok(())
        })
    }
}
pub(crate) unsafe extern "C" fn sift_tomb_walk_next_rec(w: *mut TombWalk<'_>, n: *mut u32) -> *mut CSiftTomb {
    // SAFETY: the caller passes a walk from `sift_tomb_walk_begin` and the place for the count.
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let record = (*w).next_record()?;
            *n = record.len() as u32;
            *out = record.as_mut_ptr();
            Ok(())
        })
    }
}
pub(crate) unsafe extern "C" fn sift_tomb_walk_end(w: *mut TombWalk<'_>) {
    // SAFETY: the caller gives back the walk from `sift_tomb_walk_begin`.
    unsafe { drop(sift_pg_base::guard::take_raw_box(w)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_sync(rel: *mut sift_abi::HostRel, t: *mut CSiftTombLog) {
    // SAFETY: caller passes valid relation and tomb log.
    unsafe {
        pg_result(rel, || {
            let dir = &*(*t).directory_slot()?.get();
            sift_rs_f1_tomb_sync(&*rel, &mut *t, dir.as_ref().map(crate::store::ops::Directory::header), false)
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_sync_header(rel: *mut sift_abi::HostRel, t: *mut CSiftTombLog) {
    // SAFETY: caller passes valid relation and tomb log.
    unsafe {
        pg_result(rel, || {
            let dir = &*(*t).directory_slot()?.get();
            tomb_sync_hdr_inner(&*rel, &mut *t, dir.as_ref().map(crate::store::ops::Directory::header)).map(|_| ())
        })
    };
}
pub unsafe fn sift_tomb_sync_all(rel: &sift_abi::HostRel, t: &mut CSiftTombLog) {
    // SAFETY: caller passes valid relation and tomb log.
    unsafe {
        pg_result(rel.as_ptr(), || {
            let dir = &*t.directory_slot()?.get();
            sift_rs_f1_tomb_sync(rel, t, dir.as_ref().map(crate::store::ops::Directory::header), true)
        })
    };
}
#[pg_entry]
pub fn sift_xid_state(xid: u32) -> Result<u32, SiftError> {
    Ok(xid_state(xid)? as u32)
}
