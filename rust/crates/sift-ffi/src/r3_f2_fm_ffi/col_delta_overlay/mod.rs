//! Live C-ABI cutover replacing `src/core/f2/col_delta/overlay.c`.
//!
//! Snapshot collector, layered part-map construction/merging/refcounting,
//! granule lookup, multi-layer patch iteration, and cell overlay application.

pub(crate) mod iter;
pub(crate) mod map;

pub use iter::{sift_col_delta_patches_all, sift_col_delta_patches_of};

use crate::f2_fsm_manifest_ffi::col_delta_batch_ffi::sift_col_delta_recs_init_hdrs;
use crate::f2_fsm_manifest_ffi::col_delta_batch_ffi::sift_col_delta_recs_next;
use crate::f2_fsm_manifest_ffi::col_delta_batch_ffi::sift_col_delta_recs_patch;
use core::cmp::Ordering;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::AtomicPtr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::col_delta_types::{
    CSiftColDeltaPatch, CSiftColDeltaRecs, SIFT_CDCOL_IS_NULL, SIFT_CDENT_FLAG_BATCH,
    SIFT_CELL_STR, col_kind, hdr_tid,
};
use crate::ffi_guard;

use super::col_delta_core::{CSiftColDeltaPageData, cd_part_bit, sift_col_delta_decode_col};
use super::{
    internal_err, page_get_used, page_opaque_gen, r3_alloc, r3_realloc, sift_r3_current_mcxt,
    sift_r3_pfree, sift_tid_block_bit,
};

pub(super) const SIFT_COL_DELTA_MAP_LAYERS: usize = 4;
const COLLECT_STR_CHUNK: usize = 65_536;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct Collected {
    pub(super) granule: u32,
    pub(super) seq: u32,
    pub(super) cut: u64,
    pub(super) p: CSiftColDeltaPatch,
}

#[repr(C)]
pub(super) struct StrChunk {
    pub(super) next: *mut StrChunk,
    pub(super) left: usize,
    pub(super) at: *mut u8,
}

