use crate::dml::store_ks::sift_rs_f1_dirchain_parts;
use crate::store::dirchain::{SiftRsF1DirchainReadArgs, sift_rs_f1_dirchain_read};
use crate::store::freelist_ops::{recycle_rel, sift_rs_f1_alloc_blocks, sift_rs_f1_alloc_blocks_below, try_alloc_page};
use crate::store::shims::sift_f1i_verify_run_try;
use crate::store::space_ops::{
    sift_rs_f1_buffer_above_shrink, sift_rs_f1_cut_released, sift_rs_f1_maint_shrink, sift_rs_f1_orphan_sweep,
    sift_rs_f1_report_fallback, sift_rs_f1_shrink_target, sift_rs_f1_space_budget, sift_rs_f1_space_rounds,
};
use crate::store::store::{
    sift_rs_f1_dir_corpus_stats, sift_rs_f1_dir_read_memo, sift_rs_f1_store_check_page, sift_rs_f1_store_meta_peek,
    sift_rs_f1_store_meta_upgrade_bm25_f21, sift_rs_f1_store_rekey_layout, try_store_new_gen,
};
use crate::store::types::{CSiftDirChain, CSiftDirPart, CSiftSegEntry};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftDirSnapshot;
use sift_abi::pg::INVALID_BUFFER;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::pg::pg_entry;
/* ---- F1 Store & Freelist entrypoints ---- */
#[pg_entry(abi = "C", relation = index)]
pub fn alloc_blocks(index: &HostRel, metabuf: i32, want: u32, min: u32, got: &mut u32) -> Result<u32, SiftError> {
    let (block, count) = sift_rs_f1_alloc_blocks(index, metabuf, want, min)?;
    *got = count;
    Ok(block)
}
#[pg_entry(abi = "C", relation = index)]
pub fn alloc_blocks_below(
    index: &HostRel,
    metabuf: i32,
    want: u32,
    min: u32,
    limit: u32,
    got: &mut u32,
) -> Result<u32, SiftError> {
    let (block, count) = sift_rs_f1_alloc_blocks_below(index, metabuf, want, min, limit)?;
    *got = count;
    Ok(block)
}
pub unsafe fn sift_alloc_page(index: &HostRel, ptype: u32, generation: u64) -> i32 {
    unsafe {
        pg_result_out(index.as_ptr(), INVALID_BUFFER, |b| {
            *b = try_alloc_page(index, ptype as u16, generation)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_recycle(index: *mut HostRel) -> c_int {
    unsafe {
        pg_result_out(index, 0, |r| {
            *r = recycle_rel(&*index)?;
            Ok(())
        })
    }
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
                index: &*index,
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
pub unsafe extern "C" fn sift_dirchain_parts(chain: *const CSiftDirChain, parts: *mut *mut CSiftDirPart) -> c_int {
    if chain.is_null() || parts.is_null() {
        return 0;
    }
    // SAFETY: caller passes a live `CSiftDirChain` and writable `parts` output pointer.
    unsafe {
        let c = &*chain;
        let leaves = sift_pg_base::guard::opt_slice(c.leaf, c.nleaves as usize);
        let entries = sift_rs_f1_dirchain_parts(leaves);
        let bytes = entries.len().max(1) * core::mem::size_of::<CSiftDirPart>();
        *parts = crate::dml::common::host_alloc_in(None, bytes, false).cast();
        if (*parts).is_null() {
            return 0;
        }
        sift_pg_base::guard::write_slice(*parts, &entries);
        entries.len() as c_int
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dir_read_memo(index: *mut HostRel) -> *mut SiftDirSnapshot {
    unsafe {
        pg_result_out(index, ptr::null_mut(), |s| {
            *s = sift_rs_f1_dir_read_memo(&*index)?;
            Ok(())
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
            if let Some((n, s, b)) = sift_rs_f1_dir_corpus_stats(&*index)? {
                *ndocs = n;
                *sum_dl = s;
                *seg_bytes = b;
                *ok = true;
            }
            Ok(())
        })
    }
}
#[pg_entry(abi = "C", relation = index)]
#[unsafe(no_mangle)]
pub fn sift_store_check_page(index: &HostRel, buf: i32, ptype: u32, generation: u64) -> Result<(), SiftError> {
    sift_rs_f1_store_check_page(index, buf, ptype as u16, generation)
}
pub unsafe fn sift_dir_reload(index: &HostRel, slot: &mut *mut crate::store::ops::CSiftDirSnapshot, cxt: &HostMemCtx) {
    unsafe { pg_result(index.as_ptr(), || crate::store::ops::try_dir_reload(index, slot, cxt)) };
}
#[pg_entry(abi = "C", relation = index)]
pub fn sift_store_meta_peek(index: &HostRel, hash: &mut u32, flags: &mut u32) -> Result<bool, SiftError> {
    let Some((h, f)) = sift_rs_f1_store_meta_peek(index)? else { return Ok(false) };
    *hash = h;
    *flags = f;
    Ok(true)
}
pub unsafe fn sift_store_meta_upgrade_bm25_f21(index: *mut HostRel) -> bool {
    unsafe {
        pg_result_out(index, false, |c| {
            *c = sift_rs_f1_store_meta_upgrade_bm25_f21(&*index)?;
            Ok(())
        })
    }
}
#[pg_entry(abi = "C", relation = index)]
pub fn sift_store_rekey_layout(index: &HostRel, hash: u32) -> Result<(), SiftError> {
    sift_rs_f1_store_rekey_layout(index, hash)
}
pub unsafe extern "C" fn sift_store_new_gen(index: *mut HostRel) -> u64 {
    unsafe {
        pg_result_out(index, 0, |g| {
            *g = try_store_new_gen(&*index)?;
            Ok(())
        })
    }
}
/* ---- F1 Space, Relocate, and Verify entrypoints ---- */
#[pg_entry(abi = "C", relation = index)]
pub fn sift_maint_orphan_sweep(index: &HostRel) -> Result<i64, SiftError> {
    sift_rs_f1_orphan_sweep(index)
}
pub unsafe fn sift_maint_report_fallback(index: &HostRel, elevel: c_int, moved: u64, freed: u32) {
    unsafe { pg_result(index.as_ptr(), || sift_rs_f1_report_fallback(index, elevel, moved, freed)) };
}
pub unsafe fn sift_maint_shrink_target(rel: &HostRel) -> (u32, i64) {
    unsafe {
        pg_result_out(rel.as_ptr(), (0, 0), |out| {
            let (mov, keep) = sift_rs_f1_shrink_target(rel)?;
            *out = (keep, mov);
            Ok(())
        })
    }
}
#[pg_entry(abi = "C", relation = rel)]
pub fn sift_maint_buffer_above_shrink(rel: &HostRel) -> Result<bool, SiftError> {
    sift_rs_f1_buffer_above_shrink(rel)
}
#[pg_entry(abi = "C", relation = rel)]
pub fn sift_maint_shrink(rel: &HostRel, elevel: c_int) -> Result<u64, SiftError> {
    sift_rs_f1_maint_shrink(rel, elevel)
}
#[pg_entry(abi = "C", relation = rel)]
pub fn sift_maint_space_budget(rel: &HostRel, elevel: c_int, budget: u64) -> Result<u32, SiftError> {
    sift_rs_f1_space_budget(rel, elevel, budget)
}
pub unsafe fn sift_maint_cut_released(rel: &HostRel, elevel: c_int) -> u32 {
    unsafe {
        pg_result_out(rel.as_ptr(), 0, |f| {
            *f = sift_rs_f1_cut_released(rel, elevel)?;
            Ok(())
        })
    }
}
#[pg_entry(abi = "C", relation = rel)]
pub fn sift_maint_space_rounds(rel: &HostRel, elevel: c_int, budget: u64) -> Result<(), SiftError> {
    sift_rs_f1_space_rounds(rel, elevel, budget)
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
        pg_result(index, || {
            sift_f1i_verify_run_try(
                ck.cast(),
                &*index,
                heapallindexed,
                &*ops.cast(),
                ctx,
                snap_p.cast(),
                seg_p,
                cxt_out.cast(),
                snap_out,
                errctx.cast(),
            )
        })
    };
}
