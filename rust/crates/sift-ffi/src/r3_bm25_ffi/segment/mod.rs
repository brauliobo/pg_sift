//! Portable Rust replacement for `src/bm25/segment/segment.c` (deleted).
//!
//! Handles immutable segment opening, DOCMAP loading/indexing/SB search,
//! narrow DL row expansion, field DL rows, and INCLUDE attribute blocks/zones
//! across PostgreSQL, SQLite, and MariaDB.

use crate::r3_bm25_ffi::status::status_ok;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::format::SIFT_SEG_IMMUTABLE;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::flip1_bm25::SiftSegEntry;

use super::host::{r3_host_alloc_aligned, r3_host_mcxt_switch, r3_host_pfree};
use super::seg_abi::{
    CSiftSegment, SIFT_ATTR_MAXCOLS, SIFT_BM25_SEGFMT_MAX, SIFT_MAX_FIELDS, SIFT_SEC_DICT,
    SIFT_SEC_DOCMAP, SIFT_SEC_POSTINGS, SIFT_SEG_DIRTY, SIFT_SEGFMT_F21, SIFT_SEGFMT_FMT11,
    SIFT_SEGFMT_LIVEROWS, SIFT_SEGFMT_RANKBITS, SIFT_SIMD_ALIGN, r3_seg_bad_format_err,
    r3_seg_corrupt_hdr, r3_seg_corrupt_msg, r3_seg_dict_open, r3_seg_read_header, r3_seg_sr_init,
    r3_seg_sr_read, r3_seg_sr_release,
};

mod attrs;
mod docmap;
mod ffi;
mod rows;

pub(crate) use attrs::attr_block_get;
pub use attrs::{
    sift_rs_r3_seg_attr_excludes, sift_rs_r3_seg_attr_ncols, sift_rs_r3_seg_block_attr,
    sift_seg_attr_page_mask,
};
pub(crate) use docmap::{docmap_rs, docref_rs, load_sb_rs, note_sb_dirty};
pub use ffi::{
    sift_rs_r3_docmap, sift_rs_r3_docref, sift_rs_r3_expand_row, sift_rs_r3_index_sb,
    sift_rs_r3_indexed, sift_rs_r3_load_sb, sift_rs_r3_loaded, sift_rs_r3_seg_block_dl,
    sift_rs_r3_seg_block_field_dl, sift_rs_r3_seg_docs_next, sift_rs_r3_seg_field_sums,
    sift_rs_r3_seg_nfields, sift_rs_r3_seg_page, sift_rs_r3_seg_sb_dirty,
};
pub(crate) use rows::{
    indexed_rs, loaded_rs, seg_block_field_dl_rs, seg_docs_next_rs, seg_docs_rs, seg_page_rs,
    seg_sb_dirty_rs,
};

pub(super) const ATTR_POINT_READS: c_int = 16;
pub(super) const ATTR_POINT_MIN: usize = 8192;

#[inline]
pub(crate) unsafe fn seg_corrupt(
    seg: &CSiftSegment,
    msg: &core::ffi::CStr,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `r3_seg_corrupt_msg` records `SIFT_SEG_CORRUPT` inside `R3_TRY`.
    unsafe { r3_seg_corrupt_msg(seg.index, seg.entry.seg_gen, msg.as_ptr(), err) }
}

pub(super) unsafe fn seg_read_rs(
    seg: &mut CSiftSegment,
    off: u64,
    len: usize,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `seg.sr` is initialized; `dst` has at least `len` writable bytes.
    status_ok(unsafe { r3_seg_sr_read(&raw mut seg.sr, off, len, dst, err) })
}

pub(super) unsafe fn window_grow(
    mcxt: *mut c_void,
    buf: &mut *mut u8,
    cap: &mut usize,
    need: usize,
    elem_size: usize,
    pad: usize,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let bytes = need.saturating_mul(elem_size).saturating_add(pad);
    let mut nb: *mut c_void = ptr::null_mut();
    // SAFETY: allocates aligned buffer in `mcxt` and frees old one.
    unsafe {
        status_ok(r3_host_alloc_aligned(
            mcxt,
            bytes,
            SIFT_SIMD_ALIGN,
            false,
            &raw mut nb,
            err,
        ))?;
        if !(*buf).is_null() {
            r3_host_pfree((*buf).cast());
        }
        *buf = nb.cast();
        *cap = need;
    }
    Ok(())
}

unsafe fn drop_ptr<T>(p: &mut *mut T) {
    if !(*p).is_null() {
        // SAFETY: `*p` is a valid host allocation.
        unsafe { r3_host_pfree((*p).cast()) };
        *p = ptr::null_mut();
    }
}

/// Exported directly as `sift_seg_init` (no-op: scalar/Rust DL expand needs no CPU rebind).
#[unsafe(no_mangle)]
pub extern "C" fn sift_seg_init() {}

