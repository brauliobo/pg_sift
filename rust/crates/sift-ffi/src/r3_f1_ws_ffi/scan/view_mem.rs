//! Live C-ABI cutover for `src/col/f1/scan/{view.c,memload.c,hfblocks.c,dvec.c}`.

use crate::guard::host_try;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI64, Ordering};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::INVALID_XID;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::ctest::SiftColPredC;
use crate::flip2_f1::misc_state::SiftKeyRangeC;
use crate::r3_f1_ws_ffi::abi::{
    SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_IN, SIFT_COLOP_LE, SIFT_COLOP_LT,
};
use crate::r3_f1_ws_ffi::abi_src::{SiftColSourceC, SiftDirSnapshotC};
use crate::r3_f1_ws_ffi::scan::source::scan_add_mem_impl;
use crate::r3_f1_ws_ffi::scan::unit::col_hf_deleted_impl;
use crate::r3_f1_ws_ffi::scan::{
    COLO_TABLE, SIFT_COLO_NOWBUF, r3_c_dir_bytes, r3_c_dir_copy_try, r3_c_dir_read_try,
    r3_c_dvec_open_try, r3_c_rel_nblocks_try, r3_c_tomb_deleted_offsets_try,
};
use crate::r3_f1_ws_ffi::wbuf::batches::sift_rs_cwbuf_batches_keys;
use crate::r3_f1_ws_ffi::wbuf::core_wbuf::sift_cwbuf_key_leaf;
use crate::r3_f1_ws_ffi::wbuf::pending::cwbuf_flush_impl;
use crate::r3_f1_ws_ffi::wbuf::{
    SIFT_SEG_WBUF_OPEN, SIFT_SEG_WBUF_SEALED, SiftCWbufKeysC, SiftCWbufTokenC, block_sb,
};
use crate::r3_f1_ws_ffi::{pg_alloc, pg_free};

const COLVIEW_DIR_OFF: usize = size_of::<ColViewHdrC>();

#[repr(C)]
#[derive(Copy, Clone)]
struct ColViewHdrC {
    heap_sbs: u32,
    ends: bool,
}
const SIFT_SEG_ROOTS: u16 = 4;
const HF_BLOCKS_MAX: u32 = 1 << 17;
const HF_SEEN_MAX: u32 = 1 << 24;
const HF_GONE: u8 = 1;
const HF_ANY: u8 = 2;

/// Global hit counter matching `int64 sift_col_hf_block_hits` in `hfblocks.c`.
#[unsafe(no_mangle)]
pub static sift_col_hf_block_hits: AtomicI64 = AtomicI64::new(0);

#[repr(C)]
#[derive(Copy, Clone)]
struct ColHfBlockC {
    blk: u32,
    used: bool,
    have: u8,
    ok: bool,
    any: bool,
    gone: [u64; SIFT_OFFMASK_WORDS],
}

#[repr(C)]
struct ColHfBlocksC {
    hf_gen: u64,
    cap: u32,
    n: u32,
    nseen: u32,
    e: *mut ColHfBlockC,
    seen: *mut u64,
}

