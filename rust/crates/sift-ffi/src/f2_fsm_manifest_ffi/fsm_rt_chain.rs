//! Rust runtime orchestration for Format 2 FSM slab chain & list operations
//! (`core/f2/fsm/chain.c` + `core/f2/fsm/lists.c`), replacing `src/host_pg/core_f2_fsm_chain_pg.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_fsm::wire::{
    SIFT_FSM_CHAIN_SLABS, SIFT_FSM_ROOT_SLABS, SIFT_FSM_ROOT_SLABS_V3, SIFT_FSM_SLABS_OFF,
    SIFT_FSM_STAMP_OFF, SIFT_FSM_STRUCT_FENCE_OFF, SIFT_FSM_VERSION, SiftFsmMetaPageData,
    SiftFsmSlab,
};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD};
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_limit_get, sift_host_realloc};
use crate::f2_fsm_manifest_ffi::CSiftFsmSlabTableHdr;
use crate::f2_fsm_manifest_ffi::fsm_alloc_ffi::{
    sift_rs_fsm_slab_flip_and_update, sift_rs_fsm_spill_root_slab,
};
use crate::f2_fsm_manifest_ffi::fsm_core::sift_fsm_slab_insert;
use crate::f2_fsm_manifest_ffi::fsm_ops::{
    sift_rs_fsm_check_chain_page, sift_rs_fsm_dir_choose_take, sift_rs_fsm_slab_first_free,
};
use crate::f2_fsm_manifest_ffi::fsm_ops_ext::{
    sift_fsm_slab_page_seal, sift_rs_fsm_dir_find, sift_rs_fsm_index_slabs,
    sift_rs_fsm_init_chain_page,
};
use crate::f2_fsm_manifest_ffi::fsm_rt_core::set_chain_flag_inner;
use crate::f2_fsm_manifest_ffi::fsm_rt_slab::sift_fsm_slab_add;
use crate::f2_fsm_manifest_ffi::pg_io::{
    BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, CFsmCtx, CSiftFsmSlabDir, CSiftXlog,
    GENERIC_XLOG_FULL_IMAGE, MAX_GENERIC_XLOG_PAGES, PgBuf, SIFT_FSM_BLKNO, pg_call_res,
    rel_nblocks, sift_f2_pg_buf_blkno, sift_f2_pg_xlog_register_try,
};
use crate::guard::host_try;
use crate::r3_f2_fm_ffi::fsm_rehome_coalesce::sift_fsm_meta_move_active;

const CHAIN_SLABS_OFF: usize = SIFT_PAGE_DATA_OFFSET + 16;
const ROOT_SLABS_OFF: usize = SIFT_PAGE_DATA_OFFSET + SIFT_FSM_SLABS_OFF;

