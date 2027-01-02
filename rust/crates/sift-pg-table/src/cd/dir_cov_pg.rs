use crate::cd::compact::{CSiftColDeltaBatch, CSiftColDeltaChain};
use crate::cd::dir_cov::sift_cddir_cov_page_check;
pub use crate::cd::dir_cov::{
    sift_cddir_cov_extract_page, sift_cddir_cov_extract_records, sift_cddir_cov_page_items, sift_cddir_cov_sort_merge,
    sift_cddir_page_is_v2,
};
pub use crate::cd::exec::sift_rs_decode_cd_page_prev_xids;
pub use crate::col_delta_abi::CSiftCdCoverage;
use crate::common::SIFT_PT_COL_DELTA_DIR;
use crate::common::{
    INVALID_BLOCK_NUMBER, SIFT_CDDIR_CHAIN_MASK, SIFT_CDDIR_MAGIC, SIFT_CDDIR_VER, SIFT_CDPG_LEAVES, pg_alloc_in,
};
pub use crate::host::{sift_col_delta_check_link, sift_col_delta_page_check};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub use sift_abi::pg::BLCKSZ;
use sift_abi::xid::fxid_older;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::page::{
    SIFT_PAGE_DATA_OFFSET, SiftPageOpaque, page_init, page_layout_ok, page_seal, page_set_used, page_sum_ok, page_used,
};
use sift_pg_base::guard::opt_slice;
const SIFT_CDDIR_VER_V2: u16 = 2;
const SIFT_CDDIR_HAS_COV: u16 = 1 << 1;
pub const SIFT_CDDIR_MAX_ENTRIES: u32 = 250;
const SIFT_CDD_FLAG_TID_ONLY: u16 = 1 << 0;
const SIFT_CDD_FLAGS_KNOWN: u16 = 0x0007;
pub const SIFT_CDCOV_PAGE_CAP: usize = 256;
pub use sift_table_f2::cd_dir_cov_pg_wire_types::{CSiftCdCovHdr, CSiftColDeltaDirHdr};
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
sift_pg_base::from_zeros!(CSiftColDeltaDirEntry);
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
sift_pg_base::from_zeros!(CSiftColDeltaPrune);
/// C-ABI mirror of `SiftColDeltaPageReader`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaPageReader {
    pub read: unsafe extern "C" fn(*mut c_void, u32, *mut c_char) -> *const c_char,
    pub read_dir: unsafe extern "C" fn(*mut c_void, u32, *mut c_char) -> *const c_char,
    pub ctx: *mut c_void,
}
pub use crate::leaf::cd_disk::{
    cdd_extract_blk_try as sift_r3_cdd_extract_blk_try, cdd_inc_v2_neg_hits as sift_r3_cdd_inc_v2_neg_hits,
};
pub use sift_abi::ffi::CSiftExtent;
use sift_pg_base::pg::externs::sift_pg_raise_status;
#[inline]
const fn cd_chain_mask(bloom: u64) -> u32 {
    (bloom | (bloom >> 32)) as u32
}
#[inline]
const fn cddir_prefix(h: &CSiftColDeltaDirHdr) -> u32 {
    if (h.flags & SIFT_CDDIR_CHAIN_MASK) != 0 { h.chain_mask } else { u32::MAX }
}
#[inline]
fn entry_of_batch(blk: u32, b: &CSiftColDeltaBatch) -> CSiftColDeltaDirEntry {
    CSiftColDeltaDirEntry {
        blkno: blk,
        nrecs: b.nentries,
        flags: b.dir_flags | if (b.page_flags & SIFT_CDPG_LEAVES) == 0 { SIFT_CDD_FLAG_TID_ONLY } else { 0 },
        part_gen: b.part_gen,
        granule_lo: b.granule_lo,
        granule_hi: b.granule_hi,
        attnum_bloom: b.attnum_bloom,
    }
}
pub fn sift_cddir_entry_wanted(ent: &CSiftColDeltaDirEntry, prune: Option<&CSiftColDeltaPrune>) -> bool {
    let Some(pr) = prune else {
        return true;
    };
    if pr.part_gen != 0 && ent.part_gen != 0 && ent.part_gen != pr.part_gen {
        return false;
    }
    if pr.by_granule && (ent.granule_hi < pr.granule_lo || ent.granule_lo > pr.granule_hi) {
        return false;
    }
    pr.attnum_bloom == 0 || (ent.attnum_bloom & pr.attnum_bloom) != 0
}
pub fn sift_cddir_entry_of_page(blk: u32, page: &[u8; BLCKSZ]) -> CSiftColDeltaDirEntry {
    let mut seen = crate::cd::compact::CSiftColDeltaBatch::default();
    unsafe {
        sift_pg_base::pg::frame::global::call(|eb| {
            crate::host::sift_rs_col_delta_page_summary(page.as_ptr().cast(), &mut seen, eb)
        });
    }
    entry_of_batch(blk, &seen)
}
fn seal_used(page: &mut [u8; BLCKSZ], used: usize) {
    page_set_used(page, used);
    page_seal(page);
}
pub extern "C" fn sift_cddir_page_init(
    page: Option<&mut [u8; BLCKSZ]>,
    page_gen: u64,
    part_id: u32,
    next_dir_blk: u32,
    pages_before: u32,
) {
    let Some(page) = page else { return };
    page_init(page, SIFT_PT_COL_DELTA_DIR, page_gen, part_id);
    unsafe {
        *page[SIFT_PAGE_DATA_OFFSET..].as_mut_ptr().cast::<CSiftColDeltaDirHdr>() = CSiftColDeltaDirHdr {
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
    }
    seal_used(page, size_of::<CSiftColDeltaDirHdr>());
}
#[inline]
fn widen_xids(h: &mut CSiftColDeltaDirHdr, lo: u64, hi: u64) {
    if lo == 0 {
        return;
    }
    h.min_xid = fxid_older(h.min_xid, lo);
    if hi > h.max_xid {
        h.max_xid = hi;
    }
}
#[inline]
fn upgrade_dir_mask(h: &mut CSiftColDeltaDirHdr, entries: &[CSiftColDeltaDirEntry]) {
    if h.flags & SIFT_CDDIR_CHAIN_MASK == 0 {
        h.chain_mask = if h.next_dir_blk == INVALID_BLOCK_NUMBER {
            entries.iter().fold(0, |mask, e| mask | cd_chain_mask(e.attnum_bloom))
        } else {
            u32::MAX
        };
        h.flags |= SIFT_CDDIR_CHAIN_MASK;
    }
}
pub unsafe extern "C" fn sift_cddir_page_append_batch(
    page: *mut c_char,
    ents: *const CSiftColDeltaDirEntry,
    n: c_int,
    expect_prev_total: u32,
    min_xid: u64,
    max_xid: u64,
) {
    unsafe {
        let bytes = &mut *page.cast::<[u8; BLCKSZ]>();
        let (hdr_b, ent_b) = bytes[SIFT_PAGE_DATA_OFFSET..].split_at_mut(size_of::<CSiftColDeltaDirHdr>());
        let h = &mut *hdr_b.as_mut_ptr().cast::<CSiftColDeltaDirHdr>();
        if h.total_delta_pages != expect_prev_total
            || n <= 0
            || h.nentries.saturating_add(n as u32) > SIFT_CDDIR_MAX_ENTRIES
        {
            let mut eb = SiftErrBuf::default();
            eb.set_msg(b"CDDIR append batch exceeds page bounds");
            eb.status = SiftStatus::ErrInvariant as u32;
            sift_pg_raise_status(ptr::null_mut(), SiftStatus::ErrInvariant, &eb);
        }
        let existing = opt_slice(ent_b.as_ptr().cast(), h.nentries as usize);
        upgrade_dir_mask(h, existing);
        let slice = sift_pg_base::guard::opt_slice(ents, n.max(0) as usize);
        for e in slice {
            h.chain_mask |= cd_chain_mask(e.attnum_bloom);
        }
        let dst = ent_b[(h.nentries as usize) * size_of::<CSiftColDeltaDirEntry>()..]
            .as_mut_ptr()
            .cast::<CSiftColDeltaDirEntry>();
        sift_pg_base::guard::copy_opt(ents, dst, slice.len());
        h.nentries += slice.len() as u32;
        h.total_delta_pages += slice.len() as u32;
        widen_xids(h, min_xid, max_xid);
        let used = size_of::<CSiftColDeltaDirHdr>() + (h.nentries as usize) * size_of::<CSiftColDeltaDirEntry>();
        seal_used(bytes, used);
    }
}
pub extern "C" fn sift_cddir_page_widen_last(page: Option<&mut [u8; BLCKSZ]>, b: Option<&CSiftColDeltaBatch>) {
    let (Some(page), Some(b)) = (page, b) else { return };
    crate::leaf::cd_fold::cd_phase_visit(29);
    unsafe {
        let (hdr_b, ent_b) = page[SIFT_PAGE_DATA_OFFSET..].split_at_mut(size_of::<CSiftColDeltaDirHdr>());
        let h = &mut *hdr_b.as_mut_ptr().cast::<CSiftColDeltaDirHdr>();
        let existing = opt_slice(ent_b.as_ptr().cast(), h.nentries as usize);
        upgrade_dir_mask(h, existing);
        h.chain_mask |= cd_chain_mask(b.attnum_bloom);
        let last = &mut *ent_b[((h.nentries - 1) as usize) * size_of::<CSiftColDeltaDirEntry>()..]
            .as_mut_ptr()
            .cast::<CSiftColDeltaDirEntry>();
        if last.part_gen != b.part_gen {
            last.part_gen = 0;
        }
        last.granule_lo = last.granule_lo.min(b.granule_lo);
        last.granule_hi = last.granule_hi.max(b.granule_hi);
        last.attnum_bloom |= b.attnum_bloom;
        last.nrecs = last.nrecs.wrapping_add(b.nentries);
        let clear_tid_only = if (b.page_flags & SIFT_CDPG_LEAVES) != 0 { SIFT_CDD_FLAG_TID_ONLY } else { 0 };
        last.flags = (last.flags | b.dir_flags) & !clear_tid_only;
        if b.nentries > 0 {
            widen_xids(h, b.min_xid, b.max_xid);
        }
        if sift_cddir_page_is_v2(page) {
            crate::cd::api::sift_cddir_cov_page_widen_last(page, opt_slice(b.bytes, b.nbytes as usize));
        } else {
            page_seal(page);
        }
    }
}
const ERR_LAYOUT: &CStr = c"a page of the directory is not laid out as a page of the index";
const ERR_TYPE: &CStr = c"a page of the directory is not a column delta directory page";
const ERR_CSUM: &CStr = c"a page of the directory does not match its checksum";
const ERR_HDR: &CStr = c"a page of the directory has a header this format does not have";
const ERR_ROOM: &CStr = c"a page of the directory holds a count of entries it does not have room for";
const ERR_DEPTH: &CStr = c"a page of the directory is not as deep as its links say";
const ERR_MASK: &CStr = c"the column delta directory mask misses an entry";
const ERR_ENT: &CStr = c"an entry of the directory is not one of this format";
pub const ERR_SPAN: &CStr = c"a page of the directory does not hold the pages its anchor counts";
pub const ERR_SHORT: &CStr = c"the directory of a chain is shorter than its anchor says";
pub const ERR_LONG: &CStr = c"the directory of a chain is longer than its anchor says";
pub unsafe extern "C" fn sift_cddir_page_check(page: *const c_char) -> *const c_char {
    unsafe {
        let bytes = &*page.cast::<[u8; BLCKSZ]>();
        if !page_layout_ok(bytes) {
            return ERR_LAYOUT.as_ptr();
        }
        let id = SiftPageOpaque::decode(bytes);
        if id.page_type != SIFT_PT_COL_DELTA_DIR || id.flags != 0 {
            return ERR_TYPE.as_ptr();
        }
        let used = page_used(bytes);
        if used < size_of::<CSiftColDeltaDirHdr>() || !page_sum_ok(bytes) {
            return ERR_CSUM.as_ptr();
        }
        let dp = &bytes[SIFT_PAGE_DATA_OFFSET..];
        let h = &*dp.as_ptr().cast::<CSiftColDeltaDirHdr>();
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
        let expect_used = size_of::<CSiftColDeltaDirHdr>() + (h.nentries as usize) * size_of::<CSiftColDeltaDirEntry>();
        if h.nentries < 1
            || h.nentries > SIFT_CDDIR_MAX_ENTRIES
            || h.nentries > h.total_delta_pages
            || (!v2 && used != expect_used)
        {
            return ERR_ROOM.as_ptr();
        }
        if v2 {
            if let Err(why) = sift_cddir_cov_page_check(opt_slice(page.cast(), BLCKSZ)) {
                return why.as_ptr();
            }
        }
        if (h.total_delta_pages == h.nentries) != (h.next_dir_blk == INVALID_BLOCK_NUMBER) {
            return ERR_DEPTH.as_ptr();
        }
        let prefix = cddir_prefix(h);
        let ents: &[CSiftColDeltaDirEntry] =
            opt_slice(dp[size_of::<CSiftColDeltaDirHdr>()..].as_ptr().cast(), h.nentries as usize);
        for e in ents {
            if (cd_chain_mask(e.attnum_bloom) & !prefix) != 0 {
                return ERR_MASK.as_ptr();
            }
            if e.blkno == INVALID_BLOCK_NUMBER || (e.flags & !SIFT_CDD_FLAGS_KNOWN) != 0 || e.granule_lo > e.granule_hi
            {
                return ERR_ENT.as_ptr();
            }
        }
        ptr::null()
    }
}
pub extern "C" fn sift_cddir_page_span(
    page: Option<&[u8; BLCKSZ]>,
    npages: c_int,
    newest: bool,
    lo: Option<&mut c_int>,
    hi: Option<&mut c_int>,
) -> *const c_char {
    let (Some(page), Some(lo), Some(hi)) = (page, lo, hi) else { return ERR_LAYOUT.as_ptr() };
    unsafe {
        let why = sift_cddir_page_check(page.as_ptr().cast());
        if !why.is_null() {
            return why;
        }
        let h = &*page[SIFT_PAGE_DATA_OFFSET..].as_ptr().cast::<CSiftColDeltaDirHdr>();
        let l = (h.total_delta_pages as i32) - (h.nentries as i32);
        let r = if newest { npages } else { h.total_delta_pages as i32 };
        *lo = l;
        *hi = r;
        let bad_total = if newest { (h.total_delta_pages as i32) < npages } else { (h.total_delta_pages as i32) != r };
        if bad_total || l >= r || l < 0 {
            return ERR_SPAN.as_ptr();
        }
        ptr::null()
    }
}
pub fn sift_rs_cddir_read_entries(
    entries: &[CSiftColDeltaDirEntry],
    coverage: Option<&[CSiftCdCoverage]>,
    rdr: &CSiftColDeltaPageReader,
    prune: Option<&CSiftColDeltaPrune>,
    chain: &mut CSiftColDeltaChain,
) -> Result<*const c_char, sift_host::SiftError> {
    let mut wanted = vec![1u8; entries.len()];
    let covered = if let (Some(cov), Some(pr)) = (coverage, prune.filter(|p| p.part_gen != 0)) {
        wanted.fill(0);
        sift_table_f2::col_delta::dir_cov::cov_mark_pages(
            cov,
            pr.part_gen,
            pr.by_granule,
            pr.granule_lo,
            pr.granule_hi,
            &mut wanted,
        );
        true
    } else {
        false
    };
    let mut keep = 0;
    for (e, w) in entries.iter().zip(&mut wanted) {
        if *w != 0 && sift_cddir_entry_wanted(e, prune) {
            keep += 1;
        } else {
            *w = 0;
        }
    }
    chain.nchain = entries.len() as c_int;
    chain.npages = 0;
    unsafe {
        if covered && keep == 0 {
            sift_r3_cdd_inc_v2_neg_hits();
            chain.arena = ptr::null_mut();
            chain.blks = ptr::null_mut();
            return Ok(ptr::null());
        }
        let count = keep.max(1) as usize;
        let arena = pg_alloc_in(ptr::null_mut(), count * BLCKSZ, false)?.cast::<c_char>();
        let blks = pg_alloc_in(ptr::null_mut(), count * size_of::<u32>(), false)?.cast::<u32>();

        chain.arena = arena.cast();
        chain.blks = blks;
        let arena_s = sift_pg_base::guard::opt_slice_mut(chain.arena, count * BLCKSZ);
        let blks_s = sift_pg_base::guard::opt_slice_mut(chain.blks, count);

        let mut why = ptr::null();
        for (i, e_cur) in entries.iter().enumerate() {
            if wanted[i] == 0 {
                continue;
            }
            sift_pg_base::pg::check_interrupts()?;
            let at = chain.npages as usize;
            let page = &mut arena_s[at * BLCKSZ..(at + 1) * BLCKSZ];
            why = rdr.read_page(false, e_cur.blkno, page)?.map_or(ptr::null(), core::ffi::CStr::as_ptr);
            if why.is_null() {
                why = sift_col_delta_page_check(page.as_ptr());
            }
            if why.is_null() {
                let prev = if i == 0 { INVALID_BLOCK_NUMBER } else { entries[i - 1].blkno };
                why = sift_col_delta_check_link(page.as_ptr(), i as i32 + 1, prev);
            }
            blks_s[at] = e_cur.blkno;
            chain.npages += 1;
            if !why.is_null() {
                break;
            }
        }
        Ok(why)
    }
}
pub fn sift_rs_col_delta_chain_extents<'a>(
    cx: sift_pg_base::pg::McxtRef<'a>,
    c: &CSiftColDeltaChain,
) -> Result<sift_pg_base::pg::PgSlice<'a, CSiftExtent>, sift_host::SiftError> {
    use sift_pg_base::pg::McxtOps;
    let (data, dirs) =
        unsafe { (opt_slice(c.blks, c.npages.max(0) as usize), opt_slice(c.dir_blks, c.ndir.max(0) as usize)) };
    let mut out = cx.zeroed_slice(data.len() + dirs.len())?;
    for (slot, &start) in out.iter_mut().zip(data.iter().chain(dirs)) {
        *slot = CSiftExtent { start, nblocks: 1 };
    }
    Ok(out)
}