#[repr(C)]
#[derive(Debug)]
pub struct CSiftColDeltaCollector {
    pub(super) v: *mut Collected,
    pub(super) n: u64,
    pub(super) cap: u64,
    pub(super) seq: u32,
    pub(super) cur_cut: u64,
    pub(super) tid_bloom: u64,
    pub(super) strs: *mut StrChunk,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaGranMap {
    pub granule_id: u32,
    pub npatches: u32,
    pub attnum_bloom: u64,
    pub delta_cut: u64,
    pub patches: *mut CSiftColDeltaPatch,
    pub under: *const CSiftColDeltaGranMap,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaPartMap {
    pub part_gen: u64,
    pub dirty_attnum_bloom: u64,
    pub dirty_tid_bloom: u64,
    pub delta_cut: u64,
    pub ngranules: u32,
    pub ndirty_granules: u32,
    pub granule_dirty_bits: *mut u64,
    pub grans: *mut CSiftColDeltaGranMap,
    pub patch_pool: *mut CSiftColDeltaPatch,
    pub npatches: u64,
    pub strpool: *mut u8,
    pub cx: *mut HostMemCtx,
    pub owners: [*mut c_void; 2],
    pub refcnt: u32,
    pub under: *mut CSiftColDeltaPartMap,
    pub nlayers: c_int,
    pub bytes: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaPatchIter {
    pub n: c_int,
    pub at: [*const CSiftColDeltaPatch; SIFT_COL_DELTA_MAP_LAYERS],
    pub end: [*const CSiftColDeltaPatch; SIFT_COL_DELTA_MAP_LAYERS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStrCell {
    pub p: *const u8,
    pub len: u32,
    pub isnull: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaCells {
    pub kind: u32,
    pub i: *mut i64,
    pub f: *mut f64,
    pub s: *mut CSiftStrCell,
    pub isnull: *mut bool,
    pub tagp: *mut *mut u8,
    pub nrows: u32,
    pub cx: *mut HostMemCtx,
}

pub(super) static PM_ROOT: AtomicPtr<HostMemCtx> = AtomicPtr::new(ptr::null_mut());

pub(super) use super::fm_leaf::{
    sift_r3_cache_create_context_in_try, sift_r3_cache_create_context_try,
    sift_r3_cache_delete_context, sift_r3_cd_for_gen_try, sift_r3_cd_keep_try,
    sift_r3_cd_observer_notify_try, sift_r3_cd_ops_visible_try, sift_r3_lru_hold,
    sift_r3_lru_release, sift_r3_mem_release_os, sift_r3_phase_visit_pm_ref,
    sift_r3_phase_visit_pm_unref, sift_r3_register_pm_hold_try,
};

#[inline]
pub(super) fn cell_cmp(
    ga: u32,
    a: &CSiftColDeltaPatch,
    gb: u32,
    b: &CSiftColDeltaPatch,
) -> Ordering {
    ga.cmp(&gb)
        .then_with(|| a.attnum.cmp(&b.attnum))
        .then_with(|| a.row_ordinal.cmp(&b.row_ordinal))
}

#[inline]
pub(super) fn is_string(p: &CSiftColDeltaPatch) -> bool {
    col_kind(p.flags) == SIFT_CELL_STR && (p.flags & SIFT_CDCOL_IS_NULL) == 0
}

#[inline]
pub(super) fn record_cut(page: &[u8; BLCKSZ], rec_end: *const u8) -> u64 {
    let pgen = page_opaque_gen(page);
    if pgen == 0 {
        return 0;
    }
    // SAFETY: `rec_end` lies within the page's record area.
    let first = unsafe {
        page.as_ptr()
            .add(SIFT_PAGE_DATA_OFFSET + size_of::<CSiftColDeltaPageData>())
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let pos = ((unsafe { rec_end.offset_from(first) } as usize) >> 3) as u16;
    (pgen << 16) | u64::from(pos)
}

#[inline]
pub(super) fn page_part_gen_bloom(page: &[u8; BLCKSZ]) -> u64 {
    let off = SIFT_PAGE_DATA_OFFSET + 40;
    let mut b = [0u8; 8];
    b.copy_from_slice(&page[off..off + 8]);
    u64::from_ne_bytes(b)
}

/// FFI entrypoint for `sift_col_delta_collector_new`.
///
/// # Safety
/// `out` must be writable; `err` valid or null.
pub unsafe extern "C" fn sift_rs_col_delta_collector_new(
    out: *mut *mut CSiftColDeltaCollector,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: allocates zeroed collector in CurrentMemoryContext.
        let p: *mut CSiftColDeltaCollector = unsafe {
            r3_alloc(
                sift_r3_current_mcxt(),
                size_of::<CSiftColDeltaCollector>(),
                true,
                false,
            )?
            .cast()
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = p };
        Ok(())
    })
}

/// Direct C-ABI export replacing `sift_col_delta_collector_free`.
///
/// # Safety
/// `c` must be a valid `CSiftColDeltaCollector` created by `sift_col_delta_collector_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_collector_free(c: *mut CSiftColDeltaCollector) {
    // SAFETY: `c` is valid.
    let col = unsafe { &mut *c };
    while !col.strs.is_null() {
        // SAFETY: walks linked list of chunks.
        let next = unsafe { (*col.strs).next };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_pfree(col.strs.cast()) };
        col.strs = next;
    }
    if !col.v.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_pfree(col.v.cast()) };
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_pfree(c.cast()) };
}

/// Direct C-ABI export replacing `sift_col_delta_collected`.
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_collected(c: *const CSiftColDeltaCollector) -> u64 {
    // SAFETY: `c` is valid.
    unsafe { (*c).n }
}

/// Direct C-ABI export replacing `sift_col_delta_collector_page`.
///
/// # Safety
/// `c` must be valid.
pub(crate) unsafe extern "C" fn sift_col_delta_collector_page(
    c: *mut CSiftColDeltaCollector,
    depth: u16,
) {
    // SAFETY: `c` is valid.
    unsafe { (*c).seq = u32::from(depth) << 16 };
}

/// Direct C-ABI export replacing `sift_col_delta_collector_set_cut`.
///
/// # Safety
/// `c` must be valid.
pub(crate) unsafe extern "C" fn sift_col_delta_collector_set_cut(
    c: *mut CSiftColDeltaCollector,
    cut: u64,
) {
    // SAFETY: `c` is valid.
    unsafe { (*c).cur_cut = cut };
}

unsafe fn collector_keep(
    c: &mut CSiftColDeltaCollector,
    s: *const u8,
    len: usize,
) -> Result<*const u8, SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if c.strs.is_null() || unsafe { (*c.strs).left } < len {
        let cap = COLLECT_STR_CHUNK.max(len);
        // SAFETY: allocates chunk in CurrentMemoryContext.
        let k: *mut StrChunk = unsafe {
            r3_alloc(
                sift_r3_current_mcxt(),
                size_of::<StrChunk>() + cap,
                false,
                false,
            )?
            .cast()
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *k = StrChunk {
                next: c.strs,
                left: cap,
                at: k.add(1).cast(),
            };
        }
        c.strs = k;
    }
    // SAFETY: `c.strs` has at least `len` bytes left.
    let chunk = unsafe { &mut *c.strs };
    let dst = chunk.at;
    if len > 0 {
        // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
        unsafe { ptr::copy_nonoverlapping(s, dst, len) };
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    chunk.at = unsafe { chunk.at.add(len) };
    chunk.left -= len;
    Ok(dst)
}

unsafe fn collect_slot(
    c: &mut CSiftColDeltaCollector,
    h: &SiftColDeltaEntryHdr,
) -> Result<*mut Collected, SiftError> {
    if c.n == c.cap {
        c.cap = (c.cap * 2).max(64);
        let bytes = (c.cap as usize) * size_of::<Collected>();
        c.v = if c.v.is_null() {
            // SAFETY: allocates huge array in CurrentMemoryContext.
            unsafe { r3_alloc(sift_r3_current_mcxt(), bytes, false, true)?.cast() }
        } else {
            // SAFETY: reallocates huge array.
            unsafe { r3_realloc(c.v.cast(), bytes, true)?.cast() }
        };
    }
    // SAFETY: `c.n < c.cap`.
    let e = unsafe { c.v.add(c.n as usize) };
    c.n += 1;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        (*e).granule = h.granule_id;
        (*e).seq = c.seq;
        (*e).cut = c.cur_cut;
    }
    Ok(e)
}

