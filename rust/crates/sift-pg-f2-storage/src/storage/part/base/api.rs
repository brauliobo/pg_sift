//! The entries for C and for callers that still hold a raw part. Each turns its pointers into a [`PartViewRef`] once.
//!
//! In all of them `part` is open, see [`PartViewRef::from_ptr`]; `sec` points to an entry of its section
//! directory; `rel` is the open index; a destination takes as many bytes as the call reads.
use crate::f2::storage::abi::base::{CExtent, CSecDirEntry};
use crate::f2::storage::abi::{PartSection, PartViewRef};
use crate::f2::storage::common::{corrupt_err, pg_rs_call_out, scope_alloc};
use crate::f2::storage::l0::gbuf::CByteRange;
use crate::f2::storage::part::base::wide::wide_read_bytes;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut, run_ffi};
use sift_pg_base::pg::frame::{global as pg_global, pg_result, pg_result_out};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::CSiftPart;

pub(crate) unsafe fn open_part<'a>(part: *const CSiftPart) -> Result<PartViewRef<'a>, SiftError> {
    unsafe { PartViewRef::from_ptr(part) }.ok_or_else(|| corrupt_err("The part is not open."))
}
/// The section that `sec` names in the directory of `part`.
pub(crate) unsafe fn section_of<'a>(
    part: *const CSiftPart,
    sec: *const CSecDirEntry,
) -> Result<PartSection<'a>, SiftError> {
    let (part, tag) = unsafe { (open_part(part)?, (*sec).tag) };
    part.section(tag).ok_or_else(|| corrupt_err(format!("The part has no section 0x{tag:04x}.")))
}
/// The range of a buffer that `ranges` fill.
unsafe fn ranges_dst<'a>(ranges: &[CByteRange], dst_base: *mut c_char) -> &'a mut [u8] {
    let end = ranges.iter().map(|r| r.dst_off as usize + r.len as usize).max().unwrap_or(0);
    unsafe { opt_slice_mut(dst_base.cast(), end) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_section(part: *const CSiftPart, tag: u16) -> *const CSecDirEntry {
    let found = unsafe { PartViewRef::from_ptr(part) }.and_then(|p| p.section(tag));
    found.map_or(ptr::null(), |s| ptr::from_ref(s.entry()))
}
pub unsafe extern "C" fn sift_part_page_block(part: *const CSiftPart, page: u64) -> u32 {
    unsafe { PartViewRef::from_ptr(part) }.map_or(0, |p| p.page_block(page))
}
pub unsafe fn sift_r3_part_read_bytes(
    rel: *mut HostRel,
    part: *const CSiftPart,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<(), SiftError> {
    unsafe { open_part(part)?.read_bytes(&*rel, off, opt_slice_mut(dst, len as usize)) }
}
pub unsafe extern "C" fn sift_part_read_bytes(
    rel: *mut HostRel,
    part: *const CSiftPart,
    off: u64,
    len: u64,
    dst: *mut u8,
) {
    unsafe { pg_result(rel, || sift_r3_part_read_bytes(rel, part, off, len, dst)) }
}
pub unsafe fn sift_r3_part_read_ranges(
    rel: *mut HostRel,
    part: *const CSiftPart,
    ranges: *const CByteRange,
    n: c_int,
    dst_base: *mut c_char,
    mode: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let ranges = opt_slice(ranges, n.max(0) as usize);
            open_part(part)?.read_ranges(&*rel, ranges, ranges_dst(ranges, dst_base), mode)
        })
    }
}
pub unsafe extern "C" fn sift_part_read_ranges(
    rel: *mut HostRel,
    part: *const CSiftPart,
    ranges: *const CByteRange,
    n: c_int,
    dst_base: *mut c_char,
    mode: c_int,
) {
    unsafe {
        let ranges = opt_slice(ranges, n.max(0) as usize);
        pg_result(rel, || open_part(part)?.read_ranges(&*rel, ranges, ranges_dst(ranges, dst_base), mode));
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_section_length(
    rel: *mut HostRel,
    part: *const CSiftPart,
    sec: *const CSecDirEntry,
) -> u64 {
    unsafe {
        pg_result_out(rel, 0u64, |len| {
            *len = section_of(part, sec)?.size(&*rel)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_r3_part_read_section(
    rel: *mut HostRel,
    part: *const CSiftPart,
    tag: u16,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            *out = ptr::null_mut();
            if let Some(sec) = open_part(part)?.section(tag) {
                let bytes = sec.read(&*rel)?.into_raw();
                (*len_out, *out) = (bytes.len() as u64, bytes.cast());
            }
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_read_section(
    rel: *mut HostRel,
    part: *const CSiftPart,
    tag: u16,
    len: *mut u64,
) -> *mut c_void {
    unsafe { pg_rs_call_out(rel, ptr::null_mut(), |p, eb| sift_r3_part_read_section(rel, part, tag, len, p, eb)) }
}
pub unsafe fn sift_part_view_section(
    rel: *mut HostRel,
    part: *const CSiftPart,
    sec: *const CSecDirEntry,
) -> *const c_void {
    unsafe {
        pg_result_out(rel, ptr::null(), |p| {
            *p = section_of(part, sec)?.view(&*rel)?.cast();
            Ok(())
        })
    }
}
pub unsafe fn sift_part_read_section_prefix(rel: &HostRel, part: &CSiftPart, sec: &CSecDirEntry, dst: &mut [u8]) {
    unsafe { pg_result(rel.as_ptr(), || section_of(ptr::from_ref(part), ptr::from_ref(sec))?.read_prefix(rel, dst)) }
}
pub unsafe fn part_read_section_bytes(
    rel: *mut HostRel,
    part: *const CSiftPart,
    sec: *const CSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<(), SiftError> {
    unsafe { section_of(part, sec)?.read_at(&*rel, off, opt_slice_mut(dst, len as usize)) }
}
pub unsafe fn sift_r3_part_read_section_bytes(
    rel: *mut HostRel,
    part: *const CSiftPart,
    sec: *const CSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { run_ffi(err, || part_read_section_bytes(rel, part, sec, off, len, dst)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_read_section_bytes(
    rel: *mut HostRel,
    part: *const CSiftPart,
    sec: *const CSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut u8,
) {
    unsafe { pg_result(rel, || part_read_section_bytes(rel, part, sec, off, len, dst)) }
}
/// The blocks of the part in the current memory context.
pub unsafe fn sift_r3_part_blocks(
    part: *const CSiftPart,
    n_out: *mut c_int,
    out: *mut *mut CExtent,
) -> Result<(), SiftError> {
    unsafe {
        let blocks = open_part(part)?.blocks();
        *out = scope_alloc(size_of_val(&blocks[..]).max(1), false)?.cast();
        sift_pg_base::guard::write_slice(*out, &blocks);
        *n_out = blocks.len() as c_int;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_part_blocks(part: *const CSiftPart, n: *mut c_int) -> *mut CExtent {
    unsafe { pg_global::result_out(ptr::null_mut(), |e| sift_r3_part_blocks(part, n, e)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wide_read_bytes(
    rel: *mut HostRel,
    part: *const CSiftPart,
    off: u64,
    len: u64,
    dst: *mut u8,
) {
    unsafe { pg_result(rel, || wide_read_bytes(&*rel, open_part(part)?, off, opt_slice_mut(dst, len as usize))) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_write(
    rel: *mut sift_abi::HostRel,
    input: *const crate::f2::storage::granule::part::write_abi::CPartIn,
) -> crate::f2::storage::abi::base::CPartDesc {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, FromZeros::new_zeroed(), |d| {
            *d = super::format_exports::sift_r3_part_write(&*rel, &*input)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_part_in_memory(
    rel: *mut sift_abi::HostRel,
    input: *const crate::f2::storage::granule::part::write_abi::CPartIn,
    d: *mut crate::f2::storage::abi::base::CPartDesc,
) -> *mut sift_pg_col::host::types::CSiftPart {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel, ptr::null_mut(), |p| {
            super::sift_r3_part_in_memory(rel.as_ref(), &*input, d, p)
        })
    }
}
pub unsafe extern "C" fn sift_part_open_desc(
    rel: *mut sift_abi::HostRel,
    d: *const crate::f2::storage::abi::base::CPartDesc,
    part_id: u32,
) -> *mut sift_pg_col::host::types::CSiftPart {
    unsafe { pg_rs_call_out(rel, ptr::null_mut(), |p, eb| super::sift_r3_part_open_desc(rel, d, part_id, p, eb)) }
}
pub unsafe fn sift_part_move_tail_guarded(
    rel: &sift_abi::HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    cut: u32,
    to: &[CExtent],
    guard: Option<&mut sift_abi::HostBuildGuard>,
) -> super::format_abi::CPartMove {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), FromZeros::new_zeroed(), |mv| {
            *mv = super::sift_r3_part_move_tail_guarded(rel, part, cut, to, guard)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_part_move_tail(
    rel: &sift_abi::HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    cut: u32,
    to: &[CExtent],
) -> super::format_abi::CPartMove {
    unsafe { sift_part_move_tail_guarded(rel, part, cut, to, None) }
}

pub unsafe fn sift_part_slice_ranges(
    part: *const CSiftPart,
    sorted: *const CByteRange,
    n: c_int,
    reqs: *mut super::CBlockReq,
    slices: *mut super::CCopySlice,
) -> u32 {
    let Some(part) = (unsafe { PartViewRef::from_ptr(part) }) else { return 0 };
    let (r, s) = part.slice_ranges(unsafe { opt_slice(sorted, n.max(0) as usize) });
    unsafe {
        sift_pg_base::guard::write_slice(reqs, &r);
        sift_pg_base::guard::write_slice(slices, &s);
    }
    r.len() as u32
}
pub unsafe fn sift_r3_wide_prefetch_pages(
    rel: *mut HostRel,
    part: *const CSiftPart,
    spans: *const [u32; 2],
    nspans: c_int,
    want: *const bool,
    want_tids: bool,
    pages_out: *mut u64,
    max_pages: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let part = open_part(part)?;
            let want = (!want.is_null()).then(|| opt_slice(want, usize::from(part.ncols())));
            let pages = opt_slice_mut(pages_out, max_pages as usize);
            let spans = opt_slice(spans, nspans.max(0) as usize);
            *out = super::wide::wide_prefetch_pages(&*rel, part, spans, want, want_tids, pages)? as u32;
            Ok(())
        })
    }
}
/// # Safety
/// The caller keeps the open part and the allocation context of the copy alive for the returned borrow.
pub unsafe fn part_section<'a>(rel: &HostRel, part: *const CSiftPart, tag: u16) -> Result<Option<&'a [u8]>, SiftError> {
    unsafe { open_part(part)? }
        .section(tag)
        .map(|section| section.read(rel).map(|bytes| unsafe { &*bytes.into_raw() }))
        .transpose()
}
