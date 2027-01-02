//! The entries for C and for callers that still hold a raw part. Each turns its pointers into a [`PartViewRef`] once.
//!
//! In all of them `part` is open, see [`PartViewRef::from_ptr`]; `sec` points to an entry of its section
//! directory; `rel` is the open index; a destination takes as many bytes as the call reads.
use crate::f2::storage::abi::base::{CExtent, CSecDirEntry};
use crate::f2::storage::abi::{PartSection, PartViewRef};
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::gbuf::CByteRange;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::{global as pg_global, pg_result, pg_result_out};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::CSiftPart;

/// The section that `sec` names in the directory of `part`.
pub(crate) fn section_of(part: PartViewRef<'_>, tag: u16) -> Result<PartSection<'_>, SiftError> {
    part.section(tag).ok_or_else(|| corrupt_err(format!("The part has no section 0x{tag:04x}.")))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_section(part: *const CSiftPart, tag: u16) -> *const CSecDirEntry {
    let found = core::ptr::NonNull::new((part).cast_mut())
        .map(sift_pg_col::host::types::OpenPart::from_non_null)
        .map(PartViewRef::from)
        .and_then(|p| p.section(tag));
    found.map_or(ptr::null(), |s| ptr::from_ref(s.entry()))
}
pub unsafe extern "C" fn sift_part_page_block(part: *const CSiftPart, page: u64) -> u32 {
    core::ptr::NonNull::new((part).cast_mut())
        .map(sift_pg_col::host::types::OpenPart::from_non_null)
        .map(PartViewRef::from)
        .map_or(0, |p| p.page_block(page))
}
pub unsafe extern "C" fn sift_part_read_bytes(
    rel: *mut HostRel,
    part: *const CSiftPart,
    off: u64,
    len: u64,
    dst: *mut u8,
) {
    unsafe {
        pg_result(rel, || {
            sift_pg_col::host::types::OpenPart::borrow(part).map(crate::storage::abi::PartViewRef::from)?.read_bytes(
                &*rel,
                off,
                opt_slice_mut(dst, len as usize),
            )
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
        let end = ranges.iter().map(|r| r.dst_off as usize + r.len as usize).max().unwrap_or(0);
        pg_result(rel, || {
            sift_pg_col::host::types::OpenPart::borrow(part).map(crate::storage::abi::PartViewRef::from)?.read_ranges(
                &*rel,
                ranges,
                opt_slice_mut(dst_base.cast(), end),
                mode,
            )
        });
    }
}
pub fn sift_part_section_length(rel: &HostRel, part: &CSiftPart, tag: u16) -> u64 {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out_on(Some(rel), 0u64, |len| {
            *len = section_of(
                sift_pg_col::host::types::OpenPart::borrow(part).map(crate::storage::abi::PartViewRef::from)?,
                tag,
            )?
            .size(rel)?;
            Ok(())
        })
    }
}
pub fn sift_r3_part_read_section(
    reader: sift_pg_col::host::types::PartReader<'_>,
    tag: u16,
) -> Result<Option<sift_pg_base::pg::PgSlice<'_, u8>>, SiftError> {
    let Some(sec) = PartViewRef::from(reader.part).section(tag) else { return Ok(None) };
    let bytes = sec.read(reader.rel)?;
    Ok(Some(unsafe { bytes.into_slice() }))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_read_section(
    rel: *mut HostRel,
    part: *const CSiftPart,
    tag: u16,
    len: *mut u64,
) -> *mut c_void {
    unsafe {
        pg_result_out(rel, ptr::null_mut(), |out| {
            let reader = sift_pg_col::host::types::PartReader::borrow(&*rel, part)?;
            if let Some(bytes) = sift_r3_part_read_section(reader, tag)? {
                *len = bytes.len() as u64;
                *out = bytes.into_raw().cast();
            }
            Ok(())
        })
    }
}
pub fn sift_part_view_section<'a>(rel: &HostRel, part: &'a CSiftPart, tag: u16) -> &'a [u8] {
    unsafe {
        sift_pg_base::pg::entry::run(rel.as_ptr(), || {
            Ok(section_of(
                sift_pg_col::host::types::OpenPart::borrow(part).map(crate::storage::abi::PartViewRef::from)?,
                tag,
            )?
            .view(rel)?)
        })
    }
}
pub fn sift_part_read_section_prefix(rel: &HostRel, part: &CSiftPart, sec: &CSecDirEntry, dst: &mut [u8]) {
    unsafe {
        sift_pg_base::pg::frame::pg_result_on(Some(rel), || {
            section_of(
                sift_pg_col::host::types::OpenPart::borrow(part).map(crate::storage::abi::PartViewRef::from)?,
                sec.tag,
            )?
            .read_prefix(rel, dst)
        })
    }
}
pub fn sift_r3_part_read_section_bytes(
    rel: &HostRel,
    part: sift_pg_col::host::types::OpenPart<'_>,
    sec: &CSecDirEntry,
    off: u64,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    section_of(part.into(), sec.tag)?.read_at(rel, off, dst)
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
    unsafe {
        pg_result(rel, || {
            section_of(
                sift_pg_col::host::types::OpenPart::borrow(part).map(crate::storage::abi::PartViewRef::from)?,
                (*sec).tag,
            )?
            .read_at(&*rel, off, opt_slice_mut(dst, len as usize))
        })
    }
}
pub unsafe extern "C" fn sift_part_blocks(part: *const CSiftPart, n: *mut c_int) -> *mut CExtent {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let cx = &*sift_pg_base::pg::mcxt_current();
            let blocks = sift_pg_base::pg::McxtOps::copy_slice(
                cx,
                &sift_pg_col::host::types::OpenPart::borrow(part).map(crate::storage::abi::PartViewRef::from)?.blocks(),
            )?;
            *n = blocks.len() as c_int;
            *out = blocks.into_raw().cast();
            Ok(())
        })
    }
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
            let (desc, part) = super::sift_r3_part_in_memory(rel.as_ref(), &*input)?;
            *d = desc;
            *p = part.into_raw();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_part_open_desc(
    rel: *mut sift_abi::HostRel,
    d: *const crate::f2::storage::abi::base::CPartDesc,
    part_id: u32,
) -> *mut sift_pg_col::host::types::CSiftPart {
    unsafe {
        pg_result_out(rel, ptr::null_mut(), |p| {
            *p = super::sift_r3_part_open_desc(&*rel, &*d, part_id)?.into_raw();
            Ok(())
        })
    }
}
pub fn sift_part_move_tail_guarded(
    rel: &sift_abi::HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    cut: u32,
    to: &[CExtent],
    guard: Option<&mut sift_abi::HostBuildGuard>,
) -> super::format_abi::CPartMove {
    sift_pg_base::pg::frame::pg_result_out_on(Some(rel), FromZeros::new_zeroed(), |mv| {
        *mv = super::sift_r3_part_move_tail_guarded(rel, part, cut, to, guard)?;
        Ok(())
    })
}
pub fn sift_part_move_tail(
    rel: &sift_abi::HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    cut: u32,
    to: &[CExtent],
) -> super::format_abi::CPartMove {
    sift_part_move_tail_guarded(rel, part, cut, to, None)
}

pub fn sift_part_slice_ranges(
    part: sift_pg_col::host::types::OpenPart<'_>,
    sorted: &[CByteRange],
) -> (Vec<super::CBlockReq>, Vec<super::CCopySlice>) {
    PartViewRef::from(part).slice_ranges(sorted)
}
/// # Safety
/// The caller keeps the open part and the allocation context of the copy alive for the returned borrow.
pub fn part_section<'a>(rel: &HostRel, part: &'a CSiftPart, tag: u16) -> Result<Option<&'a [u8]>, SiftError> {
    unsafe { sift_pg_col::host::types::OpenPart::borrow(part).map(crate::storage::abi::PartViewRef::from)? }
        .section(tag)
        .map(|section| section.read(rel).map(|bytes| unsafe { &*bytes.leak() }))
        .transpose()
}
