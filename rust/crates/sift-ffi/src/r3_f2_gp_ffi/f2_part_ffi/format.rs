//! Live C-ABI cutover replacing `src/col/f2/part/format.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::{CExtent, CPartDesc};
use crate::r3_f2_gp_ffi::f2_part_ffi::dyn_part::dyn_part_build_sec_impl;
use crate::r3_f2_gp_ffi::f2_part_ffi::format_abi::*;
use crate::r3_f2_gp_ffi::f2_part_ffi::wide_write::{sift_wide_should_write, wide_write_impl};
use crate::r3_f2_gp_ffi::f2_part_ffi::{
    CSecDirEntry, CWideMeta, SIFT_PAGE_PAYLOAD, SIFT_PART_FLAG_INLINE_STREAM,
    SIFT_SEC_FLAG_BLOCKED, SIFT_SEC_FLAG_COMPRESSED, SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_NO_CRC,
    part_extents, part_extlist_pages, part_header_blk, part_nextlist_pages, part_part_gen,
    part_part_id, part_total_extents, sift_r3_part_crc32c,
};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};

pub(crate) unsafe fn bulk_finish_with_point(
    bw: *mut c_void,
    run: *mut c_void,
    point_name: &CStr,
) -> Result<(), SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if unsafe { sift_r3_pf_bulk_n(bw) } > 0 {
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { sift_r3_pf_point_hit_try(point_name.as_ptr(), eb) }
        })?;
    }
    crate::guard::host_try(|eb| {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_pf_bulk_finish_try(bw, run, eb) }
    })
}
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{
    CPartAdmission, CPartIn, CSecInput, CTidIndexEntry, SEC_AGG_TOTALS, SEC_COL_STATS,
    SEC_DERIVED_LIST, SEC_DICTS, SEC_GRANULE_DIR, SEC_GRANULE_TSTRIDE, SEC_KEY_MARKS, SEC_KLL,
    SEC_MERGEABLE_STATS, SEC_POINT, SEC_PREAGG, SEC_RANGE_ZONES, SEC_SCHEMA, SEC_SCHEMA_DEFAULTS,
    SEC_SKIP_INDEX, SEC_TID_INDEX, SEC_TID_OFFSETS, SEC_UNIQUE_FILTER, SEC_VARIANT_EXC,
};
use crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_ctx_delete;
use crate::r3_f2_gp_ffi::{
    corrupt_err, err_from_buf, invalid_err, limit_err, maxalign_u64, range_within, scope_alloc,
    scope_free, unsupported_err,
};