#[inline]
const fn hash_u32(mut x: u32) -> u32 {
    // PostgreSQL `hash_uint32` / simple avalanche for open addressing (internal table only).
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

// ---- view.c ----

pub(crate) unsafe fn scan_view_load_impl(
    src: *mut c_void,
    heap: *mut c_void,
    view: *const c_void,
    keys: *const SiftKeyRangeC,
) -> Result<bool, SiftError> {
    let sp = src as *mut SiftColSourceC;
    if !view.is_null() {
        // SAFETY: `view` starts with `ColViewHdrC` (8 bytes) followed by `SiftDirSnapshot`.
        let (hdr, dir_src) = unsafe {
            let vh = view as *const ColViewHdrC;
            (*vh, vh.add(1).cast::<c_void>())
        };
        let mut dir_copy: *mut c_void = ptr::null_mut();
        // SAFETY: copies `SiftDirSnapshot` via `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { r3_c_dir_copy_try(dir_src, &mut dir_copy, eb) })?;
        // SAFETY: `sp` points to a valid `SiftColSource`.
        unsafe {
            (*sp).dir = dir_copy.cast::<SiftDirSnapshotC>();
            (*sp).heap_sbs = hdr.heap_sbs;
        }
        return Ok(hdr.ends);
    }
    // SAFETY: `sp` points to a valid `SiftColSource`.
    let (index, flags) = unsafe { ((*sp).index, (*sp).flags) };
    // SAFETY: flushes pending rows of this backend.
    let _ = unsafe { cwbuf_flush_impl(index)? };
    let mut nblocks: u32 = 0;
    // SAFETY: reads heap block count via `SIFT_HOST_TRY`.
    host_try(|eb| unsafe { r3_c_rel_nblocks_try(heap, &mut nblocks, eb) })?;
    let scope = (flags & crate::r3_f1_ws_ffi::scan::SIFT_COLO_SCOPE) != 0;
    let mut dir: *mut c_void = ptr::null_mut();
    // SAFETY: reads directory snapshot via `SIFT_HOST_TRY`.
    host_try(|eb| unsafe { r3_c_dir_read_try(index, scope, keys, &mut dir, eb) })?;
    let heap_sbs = if nblocks == 0 {
        0
    } else {
        block_sb(nblocks - 1) + 1
    };
    // SAFETY: `sp` points to a valid `SiftColSource`.
    unsafe {
        (*sp).dir = dir.cast::<SiftDirSnapshotC>();
        (*sp).heap_sbs = heap_sbs;
        if !keys.is_null() {
            (*sp).keys = *keys;
        }
    }
    Ok(false)
}

/// C-ABI FFI entrypoint for `scan_view_load`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scan_view_load(
    src: *mut c_void,
    heap: *mut c_void,
    view: *const c_void,
    keys: *const SiftKeyRangeC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let ends = unsafe { scan_view_load_impl(src, heap, view, keys)? };
        // SAFETY: `out` is valid.
        unsafe { *out = ends };
        Ok(())
    })
}

/// Direct infallible C-ABI export of `sift_col_view_size`.
///
/// # Safety
/// `src` must be a valid `SiftColSource*`.
pub unsafe extern "C" fn sift_col_view_size(src: *const c_void) -> usize {
    // SAFETY: `src` points to a valid `SiftColSource`.
    unsafe {
        let dir = (*(src as *const SiftColSourceC)).dir.cast::<c_void>();
        COLVIEW_DIR_OFF + r3_c_dir_bytes(dir)
    }
}

/// Direct infallible C-ABI export of `sift_col_view_export`.
///
/// # Safety
/// `src` and `buf` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_view_export(src: *const c_void, buf: *mut c_void) {
    // SAFETY: `src` points to a valid `SiftColSource`; `buf` has space for header + dir.
    unsafe {
        let sp = &*(src as *const SiftColSourceC);
        let dir = sp.dir.cast::<c_void>();
        let bytes = r3_c_dir_bytes(dir);
        let hdr = buf as *mut ColViewHdrC;
        *hdr = ColViewHdrC {
            heap_sbs: sp.heap_sbs,
            ends: true,
        };
        ptr::copy_nonoverlapping(dir.cast::<u8>(), hdr.add(1).cast::<u8>(), bytes);
    }
}

// ---- memload.c ----

