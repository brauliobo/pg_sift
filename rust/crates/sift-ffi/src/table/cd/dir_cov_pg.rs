//! Live C-ABI cutover for `src/table/f2/col_delta/dir_cov_pg.c` and pure directory
//! helpers from `src/table/f2/col_delta/dir.c`.

pub(crate) use crate::r3_f2_fm_ffi::col_delta_core::chain::{
    sift_col_delta_check_link, sift_col_delta_page_check,
};
pub(crate) use crate::table::cd::dir_cov::{
    sift_cddir_cov_extract_page, sift_cddir_cov_extract_records, sift_cddir_cov_page_hdr,
    sift_cddir_cov_page_items, sift_cddir_cov_sort_merge, sift_cddir_page_is_v2,
};
use crate::table::cd::dir_cov::{sift_cddir_cov_mark_pages, sift_cddir_cov_page_check};
pub(crate) use crate::table::cd::exec::sift_rs_decode_cd_page_prev_xids;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub(crate) use sift_abi::pg::BLCKSZ;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::ffi_guard;
use crate::table::cd::compact::{CSiftColDeltaBatch, CSiftColDeltaChain};
pub use crate::table::col_delta_abi::CSiftCdCoverage;
use crate::table::common::pg_alloc_in;
use crate::table::common::{
    INVALID_BLOCK_NUMBER, SIFT_CDDIR_CHAIN_MASK, SIFT_CDDIR_MAGIC, SIFT_CDDIR_VER, SIFT_CDPG_LEAVES,
};

use crate::table::common::SIFT_PT_COL_DELTA_DIR;
const SIFT_CDDIR_VER_V2: u16 = 2;
const SIFT_CDDIR_HAS_COV: u16 = 1 << 1;
pub(crate) const SIFT_CDDIR_MAX_ENTRIES: u32 = 250;
const SIFT_CDD_FLAG_TID_ONLY: u16 = 1 << 0;
const SIFT_CDD_FLAGS_KNOWN: u16 = 0x0007;
pub(crate) const SIFT_CDCOV_PAGE_CAP: usize = 256;

/// C-ABI mirror of `SiftColDeltaDirHdr` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaDirHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub part_id: u32,
    pub nentries: u32,
    pub total_delta_pages: u32,
    pub next_dir_blk: u32,
    pub chain_mask: u32,
    pub min_xid: u64,
    pub max_xid: u64,
}

const _: () = assert!(size_of::<CSiftColDeltaDirHdr>() == 48);

/// C-ABI mirror of `SiftColDeltaDirEntry` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaDirEntry {
    pub blkno: u32,
    pub nrecs: u16,
    pub flags: u16,
    pub part_gen: u64,
    pub granule_lo: u32,
    pub granule_hi: u32,
    pub attnum_bloom: u64,
}

const _: () = assert!(size_of::<CSiftColDeltaDirEntry>() == 32);

/// C-ABI mirror of `SiftColDeltaPrune`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaPrune {
    pub part_gen: u64,
    pub by_granule: bool,
    pub granule_lo: u32,
    pub granule_hi: u32,
    pub attnum_bloom: u64,
}

