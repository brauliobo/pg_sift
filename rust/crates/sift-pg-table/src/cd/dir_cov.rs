pub use crate::cd::dir_cov_pg::{CSiftCdCovHdr, CSiftColDeltaDirEntry, CSiftColDeltaDirHdr};
use crate::col_delta_abi::CSiftCdCoverage;
use crate::host_helpers::{si_append, si_pad};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SIFT_RS_BLCKSZ;
use sift_pg_base::c::sift_host_stringinfo_len;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_table_f2::col_delta::dir_cov;
use sift_table_f2::col_delta::dir_cov::{CdCovItem, DIR_ENTRY_SIZE};
/// C-ABI layout matching `SiftParCdViewHdr` (`src/table/f2/col_delta/ffi.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParCdViewHdr {
    pub magic: u32,
    pub nentries: u32,
    pub ncov: u32,
    pub flags: u32,
}
const _: () = assert!(size_of::<CSiftParCdViewHdr>() == 16);
impl CdCovItem for CSiftCdCoverage {
    #[inline]
    fn part_gen(self) -> u64 {
        self.part_gen
    }
    #[inline]
    fn word_no(self) -> u32 {
        self.word_no
    }
    #[inline]
    fn page_ordinal(self) -> u16 {
        self.page_ordinal
    }
    #[inline]
    fn flags(self) -> u16 {
        self.flags
    }
    #[inline]
    fn granules(self) -> u64 {
        self.granules
    }
    #[inline]
    fn set_granules(&mut self, granules: u64) {
        self.granules = granules;
    }
    #[inline]
    fn from_parts(
        part_gen: u64,
        word_no: u32,
        page_ordinal: u16,
        flags: u16,
        granules: u64,
    ) -> Self {
        Self {
            part_gen,
            word_no,
            page_ordinal,
            flags,
            granules,
        }
    }
}
pub fn sift_cddir_cov_sort_merge(cov: &mut [CSiftCdCoverage]) -> u32 {
    dir_cov::cov_sort_merge(cov) as u32
}
pub fn sift_cddir_cov_extract_records(
    bytes: &[u8],

    page_ordinal: u16,
    out: &mut [CSiftCdCoverage],
) -> u32 {
    let (buf, dst) = (bytes, out);
    dir_cov::cov_extract_records(buf, page_ordinal, dst) as u32
}
pub unsafe fn sift_cddir_cov_extract_page(
    page: *const c_char,
    page_ordinal: u16,
    out: &mut [CSiftCdCoverage],
) -> u32 {
    let (buf, dst) = unsafe { (opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ), out) };
    dir_cov::cov_extract_page(buf, page_ordinal, dst) as u32
}
pub unsafe fn sift_cddir_page_is_v2(page: *const c_char) -> bool {
    let buf = unsafe { opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ) };
    dir_cov::page_is_v2(buf)
}
pub unsafe fn sift_cddir_cov_page_hdr(page: *const c_char) -> *const CSiftCdCovHdr {
    unsafe {
        let buf = opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ);
        let Some((ch_off, _)) = dir_cov::cov_page_offsets(buf) else {
            return ptr::null();
        };
        page.byte_add(ch_off).cast::<CSiftCdCovHdr>()
    }
}
pub unsafe fn sift_cddir_cov_page_items(page: *const c_char) -> *const CSiftCdCoverage {
    unsafe {
        let buf = opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ);
        let Some((_, items_off)) = dir_cov::cov_page_offsets(buf) else {
            return ptr::null();
        };
        page.byte_add(items_off).cast::<CSiftCdCoverage>()
    }
}
pub unsafe fn sift_cddir_cov_page_check(page: *const c_char) -> *const c_char {
    let buf = unsafe { opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ) };
    match dir_cov::cov_page_check(buf) {
        Ok(()) => ptr::null(),
        Err(msg) => msg.as_ptr(),
    }
}
pub unsafe fn sift_cddir_cov_page_room(
    page: *const c_char,
    add_entries: c_int,
    add_cov: u32,
) -> bool {
    let buf = unsafe { opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ) };
    dir_cov::cov_page_room(buf, add_entries, add_cov)
}
pub unsafe fn sift_rs_cddir_cov_can_widen_last(page: *const c_char, batch_bytes: &[u8]) -> bool {
    let (buf, batch) = unsafe { (opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ), batch_bytes) };
    dir_cov::cov_can_widen_last(buf, batch)
}
pub unsafe fn sift_rs_cddir_cov_page_widen_last(page: *mut c_char, batch_bytes: &[u8]) -> bool {
    let (buf, batch) = unsafe {
        (
            opt_slice_mut(page.cast::<u8>(), SIFT_RS_BLCKSZ),
            batch_bytes,
        )
    };
    dir_cov::cov_page_widen_last(buf, batch)
}
pub unsafe fn sift_rs_cddir_cov_page_append(
    page: *mut c_char,
    ents: *const CSiftColDeltaDirEntry,
    n: c_int,
    cov: *const CSiftCdCoverage,
    ncov: u32,
    min_xid: u64,
    max_xid: u64,
) -> bool {
    if n <= 0 {
        return false;
    }
    let (n_entries, n_cov) = (n as usize, ncov as usize);
    let (buf, ent_bytes, cov_bytes) = unsafe {
        (
            opt_slice_mut(page.cast::<u8>(), SIFT_RS_BLCKSZ),
            opt_slice(ents.cast::<u8>(), n_entries * DIR_ENTRY_SIZE),
            opt_slice(cov.cast::<u8>(), n_cov * size_of::<CSiftCdCoverage>()),
        )
    };
    dir_cov::cov_page_append(
        buf, ent_bytes, n_entries, cov_bytes, n_cov, min_xid, max_xid,
    )
}
pub unsafe fn sift_cddir_cov_for_gen(
    cov: *const CSiftCdCoverage,
    ncov: u32,
    part_gen: u64,
    count_out: &mut u32,
) -> *const CSiftCdCoverage {
    unsafe {
        let slice = opt_slice(cov, ncov as usize);
        let range = dir_cov::cov_for_gen_range(slice, part_gen);

        *count_out = range.len() as u32;

        if range.is_empty() {
            ptr::null()
        } else {
            cov.add(range.start)
        }
    }
}
pub fn sift_cddir_cov_granule_dirty(
    cov: &[CSiftCdCoverage],

    part_gen: u64,
    granule_id: u32,
) -> bool {
    let slice = cov;
    dir_cov::cov_granule_dirty(slice, part_gen, granule_id)
}
pub fn sift_cddir_cov_mark_pages(
    cov: &[CSiftCdCoverage],

    part_gen: u64,
    by_granule: bool,
    granule_lo: u32,
    granule_hi: u32,
    page_wanted: &mut [u8],
    npages: c_int,
) -> c_int {
    if npages <= 0 {
        return 0;
    }
    let (slice, wanted) = (cov, page_wanted);
    dir_cov::cov_mark_pages(slice, part_gen, by_granule, granule_lo, granule_hi, wanted) as i32
}
pub unsafe fn sift_rs_par_cdview_append(
    shared: *mut c_void,
    entries: *const CSiftColDeltaDirEntry,
    nentries: c_int,
    cov: *const CSiftCdCoverage,
    ncov: u32,
    cov_complete: bool,
) -> u32 {
    if shared.is_null() || entries.is_null() || nentries <= 0 {
        return 0;
    }
    let hdr_bytes = dir_cov::par_cdview_encode_hdr(nentries as u32, ncov, cov_complete);
    unsafe {
        si_pad(shared, 0, 8);
        let off = sift_host_stringinfo_len(shared.cast()).max(0) as u32;
        let _ = si_append(shared.cast(), &hdr_bytes);
        let ent_bytes = opt_slice(entries.cast::<u8>(), (nentries as usize) * DIR_ENTRY_SIZE);
        let _ = si_append(shared.cast(), ent_bytes);
        if ncov > 0 && !cov.is_null() {
            let cov_bytes = opt_slice(
                cov.cast::<u8>(),
                (ncov as usize) * size_of::<CSiftCdCoverage>(),
            );
            let _ = si_append(shared.cast(), cov_bytes);
        }
        off
    }
}
#[derive(Debug)]
pub struct SiftRsParCdviewDecodeArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub base: *const c_void,
    pub off: u32,
    pub entries_out: &'a0 mut *const CSiftColDeltaDirEntry,
    pub nentries_out: &'a1 mut c_int,
    pub cov_out: &'a2 mut *const CSiftCdCoverage,
    pub ncov_out: &'a3 mut u32,
    pub cov_complete_out: &'a4 mut bool,
    pub magic_out: &'a5 mut u32,
}
pub unsafe fn sift_rs_par_cdview_decode(
    SiftRsParCdviewDecodeArgs {
        base,
        off,
        entries_out,
        nentries_out,
        cov_out,
        ncov_out,
        cov_complete_out,
        magic_out,
    }: SiftRsParCdviewDecodeArgs<'_, '_, '_, '_, '_, '_>,
) -> bool {
    if base.is_null() {
        return true;
    }
    unsafe {
        let p = base.cast::<u8>().add(off as usize);
        let hdr_bytes = core::slice::from_raw_parts(p, size_of::<CSiftParCdViewHdr>());
        match dir_cov::par_cdview_decode_hdr(hdr_bytes) {
            Err(magic) => {
                *magic_out = magic;
                false
            }
            Ok(layout) => {
                *magic_out = dir_cov::SIFT_PAR_CDVIEW_MAGIC;
                *entries_out = p.add(layout.entries_off).cast::<CSiftColDeltaDirEntry>();
                *nentries_out = layout.nentries as i32;
                *cov_complete_out = layout.cov_complete;
                if layout.ncov > 0 {
                    *cov_out = p.add(layout.cov_off).cast::<CSiftCdCoverage>();
                    *ncov_out = layout.ncov;
                } else {
                    *cov_out = ptr::null();
                    *ncov_out = 0;
                }
                true
            }
        }
    }
}
