use crate::dml::store_ks::sift_rs_f1_dirchain_parts;
use crate::store::dirchain::{SiftRsF1DirchainReadArgs, sift_rs_f1_dirchain_read};
use crate::store::freelist_ops::{
    sift_rs_f1_alloc_blocks, sift_rs_f1_alloc_blocks_below, sift_rs_f1_alloc_page,
    sift_rs_f1_recycle,
};
use crate::store::inspect::{SiftRsF1VerifyRunArgs, sift_rs_f1_verify_run};
use crate::store::space_ops::{
    sift_rs_f1_buffer_above_shrink, sift_rs_f1_cut_released, sift_rs_f1_maint_shrink,
    sift_rs_f1_orphan_sweep, sift_rs_f1_report_fallback, sift_rs_f1_shrink_target,
    sift_rs_f1_space_budget, sift_rs_f1_space_rounds,
};
use crate::store::store::{
    sift_rs_f1_dir_corpus_stats, sift_rs_f1_dir_read_memo, sift_rs_f1_dir_reload,
    sift_rs_f1_store_check_page, sift_rs_f1_store_meta_peek,
    sift_rs_f1_store_meta_upgrade_bm25_f21, sift_rs_f1_store_new_gen,
    sift_rs_f1_store_rekey_layout,
};
use crate::store::types::{CSiftDirChain, CSiftDirPart, CSiftSegEntry};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftDirSnapshot;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::pg::frame::{pg_result, pg_result_out, pg_rs_call, pg_rs_call_out};
/* ---- F1 Store & Freelist entrypoints ---- */
pub unsafe extern "C" fn alloc_blocks(
    index: *mut HostRel,
    metabuf: i32,
    want: u32,
    min: u32,
    got: *mut u32,
) -> u32 {
    unsafe {
        pg_result_out(index, INVALID_BLOCK_NUMBER, |b| {
            sift_rs_f1_alloc_blocks(index, metabuf, want, min, got, b)
        })
    }
}
pub unsafe extern "C" fn alloc_blocks_below(
    index: *mut HostRel,
    metabuf: i32,
    want: u32,
    min: u32,
    limit: u32,
    got: *mut u32,
) -> u32 {
    unsafe {
        pg_result_out(index, INVALID_BLOCK_NUMBER, |b| {
            sift_rs_f1_alloc_blocks_below(index, metabuf, want, min, limit, got, b)
        })
    }
}
pub unsafe fn sift_alloc_page(index: *mut HostRel, ptype: u32, generation: u64) -> i32 {
    unsafe {
        pg_rs_call_out(index, INVALID_BUFFER, |b, eb| {
            sift_rs_f1_alloc_page(index, ptype as u16, generation, b, eb)
        })
    }
}
pub unsafe extern "C" fn sift_recycle(index: *mut HostRel) -> c_int {
    unsafe { sift_pg_base::pg::frame::pg_result_out(index, 0, |r| sift_rs_f1_recycle(index, r)) }
}
pub unsafe extern "C" fn sift_dirchain_read(
    index: *mut HostRel,
    root: u32,
    version: u64,
    room: c_int,
    segs: *mut *mut CSiftSegEntry,
    chain: *mut CSiftDirChain,
) -> c_int {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, 0, |n| {
            sift_rs_f1_dirchain_read(SiftRsF1DirchainReadArgs {
                index,
                root,
                version,
                room,
                keys: ptr::null(),
                segs_out: segs,
                chain_out: chain,
                n_out: n,
            })
        })
    }
}
pub unsafe extern "C" fn sift_dirchain_parts(
    chain: *const CSiftDirChain,
    parts: *mut *mut CSiftDirPart,
) -> c_int {
    unsafe {
        let c = &*chain;
        sift_rs_f1_dirchain_parts(c.leaf, c.nleaves, parts)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_read_memo(index: *mut HostRel) -> *mut SiftDirSnapshot {
    unsafe {
        pg_result_out(index, ptr::null_mut(), |s| {
            sift_rs_f1_dir_read_memo(index, s)
        })
        .cast()
    }
}
pub unsafe fn sift_dir_corpus_stats(
    index: *mut HostRel,
    ndocs: *mut u64,
    sum_dl: *mut u64,
    seg_bytes: *mut u64,
) -> bool {
    unsafe {
        pg_result_out(index, false, |ok| {
            sift_rs_f1_dir_corpus_stats(index, ndocs, sum_dl, seg_bytes, ok)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_check_page(
    index: *mut HostRel,
    buf: i32,
    ptype: u32,
    generation: u64,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || {
            sift_rs_f1_store_check_page(index, buf, ptype as u16, generation)
        })
    };
}
pub unsafe fn sift_dir_reload(index: *mut HostRel, slot: *mut *mut c_void, cxt: *mut HostMemCtx) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(index, || sift_rs_f1_dir_reload(index, slot, cxt))
    };
}
pub unsafe extern "C" fn sift_store_meta_peek(
    index: *mut HostRel,
    hash: *mut u32,
    flags: *mut u32,
) -> bool {
    unsafe {
        pg_result_out(index, false, |w| {
            sift_rs_f1_store_meta_peek(index, hash, flags, w)
        })
    }
}
pub unsafe fn sift_store_meta_upgrade_bm25_f21(index: *mut HostRel) -> bool {
    unsafe {
        pg_result_out(index, false, |c| {
            sift_rs_f1_store_meta_upgrade_bm25_f21(index, c)
        })
    }
}
pub unsafe extern "C" fn sift_store_rekey_layout(index: *mut HostRel, hash: u32) {
    unsafe { pg_result(index, || sift_rs_f1_store_rekey_layout(index, hash)) };
}
pub unsafe extern "C" fn sift_store_new_gen(index: *mut HostRel) -> u64 {
    unsafe { pg_rs_call_out(index, 0, |g, eb| sift_rs_f1_store_new_gen(index, g, eb)) }
}
/* ---- F1 Space, Relocate, and Verify entrypoints ---- */
pub unsafe extern "C" fn sift_maint_orphan_sweep(index: *mut HostRel) -> i64 {
    unsafe { pg_rs_call_out(index, 0, |f, eb| sift_rs_f1_orphan_sweep(index, f, eb)) }
}
pub unsafe extern "C" fn sift_maint_report_fallback(
    index: *mut HostRel,
    elevel: c_int,
    moved: u64,
    freed: u32,
) {
    unsafe {
        pg_result(index, || {
            sift_rs_f1_report_fallback(index, elevel, moved, freed)
        })
    };
}
pub unsafe extern "C" fn sift_maint_shrink_target(rel: *mut HostRel, movable: *mut i64) -> u32 {
    unsafe { pg_result_out(rel, 0, |k| sift_rs_f1_shrink_target(rel, movable, k)) }
}
pub unsafe extern "C" fn sift_maint_buffer_above_shrink(rel: *mut HostRel) -> bool {
    unsafe { pg_result_out(rel, false, |a| sift_rs_f1_buffer_above_shrink(rel, a)) }
}
pub unsafe extern "C" fn sift_maint_shrink(rel: *mut HostRel, elevel: c_int) -> u64 {
    unsafe { pg_result_out(rel, 0, |t| sift_rs_f1_maint_shrink(rel, elevel, t)) }
}
pub unsafe extern "C" fn sift_maint_space_budget(
    rel: *mut HostRel,
    relocate_page: *const c_void,
    elevel: c_int,
    budget: u64,
) -> u32 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, 0, |f| {
            sift_rs_f1_space_budget(rel, relocate_page, elevel, budget, f)
        })
    }
}
pub unsafe extern "C" fn sift_maint_cut_released(rel: *mut HostRel, elevel: c_int) -> u32 {
    unsafe { pg_result_out(rel, 0, |f| sift_rs_f1_cut_released(rel, elevel, f)) }
}
pub unsafe extern "C" fn sift_maint_space_rounds(
    rel: *mut HostRel,
    relocate_page: *const c_void,
    elevel: c_int,
    budget: u64,
) {
    unsafe {
        pg_result(rel, || {
            sift_rs_f1_space_rounds(rel, relocate_page, elevel, budget)
        })
    };
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f1_verify_run(
    ck: *mut sift_abi::handles::SiftCheck,
    index: *mut HostRel,
    heapallindexed: bool,
    ops: *const sift_abi::handles::SiftF1VerifyOps,
    ctx: *mut c_void,
    snap_p: *mut *mut sift_abi::handles::SiftDirSnapshot,
    seg_p: *mut *const CSiftSegEntry,
    cxt_out: *mut *mut sift_abi::HostMemCtx,
    snap_out: *mut *mut sift_abi::HostSnap,
    errctx: *mut sift_abi::handles::SiftErrCtx,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_f1_verify_run(SiftRsF1VerifyRunArgs {
                ck: ck.cast(),
                index,
                heapallindexed,
                ops: ops.cast(),
                ctx,
                snap_p: snap_p.cast(),
                seg_p,
                cxt_out: cxt_out.cast(),
                snap_out,
                errctx: errctx.cast(),
                err: eb,
            })
        })
    };
}
