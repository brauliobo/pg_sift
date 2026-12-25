//! Rust runtime orchestration for Format 2 FSM list operations (`core/f2/fsm/lists.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_f2_fsm::wire::{SIFT_FSM_PAGE_CAP, SiftFsmExtent};
use sift_f2_manifest::meta::meta_seal_buf;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::CSiftFsmSlabTableHdr;
use crate::f2_fsm_manifest_ffi::fsm_alloc_ffi::sift_rs_fsm_slab_pick;
use crate::f2_fsm_manifest_ffi::fsm_core::sift_fsm_class_floor;
use crate::f2_fsm_manifest_ffi::fsm_ops::sift_rs_fsm_list_insert_sorted;
use crate::f2_fsm_manifest_ffi::fsm_ops::sift_rs_fsm_table_find;
use crate::f2_fsm_manifest_ffi::fsm_ops_ext::{sift_fsm_root_seal, sift_rs_fsm_init_list_page};
use crate::f2_fsm_manifest_ffi::fsm_repack_ffi::sift_rs_fsm_walk_list;
use crate::f2_fsm_manifest_ffi::fsm_rt_chain::{
    chain_read_buf_inner, chain_slabs_hdr, dir_read_inner, root_chain_stamp, sift_fsm_dir_free,
    table_slabs_ptr,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_chain::{fsm_meta_mut, root_slabs_hdr, xlog_registered};
use crate::f2_fsm_manifest_ffi::fsm_rt_slab::{sift_fsm_slab_take_window, slab_take_window_inner};
use crate::f2_fsm_manifest_ffi::fsm_slab_sweep_ffi::{
    CRsRelLocator, sift_rs_fsm_chain_memo_find, sift_rs_fsm_chain_memo_put,
    sift_rs_fsm_chain_memo_set_free, sift_rs_fsm_chain_memo_with_free,
    sift_rs_fsm_slab_set_in_page,
};
use crate::f2_fsm_manifest_ffi::pg_io::{
    BUFFER_LOCK_SHARE, SIFT_FSM_BLKNO, sift_f2_pg_rel_locator,
};
use crate::f2_fsm_manifest_ffi::slab_reclaim_api::sift_fsm_recycle_slabs_batch;
use crate::r3_f2_fm_ffi::fsm_rehome_coalesce::sift_fsm_meta_move_active;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_fsm::wire::SiftFsmSlab;

use crate::f2_fsm_manifest_ffi::fsm_rt_core::{
    pop_class_in_inner, read_list_page_inner, read_root_inner, set_high_water_inner,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_reclaim::queue_new_head_inner;
use crate::f2_fsm_manifest_ffi::pg_io::{
    BUFFER_LOCK_EXCLUSIVE, CFsmCtx, CSiftFsmPageHdr, CSiftXlog, GENERIC_XLOG_FULL_IMAGE,
    MAX_GENERIC_XLOG_PAGES, PgBuf, PgXlog, pg_call_res, rel_nblocks, sift_f2_pg_buf_unlock_release,
    sift_f2_pg_now_us, sift_f2_pg_run_cb_try, sift_f2_pg_xlog_register_try,
};
use crate::guard::host_try;
use crate::r3_f2_fm_ffi::fsm_release_guard::CExtVec;

/* ---- List operations (formerly core/f2/fsm/lists.c) ---- */

pub(crate) unsafe fn push_class_in_inner(
    c: &CFsmCtx,
    x: *mut CSiftXlog,
    root: *mut u8,
    cls: c_int,
    ext: *const SiftFsmExtent,
    n: c_int,
) -> Result<c_int, SiftError> {
    let rel = c.rel;
    let m = unsafe { fsm_meta_mut(root) };
    let head = m.class_head[cls as usize];
    let mut page: *mut u8 = ptr::null_mut();
    if head != INVALID_BLOCK_NUMBER {
        page = unsafe { xlog_registered(x, head) };
        if page.is_null() {
            let hbuf = read_list_page_inner(rel, head, cls as u16, BUFFER_LOCK_EXCLUSIVE)?;
            let nentries = unsafe {
                (*hbuf
                    .page
                    .add(SIFT_PAGE_DATA_OFFSET)
                    .cast::<CSiftFsmPageHdr>())
                .nentries
            };
            if (nentries as usize) < SIFT_FSM_PAGE_CAP {
                let raw_hbuf = hbuf.buf;
                let res = host_try(|eb| unsafe {
                    sift_f2_pg_xlog_register_try(x, raw_hbuf, 0, &mut page, eb)
                });
                if res.is_ok() {
                    let _ = hbuf.into_raw();
                }
                res?;
            }
        }
        if !page.is_null() {
            let nentries =
                unsafe { (*page.add(SIFT_PAGE_DATA_OFFSET).cast::<CSiftFsmPageHdr>()).nentries };
            if (nentries as usize) >= SIFT_FSM_PAGE_CAP {
                page = ptr::null_mut();
            }
        }
    }
    if page.is_null() {
        if unsafe { (*x).n } == MAX_GENERIC_XLOG_PAGES - 1
            && unsafe { (*root_slabs_hdr(root)).chain } != 0
        {
            return Ok(0);
        }
        let blk = unsafe { slab_take_inner(rel, x, root)? };
        if blk == INVALID_BLOCK_NUMBER {
            return Ok(0);
        }
        let buf = PgBuf::new_blk(rel, blk)?;
        let raw_buf = buf.buf;
        let r = host_try(|eb| unsafe {
            sift_f2_pg_xlog_register_try(x, raw_buf, GENERIC_XLOG_FULL_IMAGE, &mut page, eb)
        });
        if r.is_ok() {
            let _ = buf.into_raw();
        }
        r?;
        unsafe {
            sift_rs_fsm_init_list_page(page, cls as u16, 0, head);
            m.class_head[cls as usize] = blk;
        }
    }
    let mut take: i32 = 0;
    host_try(|eb| unsafe { sift_rs_fsm_list_insert_sorted(page, ext, n, &mut take, eb) })?;
    m.class_free_extents[cls as usize] =
        m.class_free_extents[cls as usize].wrapping_add(take as u32);
    Ok(take)
}

/// Direct C-ABI export replacing `sift_fsm_push_class_in`.
///
/// # Safety
/// `c`, `x`, `root`, and `ext[0..n]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_push_class_in(
    c: *mut CFsmCtx,
    x: *mut CSiftXlog,
    root: *mut u8,
    cls: c_int,
    ext: *const SiftFsmExtent,
    n: c_int,
) -> c_int {
    let rel = unsafe { (*c).rel };
    pg_call_res(rel, || unsafe {
        push_class_in_inner(&*c, x, root, cls, ext, n)
    })
}

/// Direct C-ABI export replacing `sift_fsm_pop_class_try`.
///
/// # Safety
/// `c`, `x`, and `e` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_pop_class_try(
    c: *mut CFsmCtx,
    _x_unused: *mut CSiftXlog,
    cls: c_int,
    e: *mut SiftFsmExtent,
    _holdoff: u32,
) -> bool {
    let rel = unsafe { (*c).rel };
    let buf0 = unsafe { (*c).buf0 };
    pg_call_res(rel, || {
        let mut x = PgXlog::start(rel, buf0)?;
        let root_buf = read_root_inner(rel, BUFFER_LOCK_EXCLUSIVE)?;
        let root = x.register_owned(root_buf, 0)?;
        let mut emptied = INVALID_BLOCK_NUMBER;
        if !unsafe { pop_class_in_inner(&*c, &mut x.raw, root, cls, &mut *e, &mut emptied)? } {
            x.abort();
            return Ok(false);
        }
        if emptied != INVALID_BLOCK_NUMBER {
            unsafe { slab_put_inner(rel, &mut x.raw, root, emptied)? };
        }
        unsafe { sift_fsm_root_seal(root) };
        x.finish()?;
        Ok(true)
    })
}