#[inline]
unsafe fn palloc_cur(bytes: usize, zero: bool) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let sz = bytes.max(1);
    // SAFETY: allocates in PG `CurrentMemoryContext` under `SIFT_HOST_TRY`.
    let p = unsafe { sift_host_alloc(ptr::null_mut(), ptr::null_mut(), sz, 0, zero, &mut eb) };
    if p.is_null() {
        return Err(SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(p.cast::<u8>())
}

#[inline]
unsafe fn repalloc_cur(ptr_in: *mut u8, bytes: usize) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let sz = bytes.max(1);
    // SAFETY: reallocates PG `palloc` pointer under `SIFT_HOST_TRY`.
    let p = unsafe { sift_host_realloc(ptr_in.cast::<c_void>(), ptr::null_mut(), sz, &mut eb) };
    if p.is_null() {
        return Err(SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(p.cast::<u8>())
}

#[inline]
pub(crate) unsafe fn fsm_meta_mut<'a>(root: *mut u8) -> &'a mut SiftFsmMetaPageData {
    // SAFETY: caller provides a valid BLCKSZ FSM root page.
    unsafe {
        &mut *root
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<SiftFsmMetaPageData>()
    }
}

#[inline]
pub(crate) unsafe fn root_slabs_hdr(root: *mut u8) -> *mut CSiftFsmSlabTableHdr {
    // SAFETY: `ROOT_SLABS_OFF` is within BLCKSZ.
    unsafe { root.add(ROOT_SLABS_OFF).cast::<CSiftFsmSlabTableHdr>() }
}

#[inline]
pub(crate) unsafe fn chain_slabs_hdr(page: *mut u8) -> *mut CSiftFsmSlabTableHdr {
    // SAFETY: `CHAIN_SLABS_OFF` is within BLCKSZ.
    unsafe { page.add(CHAIN_SLABS_OFF).cast::<CSiftFsmSlabTableHdr>() }
}

#[inline]
unsafe fn table_of(d: &CSiftFsmSlabDir, p: c_int) -> *mut CSiftFsmSlabTableHdr {
    // SAFETY: `p < d.npages` and `d.page[p]` is a valid BLCKSZ page.
    let pg = unsafe { *d.page.add(p as usize) };
    if p == 0 {
        // SAFETY: `pg` is the root page.
        unsafe { root_slabs_hdr(pg) }
    } else {
        // SAFETY: `pg` is a chain page.
        unsafe { chain_slabs_hdr(pg) }
    }
}

#[inline]
pub(crate) unsafe fn table_slabs_ptr(t: *mut CSiftFsmSlabTableHdr) -> *mut SiftFsmSlab {
    // SAFETY: `SiftFsmSlab` array immediately follows the 8-byte `SiftFsmSlabTable` header.
    unsafe { t.add(1).cast::<SiftFsmSlab>() }
}

#[inline]
unsafe fn root_slabs_cap(root: *const u8) -> u32 {
    // `pd_upper` is u16 at offset 14 in `PageHeaderData`
    // SAFETY: `root` is a valid BLCKSZ page.
    let pd_upper = unsafe { ptr::read_unaligned(root.add(14).cast::<u16>()) } as usize;
    if pd_upper == SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_FENCE_OFF {
        SIFT_FSM_ROOT_SLABS as u32
    } else {
        SIFT_FSM_ROOT_SLABS_V3 as u32
    }
}

#[inline]
unsafe fn root_chain_stamp_ptr(root: *mut u8) -> *mut u64 {
    // SAFETY: `SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STAMP_OFF` is aligned within BLCKSZ.
    unsafe {
        root.add(SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STAMP_OFF)
            .cast::<u64>()
    }
}

#[inline]
pub(crate) unsafe fn root_chain_stamp(root: *mut u8) -> u64 {
    // SAFETY: reads version and `pd_lower` of root page.
    unsafe {
        let ver = fsm_meta_mut(root).version;
        let pd_lower = ptr::read_unaligned(root.add(12).cast::<u16>()) as usize;
        let used = pd_lower.saturating_sub(SIFT_PAGE_DATA_OFFSET);
        if ver == SIFT_FSM_VERSION || used == SIFT_PAGE_PAYLOAD {
            *root_chain_stamp_ptr(root)
        } else {
            0
        }
    }
}

#[inline]
pub(crate) unsafe fn xlog_registered(x: *const CSiftXlog, blk: u32) -> *mut u8 {
    if x.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `x` is a valid `CSiftXlog`.
    let xr = unsafe { &*x };
    for i in 0..xr.n.max(0) as usize {
        // SAFETY: `xr.buf[i]` is a valid registered PG buffer.
        if unsafe { sift_f2_pg_buf_blkno(xr.buf[i]) } == blk {
            return xr.page[i];
        }
    }
    ptr::null_mut()
}

pub(crate) fn chain_read_buf_inner(
    rel: *mut c_void,
    blk: u32,
    mode: c_int,
) -> Result<PgBuf, SiftError> {
    let buf = PgBuf::read(rel, blk, mode)?;
    host_try(|eb| {
        // SAFETY: validates chain page header/checksum.
        unsafe { sift_rs_fsm_check_chain_page(buf.page.cast_const(), blk, eb) }
    })?;
    Ok(buf)
}

/// Direct C-ABI export replacing `sift_fsm_chain_read_buf`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_chain_read_buf(rel: *mut c_void, blk: u32, mode: c_int) -> i32 {
    pg_call_res(rel, || Ok(chain_read_buf_inner(rel, blk, mode)?.into_raw()))
}

unsafe fn index_slabs_inner(d: &mut CSiftFsmSlabDir) -> Result<(), SiftError> {
    let mut total = 0u32;
    for p in 0..d.npages {
        // SAFETY: `p < d.npages`.
        total += unsafe { (*table_of(d, p)).nslabs };
    }
    d.n = total;
    let cap_n = (total as usize).max(1);
    // SAFETY: reallocates `d.slab` and `d.on` in `CurrentMemoryContext`.
    d.slab = unsafe { repalloc_cur(d.slab.cast(), cap_n * size_of::<*mut SiftFsmSlab>())?.cast() };
    // SAFETY: reallocates `d.on`.
    d.on = unsafe { repalloc_cur(d.on.cast(), cap_n * size_of::<c_int>())?.cast() };
    let mut hosts = vec![false; cap_n];
    let mut k = 0usize;
    for p in 0..d.npages {
        // SAFETY: `p < d.npages`.
        let t = unsafe { table_of(d, p) };
        // SAFETY: `t` is valid.
        let ns = unsafe { (*t).nslabs } as usize;
        // SAFETY: `table_slabs_ptr` points to `ns` slabs.
        let sp = unsafe { table_slabs_ptr(t) };
        for i in 0..ns {
            // SAFETY: `k < cap_n`.
            unsafe {
                *d.slab.add(k) = sp.add(i);
                *d.on.add(k) = p;
            }
            hosts[k] = p > 0 && i == 0;
            k += 1;
        }
    }
    let words = total.div_ceil(64);
    let words_alloc = (words as usize).max(1);
    d.has_free_words = words;
    // SAFETY: reallocates bitmaps.
    d.has_free_bits =
        unsafe { repalloc_cur(d.has_free_bits.cast(), words_alloc * size_of::<u64>())?.cast() };
    // SAFETY: reallocates partial bitmap.
    d.has_partial_bits =
        unsafe { repalloc_cur(d.has_partial_bits.cast(), words_alloc * size_of::<u64>())?.cast() };
    // SAFETY: builds sorted slab index and O(1) free-slab bitmaps.
    unsafe {
        sift_rs_fsm_index_slabs(
            d.slab,
            d.on,
            hosts.as_ptr(),
            d.n,
            d.has_free_bits,
            d.has_partial_bits,
            words_alloc as u32,
            &mut d.lowest_free,
            &mut d.lowest_partial,
        );
    }
    Ok(())
}

unsafe fn add_page_inner(
    d: &mut CSiftFsmSlabDir,
    blk: u32,
    page: *mut u8,
    own: bool,
) -> Result<(), SiftError> {
    if d.npages == d.maxpages {
        d.maxpages *= 2;
        let mp = d.maxpages as usize;
        // SAFETY: grows slab directory page arrays.
        d.blk = unsafe { repalloc_cur(d.blk.cast(), mp * size_of::<u32>())?.cast() };
        // SAFETY: grows page pointer array.
        d.page = unsafe { repalloc_cur(d.page.cast(), mp * size_of::<*mut u8>())?.cast() };
        // SAFETY: grows ownership flags array.
        d.own = unsafe { repalloc_cur(d.own.cast(), mp * size_of::<bool>())?.cast() };
    }
    let idx = d.npages as usize;
    // SAFETY: `idx < d.maxpages`.
    unsafe {
        *d.blk.add(idx) = blk;
        *d.page.add(idx) = page;
        *d.own.add(idx) = own;
    }
    d.npages += 1;
    Ok(())
}

pub(crate) unsafe fn dir_read_inner(
    rel: *mut c_void,
    root: *mut u8,
    x: *mut CSiftXlog,
) -> Result<CSiftFsmSlabDir, SiftError> {
    // SAFETY: reads root slab count and cap.
    let nslabs = unsafe { (*root_slabs_hdr(root)).nslabs };
    // SAFETY: reads root slab capacity.
    let cap = unsafe { root_slabs_cap(root) };
    if nslabs > cap {
        return Err(SiftError::CorruptIndex {
            msg: format!("The allocator root lists {nslabs} metadata slabs, more than it holds."),
            detail: String::new(),
        });
    }
    let maxpages = 4usize;
    let mut d = CSiftFsmSlabDir {
        rel,
        x,
        n: 0,
        // SAFETY: allocates initial directory arrays in `CurrentMemoryContext`.
        slab: unsafe { palloc_cur(size_of::<*mut SiftFsmSlab>(), false)?.cast() },
        // SAFETY: allocates `on` array.
        on: unsafe { palloc_cur(size_of::<c_int>(), false)?.cast() },
        // SAFETY: allocates zeroed bitmap.
        has_free_bits: unsafe { palloc_cur(size_of::<u64>(), true)?.cast() },
        // SAFETY: allocates zeroed partial bitmap.
        has_partial_bits: unsafe { palloc_cur(size_of::<u64>(), true)?.cast() },
        has_free_words: 0,
        lowest_free: -1,
        lowest_partial: -1,
        npages: 0,
        maxpages: maxpages as c_int,
        // SAFETY: allocates block list.
        blk: unsafe { palloc_cur(maxpages * size_of::<u32>(), false)?.cast() },
        // SAFETY: allocates page list.
        page: unsafe { palloc_cur(maxpages * size_of::<*mut u8>(), false)?.cast() },
        // SAFETY: allocates own list.
        own: unsafe { palloc_cur(maxpages * size_of::<bool>(), false)?.cast() },
    };
    // SAFETY: adds root page at slot 0.
    unsafe { add_page_inner(&mut d, SIFT_FSM_BLKNO, root, false)? };
    // SAFETY: reads initial chain head from root.
    let mut blk = unsafe { (*root_slabs_hdr(root)).chain };
    let nblocks = rel_nblocks(rel)?;
    while blk != 0 {
        if (d.npages as u32) > nblocks {
            return Err(SiftError::CorruptIndex {
                msg: "The chain of metadata slabs loops.".to_owned(),
                detail: String::new(),
            });
        }
        // SAFETY: checks whether `blk` is already registered in `x`.
        let reg = unsafe { xlog_registered(x, blk) };
        let (page, own) = if !reg.is_null() {
            (reg, false)
        } else {
            let buf = chain_read_buf_inner(rel, blk, BUFFER_LOCK_SHARE)?;
            // SAFETY: allocates BLCKSZ copy in `CurrentMemoryContext`.
            let copy = unsafe { palloc_cur(BLCKSZ, false)? };
            // SAFETY: copies locked page image into `copy`.
            unsafe { ptr::copy_nonoverlapping(buf.page, copy, BLCKSZ) };
            drop(buf);
            (copy, true)
        };
        // SAFETY: appends chain page to directory.
        unsafe { add_page_inner(&mut d, blk, page, own)? };
        // SAFETY: reads next chain block pointer.
        blk = unsafe { (*table_of(&d, d.npages - 1)).chain };
    }
    // SAFETY: indexes all collected slabs.
    unsafe { index_slabs_inner(&mut d)? };
    Ok(d)
}

/// Direct C-ABI export replacing `sift_fsm_dir_read`.
///
/// # Safety
/// `rel` and `root` must be valid; `x` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_dir_read(
    rel: *mut c_void,
    root: *mut u8,
    x: *mut CSiftXlog,
) -> CSiftFsmSlabDir {
    pg_call_res(rel, || {
        // SAFETY: caller upholds `rel`, `root`, `x` validity.
        unsafe { dir_read_inner(rel, root, x) }
    })
}

