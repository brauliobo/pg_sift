use crate::cd::compact::{CSiftColDeltaBatch, CSiftColDeltaEntryHdr};
use crate::cd::dir_cov_pg::{CSiftCdCoverage, CSiftColDeltaDirEntry, SIFT_CDDIR_MAX_ENTRIES};
use crate::common::{SIFT_XL_CDDIR_NEW_PAGE, err_from_buf, pg_alloc_in};
use crate::host::{
    sift_f2_pg_buf_blkno, sift_f2_pg_buf_page, sift_f2_pg_rel_needs_wal,
    sift_f2_pg_xlog_finish_try, sift_f2_pg_xlog_register_try, sift_f2_pg_xlog_start_try,
    sift_part_append_counter, sift_part_cd_append_counter,
};
use crate::leaf::cd::helpers::{sift_rs_cddir_apply_both, sift_rs_cdxl_apply};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::host_result;
use std::ffi::CString;
const SIFT_XL_CDDIR_HAS_TAIL: u16 = 1 << 1;
use crate::common::{SIFT_XL_CDDIR_PREFIX, SIFT_XL_CDDIR_V2_COV};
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
use crate::leaf::cd_disk::{cdxl_damage_try, cdxl_part_gen_at};
unsafe extern "C" {
    fn sift_r3_cdxl_rec_info(
        r: *mut sift_abi::handles::XLogReaderState,
        is_single_out: *mut bool,
        data_out: *mut *const u8,
        len_out: *mut u32,
    );
}
sift_pg_base::pg_status! {
    fn sift_r3_cdxl_append_try(rel: *mut HostRel, buf: c_int, dbuf: c_int, b: *const CSiftColDeltaBatch, rec: *const CSiftXlCdAppend);
    fn sift_r3_cdxl_redo_apply_try(r: *mut c_void, single: bool, xid: u64, single_rec: *const u8, b: *const CSiftColDeltaBatch);
    fn sift_r3_cdxl_cddir_append_try(rel: *mut HostRel, dbuf: c_int, tbuf: c_int, rec: *const CSiftXlCddirAppend, newhdr: *const CSiftXlCddirNewHdr, ents: *const c_void, cov: *const c_void, ncov: u32, part_id_out: *mut u32);
    fn sift_r3_cdxl_cddir_redo_apply_try(r: *mut c_void, rec: *const CSiftXlCddirAppend, newhdr: *const CSiftXlCddirNewHdr, ents: *const c_void, cov: *const c_void, ncov: u32);
}
fn raise_damage(msg: &str) -> sift_host::SiftError {
    let c_msg = CString::new(msg).unwrap_or_default();
    let mut eb = SiftErrBuf::default();
    let st = unsafe { cdxl_damage_try(c_msg.as_ptr(), &mut eb) };
    err_from_buf(st, &eb)
}
pub unsafe fn sift_rs_col_delta_xlog_append(
    rel: *mut HostRel,
    buf: c_int,
    dbuf: c_int,
    b_ptr: *const CSiftColDeltaBatch,
) -> Result<(), sift_host::SiftError> {
    let flags = crate::leaf::rel_flags(rel);
    if unsafe { sift_f2_pg_rel_needs_wal(rel) } && (flags & 32) == 0 {
        let mut x = crate::types::CSiftXlog::default();
        unsafe { sift_f2_pg_xlog_start_try(rel, &mut x) }?;
        let (mut p0, mut p1) = (ptr::null_mut(), ptr::null_mut());
        unsafe { sift_f2_pg_xlog_register_try(&mut x, buf, 0, &mut p0) }?;
        if dbuf != 0 {
            unsafe { sift_f2_pg_xlog_register_try(&mut x, dbuf, 0, &mut p1) }?;
        }
        unsafe { sift_rs_cdxl_apply(p0, p1, b_ptr) };
        unsafe { sift_f2_pg_xlog_finish_try(&mut x) }?;
        return Ok(());
    }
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
    unsafe { host_result!(sift_r3_cdxl_append_try(rel, buf, dbuf, b_ptr, &rec)) }?;
    Ok(())
}
pub unsafe fn sift_rs_col_delta_append_redo(r: *mut c_void) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut single = false;
        let mut data = ptr::null();
        let mut len = 0u32;
        sift_r3_cdxl_rec_info(r.cast(), &mut single, &mut data, &mut len);
        if single {
            let min_len = (size_of::<u64>() + size_of::<CSiftColDeltaEntryHdr>()) as u32;
            if len < min_len {
                return Err(raise_damage(&format!(
                    "sift single column delta append record of {len} bytes"
                )));
            }
            let (xid, rec_ptr) = (
                ptr::read_unaligned(data.cast::<u64>()),
                data.add(size_of::<u64>()),
            );
            let h = ptr::read_unaligned(rec_ptr.cast::<CSiftColDeltaEntryHdr>());
            let payload_ok = u32::from(h.rec_bytes) == len - (size_of::<u64>() as u32) && {
                crate::host::sift_col_delta_rec_check(rec_ptr, u32::from(h.rec_bytes)).is_null()
            };
            if !payload_ok {
                return Err(raise_damage(
                    "sift single column delta append record with invalid payload",
                ));
            }
            sift_pg_base::host_result!(sift_r3_cdxl_redo_apply_try(
                r,
                true,
                xid,
                rec_ptr,
                ptr::null()
            ))?;
            return Ok(());
        }
        if (len as usize) < size_of::<CSiftXlCdAppend>() {
            return Err(raise_damage(&format!(
                "sift column delta append record of {len} bytes"
            )));
        }
        let rec = ptr::read_unaligned(data.cast::<CSiftXlCdAppend>());
        if (len as usize) != size_of::<CSiftXlCdAppend>() + (rec.nbytes as usize) {
            return Err(raise_damage(&format!(
                "sift column delta append record of {len} bytes"
            )));
        }
        let b = CSiftColDeltaBatch {
            bytes: data.add(size_of::<CSiftXlCdAppend>()).cast_mut(),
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
        host_result!(sift_r3_cdxl_redo_apply_try(r, false, 0, ptr::null(), &b))?;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_col_delta_append_desc(
    buf: *mut u8,
    r: *mut sift_abi::handles::XLogReaderState,
) {
    unsafe {
        let mut single = false;
        let mut data = ptr::null();
        let mut len = 0u32;
        sift_r3_cdxl_rec_info(r, &mut single, &mut data, &mut len);
        let msg = if single {
            let payload = (len as usize).saturating_sub(size_of::<u64>());
            format!("bytes {payload} entries 1")
        } else if (len as usize) < size_of::<CSiftXlCdAppend>() {
            format!("short record of {len} bytes")
        } else {
            let rec = ptr::read_unaligned(data.cast::<CSiftXlCdAppend>());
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
        let _ = crate::c::sift_host_stringinfo_append(
            buf.cast(),
            msg.as_ptr(),
            msg.len(),
            &mut SiftErrBuf::default(),
        );
    }
}
pub unsafe fn sift_rs_cddir_xlog_append(
    rel: *mut HostRel,
    bufs: (c_int, c_int),
    rec: *const CSiftXlCddirAppend,
    newhdr: *const CSiftXlCddirNewHdr,
    ents: *const c_void,
    cov_slice: (*const c_void, u32),
) -> Result<(), sift_host::SiftError> {
    let (dbuf, tbuf) = bufs;
    let (cov, ncov) = cov_slice;
    unsafe {
        let mut loc = sift_abi::ffi::CRelFileLocator::default();
        let mut flags = 0u8;
        crate::leaf::sift_f2_pg_rel_info(
            rel,
            &mut loc,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut flags,
        );
        let rec_ref = &*rec;
        let is_new = (rec_ref.flags & SIFT_XL_CDDIR_NEW_PAGE) != 0;
        let has_tail = (rec_ref.flags & SIFT_XL_CDDIR_HAS_TAIL) != 0;
        let pid = if has_tail {
            let tpg = sift_f2_pg_buf_page(tbuf);
            tpg.add(8180).cast::<u32>().read_unaligned()
        } else {
            0
        };
        if sift_f2_pg_rel_needs_wal(rel) && (flags & 32) == 0 {
            let dblk = sift_f2_pg_buf_blkno(dbuf);
            let mut x = crate::types::CSiftXlog::default();
            sift_f2_pg_xlog_start_try(rel, &mut x)?;
            let (mut dp, mut tp) = (ptr::null_mut(), ptr::null_mut());
            sift_f2_pg_xlog_register_try(&mut x, dbuf, if is_new { 1 } else { 0 }, &mut dp)?;
            if has_tail {
                sift_f2_pg_xlog_register_try(&mut x, tbuf, 0, &mut tp)?;
            }
            sift_rs_cddir_apply_both(dp, dblk, tp, rec, newhdr, ents.cast(), cov.cast(), ncov);
            sift_f2_pg_xlog_finish_try(&mut x)?;
        } else {
            sift_pg_base::guard::host_out(0u32, |output, eb| {
                sift_r3_cdxl_cddir_append_try(
                    rel, dbuf, tbuf, rec, newhdr, ents, cov, ncov, output, eb,
                )
            })?;
        }
        if has_tail {
            let c1 = sift_part_append_counter(&loc, pid);
            let c2 = sift_part_cd_append_counter(&loc, pid);
            if !c1.is_null() {
                (*c1).fetch_add(1, core::sync::atomic::Ordering::SeqCst);
                (*c2).fetch_add(1, core::sync::atomic::Ordering::SeqCst);
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_cddir_xlog_append_redo(r: *mut c_void) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut dummy, mut data, mut len) = (false, ptr::null(), 0u32);
        sift_r3_cdxl_rec_info(r.cast(), &mut dummy, &mut data, &mut len);
        if (len as usize) < size_of::<CSiftXlCddirAppend>() {
            return Err(raise_damage(&format!(
                "sift cddir append record of {len} bytes"
            )));
        }
        let rec = ptr::read_unaligned(data.cast::<CSiftXlCddirAppend>());
        let is_new = (rec.flags & SIFT_XL_CDDIR_NEW_PAGE) != 0;
        let has_prefix = (rec.flags & SIFT_XL_CDDIR_PREFIX) != 0;
        let v2_cov = (rec.flags & SIFT_XL_CDDIR_V2_COV) != 0;
        let _ = SIFT_XL_CDDIR_HAS_TAIL;
        if (!is_new && has_prefix)
            || (rec.flags & !SIFT_XL_CDDIR_KNOWN) != 0
            || rec.nentries == 0
            || rec.nentries > SIFT_CDDIR_MAX_ENTRIES as u16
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
            ncov = ptr::read_unaligned(data.add(need).cast::<u32>());
            need += size_of::<u32>() + (ncov as usize) * 24;
        }
        if (len as usize) != need {
            return Err(raise_damage(&format!(
                "sift cddir append record of {len} bytes (expected {need})"
            )));
        }
        let mut cursor = data.add(size_of::<CSiftXlCddirAppend>());
        let mut nh_val = CSiftXlCddirNewHdr::default();
        let nh_ptr = if is_new {
            {
                sift_pg_base::guard::copy_opt(cursor, (&raw mut nh_val).cast::<u8>(), hdr_size);
                cursor = cursor.add(hdr_size);
            }
            &raw const nh_val
        } else {
            ptr::null()
        };
        let mut ents_buf = vec![CSiftColDeltaDirEntry::default(); usize::from(rec.nentries)];
        sift_pg_base::guard::copy_opt(
            cursor,
            ents_buf.as_mut_ptr().cast::<u8>(),
            usize::from(rec.nentries) * size_of::<CSiftColDeltaDirEntry>(),
        );
        let ents = ents_buf.as_ptr().cast();
        let cov_buf = if v2_cov && ncov > 0 {
            let mut v = vec![CSiftCdCoverage::default(); ncov as usize];
            sift_pg_base::guard::copy_opt(
                cursor.add(usize::from(rec.nentries) * 32 + size_of::<u32>()),
                v.as_mut_ptr().cast::<u8>(),
                (ncov as usize) * size_of::<CSiftCdCoverage>(),
            );
            v
        } else {
            Vec::new()
        };
        let cov = if cov_buf.is_empty() {
            ptr::null()
        } else {
            cov_buf.as_ptr().cast()
        };
        sift_pg_base::host_result!(sift_r3_cdxl_cddir_redo_apply_try(
            r, &rec, nh_ptr, ents, cov, ncov
        ))?;
        Ok(())
    }
}
pub unsafe extern "C" fn sift_cddir_xlog_append_desc(
    buf: *mut u8,
    r: *mut sift_abi::handles::XLogReaderState,
) {
    unsafe {
        let mut dummy = false;
        let mut data = ptr::null();
        let mut len = 0u32;
        sift_r3_cdxl_rec_info(r, &mut dummy, &mut data, &mut len);
        let msg = if (len as usize) < size_of::<CSiftXlCddirAppend>() {
            format!("short record of {len} bytes")
        } else {
            let rec = ptr::read_unaligned(data.cast::<CSiftXlCddirAppend>());
            format!(
                "prev {} nentries {} flags 0x{:04X}",
                rec.prev_total_delta_pages, rec.nentries, rec.flags
            )
        };
        let _ = crate::c::sift_host_stringinfo_append(
            buf.cast(),
            msg.as_ptr(),
            msg.len(),
            &mut SiftErrBuf::default(),
        );
    }
}
pub unsafe fn sift_rs_col_delta_sorted_gens(
    parts: *const c_void,
    nparts: c_int,
    out: *mut *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = nparts.max(0) as usize;
        let ptr = pg_alloc_in(ptr::null_mut(), n.max(1) * size_of::<u64>(), false)?.cast::<u64>();
        if n > 0 {
            let slice = sift_pg_base::guard::opt_slice_mut(ptr, n);
            for (i, slot) in slice.iter_mut().enumerate() {
                *slot = cdxl_part_gen_at(parts.cast(), i as c_int);
            }
            slice.sort_unstable();
        }
        *out = ptr;
        Ok(())
    }
}