/// C-ABI mirror of `SiftCdCovHdr` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCdCovHdr {
    pub magic: u32,
    pub ncov: u32,
    pub cov_crc: u32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftColDeltaPageReader`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaPageReader {
    pub read: unsafe extern "C" fn(*mut c_void, u32, *mut c_char) -> *const c_char,
    pub read_dir: unsafe extern "C" fn(*mut c_void, u32, *mut c_char) -> *const c_char,
    pub ctx: *mut c_void,
}

pub use sift_abi::ffi::CSiftExtent;

pub(crate) use crate::table::pg_leaf::cd_disk::{
    cdd_extract_blk_try as sift_r3_cdd_extract_blk_try,
    cdd_inc_v2_neg_hits as sift_r3_cdd_inc_v2_neg_hits,
    cdd_page_data_mut as sift_r3_cdd_page_data_mut, cdd_page_init as sift_r3_cdd_page_init,
    cdd_page_layout_info as sift_r3_cdd_page_layout_info,
    cdd_page_payload_cap as sift_r3_cdd_page_payload_cap,
    cdd_page_set_used_and_seal as sift_r3_cdd_page_set_used_and_seal,
    cdd_read_page_try as sift_r3_cdd_read_page_try,
    cdd_visit_entry_try as sift_r3_cdd_visit_entry_try,
};

unsafe extern "C" {
    fn sift_col_delta_page_summary(page: *const c_char, seen: *mut CSiftColDeltaBatch);
}
#[allow(unused_imports)]
use crate::pg::externs::sift_pg_raise_status;

#[inline]
const fn cd_chain_mask(bloom: u64) -> u32 {
    (bloom | (bloom >> 32)) as u32
}

#[inline]
const fn cddir_prefix(h: &CSiftColDeltaDirHdr) -> u32 {
    if (h.flags & SIFT_CDDIR_CHAIN_MASK) != 0 {
        h.chain_mask
    } else {
        u32::MAX
    }
}

#[inline]
fn entry_of_batch(blk: u32, b: &CSiftColDeltaBatch) -> CSiftColDeltaDirEntry {
    CSiftColDeltaDirEntry {
        blkno: blk,
        nrecs: b.nentries,
        flags: b.dir_flags
            | if (b.page_flags & SIFT_CDPG_LEAVES) == 0 {
                SIFT_CDD_FLAG_TID_ONLY
            } else {
                0
            },
        part_gen: b.part_gen,
        granule_lo: b.granule_lo,
        granule_hi: b.granule_hi,
        attnum_bloom: b.attnum_bloom,
    }
}

/// Pure-Rust `sift_cddir_entry_wanted`.
///
/// # Safety
/// `e` must be a valid pointer; `prune` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_entry_wanted(
    e: *const CSiftColDeltaDirEntry,
    prune: *const CSiftColDeltaPrune,
) -> bool {
    if prune.is_null() {
        return true;
    }
    // SAFETY: `e` and `prune` are valid.
    let (ent, pr) = unsafe { (&*e, &*prune) };
    if pr.part_gen != 0 && ent.part_gen != 0 && ent.part_gen != pr.part_gen {
        return false;
    }
    if pr.by_granule && (ent.granule_hi < pr.granule_lo || ent.granule_lo > pr.granule_hi) {
        return false;
    }
    pr.attnum_bloom == 0 || (ent.attnum_bloom & pr.attnum_bloom) != 0
}

/// Pure-Rust `sift_cddir_entry_of_page`.
///
/// # Safety
/// `page` must be a valid 8 KB column-delta page.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_entry_of_page(
    blk: u32,
    page: *const c_char,
) -> CSiftColDeltaDirEntry {
    let mut seen = CSiftColDeltaBatch::default();
    // SAFETY: summarizes delta page records into `seen`.
    unsafe { sift_col_delta_page_summary(page, &mut seen) };
    entry_of_batch(blk, &seen)
}

/// Pure-Rust `sift_cddir_page_init`.
///
/// # Safety
/// `page` must be a valid writable 8 KB page buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_page_init(
    page: *mut c_char,
    page_gen: u64,
    part_id: u32,
    next_dir_blk: u32,
    pages_before: u32,
) {
    // SAFETY: initializes standard page header and writes `CSiftColDeltaDirHdr`.
    unsafe {
        sift_r3_cdd_page_init(page, page_gen, part_id);
        let h = sift_r3_cdd_page_data_mut(page).cast::<CSiftColDeltaDirHdr>();
        *h = CSiftColDeltaDirHdr {
            magic: SIFT_CDDIR_MAGIC,
            version: SIFT_CDDIR_VER,
            flags: 0,
            crc32c: 0,
            part_id,
            nentries: 0,
            total_delta_pages: pages_before,
            next_dir_blk,
            chain_mask: INVALID_BLOCK_NUMBER,
            min_xid: 0,
            max_xid: 0,
        };
        sift_r3_cdd_page_set_used_and_seal(page, size_of::<CSiftColDeltaDirHdr>() as u32);
    }
}

#[inline]
fn widen_xids(h: &mut CSiftColDeltaDirHdr, lo: u64, hi: u64) {
    if lo == 0 {
        return;
    }
    if h.min_xid == 0 || lo < h.min_xid {
        h.min_xid = lo;
    }
    if hi > h.max_xid {
        h.max_xid = hi;
    }
}

#[inline]
unsafe fn upgrade_dir_mask(page: *mut c_char) {
    // SAFETY: `page` holds a valid `CSiftColDeltaDirHdr` followed by `nentries` entries.
    unsafe {
        let data = sift_r3_cdd_page_data_mut(page);
        let h = &mut *data.cast::<CSiftColDeltaDirHdr>();
        if (h.flags & SIFT_CDDIR_CHAIN_MASK) == 0 {
            let mut mask = if h.next_dir_blk == INVALID_BLOCK_NUMBER {
                let ents = core::slice::from_raw_parts(
                    data.add(size_of::<CSiftColDeltaDirHdr>())
                        .cast::<CSiftColDeltaDirEntry>(),
                    h.nentries as usize,
                );
                let mut m = 0u32;
                for e in ents {
                    m |= cd_chain_mask(e.attnum_bloom);
                }
                m
            } else {
                u32::MAX
            };
            let _ = &mut mask;
            h.flags |= SIFT_CDDIR_CHAIN_MASK;
            h.chain_mask = mask;
        }
    }
}

/// Pure-Rust `sift_cddir_page_append_batch`.
///
/// # Safety
/// `page` and `ents` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_page_append_batch(
    page: *mut c_char,
    ents: *const CSiftColDeltaDirEntry,
    n: c_int,
    expect_prev_total: u32,
    min_xid: u64,
    max_xid: u64,
) {
    // SAFETY: `page` and `ents[0..n)` are valid per caller contract.
    unsafe {
        let data = sift_r3_cdd_page_data_mut(page);
        let h = &mut *data.cast::<CSiftColDeltaDirHdr>();
        if h.total_delta_pages != expect_prev_total
            || n <= 0
            || h.nentries.saturating_add(n as u32) > SIFT_CDDIR_MAX_ENTRIES
        {
            let mut eb = SiftErrBuf::zeroed();
            let msg = b"CDDIR append batch exceeds page bounds";
            let len = msg.len().min(eb.msg.len() - 1);
            eb.msg[..len].copy_from_slice(&msg[..len]);
            eb.msg_len = len as u32;
            eb.status = SiftStatus::ErrInvariant as u32;
            sift_pg_raise_status(ptr::null_mut(), SiftStatus::ErrInvariant, &eb);
        }
        upgrade_dir_mask(page);
        let slice = core::slice::from_raw_parts(ents, n as usize);
        for e in slice {
            h.chain_mask |= cd_chain_mask(e.attnum_bloom);
        }
        let dst = data
            .add(
                size_of::<CSiftColDeltaDirHdr>()
                    + (h.nentries as usize) * size_of::<CSiftColDeltaDirEntry>(),
            )
            .cast::<CSiftColDeltaDirEntry>();
        ptr::copy_nonoverlapping(ents, dst, slice.len());
        h.nentries += slice.len() as u32;
        h.total_delta_pages += slice.len() as u32;
        widen_xids(h, min_xid, max_xid);
        let used = size_of::<CSiftColDeltaDirHdr>()
            + (h.nentries as usize) * size_of::<CSiftColDeltaDirEntry>();
        sift_r3_cdd_page_set_used_and_seal(page, used as u32);
    }
}

/// Pure-Rust `sift_cddir_page_widen_last`.
///
/// # Safety
/// `page` and `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_page_widen_last(
    page: *mut c_char,
    b_ptr: *const CSiftColDeltaBatch,
) {
    // SAFETY: `page` holds a valid CDDIR page with `nentries >= 1` and `b_ptr` is valid.
    unsafe {
        crate::table::pg_leaf::cd_fold::cd_phase_visit(29);
        let b = &*b_ptr;
        upgrade_dir_mask(page);
        let data = sift_r3_cdd_page_data_mut(page);
        let h = &mut *data.cast::<CSiftColDeltaDirHdr>();
        h.chain_mask |= cd_chain_mask(b.attnum_bloom);
        let last_ptr = data
            .add(size_of::<CSiftColDeltaDirHdr>())
            .cast::<CSiftColDeltaDirEntry>()
            .add((h.nentries - 1) as usize);
        let last = &mut *last_ptr;
        if last.part_gen != b.part_gen {
            last.part_gen = 0;
        }
        last.granule_lo = last.granule_lo.min(b.granule_lo);
        last.granule_hi = last.granule_hi.max(b.granule_hi);
        last.attnum_bloom |= b.attnum_bloom;
        last.nrecs = last.nrecs.wrapping_add(b.nentries);
        let clear_tid_only = if (b.page_flags & SIFT_CDPG_LEAVES) != 0 {
            SIFT_CDD_FLAG_TID_ONLY
        } else {
            0
        };
        last.flags = (last.flags | b.dir_flags) & !clear_tid_only;
        if b.nentries > 0 {
            widen_xids(h, b.min_xid, b.max_xid);
        }
        if sift_cddir_page_is_v2(page.cast_const()) {
            crate::table::cd::api::sift_cddir_cov_page_widen_last(page, b_ptr);
        } else {
            let mut layout_ok = false;
            let mut ptype = 0u8;
            let mut pflags = 0u8;
            let mut used = 0u32;
            let mut sum_ok = false;
            let mut dp: *const u8 = ptr::null();
            sift_r3_cdd_page_layout_info(
                page.cast_const(),
                &mut layout_ok,
                &mut ptype,
                &mut pflags,
                &mut used,
                &mut sum_ok,
                &mut dp,
            );
            sift_r3_cdd_page_set_used_and_seal(page, used);
        }
    }
}

