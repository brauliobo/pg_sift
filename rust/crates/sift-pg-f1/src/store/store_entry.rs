//! Direct C-ABI entrypoints for F1 store, freelist, dirchain, live repair, relocate,
//! space, and verify via `pg_rs_call`, eliminating 39 `SIFT_RS_CALL` trampolines from
//! `core_f1_store_ext_pg.c` and `core_f1_space_pg.c`.

use crate::host::sift_vacuum_rewrite_cap;
use crate::store::shims::sift_f1c_dir_snap_info;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_rs_call_out;

use sift_abi::HostMemCtx;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};

use crate::dml::store_ks::sift_rs_f1_dirchain_parts;
use crate::lane::live_repair::{
    CSiftLive, CSiftLiveAudit, CSiftLiveUnit, sift_rs_f1_live_audit, sift_rs_f1_live_repair,
};
use crate::store::dirchain::{
    CSiftDirEntries, sift_rs_f1_dirchain_entries, sift_rs_f1_dirchain_load,
    sift_rs_f1_dirchain_read,
};
use crate::store::dirchain_write::sift_rs_f1_dirchain_write;
use crate::store::freelist::CFreePlan;
use crate::store::freelist_ops::{
    sift_rs_f1_alloc_blocks, sift_rs_f1_alloc_blocks_below, sift_rs_f1_alloc_extent,
    sift_rs_f1_alloc_page, sift_rs_f1_prepare_free, sift_rs_f1_recycle,
    sift_rs_f1_store_tail_blocks, sift_rs_f1_store_truncate,
};
use crate::store::inspect::sift_rs_f1_verify_run;
use crate::store::relocate::{sift_rs_f1_store_relocate, sift_rs_f1_store_shift};
use crate::store::shrink_layout::sift_rs_f1_store_shrink;
use crate::store::space_ops::{
    sift_rs_f1_buffer_above_shrink, sift_rs_f1_cut_released, sift_rs_f1_maint_shrink,
    sift_rs_f1_maint_truncate, sift_rs_f1_orphan_sweep, sift_rs_f1_report_fallback,
    sift_rs_f1_shrink_target, sift_rs_f1_space_budget, sift_rs_f1_space_rounds,
};
use crate::store::store::{
    CSiftSbRange, sift_rs_f1_dir_corpus_stats, sift_rs_f1_dir_read_memo, sift_rs_f1_dir_reload,
    sift_rs_f1_dir_shared_sbs, sift_rs_f1_store_check_page, sift_rs_f1_store_meta_peek,
    sift_rs_f1_store_meta_upgrade_bm25_f21, sift_rs_f1_store_new_gen,
    sift_rs_f1_store_rekey_layout,
};
use crate::store::types::{CSiftDirChain, CSiftDirPart, CSiftExtent, CSiftSegEntry};
use sift_pg_base::pg::frame::pg_rs_call;

