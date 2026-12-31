use crate::f2::manifest::rt::io_meta::f2_pages;
use crate::f2::storage::abi::base::{CExtent, CPartDesc};
use crate::f2::storage::compact::xform::ops::{pg_dup_array, pg_dup_slice};
use crate::f2::storage::part::base::dyn_part::dyn_part_build_sec_impl;
use crate::f2::storage::part::base::format_abi::*;
use crate::f2::storage::part::base::wide::sift_r3_wide_open;
use crate::f2::storage::part::base::wide_write::{sift_wide_should_write, wide_write_impl};
use crate::f2::storage::part::base::{
    CSecDirEntry, CWideMeta, SIFT_PAGE_PAYLOAD, SIFT_PART_FLAG_INLINE_STREAM, SIFT_SEC_FLAG_INLINE,
    SIFT_SEC_FLAG_NO_CRC, part_extents, part_extlist_pages, part_header_blk, part_nextlist_pages, part_part_gen,
    part_part_id, part_total_extents, sift_r3_part_crc32c,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::{mem, ptr};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::{PartAt, PartHeader, read_extlist};
use sift_f2_wire::tags::SiftSecDirEntry;
use sift_host::{SiftError, SiftErrorKind};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::CSiftPart;
pub(crate) unsafe fn bulk_finish_with_point(
    bw: *mut c_void,
    run: *mut c_void,
    point_name: &CStr,
) -> Result<(), SiftError> {
    unsafe {
        if sift_r3_pf_bulk_n(bw) > 0 {
            sift_r3_pf_point_hit_try(point_name.as_ptr())?;
        }
        sift_r3_pf_bulk_finish_try(bw, run)
    }
}
use crate::f2::storage::common::{corrupt_err, invalid_err, limit_err, maxalign_u64, scope_alloc, scope_free};
use crate::f2::storage::granule::part::write_abi::{
    CPartAdmission, CPartIn, CSecInput, CTidIndexEntry, SEC_AGG_TOTALS, SEC_COL_STATS, SEC_DERIVED_LIST, SEC_DICTS,
    SEC_GRANULE_DIR, SEC_GRANULE_TSTRIDE, SEC_KEY_MARKS, SEC_KLL, SEC_MERGEABLE_STATS, SEC_POINT, SEC_PREAGG,
    SEC_RANGE_ZONES, SEC_SCHEMA, SEC_SCHEMA_DEFAULTS, SEC_SKIP_INDEX, SEC_TID_INDEX, SEC_TID_OFFSETS,
    SEC_UNIQUE_FILTER, SEC_VARIANT_EXC,
};
#[inline]
fn relname_str(rel: *mut HostRel) -> String {
    unsafe {
        if rel.is_null() {
            return String::new();
        }
        let p = sift_r3_pf_relname(rel);
        if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
    }
}
fn fits_header_page(secs: &[CSecInput]) -> bool {
    let mut bytes = core::mem::size_of::<CPartHeaderData>() as u64
        + (secs.len() as u64) * core::mem::size_of::<CSecDirEntry>() as u64;
    for s in secs {
        bytes += maxalign_u64(s.len);
    }
    bytes <= (SIFT_PAGE_PAYLOAD as u64)
}
fn section_inlinable(tag: u16) -> bool {
    matches!(
        tag,
        SEC_SCHEMA
            | SEC_GRANULE_DIR
            | SEC_DICTS
            | SEC_TID_INDEX
            | SEC_TID_OFFSETS
            | SEC_GRANULE_TSTRIDE
            | SEC_VARIANT_EXC
            | crate::f2::storage::part::base::SEC_WIDE_STREAMS
            | SEC_DYN_JSONB
            | SEC_PREAGG
            | SEC_POINT
            | SEC_SKIP_INDEX
            | SEC_KLL
            | SEC_KEY_MARKS
            | SEC_COL_STATS
            | SEC_MERGEABLE_STATS
            | SEC_SCHEMA_DEFAULTS
            | crate::f2::storage::granule::part::write_abi::SEC_ZONES
            | SEC_RANGE_ZONES
            | SEC_DERIVED_LIST
            | SEC_AGG_TOTALS
            | SEC_LOOKUP_DEPS
            | SEC_LOOKUP_RAW_CUBE
            | SEC_LOOKUP_ROUTE
            | SEC_PREAGG_CONTRIB
            | SEC_PREAGG_CELL_COUNTS
            | SEC_TIME_DAYMASK
    )
}
fn extent_reserve(secs: &[CSecInput]) -> u64 {
    let mut stream = 0u64;
    for s in secs {
        if !s.inline_in_header {
            stream += maxalign_u64(s.len);
        }
    }
    u64::from(SIFT_INLINE_EXTENT_RESERVE).min(payload_pages(stream) * core::mem::size_of::<CExtent>() as u64)
}

fn init_part_hdr(
    h: &mut CPartHeaderData,
    pin: &CPartIn,
    version: u16,
    nsec: c_int,
    stream_bytes: u64,
    ninline: u32,
    total_extents: u32,
    extlist: u32,
    inline_bytes: u32,
    inline_stream: bool,
) {
    let secdir_off = core::mem::size_of::<CPartHeaderData>() as u32;
    let extents_off = secdir_off + (nsec as u32) * core::mem::size_of::<CSecDirEntry>() as u32;
    let inline_meta_off =
        if inline_bytes > 0 { extents_off + ninline * core::mem::size_of::<CExtent>() as u32 } else { 0 };
    h.magic = SIFT_PARTHDR_MAGIC;
    h.version = version;
    h.nsec = nsec as u16;
    h.flags = pin.flags | if inline_stream { SIFT_PART_FLAG_INLINE_STREAM } else { 0 };
    h.part_gen = pin.part_gen;
    h.part_id = pin.part_id;
    h.level = pin.level;
    h.ncols = pin.ncols;
    h.nrows = pin.nrows;
    h.stream_bytes = stream_bytes;
    h.ngranules = pin.ngranules;
    h.granule_rows = pin.granule_rows;
    h.min_xid = pin.min_xid;
    h.max_xid = pin.max_xid;
    h.total_extents = total_extents;
    h.ninline_extents = ninline;
    h.extlist_blk = extlist;
    h.inline_meta_off = inline_meta_off;
    h.inline_meta_len = inline_bytes;
    h.secdir_off = secdir_off;
    h.extents_off = extents_off;
    h.fmt21_flags = pin.fmt21_flags;
}
fn tid_envelope(pin: &CPartIn, d: &mut CPartDesc) {
    unsafe {
        let mut tmin = u64::MAX;
        let mut tmax = 0u64;
        for s in sift_pg_base::guard::opt_slice(pin.sections, pin.nsections.max(0) as usize) {
            if s.tag != SEC_TID_INDEX {
                continue;
            }
            let tix = s.data.cast::<CTidIndexEntry>();
            let cnt = (s.len / core::mem::size_of::<CTidIndexEntry>() as u64) as usize;
            for e in sift_pg_base::guard::opt_slice(tix, cnt) {
                tmin = tmin.min(e.tid_min);
                tmax = tmax.max(e.tid_max);
            }
        }
        *pd_tid_min_mut(d) = tmin;
        *pd_tid_max_mut(d) = tmax;
    }
}

fn write_stream_impl(
    rel: *mut HostRel,
    pin: &CPartIn,
    secs: &[CSecInput],
    dir: &mut [CSecDirEntry],
    stream_bytes: u64,
    ext: *const CExtent,
    next: c_int,
    pre_extended: bool,
) -> Result<(), SiftError> {
    unsafe {
        let nsec = secs.len();
        let npages = payload_pages(stream_bytes);
        let mut crc = vec![sift_r3_pf_crc_init(); nsec.max(1)];
        let holdoff = sift_r3_pf_holdoff_count();
        let (bw, run) = sift_r3_pf_bulk_open_try(rel, ext, next, pre_extended, pin.bulk_tail)?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ptr::null_mut());
        let res = (|| -> Result<(), SiftError> {
            let mut g = 0u64;
            for &ex in sift_pg_base::guard::opt_slice(ext, next.max(0) as usize) {
                for b in 0..ex.nblocks {
                    if g >= npages {
                        break;
                    }
                    let blk = ex.start + b;
                    let (fresh, pg) = sift_r3_pf_bulk_page_try(bw, run, blk)?;
                    let from = payload_bytes(g);
                    let n = (stream_bytes - from).min(SIFT_PAGE_PAYLOAD as u64);
                    sift_r3_pf_page_init_part(pg, SIFT_PT_DATA, pin.part_gen, pin.part_id);
                    let pdata = sift_r3_pf_page_data(pg);
                    sift_pg_base::guard::opt_slice_mut(pdata.cast::<u8>(), n as usize).fill(0);
                    for i in 0..nsec {
                        let lo = from.max(dir[i].off);
                        let hi = (from + n).min(dir[i].off + secs[i].len);
                        if secs[i].inline_in_header || lo >= hi {
                            continue;
                        }
                        let to = pdata.add((lo - from) as usize);
                        if let Some(fill) = secs[i].fill {
                            sift_r3_pf_call_fill_try(fill, secs[i].fill_arg, lo - dir[i].off, hi - lo, to)?;
                            crc[i] = sift_r3_pf_crc_comp(crc[i], to.cast(), (hi - lo) as usize);
                        } else {
                            sift_pg_base::guard::copy_opt(
                                secs[i].data.cast::<u8>().add((lo - dir[i].off) as usize),
                                to.cast::<u8>(),
                                (hi - lo) as usize,
                            );
                        }
                    }
                    sift_r3_pf_page_set_used(pg, n as u32);
                    if fresh {
                        sift_r3_pf_bulk_run_write_try(run, blk, pg)?;
                    }
                    g += 1;
                }
                if g >= npages {
                    break;
                }
            }
            bulk_finish_with_point(bw, run, c"sift-part-stream-buffered")?;
            Ok(())
        })();
        drop(_mcxt);
        if let Err(e) = res {
            sift_r3_pf_bulk_abort(bw, run, holdoff);
            return Err(e);
        }
        crate::c::sift_host_free(bw);
        for i in 0..nsec {
            if secs[i].fill.is_some() {
                let fin = sift_r3_pf_crc_fin(crc[i]);
                dir[i].crc32c = if (secs[i].flags & SIFT_SEC_FLAG_NO_CRC) != 0 { 0 } else { fin };
            }
        }
        Ok(())
    }
}