const ERR_LAYOUT: &CStr = c"a page of the directory is not laid out as a page of the index";
const ERR_TYPE: &CStr = c"a page of the directory is not a column delta directory page";
const ERR_CSUM: &CStr = c"a page of the directory does not match its checksum";
const ERR_HDR: &CStr = c"a page of the directory has a header this format does not have";
const ERR_ROOM: &CStr =
    c"a page of the directory holds a count of entries it does not have room for";
const ERR_DEPTH: &CStr = c"a page of the directory is not as deep as its links say";
const ERR_MASK: &CStr = c"the column delta directory mask misses an entry";
const ERR_ENT: &CStr = c"an entry of the directory is not one of this format";
pub(crate) const ERR_SPAN: &CStr =
    c"a page of the directory does not hold the pages its anchor counts";
pub(crate) const ERR_SHORT: &CStr = c"the directory of a chain is shorter than its anchor says";
pub(crate) const ERR_LONG: &CStr = c"the directory of a chain is longer than its anchor says";

/// Pure-Rust `sift_cddir_page_check`.
///
/// # Safety
/// `page` must be a valid 8 KB page buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_page_check(page: *const c_char) -> *const c_char {
    let mut layout_ok = false;
    let mut ptype = 0u8;
    let mut pflags = 0u8;
    let mut used = 0u32;
    let mut sum_ok = false;
    let mut dp: *const u8 = ptr::null();
    // SAFETY: inspects page header, opaque, used bytes, and checksum.
    unsafe {
        sift_r3_cdd_page_layout_info(
            page,
            &mut layout_ok,
            &mut ptype,
            &mut pflags,
            &mut used,
            &mut sum_ok,
            &mut dp,
        );
    }
    if !layout_ok {
        return ERR_LAYOUT.as_ptr();
    }
    if ptype != SIFT_PT_COL_DELTA_DIR as u8 || pflags != 0 {
        return ERR_TYPE.as_ptr();
    }
    if (used as usize) < size_of::<CSiftColDeltaDirHdr>() || !sum_ok {
        return ERR_CSUM.as_ptr();
    }
    // SAFETY: `used >= 48`.
    let h = unsafe { &*dp.cast::<CSiftColDeltaDirHdr>() };
    let v2 = h.version == SIFT_CDDIR_VER_V2 && (h.flags & SIFT_CDDIR_HAS_COV) != 0;
    if h.magic != SIFT_CDDIR_MAGIC
        || (!v2
            && (h.version != SIFT_CDDIR_VER
                || (h.flags & !SIFT_CDDIR_CHAIN_MASK) != 0
                || (h.flags == 0 && h.chain_mask != INVALID_BLOCK_NUMBER)))
        || (v2 && (h.flags & !(SIFT_CDDIR_CHAIN_MASK | SIFT_CDDIR_HAS_COV)) != 0)
    {
        return ERR_HDR.as_ptr();
    }
    let expect_used = size_of::<CSiftColDeltaDirHdr>()
        + (h.nentries as usize) * size_of::<CSiftColDeltaDirEntry>();
    if h.nentries < 1
        || h.nentries > SIFT_CDDIR_MAX_ENTRIES
        || h.nentries > h.total_delta_pages
        || (!v2 && (used as usize) != expect_used)
    {
        return ERR_ROOM.as_ptr();
    }
    if v2 {
        // SAFETY: validates v2 coverage trailer.
        let cwhy = unsafe { sift_cddir_cov_page_check(page) };
        if !cwhy.is_null() {
            return cwhy;
        }
    }
    if (h.total_delta_pages == h.nentries) != (h.next_dir_blk == INVALID_BLOCK_NUMBER) {
        return ERR_DEPTH.as_ptr();
    }
    let prefix = cddir_prefix(h);
    // SAFETY: `nentries` validated to fit in page.
    let ents = unsafe {
        core::slice::from_raw_parts(
            dp.add(size_of::<CSiftColDeltaDirHdr>())
                .cast::<CSiftColDeltaDirEntry>(),
            h.nentries as usize,
        )
    };
    for e in ents {
        if (cd_chain_mask(e.attnum_bloom) & !prefix) != 0 {
            return ERR_MASK.as_ptr();
        }
        if e.blkno == INVALID_BLOCK_NUMBER
            || (e.flags & !SIFT_CDD_FLAGS_KNOWN) != 0
            || e.granule_lo > e.granule_hi
        {
            return ERR_ENT.as_ptr();
        }
    }
    ptr::null()
}

