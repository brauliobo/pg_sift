//! Segment DOCMAP, row-expansion, and field-DL C-ABI entrypoints.

use core::ffi::c_int;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_bm25_ffi::seg_abi::{
    CDocMap, CSiftDocChunk, CSiftDocSBRef, CSiftSegment, SIFT_BLK_PAGES, SIFT_SEGFMT_FIELDDL,
};

use super::docmap::{docmap_rs, docref_rs, index_sb_rs, load_sb_rs};
use super::rows::{
    dl_row_rs, expand_row_rs, indexed_rs, loaded_rs, seg_block_field_dl_rs, seg_docs_next_rs,
    seg_page_rs, seg_sb_dirty_rs,
};

/* ---- Fallible C-ABI entrypoints ---- */

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_docmap(
    seg: *mut CSiftSegment,
    out: *mut *mut CDocMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `docmap_rs`.
    unsafe {
        match docmap_rs(&mut *seg, err) {
            Ok(dm) => {
                *out = dm;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_index_sb(
    seg: *mut CSiftSegment,
    dm: *mut CDocMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `index_sb_rs`.
    unsafe {
        index_sb_rs(&mut *seg, &mut *dm, err)
            .err()
            .unwrap_or(SiftStatus::Ok)
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_load_sb(
    seg: *mut CSiftSegment,
    dm: *mut CDocMap,
    i: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `load_sb_rs`.
    unsafe {
        load_sb_rs(&mut *seg, &mut *dm, i, err)
            .err()
            .unwrap_or(SiftStatus::Ok)
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_docref(
    seg: *mut CSiftSegment,
    dm: *mut CDocMap,
    i: u32,
    out: *mut CSiftDocSBRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `docref_rs`.
    unsafe {
        match docref_rs(&mut *seg, &mut *dm, i, err) {
            Ok(r) => {
                *out = r;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_loaded(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    out: *mut *mut CDocMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `loaded_rs`.
    unsafe {
        match loaded_rs(&mut *seg, &*dc, err) {
            Ok(dm) => {
                *out = dm;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_indexed(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    out: *mut *mut CDocMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `indexed_rs`.
    unsafe {
        match indexed_rs(&mut *seg, &*dc, err) {
            Ok(dm) => {
                *out = dm;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_expand_row(
    dm: *mut CDocMap,
    page: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `expand_row_rs`.
    unsafe {
        expand_row_rs(&mut *dm, page as usize, err)
            .err()
            .unwrap_or(SiftStatus::Ok)
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_docs_next(
    seg: *mut CSiftSegment,
    sb: u32,
    dc: *mut CSiftDocChunk,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `seg_docs_next_rs`.
    unsafe {
        match seg_docs_next_rs(&mut *seg, sb, &mut *dc, err) {
            Ok(ok) => {
                *out_ok = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_sb_dirty(
    seg: *mut CSiftSegment,
    sb: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `seg_sb_dirty_rs`.
    unsafe {
        match seg_sb_dirty_rs(&mut *seg, sb, err) {
            Ok(b) => {
                *out = b;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_page(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    page: c_int,
    present: *mut u64,
    dl: *mut *const u16,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `seg_page_rs`.
    unsafe {
        match seg_page_rs(&mut *seg, &*dc, page as usize, present, dl, err) {
            Ok(ok) => {
                *out_ok = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_block_dl(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    block: c_int,
    want: u32,
    rows: *mut *const u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `seg`, `dc`, and `rows[0..SIFT_BLK_PAGES]` are valid.
    unsafe {
        let dm = match indexed_rs(&mut *seg, &*dc, err) {
            Ok(d) => &mut *d,
            Err(st) => return st,
        };
        for pg in 0..SIFT_BLK_PAGES {
            let page = (block as usize) * SIFT_BLK_PAGES + pg;
            let hit = ((want >> pg) & 1) != 0 && ((dm.pagemask[page / 64] >> (page % 64)) & 1) != 0;
            *rows.add(pg) = if hit {
                match dl_row_rs(dm, page, err) {
                    Ok(r) => r,
                    Err(st) => return st,
                }
            } else {
                ptr::null()
            };
        }
    }
    SiftStatus::Ok
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_nfields(
    seg: *mut CSiftSegment,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `seg` is valid.
    unsafe {
        let s = &mut *seg;
        if s.fmt < SIFT_SEGFMT_FIELDDL {
            *out = 0;
            return SiftStatus::Ok;
        }
        match docmap_rs(s, err) {
            Ok(dm) => {
                let ft = (*dm).ft;
                *out = if ft.is_null() {
                    0
                } else {
                    (*ft).nfields as c_int
                };
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_field_sums(
    seg: *mut CSiftSegment,
    sum_dl: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `seg` and `sum_dl` are valid.
    unsafe {
        match docmap_rs(&mut *seg, err) {
            Ok(dm) => {
                let ft = &*(*dm).ft;
                ptr::copy_nonoverlapping(ft.sum_dl.as_ptr(), sum_dl, ft.nfields as usize);
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Caller provides valid pointers.
pub unsafe extern "C" fn sift_rs_r3_seg_block_field_dl(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    block: c_int,
    want: u32,
    f: c_int,
    rows: *mut *const u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwarded to `seg_block_field_dl_rs`.
    unsafe {
        seg_block_field_dl_rs(&mut *seg, &*dc, block as usize, want, f as usize, rows, err)
            .err()
            .unwrap_or(SiftStatus::Ok)
    }
}