#[inline]
fn collect_done(c: &mut CSiftColDeltaCollector, h: &SiftColDeltaEntryHdr) {
    c.seq = c.seq.wrapping_add(1);
    c.tid_bloom |= sift_tid_block_bit(hdr_tid(h));
}

unsafe fn collect_record_inner(
    c: &mut CSiftColDeltaCollector,
    rec: *const u8,
    h: &SiftColDeltaEntryHdr,
) -> Result<(), SiftError> {
    // SAFETY: `rec` holds `h.rec_bytes` readable bytes.
    let mut p = unsafe { rec.add(size_of::<SiftColDeltaEntryHdr>()) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let end = unsafe { rec.add(h.rec_bytes as usize) };
    for _ in 0..h.ncols {
        // SAFETY: acquires slot in `c.v`.
        let e = unsafe { &mut *collect_slot(c, h)? };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        p = unsafe { sift_col_delta_decode_col(p, end, &mut e.p) };
        if p.is_null() {
            return Err(internal_err(
                "a column delta page was read before it was checked",
            ));
        }
        if is_string(&e.p) {
            let kept =
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { collector_keep(c, e.p.val as usize as *const u8, e.p.vlen as usize)? };
            e.p.val = kept as usize as u64;
        }
        e.p.row_ordinal = h.row_ordinal;
    }
    collect_done(c, h);
    Ok(())
}

/// FFI entrypoint for `sift_col_delta_collect_record`.
///
/// # Safety
/// `c`, `rec`, `h` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_col_delta_collect_record(
    c: *mut CSiftColDeltaCollector,
    rec: *const u8,
    h: *const SiftColDeltaEntryHdr,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        unsafe { collect_record_inner(&mut *c, rec, &*h) }
    })
}

unsafe fn collect_batch_row(
    c: &mut CSiftColDeltaCollector,
    recs: &CSiftColDeltaRecs,
    h: &SiftColDeltaEntryHdr,
) -> Result<(), SiftError> {
    for k in 0..c_int::from(h.ncols) {
        // SAFETY: acquires slot and decodes batch column `k`.
        let e = unsafe { &mut *collect_slot(c, h)? };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_col_delta_recs_patch(recs, k, &mut e.p) };
        if is_string(&e.p) {
            let kept =
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { collector_keep(c, e.p.val as usize as *const u8, e.p.vlen as usize)? };
            e.p.val = kept as usize as u64;
        }
    }
    collect_done(c, h);
    Ok(())
}

