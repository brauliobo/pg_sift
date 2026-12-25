//! Live C-ABI cutover for `src/table/f2/col_delta/{xlog,cddir_xlog}.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2_fsm_manifest_ffi::pg_io::{
    CSiftXlog, sift_f2_pg_buf_blkno, sift_f2_pg_buf_page, sift_f2_pg_rel_needs_wal,
    sift_f2_pg_xlog_finish_try, sift_f2_pg_xlog_register_try, sift_f2_pg_xlog_start_try,
};
use crate::ffi_guard;
use crate::guard::host_try;
use crate::r3_tbl2_ffi::cd_compact::{CSiftColDeltaBatch, CSiftColDeltaEntryHdr};
use crate::r3_tbl2_ffi::pg_leaf::cd_helpers::{sift_rs_cddir_apply_both, sift_rs_cdxl_apply};
use crate::r3_tbl2_ffi::{err_from_buf, pg_alloc_in};

const SIFT_CDDIR_MAX_ENTRIES: u16 = 250;
const SIFT_XL_CDDIR_NEW_PAGE: u16 = 1 << 0;
const SIFT_XL_CDDIR_HAS_TAIL: u16 = 1 << 1;
const SIFT_XL_CDDIR_PREFIX: u16 = 1 << 7;
const SIFT_XL_CDDIR_V2_COV: u16 = 1 << 8;
const SIFT_XL_CDDIR_KNOWN: u16 = 0x01FF;

/// C-ABI mirror of `SiftXlCdAppend` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftXlCdAppend {
    pub nbytes: u32,
    pub nentries: u16,
    pub page_flags: u16,
    pub dir_flags: u16,
    pub pad: u16,
    pub granule_lo: u32,
    pub granule_hi: u32,
    pub pad2: u32,
    pub part_gen: u64,
    pub min_xid: u64,
    pub max_xid: u64,
    pub part_gen_bloom: u64,
    pub attnum_bloom: u64,
    pub tid_bloom: u64,
}

const _: () = assert!(size_of::<CSiftXlCdAppend>() == 72);

/// C-ABI mirror of `SiftXlCddirAppend` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftXlCddirAppend {
    pub min_xid: u64,
    pub max_xid: u64,
    pub prev_total_delta_pages: u32,
    pub nentries: u16,
    pub flags: u16,
}

const _: () = assert!(size_of::<CSiftXlCddirAppend>() == 24);

/// C-ABI mirror of `SiftXlCddirNewHdr` (24 bytes; legacy prefix-less = 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftXlCddirNewHdr {
    pub page_gen: u64,
    pub part_id: u32,
    pub next_dir_blk: u32,
    pub prefix: u64,
}

const _: () = assert!(core::mem::offset_of!(CSiftXlCddirNewHdr, prefix) == 16);

/// C-ABI mirror of `SiftColDeltaAnchor` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaAnchor {
    pub magic: u32,
    pub version: u16,
    pub npages: u16,
    pub delta_head_blkno: u32,
    pub flags: u16,
    pub pad: u16,
    pub min_xid: u64,
    pub max_xid: u64,
}

const _: () = assert!(size_of::<CSiftColDeltaAnchor>() == 32);

use crate::r3_tbl2_ffi::pg_leaf::cd_disk::{
    cdxl_check_try as sift_r3_cdxl_check_try, cdxl_damage_try as sift_r3_cdxl_damage_try,
    cdxl_part_gen_at as sift_r3_cdxl_part_gen_at,
};

