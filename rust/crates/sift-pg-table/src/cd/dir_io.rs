use crate::cd::compact::CSiftColDeltaBatch;
use crate::cd::dir_cov_pg::{
    BLCKSZ, CSiftCdCovHdr, CSiftCdCoverage, CSiftColDeltaDirEntry, CSiftColDeltaDirHdr,
    CSiftColDeltaPageReader, ERR_LONG, ERR_SHORT, ERR_SPAN, SIFT_CDCOV_PAGE_CAP,
    SIFT_CDDIR_MAX_ENTRIES, sift_cddir_cov_extract_page, sift_cddir_cov_extract_records,
    sift_cddir_cov_page_hdr, sift_cddir_cov_page_items, sift_cddir_cov_sort_merge,
    sift_cddir_entry_of_page, sift_cddir_page_is_v2, sift_cddir_page_span,
    sift_col_delta_check_link, sift_col_delta_page_check, sift_r3_cdd_extract_blk_try,
    sift_r3_cdd_page_payload_cap, sift_r3_cdd_read_page_try, sift_rs_decode_cd_page_prev_xids,
};
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::{INVALID_BLOCK_NUMBER, SIFT_CDLA_INDEXED_DIR, SIFT_CDPG_LEAVES, pg_alloc_in};
use crate::leaf::cd_disk::{cdio_append_in_place_try, cdio_dir_newest_data_try};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_pg_base::abi::consts_shared::SIFT_CDLA_DIRTY_SCOPE;
use sift_pg_base::abi::consts_shared::SIFT_CDLA_DIRTY_TIME0;
use sift_pg_base::abi::consts_shared::SIFT_CDLA_DIRTY_TIME1;
use sift_pg_base::abi::consts_shared::SIFT_CDLA_TID_ONLY;
use sift_pg_base::abi::consts_shared::SIFT_CDPG_DIRTY_SCOPE;
use sift_pg_base::abi::consts_shared::SIFT_CDPG_DIRTY_TIME0;
use sift_pg_base::abi::consts_shared::SIFT_CDPG_DIRTY_TIME1;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::host_result;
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
pub unsafe fn sift_rs_col_delta_disk_append_in_place(
    d: *mut c_void,
    a_ptr: *const CSiftColDeltaAnchor,
    b_ptr: *mut CSiftColDeltaBatch,
    next: u64,
    out_ok: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (a, b) = (&*a_ptr, &*b_ptr);
        let indexed = (a.flags & SIFT_CDLA_INDEXED_DIR) != 0;
        let mut flags = a.flags | anchor_flags_of(b.page_flags);
        if (b.page_flags & SIFT_CDPG_LEAVES) != 0 {
            flags &= !SIFT_CDLA_TID_ONLY;
        }
        if a.delta_head_blkno == INVALID_BLOCK_NUMBER || flags != a.flags {
            *out_ok = false;
            return Ok(());
        }
        let data_head = if indexed {
            let mut blk = INVALID_BLOCK_NUMBER;
            cdio_dir_newest_data_try(d.cast(), a.delta_head_blkno, &mut blk)?;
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
        cdio_append_in_place_try(d.cast(), data_head, dir_head, b_ptr, next, true, &mut ok)?;
        *out_ok = ok;
        Ok(())
    }
}
pub unsafe fn sift_rs_cddir_parts_summary(
    parts: *const CSiftColDeltaBatch,
    n: c_int,
    lo_out: &mut u64,
    hi_out: &mut u64,
    tbits_out: &mut u16,
) {
    let (mut lo, mut hi, mut tbits) = (0u64, 0u64, 0u16);
    let _ = (
        core::mem::size_of::<CSiftColDeltaAnchor>(),
        ptr::null::<u8>(),
    );
    if !parts.is_null() && n > 0 {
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
    *lo_out = lo;
    *hi_out = hi;
    *tbits_out = tbits;
}
pub unsafe fn sift_rs_cddir_cov_batches_extract(
    rel: *mut HostRel,
    blks: *const u32,
    parts: *const CSiftColDeltaBatch,
    n: c_int,
    first_ord: u32,
    ncov_out: &mut u32,
    cov_out: &mut *mut CSiftCdCoverage,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut all: Vec<CSiftCdCoverage> = Vec::with_capacity((n.max(0) as usize * 4).max(16));
        let mut tmp = [crate::cd::dir_cov_pg::CSiftCdCoverage::default(); SIFT_CDCOV_PAGE_CAP];
        for i in 0..n.max(0) {
            let ord = (first_ord + i as u32) as u16;
            let part = &*parts.add(i as usize);
            let k = if !part.bytes.is_null() {
                sift_cddir_cov_extract_records(
                    opt_slice(part.bytes, part.nbytes as usize),
                    ord,
                    opt_slice_mut(tmp.as_mut_ptr(), (SIFT_CDCOV_PAGE_CAP as u32) as usize),
                )
            } else {
                let mut k_blk = 0u32;
                let blk = *blks.add(i as usize);
                sift_r3_cdd_extract_blk_try(
                    rel,
                    blk,
                    ord,
                    tmp.as_mut_ptr(),
                    SIFT_CDCOV_PAGE_CAP as u32,
                    &mut k_blk,
                )?;
                k_blk
            };
            all.extend_from_slice(&tmp[..(k as usize).min(SIFT_CDCOV_PAGE_CAP)]);
        }
        let (nmerged, out_ptr) = merge_cov_to_pg(&mut all)?;
        *ncov_out = nmerged;
        *cov_out = out_ptr;
        Ok(())
    }
}
fn merge_cov_to_pg(
    all: &mut [CSiftCdCoverage],
) -> Result<(u32, *mut CSiftCdCoverage), sift_host::SiftError> {
    unsafe {
        let nmerged = if all.is_empty() {
            0
        } else {
            sift_cddir_cov_sort_merge(all)
        };
        let out_ptr = pg_alloc_in(
            ptr::null_mut(),
            (nmerged as usize).max(1) * size_of::<CSiftCdCoverage>(),
            false,
        )?
        .cast::<CSiftCdCoverage>();
        if nmerged > 0 {
            ptr::copy_nonoverlapping(all.as_ptr(), out_ptr, nmerged as usize);
        }
        Ok((nmerged, out_ptr))
    }
}
unsafe fn read_cdd_page_checked(
    read_fn: unsafe extern "C" fn(*mut c_void, u32, *mut c_char) -> *const c_char,
    ctx: *mut c_void,
    blk: u32,
    page: &mut [u8],
    why: &mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        host_result!(sift_r3_cdd_read_page_try(
            read_fn,
            ctx,
            blk,
            page.as_mut_ptr().cast::<c_char>(),
            why
        ))
    }
}
pub unsafe fn sift_rs_cddir_cov_chunk_take(
    rel: *mut HostRel,
    blks: *const u32,
    parts: *const CSiftColDeltaBatch,
    n: c_int,
    first_ord: u32,
) -> Result<(*mut CSiftCdCoverage, u32, c_int), sift_host::SiftError> {
    unsafe {
        let payload_cap = sift_r3_cdd_page_payload_cap();
        let mut take = n.min(SIFT_CDDIR_MAX_ENTRIES as i32);
        while take > 1 {
            let mut ncov = 0u32;
            let mut cov = ptr::null_mut();
            sift_rs_cddir_cov_batches_extract(
                rel, blks, parts, take, first_ord, &mut ncov, &mut cov,
            )?;
            let need = size_of::<CSiftColDeltaDirHdr>()
                + (take as usize) * size_of::<CSiftColDeltaDirEntry>()
                + size_of::<CSiftCdCovHdr>()
                + (ncov as usize) * size_of::<CSiftCdCoverage>();
            if need <= payload_cap {
                return Ok((cov, ncov, take));
            }
            crate::c::sift_host_free(cov);
            take = (take / 2).max(1);
        }
        let mut ncov = 0u32;
        let mut cov = ptr::null_mut();
        sift_rs_cddir_cov_batches_extract(rel, blks, parts, 1, first_ord, &mut ncov, &mut cov)?;
        Ok((cov, ncov, 1))
    }
}
pub unsafe fn sift_rs_cddir_cov_promote_entries(
    head: u32,
    n: c_int,
    reader: *const CSiftColDeltaPageReader,
    entries: *mut CSiftColDeltaDirEntry,
    xid_bounds: (*mut u64, *mut u64),
) -> Result<(*mut CSiftCdCoverage, u32, *const c_char), sift_host::SiftError> {
    let (min_xid, max_xid) = xid_bounds;
    unsafe {
        let mut page = vec![0u8; BLCKSZ];
        let mut all: Vec<CSiftCdCoverage> = Vec::with_capacity((n.max(0) as usize * 8).max(16));
        let mut tmp = [crate::cd::dir_cov_pg::CSiftCdCoverage::default(); SIFT_CDCOV_PAGE_CAP];
        let rdr = &*reader;
        let (mut blk, mut why) = (head, ptr::null());
        for i in (0..n).rev() {
            read_cdd_page_checked(rdr.read, rdr.ctx, blk, &mut page, &mut why)?;
            let p_ptr = page.as_ptr().cast::<c_char>();
            if why.is_null() {
                why = sift_col_delta_page_check(p_ptr.cast());
            }
            let (mut prev_blk, mut p_min, mut p_max) = (INVALID_BLOCK_NUMBER, 0u64, 0u64);
            sift_rs_decode_cd_page_prev_xids(p_ptr, &mut prev_blk, &mut p_min, &mut p_max);
            if why.is_null() {
                let expect_prev = if i == 0 {
                    INVALID_BLOCK_NUMBER
                } else {
                    prev_blk
                };
                why = sift_col_delta_check_link(p_ptr.cast(), i + 1, expect_prev);
            }
            if !why.is_null() {
                break;
            }
            let k = sift_cddir_cov_extract_page(
                p_ptr,
                i as u16,
                opt_slice_mut(tmp.as_mut_ptr(), (SIFT_CDCOV_PAGE_CAP as u32) as usize),
            );
            *entries.add(i as usize) = sift_cddir_entry_of_page(blk, p_ptr);
            if *min_xid == 0 || (p_min != 0 && p_min < *min_xid) {
                *min_xid = p_min;
            }
            if p_max > *max_xid {
                *max_xid = p_max;
            }
            all.extend_from_slice(&tmp[..(k as usize).min(SIFT_CDCOV_PAGE_CAP)]);
            blk = prev_blk;
        }
        if !why.is_null() {
            return Ok((ptr::null_mut(), 0, why));
        }
        let (nmerged, out_ptr) = merge_cov_to_pg(&mut all)?;
        Ok((out_ptr, nmerged, ptr::null()))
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
    anchor_ptr: *const CSiftColDeltaAnchor,
    reader_ptr: *const CSiftColDeltaPageReader,
    start: c_int,
    want_entries: bool,
    want_cov: bool,
) -> Result<DirChainRead, sift_host::SiftError> {
    unsafe {
        let (anchor, reader) = (&*anchor_ptr, &*reader_ptr);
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
        let mut complete = want_cov;
        let mut why: *const c_char = ptr::null();
        let mut filled = npages;
        let mut blk = anchor.delta_head_blkno;
        while filled > start && why.is_null() {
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
            let dp = crate::cd::dir_cov_pg::cdd_page_data_ptr(p_ptr);
            if !ent_ptr.is_null() {
                let src_e = dp
                    .add(size_of::<CSiftColDeltaDirHdr>())
                    .cast::<CSiftColDeltaDirEntry>();
                ptr::copy_nonoverlapping(src_e, ent_ptr.add(lo as usize), (hi - lo) as usize);
            }
            if complete && sift_cddir_page_is_v2(p_ptr) {
                let ch = &*sift_cddir_cov_page_hdr(p_ptr);
                let items =
                    core::slice::from_raw_parts(sift_cddir_cov_page_items(p_ptr), ch.ncov as usize);
                for item in items {
                    if u32::from(item.page_ordinal) < u32::from(anchor.npages) {
                        cov_vec.push(*item);
                    }
                }
            } else if want_cov {
                complete = false;
            }
            filled = lo;
            blk = (*dp.cast::<CSiftColDeltaDirHdr>()).next_dir_blk;
        }
        if why.is_null() && start == 0 && blk != INVALID_BLOCK_NUMBER {
            why = ERR_LONG.as_ptr();
        }
        if !why.is_null() {
            if !ent_ptr.is_null() {
                crate::c::sift_host_free(ent_ptr);
            }
            return Ok(DirChainRead {
                why,
                ..DirChainRead::default()
            });
        }
        let blks_pg = if dir_blks.is_empty() {
            ptr::null_mut()
        } else {
            let p = pg_alloc_in(ptr::null_mut(), dir_blks.len() * size_of::<u32>(), false)?
                .cast::<u32>();
            sift_pg_base::guard::write_slice(p, dir_blks.as_ref());
            p
        };
        let (cov, ncov, cov_complete) = if want_cov && complete {
            let nmerged = if cov_vec.is_empty() {
                0
            } else {
                sift_cddir_cov_sort_merge(&mut cov_vec)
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
