//! Direct C-ABI entrypoints for F1 store, freelist, dirchain, live repair, relocate,
//! space, and verify via `pg_rs_call`, eliminating 39 `SIFT_RS_CALL` trampolines from
//! `core_f1_store_ext_pg.c` and `core_f1_space_pg.c`.

use crate::maint_pg_ffi::vacuum::sift_vacuum_rewrite_cap;
use crate::r3_f1_ct_ffi::f1_shims::sift_f1c_dir_snap_info;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};

use crate::f1_tbl_dml_ffi::f1_store_ks::sift_rs_f1_dirchain_parts;
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_f1_ct_ffi::core_dirchain::{
    CSiftDirEntries, sift_rs_f1_dirchain_entries, sift_rs_f1_dirchain_load,
    sift_rs_f1_dirchain_read,
};
use crate::r3_f1_ct_ffi::core_dirchain_write::sift_rs_f1_dirchain_write;
use crate::r3_f1_ct_ffi::core_freelist::CFreePlan;
use crate::r3_f1_ct_ffi::core_freelist_ops::{
    sift_rs_f1_alloc_blocks, sift_rs_f1_alloc_blocks_below, sift_rs_f1_alloc_extent,
    sift_rs_f1_alloc_page, sift_rs_f1_prepare_free, sift_rs_f1_recycle,
    sift_rs_f1_store_tail_blocks, sift_rs_f1_store_truncate,
};
use crate::r3_f1_ct_ffi::core_inspect::sift_rs_f1_verify_run;
use crate::r3_f1_ct_ffi::core_live_repair::{
    CSiftLive, CSiftLiveAudit, CSiftLiveUnit, sift_rs_f1_live_audit, sift_rs_f1_live_repair,
};
use crate::r3_f1_ct_ffi::core_relocate::{sift_rs_f1_store_relocate, sift_rs_f1_store_shift};
use crate::r3_f1_ct_ffi::core_shrink_layout::sift_rs_f1_store_shrink;
use crate::r3_f1_ct_ffi::core_space_ops::{
    sift_rs_f1_buffer_above_shrink, sift_rs_f1_cut_released, sift_rs_f1_maint_shrink,
    sift_rs_f1_maint_truncate, sift_rs_f1_orphan_sweep, sift_rs_f1_report_fallback,
    sift_rs_f1_shrink_target, sift_rs_f1_space_budget, sift_rs_f1_space_rounds,
};
use crate::r3_f1_ct_ffi::core_store::{
    CSiftSbRange, sift_rs_f1_dir_corpus_stats, sift_rs_f1_dir_read_memo, sift_rs_f1_dir_reload,
    sift_rs_f1_dir_shared_sbs, sift_rs_f1_store_check_page, sift_rs_f1_store_meta_peek,
    sift_rs_f1_store_meta_upgrade_bm25_f21, sift_rs_f1_store_new_gen,
    sift_rs_f1_store_rekey_layout,
};
use crate::r3_f1_ct_ffi::{CSiftDirChain, CSiftDirPart, CSiftExtent, CSiftSegEntry};