#[inline]
fn relname_str(rel: *mut c_void) -> String {
    if rel.is_null() {
        return String::new();
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let p = unsafe { sift_r3_pf_relname(rel) };
    if p.is_null() {
        String::new()
    } else {
        // SAFETY: caller guarantees a valid NUL-terminated C string pointer.
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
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
            | crate::r3_f2_gp_ffi::f2_part_ffi::SEC_WIDE_STREAMS
            | SEC_DYN_JSONB
            | SEC_PREAGG
            | SEC_POINT
            | SEC_SKIP_INDEX
            | SEC_KLL
            | SEC_KEY_MARKS
            | SEC_COL_STATS
            | SEC_MERGEABLE_STATS
            | SEC_SCHEMA_DEFAULTS
            | crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::SEC_ZONES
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
    SIFT_INLINE_EXTENT_RESERVE.min(payload_pages(stream) * core::mem::size_of::<CExtent>() as u64)
}

#[allow(clippy::too_many_arguments)]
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
    let inline_meta_off = if inline_bytes > 0 {
        extents_off + ninline * core::mem::size_of::<CExtent>() as u32
    } else {
        0
    };
    h.magic = SIFT_PARTHDR_MAGIC;
    h.version = version;
    h.nsec = nsec as u16;
    h._pad0 = 0;
    h.flags = pin.flags
        | if inline_stream {
            SIFT_PART_FLAG_INLINE_STREAM
        } else {
            0
        };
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
    let mut tmin = u64::MAX;
    let mut tmax = 0u64;
    for i in 0..pin.nsections as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s = unsafe { &*pin.sections.add(i) };
        if s.tag != SEC_TID_INDEX {
            continue;
        }
        let tix = s.data.cast::<CTidIndexEntry>();
        let cnt = (s.len / core::mem::size_of::<CTidIndexEntry>() as u64) as usize;
        for g in 0..cnt {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let e = unsafe { &*tix.add(g) };
            tmin = tmin.min(e.tid_min);
            tmax = tmax.max(e.tid_max);
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *pd_tid_min_mut(d) = tmin;
        *pd_tid_max_mut(d) = tmax;
    }
}

fn write_stream_impl(
    rel: *mut c_void,
    pin: &CPartIn,
    secs: &[CSecInput],
    dir: &mut [CSecDirEntry],
    stream_bytes: u64,
    ext: *const CExtent,
    next: c_int,
    pre_extended: bool,
) -> Result<(), SiftError> {
    let nsec = secs.len();
    let npages = payload_pages(stream_bytes);
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let mut crc = vec![unsafe { sift_r3_pf_crc_init() }; nsec.max(1)];
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let holdoff = unsafe { sift_r3_pf_holdoff_count() };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let cx = unsafe { sift_r3_mcxt_current() };
    let mut bw = ptr::null_mut();
    let mut run = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rc = unsafe {
        sift_r3_pf_bulk_open_try(
            rel,
            ext,
            next,
            pre_extended,
            pin.bulk_tail,
            &mut bw,
            &mut run,
            &mut eb,
        )
    };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    let res = (|| -> Result<(), SiftError> {
        let mut g = 0u64;
        for e in 0..next as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let ex = unsafe { *ext.add(e) };
            for b in 0..ex.nblocks {
                if g >= npages {
                    break;
                }
                let blk = ex.start + b;
                let mut fresh = false;
                let mut pg = ptr::null_mut();
                let rc =
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_pf_bulk_page_try(bw, run, blk, &mut fresh, &mut pg, &mut eb) };
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
                let from = payload_bytes(g);
                let n = (stream_bytes - from).min(SIFT_PAGE_PAYLOAD as u64);
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_pf_page_init_part(pg, SIFT_PT_DATA, pin.part_gen, pin.part_id);
                    let pdata = sift_r3_pf_page_data(pg);
                    ptr::write_bytes(pdata.cast::<u8>(), 0, n as usize);
                    for i in 0..nsec {
                        let lo = from.max(dir[i].off);
                        let hi = (from + n).min(dir[i].off + secs[i].len);
                        if secs[i].inline_in_header || lo >= hi {
                            continue;
                        }
                        let to = pdata.add((lo - from) as usize);
                        if let Some(fill) = secs[i].fill {
                            let rc = sift_r3_pf_call_fill_try(
                                fill,
                                secs[i].fill_arg,
                                lo - dir[i].off,
                                hi - lo,
                                to,
                                &mut eb,
                            );
                            if rc != SiftStatus::Ok {
                                return Err(err_from_buf(rc, &eb));
                            }
                            crc[i] = sift_r3_pf_crc_comp(crc[i], to.cast(), (hi - lo) as usize);
                        } else {
                            ptr::copy_nonoverlapping(
                                secs[i].data.cast::<u8>().add((lo - dir[i].off) as usize),
                                to.cast::<u8>(),
                                (hi - lo) as usize,
                            );
                        }
                    }
                    sift_r3_pf_page_set_used(pg, n as u32);
                }
                if fresh {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    let rc = unsafe { sift_r3_pf_bulk_run_write_try(run, blk, pg, &mut eb) };
                    if rc != SiftStatus::Ok {
                        return Err(err_from_buf(rc, &eb));
                    }
                }
                g += 1;
            }
            if g >= npages {
                break;
            }
        }
        // SAFETY: finishes bulk writer and triggers point hook when buffered.
        unsafe { bulk_finish_with_point(bw, run, c"sift-part-stream-buffered")? };
        Ok(())
    })();
    if let Err(e) = res {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_r3_mcxt_switch(cx);
            sift_r3_pf_bulk_abort(bw, run, holdoff);
        }
        return Err(e);
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { crate::c_host::sift_host_free(bw) };
    for i in 0..nsec {
        if secs[i].fill.is_some() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let fin = unsafe { sift_r3_pf_crc_fin(crc[i]) };
            dir[i].crc32c = if (secs[i].flags & SIFT_SEC_FLAG_NO_CRC) != 0 {
                0
            } else {
                fin
            };
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn part_write_header_page_impl(
    rel: *mut c_void,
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
    let fixed = core::mem::size_of::<CPartHeaderData>() as u32
        + (nsec as u32) * core::mem::size_of::<CSecDirEntry>() as u32;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_r3_pf_page_init_part(page, SIFT_PT_PARTHDR, pin.part_gen, pin.part_id);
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
            ptr::copy_nonoverlapping(
                ext.cast::<u8>(),
                pdata.add(h.extents_off as usize).cast::<u8>(),
                (ninline as usize) * core::mem::size_of::<CExtent>(),
            );
        }
        for i in 0..nsec as usize {
            let s = &*secs.add(i);
            if !s.inline_in_header {
                continue;
            }
            let d = &mut *dir.add(i);
            d.off += h.inline_meta_off as u64;
            let dst = pdata.add(d.off as usize);
            if let Some(fill) = s.fill {
                let rc = sift_r3_pf_call_fill_try(fill, s.fill_arg, 0, s.len, dst, &mut eb);
                if rc != SiftStatus::Ok {
                    return Err(err_from_buf(rc, &eb));
                }
                if (s.flags & SIFT_SEC_FLAG_NO_CRC) == 0 {
                    d.crc32c = sift_r3_part_crc32c(dst.cast(), s.len as usize);
                }
            } else if s.len > 0 {
                ptr::copy_nonoverlapping(s.data.cast::<u8>(), dst.cast::<u8>(), s.len as usize);
            }
        }
        ptr::copy_nonoverlapping(
            dir.cast::<u8>(),
            pdata.add(h.secdir_off as usize).cast::<u8>(),
            (nsec as usize) * core::mem::size_of::<CSecDirEntry>(),
        );
        sift_r3_pf_page_set_used(
            page,
            fixed + ninline * core::mem::size_of::<CExtent>() as u32 + inline_bytes,
        );
        sift_r3_pf_page_seal(page);
        let rc = sift_r3_pf_write_hdr_xlog_try(rel, hdr_blk, page, &mut eb);
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
    }
    Ok(())
}