unsafe extern "C" {
    fn sift_r3_cdxl_append_try(
        rel: *mut c_void,
        buf: c_int,
        dbuf: c_int,
        b: *const CSiftColDeltaBatch,
        rec: *const CSiftXlCdAppend,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_cdxl_rec_info(
        r: *mut c_void,
        is_single_out: *mut bool,
        data_out: *mut *const u8,
        len_out: *mut u32,
    );
    fn sift_r3_cdxl_redo_apply_try(
        r: *mut c_void,
        single: bool,
        xid: u64,
        single_rec: *const u8,
        b: *const CSiftColDeltaBatch,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_cdxl_cddir_append_try(
        rel: *mut c_void,
        dbuf: c_int,
        tbuf: c_int,
        rec: *const CSiftXlCddirAppend,
        newhdr: *const CSiftXlCddirNewHdr,
        ents: *const c_void,
        cov: *const c_void,
        ncov: u32,
        part_id_out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_part_append_counter(
        loc: *const sift_abi::ffi::CRelFileLocator,
        part_id: u32,
    ) -> *mut core::sync::atomic::AtomicU64;
    fn sift_part_cd_append_counter(
        loc: *const sift_abi::ffi::CRelFileLocator,
        part_id: u32,
    ) -> *mut core::sync::atomic::AtomicU64;
    fn sift_r3_cdxl_cddir_redo_apply_try(
        r: *mut c_void,
        rec: *const CSiftXlCddirAppend,
        newhdr: *const CSiftXlCddirNewHdr,
        ents: *const c_void,
        cov: *const c_void,
        ncov: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

fn raise_damage(msg: &str) -> sift_host::SiftError {
    let c_msg = CString::new(msg).unwrap_or_default();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: captures `SIFT_DAMAGE_OTHER_DATA` inside `SIFT_HOST_TRY`.
    let st = unsafe { sift_r3_cdxl_damage_try(c_msg.as_ptr(), &mut eb) };
    err_from_buf(st, &eb)
}

/// Entrypoint for `sift_col_delta_xlog_append`.
///
/// # Safety
/// `rel`, `b`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_col_delta_xlog_append(
    rel: *mut c_void,
    buf: c_int,
    dbuf: c_int,
    b_ptr: *const CSiftColDeltaBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut flags = 0u8;
        unsafe {
            crate::r3_tbl2_ffi::pg_leaf::sift_f2_pg_rel_info(
                rel,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut flags,
            );
        }
        if unsafe { sift_f2_pg_rel_needs_wal(rel) } && (flags & 32) == 0 {
            let mut x = CSiftXlog::default();
            host_try(|eb| unsafe { sift_f2_pg_xlog_start_try(rel, &mut x, eb) })?;
            let (mut p0, mut p1) = (ptr::null_mut(), ptr::null_mut());
            host_try(|eb| unsafe { sift_f2_pg_xlog_register_try(&mut x, buf, 0, &mut p0, eb) })?;
            if dbuf != 0 {
                host_try(|eb| unsafe {
                    sift_f2_pg_xlog_register_try(&mut x, dbuf, 0, &mut p1, eb)
                })?;
            }
            unsafe { sift_rs_cdxl_apply(p0.cast(), p1.cast(), b_ptr) };
            host_try(|eb| unsafe { sift_f2_pg_xlog_finish_try(&mut x, eb) })?;
            return Ok(());
        }
        // SAFETY: `b_ptr` is valid non-null pointer.
        let b = unsafe { &*b_ptr };
        let rec = CSiftXlCdAppend {
            nbytes: b.nbytes,
            nentries: b.nentries,
            page_flags: b.page_flags,
            dir_flags: b.dir_flags,
            pad: 0,
            granule_lo: b.granule_lo,
            granule_hi: b.granule_hi,
            pad2: 0,
            part_gen: b.part_gen,
            min_xid: b.min_xid,
            max_xid: b.max_xid,
            part_gen_bloom: b.part_gen_bloom,
            attnum_bloom: b.attnum_bloom,
            tid_bloom: b.tid_bloom,
        };
        crate::guard::host_try(|eb| {
            // SAFETY: host callback performs critical-section WAL insert inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_cdxl_append_try(rel, buf, dbuf, b_ptr, &rec, eb) }
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_append_redo`.
///
/// # Safety
/// `r` and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_col_delta_append_redo(
    r: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut single = false;
        let mut data: *const u8 = ptr::null();
        let mut len = 0u32;
        // SAFETY: extracts WAL record info from `XLogReaderState`.
        unsafe { sift_r3_cdxl_rec_info(r, &mut single, &mut data, &mut len) };
        if single {
            let min_len = (size_of::<u64>() + size_of::<CSiftColDeltaEntryHdr>()) as u32;
            if len < min_len {
                return Err(raise_damage(&format!(
                    "sift single column delta append record of {len} bytes"
                )));
            }
            // SAFETY: `len >= 8 + 32`.
            let xid = unsafe { ptr::read_unaligned(data.cast::<u64>()) };
            // SAFETY: `data + 8` has `len - 8` bytes.
            let rec_ptr = unsafe { data.add(size_of::<u64>()) };
            // SAFETY: reads 32-byte entry header.
            let h = unsafe { ptr::read_unaligned(rec_ptr.cast::<CSiftColDeltaEntryHdr>()) };
            let payload_ok = u32::from(h.rec_bytes) == len - (size_of::<u64>() as u32) && {
                // SAFETY: validates single record payload with length `h.rec_bytes`.
                unsafe {
                    crate::r3_f2_fm_ffi::col_delta_core::sift_col_delta_rec_check(
                        rec_ptr,
                        u32::from(h.rec_bytes),
                    )
                    .is_null()
                }
            };
            if !payload_ok {
                return Err(raise_damage(
                    "sift single column delta append record with invalid payload",
                ));
            }
            // SAFETY: host callback replays page buffers inside `SIFT_HOST_TRY`.
            host_try(|eb| unsafe {
                sift_r3_cdxl_redo_apply_try(r, true, xid, rec_ptr, ptr::null(), eb)
            })?;
            return Ok(());
        }
        if (len as usize) < size_of::<CSiftXlCdAppend>() {
            return Err(raise_damage(&format!(
                "sift column delta append record of {len} bytes"
            )));
        }
        // SAFETY: `len >= size_of::<CSiftXlCdAppend>()`.
        let rec = unsafe { ptr::read_unaligned(data.cast::<CSiftXlCdAppend>()) };
        if (len as usize) != size_of::<CSiftXlCdAppend>() + (rec.nbytes as usize) {
            return Err(raise_damage(&format!(
                "sift column delta append record of {len} bytes"
            )));
        }
        let b = CSiftColDeltaBatch {
            // SAFETY: payload immediately follows `CSiftXlCdAppend`.
            bytes: unsafe { data.add(size_of::<CSiftXlCdAppend>()) }.cast_mut(),
            nbytes: rec.nbytes,
            cap: 0,
            nentries: rec.nentries,
            page_flags: rec.page_flags,
            dir_flags: rec.dir_flags,
            part_gen: rec.part_gen,
            granule_lo: rec.granule_lo,
            granule_hi: rec.granule_hi,
            min_xid: rec.min_xid,
            max_xid: rec.max_xid,
            part_gen_bloom: rec.part_gen_bloom,
            attnum_bloom: rec.attnum_bloom,
            tid_bloom: rec.tid_bloom,
        };
        // SAFETY: host callback replays page buffers inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_cdxl_redo_apply_try(r, false, 0, ptr::null(), &b, eb) })?;
        Ok(())
    })
}

/// Formats WAL description for `SIFT_XLOG_CD_APPEND` / `SIFT_XLOG_CD_APPEND_ONE`.
///
/// # Safety
/// `buf` and `r` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_append_desc(buf: *mut c_void, r: *mut c_void) {
    let mut single = false;
    let mut data: *const u8 = ptr::null();
    let mut len = 0u32;
    // SAFETY: extracts WAL record info from `XLogReaderState`.
    unsafe { sift_r3_cdxl_rec_info(r, &mut single, &mut data, &mut len) };
    let msg = if single {
        let payload = (len as usize).saturating_sub(size_of::<u64>());
        format!("bytes {payload} entries 1")
    } else if (len as usize) < size_of::<CSiftXlCdAppend>() {
        format!("short record of {len} bytes")
    } else {
        // SAFETY: `len >= size_of::<CSiftXlCdAppend>()`.
        let rec = unsafe { ptr::read_unaligned(data.cast::<CSiftXlCdAppend>()) };
        format!(
            "bytes {} entries {} part_gen {} granules {}-{} flags 0x{:04X} dir_flags 0x{:04X}",
            rec.nbytes,
            rec.nentries,
            rec.part_gen,
            rec.granule_lo,
            rec.granule_hi,
            rec.page_flags,
            rec.dir_flags
        )
    };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: appends formatted slice to PG `StringInfo` inside `SIFT_HOST_TRY`.
    let _ = unsafe {
        crate::c_host::sift_host_stringinfo_append(buf, msg.as_ptr(), msg.len(), &mut eb)
    };
}

/// Entrypoint for `sift_cddir_xlog_append`.
///
/// # Safety
/// All pointers must match `sift_cddir_xlog_append` ABI.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_cddir_xlog_append(
    rel: *mut c_void,
    dbuf: c_int,
    tbuf: c_int,
    rec: *const CSiftXlCddirAppend,
    newhdr: *const CSiftXlCddirNewHdr,
    ents: *const c_void,
    cov: *const c_void,
    ncov: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut loc = sift_abi::ffi::CRelFileLocator::default();
        let mut flags = 0u8;
        unsafe {
            crate::r3_tbl2_ffi::pg_leaf::sift_f2_pg_rel_info(
                rel,
                &mut loc,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut flags,
            );
        }
        let rec_ref = unsafe { &*rec };
        let is_new = (rec_ref.flags & SIFT_XL_CDDIR_NEW_PAGE) != 0;
        let has_tail = (rec_ref.flags & SIFT_XL_CDDIR_HAS_TAIL) != 0;
        let pid = if has_tail {
            let tpg = unsafe { sift_f2_pg_buf_page(tbuf) };
            unsafe { *tpg.add(8180).cast::<u32>() }
        } else {
            0
        };
        if unsafe { sift_f2_pg_rel_needs_wal(rel) } && (flags & 32) == 0 {
            let dblk = unsafe { sift_f2_pg_buf_blkno(dbuf) };
            let mut x = CSiftXlog::default();
            host_try(|eb| unsafe { sift_f2_pg_xlog_start_try(rel, &mut x, eb) })?;
            let (mut dp, mut tp) = (ptr::null_mut(), ptr::null_mut());
            host_try(|eb| unsafe {
                sift_f2_pg_xlog_register_try(&mut x, dbuf, if is_new { 1 } else { 0 }, &mut dp, eb)
            })?;
            if has_tail {
                host_try(|eb| unsafe {
                    sift_f2_pg_xlog_register_try(&mut x, tbuf, 0, &mut tp, eb)
                })?;
            }
            unsafe {
                sift_rs_cddir_apply_both(dp, dblk, tp, rec, newhdr, ents.cast(), cov.cast(), ncov)
            };
            host_try(|eb| unsafe { sift_f2_pg_xlog_finish_try(&mut x, eb) })?;
        } else {
            let mut dummy_pid = 0u32;
            crate::guard::host_try(|eb| {
                // SAFETY: host callback performs CDDIR WAL insert inside `SIFT_HOST_TRY`.
                unsafe {
                    sift_r3_cdxl_cddir_append_try(
                        rel,
                        dbuf,
                        tbuf,
                        rec,
                        newhdr,
                        ents,
                        cov,
                        ncov,
                        &mut dummy_pid,
                        eb,
                    )
                }
            })?;
        }
        if has_tail {
            unsafe {
                let c1 = sift_part_append_counter(&loc, pid);
                let c2 = sift_part_cd_append_counter(&loc, pid);
                if !c1.is_null() {
                    (*c1).fetch_add(1, core::sync::atomic::Ordering::SeqCst);
                    (*c2).fetch_add(1, core::sync::atomic::Ordering::SeqCst);
                }
            }
        }
        Ok(())
    })
}

/// Entrypoint for `sift_cddir_xlog_append_redo`.
///
/// # Safety
/// `r` and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_cddir_xlog_append_redo(
    r: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut dummy = false;
        let mut data: *const u8 = ptr::null();
        let mut len = 0u32;
        // SAFETY: reads WAL record data and length.
        unsafe { sift_r3_cdxl_rec_info(r, &mut dummy, &mut data, &mut len) };
        if (len as usize) < size_of::<CSiftXlCddirAppend>() {
            return Err(raise_damage(&format!(
                "sift cddir append record of {len} bytes"
            )));
        }
        // SAFETY: `len >= size_of::<CSiftXlCddirAppend>()`.
        let rec = unsafe { ptr::read_unaligned(data.cast::<CSiftXlCddirAppend>()) };
        let is_new = (rec.flags & SIFT_XL_CDDIR_NEW_PAGE) != 0;
        let has_prefix = (rec.flags & SIFT_XL_CDDIR_PREFIX) != 0;
        let v2_cov = (rec.flags & SIFT_XL_CDDIR_V2_COV) != 0;
        let _ = SIFT_XL_CDDIR_HAS_TAIL;
        if (!is_new && has_prefix)
            || (rec.flags & !SIFT_XL_CDDIR_KNOWN) != 0
            || rec.nentries == 0
            || rec.nentries > SIFT_CDDIR_MAX_ENTRIES
        {
            return Err(raise_damage(&format!(
                "sift cddir append record has invalid flags 0x{:04X} or entries {}",
                rec.flags, rec.nentries
            )));
        }
        let hdr_size = if has_prefix {
            size_of::<CSiftXlCddirNewHdr>()
        } else {
            core::mem::offset_of!(CSiftXlCddirNewHdr, prefix)
        };
        let mut need = size_of::<CSiftXlCddirAppend>()
            + if is_new { hdr_size } else { 0 }
            + usize::from(rec.nentries) * 32;
        let mut ncov = 0u32;
        if v2_cov {
            if (len as usize) < need + size_of::<u32>() {
                return Err(raise_damage(&format!(
                    "sift cddir v2 append record of {len} bytes (expected at least {})",
                    need + size_of::<u32>()
                )));
            }
            // SAFETY: `len >= need + 4`.
            ncov = unsafe { ptr::read_unaligned(data.add(need).cast::<u32>()) };
            need += size_of::<u32>() + (ncov as usize) * 24;
        }
        if (len as usize) != need {
            return Err(raise_damage(&format!(
                "sift cddir append record of {len} bytes (expected {need})"
            )));
        }
        // SAFETY: offsets validated above against `len == need`.
        let mut cursor = unsafe { data.add(size_of::<CSiftXlCddirAppend>()) };
        let mut nh_val = CSiftXlCddirNewHdr::default();
        let nh_ptr = if is_new {
            // SAFETY: copies `hdr_size` bytes (16 or 24) into `nh_val`.
            unsafe {
                ptr::copy_nonoverlapping(cursor, (&raw mut nh_val).cast::<u8>(), hdr_size);
                cursor = cursor.add(hdr_size);
            }
            &raw const nh_val
        } else {
            ptr::null()
        };
        let ents = cursor.cast::<c_void>();
        let cov = if v2_cov && ncov > 0 {
            // SAFETY: `need` validated coverage slice bounds.
            unsafe { cursor.add(usize::from(rec.nentries) * 32 + size_of::<u32>()) }
                .cast::<c_void>()
        } else {
            ptr::null()
        };
        // SAFETY: host callback replays directory & tail buffers inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            sift_r3_cdxl_cddir_redo_apply_try(r, &rec, nh_ptr, ents, cov, ncov, eb)
        })?;
        Ok(())
    })
}

/// Formats WAL description for `SIFT_XLOG_CDDIR_APPEND`.
///
/// # Safety
/// `buf` and `r` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_xlog_append_desc(buf: *mut c_void, r: *mut c_void) {
    let mut dummy = false;
    let mut data: *const u8 = ptr::null();
    let mut len = 0u32;
    // SAFETY: extracts WAL record info.
    unsafe { sift_r3_cdxl_rec_info(r, &mut dummy, &mut data, &mut len) };
    let msg = if (len as usize) < size_of::<CSiftXlCddirAppend>() {
        format!("short record of {len} bytes")
    } else {
        // SAFETY: `len >= size_of::<CSiftXlCddirAppend>()`.
        let rec = unsafe { ptr::read_unaligned(data.cast::<CSiftXlCddirAppend>()) };
        format!(
            "prev {} nentries {} flags 0x{:04X}",
            rec.prev_total_delta_pages, rec.nentries, rec.flags
        )
    };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: appends formatted slice to PG `StringInfo` inside `SIFT_HOST_TRY`.
    let _ = unsafe {
        crate::c_host::sift_host_stringinfo_append(buf, msg.as_ptr(), msg.len(), &mut eb)
    };
}

/// Allocates and returns sorted `part_gen` array for `parts[0..nparts)`.
///
/// # Safety
/// `parts` must hold `nparts` entries when `nparts > 0`; `out` and `err` must be writable.
pub(crate) unsafe fn sift_rs_col_delta_sorted_gens(
    parts: *const c_void,
    nparts: c_int,
    out: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let n = nparts.max(0) as usize;
        let ptr = pg_alloc_in(ptr::null_mut(), n.max(1) * size_of::<u64>(), false)?.cast::<u64>();
        if n > 0 {
            // SAFETY: `ptr` has capacity `n`.
            let slice = unsafe { core::slice::from_raw_parts_mut(ptr, n) };
            for (i, slot) in slice.iter_mut().enumerate() {
                // SAFETY: reads `parts[i].part_gen`.
                *slot = unsafe { sift_r3_cdxl_part_gen_at(parts, i as c_int) };
            }
            slice.sort_unstable();
        }
        // SAFETY: caller provides writable `out`.
        unsafe { *out = ptr };
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_check`.
///
/// # Safety
/// `rel`, `entry`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_col_delta_check(
    rel: *mut c_void,
    entry: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_cdxl_check_try(rel, entry, eb) }
        })?;
        Ok(())
    })
}
