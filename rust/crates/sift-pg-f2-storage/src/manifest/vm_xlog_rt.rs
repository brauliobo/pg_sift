//! Format 2 XLog / RMGR orchestration (PartTail, MfInit, VM) and `SIFT_TESTING`
//! SQL test helpers, migrated from `core_f2_prog_vm_pg.c` and `core_f2_mf_xlog_pg.c`.

#![allow(clippy::missing_safety_doc)]

#[cfg(feature = "testing")]
use crate::manifest::core_f2::Cf2MetaRead;
#[cfg(feature = "testing")]
use crate::manifest::core_f2::Cf2OpenRelation;
#[cfg(feature = "testing")]
use core::ffi::c_char;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::AtomicU64;
#[cfg(feature = "testing")]
use sift_pg_base::pg_leaf;

#[cfg(feature = "testing")]
use sift_abi::SiftErrBuf;
#[cfg(feature = "testing")]
use sift_abi::SiftStatus;
use sift_abi::pg::INVALID_BUFFER;
use sift_abi::{HostRel, SIFT_RS_BLCKSZ};
#[cfg(feature = "testing")]
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_f2_wire::page::{SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD, SIFT_PAGE_SPECIAL_OFFSET};
use sift_host::SiftError;

use super::core_walk_meta::{sift_rs_vm_filter_set, sift_rs_vm_redo_set};
#[cfg(feature = "testing")]
use super::pg_io::BUFFER_LOCK_SHARE;
use super::pg_io::{BUFFER_LOCK_EXCLUSIVE, pg_call_res};
use crate::f2::manifest::tail_xlog::{
    CSiftXlPartTailSet, sift_part_tail_apply, sift_rs_part_tail_check_redo_page,
    sift_rs_part_tail_desc, sift_rs_part_tail_parse,
};
use crate::manifest::core_f2::*;
use crate::manifest::core_io::sift_rs_vm_page_bits;
use crate::manifest::core_io::sift_rs_vm_page_clear;
use crate::manifest::core_io::sift_rs_vm_page_clear_words;
use crate::manifest::core_io::sift_rs_vm_page_nonzero_words;
use crate::manifest::core_io::sift_rs_vm_page_or;
use sift_abi::ffi::CRelFileLocator;

const SIFT_RMGR_ID: u8 = 142;
const SIFT_XLOG_VM_SET: u8 = 0x10;
const SIFT_XLOG_VM_CLEAR: u8 = 0x20;
const SIFT_XLOG_MF_INIT: u8 = 0x70;
const SIFT_XLOG_PART_TAIL_SET: u8 = 0x90;
const SIFT_VM_WORDS_PER_PAGE: usize = (SIFT_RS_BLCKSZ - 24) / 8;
const VISIBILITYMAP_VALID_BITS: u8 = 0x03;

/* ---- XLog / RMGR orchestration (PartTail, MfInit, VM) ---- */