/// Direct C-ABI export replacing `sift_fsm_dir_free`.
///
/// # Safety
/// `d` must be a valid `SiftFsmSlabDir` created by `sift_fsm_dir_read`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_dir_free(d: *mut CSiftFsmSlabDir) {
    // SAFETY: caller passes valid `SiftFsmSlabDir`.
    let Some(dir) = (unsafe { d.as_mut() }) else {
        return;
    };
    if dir.blk.is_null() {
        return;
    }
    for p in 0..dir.npages as usize {
        // SAFETY: frees owned BLCKSZ page copies.
        unsafe {
            if *dir.own.add(p) {
                sift_host_free((*dir.page.add(p)).cast());
            }
        }
    }
    // SAFETY: frees directory arrays allocated via `sift_host_alloc`.
    unsafe {
        sift_host_free(dir.blk.cast());
        sift_host_free(dir.page.cast());
        sift_host_free(dir.own.cast());
        sift_host_free(dir.slab.cast());
        sift_host_free(dir.on.cast());
        sift_host_free(dir.has_free_bits.cast());
        sift_host_free(dir.has_partial_bits.cast());
    }
    dir.blk = ptr::null_mut();
}

unsafe fn dir_writable(
    d: &mut CSiftFsmSlabDir,
    p: c_int,
) -> Result<*mut CSiftFsmSlabTableHdr, SiftError> {
    // SAFETY: checks whether page `p` is an un-registered copy needing GenericXLog registration.
    if !d.x.is_null() && unsafe { *d.own.add(p as usize) } {
        // SAFETY: reads block number and locks chain page exclusively.
        let blk = unsafe { *d.blk.add(p as usize) };
        let buf = chain_read_buf_inner(d.rel, blk, BUFFER_LOCK_EXCLUSIVE)?;
        // SAFETY: captures old page pointer and slab table base before swapping.
        let old_page = unsafe { *d.page.add(p as usize) };
        // SAFETY: old table pointer.
        let old_slabs = unsafe { table_slabs_ptr(table_of(d, p)) };
        let mut new_page = ptr::null_mut();
        let raw_buf = buf.buf;
        let res = host_try(|eb| {
            // SAFETY: registers chain page buffer into `d.x` under `SIFT_HOST_TRY`.
            unsafe { sift_f2_pg_xlog_register_try(d.x, raw_buf, 0, &mut new_page, eb) }
        });
        if res.is_ok() {
            let _ = buf.into_raw();
        }
        res?;
        // SAFETY: updates directory entry and rebases slab pointers on page `p`.
        unsafe {
            *d.page.add(p as usize) = new_page;
            *d.own.add(p as usize) = false;
            let new_slabs = table_slabs_ptr(table_of(d, p));
            for k in 0..d.n as usize {
                if *d.on.add(k) == p {
                    let off = (*d.slab.add(k)).offset_from(old_slabs) as usize;
                    *d.slab.add(k) = new_slabs.add(off);
                }
            }
            sift_host_free(old_page.cast());
        }
    }
    // SAFETY: returns table pointer for page `p`.
    Ok(unsafe { table_of(d, p) })
}

