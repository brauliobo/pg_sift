use crate::cd::compact::CSiftColDeltaBatch;
use crate::cd::dir_cov_pg::{
    BLCKSZ, CSiftCdCovHdr, CSiftCdCoverage, CSiftColDeltaDirEntry, CSiftColDeltaDirHdr, CSiftColDeltaPageReader,
    ERR_LONG, ERR_SHORT, ERR_SPAN, SIFT_CDCOV_PAGE_CAP, SIFT_CDDIR_MAX_ENTRIES, sift_cddir_cov_extract_page,
    sift_cddir_cov_extract_records, sift_cddir_cov_page_items, sift_cddir_cov_sort_merge, sift_cddir_entry_of_page,
    sift_cddir_page_is_v2, sift_cddir_page_span, sift_col_delta_check_link, sift_col_delta_page_check,
    sift_r3_cdd_extract_blk_try, sift_r3_cdd_read_page_try, sift_rs_decode_cd_page_prev_xids,
};
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::{INVALID_BLOCK_NUMBER, SIFT_CDLA_INDEXED_DIR, SIFT_CDPG_LEAVES, pg_alloc_in};
use crate::leaf::cd_disk::{DiskChainRs, append_in_place_rs, cdio_dir_newest_data_try};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::xid::fxid_older;
use sift_pg_base::abi::consts_shared::{
    SIFT_CDLA_DIRTY_SCOPE, SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_CDLA_TID_ONLY, SIFT_CDPG_DIRTY_SCOPE,
    SIFT_CDPG_DIRTY_TIME0, SIFT_CDPG_DIRTY_TIME1,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
#[inline]
const fn anchor_flags_of(page_flags: u16) -> u16 {
    (if (page_flags & SIFT_CDPG_DIRTY_TIME0) != 0 { SIFT_CDLA_DIRTY_TIME0 } else { 0 })
        | (if (page_flags & SIFT_CDPG_DIRTY_TIME1) != 0 { SIFT_CDLA_DIRTY_TIME1 } else { 0 })
        | (if (page_flags & SIFT_CDPG_DIRTY_SCOPE) != 0 { SIFT_CDLA_DIRTY_SCOPE } else { 0 })
}
pub unsafe fn sift_rs_col_delta_disk_append_in_place(
    d: &mut DiskChainRs,
    a: &CSiftColDeltaAnchor,
    b: &mut CSiftColDeltaBatch,
    next: u64,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let indexed = (a.flags & SIFT_CDLA_INDEXED_DIR) != 0;
        let mut flags = a.flags | anchor_flags_of(b.page_flags);
        if (b.page_flags & SIFT_CDPG_LEAVES) != 0 {
            flags &= !SIFT_CDLA_TID_ONLY;
        }
        if a.delta_head_blkno == INVALID_BLOCK_NUMBER || flags != a.flags {
            return Ok(false);
        }
        let data_head = if indexed { cdio_dir_newest_data_try(d, a.delta_head_blkno)? } else { a.delta_head_blkno };
        let dir_head = if indexed { a.delta_head_blkno } else { INVALID_BLOCK_NUMBER };
        append_in_place_rs(d, data_head, dir_head, b, next, true)
    }
}
pub fn sift_rs_cddir_parts_summary(parts: &[CSiftColDeltaBatch]) -> (u64, u64, u16) {
    let (mut lo, mut hi, mut tbits) = (0u64, 0u64, 0u16);
    for p in parts {
        lo = fxid_older(lo, p.min_xid);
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
    (lo, hi, tbits)
}
pub unsafe fn sift_rs_cddir_cov_batches_extract(
    rel: &HostRel,
    blks: &[u32],
    parts: &[CSiftColDeltaBatch],
    first_ord: u32,
) -> Result<Vec<CSiftCdCoverage>, sift_host::SiftError> {
    unsafe {
        let n = parts.len();
        let mut all: Vec<CSiftCdCoverage> = Vec::with_capacity((n * 4).max(16));
        let mut tmp = [crate::cd::dir_cov_pg::CSiftCdCoverage::default(); SIFT_CDCOV_PAGE_CAP];
        for (i, part) in parts.iter().enumerate() {
            let ord = (first_ord + i as u32) as u16;

            let k = if !part.bytes.is_null() {
                sift_cddir_cov_extract_records(
                    opt_slice(part.bytes, part.nbytes as usize),
                    ord,
                    opt_slice_mut(tmp.as_mut_ptr(), (SIFT_CDCOV_PAGE_CAP as u32) as usize),
                )
            } else {
                sift_r3_cdd_extract_blk_try(rel, blks[i], ord, &mut tmp)?
            };
            all.extend_from_slice(&tmp[..(k as usize).min(SIFT_CDCOV_PAGE_CAP)]);
        }
        merge_coverage(&mut all);
        Ok(all)
    }
}
fn merge_coverage(all: &mut Vec<CSiftCdCoverage>) {
    let n = sift_cddir_cov_sort_merge(all) as usize;
    all.truncate(n);
}
unsafe fn read_cdd_page_checked(
    read_fn: unsafe extern "C" fn(*mut c_void, u32, *mut c_char) -> *const c_char,
    ctx: *mut c_void,
    blk: u32,
    page: &mut [u8],
    why: &mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *why = sift_r3_cdd_read_page_try(read_fn, ctx, blk, page.as_mut_ptr().cast::<c_char>())?;
        Ok(())
    }
}
pub unsafe fn sift_rs_cddir_cov_chunk_take(
    rel: &HostRel,
    blks: &[u32],
    parts: &[CSiftColDeltaBatch],
    first_ord: u32,
) -> Result<usize, sift_host::SiftError> {
    let mut take = parts.len().min(SIFT_CDDIR_MAX_ENTRIES as usize);
    while take > 1 {
        let cov = unsafe { sift_rs_cddir_cov_batches_extract(rel, &blks[..take], &parts[..take], first_ord)? };
        let need = size_of::<CSiftColDeltaDirHdr>()
            + take * size_of::<CSiftColDeltaDirEntry>()
            + size_of::<CSiftCdCovHdr>()
            + core::mem::size_of_val(&cov[..]);
        if need <= sift_f2_wire::page::SIFT_PAGE_PAYLOAD {
            break;
        }
        take /= 2;
    }
    Ok(take)
}
#[derive(Debug)]
pub struct Promotion {
    pub entries: Vec<CSiftColDeltaDirEntry>,
    pub coverage: Vec<CSiftCdCoverage>,
    pub lo: u64,
    pub hi: u64,
}
pub unsafe fn promote_entries(
    head: u32,
    n: c_int,
    rdr: &CSiftColDeltaPageReader,
    rel: &HostRel,
    pid: u32,
) -> Result<Promotion, sift_host::SiftError> {
    unsafe {
        let (mut lo, mut hi) = (0, 0);
        let mut entries = vec![CSiftColDeltaDirEntry::default(); n.max(0) as usize];
        let mut page = Box::new([0u8; BLCKSZ]);
        let mut all: Vec<CSiftCdCoverage> = Vec::with_capacity((n.max(0) as usize * 8).max(16));
        let mut tmp = [crate::cd::dir_cov_pg::CSiftCdCoverage::default(); SIFT_CDCOV_PAGE_CAP];

        let (mut blk, mut why) = (head, ptr::null());
        for i in (0..n).rev() {
            read_cdd_page_checked(rdr.read, rdr.ctx, blk, &mut page[..], &mut why)?;
            let p_ptr = page.as_ptr().cast::<c_char>();
            if why.is_null() {
                why = sift_col_delta_page_check(p_ptr.cast());
            }
            let x = sift_rs_decode_cd_page_prev_xids(&page[..])
                .ok_or_else(|| sift_host::SiftError::corrupt_data("short column delta page"))?;
            let (prev_blk, p_min, p_max) = (x.prev_blk, x.min_xid, x.max_xid);
            if why.is_null() {
                let expect_prev = if i == 0 { INVALID_BLOCK_NUMBER } else { prev_blk };
                why = sift_col_delta_check_link(p_ptr.cast(), i + 1, expect_prev);
            }
            if !why.is_null() {
                break;
            }
            let k = sift_cddir_cov_extract_page(&page[..], i as u16, &mut tmp);
            entries[i as usize] = sift_cddir_entry_of_page(blk, &page);
            lo = fxid_older(lo, p_min);
            hi = hi.max(p_max);
            all.extend_from_slice(&tmp[..k.min(SIFT_CDCOV_PAGE_CAP)]);
            blk = prev_blk;
        }
        if !why.is_null() {
            let reason = core::ffi::CStr::from_ptr(why).to_string_lossy();
            return Err(crate::leaf::cd_disk::cd_corrupt_err(rel, &format!("{reason} (partition {pid}).")));
        }
        merge_coverage(&mut all);
        Ok(Promotion { entries, coverage: all, lo, hi })
    }
}
#[derive(Copy, Clone, Debug)]
pub struct DirChainRead {
    pub dir_blks: *mut u32,
    pub ndir: c_int,
    pub entries: *mut CSiftColDeltaDirEntry,
    pub cov: *mut CSiftCdCoverage,
    pub ncov: u32,
    pub cov_complete: bool,
    pub why: *const c_char,
}
impl Default for DirChainRead {
    fn default() -> Self {
        Self {
            dir_blks: ptr::null_mut(),
            ndir: 0,
            entries: ptr::null_mut(),
            cov: ptr::null_mut(),
            ncov: 0,
            cov_complete: false,
            why: ptr::null(),
        }
    }
}
pub unsafe fn sift_rs_cddir_read_dir_chain(
    anchor: &CSiftColDeltaAnchor,
    reader: &CSiftColDeltaPageReader,
    want_cov: bool,
) -> Result<DirChainRead, sift_host::SiftError> {
    unsafe {
        let npages = c_int::from(anchor.npages);
        let ent_ptr =
            pg_alloc_in(ptr::null_mut(), (npages.max(1) as usize) * size_of::<CSiftColDeltaDirEntry>(), false)?
                .cast::<CSiftColDeltaDirEntry>();
        let mut page = vec![0u8; BLCKSZ];
        let mut dir_blks: Vec<u32> = Vec::new();
        let mut cov_vec: Vec<CSiftCdCoverage> = Vec::new();
        let mut complete = want_cov;
        let mut why: *const c_char = ptr::null();
        let mut filled = npages;
        let mut blk = anchor.delta_head_blkno;
        while filled > 0 && why.is_null() {
            sift_pg_base::pg::check_interrupts()?;
            if blk == INVALID_BLOCK_NUMBER {
                why = ERR_SHORT.as_ptr();
                break;
            }
            read_cdd_page_checked(reader.read_dir, reader.ctx, blk, &mut page, &mut why)?;
            let p_ptr = page.as_ptr().cast::<c_char>();
            let mut lo = 0;
            let mut hi = 0;
            if why.is_null() {
                why = sift_cddir_page_span(p_ptr, npages, dir_blks.is_empty(), &mut lo, &mut hi);
            }
            if why.is_null() && hi != filled {
                why = ERR_SPAN.as_ptr();
            }
            if !why.is_null() {
                break;
            }
            dir_blks.push(blk);
            let dp = p_ptr.cast::<u8>().add(sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET);
            let src_e = dp.add(size_of::<CSiftColDeltaDirHdr>()).cast::<CSiftColDeltaDirEntry>();
            sift_pg_base::guard::copy_opt(src_e, ent_ptr.add(lo as usize), (hi - lo).max(0) as usize);
            if complete && sift_cddir_page_is_v2(&page) {
                cov_vec.extend(
                    sift_cddir_cov_page_items(&page)
                        .ok_or_else(|| sift_host::SiftError::corrupt_data("short column delta coverage"))?
                        .filter(|c| u32::from(c.page_ordinal) < u32::from(anchor.npages)),
                );
            } else if want_cov {
                complete = false;
            }
            filled = lo;
            blk = (*dp.cast::<CSiftColDeltaDirHdr>()).next_dir_blk;
        }
        if why.is_null() && blk != INVALID_BLOCK_NUMBER {
            why = ERR_LONG.as_ptr();
        }
        if !why.is_null() {
            crate::c::sift_host_free(ent_ptr);
            return Ok(DirChainRead { why, ..DirChainRead::default() });
        }
        let blks_pg = if dir_blks.is_empty() {
            ptr::null_mut()
        } else {
            let p = pg_alloc_in(ptr::null_mut(), dir_blks.len() * size_of::<u32>(), false)?.cast::<u32>();
            sift_pg_base::guard::write_slice(p, dir_blks.as_ref());
            p
        };
        let (cov, ncov, cov_complete) = if want_cov && complete {
            let nmerged = if cov_vec.is_empty() { 0 } else { sift_cddir_cov_sort_merge(&mut cov_vec) };
            let cp = if nmerged > 0 {
                let p = pg_alloc_in(ptr::null_mut(), (nmerged as usize) * size_of::<CSiftCdCoverage>(), false)?
                    .cast::<CSiftCdCoverage>();
                sift_pg_base::guard::copy_opt(cov_vec.as_ptr(), p, nmerged as usize);
                p
            } else {
                ptr::null_mut()
            };
            (cp, nmerged, true)
        } else {
            (ptr::null_mut(), 0, false)
        };
        Ok(DirChainRead {
            dir_blks: blks_pg,
            ndir: dir_blks.len() as i32,
            entries: ent_ptr,
            cov,
            ncov,
            cov_complete,
            why: ptr::null(),
        })
    }
}