#[repr(C)]
#[derive(Copy, Clone)]
struct CSiftXlVmSet {
    locator: CRelFileLocator,
    vm_blkno: u32,
    snapshot_conflict_horizon: u32,
    nwords: u16,
    flags: u8,
    pad: u8,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CSiftXlVmClear {
    locator: CRelFileLocator,
    vblock: u32,
    flags: u8,
    pad: [u8; 3],
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CSiftXlMfInit {
    opaque: [u8; 16],
    used: u16,
    pad: [u16; 3],
}
const _: () = assert!(core::mem::size_of::<CSiftXlMfInit>() == 24);

use crate::f2::manifest::core_f2_wrap::sift_f2_pg_buf_page as buf_page;

#[inline]
unsafe fn page_is_new(page: *const u8) -> bool {
    u16::from_ne_bytes(unsafe { *page.add(14).cast::<[u8; 2]>() }) == 0
}

pub(crate) unsafe fn part_tail_write_xlog_inner(
    rel: *mut HostRel,
    buf: i32,
    rec: *const CSiftXlPartTailSet,
) -> Result<(), SiftError> {
    unsafe {
        let page = buf_page(buf);
        let rf = cf2_rel_flags(rel);
        let loc = rf.p1.cast::<CRelFileLocator>();
        let needs_wal = (rf.n0 & 2) != 0;
        let pt_cd = page.add(SIFT_PAGE_DATA_OFFSET + 56);
        let rec_cd = (&raw const (*rec).col_delta).cast::<u8>();
        let cd_ch = (*rec).is_new != 0
            || core::slice::from_raw_parts(pt_cd, 32) != core::slice::from_raw_parts(rec_cd, 32);
        let appends = sift_part_append_counter(loc, (*rec).part_id);
        let cd_app = if cd_ch {
            sift_part_cd_append_counter(loc, (*rec).part_id)
        } else {
            ptr::null_mut()
        };
        if needs_wal && !sift_vm_rmgr_active() {
            let mut x = super::pg_io::PgXlog::start(rel, buf)?;
            let pg = x.register_borrowed(buf, if (*rec).is_new != 0 { 1 } else { 0 })?;
            sift_part_tail_apply(pg, rec);
            x.finish()?;
        } else {
            sift_part_tail_apply(page, rec);
            let flags = 2u32 | if (*rec).is_new != 0 { 1 } else { 0 };
            sift_cf2_rt_xlog_crit(
                1,
                rel,
                buf,
                ptr::null(),
                0,
                rec.cast(),
                core::mem::size_of::<CSiftXlPartTailSet>() as u32,
                SIFT_RMGR_ID,
                SIFT_XLOG_PART_TAIL_SET,
                flags,
            );
        }
        (*appends.cast::<AtomicU64>()).fetch_add(1, core::sync::atomic::Ordering::SeqCst);
        if !cd_app.is_null() {
            (*cd_app.cast::<AtomicU64>()).fetch_add(1, core::sync::atomic::Ordering::SeqCst);
        }
        UnlockReleaseBuffer(buf);
        Ok(())
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mf_xlog_init_page(rel: *mut HostRel, blk: u32, image: *const u8) {
    pg_call_res(rel, || unsafe {
        let buf = crate::manifest::rt::io_meta::blk_new_inner(rel, blk)?;
        let page = buf_page(buf);
        let pd_lower = u16::from_ne_bytes(*image.add(12).cast::<[u8; 2]>()) as usize;
        let used = pd_lower.saturating_sub(SIFT_PAGE_DATA_OFFSET);
        if used > SIFT_PAGE_PAYLOAD {
            UnlockReleaseBuffer(buf);
            return Err(SiftError::Invariant {
                msg: format!("manifest page payload {used} exceeds page room"),
            });
        }
        let mut rec = CSiftXlMfInit {
            opaque: [0; 16],
            used: used as u16,
            pad: [0; 3],
        };
        ptr::copy_nonoverlapping(
            image.add(SIFT_PAGE_SPECIAL_OFFSET),
            rec.opaque.as_mut_ptr(),
            16,
        );
        ptr::copy_nonoverlapping(image, page, SIFT_RS_BLCKSZ);
        sift_cf2_rt_xlog_crit(
            1,
            rel,
            buf,
            (&raw const rec).cast(),
            core::mem::size_of::<CSiftXlMfInit>() as u32,
            if used > 0 {
                image.add(SIFT_PAGE_DATA_OFFSET).cast()
            } else {
                ptr::null()
            },
            used as u32,
            SIFT_RMGR_ID,
            SIFT_XLOG_MF_INIT,
            1,
        );
        UnlockReleaseBuffer(buf);
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vm_apply_set(
    rel: *mut HostRel,
    vmbuf: i32,
    flags: u8,
    horizon: u32,
    word_idx: *const u16,
    bit_or: *const u64,
    nwords: c_int,
) -> bool {
    pg_call_res(rel, || unsafe {
        if (nwords as usize) > SIFT_VM_WORDS_PER_PAGE {
            return Err(SiftError::Invariant {
                msg: "a page of the map has no more words than its changes name".to_owned(),
            });
        }
        LockBuffer(vmbuf, BUFFER_LOCK_EXCLUSIVE);
        let page = buf_page(vmbuf);
        let mut idx = [0u16; SIFT_VM_WORDS_PER_PAGE];
        let mut bits = [0u64; SIFT_VM_WORDS_PER_PAGE];
        let mut init = false;
        let n = sift_rs_vm_filter_set(
            page,
            word_idx,
            bit_or,
            nwords,
            idx.as_mut_ptr(),
            bits.as_mut_ptr(),
            &mut init,
        );
        if n > 0 {
            if init {
                ptr::write_bytes(page, 0, SIFT_RS_BLCKSZ);
                page.add(12).cast::<u16>().write(24);
                page.add(14).cast::<u16>().write(SIFT_RS_BLCKSZ as u16);
                page.add(16).cast::<u16>().write(SIFT_RS_BLCKSZ as u16);
                page.add(18)
                    .cast::<u16>()
                    .write(((SIFT_RS_BLCKSZ as u16) & 0xFF00) | 4);
            }
            sift_rs_vm_page_or(page, idx.as_ptr(), bits.as_ptr(), n);
            let loc = *cf2_rel_flags(rel).p1.cast::<CRelFileLocator>();
            let rec = CSiftXlVmSet {
                locator: loc,
                vm_blkno: BufferGetBlockNumber(vmbuf),
                snapshot_conflict_horizon: horizon,
                nwords: n as u16,
                flags,
                pad: 0,
            };
            let nu = n as usize;
            let mut pay = Vec::with_capacity(nu * 10);
            pay.extend_from_slice(core::slice::from_raw_parts(
                idx.as_ptr().cast::<u8>(),
                nu * 2,
            ));
            pay.extend_from_slice(core::slice::from_raw_parts(
                bits.as_ptr().cast::<u8>(),
                nu * 8,
            ));
            let lower = (24 + (sift_rs_vm_page_nonzero_words(page) as usize) * 8) as u32;
            let xflags = if init { 1 | 2 } else { 2 | 4 | (lower << 16) };
            sift_cf2_rt_xlog_crit(
                0,
                rel,
                vmbuf,
                (&raw const rec).cast(),
                core::mem::size_of::<CSiftXlVmSet>() as u32,
                pay.as_ptr().cast(),
                pay.len() as u32,
                SIFT_RMGR_ID,
                SIFT_XLOG_VM_SET,
                xflags,
            );
        }
        LockBuffer(vmbuf, 0);
        Ok(n > 0)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vm_apply_clear(rel: *mut HostRel, vmbuf: i32, vblock: u32) -> bool {
    unsafe {
        LockBuffer(vmbuf, BUFFER_LOCK_EXCLUSIVE);
        let page = buf_page(vmbuf);
        let bits = if page_is_new(page) {
            0
        } else {
            sift_rs_vm_page_bits(page, vblock)
        };
        if bits != 0 {
            sift_rs_vm_page_clear(page, vblock, VISIBILITYMAP_VALID_BITS);
            let loc = *cf2_rel_flags(rel).p1.cast::<CRelFileLocator>();
            let rec = CSiftXlVmClear {
                locator: loc,
                vblock,
                flags: VISIBILITYMAP_VALID_BITS,
                pad: [0; 3],
            };
            let lower = (24 + (sift_rs_vm_page_nonzero_words(page) as usize) * 8) as u32;
            sift_cf2_rt_xlog_crit(
                0,
                rel,
                vmbuf,
                (&raw const rec).cast(),
                core::mem::size_of::<CSiftXlVmClear>() as u32,
                ptr::null(),
                0,
                SIFT_RMGR_ID,
                SIFT_XLOG_VM_CLEAR,
                4 | (lower << 16),
            );
        }
        LockBuffer(vmbuf, 0);
        bits != 0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vm_apply_clear_words(
    rel: *mut HostRel,
    vmbuf: i32,
    words: *const u64,
) {
    unsafe {
        LockBuffer(vmbuf, BUFFER_LOCK_EXCLUSIVE);
        let page = buf_page(vmbuf);
        if sift_rs_vm_page_clear_words(page, words, SIFT_VM_WORDS_PER_PAGE) {
            sift_cf2_rt_xlog_crit(
                0,
                rel,
                vmbuf,
                ptr::null(),
                0,
                ptr::null(),
                0,
                SIFT_RMGR_ID,
                0,
                8,
            );
        }
        LockBuffer(vmbuf, 0);
    }
}

unsafe fn redo_part_tail(r: *mut c_void) -> Result<(), SiftError> {
    let mut data = ptr::null();
    let mut len = 0u32;
    let mut buf = INVALID_BUFFER;
    let has_blk = unsafe { sift_cf2_redo_record(r, &mut data, &mut len) };
    let legacy = len > 0;
    let mut rec: CSiftXlPartTailSet = unsafe { core::mem::zeroed() };
    let is_new = if legacy {
        unsafe { sift_rs_part_tail_parse(&mut rec, data.cast(), len as usize) }?;
        rec.is_new != 0
    } else {
        if !has_blk {
            return Err(SiftError::CorruptData {
                msg: "sift part tail record missing block reference".to_owned(),
                detail: String::new(),
            });
        }
        unsafe { sift_cf2_redo_will_init(r) }
    };
    let needs = unsafe { sift_cf2_redo_read(r, if is_new { 1 } else { 0 }, &mut buf) };
    if needs {
        let page = unsafe { buf_page(buf) };
        if !legacy {
            let _ = unsafe { sift_cf2_redo_block(r, &mut data, &mut len) };
            unsafe { sift_rs_part_tail_parse(&mut rec, data.cast(), len as usize) }?;
        }
        if rec.is_new == 0 {
            unsafe { sift_rs_part_tail_check_redo_page(page, rec.part_id) }?;
        }
        unsafe {
            sift_part_tail_apply(page, &rec);
            sift_cf2_redo_dirty(r, 0, buf);
        }
    }
    if buf != INVALID_BUFFER {
        unsafe { UnlockReleaseBuffer(buf) };
    }
    Ok(())
}

#[inline]
unsafe fn redo_get(r: *mut c_void) -> (bool, *const c_void, u32) {
    let (mut data, mut len) = (ptr::null(), 0u32);
    let has_blk = unsafe { sift_cf2_redo_record(r, &mut data, &mut len) };
    (has_blk, data, len)
}

#[inline]
unsafe fn redo_is(r: *mut c_void, info: u8) -> bool {
    unsafe { sift_cf2_redo_is(r, u32::from(info)) }
}

unsafe fn redo_mf_init(r: *mut c_void) -> Result<(), SiftError> {
    let (_, data, len) = unsafe { redo_get(r) };
    let hdr_sz = core::mem::size_of::<CSiftXlMfInit>();
    if (len as usize) < hdr_sz {
        return Err(SiftError::CorruptData {
            msg: format!("sift manifest init record of {len} bytes"),
            detail: String::new(),
        });
    }
    let rec = unsafe { *data.cast::<CSiftXlMfInit>() };
    let used = usize::from(rec.used);
    if used > SIFT_PAGE_PAYLOAD || (len as usize) != hdr_sz + used {
        return Err(SiftError::CorruptData {
            msg: format!("sift manifest init record length {len} mismatches used {used}"),
            detail: String::new(),
        });
    }
    let mut buf = INVALID_BUFFER;
    if unsafe { sift_cf2_redo_read(r, 1, &mut buf) } {
        unsafe {
            let page = buf_page(buf);
            let _ = sift_cf2_redo_dirty(r, 1 | (16 << 1), buf);
            ptr::copy_nonoverlapping(rec.opaque.as_ptr(), page.add(SIFT_PAGE_SPECIAL_OFFSET), 16);
            if used > 0 {
                ptr::copy_nonoverlapping(
                    data.cast::<u8>().add(hdr_sz),
                    page.add(SIFT_PAGE_DATA_OFFSET),
                    used,
                );
            }
            page.add(12)
                .cast::<u16>()
                .write((SIFT_PAGE_DATA_OFFSET + used) as u16);
        }
    }
    if buf != INVALID_BUFFER {
        unsafe { UnlockReleaseBuffer(buf) };
    }
    Ok(())
}

unsafe fn redo_vm_set(r: *mut c_void) -> Result<(), SiftError> {
    let (has_blk, data, len) = unsafe { redo_get(r) };
    let hdr_sz = core::mem::size_of::<CSiftXlVmSet>();
    if (len as usize) < hdr_sz {
        return Err(SiftError::CorruptData {
            msg: format!("sift visibility map record of {len} bytes where {hdr_sz} are expected"),
            detail: String::new(),
        });
    }
    let rec = unsafe { *data.cast::<CSiftXlVmSet>() };
    if usize::from(rec.nwords) > SIFT_VM_WORDS_PER_PAGE {
        return Err(SiftError::CorruptData {
            msg: format!("sift visibility map record with {} words", rec.nwords),
            detail: String::new(),
        });
    }
    let plen = usize::from(rec.nwords) * 10;
    let legacy = (len as usize) != hdr_sz;
    if legacy && (len as usize) != hdr_sz + plen {
        return Err(SiftError::CorruptData {
            msg: format!(
                "sift visibility map record of {len} bytes where {} are expected",
                hdr_sz + plen
            ),
            detail: String::new(),
        });
    }
    if !legacy && !has_blk {
        return Err(SiftError::CorruptData {
            msg: "sift visibility map record missing block reference".to_owned(),
            detail: String::new(),
        });
    }
    let mut buf = INVALID_BUFFER;
    let loc_ptr: *const c_void = (&raw const rec.locator).cast();
    unsafe { sift_cf2_redo_conflict(rec.snapshot_conflict_horizon, loc_ptr) };
    let will_init = unsafe { sift_cf2_redo_will_init(r) };
    if unsafe { sift_cf2_redo_read(r, if will_init { 1 } else { 2 }, &mut buf) } {
        let page = unsafe { buf_page(buf) };
        let bdata = if legacy {
            unsafe { data.cast::<u8>().add(hdr_sz) }
        } else {
            let mut bd = ptr::null();
            let mut blen = 0u32;
            let _ = unsafe { sift_cf2_redo_block(r, &mut bd, &mut blen) };
            if bd.is_null() || (blen as usize) != plen {
                if buf != INVALID_BUFFER {
                    unsafe { UnlockReleaseBuffer(buf) };
                }
                return Err(SiftError::CorruptData {
                    msg: format!(
                        "sift visibility map block data of {blen} bytes where {plen} are expected"
                    ),
                    detail: String::new(),
                });
            }
            bd.cast::<u8>()
        };
        if unsafe { page_is_new(page) } {
            unsafe { sift_cf2_redo_dirty(r, 1, buf) };
        }
        let bad = unsafe { sift_rs_vm_redo_set(page, rec.nwords, bdata, plen) };
        if bad != 0 {
            return Err(SiftError::Invariant {
                msg: format!("sift visibility map record with word {}", bad - 1),
            });
        }
        unsafe { sift_cf2_redo_dirty(r, 0, buf) };
    }
    if buf != INVALID_BUFFER {
        unsafe { UnlockReleaseBuffer(buf) };
    }
    Ok(())
}

unsafe fn redo_vm_clear(r: *mut c_void) -> Result<(), SiftError> {
    let (_, data, len) = unsafe { redo_get(r) };
    let hdr_sz = core::mem::size_of::<CSiftXlVmClear>();
    if (len as usize) != hdr_sz {
        return Err(SiftError::CorruptData {
            msg: format!("sift visibility map record of {len} bytes where {hdr_sz} are expected"),
            detail: String::new(),
        });
    }
    let rec = unsafe { *data.cast::<CSiftXlVmClear>() };
    let mut buf = INVALID_BUFFER;
    if unsafe { sift_cf2_redo_read(r, 2, &mut buf) } {
        let page = unsafe { buf_page(buf) };
        if unsafe { page_is_new(page) } {
            unsafe { sift_cf2_redo_dirty(r, 1, buf) };
        }
        unsafe {
            sift_rs_vm_page_clear(page, rec.vblock, rec.flags);
            let _ = sift_cf2_redo_dirty(r, 0, buf);
        }
    }
    if buf != INVALID_BUFFER {
        unsafe { UnlockReleaseBuffer(buf) };
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cf2_vm_redo(r: *mut c_void) {
    pg_call_res(ptr::null_mut(), || unsafe {
        if redo_is(r, SIFT_XLOG_VM_SET) {
            redo_vm_set(r)
        } else if redo_is(r, SIFT_XLOG_VM_CLEAR) {
            redo_vm_clear(r)
        } else if redo_is(r, SIFT_XLOG_MF_INIT) {
            redo_mf_init(r)
        } else if redo_is(r, SIFT_XLOG_PART_TAIL_SET) {
            redo_part_tail(r)
        } else {
            Err(SiftError::Invariant {
                msg: "sift_vm_redo: unknown op code".to_owned(),
            })
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cf2_vm_desc(out_buf: *mut c_void, r: *mut c_void) {
    unsafe {
        let (has_blk, mut data, mut len) = redo_get(r);
        if redo_is(r, SIFT_XLOG_PART_TAIL_SET) {
            if len == 0 && has_blk {
                let _ = sift_cf2_redo_block(r, &mut data, &mut len);
            }
            let mut tmp = [0; 256];
            let _ = sift_rs_part_tail_desc(data.cast(), len as usize, tmp.as_mut_ptr(), tmp.len());
            sift_cf2_rt_xlog_desc_append(out_buf, tmp.as_ptr());
            return;
        }
        let s = if redo_is(r, SIFT_XLOG_MF_INIT) {
            if (len as usize) < core::mem::size_of::<CSiftXlMfInit>() {
                format!("short record of {len} bytes\0")
            } else {
                let rec = *data.cast::<CSiftXlMfInit>();
                let ptype = u16::from_ne_bytes([rec.opaque[0], rec.opaque[1]]);
                let pid = u32::from_ne_bytes([
                    rec.opaque[4],
                    rec.opaque[5],
                    rec.opaque[6],
                    rec.opaque[7],
                ]);
                let pgen = u64::from_ne_bytes([
                    rec.opaque[8],
                    rec.opaque[9],
                    rec.opaque[10],
                    rec.opaque[11],
                    rec.opaque[12],
                    rec.opaque[13],
                    rec.opaque[14],
                    rec.opaque[15],
                ]);
                format!("type {ptype} part {pid} gen {pgen} used {}\0", rec.used)
            }
        } else if redo_is(r, SIFT_XLOG_VM_SET) {
            if (len as usize) < core::mem::size_of::<CSiftXlVmSet>() {
                format!("short record of {len} bytes\0")
            } else {
                let rec = *data.cast::<CSiftXlVmSet>();
                format!(
                    "rel {}/{}/{} page {} words {} horizon {} flags 0x{:02X}\0",
                    rec.locator.spc_oid,
                    rec.locator.db_oid,
                    rec.locator.rel_number,
                    rec.vm_blkno,
                    rec.nwords,
                    rec.snapshot_conflict_horizon,
                    rec.flags
                )
            }
        } else if (len as usize) < core::mem::size_of::<CSiftXlVmClear>() {
            format!("short record of {len} bytes\0")
        } else {
            let rec = *data.cast::<CSiftXlVmClear>();
            format!(
                "rel {}/{}/{} vblock {} flags 0x{:02X}\0",
                rec.locator.spc_oid,
                rec.locator.db_oid,
                rec.locator.rel_number,
                rec.vblock,
                rec.flags
            )
        };
        sift_cf2_rt_xlog_desc_append(out_buf, s.as_ptr().cast());
    }
}

/* ---- SIFT_TESTING SQL dispatch ---- */

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cf2_test_sql(
    which: u32,
    relid: u32,
    arg1: i64,
    out_val: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let is_idx = which == 0;
        let mut oa = pg_leaf!(Cf2OpenRelation; b0: is_idx, n0: relid);
        sift_pg_base::try_status!(oa.call(err));
        let rel = oa.p0;
        let res = match which {
            0 => {
                let mut meta = SiftColMetaPageData::default();
                let mut ma = pg_leaf!(Cf2MetaRead; p1: (&raw mut meta), p0: rel);
                let st_m = ma.call(err);
                if st_m != SiftStatus::Ok {
                    st_m
                } else {
                    let rname = cf2_rel_flags(rel.cast()).p2.cast::<c_char>();
                    crate::guard::run_ffi(err, || {
                        super::core_walk_meta::sift_rs_f2_check_meta_compat(
                            rname,
                            meta.common.compat_flags,
                            meta.common.ro_compat_flags,
                            arg1 as u64,
                            false,
                        )
                    })
                }
            }
            1 => {
                *out_val = i64::from(crate::manifest::mf::rt_read::sift_rs_test_f2_middle_leaf(
                    rel.cast(),
                ));
                SiftStatus::Ok
            }
            2 => {
                let loc = cf2_rel_flags(rel.cast()).p1.cast::<CRelFileLocator>();
                crate::manifest::fsm::rt_sweep::sift_fsm_note_orphans(loc);
                SiftStatus::Ok
            }
            3 | 4 => {
                match crate::manifest::rt::io_meta::blk_read_inner(rel.cast(), 1, BUFFER_LOCK_SHARE)
                {
                    Ok(b) => {
                        let page = buf_page(b);
                        let swept_start = u32::from_ne_bytes(
                            *page.add(SIFT_PAGE_DATA_OFFSET + 104).cast::<[u8; 4]>(),
                        );
                        UnlockReleaseBuffer(b);
                        *out_val = if which == 3 {
                            i64::from(swept_start)
                        } else {
                            i64::from(swept_start == super::core_f2_dsm_rt::orphan_hints_life())
                        };
                        SiftStatus::Ok
                    }
                    Err(e) => crate::guard::write_err_buf(err, &e),
                }
            }
            _ => SiftStatus::Ok,
        };
        if is_idx {
            index_close(rel.cast(), 1);
        } else {
            relation_close(rel.cast(), 1);
        }
        res
    }
}