/// Exported directly as `sift_seg_release_sb`.
///
/// # Safety
/// `seg` must be valid.
pub unsafe fn sift_seg_release_sb(seg: *mut CSiftSegment) {
    // SAFETY: caller provides valid `seg`.
    unsafe {
        let seg = &mut *seg;
        if !seg.docmap.is_null() {
            let dm = &mut *seg.docmap;
            drop_ptr(&mut dm.ix);
            drop_ptr(&mut dm.rec);
            drop_ptr(&mut dm.om);
            drop_ptr(&mut dm.live_om);
            drop_ptr(&mut dm.xdl);
            drop_ptr(&mut dm.live_bits);
            drop_ptr(&mut dm.frec);
            dm.reccap = 0;
            dm.live_cap = 0;
            dm.xcap = 0;
            dm.freccap = 0;
            for f in 0..SIFT_MAX_FIELDS {
                drop_ptr(&mut dm.fxdl[f]);
                dm.fxcap[f] = 0;
                dm.fxsb[f] = -1;
            }
            for c in 0..SIFT_ATTR_MAXCOLS {
                drop_ptr(&mut dm.arec[c]);
                dm.arecap[c] = 0;
                dm.acur[c] = -1;
            }
            dm.cur = -1;
            dm.indexed = false;
            dm.live_ok = false;
            dm.live_om_ok = false;
        }
        if !seg.l2.is_null() {
            let l2 = &mut *seg.l2;
            drop_ptr(&mut l2.rbuf);
            l2.rcap = 0;
            l2.rok = false;
        }
    }
}

/// Exported directly as `sift_seg_close`.
///
/// # Safety
/// `seg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_seg_close(seg: *mut CSiftSegment) {
    // SAFETY: caller provides valid `seg`.
    unsafe {
        r3_seg_sr_release(&raw mut (*seg).sr);
        if (*seg).uncached {
            sift_seg_release_sb(seg);
        }
    }
}

/// # Safety
/// Caller provides valid `index`, `entry`, `mcxt`, and `out`.
pub unsafe extern "C" fn sift_rs_r3_seg_open(
    index: *mut c_void,
    entry: *const SiftSegEntry,
    mcxt: *mut c_void,
    once: bool,
    out: *mut *mut CSiftSegment,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: host callbacks wrap fallible PG/SQLite calls in `R3_TRY`.
    unsafe {
        let old = r3_host_mcxt_switch(mcxt);
        let res = (|| -> Result<*mut CSiftSegment, SiftStatus> {
            let raw = crate::r3_bm25_ffi::host::host_alloc_typed::<CSiftSegment>(
                mcxt, 1, true, false, err,
            )?;
            let seg = &mut *raw;
            let ent = *entry;
            seg.index = index;
            seg.entry = ent;
            seg.mcxt = mcxt;
            seg.fmt = ent.format.max(SIFT_SEGFMT_RANKBITS);
            if ent.kind != SIFT_SEG_IMMUTABLE {
                return Err(seg_corrupt(seg, c"The segment is not immutable.", err));
            }
            if ent.format > SIFT_BM25_SEGFMT_MAX {
                return Err(r3_seg_bad_format_err(
                    index,
                    ent.format,
                    SIFT_BM25_SEGFMT_MAX,
                    err,
                ));
            }
            status_ok(r3_seg_read_header(index, entry, &raw mut seg.hdr, err))?;
            seg.uncached = once;
            let h = &*seg.hdr;
            let avg_ok = h.avgdl_ref > 0.0 || (h.avgdl_ref == 0.0 && h.sum_dl == 0);
            if h.seg_gen != ent.seg_gen
                || h.ndocs != ent.ndocs
                || h.sum_dl != ent.sum_dl
                || h.ndocs == 0
                || h.sb_lo != ent.sb_lo
                || h.sb_hi != ent.sb_hi
                || h.sb_lo > h.sb_hi
                || !avg_ok
                || h.live_npages == 0
            {
                return Err(r3_seg_corrupt_hdr(
                    seg.index,
                    seg.entry.seg_gen,
                    h.seg_gen,
                    h.ndocs,
                    h.sb_lo,
                    h.sb_hi,
                    h.avgdl_ref,
                    err,
                ));
            }
            let ext_ptr = (&raw const (*seg.hdr).nextents).add(1).cast();
            status_ok(r3_seg_sr_init(
                &raw mut seg.sr,
                index,
                ext_ptr,
                h.nextents as c_int,
                ent.seg_gen,
                err,
            ))?;
            let size = u64::from(seg.sr.npages) * (SIFT_PAGE_PAYLOAD as u64);
            let s = &h.sections;
            if s[SIFT_SEC_DOCMAP].off != 0
                || s[SIFT_SEC_DOCMAP].len < size_of::<u32>() as u64
                || s[SIFT_SEC_POSTINGS].off != s[SIFT_SEC_DOCMAP].len
                || s[SIFT_SEC_DICT].off != s[SIFT_SEC_POSTINGS].off + s[SIFT_SEC_POSTINGS].len
                || h.dictroot_off + u64::from(h.dictroot_n) * (size_of::<u64>() as u64) > size
            {
                return Err(seg_corrupt(seg, c"Sections do not tile the stream.", err));
            }
            status_ok(r3_seg_dict_open(
                &raw mut seg.sr,
                seg.hdr,
                seg.fmt >= SIFT_SEGFMT_F21,
                seg.fmt >= SIFT_SEGFMT_FMT11,
                seg.fmt >= SIFT_SEGFMT_LIVEROWS && (ent.flags & SIFT_SEG_DIRTY) != 0,
                mcxt,
                &raw mut seg.dict,
                err,
            ))?;
            r3_seg_sr_release(&raw mut seg.sr);
            Ok(raw.cast())
        })();
        r3_host_mcxt_switch(old);
        match res {
            Ok(p) => {
                *out = p;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
