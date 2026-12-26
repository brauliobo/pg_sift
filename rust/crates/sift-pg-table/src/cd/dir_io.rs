//! Live C-ABI cutover for disk chain writer and directory I/O from
//! `src/table/f2/col_delta/dir.c`.

use crate::cd::dir_cov_pg::{
    BLCKSZ, CSiftCdCovHdr, CSiftCdCoverage, CSiftColDeltaDirEntry, CSiftColDeltaDirHdr,
    CSiftColDeltaPageReader, ERR_LONG, ERR_SHORT, ERR_SPAN, SIFT_CDCOV_PAGE_CAP,
    SIFT_CDDIR_MAX_ENTRIES, sift_cddir_cov_extract_page, sift_cddir_cov_extract_records,
    sift_cddir_cov_page_hdr, sift_cddir_cov_page_items, sift_cddir_cov_sort_merge,
    sift_cddir_entry_of_page, sift_cddir_page_is_v2, sift_cddir_page_span,
    sift_col_delta_check_link, sift_col_delta_page_check, sift_r3_cdd_extract_blk_try,
    sift_r3_cdd_page_payload_cap, sift_r3_cdd_read_page_try, sift_r3_cdd_visit_entry_try,
    sift_rs_decode_cd_page_prev_xids,
};
use crate::common::pg_alloc_in;
use core::ffi::c_char;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::c_host::sift_host_check_interrupts;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::cd::compact::CSiftColDeltaBatch;
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::{INVALID_BLOCK_NUMBER, SIFT_CDLA_INDEXED_DIR, SIFT_CDPG_LEAVES};
use crate::ffi_guard;

#[allow(unused_imports)]
use sift_pg_base::abi::consts_shared::SIFT_CDLA_DIRTY_SCOPE;
#[allow(unused_imports)]
use sift_pg_base::abi::consts_shared::SIFT_CDLA_DIRTY_TIME0;
#[allow(unused_imports)]
use sift_pg_base::abi::consts_shared::SIFT_CDLA_DIRTY_TIME1;
#[allow(unused_imports)]
use sift_pg_base::abi::consts_shared::SIFT_CDLA_TID_ONLY;
#[allow(unused_imports)]
use sift_pg_base::abi::consts_shared::SIFT_CDPG_DIRTY_SCOPE;
#[allow(unused_imports)]
use sift_pg_base::abi::consts_shared::SIFT_CDPG_DIRTY_TIME0;
#[allow(unused_imports)]
use sift_pg_base::abi::consts_shared::SIFT_CDPG_DIRTY_TIME1;

use crate::pg_leaf::cd_disk::{
    cdio_append_in_place_try as sift_r3_cdio_append_in_place_try,
    cdio_dir_newest_data_try as sift_r3_cdio_dir_newest_data_try,
};

#[inline]
const fn anchor_flags_of(page_flags: u16) -> u16 {
    (if (page_flags & SIFT_CDPG_DIRTY_TIME0) != 0 {
        SIFT_CDLA_DIRTY_TIME0
    } else {
        0
    }) | (if (page_flags & SIFT_CDPG_DIRTY_TIME1) != 0 {
        SIFT_CDLA_DIRTY_TIME1
    } else {
        0
    }) | (if (page_flags & SIFT_CDPG_DIRTY_SCOPE) != 0 {
        SIFT_CDLA_DIRTY_SCOPE
    } else {
        0
    })
}

