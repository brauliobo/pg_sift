pub use crate::cd::dir_cov_pg::{CSiftCdCovHdr, CSiftColDeltaDirEntry, CSiftColDeltaDirHdr};
use crate::col_delta_abi::CSiftCdCoverage;
use crate::host_helpers::{si_append, si_pad};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::string_info;
use sift_table_f2::col_delta::dir_cov;
use sift_table_f2::col_delta::dir_cov::DIR_ENTRY_SIZE;
pub use sift_table_f2::col_delta_abi::CSiftParCdViewHdr;
pub fn sift_cddir_cov_sort_merge(cov: &mut [CSiftCdCoverage]) -> u32 {
    dir_cov::cov_sort_merge(cov) as u32
}
pub fn sift_cddir_cov_extract_records(bytes: &[u8], page_ordinal: u16, out: &mut [CSiftCdCoverage]) -> u32 {
    let (buf, dst) = (bytes, out);
    dir_cov::cov_extract_records(buf, page_ordinal, dst) as u32
}
pub use dir_cov::{
    cov_can_widen_last as sift_rs_cddir_cov_can_widen_last, cov_extract_page as sift_cddir_cov_extract_page,
    cov_page_check as sift_cddir_cov_page_check, cov_page_room as sift_cddir_cov_page_room,
    cov_page_widen_last as sift_rs_cddir_cov_page_widen_last, page_is_v2 as sift_cddir_page_is_v2,
};
pub fn sift_cddir_cov_page_items(page: &[u8]) -> Option<impl Iterator<Item = CSiftCdCoverage> + '_> {
    let (hdr, start) = dir_cov::cov_page_offsets(page)?;
    let count = dir_cov::CovHdr::decode_le(&page[hdr..]).ncov as usize;
    Some(page.get(start..start + count * dir_cov::COV_ITEM_SIZE)?.chunks_exact(dir_cov::COV_ITEM_SIZE).map(|bytes| {
        let c = dir_cov::CdCoverage::decode_le(bytes);
        CSiftCdCoverage {
            part_gen: c.part_gen,
            word_no: c.word_no,
            flags: c.flags,
            page_ordinal: c.page_ordinal,
            granules: c.granules,
        }
    }))
}
pub fn sift_rs_cddir_cov_page_append(
    page: &mut [u8],
    ents: &[CSiftColDeltaDirEntry],
    cov: &[CSiftCdCoverage],
    min_xid: u64,
    max_xid: u64,
) -> bool {
    if ents.is_empty() {
        return false;
    }
    // SAFETY: `CSiftColDeltaDirEntry` and `CSiftCdCoverage` are packed `#[repr(C)]` wire types without padding.
    let (ent_bytes, cov_bytes) = unsafe {
        (
            opt_slice(ents.as_ptr().cast::<u8>(), ents.len() * DIR_ENTRY_SIZE),
            opt_slice(cov.as_ptr().cast::<u8>(), cov.len() * size_of::<CSiftCdCoverage>()),
        )
    };
    dir_cov::cov_page_append(page, ent_bytes, ents.len(), cov_bytes, cov.len(), min_xid, max_xid)
}
pub fn sift_cddir_cov_for_gen(cov: &[CSiftCdCoverage], part_gen: u64) -> &[CSiftCdCoverage] {
    &cov[dir_cov::cov_for_gen_range(cov, part_gen)]
}
pub fn sift_cddir_cov_granule_dirty(cov: &[CSiftCdCoverage], part_gen: u64, granule_id: u32) -> bool {
    let slice = cov;
    dir_cov::cov_granule_dirty(slice, part_gen, granule_id)
}
pub fn sift_rs_par_cdview_append(
    shared: &mut sift_abi::ffi::CStringInfoData,
    entries: &[CSiftColDeltaDirEntry],
    cov: &[CSiftCdCoverage],
    cov_complete: bool,
) -> Result<u32, SiftError> {
    if entries.is_empty() {
        return Ok(0);
    }
    let hdr_bytes = dir_cov::par_cdview_encode_hdr(entries.len() as u32, cov.len() as u32, cov_complete);
    let shared_p = ptr::from_mut(shared);
    unsafe {
        si_pad(shared_p.cast(), 0, 8)?;
        let off = string_info::len(shared_p.cast()).max(0) as u32;
        si_append(shared_p.cast(), &hdr_bytes)?;
        let ent_bytes = opt_slice(entries.as_ptr().cast::<u8>(), entries.len() * DIR_ENTRY_SIZE);
        si_append(shared_p.cast(), ent_bytes)?;
        if !cov.is_empty() {
            let cov_bytes = opt_slice(cov.as_ptr().cast::<u8>(), cov.len() * size_of::<CSiftCdCoverage>());
            si_append(shared_p.cast(), cov_bytes)?;
        }
        Ok(off)
    }
}
#[derive(Copy, Clone, Debug)]
pub struct ParCdviewDecoded {
    pub entries: *const CSiftColDeltaDirEntry,
    pub nentries: c_int,
    pub cov: *const CSiftCdCoverage,
    pub ncov: u32,
    pub cov_complete: bool,
    pub magic: u32,
}
pub unsafe fn sift_rs_par_cdview_decode(base: *const c_void, off: u32) -> Result<Option<ParCdviewDecoded>, u32> {
    if base.is_null() {
        return Ok(None);
    }
    unsafe {
        let p = base.cast::<u8>().add(off as usize);
        let hdr_bytes = opt_slice(p, size_of::<CSiftParCdViewHdr>());
        match dir_cov::par_cdview_decode_hdr(hdr_bytes) {
            Err(magic) => Err(magic),
            Ok(layout) => {
                let (cov, ncov) = if layout.ncov > 0 {
                    (p.add(layout.cov_off).cast::<CSiftCdCoverage>(), layout.ncov)
                } else {
                    (ptr::null(), 0)
                };
                Ok(Some(ParCdviewDecoded {
                    entries: p.add(layout.entries_off).cast::<CSiftColDeltaDirEntry>(),
                    nentries: layout.nentries as i32,
                    cov,
                    ncov,
                    cov_complete: layout.cov_complete,
                    magic: dir_cov::SIFT_PAR_CDVIEW_MAGIC,
                }))
            }
        }
    }
}