pub(crate) fn push_free_run_step_inner(
    c: &CFsmCtx,
    mut start: u32,
    mut n: u32,
) -> Result<u32, SiftError> {
    let before = n;
    let mut x = PgXlog::start(c.rel, c.buf0)?;
    let root_buf = read_root_inner(c.rel, BUFFER_LOCK_EXCLUSIVE)?;
    let root = x.register_owned(root_buf, 0)?;
    while n > 0 && x.raw.n < MAX_GENERIC_XLOG_PAGES {
        let cls = sift_fsm_class_floor(u64::from(n));
        let extent = SiftFsmExtent {
            start,
            nblocks: 1u32 << cls,
            fence: 0,
        };
        if unsafe { push_class_in_inner(c, &mut x.raw, root, cls, &extent, 1)? } == 0 {
            break;
        }
        start += extent.nblocks;
        n -= extent.nblocks;
    }
    if n == before {
        x.abort();
    } else {
        unsafe { sift_fsm_root_seal(root) };
        x.finish()?;
    }
    Ok(before - n)
}

/// Direct C-ABI export replacing `sift_fsm_push_free_run_step`.
///
/// # Safety
/// `c` and `x` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_push_free_run_step(
    c: *mut CFsmCtx,
    _x_unused: *mut CSiftXlog,
    start: u32,
    n: u32,
    _holdoff: u32,
) -> u32 {
    let rel = unsafe { (*c).rel };
    pg_call_res(rel, || push_free_run_step_inner(unsafe { &*c }, start, n))
}