/// Entrypoint for `sift_col_delta_disk_append_in_place`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_col_delta_disk_append_in_place(
    d: *mut c_void,
    a_ptr: *const CSiftColDeltaAnchor,
    b_ptr: *mut CSiftColDeltaBatch,
    next: u64,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `a_ptr` and `b_ptr` are valid.
        let (a, b) = unsafe { (&*a_ptr, &*b_ptr) };
        let indexed = (a.flags & SIFT_CDLA_INDEXED_DIR) != 0;
        let mut flags = a.flags | anchor_flags_of(b.page_flags);
        if (b.page_flags & SIFT_CDPG_LEAVES) != 0 {
            flags &= !SIFT_CDLA_TID_ONLY;
        }
        if a.delta_head_blkno == INVALID_BLOCK_NUMBER || flags != a.flags {
            // SAFETY: caller provides writable `out_ok`.
            unsafe { *out_ok = false };
            return Ok(());
        }
        let data_head = if indexed {
            let mut blk = INVALID_BLOCK_NUMBER;
            crate::guard::host_try(|eb| {
                // SAFETY: reads newest data block from directory head inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_cdio_dir_newest_data_try(d, a.delta_head_blkno, &mut blk, eb) }
            })?;
            blk
        } else {
            a.delta_head_blkno
        };
        let dir_head = if indexed {
            a.delta_head_blkno
        } else {
            INVALID_BLOCK_NUMBER
        };
        let mut ok = false;
        crate::guard::host_try(|eb| {
            // SAFETY: appends in place inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_cdio_append_in_place_try(
                    d, data_head, dir_head, b_ptr, next, true, &mut ok, eb,
                )
            }
        })?;
        // SAFETY: caller provides writable `out_ok`.
        unsafe { *out_ok = ok };
        Ok(())
    })
}

/// Computes merged XID range and tail anchor flag bits for `parts[0..n)`.
///
/// # Safety
/// `parts`, `lo_out`, `hi_out`, and `tbits_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cddir_parts_summary(
    parts: *const CSiftColDeltaBatch,
    n: c_int,
    lo_out: *mut u64,
    hi_out: *mut u64,
    tbits_out: *mut u16,
) {
    let mut lo = 0u64;
    let mut hi = 0u64;
    let mut tbits = 0u16;
    let _ = (
        core::mem::size_of::<CSiftColDeltaAnchor>(),
        ptr::null::<u8>(),
    );
    if !parts.is_null() && n > 0 {
        // SAFETY: `parts` has `n` entries.
        let slice = unsafe { core::slice::from_raw_parts(parts, n as usize) };
        for p in slice {
            if p.min_xid != 0 && (lo == 0 || p.min_xid < lo) {
                lo = p.min_xid;
            }
            if p.max_xid > hi {
                hi = p.max_xid;
            }
            let pf = p.page_flags;
            if (pf & SIFT_CDPG_DIRTY_TIME0) != 0 {
                tbits |= 1 << 2;
            }
            if (pf & SIFT_CDPG_DIRTY_TIME1) != 0 {
                tbits |= 1 << 3;
            }
            if (pf & SIFT_CDPG_DIRTY_SCOPE) != 0 {
                tbits |= 1 << 4;
            }
            if (pf & SIFT_CDPG_LEAVES) != 0 {
                tbits |= 1 << 5;
            } else {
                tbits |= 1 << 6;
            }
        }
        if (tbits & (1 << 5)) != 0 {
            tbits &= !(1 << 6);
        }
    }
    // SAFETY: caller provides writable outputs.
    unsafe {
        if !lo_out.is_null() {
            *lo_out = lo;
        }
        if !hi_out.is_null() {
            *hi_out = hi;
        }
        if !tbits_out.is_null() {
            *tbits_out = tbits;
        }
    }
}

/// Entrypoint for `sift_cddir_cov_batches_extract`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe fn sift_rs_cddir_cov_batches_extract(
    rel: *mut c_void,
    blks: *const u32,
    parts: *const CSiftColDeltaBatch,
    n: c_int,
    first_ord: u32,
    ncov_out: *mut u32,
    cov_out: *mut *mut CSiftCdCoverage,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut all: Vec<CSiftCdCoverage> = Vec::with_capacity((n.max(0) as usize * 4).max(16));
        let mut tmp = [crate::cd::dir_cov_pg::CSiftCdCoverage::default(); SIFT_CDCOV_PAGE_CAP];

        for i in 0..n.max(0) {
            let ord = (first_ord + i as u32) as u16;
            // SAFETY: `parts` has `n` entries.
            let part = unsafe { &*parts.add(i as usize) };
            let k = if !part.bytes.is_null() {
                // SAFETY: extracts coverage from in-memory batch bytes.
                unsafe {
                    sift_cddir_cov_extract_records(
                        part.bytes,
                        part.nbytes,
                        ord,
                        tmp.as_mut_ptr(),
                        SIFT_CDCOV_PAGE_CAP as u32,
                    )
                }
            } else {
                let mut k_blk = 0u32;
                // SAFETY: `blks` has `n` entries.
                let blk = unsafe { *blks.add(i as usize) };
                crate::guard::host_try(|eb| {
                    // SAFETY: reads block and extracts coverage inside `SIFT_HOST_TRY`.
                    unsafe {
                        sift_r3_cdd_extract_blk_try(
                            rel,
                            blk,
                            ord,
                            tmp.as_mut_ptr(),
                            SIFT_CDCOV_PAGE_CAP as u32,
                            &mut k_blk,
                            eb,
                        )
                    }
                })?;
                k_blk
            };
            all.extend_from_slice(&tmp[..(k as usize).min(SIFT_CDCOV_PAGE_CAP)]);
        }
        let (nmerged, out_ptr) = merge_cov_to_pg(&mut all)?;
        // SAFETY: caller provides writable `ncov_out` and `cov_out`.
        unsafe {
            *ncov_out = nmerged;
            *cov_out = out_ptr;
        }
        Ok(())
    })
}

