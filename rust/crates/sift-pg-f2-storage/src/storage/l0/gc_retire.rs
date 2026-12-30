use crate::f2::storage::abi::base::{CRelFileLocator, INVALID_BLOCK_NUMBER};
use crate::f2::storage::abi::structs::CSiftL0Flush;
use crate::f2::storage::common::corrupt_err;
use core::ffi::{c_int, c_void};
use sift_abi::handles::SiftL0GroupCommit;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::pg::frame::global as pg_global;
const SIFT_L0_GC_MAX_SHARDS: usize = 8;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CL0Totals {
    pub rows: u64,
    pub pages: u32,
}
pub use crate::f2::storage::l0::uniq::CL0ShardDirData;
const _: () = assert!(core::mem::size_of::<CL0Totals>() == 16);
use crate::f2::storage::build::granule_hooks::{
    sift_f2d_l0_dir_release_try, sift_f2d_uniq_filter_add_cols_try, sift_f2d_uniq_filter_begin_try,
    sift_f2d_uniq_filter_finish,
};
use crate::f2::storage::build::hooks::{sift_f2d_l0_dir_read_try, sift_f2d_l0_gc_init, sift_f2d_part_shard_stripe};
use crate::f2::storage::root::stor::{
    CL0GcReq, sift_f2d_l0_gc_submit_try, sift_f2d_l0_io_release_one_try, sift_f2d_l0_slab_chain_rows_try,
    sift_f2d_part_stripe_lock, sift_f2d_part_stripe_unlock,
};
/* ---- 1. l0/group_commit.c ---- */
pub unsafe extern "C" fn sift_l0_gc_init(gc: *mut SiftL0GroupCommit) {
    unsafe { sift_f2d_l0_gc_init(gc.cast()) };
}
pub(crate) unsafe fn sift_l0_gc_submit(gc: *mut c_void, req: &CL0GcReq, apply: *const c_void, ctx: *mut c_void) -> u32 {
    unsafe { pg_global::result_out(0, |out| sift_f2d_l0_gc_submit_try(gc, req, apply, ctx, out)) }
}
pub unsafe fn sift_l0_gc_lock_shards(
    _gc: *mut c_void,
    loc: *const CRelFileLocator,
    part_id: u64,
    nshards: u32,
    held: *mut u32,
) -> u32 {
    unsafe {
        let mut stripes = [0u32; SIFT_L0_GC_MAX_SHARDS];
        let ns = (nshards as usize).min(SIFT_L0_GC_MAX_SHARDS);
        for (s, slot) in stripes.iter_mut().enumerate().take(ns) {
            *slot = sift_f2d_part_shard_stripe(&*loc, part_id, s as u32);
        }
        stripes[..ns].sort_unstable();
        let mut n = 0usize;
        for i in 0..ns {
            if i == 0 || stripes[i] != stripes[i - 1] {
                *held.add(n) = stripes[i];
                n += 1;
            }
        }
        for i in 0..n {
            sift_f2d_part_stripe_lock(*held.add(i));
        }
        n as u32
    }
}
pub unsafe fn sift_l0_gc_unlock_shards(_gc: *mut c_void, held: *const u32, nheld: u32) {
    for i in (0..(nheld as usize)).rev() {
        unsafe { sift_f2d_part_stripe_unlock(*held.add(i)) };
    }
}
/* ---- 2. l0/shard_retire.c ---- */
pub unsafe fn sift_l0_dir_release(p_0: *const c_void, p_1: u32, p_2: bool) {
    unsafe { pg_global::result(|| sift_rs_l0_dir_release(p_0, p_1, p_2)) };
}
pub unsafe fn sift_rs_l0_dir_release(
    io: *const c_void,
    anchor: u32,
    follow_draining: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_f2d_l0_dir_release_try(io.cast(), anchor, follow_draining) }
}
pub unsafe fn sift_l0_flush_retire(p_0: *mut c_void) {
    unsafe { pg_global::result(|| sift_rs_l0_flush_retire(p_0.cast())) };
}
pub unsafe fn sift_rs_l0_flush_retire(f: *mut CSiftL0Flush) -> Result<(), sift_host::SiftError> {
    unsafe {
        let fl = &*f.cast::<CSiftL0Flush>();
        let io = fl.io;
        let old_dir = fl.old_dir;
        let active_dir = fl.active_dir;
        let repl = fl.replacement;
        sift_f2d_l0_dir_release_try(io.cast(), old_dir, true)?;
        if repl == INVALID_BLOCK_NUMBER {
            sift_f2d_l0_dir_release_try(io.cast(), active_dir, false)?;
        } else {
            sift_f2d_l0_io_release_one_try(io, active_dir)?;
        }
        Ok(())
    }
}
pub unsafe fn sift_l0_dir_totals(
    io: *const c_void,
    anchor: u32,
    dir: CL0ShardDirData,
    follow_draining: bool,
) -> CL0Totals {
    unsafe {
        pg_global::result_out(CL0Totals::default(), |t| sift_rs_l0_dir_totals(io, anchor, &dir, follow_draining, t))
    }
}
pub unsafe fn sift_rs_l0_dir_totals(
    io: *const c_void,
    anchor: u32,
    dir_in: *const CL0ShardDirData,
    follow_draining: bool,
    out: *mut CL0Totals,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut dir = *dir_in;
        let mut totals = CL0Totals::default();
        let mut dirs = 0u32;
        loop {
            totals.pages += 1;
            for s in 0..usize::from(dir.nshards) {
                let mut crows = 0u64;
                sift_f2d_l0_slab_chain_rows_try(io, dir.slab_tail[s], &mut crows)?;
                totals.rows += crows;
                totals.pages += u32::from(dir.slab_pages[s]);
            }
            if !follow_draining || dir.draining_slab_blk == INVALID_BLOCK_NUMBER {
                break;
            }
            dirs += 1;
            if dirs > u32::from(u16::MAX) {
                return Err(corrupt_err(format!(
                    "sift: the L0 directory chain through block {anchor} loops back on itself"
                )));
            }
            sift_f2d_l0_dir_read_try(io, dir.draining_slab_blk, (&raw mut dir).cast())?;
        }
        *out = totals;
        Ok(())
    }
}
/* ---- 3. uniq/bloom.c ---- */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uniq_filter_begin(
    p_0: *mut sift_abi::HostRel,
    p_1: u64,
    p_2: *mut HostMemCtx,
) -> *mut c_void {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(p_0, core::ptr::null_mut(), |out| {
            sift_rs_uniq_filter_begin(p_0, p_1, p_2, out)
        })
    }
}
pub unsafe fn sift_rs_uniq_filter_begin(
    rel: *mut HostRel,
    est_rows: u64,
    cx: *mut HostMemCtx,
    out_ptr: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_f2d_uniq_filter_begin_try(rel, est_rows, cx, out_ptr) }?;
    Ok(())
}
pub unsafe fn sift_rs_uniq_filter_add_cols(
    b: *mut c_void,
    cols: *const c_void,
    ncols: c_int,
    nrows: u32,
) -> Result<(), sift_host::SiftError> {
    if b.is_null() || nrows == 0 {
        return Ok(());
    }
    unsafe { sift_f2d_uniq_filter_add_cols_try(b.cast(), cols.cast(), ncols, nrows) }?;
    Ok(())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uniq_filter_finish(b: *mut c_void, len_out: *mut u64) -> *mut c_void {
    unsafe { sift_f2d_uniq_filter_finish(b.cast(), len_out) }
}