pub(crate) fn part_write_header_page_impl(
    rel: *mut HostRel,
    hdr_blk: u32,
    hdr_ver: u16,
    pin: &CPartIn,
    secs: *const CSecInput,
    dir: *mut CSecDirEntry,
    nsec: c_int,
    stream_bytes: u64,
    ext: *const CExtent,
    ninline: u32,
    total_extents: u32,
    extlist: u32,
    inline_bytes: u32,
    inline_stream: bool,
) -> Result<(), SiftError> {
    let mut img = [0u64; BLCKSZ / 8];
    let page = img.as_mut_ptr().cast::<c_char>();
    let fixed =
        core::mem::size_of::<CPartHeaderData>() as u32 + (nsec as u32) * core::mem::size_of::<CSecDirEntry>() as u32;
    unsafe {
        sift_r3_pf_page_init_part(page, SIFT_PT_PARTHDR as u16, pin.part_gen, pin.part_id);
        let pdata = sift_r3_pf_page_data(page);
        let h = &mut *pdata.cast::<CPartHeaderData>();
        init_part_hdr(
            h,
            pin,
            hdr_ver,
            nsec,
            stream_bytes,
            ninline,
            total_extents,
            extlist,
            inline_bytes,
            inline_stream,
        );
        if ninline > 0 {
            sift_pg_base::guard::copy_opt(
                ext.cast::<u8>(),
                pdata.add(h.extents_off as usize).cast::<u8>(),
                (ninline as usize) * core::mem::size_of::<CExtent>(),
            );
        }
        for (i, s) in sift_pg_base::guard::opt_slice(secs, nsec.max(0) as usize).iter().enumerate() {
            if !s.inline_in_header {
                continue;
            }
            let d = &mut *dir.add(i);
            d.off += h.inline_meta_off as u64;
            let dst = pdata.add(d.off as usize);
            if let Some(fill) = s.fill {
                sift_r3_pf_call_fill_try(fill, s.fill_arg, 0, s.len, dst)?;
                if (s.flags & SIFT_SEC_FLAG_NO_CRC) == 0 {
                    d.crc32c = sift_r3_part_crc32c(dst.cast(), s.len as usize);
                }
            } else if s.len > 0 {
                sift_pg_base::guard::copy_opt(s.data.cast::<u8>(), dst.cast::<u8>(), s.len as usize);
            }
        }
        sift_pg_base::guard::copy_opt(
            dir.cast::<u8>(),
            pdata.add(h.secdir_off as usize).cast::<u8>(),
            (nsec.max(0) as usize) * core::mem::size_of::<CSecDirEntry>(),
        );
        sift_r3_pf_page_set_used(page, fixed + ninline * core::mem::size_of::<CExtent>() as u32 + inline_bytes);
        sift_r3_pf_page_seal(page);
        sift_r3_pf_write_hdr_xlog_try(rel, hdr_blk, page)?;
    }
    Ok(())
}
pub(crate) fn part_write_version_impl(rel: *mut HostRel, fmt21_flags: u32) -> Result<u16, SiftError> {
    if !rel.is_null() {
        let minor = unsafe { sift_r3_pf_meta_minor_try(rel)? };
        if minor >= SIFT_F2_FMT_2_4 {
            return Ok(SIFT_PARTHDR_VERSION_2_4);
        }
        if minor >= SIFT_F2_FMT_2_3 {
            return Ok(SIFT_PARTHDR_VERSION_2_3);
        }
        if minor >= SIFT_F2_FMT_2_1 {
            return Ok(SIFT_PARTHDR_VERSION_2_1);
        }
    }
    Ok(if fmt21_flags != 0 { SIFT_PARTHDR_VERSION_2_1 } else { SIFT_PARTHDR_VERSION_2_0 })
}
pub(crate) fn part_admit_impl(
    rel: *mut HostRel,
    pin: &mut CPartIn,
    pages: u64,
    ninline: u32,
) -> Result<bool, SiftError> {
    unsafe {
        if pin.admission.is_null() {
            return Ok(true);
        }
        let cost = sift_r3_pf_part_write_cost_try(rel, pages, ninline);
        let mut ok = false;
        sift_r3_pf_admission_accept_try(rel, pin.admission, cost, &mut ok)?;
        if !ok {
            return Ok(false);
        }
        pin.part_gen = sift_r3_pf_manifest_new_gen_try(rel)?;
        Ok(true)
    }
}
/// Names the index in an error about a newer format.
fn name_index(rel: *mut HostRel, found: SiftError) -> SiftError {
    let SiftErrorKind::Unsupported { msg } = found.kind() else { return found };
    let msg = format!("sift index \"{}\": {msg}", relname_str(rel));
    SiftError::new(SiftErrorKind::Unsupported { msg }).with_detail(found.detail()).with_hint(found.hint())
}