/* ---- F1 Store & Freelist entrypoints ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn alloc_blocks(
    index: *mut c_void,
    metabuf: i32,
    want: u32,
    min: u32,
    got: *mut u32,
) -> u32 {
    let mut b = INVALID_BLOCK_NUMBER;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_alloc_blocks(index, metabuf, want, min, got, &mut b, eb)
        })
    };
    b
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn alloc_blocks_below(
    index: *mut c_void,
    metabuf: i32,
    want: u32,
    min: u32,
    limit: u32,
    got: *mut u32,
) -> u32 {
    let mut b = INVALID_BLOCK_NUMBER;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_alloc_blocks_below(index, metabuf, want, min, limit, got, &mut b, eb)
        })
    };
    b
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_alloc_extent(
    index: *mut c_void,
    nblocks: u32,
    ptype: u32,
    generation: u64,
    bufs: *mut i32,
) -> u32 {
    let mut b = INVALID_BLOCK_NUMBER;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_alloc_extent(index, nblocks, ptype as u16, generation, bufs, &mut b, eb)
        })
    };
    b
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_alloc_page(index: *mut c_void, ptype: u32, generation: u64) -> i32 {
    let mut b = INVALID_BUFFER;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_alloc_page(index, ptype as u16, generation, &mut b, eb)
        })
    };
    b
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn prepare_free(
    index: *mut c_void,
    metabuf: i32,
    release: *const CSiftExtent,
    nrelease: c_int,
    safexid: u64,
    plan: *mut CFreePlan,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_prepare_free(index, metabuf, release, nrelease, safexid, plan, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_recycle(index: *mut c_void) -> c_int {
    let mut r = 0;
    unsafe { pg_rs_call(index, |eb| sift_rs_f1_recycle(index, &mut r, eb)) };
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_tail_blocks(index: *mut c_void) -> u32 {
    let mut t = 0;
    unsafe { pg_rs_call(index, |eb| sift_rs_f1_store_tail_blocks(index, &mut t, eb)) };
    t
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_truncate(index: *mut c_void) -> u32 {
    let mut f = 0;
    unsafe { pg_rs_call(index, |eb| sift_rs_f1_store_truncate(index, &mut f, eb)) };
    f
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live_audit(
    l: *const CSiftLive,
    units: *const CSiftLiveUnit,
    nunits: u32,
    a: *mut CSiftLiveAudit,
) {
    let rel = unsafe { (*l).index };
    unsafe { pg_rs_call(rel, |eb| sift_rs_f1_live_audit(l, units, nunits, a, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_live_repair(
    l: *const CSiftLive,
    units: *const CSiftLiveUnit,
    nunits: u32,
    a: *mut CSiftLiveAudit,
) {
    let rel = unsafe { (*l).index };
    unsafe { pg_rs_call(rel, |eb| sift_rs_f1_live_repair(l, units, nunits, a, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dirchain_entries(
    index: *mut c_void,
    root: u32,
    version: u64,
) -> CSiftDirEntries {
    let mut e = unsafe { core::mem::zeroed::<CSiftDirEntries>() };
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_dirchain_entries(index, root, version, &mut e, eb)
        })
    };
    e
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dirchain_load(
    index: *mut c_void,
    root: u32,
    version: u64,
    segs: *mut *mut CSiftSegEntry,
    chain: *mut CSiftDirChain,
) -> c_int {
    let mut n = 0;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_dirchain_load(index, root, version, segs, chain, &mut n, eb)
        })
    };
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dirchain_read(
    index: *mut c_void,
    root: u32,
    version: u64,
    room: c_int,
    segs: *mut *mut CSiftSegEntry,
    chain: *mut CSiftDirChain,
) -> c_int {
    let mut n = 0;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_dirchain_read(
                index,
                root,
                version,
                room,
                ptr::null(),
                segs,
                chain,
                &mut n,
                eb,
            )
        })
    };
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dirchain_read_range(
    index: *mut c_void,
    root: u32,
    version: u64,
    keys: *const c_void,
    segs: *mut *mut CSiftSegEntry,
    chain: *mut CSiftDirChain,
) -> c_int {
    let mut n = 0;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_dirchain_read(index, root, version, 0, keys, segs, chain, &mut n, eb)
        })
    };
    n
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dirchain_parts(
    chain: *const CSiftDirChain,
    parts: *mut *mut CSiftDirPart,
) -> c_int {
    let c = unsafe { &*chain };
    unsafe { sift_rs_f1_dirchain_parts(c.leaf.cast(), c.nleaves, parts.cast()) }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_dirchain_write(
    index: *mut c_void,
    metabuf: i32,
    version: u64,
    old: *const CSiftDirChain,
    oldsegs: *const CSiftSegEntry,
    segs: *const CSiftSegEntry,
    n: c_int,
    parts: *const CSiftDirPart,
    nparts: c_int,
    below: u32,
    below_mode: u32,
    release: *mut CSiftExtent,
    nrelease: *mut c_int,
) -> u32 {
    let mut r = INVALID_BLOCK_NUMBER;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_dirchain_write(
                index,
                metabuf,
                version,
                old,
                oldsegs,
                segs,
                n,
                parts,
                nparts,
                below,
                below_mode as c_int,
                release,
                nrelease,
                &mut r,
                eb,
            )
        })
    };
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_read_memo(index: *mut c_void) -> *mut c_void {
    let mut s = ptr::null_mut();
    unsafe { pg_rs_call(index, |eb| sift_rs_f1_dir_read_memo(index, &mut s, eb)) };
    s
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_corpus_stats(
    index: *mut c_void,
    ndocs: *mut u64,
    sum_dl: *mut u64,
    seg_bytes: *mut u64,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_dir_corpus_stats(index, ndocs, sum_dl, seg_bytes, &mut ok, eb)
        })
    };
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_shared_sbs(
    snap: *const c_void,
    ranges_out: *mut *mut CSiftSbRange,
    nranges_out: *mut c_int,
    listed_out: *mut u64,
) -> u64 {
    let mut ndocs = 0u64;
    let mut sum_dl = 0u64;
    let mut nsegs = 0;
    let mut segs = ptr::null();
    unsafe { sift_f1c_dir_snap_info(snap, &mut ndocs, &mut sum_dl, &mut nsegs, &mut segs) };
    let mut sh = 0u64;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_dir_shared_sbs(
                segs,
                nsegs,
                ranges_out,
                nranges_out,
                listed_out,
                &mut sh,
                eb,
            )
        })
    };
    sh
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_check_page(
    index: *mut c_void,
    buf: i32,
    ptype: u32,
    generation: u64,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_store_check_page(index, buf, ptype as u16, generation, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_reload(
    index: *mut c_void,
    slot: *mut *mut c_void,
    cxt: *mut HostMemCtx,
) {
    unsafe { pg_rs_call(index, |eb| sift_rs_f1_dir_reload(index, slot, cxt, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_meta_peek(
    index: *mut c_void,
    hash: *mut u32,
    flags: *mut u32,
) -> bool {
    let mut w = false;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_store_meta_peek(index, hash, flags, &mut w, eb)
        })
    };
    w
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_meta_upgrade_bm25_f21(index: *mut c_void) -> bool {
    let mut c = false;
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_store_meta_upgrade_bm25_f21(index, &mut c, eb)
        })
    };
    c
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_rekey_layout(index: *mut c_void, hash: u32) {
    unsafe { pg_rs_call(index, |eb| sift_rs_f1_store_rekey_layout(index, hash, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_new_gen(index: *mut c_void) -> u64 {
    let mut g = 0;
    unsafe { pg_rs_call(index, |eb| sift_rs_f1_store_new_gen(index, &mut g, eb)) };
    g
}

/* ---- F1 Space, Relocate, and Verify entrypoints ---- */

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_store_relocate(
    rel: *mut c_void,
    wt: *mut c_void,
    entry: *const CSiftSegEntry,
    old: *const CSiftExtent,
    n: c_int,
    limit: u32,
    budget: u64,
    entry_new: *mut CSiftSegEntry,
    relocate_page: *const c_void,
) -> u64 {
    let mut w = 0u64;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f1_store_relocate(
                rel,
                wt,
                entry,
                old,
                n,
                limit,
                budget,
                entry_new,
                relocate_page,
                &mut w,
                eb,
            )
        })
    };
    w
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_shift(
    rel: *mut c_void,
    wt: *mut c_void,
    entry: *const CSiftSegEntry,
    budget: u64,
    entry_new: *mut CSiftSegEntry,
    release: *mut *mut CSiftExtent,
    nrelease: *mut c_int,
) -> u64 {
    let mut w = 0u64;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f1_store_shift(
                rel, wt, entry, budget, entry_new, release, nrelease, &mut w, eb,
            )
        })
    };
    w
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_store_shrink(
    rel: *mut c_void,
    wt: *mut c_void,
    entry: *const CSiftSegEntry,
    keep: u32,
    budget: u64,
    entry_new: *mut CSiftSegEntry,
    release: *mut *mut CSiftExtent,
    nrelease: *mut c_int,
) -> u64 {
    let mut w = 0u64;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f1_store_shrink(
                rel, wt, entry, keep, budget, entry_new, release, nrelease, &mut w, eb,
            )
        })
    };
    w
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_orphan_sweep(index: *mut c_void) -> i64 {
    let mut f = 0;
    unsafe { pg_rs_call(index, |eb| sift_rs_f1_orphan_sweep(index, &mut f, eb)) };
    f
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_report_fallback(
    index: *mut c_void,
    elevel: c_int,
    moved: u64,
    freed: u32,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_report_fallback(index, elevel, moved, freed, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_truncate(index: *mut c_void, elevel: c_int) {
    unsafe { pg_rs_call(index, |eb| sift_rs_f1_maint_truncate(index, elevel, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_shrink_target(rel: *mut c_void, movable: *mut i64) -> u32 {
    let mut k = 0;
    unsafe { pg_rs_call(rel, |eb| sift_rs_f1_shrink_target(rel, movable, &mut k, eb)) };
    k
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_buffer_above_shrink(rel: *mut c_void) -> bool {
    let mut a = false;
    unsafe { pg_rs_call(rel, |eb| sift_rs_f1_buffer_above_shrink(rel, &mut a, eb)) };
    a
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_shrink(rel: *mut c_void, elevel: c_int) -> u64 {
    let mut t = 0;
    unsafe { pg_rs_call(rel, |eb| sift_rs_f1_maint_shrink(rel, elevel, &mut t, eb)) };
    t
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_space_budget(
    rel: *mut c_void,
    relocate_page: *const c_void,
    elevel: c_int,
    budget: u64,
) -> u32 {
    let mut f = 0;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f1_space_budget(rel, relocate_page, elevel, budget, &mut f, eb)
        })
    };
    f
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_space(
    rel: *mut c_void,
    relocate_page: *const c_void,
    elevel: c_int,
) {
    let cap = unsafe { sift_vacuum_rewrite_cap() };
    let mut f = 0;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f1_space_budget(rel, relocate_page, elevel, cap, &mut f, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_cut_released(rel: *mut c_void, elevel: c_int) -> u32 {
    let mut f = 0;
    unsafe { pg_rs_call(rel, |eb| sift_rs_f1_cut_released(rel, elevel, &mut f, eb)) };
    f
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_space_rounds(
    rel: *mut c_void,
    relocate_page: *const c_void,
    elevel: c_int,
    budget: u64,
) {
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f1_space_rounds(rel, relocate_page, elevel, budget, eb)
        })
    };
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f1_verify_run(
    ck: *mut c_void,
    index: *mut c_void,
    heapallindexed: bool,
    ops: *const c_void,
    ctx: *mut c_void,
    snap_p: *mut *mut c_void,
    seg_p: *mut *const CSiftSegEntry,
    cxt_out: *mut *mut c_void,
    snap_out: *mut *mut c_void,
    errctx: *mut c_void,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_verify_run(
                ck,
                index,
                heapallindexed,
                ops,
                ctx,
                snap_p,
                seg_p,
                cxt_out,
                snap_out,
                errctx,
                eb,
            )
        })
    };
}