/* ---- F1 Store & Freelist entrypoints ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn alloc_blocks(
    index: *mut c_void,
    metabuf: i32,
    want: u32,
    min: u32,
    got: *mut u32,
) -> u32 {
    unsafe {
        pg_rs_call_out(index, INVALID_BLOCK_NUMBER, |b, eb| {
            sift_rs_f1_alloc_blocks(index, metabuf, want, min, got, b, eb)
        })
    }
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
    unsafe {
        pg_rs_call_out(index, INVALID_BLOCK_NUMBER, |b, eb| {
            sift_rs_f1_alloc_blocks_below(index, metabuf, want, min, limit, got, b, eb)
        })
    }
}

pub unsafe fn sift_alloc_extent(
    index: *mut c_void,
    nblocks: u32,
    ptype: u32,
    generation: u64,
    bufs: *mut i32,
) -> u32 {
    unsafe {
        pg_rs_call_out(index, INVALID_BLOCK_NUMBER, |b, eb| {
            sift_rs_f1_alloc_extent(index, nblocks, ptype as u16, generation, bufs, b, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_alloc_page(index: *mut c_void, ptype: u32, generation: u64) -> i32 {
    unsafe {
        pg_rs_call_out(index, INVALID_BUFFER, |b, eb| {
            sift_rs_f1_alloc_page(index, ptype as u16, generation, b, eb)
        })
    }
}

pub unsafe fn prepare_free(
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
    unsafe { pg_rs_call_out(index, 0, |r, eb| sift_rs_f1_recycle(index, r, eb)) }
}

pub unsafe fn sift_store_tail_blocks(index: *mut c_void) -> u32 {
    unsafe { pg_rs_call_out(index, 0, |t, eb| sift_rs_f1_store_tail_blocks(index, t, eb)) }
}

pub unsafe fn sift_store_truncate(index: *mut c_void) -> u32 {
    unsafe { pg_rs_call_out(index, 0, |f, eb| sift_rs_f1_store_truncate(index, f, eb)) }
}

pub unsafe fn sift_live_audit(
    l: *const CSiftLive,
    units: *const CSiftLiveUnit,
    nunits: u32,
    a: *mut CSiftLiveAudit,
) {
    let rel = unsafe { (*l).index };
    unsafe { pg_rs_call(rel, |eb| sift_rs_f1_live_audit(l, units, nunits, a, eb)) };
}

pub unsafe fn sift_live_repair(
    l: *const CSiftLive,
    units: *const CSiftLiveUnit,
    nunits: u32,
    a: *mut CSiftLiveAudit,
) {
    let rel = unsafe { (*l).index };
    unsafe { pg_rs_call(rel, |eb| sift_rs_f1_live_repair(l, units, nunits, a, eb)) };
}

pub unsafe fn sift_dirchain_entries(
    index: *mut c_void,
    root: u32,
    version: u64,
) -> CSiftDirEntries {
    unsafe {
        pg_rs_call_out(index, core::mem::zeroed::<CSiftDirEntries>(), |e, eb| {
            sift_rs_f1_dirchain_entries(index, root, version, e, eb)
        })
    }
}

pub unsafe fn sift_dirchain_load(
    index: *mut c_void,
    root: u32,
    version: u64,
    segs: *mut *mut CSiftSegEntry,
    chain: *mut CSiftDirChain,
) -> c_int {
    unsafe {
        pg_rs_call_out(index, 0, |n, eb| {
            sift_rs_f1_dirchain_load(index, root, version, segs, chain, n, eb)
        })
    }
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
    unsafe {
        pg_rs_call_out(index, 0, |n, eb| {
            sift_rs_f1_dirchain_read(index, root, version, room, ptr::null(), segs, chain, n, eb)
        })
    }
}

pub unsafe fn sift_dirchain_read_range(
    index: *mut c_void,
    root: u32,
    version: u64,
    keys: *const c_void,
    segs: *mut *mut CSiftSegEntry,
    chain: *mut CSiftDirChain,
) -> c_int {
    unsafe {
        pg_rs_call_out(index, 0, |n, eb| {
            sift_rs_f1_dirchain_read(index, root, version, 0, keys, segs, chain, n, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dirchain_parts(
    chain: *const CSiftDirChain,
    parts: *mut *mut CSiftDirPart,
) -> c_int {
    let c = unsafe { &*chain };
    unsafe { sift_rs_f1_dirchain_parts(c.leaf.cast(), c.nleaves, parts.cast()) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_dirchain_write(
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
    unsafe {
        pg_rs_call_out(index, INVALID_BLOCK_NUMBER, |r, eb| {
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
                r,
                eb,
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_read_memo(index: *mut c_void) -> *mut c_void {
    unsafe {
        pg_rs_call_out(index, ptr::null_mut(), |s, eb| {
            sift_rs_f1_dir_read_memo(index, s, eb)
        })
    }
}

pub unsafe extern "C" fn sift_dir_corpus_stats(
    index: *mut c_void,
    ndocs: *mut u64,
    sum_dl: *mut u64,
    seg_bytes: *mut u64,
) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |ok, eb| {
            sift_rs_f1_dir_corpus_stats(index, ndocs, sum_dl, seg_bytes, ok, eb)
        })
    }
}

pub unsafe fn sift_dir_shared_sbs(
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

pub unsafe fn sift_dir_reload(index: *mut c_void, slot: *mut *mut c_void, cxt: *mut HostMemCtx) {
    unsafe { pg_rs_call(index, |eb| sift_rs_f1_dir_reload(index, slot, cxt, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_meta_peek(
    index: *mut c_void,
    hash: *mut u32,
    flags: *mut u32,
) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |w, eb| {
            sift_rs_f1_store_meta_peek(index, hash, flags, w, eb)
        })
    }
}

pub unsafe extern "C" fn sift_store_meta_upgrade_bm25_f21(index: *mut c_void) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |c, eb| {
            sift_rs_f1_store_meta_upgrade_bm25_f21(index, c, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_rekey_layout(index: *mut c_void, hash: u32) {
    unsafe { pg_rs_call(index, |eb| sift_rs_f1_store_rekey_layout(index, hash, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_new_gen(index: *mut c_void) -> u64 {
    unsafe { pg_rs_call_out(index, 0, |g, eb| sift_rs_f1_store_new_gen(index, g, eb)) }
}

/* ---- F1 Space, Relocate, and Verify entrypoints ---- */

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_store_relocate(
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
    unsafe {
        pg_rs_call_out(rel, 0u64, |w, eb| {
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
                w,
                eb,
            )
        })
    }
}