/// Returns the validated data pointer of a col_delta directory page.
///
/// # Safety
/// `page` must be a valid col_delta directory page.
pub(super) unsafe fn cdd_page_data_ptr(page: *const c_char) -> *const u8 {
    let mut dummy_b = false;
    let mut dummy_u8 = 0u8;
    let mut dummy_u32 = 0u32;
    let mut dp: *const u8 = ptr::null();
    // SAFETY: retrieves data pointer of validated page.
    unsafe {
        sift_r3_cdd_page_layout_info(
            page,
            &mut dummy_b,
            &mut dummy_u8,
            &mut dummy_u8,
            &mut dummy_u32,
            &mut dummy_b,
            &mut dp,
        );
    }
    dp
}

/// Pure-Rust `sift_cddir_page_span`.
///
/// # Safety
/// `page`, `lo`, and `hi` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_page_span(
    page: *const c_char,
    npages: c_int,
    newest: bool,
    lo: *mut c_int,
    hi: *mut c_int,
) -> *const c_char {
    // SAFETY: checks page validity first.
    let why = unsafe { sift_cddir_page_check(page) };
    if !why.is_null() {
        return why;
    }
    // SAFETY: retrieves data pointer of validated page.
    let dp = unsafe { cdd_page_data_ptr(page) };
    // SAFETY: `page` passed `sift_cddir_page_check`.
    let h = unsafe { &*dp.cast::<CSiftColDeltaDirHdr>() };
    let l = (h.total_delta_pages as c_int) - (h.nentries as c_int);
    let r = if newest {
        npages
    } else {
        h.total_delta_pages as c_int
    };
    // SAFETY: caller provides writable `lo` and `hi`.
    unsafe {
        *lo = l;
        *hi = r;
    }
    let bad_total = if newest {
        (h.total_delta_pages as c_int) < npages
    } else {
        (h.total_delta_pages as c_int) != r
    };
    if bad_total || l >= r || l < 0 {
        return ERR_SPAN.as_ptr();
    }
    ptr::null()
}