pub(crate) fn part_write_version_impl(
    rel: *mut c_void,
    fmt21_flags: u32,
) -> Result<u16, SiftError> {
    if !rel.is_null() {
        let mut minor = 0u16;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_pf_meta_minor_try(rel, &mut minor, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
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
    Ok(if fmt21_flags != 0 {
        SIFT_PARTHDR_VERSION_2_1
    } else {
        SIFT_PARTHDR_VERSION_2_0
    })
}

pub(crate) fn part_admit_impl(
    rel: *mut c_void,
    pin: &mut CPartIn,
    pages: u64,
    ninline: u32,
) -> Result<bool, SiftError> {
    if pin.admission.is_null() {
        return Ok(true);
    }
    let mut cost = 0u64;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_pf_part_write_cost_try(rel, pages, ninline, &mut cost, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    let mut ok = false;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_pf_admission_accept_try(rel, pin.admission, cost, &mut ok, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    if !ok {
        return Ok(false);
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_pf_manifest_new_gen_try(rel, &mut pin.part_gen, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    Ok(true)
}

fn parse_part_impl(
    rel: *mut c_void,
    payload: *mut c_char,
    used: u32,
    header_blk: u32,
    part_gen: u64,
    part_id: u32,
    remote: bool,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let h = unsafe { &*payload.cast::<CPartHeaderData>() };
    if (used as usize) < core::mem::size_of::<CPartHeaderData>() || h.magic != SIFT_PARTHDR_MAGIC {
        return Err(corrupt_err(format!(
            "Block {header_blk}: the header of the part has the wrong magic."
        )));
    }
    if h.version < SIFT_PARTHDR_VERSION_2_0 || h.version > SIFT_PARTHDR_VERSION_2_4 {
        let rn = relname_str(rel);
        return Err(unsupported_err(
            format!(
                "sift index \"{rn}\": part {part_gen} has header version {}, this build reads {}..{}",
                h.version, SIFT_PARTHDR_VERSION_2_0, SIFT_PARTHDR_VERSION_2_4
            ),
            "Upgrade pg_sift, or REINDEX the index with this version.",
        ));
    }
    if (h.fmt21_flags & !SIFT_PART_F21_KNOWN_MASK) != 0 {
        let rn = relname_str(rel);
        return Err(unsupported_err(
            format!(
                "sift index \"{rn}\": part {part_gen} needs Format 2.1 feature bits 0x{:x} this build does not know",
                h.fmt21_flags & !SIFT_PART_F21_KNOWN_MASK
            ),
            "Install the pg_sift release that wrote the index.",
        ));
    }
    if h.version == SIFT_PARTHDR_VERSION_2_0 && h.fmt21_flags != 0 {
        return Err(corrupt_err(format!(
            "Block {header_blk}: Format 2.0 part carries non-zero fmt21_flags 0x{:x}.",
            h.fmt21_flags
        )));
    }
    let hdr_sz = core::mem::size_of::<CPartHeaderData>() as u32;
    let sec_sz = core::mem::size_of::<CSecDirEntry>() as u32;
    let ext_sz = core::mem::size_of::<CExtent>() as u32;
    if h.part_gen != part_gen
        || h.part_id != part_id
        || h.secdir_off != hdr_sz
        || h.extents_off != h.secdir_off + (h.nsec as u32) * sec_sz
        || h.ninline_extents > h.total_extents
        || h.extents_off + h.ninline_extents * ext_sz > used
        || !range_within(
            h.inline_meta_off as u64,
            h.inline_meta_len as u64,
            used as u64,
        )
        || (h.total_extents > h.ninline_extents) != (h.extlist_blk != INVALID_BLOCK_NUMBER)
        || (remote && h.total_extents != 0)
        || (!remote && (h.fmt21_flags & SIFT_PART_F21_WIDE) != 0 && h.total_extents == 0)
        || ((h.flags & SIFT_PART_FLAG_INLINE_STREAM) != 0
            && (h.total_extents != 0 || h.stream_bytes != 0))
    {
        return Err(corrupt_err(format!(
            "Block {header_blk}: the header of the part is inconsistent."
        )));
    }
    let p = scope_alloc(SIZEOF_SIFT_PART, true)?;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let secdir = unsafe { payload.add(h.secdir_off as usize).cast::<CSecDirEntry>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *part_hdr_mut(p) = *h;
        *part_header_blk_mut(p) = header_blk;
        *part_inline_payload_mut(p) = payload;
        *part_inline_len_mut(p) = used;
        *part_secdir_mut(p) = secdir;
    }
    for i in 0..h.nsec as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s = unsafe { &*secdir.add(i) };
        let inl = (s.flags & SIFT_SEC_FLAG_INLINE) != 0;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if i > 0 && s.tag <= unsafe { (*secdir.add(i - 1)).tag } {
            return Err(corrupt_err(format!(
                "The sections of the part are not in strict tag order at 0x{:04x}.",
                s.tag
            )));
        }
        if (s.flags & !SIFT_SEC_FLAG_KNOWN_MASK) != 0 {
            let rn = relname_str(rel);
            return Err(unsupported_err(
                format!(
                    "sift index \"{rn}\": part {part_gen} section 0x{:04x} uses unknown flags 0x{:x}",
                    s.tag, s.flags
                ),
                "Install the pg_sift release that wrote the index.",
            ));
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if !unsafe { sift_r3_pf_section_known(s.tag) } && (s.flags & SIFT_SEC_FLAG_REQUIRED) != 0 {
            let rn = relname_str(rel);
            return Err(unsupported_err(
                format!(
                    "sift index \"{rn}\": part {part_gen} has a required section 0x{:04x} this pg_sift does not know",
                    s.tag
                ),
                "Install the pg_sift release that wrote the index.",
            ));
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if !unsafe { sift_r3_pf_section_flags_allowed(s.tag, s.flags) }
            || ((s.flags & SIFT_SEC_FLAG_COMPRESSED) != 0
                && (h.fmt21_flags & SIFT_PART_F21_SEC_COMP) == 0)
            || ((s.flags & SIFT_SEC_FLAG_BLOCKED) != 0
                && (h.fmt21_flags & SIFT_PART_F24_BLOCKED_SEC) == 0)
        {
            return Err(corrupt_err(format!(
                "Section 0x{:04x} has invalid flags 0x{:x}.",
                s.tag, s.flags
            )));
        }
        let ok_range = if inl {
            s.off >= h.inline_meta_off as u64
                && range_within(
                    s.off - h.inline_meta_off as u64,
                    s.len,
                    h.inline_meta_len as u64,
                )
        } else {
            (h.flags & SIFT_PART_FLAG_INLINE_STREAM) == 0
                && (s.off % 8) == 0
                && range_within(s.off, s.len, h.stream_bytes)
        };
        if !ok_range {
            return Err(corrupt_err(format!(
                "Section 0x{:04x} of the part lies outside its bytes.",
                s.tag
            )));
        }
    }
    let exts = scope_alloc(
        (h.total_extents.max(1) as usize) * core::mem::size_of::<CExtent>(),
        false,
    )?
    .cast::<CExtent>();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *part_extents_mut(p) = exts;
        if h.ninline_extents > 0 {
            ptr::copy_nonoverlapping(
                payload.add(h.extents_off as usize).cast::<u8>(),
                exts.cast::<u8>(),
                (h.ninline_extents as usize) * core::mem::size_of::<CExtent>(),
            );
        }
    }
    let mut eb = SiftErrBuf::zeroed();
    if h.total_extents > h.ninline_extents {
        let mut rest = ptr::null_mut();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let rc = unsafe {
            sift_r3_pf_extlist_read_try(
                rel,
                h.extlist_blk,
                part_gen,
                part_id,
                (h.total_extents - h.ninline_extents) as c_int,
                part_extlist_pages_mut(p),
                part_nextlist_pages_mut(p),
                &mut rest,
                &mut eb,
            )
        };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(
                rest,
                exts.add(h.ninline_extents as usize),
                (h.total_extents - h.ninline_extents) as usize,
            );
        }
    }
    let ps = scope_alloc((h.total_extents.max(1) as usize) * 8, false)?.cast::<u64>();
    let mut pages = 0u64;
    for i in 0..h.total_extents as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *ps.add(i) = pages;
            pages += (*exts.add(i)).nblocks as u64;
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *part_pagestart_mut(p) = ps };
    if !remote && (h.fmt21_flags & SIFT_PART_F21_WIDE) != 0 {
        let mut wp = ptr::null_mut();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_pf_wide_open_try(rel, p, &mut wp, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *part_wide_mut(p) = wp };
    } else if !remote && payload_bytes(pages) < h.stream_bytes {
        return Err(corrupt_err(format!(
            "The extents of the part hold {pages} pages, its stream needs {} bytes.",
            h.stream_bytes
        )));
    }
    Ok(p)
}

fn open_packed_impl(
    rel: *mut c_void,
    page: *const c_char,
    blk: u32,
    part_gen: u64,
    hint: c_int,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let rc =
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_pf_page_expect_try(rel, page, blk, SIFT_PT_PACKED_PART, 0, 0, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let pdata = unsafe { sift_r3_pf_page_data(page.cast_mut()) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let pp = unsafe { &*pdata.cast::<CPackedPageData>() };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let used = unsafe { sift_r3_pf_page_get_used(page) };
    if (used as usize) < core::mem::size_of::<CPackedPageData>()
        || pp.magic != SIFT_PACKED_MAGIC
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        || !unsafe { sift_r3_pf_page_sum_ok(page) }
        || pp.version != SIFT_PACKED_VERSION
        || pp.nslots == 0
        || pp.nslots > SIFT_PACKED_MAX_SLOTS
        || (pp.used_end as u32) > used
    {
        return Err(corrupt_err(format!(
            "Block {blk}: the packed page has the wrong magic, version, slot count or checksum."
        )));
    }
    let mut at: c_int = -1;
    for i in 0..pp.nslots as c_int {
        if (hint < 0 || hint == i) && pp.slots[i as usize].part_gen == part_gen {
            at = i;
            break;
        }
    }
    if at < 0 {
        return Err(corrupt_err(format!(
            "Block {blk}: the packed page has no slot for part {part_gen}."
        )));
    }
    let s = &pp.slots[at as usize];
    if (s.off as usize) < core::mem::size_of::<CPackedPageData>()
        || (s.off % 8) != 0
        || (s.off as u32) + (s.len as u32) > (pp.used_end as u32)
    {
        return Err(corrupt_err(format!(
            "Block {blk}: slot {at} of the packed page lies outside its bytes."
        )));
    }
    let mut len = 0u32;
    let mut payload = ptr::null_mut();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rc = unsafe {
        sift_r3_pf_pack_read_try(
            rel,
            s,
            pdata.add(s.off as usize),
            &mut len,
            &mut payload,
            &mut eb,
        )
    };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    let p = parse_part_impl(rel, payload, len, blk, part_gen, s.part_id, false)?;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if (unsafe { (*part_hdr_mut(p)).flags } & SIFT_PART_FLAG_INLINE_STREAM) == 0 {
        return Err(corrupt_err(format!(
            "Block {blk}: slot {at} of the packed page holds a part with a data page."
        )));
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *part_is_packed_mut(p) = true;
        *part_pack_slot_mut(p) = at as u8;
    }
    Ok(p)
}

fn open_at_impl(
    rel: *mut c_void,
    header_blk: u32,
    part_gen: u64,
    slot_hint: c_int,
) -> Result<*mut c_void, SiftError> {
    let mut img = [0u64; BLCKSZ / 8];
    let page = img.as_mut_ptr().cast::<c_char>();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_pf_blk_copy_try(rel, header_blk, page, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe {
        sift_r3_pf_page_layout_ok(page) && sift_r3_pf_page_opaque_type(page) == SIFT_PT_PACKED_PART
    } {
        return open_packed_impl(rel, page, header_blk, part_gen, slot_hint);
    }
    if slot_hint >= 0 {
        return Err(corrupt_err(format!(
            "Block {header_blk}: the descriptor names a packed slot, the page is not a packed page."
        )));
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rc = unsafe {
        sift_r3_pf_page_expect_try(
            rel,
            page,
            header_blk,
            SIFT_PT_PARTHDR,
            part_gen,
            SIFT_PART_ID_ANY,
            &mut eb,
        )
    };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if !unsafe { sift_r3_pf_page_sum_ok(page) } {
        return Err(corrupt_err(format!(
            "Block {header_blk}: the header of the part has the wrong checksum."
        )));
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let used = unsafe { sift_r3_pf_page_get_used(page) };
    let payload = scope_alloc((used as usize).max(1), false)?.cast::<c_char>();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::copy_nonoverlapping(
            sift_r3_pf_page_data(page).cast::<u8>(),
            payload.cast::<u8>(),
            used as usize,
        );
    }
    parse_part_impl(
        rel,
        payload,
        used,
        header_blk,
        part_gen,
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_pf_page_opaque_part_id(page) },
        false,
    )
}

fn add_piece(ext: *mut CExtent, next: &mut c_int, start: u32, nblocks: u32) {
    if *next > 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let prev = unsafe { &mut *ext.add((*next - 1) as usize) };
        if prev.start + prev.nblocks == start {
            prev.nblocks += nblocks;
            return;
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *ext.add(*next as usize) = CExtent { start, nblocks } };
    *next += 1;
}

#[path = "format_exports/mod.rs"]
pub mod format_exports;
#[allow(unused_imports)]
pub use format_exports::*;