pub(crate) unsafe fn scan_load_wbuf_keys_impl(
    src: *mut c_void,
    keys: *const SiftCWbufKeysC,
) -> Result<(), SiftError> {
    let sp = src as *mut SiftColSourceC;
    // SAFETY: `sp` points to a valid `SiftColSource`.
    let (index, mcxt, schema, dir, nwtok_cur) = unsafe {
        (
            (*sp).index,
            (*sp).mcxt,
            (*sp).schema,
            (*sp).dir,
            (*sp).nwtok,
        )
    };
    let own = nwtok_cur >= 0;
    // SAFETY: `dir` points to a valid `SiftDirSnapshot`.
    let (nsegs, dirver, segs) = unsafe {
        let d = &*dir;
        (d.nsegs as usize, d.version, d.segs_ptr())
    };
    let mut wtok: *mut SiftCWbufTokenC = ptr::null_mut();
    let mut nwtok: c_int = 0;
    if own {
        // SAFETY: allocates token array in `mcxt`.
        wtok = unsafe { pg_alloc(mcxt, nsegs.max(1) * size_of::<SiftCWbufTokenC>(), 8, true)? }
            as *mut SiftCWbufTokenC;
        // SAFETY: `sp` points to a valid `SiftColSource`.
        unsafe {
            (*sp).wtok = wtok;
            (*sp).nwtok = 0;
        }
    }
    let mut partial = false;
    for i in 0..nsegs {
        // SAFETY: `i < nsegs`.
        let seg = unsafe { &*segs.add(i) };
        if seg.kind != SIFT_SEG_WBUF_OPEN && seg.kind != SIFT_SEG_WBUF_SEALED {
            continue;
        }
        let mut n: c_int = 0;
        let mut seg_partial = false;
        let mut stamp: u32 = INVALID_XID;
        let mut bs: *mut *mut SiftColBatchC = ptr::null_mut();
        let tok_ptr = if own {
            // SAFETY: `nwtok < nsegs`.
            let p = unsafe { wtok.add(nwtok as usize) };
            nwtok += 1;
            // SAFETY: updates `sp->nwtok`.
            unsafe { (*sp).nwtok = nwtok };
            p
        } else {
            ptr::null_mut()
        };
        // SAFETY: loads batches via Rust entrypoint.
        host_try(|eb| unsafe {
            sift_rs_cwbuf_batches_keys(
                index,
                seg,
                schema,
                dirver,
                keys,
                mcxt,
                &mut n,
                tok_ptr,
                &mut stamp,
                &mut seg_partial,
                &mut bs,
                eb,
            )
        })?;
        partial |= seg_partial;
        let roots = (seg.flags & SIFT_SEG_ROOTS) != 0;
        for j in 0..(n.max(0) as usize) {
            // SAFETY: `bs[j]` is valid.
            unsafe { scan_add_mem_impl(src, *bs.add(j), true, stamp, roots)? };
        }
    }
    if partial {
        // SAFETY: clears `sp->wtok` and records `sp->mem_keys`.
        unsafe {
            (*sp).wtok = ptr::null_mut();
            (*sp).mem_keys = *keys;
        }
    }
    // SAFETY: updates `mem_partial` and `mem_loaded`.
    unsafe {
        (*sp).mem_partial = partial;
        (*sp).mem_loaded = true;
    }
    Ok(())
}

/// C-ABI FFI entrypoint for `scan_load_wbuf`.
///
/// # Safety
/// `src` and `err` must be valid pointers.
pub unsafe fn sift_rs_scan_load_wbuf(src: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `src` is valid.
        unsafe { scan_load_wbuf_keys_impl(src, ptr::null()) }
    })
}