/// Direct C-ABI export replacing `sift_fsm_prepare_release_try`.
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_prepare_release_try(c: *mut CFsmCtx, _holdoff: u32) {
    let rel = unsafe { (*c).rel };
    pg_call_res(rel, || {
        let res = queue_new_head_inner(unsafe { &mut *c });
        if res.is_err() {
            unsafe { sift_f2_pg_buf_unlock_release((*c).buf0) };
        }
        res
    });
}

/// Direct C-ABI export replacing `sift_fsm_ctx_try`.
///
/// # Safety
/// `c` and `fn_ptr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_ctx_try(
    c: *mut CFsmCtx,
    fn_ptr: unsafe extern "C" fn(*mut CFsmCtx, *mut c_void),
    arg: *mut c_void,
    _holdoff: u32,
) {
    let rel = unsafe { (*c).rel };
    pg_call_res(rel, || {
        let res = host_try(|eb| unsafe { sift_f2_pg_run_cb_try(fn_ptr, c, arg, eb) });
        if res.is_err() {
            unsafe { sift_f2_pg_buf_unlock_release((*c).buf0) };
        }
        res
    });
}

/// Direct C-ABI export replacing `sift_fsm_extend_high_water_try`.
///
/// # Safety
/// `c` and `x` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_extend_high_water_try(
    c: *mut CFsmCtx,
    _x_unused: *mut CSiftXlog,
    start: u32,
    n: u32,
    _holdoff: u32,
) {
    let rel = unsafe { (*c).rel };
    let buf0 = unsafe { (*c).buf0 };
    pg_call_res(rel, || {
        let mut x = PgXlog::start(rel, buf0)?;
        unsafe { set_high_water_inner(&*c, &mut x.raw, start + n)? };
        x.finish()
    });
}

pub(crate) fn note_shrink_inner(
    rel: *mut c_void,
    buf_guard: PgBuf,
    blocked: u16,
    cut: bool,
) -> Result<(), SiftError> {
    let mut x = PgXlog::start(rel, INVALID_BUFFER)?;
    let p0 = x.register_owned(buf_guard, 0)?;
    unsafe {
        let m = &mut *p0.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>();
        m.shrink_blocked = blocked;
        if cut {
            m.last_shrink_at = sift_f2_pg_now_us();
        }
        let sz = m.common.struct_size as usize;
        meta_seal_buf(&mut *p0.cast::<[u8; BLCKSZ]>(), sz);
    }
    x.finish()
}

/// Direct C-ABI export replacing `sift_fsm_note_shrink_try`.
///
/// # Safety
/// `rel` and `buf` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_note_shrink_try(
    rel: *mut c_void,
    buf: i32,
    _x_unused: *mut CSiftXlog,
    blocked: u16,
    cut: bool,
    _holdoff: u32,
) {
    pg_call_res(rel, || {
        let buf_guard = PgBuf {
            buf,
            page: ptr::null_mut(),
        };
        note_shrink_inner(rel, buf_guard, blocked, cut)
    });
}

pub(crate) fn walk_list_inner(
    rel: *mut c_void,
    head: u32,
    size_class: u16,
    out: *mut CExtVec,
    pages: *mut CExtVec,
) -> Result<u32, SiftError> {
    let nblocks = rel_nblocks(rel)?;
    let mut tail = INVALID_BLOCK_NUMBER;
    host_try(|eb| unsafe {
        sift_rs_fsm_walk_list(
            rel,
            head,
            size_class,
            nblocks,
            out.cast::<c_void>(),
            pages.cast::<c_void>(),
            &mut tail,
            eb,
        )
    })?;
    Ok(tail)
}

