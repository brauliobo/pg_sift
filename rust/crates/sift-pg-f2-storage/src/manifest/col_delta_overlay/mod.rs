//! Live C-ABI cutover replacing `src/core/f2/col_delta/overlay.c`.
//!
//! Snapshot collector, layered part-map construction/merging/refcounting,
//! granule lookup, multi-layer patch iteration, and cell overlay application.

pub mod iter;
pub mod map;

pub use iter::{sift_col_delta_patches_all, sift_col_delta_patches_of};

use crate::f2::manifest::col_delta_batch::{
    sift_col_delta_recs_init_hdrs, sift_col_delta_recs_next, sift_col_delta_recs_patch,
};
use core::cmp::Ordering;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::AtomicPtr;

use sift_abi::HostMemCtx;
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;

use crate::f2::manifest::col_delta_types::{
    CSiftColDeltaPatch, CSiftColDeltaRecs, SIFT_CDCOL_IS_NULL, SIFT_CDENT_FLAG_BATCH,
    SIFT_CELL_STR, col_kind, hdr_tid,
};

use super::{
    internal_err, page_get_used, page_opaque_gen, sift_r3_current_mcxt, sift_r3_pfree,
    sift_tid_block_bit, try_alloc, try_realloc,
};
use crate::manifest::col_delta::CSiftColDeltaPageData;
use crate::manifest::col_delta::cd_part_bit;
use crate::manifest::col_delta::sift_col_delta_decode_col;

pub(crate) use sift_pg_table::types::SIFT_COL_DELTA_MAP_LAYERS;
const COLLECT_STR_CHUNK: usize = 65_536;

pub(crate) use sift_pg_table::types::Collected;

pub(crate) use sift_pg_table::types::StrChunk;

pub use sift_pg_table::types::CSiftColDeltaCollector;

pub use crate::f2::storage::col_delta::delta_reader::CSiftColDeltaGranMap;

pub use sift_pg_table::types::CSiftColDeltaPartMap;

pub use sift_pg_table::types::CSiftColDeltaPatchIter;

pub use crate::abi::sift_types::CSiftStrCell;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct COverlayCells {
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

pub(super) use crate::manifest::fm::sift_r3_cache_create_context_in_try;
pub(super) use crate::manifest::fm::sift_r3_cache_create_context_try;
pub(super) use crate::manifest::fm::sift_r3_cache_delete_context;
pub(super) use crate::manifest::fm::sift_r3_cd_for_gen_try;
pub(super) use crate::manifest::fm::sift_r3_cd_keep_try;
pub(super) use crate::manifest::fm::sift_r3_cd_observer_notify_try;
pub(super) use crate::manifest::fm::sift_r3_cd_ops_visible_try;
pub(super) use crate::manifest::fm::sift_r3_lru_hold;
pub(super) use crate::manifest::fm::sift_r3_lru_release;
pub(super) use crate::manifest::fm::sift_r3_mem_release_os;
pub(super) use crate::manifest::fm::sift_r3_phase_visit_pm_ref;
pub(super) use crate::manifest::fm::sift_r3_phase_visit_pm_unref;
pub(super) use crate::manifest::fm::sift_r3_register_pm_hold_try;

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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let pgen = page_opaque_gen(page);
        if pgen == 0 {
            return 0;
        }
        let first = page
            .as_ptr()
            .add(SIFT_PAGE_DATA_OFFSET + size_of::<CSiftColDeltaPageData>());
        let pos = ((rec_end.offset_from(first) as usize) >> 3) as u16;
        (pgen << 16) | u64::from(pos)
    }
}

#[inline]
pub(super) fn page_part_gen_bloom(page: &[u8; BLCKSZ]) -> u64 {
    let off = SIFT_PAGE_DATA_OFFSET + 40;
    let mut b = [0u8; 8];
    b.copy_from_slice(&page[off..off + 8]);
    u64::from_ne_bytes(b)
}

/// # Safety
/// `out` must be writable; `err` valid or null.
pub unsafe fn sift_rs_col_delta_collector_new(
    out: *mut *mut CSiftColDeltaCollector,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let p: *mut CSiftColDeltaCollector = try_alloc(
            sift_r3_current_mcxt(),
            size_of::<CSiftColDeltaCollector>(),
            true,
            false,
        )?
        .cast();
        *out = p;
        Ok(())
    }
}

/// Direct C-ABI export replacing `sift_col_delta_collector_free`.
///
/// # Safety
/// `c` must be a valid `CSiftColDeltaCollector` created by `sift_col_delta_collector_new`.
pub unsafe extern "C" fn sift_col_delta_collector_free(c: *mut CSiftColDeltaCollector) {
    // SAFETY: `c` is valid.
    let col = unsafe { &mut *c };
    while !col.strs.is_null() {
        // SAFETY: walks linked list of chunks.
        let next = unsafe { (*col.strs).next };
        unsafe { sift_r3_pfree(col.strs) };
        col.strs = next;
    }
    if !col.v.is_null() {
        unsafe { sift_r3_pfree(col.v) };
    }
    unsafe { sift_r3_pfree(c) };
}

