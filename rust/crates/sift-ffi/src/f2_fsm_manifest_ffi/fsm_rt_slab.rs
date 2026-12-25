//! Rust runtime orchestration for Format 2 FSM slab claiming, structural queue, and
//! slab reclaim execution (`core/f2/fsm/slab.c`, `core/f2/fsm/struct_queue.c`, and
//! slab_reclaim exec hooks from `core/f2/fsm/pg_ext.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::HostRel;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_f2_fsm::wire::{
    SIFT_FSM_META_SLAB, SIFT_FSM_POOL_SPAN, SIFT_FSM_SLAB_FIRST, SIFT_FSM_SLABS_OFF,
    SIFT_FSM_STRUCT_OFF, SIFT_FSM_VERSION, SiftFsmExtent, SiftFsmStructQueue,
};
use sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET;
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::fsm_alloc_ffi::{
    sift_rs_fsm_alloc_meta_page, sift_rs_fsm_grow_meta, sift_rs_fsm_meta_has_spare,
};
use crate::f2_fsm_manifest_ffi::fsm_check::sift_rs_fsm_stats_fast;
use crate::f2_fsm_manifest_ffi::fsm_core::sift_fsm_slab_insert;
use crate::f2_fsm_manifest_ffi::fsm_ops::{
    sift_rs_fsm_meta_below_reserve, sift_rs_fsm_slab_free_class, sift_rs_fsm_slab_take_window,
};
use crate::f2_fsm_manifest_ffi::fsm_ops_ext::{sift_fsm_root_seal, sift_fsm_slab_page_seal};
use crate::f2_fsm_manifest_ffi::fsm_rt_chain::{
    dir_add_inner, dir_put_inner, dir_read_inner, sift_fsm_dir_fits, sift_fsm_dir_free,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_core::{
    fsm_meta_mut, high_water_check_inner, pop_class_in_inner, read_root_inner,
    set_high_water_inner, sift_fsm_high_water,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_lists::{slab_mark_inner, slab_pick_inner, slab_take_inner};
use crate::f2_fsm_manifest_ffi::fsm_rt_reclaim::{
    queue_new_head_inner, release_mvcc_in_inner, release_room_inner,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_track_alloc;
use crate::f2_fsm_manifest_ffi::fsm_slab_sweep_ffi::{
    sift_rs_fsm_eval_meta_batch_take, sift_rs_fsm_expand_pool_window,
};
use crate::f2_fsm_manifest_ffi::pg_io::{
    BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, CFsmCtx, CSiftXlog, MAX_GENERIC_XLOG_PAGES, PgBuf,
    PgXlog, pg_call_res, pg_check_interrupts, sift_f2_pg_point_try, sift_f2_pg_rel_locator,
};
use crate::f2_fsm_manifest_ffi::{CSiftExtent, CSiftFsmSlabTableHdr, CSiftFsmStats};
use crate::guard::host_try;
use crate::tbc_rest_ffi::shm_lease::sift_lease_page_drain;
use sift_shm::RelFileLocator;

const SIFT_FSM_SMALL_SLAB_LIMIT: u32 = 3;
const SIFT_FSM_SMALL_META_RESERVE: u32 = 8;
const SIFT_FSM_META_RESERVE: u32 = 16;

#[inline]
unsafe fn root_slabs_hdr(root: *mut u8) -> *mut CSiftFsmSlabTableHdr {
    // SAFETY: `SIFT_FSM_SLABS_OFF` is within BLCKSZ.
    unsafe { root.add(SIFT_PAGE_DATA_OFFSET + SIFT_FSM_SLABS_OFF).cast() }
}

#[inline]
unsafe fn fsm_struct_mut<'a>(root: *mut u8) -> &'a mut SiftFsmStructQueue {
    // SAFETY: `SIFT_FSM_STRUCT_OFF` is within BLCKSZ.
    unsafe {
        &mut *root
            .add(SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_OFF)
            .cast::<SiftFsmStructQueue>()
    }
}

#[inline]
unsafe fn next_slab_blocks(t: *const CSiftFsmSlabTableHdr) -> u32 {
    // SAFETY: `t` points to `nslabs` trailing `SiftFsmSlab` descriptors.
    let ns = unsafe { (*t).nslabs };
    let slabs = unsafe { t.add(1).cast::<sift_f2_fsm::wire::SiftFsmSlab>() };
    let mut total = 0u32;
    for i in 0..ns as usize {
        total = total.saturating_add(unsafe { (*slabs.add(i)).nblocks });
    }
    if ns + 1 > SIFT_FSM_SMALL_SLAB_LIMIT {
        let res = if ns + 1 <= SIFT_FSM_SMALL_SLAB_LIMIT {
            SIFT_FSM_SMALL_META_RESERVE
        } else {
            SIFT_FSM_META_RESERVE
        };
        total = total.max(res + 1);
    }
    let mut n = SIFT_FSM_SLAB_FIRST;
    while n < total && n < SIFT_FSM_META_SLAB {
        n *= 2;
    }
    n
}

#[inline]
fn ceil_log2_32(x: u32) -> i32 {
    if x <= 1 {
        0
    } else {
        (32 - (x - 1).leading_zeros()) as i32
    }
}

/// Direct C-ABI export replacing `sift_fsm_slab_add`.
///
/// # Safety
/// `root` must be a writable BLCKSZ FSM root page.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_slab_add(root: *mut u8, start: u32, nblocks: u32) {
    // SAFETY: inserts slab descriptor and increments `meta_free_count`.
    unsafe {
        let _ = sift_fsm_slab_insert(root_slabs_hdr(root), start, nblocks);
        fsm_meta_mut(root).meta_free_count += nblocks;
    }
}

fn claim_slab_record(c: &mut CFsmCtx, split: bool) -> Result<u32, SiftError> {
    let mut x = PgXlog::start(c.rel, c.buf0)?;
    let root_buf = read_root_inner(c.rel, BUFFER_LOCK_EXCLUSIVE)?;
    let mut nblocks = unsafe { next_slab_blocks(root_slabs_hdr(root_buf.page)) };
    let cls = unsafe {
        sift_rs_fsm_slab_free_class(fsm_meta_mut(root_buf.page), ceil_log2_32(nblocks), split)
    };
    if unsafe { (*root_slabs_hdr(root_buf.page)).chain } == 0 || cls < 0 {
        let _ = x.register_borrowed(c.buf0, 0)?;
    }
    let root = x.register_owned(root_buf, 0)?;
    let mut e = SiftFsmExtent {
        start: INVALID_BLOCK_NUMBER,
        nblocks: 0,
        fence: 0,
    };
    let mut emptied = INVALID_BLOCK_NUMBER;
    if cls >= 0 {
        let popped = unsafe { pop_class_in_inner(c, &mut x.raw, root, cls, &mut e, &mut emptied)? };
        if !popped {
            return Err(SiftError::Invariant {
                msg: "the free slab extent exists under the allocator lock".to_owned(),
            });
        }
        nblocks = nblocks.min(e.nblocks);
    } else {
        e.start = unsafe { sift_fsm_high_water(c) };
        high_water_check_inner(e.start, nblocks)?;
        unsafe { set_high_water_inner(c, &mut x.raw, e.start + nblocks)? };
    }
    host_try(|eb| unsafe { sift_f2_pg_point_try(c"sift-fsm-claim-slab".as_ptr(), eb) })?;
    let mut d = unsafe { dir_read_inner(c.rel, root, &mut x.raw)? };
    let res: Result<Option<u32>, SiftError> = (|| {
        unsafe { dir_add_inner(&mut d, c, e.start, nblocks)? };
        if e.nblocks > nblocks {
            let rest = CSiftExtent {
                start: e.start + nblocks,
                nblocks: e.nblocks - nblocks,
            };
            if x.raw.n == MAX_GENERIC_XLOG_PAGES {
                return Ok(None);
            }
            release_mvcc_in_inner(c.rel, &mut x.raw, root, &[rest], 0)?;
        }
        if emptied != INVALID_BLOCK_NUMBER && unsafe { sift_fsm_dir_fits(&d, emptied) } {
            unsafe { dir_put_inner(&mut d, emptied)? };
            emptied = INVALID_BLOCK_NUMBER;
        }
        Ok(Some(emptied))
    })();
    unsafe { sift_fsm_dir_free(&mut d) };
    let Some(emptied_out) = res? else {
        x.abort();
        return claim_slab_record(c, false);
    };
    unsafe { sift_fsm_root_seal(root) };
    x.finish()?;
    Ok(emptied_out)
}

fn stats_fast_inner(rel: *mut c_void) -> Result<CSiftFsmStats, SiftError> {
    let mut st = CSiftFsmStats::default();
    host_try(|eb| unsafe { sift_rs_fsm_stats_fast(rel.cast::<HostRel>(), &mut st, eb) })?;
    Ok(st)
}

pub(crate) fn claim_slab_inner(c: &mut CFsmCtx) -> Result<(), SiftError> {
    pg_check_interrupts()?;
    let before = stats_fast_inner(c.rel)?.meta_free;
    let split = {
        let root_buf = read_root_inner(c.rel, BUFFER_LOCK_EXCLUSIVE)?;
        let want = ceil_log2_32(unsafe { next_slab_blocks(root_slabs_hdr(root_buf.page)) });
        let m = unsafe { fsm_meta_mut(root_buf.page) };
        m.meta_free_count > 0 && unsafe { sift_rs_fsm_slab_free_class(m, want, true) } > want
    };
    if split && !release_room_inner(c.rel, 1)? {
        queue_new_head_inner(c)?;
    }
    let emptied = claim_slab_record(c, split)?;
    if emptied != INVALID_BLOCK_NUMBER {
        unsafe { slab_mark_inner(c.rel, &emptied, 1, true)? };
    }
    if stats_fast_inner(c.rel)?.meta_free <= before {
        return Err(SiftError::CorruptIndex {
            msg: "Claiming an allocator slab did not make metadata pages available.".to_owned(),
            detail: String::new(),
        });
    }
    Ok(())
}

/// Direct C-ABI export replacing `sift_fsm_claim_slab`.
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_claim_slab(c: *mut CFsmCtx) {
    let rel = unsafe { (*c).rel };
    pg_call_res(rel, || claim_slab_inner(unsafe { &mut *c }));
}

pub(crate) unsafe fn adopt_slabs_inner(
    ctx: &mut CFsmCtx,
    ext: *const CSiftExtent,
    n: c_int,
) -> Result<(), SiftError> {
    if n <= 0 || ext.is_null() {
        return Ok(());
    }
    let rel = ctx.rel;
    for i in 0..n as usize {
        let e = unsafe { *ext.add(i) };
        let mut x = PgXlog::start(rel, ctx.buf0)?;
        let _ = x.register_borrowed(ctx.buf0, 0)?;
        let root_buf = read_root_inner(rel, BUFFER_LOCK_EXCLUSIVE)?;
        let root = x.register_owned(root_buf, 0)?;
        let mut d = unsafe { dir_read_inner(rel, root, &mut x.raw)? };
        let res = unsafe { dir_add_inner(&mut d, ctx, e.start, e.nblocks) };
        unsafe { sift_fsm_dir_free(&mut d) };
        res?;
        unsafe { sift_fsm_root_seal(root) };
        x.finish()?;
    }
    Ok(())
}

/// Direct C-ABI export replacing `sift_fsm_adopt_slabs`.
///
/// # Safety
/// `c` and `ext[0..n]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_adopt_slabs(c: *mut CFsmCtx, ext: *const CSiftExtent, n: c_int) {
    if n <= 0 || ext.is_null() {
        return;
    }
    let rel = unsafe { (*c).rel };
    pg_call_res(rel, || unsafe { adopt_slabs_inner(&mut *c, ext, n) });
}

/// Direct C-ABI export replacing `sift_fsm_meta_has_spare`.
///
/// # Safety
/// `rel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_meta_has_spare(rel: *mut c_void) -> bool {
    pg_call_res(rel, || {
        let mut spare = false;
        host_try(|eb| unsafe {
            sift_rs_fsm_meta_has_spare(rel.cast::<HostRel>(), &mut spare, eb)
        })?;
        Ok(spare)
    })
}