pub(crate) unsafe fn scan_load_mem_impl(
    src: *mut c_void,
    preds: *const SiftColPredC,
    npreds: c_int,
) -> Result<(), SiftError> {
    let sp = src as *mut SiftColSourceC;
    // SAFETY: `sp` points to a valid `SiftColSource`.
    let (flags, index, mem_partial, mem_loaded, mem_keys) = unsafe {
        (
            (*sp).flags,
            (*sp).index,
            (*sp).mem_partial,
            (*sp).mem_loaded,
            (*sp).mem_keys,
        )
    };
    if (flags & SIFT_COLO_NOWBUF) != 0 {
        return Ok(());
    }
    let mut keys = SiftCWbufKeysC {
        leaf: -1,
        lo: i64::MIN,
        hi: i64::MAX,
    };
    let mut has_keys = false;
    if (flags & COLO_TABLE) == 0 {
        // SAFETY: queries write-buffer key leaf.
        let leaf = unsafe { sift_cwbuf_key_leaf(index) };
        if leaf >= 0 {
            keys.leaf = leaf;
            for i in 0..(npreds.max(0) as usize) {
                // SAFETY: `preds[i]` is valid.
                let p = unsafe { &*preds.add(i) };
                if p.col != leaf || p.nvals < 1 {
                    continue;
                }
                // SAFETY: `p.vals[0]` is valid when `p.nvals >= 1`.
                let v0 = unsafe { (*p.vals).v as i64 };
                match p.op as u32 {
                    SIFT_COLOP_EQ => {
                        keys.lo = keys.lo.max(v0);
                        keys.hi = keys.hi.min(v0);
                    }
                    SIFT_COLOP_LT => {
                        keys.hi = keys.hi.min(if v0 == i64::MIN { i64::MIN } else { v0 - 1 });
                        if v0 == i64::MIN {
                            keys.lo = i64::MAX;
                        }
                    }
                    SIFT_COLOP_LE => {
                        keys.hi = keys.hi.min(v0);
                    }
                    SIFT_COLOP_GT => {
                        keys.lo = keys.lo.max(if v0 == i64::MAX { i64::MAX } else { v0 + 1 });
                        if v0 == i64::MAX {
                            keys.hi = i64::MIN;
                        }
                    }
                    SIFT_COLOP_GE => {
                        keys.lo = keys.lo.max(v0);
                    }
                    SIFT_COLOP_IN => {
                        let mut lo = v0;
                        let mut hi = v0;
                        for k in 1..(p.nvals as usize) {
                            // SAFETY: `p.vals[k]` is valid.
                            let vk = unsafe { (*p.vals.add(k)).v as i64 };
                            lo = lo.min(vk);
                            hi = hi.max(vk);
                        }
                        keys.lo = keys.lo.max(lo);
                        keys.hi = keys.hi.min(hi);
                    }
                    _ => continue,
                }
                has_keys = true;
            }
        }
    }
    let mut keys_ptr = if has_keys {
        &keys as *const SiftCWbufKeysC
    } else {
        ptr::null()
    };
    let mut loaded = mem_loaded;
    if mem_partial
        && !(has_keys
            && keys.leaf == mem_keys.leaf
            && keys.lo >= mem_keys.lo
            && keys.hi <= mem_keys.hi)
    {
        // SAFETY: resets partial memory batches and reloads whole buffer.
        unsafe {
            (*sp).nmem = 0;
            (*sp).nwtok = 0;
            (*sp).mem_loaded = false;
            (*sp).mem_partial = false;
        }
        loaded = false;
        keys_ptr = ptr::null();
    }
    if !loaded {
        // SAFETY: loads write buffer batches.
        unsafe { scan_load_wbuf_keys_impl(src, keys_ptr)? };
    }
    Ok(())
}

/// C-ABI FFI entrypoint for `scan_load_mem`.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_scan_load_mem(
    src: *mut c_void,
    preds: *const SiftColPredC,
    npreds: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { scan_load_mem_impl(src, preds, npreds) }
    })
}

// ---- hfblocks.c ----