/// Direct C-ABI export replacing `sift_col_delta_collected`.
///
/// # Safety
/// `c` must be valid.
pub unsafe extern "C" fn sift_col_delta_collected(c: *const CSiftColDeltaCollector) -> u64 {
    // SAFETY: `c` is valid.
    unsafe { (*c).n }
}

/// Direct C-ABI export replacing `sift_col_delta_collector_page`.
///
/// # Safety
/// `c` must be valid.
pub unsafe extern "C" fn sift_col_delta_collector_page(c: *mut CSiftColDeltaCollector, depth: u16) {
    // SAFETY: `c` is valid.
    unsafe { (*c).seq = u32::from(depth) << 16 };
}

/// Direct C-ABI export replacing `sift_col_delta_collector_set_cut`.
///
/// # Safety
/// `c` must be valid.
pub unsafe extern "C" fn sift_col_delta_collector_set_cut(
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if c.strs.is_null() || (*c.strs).left < len {
            let cap = COLLECT_STR_CHUNK.max(len);
            let k: *mut StrChunk = try_alloc(
                sift_r3_current_mcxt(),
                size_of::<StrChunk>() + cap,
                false,
                false,
            )?
            .cast();

            *k = StrChunk {
                next: c.strs,
                left: cap,
                at: k.add(1).cast(),
            };

            c.strs = k;
        }
        let chunk = &mut *c.strs;
        let dst = chunk.at;
        if len > 0 {
            ptr::copy_nonoverlapping(s, dst, len);
        }
        chunk.at = chunk.at.add(len);
        chunk.left -= len;
        Ok(dst)
    }
}

fn collect_slot(
    c: &mut CSiftColDeltaCollector,
    h: &SiftColDeltaEntryHdr,
) -> Result<*mut Collected, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if c.n == c.cap {
            c.cap = (c.cap * 2).max(64);
            let bytes = (c.cap as usize) * size_of::<Collected>();
            c.v = if c.v.is_null() {
                try_alloc(sift_r3_current_mcxt(), bytes, false, true)?.cast()
            } else {
                try_realloc(c.v.cast(), bytes, true)?.cast()
            };
        }
        let e = c.v.add(c.n as usize);
        c.n += 1;

        (*e).granule = h.granule_id;
        (*e).seq = c.seq;
        (*e).cut = c.cur_cut;

        Ok(e)
    }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut p = rec.add(size_of::<SiftColDeltaEntryHdr>());
        let end = rec.add(h.rec_bytes as usize);
        for _ in 0..h.ncols {
            let e = &mut *collect_slot(c, h)?;
            p = sift_col_delta_decode_col(p, end, &mut e.p);
            if p.is_null() {
                return Err(internal_err(
                    "a column delta page was read before it was checked",
                ));
            }
            if is_string(&e.p) {
                let kept =
                    collector_keep(c, e.p.val_bits as usize as *const u8, e.p.vlen as usize)?;
                e.p.val_bits = kept as usize as u64;
            }
            e.p.row_ordinal = h.row_ordinal;
        }
        collect_done(c, h);
        Ok(())
    }
}

/// # Safety
/// `c`, `rec`, `h` must be valid.
pub unsafe fn sift_rs_col_delta_collect_record(
    c: *mut CSiftColDeltaCollector,
    rec: *const u8,
    h: *const SiftColDeltaEntryHdr,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid pointers.
    unsafe { collect_record_inner(&mut *c, rec, &*h) }
}

fn collect_batch_row(
    c: &mut CSiftColDeltaCollector,
    recs: &CSiftColDeltaRecs,
    h: &SiftColDeltaEntryHdr,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        for k in 0..c_int::from(h.ncols) {
            let e = &mut *collect_slot(c, h)?;
            sift_col_delta_recs_patch(recs, k, &mut e.p);
            if is_string(&e.p) {
                let kept =
                    collector_keep(c, e.p.val_bits as usize as *const u8, e.p.vlen as usize)?;
                e.p.val_bits = kept as usize as u64;
            }
        }
        collect_done(c, h);
        Ok(())
    }
}