/// Direct C-ABI export replacing `sift_fsm_walk_list`.
///
/// # Safety
/// `rel` must be valid; `out` and `pages` optional.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_walk_list(
    rel: *mut c_void,
    head: u32,
    size_class: u16,
    out: *mut CExtVec,
    pages: *mut CExtVec,
) -> u32 {
    pg_call_res(rel, || walk_list_inner(rel, head, size_class, out, pages))
}

/// Direct C-ABI export replacing `sift_fsm_table_find`.
///
/// # Safety
/// `t` must be a valid `SiftFsmSlabTable`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_table_find(t: *const CSiftFsmSlabTableHdr, blk: u32) -> c_int {
    // SAFETY: delegates to sorted table lookup.
    unsafe { sift_rs_fsm_table_find(t, blk) }
}

unsafe fn slab_owner_inner(
    rel: *mut c_void,
    root: *mut u8,
    x: *mut CSiftXlog,
    blk: u32,
) -> Result<u32, SiftError> {
    // SAFETY: searches root slab table first.
    if unsafe { sift_rs_fsm_table_find(root_slabs_hdr(root), blk) } >= 0 {
        return Ok(SIFT_FSM_BLKNO);
    }
    // SAFETY: checks chain head in root.
    let head = unsafe { (*root_slabs_hdr(root)).chain };
    if head == 0 {
        return Ok(INVALID_BLOCK_NUMBER);
    }
    // SAFETY: reads chain stamp and checks thread-local memo.
    let stamp = unsafe { root_chain_stamp(root) };
    let loc = unsafe { sift_f2_pg_rel_locator(rel).cast::<CRsRelLocator>() };
    let mut owner = INVALID_BLOCK_NUMBER;
    if !unsafe { sift_rs_fsm_chain_memo_find(loc, head, stamp, blk, &mut owner) } {
        let mut d = unsafe { dir_read_inner(rel, root, x)? };
        let mut starts = Vec::new();
        let mut ends = Vec::new();
        let mut owners = Vec::new();
        for i in 0..d.n as usize {
            unsafe {
                let on_p = *d.on.add(i);
                if on_p > 0 {
                    let s = &**d.slab.add(i);
                    starts.push(s.start);
                    ends.push(s.start + s.nblocks);
                    owners.push(*d.blk.add(on_p as usize));
                }
            }
        }
        unsafe {
            sift_fsm_dir_free(&mut d);
            sift_rs_fsm_chain_memo_put(
                loc,
                head,
                stamp,
                starts.as_ptr(),
                ends.as_ptr(),
                owners.as_ptr(),
                starts.len() as u32,
            );
            let _ = sift_rs_fsm_chain_memo_find(loc, head, stamp, blk, &mut owner);
        }
    }
    Ok(owner)
}

pub(crate) unsafe fn slab_contains_in_inner(
    rel: *mut c_void,
    root: *mut u8,
    x: *mut CSiftXlog,
    blk: u32,
) -> Result<bool, SiftError> {
    Ok(unsafe { slab_owner_inner(rel, root, x, blk)? } != INVALID_BLOCK_NUMBER)
}

/// Direct C-ABI export replacing `sift_fsm_slab_contains_in`.
///
/// # Safety
/// `rel` and `root` must be valid; `x` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_slab_contains_in(
    rel: *mut c_void,
    root: *mut u8,
    x: *mut CSiftXlog,
    blk: u32,
) -> bool {
    pg_call_res(rel, || unsafe { slab_contains_in_inner(rel, root, x, blk) })
}

#[repr(C)]
struct SlabPickCtx {
    rel: *mut c_void,
    x: *mut CSiftXlog,
}

unsafe extern "C" fn pick_read_chain_cb(
    ctx: *mut c_void,
    blk: u32,
    out_page: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `ctx` is a valid `&SlabPickCtx`.
        let pc = unsafe { &*ctx.cast::<SlabPickCtx>() };
        // SAFETY: checks whether `blk` is already registered in `pc.x`.
        let p = unsafe { xlog_registered(pc.x, blk) };
        if !p.is_null() {
            // SAFETY: copies registered working page image.
            unsafe { ptr::copy_nonoverlapping(p, out_page, BLCKSZ) };
        } else {
            let buf = chain_read_buf_inner(pc.rel, blk, BUFFER_LOCK_SHARE)?;
            // SAFETY: copies share-locked buffer image.
            unsafe { ptr::copy_nonoverlapping(buf.page, out_page, BLCKSZ) };
        }
        Ok(())
    })
}