/// Reads selected pages from `ent[0..n)` into `out`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_cddir_read_selected(
    ent: *const CSiftColDeltaDirEntry,
    n: c_int,
    wanted: *const u8,
    keep: c_int,
    reader: *const CSiftColDeltaPageReader,
    out: *mut CSiftColDeltaChain,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let count = keep.max(1) as usize;
        let arena = pg_alloc_in(ptr::null_mut(), count * BLCKSZ, false)?.cast::<c_char>();
        let blks = pg_alloc_in(ptr::null_mut(), count * size_of::<u32>(), false)?.cast::<u32>();
        // SAFETY: `out` and `reader` are valid.
        let (chain, rdr) = unsafe { (&mut *out, &*reader) };
        chain.arena = arena.cast();
        chain.blks = blks;
        chain.nchain = n;
        let mut why: *const c_char = ptr::null();

        for i in 0..n {
            // SAFETY: `wanted` has `n` entries.
            if unsafe { *wanted.add(i as usize) } == 0 {
                continue;
            }
            crate::guard::host_try(|eb| {
                // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
                unsafe { sift_host_check_interrupts(eb) }
            })?;
            // SAFETY: `chain.npages < count`.
            let dst = unsafe { chain.arena.add((chain.npages as usize) * BLCKSZ) };
            // SAFETY: `ent` has `n` entries.
            let e_cur = unsafe { &*ent.add(i as usize) };
            crate::guard::host_try(|eb| {
                // SAFETY: reads data page inside `SIFT_HOST_TRY`.
                unsafe {
                    sift_r3_cdd_read_page_try(
                        rdr.read,
                        rdr.ctx,
                        e_cur.blkno,
                        dst.cast(),
                        &mut why,
                        eb,
                    )
                }
            })?;
            if why.is_null() {
                // SAFETY: checks delta page.
                why = unsafe { sift_col_delta_page_check(dst.cast()) };
            }
            if why.is_null() {
                let prev = if i == 0 {
                    INVALID_BLOCK_NUMBER
                } else {
                    // SAFETY: `i > 0`.
                    unsafe { (*ent.add((i - 1) as usize)).blkno }
                };
                // SAFETY: checks chain link.
                why = unsafe { sift_col_delta_check_link(dst.cast(), i + 1, prev) };
            }
            // SAFETY: `chain.npages < count`.
            unsafe { *chain.blks.add(chain.npages as usize) = e_cur.blkno };
            chain.npages += 1;
            if !why.is_null() {
                break;
            }
        }
        // SAFETY: caller provides writable `why_out`.
        unsafe { *why_out = why };
        Ok(())
    })
}

