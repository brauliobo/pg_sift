use crate::lane::lane::{
    SiftRsF1LaneRefreshArgs, SiftRsF1LaneSealOpenArgs, sift_rs_f1_blocks_to_extents,
    sift_rs_f1_lane_blocks, sift_rs_f1_lane_flag_chains, sift_rs_f1_lane_refresh,
    sift_rs_f1_lane_seal_open, sift_rs_f1_lane_verify,
};
use crate::store::shims::sift_f1lt_stats_add;
use crate::store::types::{CSiftExtent, CSiftSegEntry};
use crate::tomb::abi::{
    CSiftTombEach, CSiftTombKeyWalk, CSiftTombLog, CSiftTombMemo, CSiftTombWalk,
};
use crate::tomb::iter::{
    sift_rs_f1_tomb_each_begin, sift_rs_f1_tomb_each_next, sift_rs_f1_tomb_key_begin,
    sift_rs_f1_tomb_key_next, sift_rs_f1_tomb_walk_begin, sift_rs_f1_tomb_walk_next,
    sift_rs_f1_tomb_walk_next_rec,
};
use crate::tomb::journal::{
    CSiftLaneIter, SiftRsF1LaneBulkdeleteArgs, sift_rs_f1_lane_bulkdelete,
    sift_rs_f1_lane_iter_init, sift_rs_f1_lane_iter_next,
};
use crate::tomb::runtime::{
    sift_rs_f1_tomb_any, sift_rs_f1_tomb_find, sift_rs_f1_tomb_hot_offsets,
    sift_rs_f1_tomb_hot_pred, sift_rs_f1_tomb_sync, sift_rs_f1_tomb_sync_hdr,
};
use crate::tomb::tomb::CSiftTomb;
use crate::tomb::verdict::{
    SiftRsF1TombDeletedOffsetsArgs, sift_rs_f1_tomb_deleted_offsets, sift_rs_f1_tomb_deletes,
    sift_rs_f1_tomb_verdict, sift_rs_f1_xid_state,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::pg::frame::{pg_result, pg_rs_call_out};
/* ---- F1 Lane entrypoints ---- */
pub unsafe extern "C" fn sift_lane_iter_init(
    it: *mut CSiftLaneIter,
    index: *mut sift_abi::HostRel,
    entry: *const CSiftSegEntry,
) {
    unsafe { pg_result(index, || sift_rs_f1_lane_iter_init(it, index, entry)) };
}
pub unsafe extern "C" fn sift_lane_iter_next(
    it: *mut CSiftLaneIter,
    dst: *mut u8,
    hdrsize: usize,
) -> bool {
    unsafe {
        let (mut ok, rel) = (false, (*it).index);
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_rs_f1_lane_iter_next(it, dst, hdrsize, &mut ok)
        });
        ok
    }
}
pub unsafe extern "C" fn sift_lane_bulkdelete(
    index: *mut sift_abi::HostRel,
    entry: *const CSiftSegEntry,
    hdrsize: usize,
    minrec: usize,
    scratch: *mut u8,
    collect: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *mut usize,
        *mut CItemPointerData,
    ) -> c_int,
    flag: unsafe extern "C" fn(*mut c_void, usize),
    arg: *mut c_void,
    cb: unsafe extern "C" fn(*mut CItemPointerData, *mut c_void) -> bool,
    cbstate: *mut c_void,
    stats: *mut c_void,
) -> i64 {
    let (mut live, mut removed) = (0i64, 0i64);
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_lane_bulkdelete(SiftRsF1LaneBulkdeleteArgs {
                index,
                entry,
                hdrsize,
                minrec,
                scratch,
                collect,
                flag,
                arg,
                cb,
                cbstate,
                live_out: &mut live,
                removed_out: &mut removed,
                err: eb,
            })
        });
        sift_f1lt_stats_add(stats.cast(), live, removed);
    }
    removed
}
pub unsafe fn sift_lane_flag_sealed(index: *mut sift_abi::HostRel, entry: *const CSiftSegEntry) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_lane_flag_chains(index, entry, false, eb)
        })
    };
}
pub unsafe fn sift_lane_flag_sealed_pages(
    index: *mut sift_abi::HostRel,
    entry: *const CSiftSegEntry,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_lane_flag_chains(index, entry, true, eb)
        })
    };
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
            sift_rs_f1_lane_seal_open(SiftRsF1LaneSealOpenArgs {
                index,
                rotate: false,
                force,
                hdrsize,
                format,
                flags,
                limit,
                has_records,
                sealed_out: ptr::null_mut(),
                gen_out: g,
                err: eb,
            })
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
    SiftLaneSealExArgs {
        index,
        force,
        hdrsize,
        format,
        flags,
        limit,
        has_records,
        sealed_out,
    }: SiftLaneSealExArgs,
) -> u64 {
    unsafe {
        pg_rs_call_out(index, 0u64, |g, eb| {
            sift_rs_f1_lane_seal_open(SiftRsF1LaneSealOpenArgs {
                index,
                rotate: false,
                force,
                hdrsize,
                format,
                flags,
                limit,
                has_records,
                sealed_out,
                gen_out: g,
                err: eb,
            })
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
            sift_rs_f1_lane_seal_open(SiftRsF1LaneSealOpenArgs {
                index,
                rotate: true,
                force: true,
                hdrsize,
                format,
                flags,
                limit: 0,
                has_records: ptr::null(),
                sealed_out: ptr::null_mut(),
                gen_out: g,
                err: eb,
            })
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
            sift_rs_f1_lane_seal_open(SiftRsF1LaneSealOpenArgs {
                index,
                rotate: true,
                force: true,
                hdrsize,
                format,
                flags,
                limit: 0,
                has_records: ptr::null(),
                sealed_out,
                gen_out: g,
                err: eb,
            })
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
            sift_rs_f1_lane_refresh(SiftRsF1LaneRefreshArgs {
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
                err: eb,
            })
        })
    };
}
pub unsafe extern "C" fn sift_lane_blocks(
    index: *mut sift_abi::HostRel,
    entry: *const CSiftSegEntry,
    n: *mut c_int,
) -> *mut u32 {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |b, eb| {
            sift_rs_f1_lane_blocks(index, entry, n, b, eb)
        })
    }
}
pub unsafe extern "C" fn sift_lane_extents(
    index: *mut sift_abi::HostRel,
    entry: *const CSiftSegEntry,
    n: *mut c_int,
) -> *mut CSiftExtent {
    unsafe {
        let (mut nb, mut blks, mut ext) = (0, ptr::null_mut(), ptr::null_mut());
        let hdr = (*entry).header_blk;
        pg_rs_call(index, |eb| {
            sift_rs_f1_lane_blocks(index, entry, &mut nb, &mut blks, eb)
        });
        pg_global::result(|| sift_rs_f1_blocks_to_extents(blks, nb, hdr, n, &mut ext));
        ext
    }
}
pub unsafe fn sift_lane_verify(
    index: *mut sift_abi::HostRel,
    entry: *const CSiftSegEntry,
    hdrsize: usize,
    check: *const c_void,
    arg: *mut c_void,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || {
            sift_rs_f1_lane_verify(index, entry, hdrsize, check, arg)
        })
    };
}
/* ---- F1 Tombstone & Journal entrypoints ---- */
pub unsafe extern "C" fn sift_tomb_sync(rel: *mut sift_abi::HostRel, t: *mut CSiftTombLog) {
    let dir = unsafe { *(*t).dir };
    unsafe { pg_result(rel, || sift_rs_f1_tomb_sync(rel, t, dir.cast(), false)) };
}
pub unsafe extern "C" fn sift_tomb_sync_header(rel: *mut sift_abi::HostRel, t: *mut CSiftTombLog) {
    let dir = unsafe { *(*t).dir };
    unsafe { pg_result(rel, || sift_rs_f1_tomb_sync_hdr(rel, t, dir.cast())) };
}
pub unsafe fn sift_tomb_sync_at(
    rel: *mut sift_abi::HostRel,
    t: *mut CSiftTombLog,
    dir: *const c_void,
) {
    unsafe { pg_result(rel, || sift_rs_f1_tomb_sync(rel, t, dir, false)) };
}
pub unsafe extern "C" fn sift_tomb_sync_all(rel: *mut sift_abi::HostRel, t: *mut CSiftTombLog) {
    let dir = unsafe { *(*t).dir };
    unsafe { pg_result(rel, || sift_rs_f1_tomb_sync(rel, t, dir.cast(), true)) };
}
pub unsafe fn sift_tomb_find(t: *const CSiftTombLog, key: u64, n: &mut c_int) -> *const CSiftTomb {
    unsafe { pg_global::result_out(ptr::null(), |res| sift_rs_f1_tomb_find(t, key, n, res)) }
}
pub unsafe fn sift_tomb_any(t: *const CSiftTombLog, lo: u64, hi: u64) -> bool {
    unsafe { pg_global::result_out(false, |ok| sift_rs_f1_tomb_any(t, lo, hi, ok)) }
}
pub unsafe extern "C" fn sift_tomb_hot_pred(
    t: *const CSiftTombLog,
    key: u64,
    pred: *mut u64,
) -> bool {
    unsafe { pg_global::result_out(false, |ok| sift_rs_f1_tomb_hot_pred(t, key, pred, ok)) }
}
pub unsafe fn sift_tomb_hot_offsets(
    rel: *mut sift_abi::HostRel,
    t: *const CSiftTombLog,
    block: u32,
    pos: *mut u32,
    mask: *mut u64,
) {
    unsafe {
        pg_result(rel, || {
            sift_rs_f1_tomb_hot_offsets(rel, t, block, pos, mask)
        })
    };
}
pub unsafe extern "C" fn sift_xid_state(xid: u32) -> u32 {
    let mut out = 0;
    unsafe { pg_global::result(|| sift_rs_f1_xid_state(xid, &mut out)) };
    out as u32
}
pub unsafe extern "C" fn sift_tomb_verdict(
    snap: *const sift_abi::HostSnap,
    e: *const CSiftTomb,
) -> u32 {
    let mut out = 0;
    unsafe { pg_global::result(|| sift_rs_f1_tomb_verdict(snap, e, &mut out)) };
    out as u32
}
pub unsafe fn sift_tomb_deletes(snap: *mut sift_abi::HostSnap, e: *const CSiftTomb) -> bool {
    unsafe { pg_global::result_out(false, |out| sift_rs_f1_tomb_deletes(snap, e, out)) }
}
pub unsafe fn sift_tomb_deleted_offsets(
    rel: *mut sift_abi::HostRel,
    t: *const CSiftTombLog,
    snap: *mut sift_abi::HostSnap,
    block: u32,
    budget: u32,
    mask: *mut u64,
    memo: *mut CSiftTombMemo,
) -> bool {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, false, |out| {
            sift_rs_f1_tomb_deleted_offsets(SiftRsF1TombDeletedOffsetsArgs {
                rel,
                t,
                snap,
                block,
                budget,
                mask,
                memo,
                out,
            })
        })
    }
}
pub unsafe extern "C" fn sift_tomb_key_begin(
    w: *mut CSiftTombKeyWalk,
    t: *const CSiftTombLog,
    key: u64,
    cxt: *mut sift_abi::HostMemCtx,
) {
    unsafe { pg_global::call(|eb| sift_rs_f1_tomb_key_begin(w, t, key, cxt, eb)) };
}
pub unsafe extern "C" fn sift_tomb_key_next(w: *mut CSiftTombKeyWalk) -> *const CSiftTomb {
    unsafe { pg_global::result_out(ptr::null(), |out| sift_rs_f1_tomb_key_next(w, out)) }
}
pub unsafe extern "C" fn sift_tomb_walk_begin(w: *mut CSiftTombWalk, t: *mut CSiftTombLog) {
    unsafe { pg_global::result(|| sift_rs_f1_tomb_walk_begin(w, t)) };
}
pub unsafe extern "C" fn sift_tomb_walk_next(w: *mut CSiftTombWalk) -> *mut CSiftTomb {
    unsafe { pg_global::result_out(ptr::null_mut(), |out| sift_rs_f1_tomb_walk_next(w, out)) }
}
pub unsafe extern "C" fn sift_tomb_walk_next_rec(
    w: *mut CSiftTombWalk,
    buf: *mut CSiftTomb,
    n: *mut u32,
) -> *mut CSiftTomb {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            sift_rs_f1_tomb_walk_next_rec(w, buf, n, out)
        })
    }
}
pub unsafe extern "C" fn sift_tomb_each_begin(
    e: *mut CSiftTombEach,
    t: *const CSiftTombLog,
    cxt: *mut sift_abi::HostMemCtx,
) {
    unsafe { pg_global::result(|| sift_rs_f1_tomb_each_begin(e, t, cxt)) };
}
pub unsafe extern "C" fn sift_tomb_each_next(
    e: *mut CSiftTombEach,
    n: *mut u32,
) -> *const CSiftTomb {
    unsafe { pg_global::result_out(ptr::null(), |out| sift_rs_f1_tomb_each_next(e, n, out)) }
}