unsafe fn hf_blocks_make(sp: *mut SiftColSourceC, cap: u32) -> Result<(), SiftError> {
    // SAFETY: `sp` points to a valid `SiftColSource`.
    let (mcxt, hfgen, old) =
        unsafe { ((*sp).mcxt, (*sp).hfgen, (*sp).hfblocks as *mut ColHfBlocksC) };
    // SAFETY: allocates new hash table in `mcxt`.
    let c = unsafe { pg_alloc(mcxt, size_of::<ColHfBlocksC>(), 8, true)? } as *mut ColHfBlocksC;
    // SAFETY: allocates entries array in `mcxt`.
    let e = unsafe { pg_alloc(mcxt, (cap as usize) * size_of::<ColHfBlockC>(), 8, true)? }
        as *mut ColHfBlockC;
    // SAFETY: initializes `c` and rehashes existing entries.
    unsafe {
        (*c).hf_gen = hfgen;
        (*c).cap = cap;
        (*c).e = e;
        if !old.is_null() && (*old).hf_gen == hfgen {
            (*c).seen = (*old).seen;
            (*c).nseen = (*old).nseen;
            (*old).seen = ptr::null_mut();
            let mask = cap - 1;
            for i in 0..((*old).cap as usize) {
                let ent = *(*old).e.add(i);
                if ent.used {
                    let mut j = hash_u32(ent.blk) & mask;
                    while (*e.add(j as usize)).used {
                        j = (j + 1) & mask;
                    }
                    *e.add(j as usize) = ent;
                    (*c).n += 1;
                }
            }
        }
        if !old.is_null() {
            pg_free((*old).seen.cast());
            pg_free((*old).e.cast());
            pg_free(old.cast());
        }
        (*sp).hfblocks = c.cast();
    }
    Ok(())
}

unsafe fn col_hf_block(sp: *mut SiftColSourceC, blk: u32) -> Result<*mut ColHfBlockC, SiftError> {
    // SAFETY: `sp` points to a valid `SiftColSource`.
    let (mut c, hfgen, mcxt) =
        unsafe { ((*sp).hfblocks as *mut ColHfBlocksC, (*sp).hfgen, (*sp).mcxt) };
    // SAFETY: `c` is valid and non-null per caller contract.
    if c.is_null() || unsafe { (*c).hf_gen } != hfgen {
        // SAFETY: resets `hfblocks` and creates table.
        unsafe {
            (*sp).hfblocks = ptr::null_mut();
            hf_blocks_make(sp, 64)?;
            c = (*sp).hfblocks as *mut ColHfBlocksC;
        }
    }
    if blk >= HF_SEEN_MAX {
        return Ok(ptr::null_mut());
    }
    // SAFETY: `c` is valid.
    let cr = unsafe { &mut *c };
    let word = blk / 64;
    if word >= cr.nseen {
        let n = (word + 1).max(cr.nseen * 2);
        // SAFETY: allocates seen bitmap in `mcxt`.
        let s = unsafe { pg_alloc(mcxt, (n as usize) * size_of::<u64>(), 8, true)? } as *mut u64;
        if cr.nseen > 0 {
            // SAFETY: copies old seen words and frees old buffer.
            unsafe {
                ptr::copy_nonoverlapping(cr.seen, s, cr.nseen as usize);
                pg_free(cr.seen.cast());
            }
        }
        cr.seen = s;
        cr.nseen = n;
    }
    let bit = 1u64 << (blk % 64);
    // SAFETY: `word < cr.nseen`.
    unsafe {
        if (*cr.seen.add(word as usize) & bit) == 0 {
            *cr.seen.add(word as usize) |= bit;
            return Ok(ptr::null_mut());
        }
    }
    let mut mask = cr.cap - 1;
    let mut i = hash_u32(blk) & mask;
    loop {
        // SAFETY: `i <= mask < cr.cap`.
        let ent = unsafe { &mut *cr.e.add(i as usize) };
        if !ent.used {
            break;
        }
        if ent.blk == blk {
            return Ok(ent);
        }
        i = (i + 1) & mask;
    }
    if cr.n >= cr.cap / 2 {
        if cr.cap >= HF_BLOCKS_MAX {
            return Ok(ptr::null_mut());
        }
        let next_cap = cr.cap * 2;
        // SAFETY: doubles table capacity.
        unsafe {
            hf_blocks_make(sp, next_cap)?;
            c = (*sp).hfblocks as *mut ColHfBlocksC;
        }
        // SAFETY: `c` is valid.
        let cr2 = unsafe { &mut *c };
        mask = cr2.cap - 1;
        i = hash_u32(blk) & mask;
        // SAFETY: `cr2.e.add` is valid and within bounds per caller contract.
        while unsafe { (*cr2.e.add(i as usize)).used } {
            i = (i + 1) & mask;
        }
        // SAFETY: initializes new slot.
        unsafe {
            let ent = &mut *cr2.e.add(i as usize);
            ent.used = true;
            ent.blk = blk;
            cr2.n += 1;
            return Ok(ent);
        }
    }
    // SAFETY: initializes new slot.
    unsafe {
        let ent = &mut *cr.e.add(i as usize);
        ent.used = true;
        ent.blk = blk;
        cr.n += 1;
        Ok(ent)
    }
}