pub(super) unsafe fn collect_entry(
    c: &mut CSiftColDeltaCollector,
    p: *const u8,
    h: &SiftColDeltaEntryHdr,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if (h.flags & SIFT_CDENT_FLAG_BATCH) == 0 {
            return collect_record_inner(c, p, h);
        }
        // Box `CSiftColDeltaRecs` (~4.5 KB) to keep FFI stack small.
        let mut recs = Box::<CSiftColDeltaRecs>::new_uninit();
        let recs_ptr = recs.as_mut_ptr();
        sift_col_delta_recs_init_hdrs(recs_ptr, p, p.add(h.rec_bytes as usize));
        let recs_ref = recs.assume_init_mut();
        let mut row = SiftColDeltaEntryHdr::default();
        let mut rec = ptr::null();
        while sift_col_delta_recs_next(recs_ref, &mut rec, &mut row) {
            if !rec.is_null() {
                collect_record_inner(c, rec, &row)?;
            } else {
                collect_batch_row(c, recs_ref, &row)?;
            }
        }
        Ok(())
    }
}

pub(super) unsafe fn for_each_cd_record(
    buf: &[u8; BLCKSZ],
    from_used: u32,
    to_used: u32,
    mut body: impl FnMut(*const u8, *const u8, &SiftColDeltaEntryHdr) -> Result<bool, SiftError>,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let data = buf.as_ptr().add(SIFT_PAGE_DATA_OFFSET);
        let start_off = if from_used > 0 {
            from_used as usize
        } else {
            size_of::<CSiftColDeltaPageData>()
        };
        let (mut p, end) = (data.add(start_off), data.add(to_used as usize));
        while p < end {
            let mut h = SiftColDeltaEntryHdr::default();

            ptr::copy_nonoverlapping(
                p,
                (&raw mut h).cast::<u8>(),
                size_of::<SiftColDeltaEntryHdr>(),
            );

            if !body(data, p, &h)? {
                break;
            }
            p = p.add(h.rec_bytes as usize);
        }
        Ok(())
    }
}

/// # Safety
/// `page`, `keep`, `out_cut` must be valid; `ctx` valid or null.
pub unsafe fn sift_rs_col_delta_page_cut(
    page: *const u8,
    from_used: u32,
    part_gen: u64,
    keep: *const c_void,
    ctx: *mut c_void,
    out_cut: *mut u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let buf = &*page.cast::<[u8; BLCKSZ]>();
        let used = page_get_used(buf);
        if part_gen != 0 && (page_part_gen_bloom(buf) & cd_part_bit(part_gen)) == 0 {
            *out_cut = used;
            return Ok(());
        }
        let mut cut = used;

        for_each_cd_record(buf, from_used, used, |data, p, h| {
            if part_gen == 0 || h.part_gen == part_gen {
                let mut ok = false;
                { sift_r3_cd_keep_try(keep, ctx, h.xmin, &mut ok) }?;
                if !ok {
                    cut = p.offset_from(data) as u32;
                    return Ok(false);
                }
            }
            Ok(true)
        })?;

        *out_cut = cut;
        Ok(())
    }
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
                let vis = sift_pg_base::guard::host_out(false, |output, eb| {
                    sift_r3_cd_ops_visible_try(ops, h.xmin, h.cid, output, eb)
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

/// # Safety
/// All pointers must be valid; `err` valid or null.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_col_delta_collect_page(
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
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let buf = &*page.cast::<[u8; BLCKSZ]>();
        let mut w = ptr::null();
        let ok = collect_page_inner(
            &mut *c, buf, from_used, to_used, part_gen, ngranules, granule, ops, &mut w,
        )?;
        if !ok && !why.is_null() {
            *why = w;
        }
        *out_ok = ok;
        Ok(())
    }
}

/// # Safety
/// `page`, `ops`, `for_gen` must be valid; `ctx` valid or null.
pub unsafe fn sift_rs_col_delta_collect_page_by_gen(
    page: *const u8,
    from_used: u32,
    to_used: u32,
    ops: *const c_void,
    for_gen: *const c_void,
    ctx: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let buf = &*page.cast::<[u8; BLCKSZ]>();
        let data = buf.as_ptr().add(SIFT_PAGE_DATA_OFFSET);
        let mut p = if from_used > 0 {
            data.add(from_used as usize)
        } else {
            data.add(size_of::<CSiftColDeltaPageData>())
        };
        let end = data.add(to_used as usize);
        while p < end {
            let mut h = SiftColDeltaEntryHdr::default();

            ptr::copy_nonoverlapping(
                p,
                (&raw mut h).cast::<u8>(),
                size_of::<SiftColDeltaEntryHdr>(),
            );

            let vis = sift_pg_base::guard::host_out(false, |output, eb| {
                sift_r3_cd_ops_visible_try(ops, h.xmin, h.cid, output, eb)
            })?;
            if vis {
                let mut col = ptr::null_mut();
                sift_r3_cd_for_gen_try(for_gen, ctx, h.part_gen, h.granule_id, &mut col)?;
                if !col.is_null() {
                    let rec_end = p.add(h.rec_bytes as usize);

                    (*col).cur_cut = record_cut(buf, rec_end);
                    collect_entry(&mut *col, p, &h)?;
                }
            }
            p = p.add(h.rec_bytes as usize);
        }
        Ok(())
    }
}
