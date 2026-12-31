use crate::lane::lane::{
    sift_rs_f1_blocks_to_extents, sift_rs_f1_lane_blocks, sift_rs_f1_lane_flag_chains, sift_rs_f1_lane_refresh,
    sift_rs_f1_lane_seal_open,
};
use crate::store::types::{CSiftExtent, CSiftSegEntry};
use crate::tomb::abi::{CSiftTombEach, CSiftTombKeyWalk, CSiftTombLog, CSiftTombWalk};
use crate::tomb::iter::{
    sift_rs_f1_tomb_each_begin, sift_rs_f1_tomb_each_next, sift_rs_f1_tomb_key_begin, sift_rs_f1_tomb_key_next,
    sift_rs_f1_tomb_walk_begin, sift_rs_f1_tomb_walk_next, sift_rs_f1_tomb_walk_next_rec,
};
use crate::tomb::runtime::{sift_rs_f1_tomb_sync, sift_rs_f1_tomb_sync_hdr};
use crate::tomb::tomb::CSiftTomb;
use crate::tomb::verdict::xid_state;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::pg::frame::{pg_result, pg_rs_call_out};
use sift_pg_base::pg::pg_entry;
/* ---- F1 Lane entrypoints ---- */
pub unsafe fn sift_lane_flag_sealed(index: *mut sift_abi::HostRel, entry: *const CSiftSegEntry) {
    unsafe { sift_pg_base::pg::frame::pg_result(index, || sift_rs_f1_lane_flag_chains(index, entry, false)) };
}
pub unsafe fn sift_lane_flag_sealed_pages(index: *mut sift_abi::HostRel, entry: *const CSiftSegEntry) {
    unsafe { sift_pg_base::pg::frame::pg_result(index, || sift_rs_f1_lane_flag_chains(index, entry, true)) };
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
    unsafe {
        pg_rs_call_out(index, 0u64, |g, eb| {
            sift_rs_f1_lane_seal_open(
                index,
                false,
                force,
                hdrsize,
                format,
                flags,
                limit,
                has_records,
                ptr::null_mut(),
                g,
                eb,
            )
        })
    }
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
        pg_rs_call_out(index, 0u64, |g, eb| {
            sift_rs_f1_lane_seal_open(
                index,
                false,
                force,
                hdrsize,
                format,
                flags,
                limit,
                has_records,
                sealed_out,
                g,
                eb,
            )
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
        pg_rs_call_out(index, 0u64, |g, eb| {
            sift_rs_f1_lane_seal_open(index, true, true, hdrsize, format, flags, 0, ptr::null(), ptr::null_mut(), g, eb)
        })
    }
}
pub unsafe fn sift_lane_rotate_ex(
    index: *mut sift_abi::HostRel,
    hdrsize: usize,
    format: u16,
    flags: u16,
    sealed_out: *mut CSiftSegEntry,
) -> u64 {
    unsafe {
        pg_rs_call_out(index, 0u64, |g, eb| {
            sift_rs_f1_lane_seal_open(index, true, true, hdrsize, format, flags, 0, ptr::null(), sealed_out, g, eb)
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
        pg_rs_call(index, |eb| {
            sift_rs_f1_lane_refresh(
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
                eb,
            )
        })
    };
}
pub unsafe extern "C" fn sift_lane_blocks(
    index: *mut sift_abi::HostRel,
    entry: *const CSiftSegEntry,
    n: *mut c_int,
) -> *mut u32 {
    unsafe { pg_rs_call_out(index, ptr::null_mut(), |b, eb| sift_rs_f1_lane_blocks(index, entry, n, b, eb)) }
}
pub unsafe extern "C" fn sift_lane_extents(
    index: *mut sift_abi::HostRel,
    entry: *const CSiftSegEntry,
    n: *mut c_int,
) -> *mut CSiftExtent {
    unsafe {
        let (mut nb, mut blks, mut ext) = (0, ptr::null_mut(), ptr::null_mut());
        let hdr = (*entry).header_blk;
        pg_rs_call(index, |eb| sift_rs_f1_lane_blocks(index, entry, &mut nb, &mut blks, eb));
        pg_global::result(|| sift_rs_f1_blocks_to_extents(blks, nb, hdr, n, &mut ext));
        ext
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
pub unsafe extern "C" fn sift_tomb_key_next(w: *mut CSiftTombKeyWalk) -> *const CSiftTomb {
    // SAFETY: caller passes valid key walk state.
    unsafe { pg_global::result_out(ptr::null(), |out| sift_rs_f1_tomb_key_next(w, out)) }
}
pub unsafe extern "C" fn sift_tomb_walk_begin(w: *mut CSiftTombWalk, t: *mut CSiftTombLog) {
    // SAFETY: caller passes valid walk state and tomb log.
    unsafe { pg_global::result(|| sift_rs_f1_tomb_walk_begin(w, t)) };
}
pub unsafe fn sift_tomb_walk_next(w: *mut CSiftTombWalk) -> *mut CSiftTomb {
    // SAFETY: caller passes valid walk state.
    unsafe { pg_global::result_out(ptr::null_mut(), |out| sift_rs_f1_tomb_walk_next(w, out)) }
}
pub unsafe extern "C" fn sift_tomb_walk_next_rec(
    w: *mut CSiftTombWalk,
    buf: *mut CSiftTomb,
    n: *mut u32,
) -> *mut CSiftTomb {
    // SAFETY: caller passes valid walk state and record buffer.
    unsafe { pg_global::result_out(ptr::null_mut(), |out| sift_rs_f1_tomb_walk_next_rec(w, buf, n, out)) }
}
pub unsafe extern "C" fn sift_tomb_each_begin(
    e: *mut CSiftTombEach,
    t: *const CSiftTombLog,
    cxt: *mut sift_abi::HostMemCtx,
) {
    // SAFETY: caller passes valid each state, tomb log, and memory context.
    unsafe { pg_global::result(|| sift_rs_f1_tomb_each_begin(e, t, cxt)) };
}
pub unsafe extern "C" fn sift_tomb_each_next(e: *mut CSiftTombEach, n: *mut u32) -> *const CSiftTomb {
    // SAFETY: caller passes valid each state and count out pointer.
    unsafe { pg_global::result_out(ptr::null(), |out| sift_rs_f1_tomb_each_next(e, n, out)) }
}

pub unsafe extern "C" fn sift_tomb_sync(rel: *mut sift_abi::HostRel, t: *mut CSiftTombLog) {
    // SAFETY: `t` and `*(*t).dir` are valid pointers.
    let dir = unsafe { *(*t).dir };
    // SAFETY: caller passes valid relation and tomb log.
    unsafe { pg_result(rel, || sift_rs_f1_tomb_sync(rel, t, dir.cast(), false)) };
}
pub unsafe extern "C" fn sift_tomb_sync_header(rel: *mut sift_abi::HostRel, t: *mut CSiftTombLog) {
    // SAFETY: `t` and `*(*t).dir` are valid pointers.
    let dir = unsafe { *(*t).dir };
    // SAFETY: caller passes valid relation and tomb log.
    unsafe { pg_result(rel, || sift_rs_f1_tomb_sync_hdr(rel, t, dir.cast())) };
}
pub unsafe fn sift_tomb_sync_at(rel: *mut sift_abi::HostRel, t: *mut CSiftTombLog, dir: *const c_void) {
    // SAFETY: caller passes valid relation, tomb log, and dir snapshot.
    unsafe { pg_result(rel, || sift_rs_f1_tomb_sync(rel, t, dir, false)) };
}
pub unsafe fn sift_tomb_sync_all(rel: *mut sift_abi::HostRel, t: *mut CSiftTombLog) {
    // SAFETY: `t` and `*(*t).dir` are valid pointers.
    let dir = unsafe { *(*t).dir };
    // SAFETY: caller passes valid relation and tomb log.
    unsafe { pg_result(rel, || sift_rs_f1_tomb_sync(rel, t, dir.cast(), true)) };
}
#[pg_entry]
pub fn sift_xid_state(xid: u32) -> Result<u32, SiftError> {
    Ok(xid_state(xid)? as u32)
}
pub unsafe extern "C" fn sift_tomb_key_begin(
    w: *mut CSiftTombKeyWalk,
    t: *const CSiftTombLog,
    key: u64,
    cxt: *mut sift_abi::HostMemCtx,
) {
    // SAFETY: caller passes valid walker, tomb log, and memory context.
    unsafe { pg_global::call(|eb| sift_rs_f1_tomb_key_begin(w, t, key, cxt, eb)) };
}