#[inline]
unsafe fn dir_changed(d: &CSiftFsmSlabDir, p: c_int) {
    if p > 0 {
        // SAFETY: seals modified chain page `p`.
        unsafe { sift_fsm_slab_page_seal(*d.page.add(p as usize)) };
    }
}

/// Direct C-ABI export replacing `sift_fsm_dir_find`.
///
/// # Safety
/// `d` must be a valid `SiftFsmSlabDir`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_dir_find(d: *const CSiftFsmSlabDir, blk: u32) -> c_int {
    // SAFETY: forwards to sorted binary search.
    let Some(dir) = (unsafe { d.as_ref() }) else {
        return -1;
    };
    // SAFETY: `dir.slab` holds `dir.n` valid slab pointers.
    unsafe { sift_rs_fsm_dir_find(dir.slab.cast::<*const SiftFsmSlab>(), dir.n, blk) }
}

/// Direct C-ABI export replacing `sift_fsm_dir_fits`.
///
/// # Safety
/// `d` must be a valid `SiftFsmSlabDir`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_dir_fits(d: *const CSiftFsmSlabDir, blk: u32) -> bool {
    // SAFETY: `d` is valid.
    let dir = unsafe { &*d };
    // SAFETY: looks up slab containing `blk`.
    let k = unsafe { sift_fsm_dir_find(d, blk) };
    if k < 0 {
        return true;
    }
    // SAFETY: checks page ownership and GenericXLog slot capacity.
    unsafe {
        let p = *dir.on.add(k as usize);
        p == 0 || !*dir.own.add(p as usize) || (*dir.x).n < MAX_GENERIC_XLOG_PAGES
    }
}