/// Entrypoint for `sift_cddir_read_entries`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_cddir_read_entries(
    ent: *const CSiftColDeltaDirEntry,
    n: c_int,
    reader: *const CSiftColDeltaPageReader,
    prune: *const CSiftColDeltaPrune,
    out: *mut CSiftColDeltaChain,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let count = n.max(0) as usize;
    let mut wanted = vec![0u8; count.max(1)];
    let mut keep = 0;
    for (i, w) in wanted.iter_mut().enumerate().take(count) {
        // SAFETY: `ent` has `count` elements.
        let ok = unsafe { sift_cddir_entry_wanted(ent.add(i), prune) };
        if ok {
            *w = 1;
            keep += 1;
        }
    }
    // SAFETY: forwards to `sift_rs_cddir_read_selected`.
    unsafe { sift_rs_cddir_read_selected(ent, n, wanted.as_ptr(), keep, reader, out, why_out, err) }
}

/// Entrypoint for `sift_cddir_read_entries_cov`.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_cddir_read_entries_cov(
    ent: *const CSiftColDeltaDirEntry,
    n: c_int,
    cov: *const CSiftCdCoverage,
    ncov: u32,
    reader: *const CSiftColDeltaPageReader,
    prune: *const CSiftColDeltaPrune,
    out: *mut CSiftColDeltaChain,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks `prune == NULL || prune->part_gen == 0`.
    if prune.is_null() || unsafe { (*prune).part_gen } == 0 {
        // SAFETY: forwards to `sift_rs_cddir_read_entries`.
        return unsafe { sift_rs_cddir_read_entries(ent, n, reader, prune, out, why_out, err) };
    }
    let count = n.max(0) as usize;
    let mut wanted = vec![0u8; count.max(1)];
    // SAFETY: `prune` is non-null.
    let pr = unsafe { &*prune };
    // SAFETY: marks wanted pages from sparse coverage.
    unsafe {
        let _ = sift_cddir_cov_mark_pages(
            cov,
            ncov,
            pr.part_gen,
            pr.by_granule,
            pr.granule_lo,
            pr.granule_hi,
            wanted.as_mut_ptr(),
            n,
        );
    }
    let mut keep = 0;
    for (i, w) in wanted.iter_mut().enumerate().take(count) {
        // SAFETY: `ent` has `count` elements.
        if *w != 0 && unsafe { sift_cddir_entry_wanted(ent.add(i), prune) } {
            keep += 1;
        } else {
            *w = 0;
        }
    }
    if keep == 0 {
        // SAFETY: updates testing counter and returns empty chain.
        unsafe {
            sift_r3_cdd_inc_v2_neg_hits();
            let c = &mut *out;
            c.arena = ptr::null_mut();
            c.blks = ptr::null_mut();
            c.npages = 0;
            c.nchain = n;
            *why_out = ptr::null();
        }
        return SiftStatus::Ok;
    }
    // SAFETY: reads selected pages.
    unsafe { sift_rs_cddir_read_selected(ent, n, wanted.as_ptr(), keep, reader, out, why_out, err) }
}

