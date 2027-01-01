use crate::f2::manifest::fsm::rt_release::release;
use crate::f2::storage::l0::ops::pg::calls::next_fxid;
use crate::f2::storage::l0::ops::shard_dir::walk::SlabWalk;
use core::ffi::{c_int, c_void};
use sift_abi::ffi::CSiftExtent;
use sift_abi::handles::SiftL0GroupCommit;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
const RELEASE_PAGES: usize = 128;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CL0Totals {
    pub rows: u64,
    pub pages: u32,
}
pub use crate::f2::storage::l0::uniq::CL0ShardDirData;
const _: () = assert!(core::mem::size_of::<CL0Totals>() == 16);
use crate::f2::storage::build::granule_hooks::{
    sift_f2d_uniq_filter_add_cols_try, sift_f2d_uniq_filter_begin_try, sift_f2d_uniq_filter_finish,
};
use crate::f2::storage::build::hooks::sift_f2d_l0_gc_init;
/* ---- 1. l0/group_commit.c ---- */
pub unsafe extern "C" fn sift_l0_gc_init(gc: *mut SiftL0GroupCommit) {
    unsafe { sift_f2d_l0_gc_init(gc.cast()) };
}
/* ---- 2. l0/shard_retire.c ---- */
/// Gives the pages of the slab at `anchor` back, with those of the directories which drain if `draining`.
pub(crate) fn dir_release(rel: &HostRel, part_id: u32, anchor: u32, draining: bool) -> Result<(), SiftError> {
    let walk = SlabWalk::new(rel, part_id, anchor);
    let mut walk = if draining { walk } else { walk.only_active() }.map(|page| page.map(|page| page.blk));
    loop {
        let blocks = walk.by_ref().take(RELEASE_PAGES).collect::<Result<Vec<_>, _>>()?;
        if blocks.is_empty() {
            return Ok(());
        }
        release_pages(rel, &blocks)?;
    }
}

pub(crate) fn release_pages(rel: &HostRel, blocks: &[u32]) -> Result<(), SiftError> {
    let pages: Vec<_> = blocks.iter().map(|&start| CSiftExtent { start, nblocks: 1 }).collect();
    release(rel, &pages, next_fxid())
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
            sift_rs_uniq_filter_begin(p_0.as_ref(), p_1, p_2, out)
        })
    }
}
pub unsafe fn sift_rs_uniq_filter_begin(
    rel: Option<&HostRel>,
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