pub(crate) fn slab_drain_pool_inner(c: &CFsmCtx) -> Result<(), SiftError> {
    let mut pages = [0u32; SIFT_FSM_POOL_SPAN as usize];
    let loc = unsafe { sift_f2_pg_rel_locator(c.rel).cast::<RelFileLocator>() };
    let n = unsafe { sift_lease_page_drain(loc, pages.as_mut_ptr()) };
    if n > 0 {
        unsafe { slab_mark_inner(c.rel, pages.as_ptr(), n, true)? };
    }
    Ok(())
}

pub(crate) fn grow_meta_inner(c: &mut CFsmCtx) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_rs_fsm_grow_meta((c as *mut CFsmCtx).cast(), eb) })
}

pub(crate) fn slab_meta_take_inner(c: &CFsmCtx) -> Result<u32, SiftError> {
    let mut x = PgXlog::start(c.rel, INVALID_BUFFER)?;
    let root_buf = read_root_inner(c.rel, BUFFER_LOCK_EXCLUSIVE)?;
    let root = x.register_owned(root_buf, 0)?;
    let below = c.shared
        && unsafe {
            let m = fsm_meta_mut(root);
            let ns = (*root_slabs_hdr(root)).nslabs;
            let sp = if m.version == SIFT_FSM_VERSION {
                fsm_struct_mut(root).blocks
            } else {
                0
            };
            sift_rs_fsm_meta_below_reserve(m.meta_free_count, ns, m.quarantine_extents, sp)
        };
    let blk = if below {
        INVALID_BLOCK_NUMBER
    } else {
        unsafe { slab_take_inner(c.rel, &mut x.raw, root)? }
    };
    if blk == INVALID_BLOCK_NUMBER {
        x.abort();
    } else {
        unsafe { sift_fsm_root_seal(root) };
        x.finish()?;
    }
    Ok(blk)
}