unsafe fn dir_flip(
    d: &mut CSiftFsmSlabDir,
    k: c_int,
    blk: u32,
    free: bool,
) -> Result<(), SiftError> {
    // SAFETY: `k` is a valid slab index.
    let p = unsafe { *d.on.add(k as usize) };
    // SAFETY: ensures page `p` is registered and writable.
    let tbl = unsafe { dir_writable(d, p)? };
    // SAFETY: checks whether slab `k` is the host slab of chain page `p`.
    let chain_host = p > 0 && unsafe { *d.slab.add(k as usize) == table_slabs_ptr(tbl) };
    host_try(|eb| {
        // SAFETY: flips slab bit and updates O(1) directory bitmaps.
        unsafe {
            sift_rs_fsm_slab_flip_and_update(
                *d.slab.add(k as usize),
                blk,
                free,
                chain_host,
                k,
                d.has_free_bits,
                d.has_partial_bits,
                d.has_free_words,
                &mut d.lowest_free,
                &mut d.lowest_partial,
                eb,
            )
        }
    })?;
    // SAFETY: updates root `meta_free_count` and seals chain page if `p > 0`.
    unsafe {
        let m = fsm_meta_mut(*d.page);
        if free {
            m.meta_free_count = m.meta_free_count.wrapping_add(1);
        } else {
            m.meta_free_count = m.meta_free_count.wrapping_sub(1);
        }
        dir_changed(d, p);
    }
    Ok(())
}