pub(crate) unsafe fn slab_pick_inner(
    rel: *mut c_void,
    x: *mut CSiftXlog,
    root: *mut u8,
    page: *mut *mut u8,
) -> Result<*mut SiftFsmSlab, SiftError> {
    let head = unsafe { (*root_slabs_hdr(root)).chain };
    let stamp = if head != 0 {
        unsafe { root_chain_stamp(root) }
    } else {
        0
    };
    let loc = unsafe { sift_f2_pg_rel_locator(rel).cast::<CRsRelLocator>() };
    let skip = if head != 0 {
        unsafe { sift_rs_fsm_chain_memo_with_free(loc, head, stamp) }
    } else {
        0
    };
    let mut pc = SlabPickCtx { rel, x };
    let mut found = false;
    let mut owner = 0u32;
    let mut idx: i32 = -1;
    let mut new_hint = 0u32;
    unsafe { *page = root };
    let prefer_partial = !unsafe { sift_fsm_meta_move_active(rel) };
    host_try(|eb| unsafe {
        sift_rs_fsm_slab_pick(
            root.cast_const(),
            prefer_partial,
            skip,
            Some(pick_read_chain_cb),
            (&raw mut pc).cast::<c_void>(),
            &mut found,
            &mut owner,
            &mut idx,
            &mut new_hint,
            eb,
        )
    })?;
    if !found {
        return Ok(ptr::null_mut());
    }
    if owner == SIFT_FSM_BLKNO {
        return Ok(unsafe { table_slabs_ptr(root_slabs_hdr(root)).add(idx as usize) });
    }
    if new_hint != 0 && head != 0 {
        unsafe { sift_rs_fsm_chain_memo_set_free(loc, head, stamp, new_hint) };
    }
    let p = unsafe { lock_and_register_chain_page(rel, x, owner)? };
    unsafe {
        *page = p;
        Ok(table_slabs_ptr(chain_slabs_hdr(p)).add(idx as usize))
    }
}

/// Direct C-ABI export replacing `sift_fsm_slab_pick`.
///
/// # Safety
/// `rel`, `x`, `root`, and `page` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_slab_pick(
    rel: *mut c_void,
    x: *mut CSiftXlog,
    root: *mut u8,
    page: *mut *mut u8,
) -> *mut SiftFsmSlab {
    pg_call_res(rel, || unsafe { slab_pick_inner(rel, x, root, page) })
}

unsafe fn lock_and_register_chain_page(
    rel: *mut c_void,
    x: *mut CSiftXlog,
    owner: u32,
) -> Result<*mut u8, SiftError> {
    let reg = unsafe { xlog_registered(x, owner) };
    if !reg.is_null() {
        return Ok(reg);
    }
    let buf = chain_read_buf_inner(rel, owner, BUFFER_LOCK_EXCLUSIVE)?;
    let mut out_p = ptr::null_mut();
    let raw_buf = buf.buf;
    let r = host_try(|eb| unsafe { sift_f2_pg_xlog_register_try(x, raw_buf, 0, &mut out_p, eb) });
    if r.is_ok() {
        let _ = buf.into_raw();
    }
    r?;
    Ok(out_p)
}

pub(crate) unsafe fn slab_take_inner(
    rel: *mut c_void,
    x: *mut CSiftXlog,
    root: *mut u8,
) -> Result<u32, SiftError> {
    let mut blk = INVALID_BLOCK_NUMBER;
    let mut mask = 0u32;
    unsafe { slab_take_window_inner(rel, x, root, 1, &mut blk, &mut mask)? };
    Ok(blk)
}

/// Direct C-ABI export replacing `sift_fsm_slab_take`.
///
/// # Safety
/// `rel`, `x`, and `root` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_slab_take(
    rel: *mut c_void,
    x: *mut CSiftXlog,
    root: *mut u8,
) -> u32 {
    let mut blk = INVALID_BLOCK_NUMBER;
    let mut mask = 0u32;
    // SAFETY: delegates to 1-block window take.
    unsafe { sift_fsm_slab_take_window(rel, x, root, 1, &mut blk, &mut mask) };
    blk
}

unsafe fn slab_set_inner(
    rel: *mut c_void,
    x: *mut CSiftXlog,
    root: *mut u8,
    owner: u32,
    blk: u32,
    free: bool,
) -> Result<(), SiftError> {
    if owner == INVALID_BLOCK_NUMBER {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {blk} is outside the metadata slabs."),
            detail: String::new(),
        });
    }
    let chain_page = if owner == SIFT_FSM_BLKNO {
        ptr::null_mut()
    } else {
        unsafe { lock_and_register_chain_page(rel, x, owner)? }
    };
    host_try(|eb| unsafe { sift_rs_fsm_slab_set_in_page(root, chain_page, owner, blk, free, eb) })
}