pub(super) unsafe fn collect_entry(
    c: &mut CSiftColDeltaCollector,
    p: *const u8,
    h: &SiftColDeltaEntryHdr,
) -> Result<(), SiftError> {
    if (h.flags & SIFT_CDENT_FLAG_BATCH) == 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        return unsafe { collect_record_inner(c, p, h) };
    }
    // Box `CSiftColDeltaRecs` (~4.5 KB) to keep FFI stack small.
    let mut recs = Box::<CSiftColDeltaRecs>::new_uninit();
    let recs_ptr = recs.as_mut_ptr();
    // SAFETY: `sift_col_delta_recs_init_hdrs` initializes `recs_ptr`.
    unsafe { sift_col_delta_recs_init_hdrs(recs_ptr, p, p.add(h.rec_bytes as usize)) };
    // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
    let recs_ref = unsafe { recs.assume_init_mut() };
    let mut row = SiftColDeltaEntryHdr::default();
    let mut rec: *const u8 = ptr::null();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    while unsafe { sift_col_delta_recs_next(recs_ref, &mut rec, &mut row) } {
        if !rec.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { collect_record_inner(c, rec, &row)? };
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { collect_batch_row(c, recs_ref, &row)? };
        }
    }
    Ok(())
}

pub(super) unsafe fn for_each_cd_record(
    buf: &[u8; BLCKSZ],
    from_used: u32,
    to_used: u32,
    mut body: impl FnMut(*const u8, *const u8, &SiftColDeltaEntryHdr) -> Result<bool, SiftError>,
) -> Result<(), SiftError> {
    // SAFETY: `[SIFT_PAGE_DATA_OFFSET..to_used]` lies within `BLCKSZ`.
    let data = unsafe { buf.as_ptr().add(SIFT_PAGE_DATA_OFFSET) };
    let start_off = if from_used > 0 {
        from_used as usize
    } else {
        size_of::<CSiftColDeltaPageData>()
    };
    // SAFETY: start and end lie within `buf`.
    let (mut p, end) = unsafe { (data.add(start_off), data.add(to_used as usize)) };
    while p < end {
        let mut h = SiftColDeltaEntryHdr::default();
        // SAFETY: `[p, end)` contains validated records.
        unsafe {
            ptr::copy_nonoverlapping(
                p,
                (&raw mut h).cast::<u8>(),
                size_of::<SiftColDeltaEntryHdr>(),
            );
        }
        if !body(data, p, &h)? {
            break;
        }
        // SAFETY: advances to next record.
        p = unsafe { p.add(h.rec_bytes as usize) };
    }
    Ok(())
}

/// FFI entrypoint for `sift_col_delta_page_cut`.
///
/// # Safety
/// `page`, `keep`, `out_cut` must be valid; `ctx` and `err` valid or null.
pub(crate) unsafe extern "C" fn sift_rs_col_delta_page_cut(
    page: *const u8,
    from_used: u32,
    part_gen: u64,
    keep: *const c_void,
    ctx: *mut c_void,
    out_cut: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides a readable `BLCKSZ` page.
        let buf = unsafe { &*page.cast::<[u8; BLCKSZ]>() };
        let used = page_get_used(buf);
        if part_gen != 0 && (page_part_gen_bloom(buf) & cd_part_bit(part_gen)) == 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_cut = used };
            return Ok(());
        }
        let mut cut = used;
        // SAFETY: iterates validated records on `buf`.
        unsafe {
            for_each_cd_record(buf, from_used, used, |data, p, h| {
                if part_gen == 0 || h.part_gen == part_gen {
                    let mut ok = false;
                    crate::guard::host_try(|eb| {
                        sift_r3_cd_keep_try(keep, ctx, h.xmin, &mut ok, eb)
                    })?;
                    if !ok {
                        cut = p.offset_from(data) as u32;
                        return Ok(false);
                    }
                }
                Ok(true)
            })?;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_cut = cut };
        Ok(())
    })
}