pub(crate) unsafe fn dir_put_inner(d: *mut CSiftFsmSlabDir, blk: u32) -> Result<(), SiftError> {
    let dir = unsafe { &mut *d };
    let k = unsafe { sift_fsm_dir_find(dir, blk) };
    if k < 0 {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "Block {blk} is freed or taken as a metadata page and is in no metadata slab."
            ),
            detail: String::new(),
        });
    }
    unsafe { dir_flip(dir, k, blk, true) }
}

/// Direct C-ABI export replacing `sift_fsm_dir_put`.
///
/// # Safety
/// `d` must be a valid `SiftFsmSlabDir`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_dir_put(d: *mut CSiftFsmSlabDir, blk: u32) {
    let rel = unsafe { (*d).rel };
    pg_call_res(rel, || unsafe { dir_put_inner(d, blk) });
}

pub(crate) unsafe fn dir_take_inner(d: *mut CSiftFsmSlabDir) -> Result<u32, SiftError> {
    let dir = unsafe { &mut *d };
    let move_active = unsafe { sift_fsm_meta_move_active(dir.rel) };
    let low = sift_rs_fsm_dir_choose_take(dir.n, dir.lowest_free, dir.lowest_partial, move_active);
    if low < 0 {
        return Ok(INVALID_BLOCK_NUMBER);
    }
    let blk = unsafe { sift_rs_fsm_slab_first_free(*dir.slab.add(low as usize)) };
    unsafe { dir_flip(dir, low, blk, false)? };
    Ok(blk)
}

/// Direct C-ABI export replacing `sift_fsm_dir_take`.
///
/// # Safety
/// `d` must be a valid `SiftFsmSlabDir`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_dir_take(d: *mut CSiftFsmSlabDir) -> u32 {
    let rel = unsafe { (*d).rel };
    pg_call_res(rel, || unsafe { dir_take_inner(d) })
}

pub(crate) unsafe fn dir_add_inner(
    d: *mut CSiftFsmSlabDir,
    c: *mut CFsmCtx,
    start: u32,
    nblocks: u32,
) -> Result<(), SiftError> {
    let dir = unsafe { &mut *d };
    let root = unsafe { *dir.page };
    let root_cap =
        unsafe { sift_host_limit_get(c"fsm_root_slabs".as_ptr(), SIFT_FSM_ROOT_SLABS as i64) }
            as u32;
    if unsafe { (*root_slabs_hdr(root)).nslabs } < root_cap {
        unsafe { sift_fsm_slab_add(root, start, nblocks) };
    } else {
        unsafe { *root_chain_stamp_ptr(root) = (*root_chain_stamp_ptr(root)).wrapping_add(1) };
        let chain_cap = unsafe {
            sift_host_limit_get(c"fsm_chain_slabs".as_ptr(), SIFT_FSM_CHAIN_SLABS as i64)
        } as u32;
        let mut p: c_int = 1;
        while p < dir.npages && unsafe { (*table_of(dir, p)).nslabs } >= chain_cap {
            p += 1;
        }
        if p == dir.npages {
            let last = dir.npages - 1;
            let buf = PgBuf::new_blk(dir.rel, start)?;
            let mut page = ptr::null_mut();
            let raw_buf = buf.buf;
            let res = host_try(|eb| unsafe {
                sift_f2_pg_xlog_register_try(dir.x, raw_buf, GENERIC_XLOG_FULL_IMAGE, &mut page, eb)
            });
            if res.is_ok() {
                let _ = buf.into_raw();
            }
            res?;
            host_try(|eb| unsafe { sift_rs_fsm_init_chain_page(page, start, nblocks, eb) })?;
            unsafe {
                (*dir_writable(dir, last)?).chain = start;
                dir_changed(dir, last);
                if last == 0 {
                    set_chain_flag_inner(&*c, dir.x, true)?;
                }
                fsm_meta_mut(root).meta_free_count += nblocks - 1;
                add_page_inner(dir, start, page, false)?;
            }
        } else {
            unsafe {
                let t = dir_writable(dir, p)?;
                let _ = sift_fsm_slab_insert(t, start, nblocks);
                fsm_meta_mut(root).meta_free_count += nblocks;
                dir_changed(dir, p);
            }
        }
    }
    unsafe { index_slabs_inner(dir) }
}