/// Keeps an open part in the current memory context, in the form the C code reads.
/// `remote` is the object that stores the part, or null when the relation does.
unsafe fn keep_part(rel: *mut HostRel, header: &PartHeader, remote: *mut c_void) -> Result<*mut CSiftPart, SiftError> {
    let hdr = header.hdr;
    let starts = header.extents.iter().scan(0, |next, run| Some(mem::replace(next, *next + u64::from(run.nblocks))));
    let payload = pg_dup_array(&header.payload)?;
    // SAFETY: every duplicated array lives in the current memory context for the part's lifetime.
    let part = pg_dup_array(&[unsafe {
        CSiftPart::from_parts(sift_pg_col::host::types::CSiftPartParts {
            hdr,
            secdir: payload.wrapping_add(hdr.secdir_off as usize).cast(),
            extents: pg_dup_array(&header.extents)?,
            pagestart: pg_dup_array(&starts.collect::<Vec<u64>>())?,
            header_blk: header.block,
            extlist_pages: pg_dup_slice(&header.extlist_pages)?,
            nextlist_pages: header.extlist_pages.len() as c_int,
            inline_payload: payload.cast(),
            inline_len: header.payload.len() as u32,
            is_packed: header.pack_slot.is_some(),
            pack_slot: header.pack_slot.unwrap_or(0),
            remote,
            ..sift_pg_col::host::types::CSiftPartParts::new_zeroed()
        })
    }?])?;
    if remote.is_null() && hdr.fmt21_flags & SIFT_PART_F21_WIDE != 0 {
        // SAFETY: the part was filled above, and the caller keeps the relation open.
        unsafe { sift_r3_wide_open(rel, part, (&raw mut (*part).wide).cast())? };
    }
    Ok(part)
}

unsafe fn open_part(rel: *mut HostRel, at: PartAt) -> Result<*mut CSiftPart, SiftError> {
    // SAFETY: the caller keeps the relation open.
    unsafe {
        let header = PartHeader::open(&f2_pages(rel), at).map_err(|found| name_index(rel, found))?;
        keep_part(rel, &header, ptr::null_mut())
    }
}
fn add_piece(ext: *mut CExtent, next: &mut c_int, start: u32, nblocks: u32) {
    unsafe {
        let pieces = sift_pg_base::guard::opt_slice_mut(ext, *next as usize);
        if let Some(prev) = pieces.last_mut()
            && prev.start + prev.nblocks == start
        {
            prev.nblocks += nblocks;
            return;
        }
        ext.add(*next as usize).write(CExtent { start, nblocks });
        *next += 1;
    }
}
pub mod format_exports;
pub use format_exports::*;