pub(crate) unsafe fn slab_take_window_inner(
    rel: *mut c_void,
    x: *mut CSiftXlog,
    root: *mut u8,
    n: c_int,
    lo: *mut u32,
    mask: *mut u32,
) -> Result<(), SiftError> {
    let mut page = ptr::null_mut();
    let s = unsafe { slab_pick_inner(rel, x, root, &mut page)? };
    unsafe { *mask = 0 };
    if s.is_null() {
        return Ok(());
    }
    unsafe {
        let got = sift_rs_fsm_slab_take_window(s, n as u32, lo, mask);
        fsm_meta_mut(root).meta_free_count -= got;
        if page != root {
            sift_fsm_slab_page_seal(page);
        }
    }
    Ok(())
}

/// Direct C-ABI export replacing `sift_fsm_slab_take_window`.
///
/// # Safety
/// `rel`, `x`, `root`, `lo`, and `mask` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_slab_take_window(
    rel: *mut c_void,
    x: *mut CSiftXlog,
    root: *mut u8,
    n: c_int,
    lo: *mut u32,
    mask: *mut u32,
) {
    pg_call_res(rel, || unsafe {
        slab_take_window_inner(rel, x, root, n, lo, mask)
    });
}

pub(crate) fn alloc_meta_batch_inner(
    rel: *mut c_void,
    out: &mut [u32; SIFT_FSM_POOL_SPAN as usize],
    pool_lost: bool,
) -> Result<i32, SiftError> {
    unsafe { sift_fsm_track_alloc(rel) };
    let _buf0 = PgBuf::lock_meta(rel, BUFFER_LOCK_SHARE)?;
    let mut x = PgXlog::start(rel, INVALID_BUFFER)?;
    let root_buf = read_root_inner(rel, BUFFER_LOCK_EXCLUSIVE)?;
    let root = x.register_owned(root_buf, 0)?;
    let mut limit: i32 = 0;
    host_try(|eb| unsafe {
        sift_rs_fsm_eval_meta_batch_take(
            root.cast_const(),
            pool_lost,
            true,
            SIFT_FSM_POOL_SPAN,
            &mut limit,
            eb,
        )
    })?;
    if limit <= 0 {
        x.abort();
        return Ok(limit);
    }
    let mut lo = 0u32;
    let mut mask = 0u32;
    unsafe { sift_fsm_slab_take_window(rel, &mut x.raw, root, limit, &mut lo, &mut mask) };
    unsafe {
        let m = fsm_meta_mut(root);
        m.pool_lo = lo;
        m.pool_mask = mask;
    }
    let mut got = 0u32;
    host_try(|eb| unsafe {
        sift_rs_fsm_expand_pool_window(
            lo,
            mask,
            SIFT_FSM_POOL_SPAN,
            out.as_mut_ptr(),
            SIFT_FSM_POOL_SPAN,
            &mut got,
            eb,
        )
    })?;
    unsafe { sift_fsm_root_seal(root) };
    x.finish()?;
    Ok(got as i32)
}

pub(crate) fn free_meta_batch_inner(rel: *mut c_void, blks: &[u32]) -> Result<(), SiftError> {
    if blks.is_empty() {
        return Ok(());
    }
    let _buf0 = PgBuf::lock_meta(rel, BUFFER_LOCK_SHARE)?;
    unsafe { slab_mark_inner(rel, blks.as_ptr(), blks.len() as c_int, true) }
}

pub(crate) fn alloc_meta_page_inner(c: &mut CFsmCtx, grew: &mut bool) -> Result<u32, SiftError> {
    let mut blk = INVALID_BLOCK_NUMBER;
    host_try(|eb| unsafe {
        sift_rs_fsm_alloc_meta_page((c as *mut CFsmCtx).cast(), &mut blk, grew, eb)
    })?;
    Ok(blk)
}