pub(super) unsafe fn collect_page_inner(
    c: &mut CSiftColDeltaCollector,
    buf: &[u8; BLCKSZ],
    from_used: u32,
    to_used: u32,
    part_gen: u64,
    ngranules: u32,
    granule: u32,
    ops: *const c_void,
    why: &mut *const c_char,
) -> Result<bool, SiftError> {
    if (page_part_gen_bloom(buf) & cd_part_bit(part_gen)) == 0 {
        return Ok(true);
    }
    let mut ok = true;
    // SAFETY: iterates validated records on `buf`.
    unsafe {
        for_each_cd_record(buf, from_used, to_used, |_, p, h| {
            if h.part_gen == part_gen {
                let mut vis = false;
                crate::guard::host_try(|eb| {
                    sift_r3_cd_ops_visible_try(ops, h.xmin, h.cid, &mut vis, eb)
                })?;
                if vis {
                    if h.granule_id >= ngranules {
                        *why = c"a column delta record names a granule the part does not have"
                            .as_ptr();
                        ok = false;
                        return Ok(false);
                    }
                    if granule == u32::MAX || h.granule_id == granule {
                        let rec_end = p.add(h.rec_bytes as usize);
                        c.cur_cut = record_cut(buf, rec_end);
                        collect_entry(c, p, h)?;
                    }
                }
            }
            Ok(true)
        })?;
    }
    Ok(ok)
}

/// FFI entrypoint for `sift_col_delta_collect_page`.
///
/// # Safety
/// All pointers must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_col_delta_collect_page(
    c: *mut CSiftColDeltaCollector,
    page: *const u8,
    from_used: u32,
    to_used: u32,
    part_gen: u64,
    ngranules: u32,
    granule: u32,
    ops: *const c_void,
    why: *mut *const c_char,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid pointers.
        let buf = unsafe { &*page.cast::<[u8; BLCKSZ]>() };
        let mut w: *const c_char = ptr::null();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ok = unsafe {
            collect_page_inner(
                &mut *c, buf, from_used, to_used, part_gen, ngranules, granule, ops, &mut w,
            )?
        };
        if !ok && !why.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *why = w };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_ok = ok };
        Ok(())
    })
}

/// FFI entrypoint for `sift_col_delta_collect_page_by_gen`.
///
/// # Safety
/// `page`, `ops`, `for_gen` must be valid; `ctx` and `err` valid or null.
pub(crate) unsafe extern "C" fn sift_rs_col_delta_collect_page_by_gen(
    page: *const u8,
    from_used: u32,
    to_used: u32,
    ops: *const c_void,
    for_gen: *const c_void,
    ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid readable `BLCKSZ` page.
        let buf = unsafe { &*page.cast::<[u8; BLCKSZ]>() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let data = unsafe { buf.as_ptr().add(SIFT_PAGE_DATA_OFFSET) };
        let mut p = if from_used > 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { data.add(from_used as usize) }
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { data.add(size_of::<CSiftColDeltaPageData>()) }
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let end = unsafe { data.add(to_used as usize) };
        while p < end {
            let mut h = SiftColDeltaEntryHdr::default();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(
                    p,
                    (&raw mut h).cast::<u8>(),
                    size_of::<SiftColDeltaEntryHdr>(),
                );
            }
            let mut vis = false;
            crate::guard::host_try(|eb| {
                // SAFETY: `SIFT_HOST_TRY`-guarded visibility callback.
                unsafe { sift_r3_cd_ops_visible_try(ops, h.xmin, h.cid, &mut vis, eb) }
            })?;
            if vis {
                let mut col: *mut CSiftColDeltaCollector = ptr::null_mut();
                crate::guard::host_try(|eb| {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        sift_r3_cd_for_gen_try(for_gen, ctx, h.part_gen, h.granule_id, &mut col, eb)
                    }
                })?;
                if !col.is_null() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let rec_end = unsafe { p.add(h.rec_bytes as usize) };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        (*col).cur_cut = record_cut(buf, rec_end);
                        collect_entry(&mut *col, p, &h)?;
                    }
                }
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            p = unsafe { p.add(h.rec_bytes as usize) };
        }
        Ok(())
    })
}