fn merge_cov_to_pg(
    all: &mut [CSiftCdCoverage],
) -> Result<(u32, *mut CSiftCdCoverage), sift_host::SiftError> {
    let nmerged = if all.is_empty() {
        0
    } else {
        // SAFETY: sorts and merges coverage records in-place.
        unsafe { sift_cddir_cov_sort_merge(all.as_mut_ptr(), all.len() as u32) }
    };
    let out_ptr = pg_alloc_in(
        ptr::null_mut(),
        (nmerged as usize).max(1) * size_of::<CSiftCdCoverage>(),
        false,
    )?
    .cast::<CSiftCdCoverage>();
    if nmerged > 0 {
        // SAFETY: copies merged coverage into PG-allocated buffer.
        unsafe { ptr::copy_nonoverlapping(all.as_ptr(), out_ptr, nmerged as usize) };
    }
    Ok((nmerged, out_ptr))
}

unsafe fn read_cdd_page_checked(
    read_fn: unsafe extern "C" fn(*mut c_void, u32, *mut c_char) -> *const c_char,
    ctx: *mut c_void,
    blk: u32,
    page: &mut [u8],
    why: &mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: reads page inside `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_cdd_read_page_try(
                read_fn,
                ctx,
                blk,
                page.as_mut_ptr().cast::<c_char>(),
                why,
                eb,
            )
        }
    })
}

/// Entrypoint for `sift_cddir_cov_chunk_take`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_cddir_cov_chunk_take(
    rel: *mut c_void,
    blks: *const u32,
    parts: *const CSiftColDeltaBatch,
    n: c_int,
    first_ord: u32,
    cov_out: *mut *mut CSiftCdCoverage,
    ncov_out: *mut u32,
    take_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: returns `SIFT_PAGE_PAYLOAD`.
        let payload_cap = sift_r3_cdd_page_payload_cap();
        let mut take = n.min(SIFT_CDDIR_MAX_ENTRIES as c_int);
        while take > 1 {
            let mut ncov = 0u32;
            let mut cov: *mut CSiftCdCoverage = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: extracts coverage for `take` batches.
                unsafe {
                    sift_rs_cddir_cov_batches_extract(
                        rel, blks, parts, take, first_ord, &mut ncov, &mut cov, eb,
                    )
                }
            })?;
            let need = size_of::<CSiftColDeltaDirHdr>()
                + (take as usize) * size_of::<CSiftColDeltaDirEntry>()
                + size_of::<CSiftCdCovHdr>()
                + (ncov as usize) * size_of::<CSiftCdCoverage>();
            if need <= payload_cap {
                // SAFETY: caller provides writable output pointers.
                unsafe {
                    *cov_out = cov;
                    *ncov_out = ncov;
                    *take_out = take;
                }
                return Ok(());
            }
            // SAFETY: frees oversized candidate coverage buffer.
            unsafe { crate::c_host::sift_host_free(cov.cast()) };
            take = (take / 2).max(1);
        }
        crate::guard::host_try(|eb| {
            // SAFETY: extracts single-batch coverage.
            unsafe {
                sift_rs_cddir_cov_batches_extract(
                    rel, blks, parts, 1, first_ord, ncov_out, cov_out, eb,
                )
            }
        })?;
        // SAFETY: caller provides writable `take_out`.
        unsafe { *take_out = 1 };
        Ok(())
    })
}

/// Entrypoint for `sift_cddir_cov_promote_entries`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_cddir_cov_promote_entries(
    head: u32,
    n: c_int,
    reader: *const CSiftColDeltaPageReader,
    entries: *mut CSiftColDeltaDirEntry,
    cov_out: *mut *mut CSiftCdCoverage,
    ncov_out: *mut u32,
    min_xid: *mut u64,
    max_xid: *mut u64,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut page = vec![0u8; BLCKSZ];
        let mut all: Vec<CSiftCdCoverage> = Vec::with_capacity((n.max(0) as usize * 8).max(16));
        let mut tmp = [crate::cd::dir_cov_pg::CSiftCdCoverage::default(); SIFT_CDCOV_PAGE_CAP];
        // SAFETY: `reader` is valid.
        let rdr = unsafe { &*reader };
        let mut blk = head;
        let mut why: *const c_char = ptr::null();

        for i in (0..n).rev() {
            // SAFETY: reads data page inside `SIFT_HOST_TRY`.
            unsafe { read_cdd_page_checked(rdr.read, rdr.ctx, blk, &mut page, &mut why)? };
            let p_ptr = page.as_ptr().cast::<c_char>();
            if why.is_null() {
                // SAFETY: checks page integrity.
                why = unsafe { sift_col_delta_page_check(p_ptr.cast()) };
            }
            let mut prev_blk = INVALID_BLOCK_NUMBER;
            let mut p_min = 0u64;
            let mut p_max = 0u64;
            // SAFETY: reads header fields from `page`.
            unsafe {
                sift_rs_decode_cd_page_prev_xids(p_ptr, &mut prev_blk, &mut p_min, &mut p_max)
            };
            if why.is_null() {
                let expect_prev = if i == 0 {
                    INVALID_BLOCK_NUMBER
                } else {
                    prev_blk
                };
                // SAFETY: checks chain link.
                why = unsafe { sift_col_delta_check_link(p_ptr.cast(), i + 1, expect_prev) };
            }
            if !why.is_null() {
                break;
            }
            // SAFETY: extracts coverage and summarizes entry.
            let k = unsafe {
                sift_cddir_cov_extract_page(
                    p_ptr,
                    i as u16,
                    tmp.as_mut_ptr(),
                    SIFT_CDCOV_PAGE_CAP as u32,
                )
            };
            // SAFETY: `entries` has `n` slots.
            unsafe { *entries.add(i as usize) = sift_cddir_entry_of_page(blk, p_ptr) };
            // SAFETY: updates min/max xid outputs.
            unsafe {
                if *min_xid == 0 || (p_min != 0 && p_min < *min_xid) {
                    *min_xid = p_min;
                }
                if p_max > *max_xid {
                    *max_xid = p_max;
                }
            }
            all.extend_from_slice(&tmp[..(k as usize).min(SIFT_CDCOV_PAGE_CAP)]);
            blk = prev_blk;
        }

        if !why.is_null() {
            // SAFETY: caller provides writable outputs.
            unsafe {
                *cov_out = ptr::null_mut();
                *ncov_out = 0;
                *why_out = why;
            }
            return Ok(());
        }
        let (nmerged, out_ptr) = merge_cov_to_pg(&mut all)?;
        // SAFETY: caller provides writable outputs.
        unsafe {
            *ncov_out = nmerged;
            *cov_out = out_ptr;
            *why_out = ptr::null();
        }
        Ok(())
    })
}

/// Shared implementation for `sift_cddir_chain_entries` and
/// `sift_cddir_chain_entries_cov`.
///
/// # Safety
/// All non-null pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_cddir_read_dir_chain(
    anchor_ptr: *const CSiftColDeltaAnchor,
    reader_ptr: *const CSiftColDeltaPageReader,
    start: c_int,
    dir_blks_out: *mut *mut u32,
    ndir_out: *mut c_int,
    want_entries: bool,
    entries_out: *mut *mut CSiftColDeltaDirEntry,
    cov_out: *mut *mut CSiftCdCoverage,
    ncov_out: *mut u32,
    cov_complete_out: *mut bool,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `anchor_ptr` and `reader_ptr` are valid.
        let (anchor, reader) = unsafe { (&*anchor_ptr, &*reader_ptr) };
        let npages = c_int::from(anchor.npages);
        let ent_ptr = if want_entries {
            pg_alloc_in(
                ptr::null_mut(),
                (npages.max(1) as usize) * size_of::<CSiftColDeltaDirEntry>(),
                false,
            )?
            .cast::<CSiftColDeltaDirEntry>()
        } else {
            ptr::null_mut()
        };
        let mut page = vec![0u8; BLCKSZ];
        let mut dir_blks: Vec<u32> = Vec::new();
        let mut cov_vec: Vec<CSiftCdCoverage> = Vec::new();
        let mut complete = !cov_out.is_null();
        let mut why: *const c_char = ptr::null();
        let mut filled = npages;
        let mut blk = anchor.delta_head_blkno;

        while filled > start && why.is_null() {
            crate::guard::host_try(|eb| {
                // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
                unsafe { sift_host_check_interrupts(eb) }
            })?;
            if blk == INVALID_BLOCK_NUMBER {
                why = ERR_SHORT.as_ptr();
                break;
            }
            // SAFETY: reads directory page inside `SIFT_HOST_TRY`.
            unsafe {
                read_cdd_page_checked(reader.read_dir, reader.ctx, blk, &mut page, &mut why)?
            };
            let p_ptr = page.as_ptr().cast::<c_char>();
            let mut lo = 0;
            let mut hi = 0;
            if why.is_null() {
                // SAFETY: validates directory page span.
                why = unsafe {
                    sift_cddir_page_span(p_ptr, npages, dir_blks.is_empty(), &mut lo, &mut hi)
                };
            }
            if why.is_null() && hi != filled {
                why = ERR_SPAN.as_ptr();
            }
            if !why.is_null() {
                break;
            }
            dir_blks.push(blk);
            // SAFETY: gets data pointer of validated page.
            let dp = unsafe { crate::cd::dir_cov_pg::cdd_page_data_ptr(p_ptr) };
            if !ent_ptr.is_null() {
                // SAFETY: copies `(hi - lo)` entries into `ent_ptr[lo..hi]`.
                unsafe {
                    let src_e = dp
                        .add(size_of::<CSiftColDeltaDirHdr>())
                        .cast::<CSiftColDeltaDirEntry>();
                    ptr::copy_nonoverlapping(src_e, ent_ptr.add(lo as usize), (hi - lo) as usize);
                }
            }
            // SAFETY: checks v2 coverage.
            if complete && unsafe { sift_cddir_page_is_v2(p_ptr) } {
                // SAFETY: reads validated v2 coverage trailer.
                unsafe {
                    let ch = &*sift_cddir_cov_page_hdr(p_ptr);
                    let items = core::slice::from_raw_parts(
                        sift_cddir_cov_page_items(p_ptr),
                        ch.ncov as usize,
                    );
                    for item in items {
                        if u32::from(item.page_ordinal) < u32::from(anchor.npages) {
                            cov_vec.push(*item);
                        }
                    }
                }
            } else if !cov_out.is_null() {
                complete = false;
            }
            filled = lo;
            // SAFETY: reads `next_dir_blk` from validated header.
            blk = unsafe { (*dp.cast::<CSiftColDeltaDirHdr>()).next_dir_blk };
        }
        if why.is_null() && start == 0 && blk != INVALID_BLOCK_NUMBER {
            why = ERR_LONG.as_ptr();
        }
        if !why.is_null() {
            if !ent_ptr.is_null() {
                // SAFETY: frees temporary PG allocation.
                unsafe { crate::c_host::sift_host_free(ent_ptr.cast()) };
            }
            // SAFETY: sets null outputs on error.
            unsafe {
                *dir_blks_out = ptr::null_mut();
                *ndir_out = 0;
                if !cov_out.is_null() {
                    *cov_out = ptr::null_mut();
                    *ncov_out = 0;
                    *cov_complete_out = false;
                }
                *why_out = why;
            }
            return Ok(());
        }
        let blks_pg = if dir_blks.is_empty() {
            ptr::null_mut()
        } else {
            let p = pg_alloc_in(ptr::null_mut(), dir_blks.len() * size_of::<u32>(), false)?
                .cast::<u32>();
            // SAFETY: copies collected block numbers into PG allocation.
            unsafe { ptr::copy_nonoverlapping(dir_blks.as_ptr(), p, dir_blks.len()) };
            p
        };
        // SAFETY: writes outputs.
        unsafe {
            *dir_blks_out = blks_pg;
            *ndir_out = dir_blks.len() as c_int;
            if want_entries && !entries_out.is_null() {
                *entries_out = ent_ptr;
            }
            if !cov_out.is_null() {
                if complete {
                    let nmerged = if cov_vec.is_empty() {
                        0
                    } else {
                        sift_cddir_cov_sort_merge(cov_vec.as_mut_ptr(), cov_vec.len() as u32)
                    };
                    let cp = if nmerged > 0 {
                        let p = pg_alloc_in(
                            ptr::null_mut(),
                            (nmerged as usize) * size_of::<CSiftCdCoverage>(),
                            false,
                        )?
                        .cast::<CSiftCdCoverage>();
                        ptr::copy_nonoverlapping(cov_vec.as_ptr(), p, nmerged as usize);
                        p
                    } else {
                        ptr::null_mut()
                    };
                    *cov_out = cp;
                    *ncov_out = nmerged;
                    *cov_complete_out = true;
                } else {
                    *cov_out = ptr::null_mut();
                    *ncov_out = 0;
                    *cov_complete_out = false;
                }
            }
            *why_out = ptr::null();
        }
        Ok(())
    })
}

/// Entrypoint for `sift_cddir_chain_walk`.
///
/// # Safety
/// All pointers and callback must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_cddir_chain_walk(
    anchor_ptr: *const CSiftColDeltaAnchor,
    reader_ptr: *const CSiftColDeltaPageReader,
    start: c_int,
    dir_blks: *const u32,
    ndir: c_int,
    visit: unsafe extern "C" fn(*mut c_void, c_int, *const CSiftColDeltaDirEntry) -> *const c_char,
    arg: *mut c_void,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `anchor_ptr` and `reader_ptr` are valid.
        let (anchor, reader) = unsafe { (&*anchor_ptr, &*reader_ptr) };
        let npages = c_int::from(anchor.npages);
        let mut page = vec![0u8; BLCKSZ];
        let mut why: *const c_char = ptr::null();
        let mut next = start;

        for k in (0..ndir).rev() {
            crate::guard::host_try(|eb| {
                // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
                unsafe { sift_host_check_interrupts(eb) }
            })?;
            // SAFETY: `dir_blks` has `ndir` entries.
            let blk = unsafe { *dir_blks.add(k as usize) };
            // SAFETY: reads directory page inside `SIFT_HOST_TRY`.
            unsafe {
                read_cdd_page_checked(reader.read_dir, reader.ctx, blk, &mut page, &mut why)?
            };
            let p_ptr = page.as_ptr().cast::<c_char>();
            let mut lo = 0;
            let mut hi = 0;
            if why.is_null() {
                // SAFETY: validates span.
                why = unsafe { sift_cddir_page_span(p_ptr, npages, k == 0, &mut lo, &mut hi) };
            }
            if why.is_null()
                && if k == ndir - 1 {
                    lo > start || hi <= start
                } else {
                    lo != next
                }
            {
                why = ERR_SPAN.as_ptr();
            }
            if !why.is_null() {
                break;
            }
            // SAFETY: gets data pointer of validated page.
            let dp = unsafe { crate::cd::dir_cov_pg::cdd_page_data_ptr(p_ptr) };
            // SAFETY: iterates entries `[max(lo, start)..hi)` calling `visit`.
            let ents = unsafe {
                dp.add(size_of::<CSiftColDeltaDirHdr>())
                    .cast::<CSiftColDeltaDirEntry>()
            };
            for i in lo.max(start)..hi {
                crate::guard::host_try(|eb| {
                    // SAFETY: calls visitor inside `SIFT_HOST_TRY`.
                    unsafe {
                        sift_r3_cdd_visit_entry_try(
                            visit,
                            arg,
                            i,
                            ents.add((i - lo) as usize),
                            &mut why,
                            eb,
                        )
                    }
                })?;
                if !why.is_null() {
                    break;
                }
            }
            if !why.is_null() {
                break;
            }
            next = hi;
        }
        // SAFETY: caller provides writable `why_out`.
        unsafe { *why_out = why };
        Ok(())
    })
}