/// Entrypoint for `sift_col_delta_chain_extents`.
///
/// # Safety
/// `c`, `n_out`, `ext_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_col_delta_chain_extents(
    c_ptr: *const CSiftColDeltaChain,
    n_out: *mut c_int,
    ext_out: *mut *mut CSiftExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `c_ptr` is valid.
        let c = unsafe { &*c_ptr };
        let total = (c.npages + c.ndir).max(0) as usize;
        let x = pg_alloc_in(
            ptr::null_mut(),
            total.max(1) * size_of::<CSiftExtent>(),
            false,
        )?
        .cast::<CSiftExtent>();
        for i in 0..(c.npages.max(0) as usize) {
            // SAFETY: `c.blks` has `npages` entries.
            let blk = unsafe { *c.blks.add(i) };
            // SAFETY: `i < total`.
            unsafe {
                *x.add(i) = CSiftExtent {
                    start: blk,
                    nblocks: 1,
                }
            };
        }
        let base = c.npages.max(0) as usize;
        for i in 0..(c.ndir.max(0) as usize) {
            // SAFETY: `c.dir_blks` has `ndir` entries.
            let blk = unsafe { *c.dir_blks.add(i) };
            // SAFETY: `base + i < total`.
            unsafe {
                *x.add(base + i) = CSiftExtent {
                    start: blk,
                    nblocks: 1,
                }
            };
        }
        // SAFETY: caller provides writable `n_out` and `ext_out`.
        unsafe {
            *n_out = total as c_int;
            *ext_out = x;
        }
        Ok(())
    })
}
