#![allow(clippy::missing_safety_doc)]
use super::edit::{PgBuf, PgXlog};
#[cfg(feature = "testing")]
use super::pg_io::BUFFER_LOCK_SHARE;
use super::pg_io::{BUFFER_LOCK_EXCLUSIVE, pg_call_res};
use crate::f2::manifest::tail_xlog::{
    CSiftXlPartTailSet, part_tail_apply, part_tail_check_redo_page, part_tail_desc, part_tail_parse,
};
#[cfg(feature = "testing")]
use crate::manifest::core_f2::Cf2OpenRelation;
use crate::manifest::core_f2::*;
use crate::storage::l0::del::CXlPdAppend;
use core::ffi::c_int;
use core::mem::{ManuallyDrop, size_of};
use core::ptr;
use core::sync::atomic::AtomicU64;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostRel, SIFT_RS_BLCKSZ};
#[cfg(feature = "testing")]
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::vm_page::{
    vm_page_bits, vm_page_clear_block, vm_page_clear_words, vm_page_filter_set, vm_page_nonzero_words,
    vm_page_or_words, vm_page_redo_set_payload,
};
use sift_f2_wire::page::{SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD, SIFT_PAGE_SPECIAL_OFFSET};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::wal::{RedoRead, WalField, WalRecord, WalText, describe, resolve_snapshot_conflict};
#[cfg(feature = "testing")]
use sift_pg_base::pg_leaf;
use sift_pg_base::wal_record;
use sift_pg_sys::pg::UnlockReleaseBuffer;
const SIFT_RMGR_ID: u8 = 142;
const SIFT_XLOG_VM_SET: u8 = 0x10;
const SIFT_XLOG_VM_CLEAR: u8 = 0x20;
const SIFT_XLOG_PD_APPEND: u8 = 0x60;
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
const _: () = assert!(size_of::<CSiftXlMfInit>() == 24);
fn page_is_new(page: &[u8; SIFT_RS_BLCKSZ]) -> bool {
    u16::at(page, 14) == 0
}
pub(crate) fn part_tail_write_xlog_inner(rel: &HostRel, buf: i32, rec: &CSiftXlPartTailSet) -> Result<(), SiftError> {
    unsafe {
        let mut tail = ManuallyDrop::new(PgBuf::from_raw(buf));
        let loc = &(*rel).locator();
        let needs_wal = (*rel).needs_wal();
        let pt_cd = &tail.page()[SIFT_PAGE_DATA_OFFSET + 56..][..32];
        let rec_cd = (&raw const rec.col_delta).cast::<u8>();
        let cd_ch = rec.is_new != 0 || pt_cd != opt_slice(rec_cd, 32);
        let appends = (crate::host::bindings().crt.sift_part_append_counter)(loc, rec.part_id).cast::<u64>();
        let cd_app = if cd_ch {
            (crate::host::bindings().crt.sift_part_cd_append_counter)(loc, rec.part_id).cast::<u64>()
        } else {
            ptr::null_mut()
        };
        if needs_wal && !sift_vm_rmgr_active() {
            // SAFETY: the caller hands over the locked page, which is released below.

            let mut x = PgXlog::start_keeping(rel, &mut tail)?;
            let page = if rec.is_new != 0 { x.register_kept_new()? } else { x.register_kept()? };
            part_tail_apply(x.page_mut(page), rec);
            x.finish()?;
        } else {
            part_tail_apply(tail.page_mut()?, rec);
            let flags = 2u32 | if rec.is_new != 0 { 1 } else { 0 };
            sift_cf2_rt_xlog_crit(
                1,
                rel.as_ptr(),
                buf,
                ptr::null(),
                0,
                ptr::from_ref(rec).cast(),
                size_of::<CSiftXlPartTailSet>() as u32,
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
pub extern "C" fn sift_mf_xlog_init_page(rel: &HostRel, blk: u32, image: &[u8; SIFT_RS_BLCKSZ]) {
    let image = image.as_ptr();
    pg_call_res(Some(rel), || unsafe {
        let buf = crate::manifest::rt::io_meta::blk_new_inner(rel, blk)?;
        let mut pin = ManuallyDrop::new(PgBuf::from_raw(buf));
        let pd_lower = u16::from_ne_bytes(*image.add(12).cast::<[u8; 2]>()) as usize;
        let used = pd_lower.saturating_sub(SIFT_PAGE_DATA_OFFSET);
        if used > SIFT_PAGE_PAYLOAD {
            UnlockReleaseBuffer(buf);
            return Err(SiftError::invariant(format!("manifest page payload {used} exceeds page room")));
        }
        let mut rec = CSiftXlMfInit { opaque: [0; 16], used: used as u16, pad: [0; 3] };
        sift_pg_base::guard::copy_opt(image.add(SIFT_PAGE_SPECIAL_OFFSET), rec.opaque.as_mut_ptr(), 16);
        sift_pg_base::guard::copy_opt(image, pin.page_mut()?.as_mut_ptr(), SIFT_RS_BLCKSZ);
        sift_cf2_rt_xlog_crit(
            1,
            rel.as_ptr(),
            buf,
            (&raw const rec).cast(),
            size_of::<CSiftXlMfInit>() as u32,
            if used > 0 { image.add(SIFT_PAGE_DATA_OFFSET).cast() } else { ptr::null() },
            used as u32,
            SIFT_RMGR_ID,
            SIFT_XLOG_MF_INIT,
            1,
        );
        UnlockReleaseBuffer(buf);
        Ok(())
    });
}
pub unsafe extern "C" fn sift_vm_apply_set(
    rel: *mut HostRel,
    vmbuf: i32,
    flags: u8,
    horizon: u32,
    word_idx: *const u16,
    bit_or: *const u64,
    nwords: c_int,
) -> bool {
    unsafe {
        pg_call_res(rel.as_ref(), || {
            if (nwords as usize) > SIFT_VM_WORDS_PER_PAGE {
                return Err(SiftError::invariant("a page of the map has no more words than its changes name"));
            }
            lock_buffer(vmbuf, BUFFER_LOCK_EXCLUSIVE)?;
            let mut pin = ManuallyDrop::new(PgBuf::from_raw(vmbuf));
            let page = pin.page_mut()?;
            let words = nwords.max(0) as usize;
            let (idx, bits, init) = vm_page_filter_set(page, opt_slice(word_idx, words), opt_slice(bit_or, words));
            let n = idx.len();
            if n > 0 {
                if init {
                    page.fill(0);
                    page[12..14].copy_from_slice(&24u16.to_ne_bytes());
                    page[14..16].copy_from_slice(&(SIFT_RS_BLCKSZ as u16).to_ne_bytes());
                    page[16..18].copy_from_slice(&(SIFT_RS_BLCKSZ as u16).to_ne_bytes());
                    page[18..20].copy_from_slice(&(((SIFT_RS_BLCKSZ as u16) & 0xFF00) | 4).to_ne_bytes());
                }
                vm_page_or_words(page, &idx, &bits);
                let loc = (*rel).locator();
                let rec = CSiftXlVmSet {
                    locator: loc,
                    vm_blkno: BufferGetBlockNumber(vmbuf),
                    snapshot_conflict_horizon: horizon,
                    nwords: n as u16,
                    flags,
                    pad: 0,
                };
                let mut pay = Vec::with_capacity(n * 10);
                pay.extend(idx.iter().flat_map(|word| word.to_ne_bytes()));
                pay.extend(bits.iter().flat_map(|word| word.to_ne_bytes()));
                let lower = (24 + vm_page_nonzero_words(page) * 8) as u32;
                let xflags = if init { 1 | 2 } else { 2 | 4 | (lower << 16) };
                sift_cf2_rt_xlog_crit(
                    0,
                    rel,
                    vmbuf,
                    (&raw const rec).cast(),
                    size_of::<CSiftXlVmSet>() as u32,
                    pay.as_ptr().cast(),
                    pay.len() as u32,
                    SIFT_RMGR_ID,
                    SIFT_XLOG_VM_SET,
                    xflags,
                );
            }
            unlock_buffer(vmbuf);
            Ok(n > 0)
        })
    }
}
pub extern "C" fn sift_vm_apply_clear(rel: &HostRel, vmbuf: i32, vblock: u32) -> bool {
    pg_call_res(Some(rel), || unsafe {
        lock_buffer(vmbuf, BUFFER_LOCK_EXCLUSIVE)?;
        let mut pin = ManuallyDrop::new(PgBuf::from_raw(vmbuf));
        let page = pin.page_mut()?;
        let bits = if page_is_new(page) { 0 } else { vm_page_bits(page, vblock) };
        if bits != 0 {
            vm_page_clear_block(page, vblock, VISIBILITYMAP_VALID_BITS);
            let loc = (*rel).locator();
            let rec = CSiftXlVmClear { locator: loc, vblock, flags: VISIBILITYMAP_VALID_BITS, pad: [0; 3] };
            let lower = (24 + vm_page_nonzero_words(page) * 8) as u32;
            sift_cf2_rt_xlog_crit(
                0,
                rel.as_ptr(),
                vmbuf,
                (&raw const rec).cast(),
                size_of::<CSiftXlVmClear>() as u32,
                ptr::null(),
                0,
                SIFT_RMGR_ID,
                SIFT_XLOG_VM_CLEAR,
                4 | (lower << 16),
            );
        }
        unlock_buffer(vmbuf);
        Ok(bits != 0)
    })
}
pub unsafe extern "C" fn sift_vm_apply_clear_words(rel: *mut HostRel, vmbuf: i32, words: *const u64) {
    unsafe {
        pg_call_res(rel.as_ref(), || {
            lock_buffer(vmbuf, BUFFER_LOCK_EXCLUSIVE)?;
            let mut pin = ManuallyDrop::new(PgBuf::from_raw(vmbuf));
            let page = pin.page_mut()?;
            if vm_page_clear_words(page, opt_slice(words, SIFT_VM_WORDS_PER_PAGE)) {
                sift_cf2_rt_xlog_crit(0, rel, vmbuf, ptr::null(), 0, ptr::null(), 0, SIFT_RMGR_ID, 0, 8);
            }
            unlock_buffer(vmbuf);
            Ok(())
        });
    }
}
fn redo_part_tail(record: WalRecord<'_>) -> Result<(), SiftError> {
    let data = record.data();
    let legacy = if data.is_empty() { None } else { Some(part_tail_parse(data)?) };
    if legacy.is_none() && !record.has_block(0) {
        return Err(SiftError::corrupt_data("sift part tail record missing block reference"));
    }
    let is_new = legacy.map_or_else(|| record.makes_block(0), |rec| rec.is_new != 0);
    let mut block = record.redo(0, if is_new { RedoRead::New } else { RedoRead::Content })?;
    let Some(mut page) = block.page() else { return Ok(()) };
    let rec = legacy.map_or_else(|| part_tail_parse(record.block_data(0).unwrap_or_default()), Ok)?;
    if rec.is_new == 0 {
        part_tail_check_redo_page(&page, rec.part_id)?;
    }
    part_tail_apply(&mut page, &rec);
    page.finish();
    Ok(())
}
fn redo_mf_init(record: WalRecord<'_>) -> Result<(), SiftError> {
    let data = record.data();
    let len = data.len();
    if len < size_of::<CSiftXlMfInit>() {
        return Err(SiftError::corrupt_data(format!("sift manifest init record of {len} bytes")));
    }
    let (rec, payload) = (wal_record!(data, CSiftXlMfInit { opaque, used, pad }), &data[size_of::<CSiftXlMfInit>()..]);
    let used = usize::from(rec.used);
    if used > SIFT_PAGE_PAYLOAD || payload.len() != used {
        return Err(SiftError::corrupt_data(format!("sift manifest init record length {len} mismatches used {used}")));
    }
    let mut block = record.redo(0, RedoRead::New)?;
    let Some(mut page) = block.page() else { return Ok(()) };
    page.init(rec.opaque.len());
    page[SIFT_PAGE_SPECIAL_OFFSET..].copy_from_slice(&rec.opaque);
    page[SIFT_PAGE_DATA_OFFSET..][..used].copy_from_slice(payload);
    page[12..14].copy_from_slice(&((SIFT_PAGE_DATA_OFFSET + used) as u16).to_ne_bytes());
    page.finish();
    Ok(())
}
fn vm_len_err(len: usize, expected: usize) -> SiftError {
    SiftError::corrupt_data(format!("sift visibility map record of {len} bytes where {expected} are expected"))
}
fn redo_vm_set(record: WalRecord<'_>) -> Result<(), SiftError> {
    let data = record.data();
    let (len, hdr_sz) = (data.len(), size_of::<CSiftXlVmSet>());
    if len < hdr_sz {
        return Err(vm_len_err(len, hdr_sz));
    }
    let (rec, words) = (
        wal_record!(data, CSiftXlVmSet { locator, vm_blkno, snapshot_conflict_horizon, nwords, flags, pad }),
        &data[hdr_sz..],
    );
    if usize::from(rec.nwords) > SIFT_VM_WORDS_PER_PAGE {
        return Err(SiftError::corrupt_data(format!("sift visibility map record with {} words", rec.nwords)));
    }
    let plen = usize::from(rec.nwords) * 10;
    let legacy = !words.is_empty();
    if legacy && words.len() != plen {
        return Err(vm_len_err(len, hdr_sz + plen));
    }
    if !legacy && !record.has_block(0) {
        return Err(SiftError::corrupt_data("sift visibility map record missing block reference"));
    }
    resolve_snapshot_conflict(rec.snapshot_conflict_horizon, &rec.locator)?;
    let read = if record.makes_block(0) { RedoRead::New } else { RedoRead::ContentOrZeros };
    let mut block = record.redo(0, read)?;
    let Some(mut page) = block.page() else { return Ok(()) };
    let words = if legacy { words } else { record.block_data(0).unwrap_or_default() };
    if words.len() != plen {
        return Err(SiftError::corrupt_data(format!(
            "sift visibility map block data of {} bytes where {plen} are expected",
            words.len()
        )));
    }
    if page_is_new(&page) {
        page.init(0);
    }
    vm_page_redo_set_payload(&mut page, usize::from(rec.nwords), words)
        .map_err(|word| SiftError::invariant(format!("sift visibility map record with word {word}")))?;
    page.finish();
    Ok(())
}
fn redo_vm_clear(record: WalRecord<'_>) -> Result<(), SiftError> {
    let data = record.data();
    let (len, hdr_sz) = (data.len(), size_of::<CSiftXlVmClear>());
    if len != hdr_sz {
        return Err(vm_len_err(len, hdr_sz));
    }
    let rec = wal_record!(data, CSiftXlVmClear { locator, vblock, flags, pad });
    let mut block = record.redo(0, RedoRead::ContentOrZeros)?;
    let Some(mut page) = block.page() else { return Ok(()) };
    if page_is_new(&page) {
        page.init(0);
    }
    vm_page_clear_block(&mut page, rec.vblock, rec.flags);
    page.finish();
    Ok(())
}
pub extern "C" fn sift_rs_cf2_vm_redo(r: &mut sift_pg_sys::pg::XLogReaderState) {
    // SAFETY: PostgreSQL passes the reader at the record to replay.
    let record = unsafe { WalRecord::new(ptr::from_mut(r).cast()) };
    pg_call_res(None, || match record.op() {
        SIFT_XLOG_VM_SET => redo_vm_set(record),
        SIFT_XLOG_VM_CLEAR => redo_vm_clear(record),
        SIFT_XLOG_MF_INIT => redo_mf_init(record),
        SIFT_XLOG_PART_TAIL_SET => redo_part_tail(record),
        _ => Err(SiftError::invariant("sift_vm_redo: unknown op code")),
    });
}
fn describe_record(record: WalRecord<'_>) -> String {
    let data = record.data();
    match record.op() {
        SIFT_XLOG_PD_APPEND => CXlPdAppend::describe(data),
        SIFT_XLOG_PART_TAIL_SET if data.is_empty() => part_tail_desc(record.block_data(0).unwrap_or_default()),
        SIFT_XLOG_PART_TAIL_SET => part_tail_desc(data),
        SIFT_XLOG_MF_INIT => describe::<CSiftXlMfInit>(data, |data| {
            let rec = wal_record!(data, CSiftXlMfInit { opaque, used, pad });
            let (ptype, part) = (u16::at(&rec.opaque, 0), u32::at(&rec.opaque, 4));
            format!("type {ptype} part {part} gen {} used {}", u64::at(&rec.opaque, 8), rec.used)
        }),
        SIFT_XLOG_VM_SET => describe::<CSiftXlVmSet>(data, |data| {
            let rec =
                wal_record!(data, CSiftXlVmSet { locator, vm_blkno, snapshot_conflict_horizon, nwords, flags, pad });
            let CRelFileLocator { spc_oid, db_oid, rel_number } = rec.locator;
            let (page, words, horizon) = (rec.vm_blkno, rec.nwords, rec.snapshot_conflict_horizon);
            format!(
                "rel {spc_oid}/{db_oid}/{rel_number} page {page} words {words} horizon {horizon} flags 0x{:02X}",
                rec.flags
            )
        }),
        _ => describe::<CSiftXlVmClear>(data, |data| {
            let rec = wal_record!(data, CSiftXlVmClear { locator, vblock, flags, pad });
            let CRelFileLocator { spc_oid, db_oid, rel_number } = rec.locator;
            format!("rel {spc_oid}/{db_oid}/{rel_number} vblock {} flags 0x{:02X}", rec.vblock, rec.flags)
        }),
    }
}
pub extern "C" fn sift_rs_cf2_vm_desc(
    out_buf: &mut sift_pg_sys::pg::StringInfoData,
    r: &mut sift_pg_sys::pg::XLogReaderState,
) {
    // SAFETY: PostgreSQL passes the text to add to and the reader at the record to describe.
    let (mut text, record) =
        unsafe { (WalText::new(ptr::from_mut(out_buf).cast()), WalRecord::new(ptr::from_mut(r).cast())) };
    pg_call_res(None, || text.push(&describe_record(record)));
}
/* ---- SIFT_TESTING SQL dispatch ---- */
#[cfg(feature = "testing")]
pub extern "C" fn sift_rs_cf2_test_sql(
    which: u32,
    relid: u32,
    arg1: i64,
    out_val: Option<&mut i64>,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    let out_val = out_val.map_or(ptr::null_mut(), ptr::from_mut);
    let err = err.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        crate::guard::run_ffi(err, || {
            let is_idx = which == 0;
            let mut oa = pg_leaf!(Cf2OpenRelation; b0: is_idx, n0: relid);
            oa.try_call()?;
            let rel = oa.p0;
            let res = match which {
                0 => {
                    let meta = sift_pg_base::pg::pg_try_call(|| {
                        crate::f2::storage::root::rel::meta_ops::sift_col_meta_read(rel)
                    })?;
                    sift_f2_manifest::block_walk_ops::validate_meta_compat(
                        || (*rel.cast::<sift_abi::HostRel>()).name(),
                        meta.common.compat_flags,
                        meta.common.ro_compat_flags,
                        arg1 as u64,
                        false,
                    )
                }
                1 => {
                    *out_val = i64::from(crate::manifest::mf::rt_read::sift_rs_test_f2_middle_leaf(
                        &*rel.cast::<sift_abi::HostRel>(),
                    ));
                    Ok(())
                }
                2 => {
                    crate::manifest::fsm::rt_sweep::note_orphans(&*rel.cast::<sift_abi::HostRel>());
                    Ok(())
                }
                3 | 4 => {
                    let b = crate::manifest::rt::io_meta::blk_read_inner(
                        &*rel.cast::<sift_abi::HostRel>(),
                        1,
                        BUFFER_LOCK_SHARE,
                    )?;
                    let page = crate::f2::manifest::core_f2_wrap::sift_f2_pg_buf_page(b);
                    let swept_start = u32::at(&**page, SIFT_PAGE_DATA_OFFSET + 104);
                    UnlockReleaseBuffer(b);
                    *out_val = if which == 3 {
                        i64::from(swept_start)
                    } else {
                        i64::from(swept_start == super::core_f2_dsm_rt::orphan_hints_life()?)
                    };
                    Ok(())
                }
                _ => Ok(()),
            };
            if is_idx {
                index_close(rel.cast(), sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw());
            } else {
                relation_close(rel.cast(), sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw());
            }
            res
        })
    }
}