pub(crate) unsafe fn slab_can_put_inner(
    rel: *mut c_void,
    root: *mut u8,
    x: *mut CSiftXlog,
    blk: u32,
) -> Result<bool, SiftError> {
    let owner = unsafe { slab_owner_inner(rel, root, x, blk)? };
    Ok(owner == SIFT_FSM_BLKNO
        || !unsafe { xlog_registered(x, owner) }.is_null()
        || unsafe { (*x).n } < MAX_GENERIC_XLOG_PAGES)
}

/// Direct C-ABI export replacing `sift_fsm_slab_can_put`.
///
/// # Safety
/// `rel`, `root`, and `x` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_slab_can_put(
    rel: *mut c_void,
    root: *mut u8,
    x: *mut CSiftXlog,
    blk: u32,
) -> bool {
    pg_call_res(rel, || unsafe { slab_can_put_inner(rel, root, x, blk) })
}

pub(crate) unsafe fn slab_put_inner(
    rel: *mut c_void,
    x: *mut CSiftXlog,
    root: *mut u8,
    blk: u32,
) -> Result<(), SiftError> {
    let owner = unsafe { slab_owner_inner(rel, root, x, blk)? };
    unsafe { slab_set_inner(rel, x, root, owner, blk, true) }
}

/// Direct C-ABI export replacing `sift_fsm_slab_put`.
///
/// # Safety
/// `rel`, `x`, and `root` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_slab_put(
    rel: *mut c_void,
    x: *mut CSiftXlog,
    root: *mut u8,
    blk: u32,
) {
    pg_call_res(rel, || unsafe { slab_put_inner(rel, x, root, blk) });
}

pub(crate) unsafe fn slab_mark_inner(
    rel: *mut c_void,
    blk: *const u32,
    n: c_int,
    free: bool,
) -> Result<(), SiftError> {
    if n <= 0 || blk.is_null() {
        return Ok(());
    }
    let mut idx = 0usize;
    let total = n as usize;
    while idx < total {
        let mut x = PgXlog::start(rel, INVALID_BUFFER)?;
        let root_buf = PgBuf::read(rel, SIFT_FSM_BLKNO, BUFFER_LOCK_EXCLUSIVE)?;
        let root = x.register_owned(root_buf, 0)?;
        while idx < total {
            let b = unsafe { *blk.add(idx) };
            let owner = unsafe { slab_owner_inner(rel, root, &mut x.raw, b)? };
            if owner != SIFT_FSM_BLKNO
                && x.raw.n == MAX_GENERIC_XLOG_PAGES
                && unsafe { xlog_registered(&x.raw, owner) }.is_null()
            {
                break;
            }
            unsafe { slab_set_inner(rel, &mut x.raw, root, owner, b, free)? };
            idx += 1;
        }
        unsafe { sift_fsm_root_seal(root) };
        x.finish()?;
    }
    Ok(())
}

/// Direct C-ABI export replacing `sift_fsm_slab_mark`.
///
/// # Safety
/// `rel` and `blk[0..n]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_slab_mark(
    rel: *mut c_void,
    blk: *const u32,
    n: c_int,
    free: bool,
) {
    pg_call_res(rel, || unsafe { slab_mark_inner(rel, blk, n, free) });
}

/// Direct C-ABI export replacing `sift_fsm_recycle_empty_slabs`.
///
/// # Safety
/// `c` must be a valid `FsmCtx`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_recycle_empty_slabs(c: *mut CFsmCtx, limit: u32) -> u32 {
    // SAFETY: delegates to Rust slab reclaim batch.
    unsafe { sift_fsm_recycle_slabs_batch(c.cast::<c_void>(), limit, false) }
}

/// Direct C-ABI export replacing `sift_fsm_recycle_tail_slabs`.
///
/// # Safety
/// `c` must be a valid `FsmCtx`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_recycle_tail_slabs(c: *mut CFsmCtx) {
    // SAFETY: delegates to Rust slab reclaim batch in truncating mode.
    unsafe {
        let _ = sift_fsm_recycle_slabs_batch(c.cast::<c_void>(), u32::MAX, true);
    }
}
