//! Direct C-ABI entrypoints for F1 write-buffer lanes and tombstone logs via `pg_rs_call`,
//! eliminating 40 `SIFT_RS_CALL` trampolines from `core_f1_lane_tomb_pg.c` and
//! `core_f1_lane_tomb_ext_pg.c`.

use crate::r3_f1_ct_ffi::f1_shims::sift_f1lt_stats_add;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::ffi::CItemPointerData;

use crate::r3_core_ffi::pg_rs_call;
use crate::r3_f1_ct_ffi::core_lane::{
    sift_rs_f1_blocks_to_extents, sift_rs_f1_lane_blocks, sift_rs_f1_lane_flag_chains,
    sift_rs_f1_lane_refresh, sift_rs_f1_lane_seal_open, sift_rs_f1_lane_verify,
};
use crate::r3_f1_ct_ffi::core_tomb::CSiftTomb;
use crate::r3_f1_ct_ffi::core_tomb_abi::{
    CSiftTombEach, CSiftTombKeyWalk, CSiftTombLog, CSiftTombMemo, CSiftTombWalk,
};
use crate::r3_f1_ct_ffi::core_tomb_iter::{
    sift_rs_f1_dv_next, sift_rs_f1_tomb_each_begin, sift_rs_f1_tomb_each_next,
    sift_rs_f1_tomb_key_begin, sift_rs_f1_tomb_key_next, sift_rs_f1_tomb_walk_begin,
    sift_rs_f1_tomb_walk_next, sift_rs_f1_tomb_walk_next_rec,
};
use crate::r3_f1_ct_ffi::core_tomb_journal::{
    CSiftJournalWalk, CSiftLaneIter, sift_rs_f1_journal_begin, sift_rs_f1_journal_next,
    sift_rs_f1_lane_bulkdelete, sift_rs_f1_lane_iter_init, sift_rs_f1_lane_iter_next,
};
use crate::r3_f1_ct_ffi::core_tomb_runtime::{
    sift_rs_f1_tomb_any, sift_rs_f1_tomb_find, sift_rs_f1_tomb_flatten,
    sift_rs_f1_tomb_hot_offsets, sift_rs_f1_tomb_hot_pred, sift_rs_f1_tomb_sync,
    sift_rs_f1_tomb_sync_hdr,
};
use crate::r3_f1_ct_ffi::core_tomb_verdict::{
    sift_rs_f1_tomb_deleted_blocks, sift_rs_f1_tomb_deleted_in, sift_rs_f1_tomb_deleted_offsets,
    sift_rs_f1_tomb_deletes, sift_rs_f1_tomb_verdict, sift_rs_f1_xid_state,
};
use crate::r3_f1_ct_ffi::{CSiftExtent, CSiftSegEntry};

