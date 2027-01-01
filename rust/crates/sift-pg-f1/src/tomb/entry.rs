use crate::consts::SIFT_LANES;
use crate::lane::lane::{blocks_to_extents, lane_block_list};
use crate::lane::write::{OpenLanes, SealRule, f1lt_lane_refresh_rs, f1lt_seal_open_rs};
use crate::store::host::StoreCallback;
use crate::store::ops::CSiftDirSnapshot;
use crate::store::types::{CSiftExtent, CSiftSegEntry};
use crate::tomb::abi::CSiftTombLog;
use crate::tomb::iter::TombWalk;
use crate::tomb::runtime::{sift_rs_f1_tomb_sync, tomb_sync_hdr_inner};
use crate::tomb::tomb::CSiftTomb;
use crate::tomb::verdict::xid_state;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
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
pub unsafe extern "C" fn sift_lane_seal(
    index: *mut sift_abi::HostRel,
    force: bool,
    hdrsize: usize,
    format: u16,
    flags: u16,
    limit: u32,
    has_records: *const c_void,
) -> u64 {
    let sealed_out = ptr::null_mut();
    let args = SiftLaneSealExArgs { index, force, hdrsize, format, flags, limit, has_records, sealed_out };
    // SAFETY: the arguments of this entry.
    unsafe { sift_lane_seal_ex(args) }
}
#[derive(Debug)]
pub struct SiftLaneSealExArgs {
    pub index: *mut sift_abi::HostRel,
    pub force: bool,
    pub hdrsize: usize,
    pub format: u16,
    pub flags: u16,
    pub limit: u32,
    pub has_records: *const c_void,
    pub sealed_out: *mut CSiftSegEntry,
}
pub unsafe fn sift_lane_seal_ex(
    SiftLaneSealExArgs { index, force, hdrsize, format, flags, limit, has_records, sealed_out }: SiftLaneSealExArgs,
) -> u64 {
    unsafe {
        pg_result_out(index, 0u64, |generation| {
            let has_records = |act: &CSiftSegEntry| {
                let act = ptr::from_ref(act).cast_mut();
                let ask = pg_leaf!(StoreCallback; n0: 5, p0: has_records.cast_mut(), p1: index, p2: act).try_run();
                ask.map(|answer| answer.b0)
            };
            let rule = SealRule::When { force, limit, has_records: &has_records };
            let sealed = f1lt_seal_open_rs(&*index, hdrsize, format, flags, rule)?;
            if sealed.generation != 0 && !sealed_out.is_null() {
                *sealed_out = sealed;
            }
            *generation = sealed.generation;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_lane_rotate(
    index: *mut sift_abi::HostRel,
    hdrsize: usize,
    format: u16,
    flags: u16,
) -> u64 {
    unsafe {
        pg_result_out(index, 0u64, |generation| {
            *generation = f1lt_seal_open_rs(&*index, hdrsize, format, flags, SealRule::Now)?.generation;
            Ok(())
        })
    }
}
pub unsafe fn sift_lane_rotate_ex(
    index: &sift_abi::HostRel,
    hdrsize: usize,
    format: u16,
    flags: u16,
    sealed_out: &mut CSiftSegEntry,
) -> u64 {
    unsafe {
        pg_result_out(index.as_ptr(), 0u64, |generation| {
            let sealed = f1lt_seal_open_rs(index, hdrsize, format, flags, SealRule::Now)?;
            if sealed.generation != 0 {
                *sealed_out = sealed;
            }
            *generation = sealed.generation;
            Ok(())
        })
    }
}
#[derive(Debug)]
pub struct SiftLaneRefreshArgs {
    pub index: *mut sift_abi::HostRel,
    pub hash: u32,
    pub what: *const c_char,
    pub hdrsize: usize,
    pub format: u16,
    pub flags: u16,
    pub make_room: *const c_void,
    pub gen_out: *mut u64,
    pub hdr_blk_out: *mut u32,
    pub seg_format_out: *mut u16,
    pub tail_out: *mut u32,
}
pub unsafe fn sift_lane_refresh(
    SiftLaneRefreshArgs {
        index,
        hash,
        what,
        hdrsize,
        format,
        flags,
        make_room,
        gen_out,
        hdr_blk_out,
        seg_format_out,
        tail_out,
    }: SiftLaneRefreshArgs,
) {
    unsafe {
        pg_result(index, || {
            let room = || {
                let ask = pg_leaf!(StoreCallback; n0: 6, p0: make_room.cast_mut(), p1: index).try_run();
                ask.map(|answer| answer.b0)
            };
            let what = sift_pg_base::cstr::cstr_lossy(what);
            let mut open = OpenLanes::default();
            f1lt_lane_refresh_rs(&*index, hash, &what, hdrsize, format, flags, &room, &mut open)?;
            (*gen_out, *hdr_blk_out, *seg_format_out) = (open.generation, open.header_blk, open.format);
            crate::guard::opt_slice_mut(tail_out, SIFT_LANES).copy_from_slice(&open.tails);
            Ok(())
        })
    };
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

pub unsafe extern "C" fn sift_tomb_sync(rel: *mut sift_abi::HostRel, t: *mut CSiftTombLog) {
    // SAFETY: `t` and `*(*t).dir` are valid pointers.
    let dir = unsafe { *(*t).dir };
    // SAFETY: caller passes valid relation and tomb log.
    unsafe { pg_result(rel, || sift_rs_f1_tomb_sync(&*rel, &mut *t, dir.cast::<CSiftDirSnapshot>().as_ref(), false)) };
}
pub unsafe extern "C" fn sift_tomb_sync_header(rel: *mut sift_abi::HostRel, t: *mut CSiftTombLog) {
    // SAFETY: `t` and `*(*t).dir` are valid pointers.
    let dir = unsafe { *(*t).dir };
    // SAFETY: caller passes valid relation and tomb log.
    unsafe {
        pg_result(rel, || tomb_sync_hdr_inner(&*rel, &mut *t, dir.cast::<CSiftDirSnapshot>().as_ref()).map(|_| ()))
    };
}
pub unsafe fn sift_tomb_sync_at(rel: &sift_abi::HostRel, t: &mut CSiftTombLog, dir: Option<&CSiftDirSnapshot>) {
    // SAFETY: caller passes valid relation, tomb log, and dir snapshot.
    unsafe { pg_result(rel.as_ptr(), || sift_rs_f1_tomb_sync(rel, t, dir, false)) };
}
pub unsafe fn sift_tomb_sync_all(rel: &sift_abi::HostRel, t: &mut CSiftTombLog) {
    // SAFETY: `t` and `*t.dir` are valid pointers.
    let dir = unsafe { *t.dir };
    // SAFETY: caller passes valid relation and tomb log.
    unsafe { pg_result(rel.as_ptr(), || sift_rs_f1_tomb_sync(rel, t, dir.cast::<CSiftDirSnapshot>().as_ref(), true)) };
}
#[pg_entry]
pub fn sift_xid_state(xid: u32) -> Result<u32, SiftError> {
    Ok(xid_state(xid)? as u32)
}