/// Direct C-ABI export replacing `sift_fsm_dir_add`.
///
/// # Safety
/// `d` and `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_dir_add(
    d: *mut CSiftFsmSlabDir,
    c: *mut CFsmCtx,
    start: u32,
    nblocks: u32,
) {
    let rel = unsafe { (*d).rel };
    pg_call_res(rel, || unsafe { dir_add_inner(d, c, start, nblocks) });
}

pub(crate) unsafe fn spill_root_slab_inner(
    c: *mut CFsmCtx,
    x: *mut CSiftXlog,
    root: *mut u8,
    capacity: u32,
) -> Result<bool, SiftError> {
    let rel = unsafe { (*c).rel };
    if unsafe { (*root_slabs_hdr(root)).nslabs } <= capacity {
        return Ok(true);
    }
    let mut d = unsafe { dir_read_inner(rel, root, x)? };
    let mut chain_page: *mut u8 = ptr::null_mut();
    let mut chain_blk = 0u32;
    for p in 1..d.npages {
        if unsafe { (*table_of(&d, p)).nslabs } < SIFT_FSM_CHAIN_SLABS as u32 {
            let _ = unsafe { dir_writable(&mut d, p)? };
            chain_page = unsafe { *d.page.add(p as usize) };
            chain_blk = unsafe { *d.blk.add(p as usize) };
            break;
        }
    }
    let mut new_img = [0u8; BLCKSZ];
    let mut action: i32 = 0;
    let mut new_blk = 0u32;
    let res = host_try(|eb| unsafe {
        sift_rs_fsm_spill_root_slab(
            root,
            chain_page,
            chain_blk,
            new_img.as_mut_ptr(),
            capacity,
            &mut action,
            &mut new_blk,
            eb,
        )
    });
    unsafe { sift_fsm_dir_free(&mut d) };
    res?;
    if action == 1 {
        return Ok(false);
    }
    if action == 3 {
        let buf = PgBuf::new_blk(rel, new_blk)?;
        let mut page = ptr::null_mut();
        let raw_buf = buf.buf;
        let r2 = host_try(|eb| unsafe {
            sift_f2_pg_xlog_register_try(x, raw_buf, GENERIC_XLOG_FULL_IMAGE, &mut page, eb)
        });
        if r2.is_ok() {
            let _ = buf.into_raw();
        }
        r2?;
        unsafe {
            ptr::copy_nonoverlapping(new_img.as_ptr(), page, BLCKSZ);
            set_chain_flag_inner(&*c, x, true)?;
        }
    }
    Ok(true)
}

/// Direct C-ABI export replacing `sift_fsm_spill_root_slab`.
///
/// # Safety
/// `c`, `x`, and `root` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_spill_root_slab(
    c: *mut CFsmCtx,
    x: *mut CSiftXlog,
    root: *mut u8,
    capacity: u32,
) -> bool {
    let rel = unsafe { (*c).rel };
    pg_call_res(rel, || unsafe {
        spill_root_slab_inner(c, x, root, capacity)
    })
}
