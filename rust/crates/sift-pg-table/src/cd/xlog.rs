use crate::cd::compact::{CSiftColDeltaBatch, CSiftColDeltaEntryHdr};
use crate::cd::dir_cov_pg::{
    CSiftCdCoverage, CSiftColDeltaDirEntry, SIFT_CDDIR_MAX_ENTRIES, sift_cddir_page_widen_last,
};
use crate::common::SIFT_XL_CDDIR_NEW_PAGE;
use crate::host::{
    sift_col_delta_batch_add, sift_col_delta_batch_free, sift_col_delta_rec_check, sift_f2_pg_buf_blkno,
    sift_f2_pg_buf_page, sift_f2_pg_rel_needs_wal, sift_f2_pg_xlog_finish_try, sift_f2_pg_xlog_register_try,
    sift_f2_pg_xlog_start_try, sift_part_append_counter, sift_part_cd_append_counter,
};
use crate::leaf::cd::helpers::{sift_rs_cddir_apply_both, sift_rs_cddir_apply_tail, sift_rs_cdxl_apply};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt as _};
use sift_pg_base::pg::guard;
use sift_pg_base::pg::wal::{RedoRead, WalField, WalRecord, WalText, describe};
use sift_pg_base::wal_record;
use sift_pg_sys::pg::XLogReaderState;
use std::ffi::CString;
const SIFT_XL_CDDIR_HAS_TAIL: u16 = 1 << 1;
use crate::common::{SIFT_XL_CDDIR_PREFIX, SIFT_XL_CDDIR_V2_COV};
const SIFT_XL_CDDIR_KNOWN: u16 = 0x01FF;
use crate::leaf::cd_disk::cdxl_damage_try;
pub use sift_table_f2::cd_xlog_abi_types::{
    CSiftColDeltaAnchor, CSiftXlCdAppend, CSiftXlCddirAppend, CSiftXlCddirNewHdr,
};
sift_pg_base::pg_status! {
    fn sift_r3_cdxl_append_try(rel: *mut HostRel, buf: c_int, dbuf: c_int, b: *const CSiftColDeltaBatch, rec: *const CSiftXlCdAppend);
    fn sift_r3_cdxl_cddir_append_try(rel: *mut HostRel, dbuf: c_int, tbuf: c_int, rec: *const CSiftXlCddirAppend, newhdr: *const CSiftXlCddirNewHdr, ents: *const c_void, cov: *const c_void, ncov: u32, part_id_out: *mut u32);
}
fn raise_damage(msg: &str) -> sift_host::SiftError {
    let c_msg = CString::new(msg).unwrap_or_default();
    cdxl_damage_try(&c_msg).err().unwrap_or_else(|| sift_host::SiftError::invariant(msg))
}
type PageArr = [u8; sift_abi::SIFT_RS_BLCKSZ];
pub fn sift_rs_col_delta_xlog_append(
    rel: &HostRel,
    buf: c_int,
    dbuf: c_int,
    b: &CSiftColDeltaBatch,
) -> Result<(), sift_host::SiftError> {
    let flags = crate::leaf::rel_flags(rel);
    unsafe {
        if sift_f2_pg_rel_needs_wal(rel) && (flags & 32) == 0 {
            let mut x = crate::types::CSiftXlog::default();
            sift_f2_pg_xlog_start_try(Some(rel), &mut x)?;
            let (mut p0, mut p1) = (ptr::null_mut(), ptr::null_mut());
            sift_f2_pg_xlog_register_try(&mut x, buf, 0, &mut p0)?;
            if dbuf != 0 {
                sift_f2_pg_xlog_register_try(&mut x, dbuf, 0, &mut p1)?;
            }
            sift_rs_cdxl_apply(p0.cast::<PageArr>().as_mut(), p1.cast::<PageArr>().as_mut(), Some(b));
            sift_f2_pg_xlog_finish_try(&mut x)?;
            return Ok(());
        }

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
        host_result!(sift_r3_cdxl_append_try(rel.as_ptr(), buf, dbuf, b, &rec))?;
    }
    Ok(())
}
const SIFT_XLOG_CD_APPEND_ONE: u8 = 0x40;
const SIFT_XLOG_CDDIR_APPEND: u8 = 0xA0;
/// A record of one entry is its transaction id and the entry.
const ONE_ENTRY: usize = size_of::<u64>();
fn parse_append(data: &[u8]) -> CSiftXlCdAppend {
    wal_record!(
        data,
        CSiftXlCdAppend {
            nbytes,
            nentries,
            page_flags,
            dir_flags,
            pad,
            granule_lo,
            granule_hi,
            pad2,
            part_gen,
            min_xid,
            max_xid,
            part_gen_bloom,
            attnum_bloom,
            tid_bloom,
        }
    )
}
fn parse_dir_append(data: &[u8]) -> CSiftXlCddirAppend {
    wal_record!(data, CSiftXlCddirAppend { min_xid, max_xid, prev_total_delta_pages, nentries, flags })
}
fn parse_dir_entry(data: &[u8]) -> CSiftColDeltaDirEntry {
    wal_record!(data, CSiftColDeltaDirEntry { blkno, nrecs, flags, part_gen, granule_lo, granule_hi, attnum_bloom })
}
fn parse_coverage(data: &[u8]) -> CSiftCdCoverage {
    wal_record!(data, CSiftCdCoverage { part_gen, word_no, page_ordinal, flags, granules })
}
/// The batch of a record with one entry, in memory of the current context.
fn batch_of_one(data: &[u8]) -> Result<CSiftColDeltaBatch, SiftError> {
    let len = data.len();
    if len < ONE_ENTRY + size_of::<CSiftColDeltaEntryHdr>() {
        return Err(raise_damage(&format!("sift single column delta append record of {len} bytes")));
    }
    let entry = &data[ONE_ENTRY..];
    let bytes = usize::from(u16::at(entry, offset_of!(CSiftColDeltaEntryHdr, rec_bytes)));
    let mut batch = CSiftColDeltaBatch::default();
    // SAFETY: `entry` has `bytes` bytes; once checked, the batch copies it.
    unsafe {
        if bytes != entry.len() || !sift_col_delta_rec_check(entry.as_ptr(), bytes as u32).is_null() {
            return Err(raise_damage("sift single column delta append record with invalid payload"));
        }
        guard(|| sift_col_delta_batch_add(&raw mut batch, u64::at(data, 0), entry.as_ptr()))?;
    }
    Ok(batch)
}
/// The batch of a record. It borrows its entries, and its appliers only read them.
fn batch_of_many(data: &[u8]) -> Result<CSiftColDeltaBatch, SiftError> {
    let len = data.len();
    let damage = || raise_damage(&format!("sift column delta append record of {len} bytes"));
    if len < size_of::<CSiftXlCdAppend>() {
        return Err(damage());
    }
    let (rec, entries) = (parse_append(data), &data[size_of::<CSiftXlCdAppend>()..]);
    if entries.len() != rec.nbytes as usize {
        return Err(damage());
    }
    Ok(CSiftColDeltaBatch {
        bytes: entries.as_ptr().cast_mut(),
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
    })
}
fn col_delta_append_redo(record: WalRecord<'_>) -> Result<(), SiftError> {
    let one = record.op() == SIFT_XLOG_CD_APPEND_ONE;
    let mut batch = if one { batch_of_one(record.data()) } else { batch_of_many(record.data()) }?;
    // SAFETY: each redo page is exclusively owned by this backend; `batch` holds valid entries and owns its memory when `one`.
    unsafe {
        let mut deltas = record.redo(0, RedoRead::Content)?;
        if let Some(mut page) = deltas.page() {
            guard(|| sift_rs_cdxl_apply(page.as_mut_ptr().cast::<PageArr>().as_mut(), None, Some(&batch)))?;
            page.finish();
        }
        if record.has_block(1) {
            let mut directory = record.redo(1, RedoRead::Content)?;
            if let Some(mut page) = directory.page() {
                guard(|| sift_cddir_page_widen_last(page.as_mut_ptr().cast::<PageArr>().as_mut(), Some(&batch)))?;
                page.finish();
            }
        }
        drop(deltas);
        if one {
            guard(|| sift_col_delta_batch_free(&raw mut batch))?;
        }
    }
    Ok(())
}
fn describe_append(record: WalRecord<'_>) -> String {
    let data = record.data();
    match record.op() {
        SIFT_XLOG_CD_APPEND_ONE => format!("bytes {} entries 1", data.len().saturating_sub(ONE_ENTRY)),
        SIFT_XLOG_CDDIR_APPEND => describe::<CSiftXlCddirAppend>(data, |data| {
            let rec = parse_dir_append(data);
            format!("prev {} nentries {} flags 0x{:04X}", rec.prev_total_delta_pages, rec.nentries, rec.flags)
        }),
        _ => describe::<CSiftXlCdAppend>(data, |data| {
            let rec = parse_append(data);
            format!(
                "bytes {} entries {} part_gen {} granules {}-{} flags 0x{:04X} dir_flags 0x{:04X}",
                rec.nbytes, rec.nentries, rec.part_gen, rec.granule_lo, rec.granule_hi, rec.page_flags, rec.dir_flags
            )
        }),
    }
}
pub fn sift_rs_cddir_xlog_append(
    rel: &HostRel,
    bufs: (c_int, c_int),
    rec: &CSiftXlCddirAppend,
    newhdr: Option<&CSiftXlCddirNewHdr>,
    ents: Option<PgRef<'_, CSiftColDeltaDirEntry>>,
    cov_slice: (Option<PgRef<'_, CSiftCdCoverage>>, u32),
) -> Result<(), sift_host::SiftError> {
    let (dbuf, tbuf) = bufs;
    let (cov, ncov) = cov_slice;
    let (newhdr_ptr, ents_ptr, cov_ptr) = (newhdr.map_or(ptr::null(), ptr::from_ref), ents.as_ptr(), cov.as_ptr());
    unsafe {
        let (loc, flags) = (crate::leaf::file_locator(rel), crate::leaf::rel_flags(rel));
        let is_new = (rec.flags & SIFT_XL_CDDIR_NEW_PAGE) != 0;
        let has_tail = (rec.flags & SIFT_XL_CDDIR_HAS_TAIL) != 0;
        let pid = if has_tail { sift_f2_pg_buf_page(tbuf).add(8180).cast::<u32>().read_unaligned() } else { 0 };
        if sift_f2_pg_rel_needs_wal(rel) && (flags & 32) == 0 {
            let dblk = sift_f2_pg_buf_blkno(dbuf);
            let mut x = crate::types::CSiftXlog::default();
            sift_f2_pg_xlog_start_try(Some(rel), &mut x)?;
            let (mut dp, mut tp) = (ptr::null_mut(), ptr::null_mut());
            sift_f2_pg_xlog_register_try(&mut x, dbuf, i32::from(is_new), &mut dp)?;
            if has_tail {
                sift_f2_pg_xlog_register_try(&mut x, tbuf, 0, &mut tp)?;
            }
            sift_rs_cddir_apply_both(dp, dblk, tp, rec, newhdr_ptr, ents_ptr, cov_ptr, ncov);
            sift_f2_pg_xlog_finish_try(&mut x)?;
        } else {
            let (rp, ep, cp) = (rel.as_ptr(), ents_ptr.cast(), cov_ptr.cast());
            sift_pg_base::guard::host_out(0u32, |out, eb| {
                sift_r3_cdxl_cddir_append_try(rp, dbuf, tbuf, rec, newhdr_ptr, ep, cp, ncov, out, eb)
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
/// An append to a page of the directory, as its record holds it.
struct DirAppend {
    rec: CSiftXlCddirAppend,
    new_page: Option<CSiftXlCddirNewHdr>,
    entries: Vec<CSiftColDeltaDirEntry>,
    coverage: Vec<CSiftCdCoverage>,
}
impl DirAppend {
    fn parse(data: &[u8]) -> Result<Self, SiftError> {
        const ENTRY: usize = size_of::<CSiftColDeltaDirEntry>();
        const COVERAGE: usize = size_of::<CSiftCdCoverage>();
        let len = data.len();
        if len < size_of::<CSiftXlCddirAppend>() {
            return Err(raise_damage(&format!("sift cddir append record of {len} bytes")));
        }
        let rec = parse_dir_append(data);
        let is_new = (rec.flags & SIFT_XL_CDDIR_NEW_PAGE) != 0;
        let has_prefix = (rec.flags & SIFT_XL_CDDIR_PREFIX) != 0;
        if (!is_new && has_prefix)
            || (rec.flags & !SIFT_XL_CDDIR_KNOWN) != 0
            || rec.nentries == 0
            || u32::from(rec.nentries) > SIFT_CDDIR_MAX_ENTRIES
        {
            return Err(raise_damage(&format!(
                "sift cddir append record has invalid flags 0x{:04X} or entries {}",
                rec.flags, rec.nentries
            )));
        }
        let header = match (is_new, has_prefix) {
            (false, _) => 0,
            (true, true) => size_of::<CSiftXlCddirNewHdr>(),
            (true, false) => offset_of!(CSiftXlCddirNewHdr, prefix),
        };
        let entries_at = size_of::<CSiftXlCddirAppend>() + header;
        let mut need = entries_at + usize::from(rec.nentries) * ENTRY;
        let mut coverage_at = need;
        if (rec.flags & SIFT_XL_CDDIR_V2_COV) != 0 {
            coverage_at += size_of::<u32>();
            if len < coverage_at {
                return Err(raise_damage(&format!(
                    "sift cddir v2 append record of {len} bytes (expected at least {coverage_at})"
                )));
            }
            need = coverage_at + u32::at(data, need) as usize * COVERAGE;
        }
        if len != need {
            return Err(raise_damage(&format!("sift cddir append record of {len} bytes (expected {need})")));
        }
        let new_page = is_new.then(|| {
            let header = &data[size_of::<CSiftXlCddirAppend>()..];
            CSiftXlCddirNewHdr {
                page_gen: u64::at(header, offset_of!(CSiftXlCddirNewHdr, page_gen)),
                part_id: u32::at(header, offset_of!(CSiftXlCddirNewHdr, part_id)),
                next_dir_blk: u32::at(header, offset_of!(CSiftXlCddirNewHdr, next_dir_blk)),
                prefix: if has_prefix { u64::at(header, offset_of!(CSiftXlCddirNewHdr, prefix)) } else { 0 },
            }
        });
        let entries = data[entries_at..].chunks_exact(ENTRY).take(usize::from(rec.nentries)).map(parse_dir_entry);
        let coverage = data[coverage_at..].chunks_exact(COVERAGE).map(parse_coverage);
        Ok(Self { rec, new_page, entries: entries.collect(), coverage: coverage.collect() })
    }
}
fn cddir_append_redo(record: WalRecord<'_>) -> Result<(), SiftError> {
    let append = DirAppend::parse(record.data())?;
    let rec = &raw const append.rec;
    let read = if append.new_page.is_some() { RedoRead::New } else { RedoRead::Content };
    let mut directory = record.redo(0, read)?;
    let Some(block) = record.block_number(0) else {
        return Err(raise_damage("sift cddir append record missing block reference"));
    };
    // SAFETY: each redo page is exclusively owned by this backend; lists match the parsed record lengths.
    unsafe {
        if let Some(mut page) = directory.page() {
            let header = append.new_page.as_ref().map_or(ptr::null(), ptr::from_ref);
            let (entries, coverage) = (append.entries.as_ptr(), append.coverage.as_ptr());
            let ncov = append.coverage.len() as u32;
            guard(|| {
                sift_rs_cddir_apply_both(
                    page.as_mut_ptr(),
                    block,
                    ptr::null_mut(),
                    rec,
                    header,
                    entries,
                    coverage,
                    ncov,
                );
            })?;
            page.finish();
        }
        if (append.rec.flags & SIFT_XL_CDDIR_HAS_TAIL) != 0 && record.has_block(1) {
            let mut tail = record.redo(1, RedoRead::Content)?;
            if let Some(mut page) = tail.page() {
                let total = append.rec.prev_total_delta_pages.wrapping_add(u32::from(append.rec.nentries));
                guard(|| {
                    sift_rs_cddir_apply_tail(page.as_mut_ptr().cast::<PageArr>().as_mut(), block, total, rec.as_ref())
                })?;
                page.finish();
            }
        }
    }
    Ok(())
}
pub extern "C" fn sift_col_delta_append_redo(reader: Option<PgRef<'_, XLogReaderState>>) {
    // SAFETY: PostgreSQL passes the reader at the record to replay.
    unsafe {
        let record = WalRecord::new(reader.as_ptr().cast());
        let redo = if record.op() == SIFT_XLOG_CDDIR_APPEND { cddir_append_redo } else { col_delta_append_redo };
        crate::am::pg_void(None, || redo(record));
    }
}
pub extern "C" fn sift_col_delta_append_desc(
    text: Option<PgRef<'_, sift_pg_sys::pg::StringInfoData>>,
    reader: Option<PgRef<'_, XLogReaderState>>,
) {
    // SAFETY: PostgreSQL passes the text to add to and the reader at the record to describe.
    unsafe {
        let (mut text, record) = (WalText::new(text.as_ptr().cast()), WalRecord::new(reader.as_ptr().cast()));
        crate::am::pg_void(None, || text.push(&describe_append(record)));
    }
}