/* ---- F1 Lane entrypoints ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lane_iter_init(
    it: *mut CSiftLaneIter,
    index: *mut c_void,
    entry: *const CSiftSegEntry,
) {
    unsafe { pg_rs_call(index, |eb| sift_rs_f1_lane_iter_init(it, index, entry, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lane_iter_next(
    it: *mut CSiftLaneIter,
    dst: *mut u8,
    hdrsize: usize,
) -> bool {
    let mut ok = false;
    let rel = unsafe { (*it).index };
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f1_lane_iter_next(it, dst, hdrsize, &mut ok, eb)
        })
    };
    ok
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_lane_bulkdelete(
    index: *mut c_void,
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
    let mut live = 0i64;
    let mut removed = 0i64;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_lane_bulkdelete(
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
                &mut live,
                &mut removed,
                eb,
            )
        });
        sift_f1lt_stats_add(stats, live, removed);
    }
    removed
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lane_flag_sealed(index: *mut c_void, entry: *const CSiftSegEntry) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_lane_flag_chains(index, entry, false, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lane_flag_sealed_pages(
    index: *mut c_void,
    entry: *const CSiftSegEntry,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_lane_flag_chains(index, entry, true, eb)
        })
    };
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_lane_seal(
    index: *mut c_void,
    force: bool,
    hdrsize: usize,
    format: u16,
    flags: u16,
    limit: u32,
    has_records: *const c_void,
) -> u64 {
    let mut g = 0u64;
    unsafe {
        pg_rs_call(index, |eb| {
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
                &mut g,
                eb,
            )
        })
    };
    g
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_lane_seal_ex(
    index: *mut c_void,
    force: bool,
    hdrsize: usize,
    format: u16,
    flags: u16,
    limit: u32,
    has_records: *const c_void,
    sealed_out: *mut CSiftSegEntry,
) -> u64 {
    let mut g = 0u64;
    unsafe {
        pg_rs_call(index, |eb| {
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
                &mut g,
                eb,
            )
        })
    };
    g
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lane_rotate(
    index: *mut c_void,
    hdrsize: usize,
    format: u16,
    flags: u16,
) -> u64 {
    let mut g = 0u64;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_lane_seal_open(
                index,
                true,
                true,
                hdrsize,
                format,
                flags,
                0,
                ptr::null(),
                ptr::null_mut(),
                &mut g,
                eb,
            )
        })
    };
    g
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lane_rotate_ex(
    index: *mut c_void,
    hdrsize: usize,
    format: u16,
    flags: u16,
    sealed_out: *mut CSiftSegEntry,
) -> u64 {
    let mut g = 0u64;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_lane_seal_open(
                index,
                true,
                true,
                hdrsize,
                format,
                flags,
                0,
                ptr::null(),
                sealed_out,
                &mut g,
                eb,
            )
        })
    };
    g
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_lane_refresh(
    index: *mut c_void,
    hash: u32,
    what: *const c_char,
    hdrsize: usize,
    format: u16,
    flags: u16,
    make_room: *const c_void,
    gen_out: *mut u64,
    hdr_blk_out: *mut u32,
    seg_format_out: *mut u16,
    tail_out: *mut u32,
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lane_blocks(
    index: *mut c_void,
    entry: *const CSiftSegEntry,
    n: *mut c_int,
) -> *mut u32 {
    let mut b = ptr::null_mut();
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_lane_blocks(index, entry, n, &mut b, eb)
        })
    };
    b
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_blocks_to_extents(
    blks: *mut u32,
    nb: c_int,
    header: u32,
    n: *mut c_int,
) -> *mut CSiftExtent {
    let mut e = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_blocks_to_extents(blks, nb, header, n, &mut e, eb)
        })
    };
    e
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lane_extents(
    index: *mut c_void,
    entry: *const CSiftSegEntry,
    n: *mut c_int,
) -> *mut CSiftExtent {
    let mut nb = 0;
    let mut blks = ptr::null_mut();
    let mut ext = ptr::null_mut();
    let hdr = unsafe { (*entry).header_blk };
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_lane_blocks(index, entry, &mut nb, &mut blks, eb)
        });
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_blocks_to_extents(blks, nb, hdr, n, &mut ext, eb)
        });
    }
    ext
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lane_verify(
    index: *mut c_void,
    entry: *const CSiftSegEntry,
    hdrsize: usize,
    check: *const c_void,
    arg: *mut c_void,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_lane_verify(index, entry, hdrsize, check, arg, eb)
        })
    };
}

/* ---- F1 Tombstone & Journal entrypoints ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tomb_flatten(t: *mut CSiftTombLog) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_f1_tomb_flatten(t, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_sync(rel: *mut c_void, t: *mut CSiftTombLog) {
    let dir = unsafe { *(*t).dir };
    unsafe { pg_rs_call(rel, |eb| sift_rs_f1_tomb_sync(rel, t, dir, false, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_sync_header(rel: *mut c_void, t: *mut CSiftTombLog) {
    let dir = unsafe { *(*t).dir };
    unsafe { pg_rs_call(rel, |eb| sift_rs_f1_tomb_sync_hdr(rel, t, dir, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_sync_at(
    rel: *mut c_void,
    t: *mut CSiftTombLog,
    dir: *const c_void,
) {
    unsafe { pg_rs_call(rel, |eb| sift_rs_f1_tomb_sync(rel, t, dir, false, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_sync_all(rel: *mut c_void, t: *mut CSiftTombLog) {
    let dir = unsafe { *(*t).dir };
    unsafe { pg_rs_call(rel, |eb| sift_rs_f1_tomb_sync(rel, t, dir, true, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_find(
    t: *const CSiftTombLog,
    key: u64,
    n: *mut c_int,
) -> *const CSiftTomb {
    let mut res = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_tomb_find(t, key, n, &mut res, eb)
        })
    };
    res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_any(t: *const CSiftTombLog, lo: u64, hi: u64) -> bool {
    let mut ok = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_tomb_any(t, lo, hi, &mut ok, eb)
        })
    };
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_hot_pred(
    t: *const CSiftTombLog,
    key: u64,
    pred: *mut u64,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_tomb_hot_pred(t, key, pred, &mut ok, eb)
        })
    };
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_hot_offsets(
    rel: *mut c_void,
    t: *const CSiftTombLog,
    block: u32,
    pos: *mut u32,
    mask: *mut u64,
) {
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f1_tomb_hot_offsets(rel, t, block, pos, mask, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_xid_state(xid: u32) -> u32 {
    let mut out = 0;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_xid_state(xid, &mut out, eb)
        })
    };
    out as u32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_verdict(snap: *const c_void, e: *const CSiftTomb) -> u32 {
    let mut out = 0;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_tomb_verdict(snap, e, &mut out, eb)
        })
    };
    out as u32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_deletes(snap: *mut c_void, e: *const CSiftTomb) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_tomb_deletes(snap, e, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_deleted_blocks(
    t: *const CSiftTombLog,
    snap: *mut c_void,
    first: u32,
    nblocks: u32,
    mask: *mut u64,
    memo: *mut CSiftTombMemo,
) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_tomb_deleted_blocks(t, snap, first, nblocks, mask, memo, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_deleted_in(
    t: *const CSiftTombLog,
    snap: *mut c_void,
    first: u32,
    nblocks: u32,
    pages: *const u64,
    memo: *mut CSiftTombMemo,
) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_tomb_deleted_in(t, snap, first, nblocks, pages, memo, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_deleted_offsets(
    rel: *mut c_void,
    t: *const CSiftTombLog,
    snap: *mut c_void,
    block: u32,
    budget: u32,
    mask: *mut u64,
    memo: *mut CSiftTombMemo,
) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f1_tomb_deleted_offsets(rel, t, snap, block, budget, mask, memo, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_key_begin(
    w: *mut CSiftTombKeyWalk,
    t: *const CSiftTombLog,
    key: u64,
    cxt: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_tomb_key_begin(w, t, key, cxt, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_key_next(w: *mut CSiftTombKeyWalk) -> *const CSiftTomb {
    let mut out = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_tomb_key_next(w, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_walk_begin(w: *mut CSiftTombWalk, t: *mut CSiftTombLog) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_f1_tomb_walk_begin(w, t, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_walk_next(w: *mut CSiftTombWalk) -> *mut CSiftTomb {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_tomb_walk_next(w, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_walk_next_rec(
    w: *mut CSiftTombWalk,
    buf: *mut CSiftTomb,
    n: *mut u32,
) -> *mut CSiftTomb {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_tomb_walk_next_rec(w, buf, n, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_each_begin(
    e: *mut CSiftTombEach,
    t: *const CSiftTombLog,
    cxt: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_tomb_each_begin(e, t, cxt, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_each_next(
    e: *mut CSiftTombEach,
    n: *mut u32,
) -> *const CSiftTomb {
    let mut out = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_tomb_each_next(e, n, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_next(w: *mut CSiftTombKeyWalk, r: *mut c_void) -> bool {
    let mut out = false;
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_f1_dv_next(w, r, &mut out, eb)) };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_journal_begin(
    rel: *mut c_void,
    log: *mut CSiftTombLog,
    xmin: u32,
    tag_bits: *const u64,
    cx: *mut c_void,
) -> *mut CSiftJournalWalk {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f1_journal_begin(rel, log, xmin, tag_bits, cx, &mut out, eb)
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_journal_next(w: *mut CSiftJournalWalk) -> *const CSiftTomb {
    let mut out = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_journal_next(w, &mut out, eb)
        })
    };
    out
}