pub(crate) unsafe fn col_hf_block_any_impl(src: *mut c_void, blk: u32) -> Result<bool, SiftError> {
    // SAFETY: looks up or allocates cache entry.
    let b = unsafe { col_hf_block(src as *mut SiftColSourceC, blk)? };
    if b.is_null() {
        // SAFETY: queries tombstone log directly.
        return unsafe { col_hf_deleted_impl(src, blk, 1, ptr::null_mut()) };
    }
    // SAFETY: `b` is valid.
    let br = unsafe { &mut *b };
    if (br.have & HF_ANY) == 0 {
        // SAFETY: queries tombstone log.
        br.any = unsafe { col_hf_deleted_impl(src, blk, 1, ptr::null_mut())? };
        br.have |= HF_ANY;
    } else {
        sift_col_hf_block_hits.fetch_add(1, Ordering::Relaxed);
    }
    Ok(br.any)
}

pub(crate) unsafe fn col_hf_block_gone_impl(
    src: *mut c_void,
    blk: u32,
    gone: *mut u64,
) -> Result<bool, SiftError> {
    let sp = src as *mut SiftColSourceC;
    // SAFETY: looks up or allocates cache entry.
    let b = unsafe { col_hf_block(sp, blk)? };
    if !b.is_null() {
        // SAFETY: `b` is valid.
        let br = unsafe { &*b };
        if (br.have & HF_GONE) != 0 {
            sift_col_hf_block_hits.fetch_add(1, Ordering::Relaxed);
            // SAFETY: copies `SIFT_OFFMASK_WORDS` words into `gone`.
            unsafe { ptr::copy_nonoverlapping(br.gone.as_ptr(), gone, SIFT_OFFMASK_WORDS) };
            return Ok(br.ok);
        }
    }
    // SAFETY: `sp` points to a valid `SiftColSource`.
    let (index, hflog, snap, memo) = unsafe {
        (
            (*sp).index,
            (*sp).hflog,
            (*sp).snap,
            ptr::addr_of_mut!((*sp).hfmemo).cast::<c_void>(),
        )
    };
    let mut ok = false;
    // SAFETY: queries `sift_tomb_deleted_offsets` via `SIFT_HOST_TRY`.
    host_try(|eb| unsafe {
        r3_c_tomb_deleted_offsets_try(index, hflog, snap, blk, 4096, gone, memo, &mut ok, eb)
    })?;
    if !b.is_null() {
        // SAFETY: caches result in `b`.
        unsafe {
            let br = &mut *b;
            br.have |= HF_GONE;
            br.ok = ok;
            ptr::copy_nonoverlapping(gone, br.gone.as_mut_ptr(), SIFT_OFFMASK_WORDS);
        }
    }
    Ok(ok)
}

// ---- dvec.c ----

/// C-ABI FFI entrypoint for `col_dv_open`.
///
/// # Safety
/// `src` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_dv_open(src: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: opens deletion record overlay via `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { r3_c_dvec_open_try(src, eb) })
    })
}