pub unsafe fn sift_store_shift(
    rel: *mut c_void,
    wt: *mut c_void,
    entry: *const CSiftSegEntry,
    budget: u64,
    entry_new: *mut CSiftSegEntry,
    release: *mut *mut CSiftExtent,
    nrelease: *mut c_int,
) -> u64 {
    unsafe {
        pg_rs_call_out(rel, 0u64, |w, eb| {
            sift_rs_f1_store_shift(rel, wt, entry, budget, entry_new, release, nrelease, w, eb)
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_store_shrink(
    rel: *mut c_void,
    wt: *mut c_void,
    entry: *const CSiftSegEntry,
    keep: u32,
    budget: u64,
    entry_new: *mut CSiftSegEntry,
    release: *mut *mut CSiftExtent,
    nrelease: *mut c_int,
) -> u64 {
    unsafe {
        pg_rs_call_out(rel, 0u64, |w, eb| {
            sift_rs_f1_store_shrink(
                rel, wt, entry, keep, budget, entry_new, release, nrelease, w, eb,
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_orphan_sweep(index: *mut c_void) -> i64 {
    unsafe { pg_rs_call_out(index, 0, |f, eb| sift_rs_f1_orphan_sweep(index, f, eb)) }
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

pub unsafe fn sift_maint_truncate(index: *mut c_void, elevel: c_int) {
    unsafe { pg_rs_call(index, |eb| sift_rs_f1_maint_truncate(index, elevel, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_shrink_target(rel: *mut c_void, movable: *mut i64) -> u32 {
    unsafe {
        pg_rs_call_out(rel, 0, |k, eb| {
            sift_rs_f1_shrink_target(rel, movable, k, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_buffer_above_shrink(rel: *mut c_void) -> bool {
    unsafe {
        pg_rs_call_out(rel, false, |a, eb| {
            sift_rs_f1_buffer_above_shrink(rel, a, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_shrink(rel: *mut c_void, elevel: c_int) -> u64 {
    unsafe { pg_rs_call_out(rel, 0, |t, eb| sift_rs_f1_maint_shrink(rel, elevel, t, eb)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_space_budget(
    rel: *mut c_void,
    relocate_page: *const c_void,
    elevel: c_int,
    budget: u64,
) -> u32 {
    unsafe {
        pg_rs_call_out(rel, 0, |f, eb| {
            sift_rs_f1_space_budget(rel, relocate_page, elevel, budget, f, eb)
        })
    }
}

pub unsafe fn sift_maint_space(rel: *mut c_void, relocate_page: *const c_void, elevel: c_int) {
    let cap = sift_vacuum_rewrite_cap();
    let mut f = 0;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f1_space_budget(rel, relocate_page, elevel, cap, &mut f, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_maint_cut_released(rel: *mut c_void, elevel: c_int) -> u32 {
    unsafe { pg_rs_call_out(rel, 0, |f, eb| sift_rs_f1_cut_released(rel, elevel, f, eb)) }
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
