//! Thin C-ABI FFI shim driving `#![forbid(unsafe_code)]`
//! `sift_table_f2::col_delta::disk_ops` from `src/table/f2/col_delta/dir_pg_ext.c`
//! and `dir_pg.c` via a single `SIFT_HOST_TRY` host-op dispatcher.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_table_f2::col_delta::dir_cov::{
    self, DIR_ENTRY_SIZE, DIR_HDR_SIZE, DirHdr, PAGE_DATA_OFF,
};
use sift_table_f2::col_delta::disk_ops::{
    self, BatchDirSummary, DirEntryItem, DirHeadSnapshot, DiskDirHost, XlCddirAppendRec,
    XlCddirNewHdrRec,
};

use crate::ffi_guard;
use crate::r3_tbl2_ffi::cd_compact::CSiftColDeltaBatch;
use crate::r3_tbl2_ffi::cd_dir_cov::CSiftCdCoverage;
use crate::r3_tbl2_ffi::cd_dir_io::{
    sift_rs_cddir_cov_batches_extract, sift_rs_cddir_cov_chunk_take, sift_rs_cddir_parts_summary,
};
use crate::r3_tbl2_ffi::cd_point::sift_rs_col_delta_index_pages;
use crate::table_core::host_helpers::host_free;

use crate::guard::{opt_slice, opt_slice_mut};
pub use crate::r3_tbl2_ffi::cd_xlog::CSiftXlCddirAppend;
pub use crate::r3_tbl2_ffi::cd_xlog::CSiftXlCddirNewHdr;
use crate::table_core::cd::dir_cov::CSiftColDeltaDirEntry;
use crate::table_core::common::host_err;

/// Unified argument packet for the single `SIFT_HOST_TRY` C dispatcher in `dir_pg_ext.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDiskOpArg {
    pub blk: u32,
    pub next_blk: u32,
    pub u32_a: u32,
    pub u32_b: u32,
    pub u64_a: u64,
    pub u64_b: u64,
    pub u64_c: u64,
    pub i32_a: c_int,
    pub flag_a: bool,
    pub flag_b: bool,
    pub page_out: *const c_char,
    pub xl: *const CSiftXlCddirAppend,
    pub nh: *const CSiftXlCddirNewHdr,
    pub ents: *const CSiftColDeltaDirEntry,
    pub cov: *const CSiftCdCoverage,
    pub blks: *const u32,
}

impl Default for CDiskOpArg {
    fn default() -> Self {
        Self {
            blk: 0,
            next_blk: 0,
            u32_a: 0,
            u32_b: 0,
            u64_a: 0,
            u64_b: 0,
            u64_c: 0,
            i32_a: 0,
            flag_a: false,
            flag_b: false,
            page_out: ptr::null(),
            xl: ptr::null(),
            nh: ptr::null(),
            ents: ptr::null(),
            cov: ptr::null(),
            blks: ptr::null(),
        }
    }
}

pub type DiskOpFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    op: c_int,
    arg: *mut CDiskOpArg,
    err: *mut SiftErrBuf,
) -> SiftStatus;

const DD_OP_LOCK_HEAD: c_int = 1;
const DD_OP_UNLOCK_HEAD: c_int = 2;
const DD_OP_TEST_FAULT: c_int = 3;
const DD_OP_APPEND_INPL: c_int = 4;
const DD_OP_APPEND_UNPUB: c_int = 5;
const DD_OP_ALLOC_META: c_int = 6;
const DD_OP_RESERVE_GENS: c_int = 7;
const DD_OP_LOCK_TAIL: c_int = 8;
const DD_OP_UNLOCK_TAIL: c_int = 9;
const DD_OP_WRITE_OVF_TAIL: c_int = 10;
const DD_OP_FORMAT_PAGE: c_int = 11;
const DD_OP_CLEANUP_ERR: c_int = 12;
const DD_OP_RECORD_RESULT: c_int = 13;

#[inline]
fn to_c_entry(e: &DirEntryItem) -> CSiftColDeltaDirEntry {
    CSiftColDeltaDirEntry {
        blkno: e.blkno,
        nrecs: e.nrecs,
        flags: e.flags,
        part_gen: e.part_gen,
        granule_lo: e.granule_lo,
        granule_hi: e.granule_hi,
        attnum_bloom: e.attnum_bloom,
    }
}

#[inline]
fn to_c_xl(xl: &XlCddirAppendRec) -> CSiftXlCddirAppend {
    CSiftXlCddirAppend {
        min_xid: xl.min_xid,
        max_xid: xl.max_xid,
        prev_total_delta_pages: xl.prev_total_delta_pages,
        nentries: xl.nentries,
        flags: xl.flags,
    }
}

struct PgDiskDirHost {
    ctx: *mut c_void,
    rel: *mut c_void,
    part_id: u32,
    blks: *const u32,
    parts: *const CSiftColDeltaBatch,
    n: usize,
    op_fn: DiskOpFn,
    head_page: *const c_char,
    acov: *mut CSiftCdCoverage,
    ancov: u32,
}

impl Drop for PgDiskDirHost {
    fn drop(&mut self) {
        if !self.acov.is_null() {
            // SAFETY: `acov` was allocated by `sift_rs_cddir_cov_batches_extract` via `palloc`.
            unsafe { host_free(self.acov.cast()) };
            self.acov = ptr::null_mut();
        }
    }
}

impl PgDiskDirHost {
    #[inline]
    fn check(&self, st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
        if st == SiftStatus::Ok {
            Ok(())
        } else {
            Err(host_err(st, eb))
        }
    }

    #[inline]
    fn call_op(&self, op: c_int, arg: &mut CDiskOpArg) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `op_fn` wraps all PG operations in `SIFT_HOST_TRY`.
        let st = unsafe { (self.op_fn)(self.ctx, op, arg, &mut eb) };
        self.check(st, &eb)
    }

    fn extract_cov_range(
        &self,
        at: usize,
        len: usize,
        first_ord: u32,
    ) -> Result<(*mut CSiftCdCoverage, u32), SiftError> {
        let mut cov: *mut CSiftCdCoverage = ptr::null_mut();
        let mut ncov = 0u32;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `blks + at` and `parts + at` have `len` readable entries.
        let st = unsafe {
            sift_rs_cddir_cov_batches_extract(
                self.rel,
                self.blks.add(at),
                self.parts.add(at),
                len as c_int,
                first_ord,
                &mut ncov,
                &mut cov,
                &mut eb,
            )
        };
        self.check(st, &eb)?;
        Ok((cov, ncov))
    }

    fn run_cov_op(
        &self,
        at: usize,
        len: usize,
        first_ord: u32,
        v2: bool,
        f: impl FnOnce(*mut CSiftCdCoverage, u32) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let (cov, ncov) = if v2 {
            self.extract_cov_range(at, len, first_ord)?
        } else {
            (ptr::null_mut(), 0)
        };
        let res = f(cov, ncov);
        if !cov.is_null() {
            // SAFETY: frees temporary `palloc` coverage array.
            unsafe { host_free(cov.cast()) };
        }
        res
    }
}

impl DiskDirHost for PgDiskDirHost {
    fn index_pages(&mut self, head_blk: u32, n: usize) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: delegates directly to `r3_tbl2_ffi::cd_point::sift_rs_col_delta_index_pages`.
        let st = unsafe {
            sift_rs_col_delta_index_pages(self.rel, self.part_id, head_blk, n as c_int, &mut eb)
        };
        self.check(st, &eb)
    }

    fn lock_and_check_head(
        &mut self,
        dh: u32,
        share_lock: bool,
        _n: usize,
    ) -> Result<(DirHeadSnapshot, bool), SiftError> {
        let mut arg = CDiskOpArg {
            blk: dh,
            flag_a: share_lock,
            ..CDiskOpArg::default()
        };
        self.call_op(DD_OP_LOCK_HEAD, &mut arg)?;
        self.head_page = arg.page_out;
        // SAFETY: `head_page` points to the locked 8192-byte directory page.
        let page = unsafe { opt_slice(self.head_page.cast::<u8>(), SIFT_RS_BLCKSZ) };
        let hdr = DirHdr::decode_le(&page[PAGE_DATA_OFF..]);
        let is_v2 = dir_cov::page_is_v2(page);
        let prefix = if (hdr.flags & 1) != 0 {
            hdr.chain_mask
        } else {
            u32::MAX
        };
        Ok((
            DirHeadSnapshot {
                hdr,
                is_v2,
                prefix,
                room_ok: false,
            },
            true,
        ))
    }

    fn check_v2_room(&mut self, fit: usize, total_delta: u32) -> Result<bool, SiftError> {
        let (cov, ncov) = self.extract_cov_range(0, self.n, total_delta)?;
        self.acov = cov;
        self.ancov = ncov;
        // SAFETY: `self.head_page` points to the locked 8192-byte directory page.
        let page = unsafe { opt_slice(self.head_page.cast::<u8>(), SIFT_RS_BLCKSZ) };
        Ok(dir_cov::cov_page_room(page, fit as i32, ncov))
    }

    fn unlock_head(&mut self) {
        self.head_page = ptr::null();
        let mut arg = CDiskOpArg::default();
        let _ = self.call_op(DD_OP_UNLOCK_HEAD, &mut arg);
    }

    fn parts_summary(&mut self, at: usize, len: usize) -> (u64, u64, u16) {
        let (mut lo, mut hi, mut tb) = (0u64, 0u64, 0u16);
        // SAFETY: `self.parts + at` has `len` readable entries.
        unsafe {
            sift_rs_cddir_parts_summary(
                self.parts.add(at),
                len as c_int,
                &mut lo,
                &mut hi,
                &mut tb,
            );
        }
        (lo, hi, tb)
    }

    fn test_fault_commit(&mut self) -> Result<(), SiftError> {
        let mut arg = CDiskOpArg {
            i32_a: 0,
            ..CDiskOpArg::default()
        };
        self.call_op(DD_OP_TEST_FAULT, &mut arg)
    }

    fn test_fault_ovf_split(&mut self) -> Result<(), SiftError> {
        let mut arg = CDiskOpArg {
            i32_a: 1,
            ..CDiskOpArg::default()
        };
        self.call_op(DD_OP_TEST_FAULT, &mut arg)
    }

    fn append_inpl_fast(
        &mut self,
        xl: &XlCddirAppendRec,
        ents: &[DirEntryItem],
        _v2: bool,
    ) -> Result<(), SiftError> {
        let c_ents: Vec<CSiftColDeltaDirEntry> = ents.iter().map(to_c_entry).collect();
        let c_xl = to_c_xl(xl);
        let mut arg = CDiskOpArg {
            xl: &c_xl,
            ents: c_ents.as_ptr(),
            cov: self.acov,
            u32_a: self.ancov,
            ..CDiskOpArg::default()
        };
        self.head_page = ptr::null();
        self.call_op(DD_OP_APPEND_INPL, &mut arg)
    }

    fn append_unpub_head(
        &mut self,
        ents: &[DirEntryItem],
        v2: bool,
        prev_total: u32,
        lo: u64,
        hi: u64,
    ) -> Result<(), SiftError> {
        let c_ents: Vec<CSiftColDeltaDirEntry> = ents.iter().map(to_c_entry).collect();
        let mut arg = CDiskOpArg {
            ents: c_ents.as_ptr(),
            i32_a: c_ents.len() as c_int,
            flag_a: v2,
            cov: self.acov,
            u32_a: self.ancov,
            u32_b: prev_total,
            u64_a: lo,
            u64_b: hi,
            ..CDiskOpArg::default()
        };
        self.head_page = ptr::null();
        self.call_op(DD_OP_APPEND_UNPUB, &mut arg)
    }

    fn copy_cow_entries(
        &mut self,
        old_nentries: usize,
        add_ents: &[DirEntryItem],
    ) -> Result<Vec<DirEntryItem>, SiftError> {
        // SAFETY: `self.head_page` points to the locked 8192-byte directory page.
        let page = unsafe { opt_slice(self.head_page.cast::<u8>(), SIFT_RS_BLCKSZ) };
        let start = PAGE_DATA_OFF + DIR_HDR_SIZE;
        let mut out = Vec::with_capacity(old_nentries + add_ents.len());
        for i in 0..old_nentries {
            let off = start + i * DIR_ENTRY_SIZE;
            out.push(DirEntryItem::decode_le(&page[off..off + DIR_ENTRY_SIZE]));
        }
        out.extend_from_slice(add_ents);
        Ok(out)
    }

    fn cov_chunk_take(
        &mut self,
        at: usize,
        rem: usize,
        first_ord: u32,
    ) -> Result<usize, SiftError> {
        let mut cov: *mut CSiftCdCoverage = ptr::null_mut();
        let mut ncov = 0u32;
        let mut tk: c_int = 1;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: delegates directly to `r3_tbl2_ffi::cd_dir_io::sift_rs_cddir_cov_chunk_take` and frees temp buffer.
        let st = unsafe {
            let (blks, parts) = (self.blks.add(at), self.parts.add(at));
            let s = sift_rs_cddir_cov_chunk_take(
                self.rel,
                blks,
                parts,
                rem as c_int,
                first_ord,
                &mut cov,
                &mut ncov,
                &mut tk,
                &mut eb,
            );
            if !cov.is_null() {
                host_free(cov.cast());
            }
            s
        };
        self.check(st, &eb)?;
        Ok(tk.max(1) as usize)
    }

    fn alloc_meta_page(&mut self) -> Result<u32, SiftError> {
        let mut arg = CDiskOpArg::default();
        self.call_op(DD_OP_ALLOC_META, &mut arg)?;
        Ok(arg.blk)
    }

    fn reserve_gens(&mut self, count: u32) -> Result<u64, SiftError> {
        let mut arg = CDiskOpArg {
            u32_a: count,
            ..CDiskOpArg::default()
        };
        self.call_op(DD_OP_RESERVE_GENS, &mut arg)?;
        Ok(arg.u64_a)
    }

    fn lock_tail(&mut self) -> Result<(), SiftError> {
        let mut arg = CDiskOpArg::default();
        self.call_op(DD_OP_LOCK_TAIL, &mut arg)
    }

    fn unlock_tail(&mut self) {
        let mut arg = CDiskOpArg::default();
        let _ = self.call_op(DD_OP_UNLOCK_TAIL, &mut arg);
    }

    fn write_ovf_tail_commit(
        &mut self,
        blk: u32,
        xl: &XlCddirAppendRec,
        nh: &XlCddirNewHdrRec,
        ents: &[DirEntryItem],
        at: usize,
        v2: bool,
    ) -> Result<(), SiftError> {
        let c_ents: Vec<CSiftColDeltaDirEntry> = ents.iter().map(to_c_entry).collect();
        let c_xl = to_c_xl(xl);
        let c_nh = CSiftXlCddirNewHdr {
            page_gen: nh.gen_id,
            part_id: nh.part_id,
            next_dir_blk: nh.next_dir_blk,
            prefix: nh.prefix,
        };
        self.run_cov_op(
            at,
            ents.len(),
            xl.prev_total_delta_pages,
            v2,
            |cov, ncov| {
                let mut arg = CDiskOpArg {
                    blk,
                    xl: &c_xl,
                    nh: &c_nh,
                    ents: c_ents.as_ptr(),
                    cov,
                    u32_a: ncov,
                    ..CDiskOpArg::default()
                };
                self.call_op(DD_OP_WRITE_OVF_TAIL, &mut arg)
            },
        )
    }

    fn format_dir_page(
        &mut self,
        blk: u32,
        gen_id: u64,
        next_dir_blk: u32,
        pages_before: u32,
        prefix: u32,
        ents: &[DirEntryItem],
        at: usize,
        v2: bool,
        lo: u64,
        hi: u64,
    ) -> Result<(), SiftError> {
        let c_ents: Vec<CSiftColDeltaDirEntry> = ents.iter().map(to_c_entry).collect();
        self.run_cov_op(at, ents.len(), pages_before, v2, |cov, ncov| {
            let mut arg = CDiskOpArg {
                blk,
                next_blk: next_dir_blk,
                u32_a: ncov,
                u32_b: pages_before,
                u64_a: gen_id,
                u64_b: lo,
                u64_c: hi,
                i32_a: c_ents.len() as c_int,
                flag_a: v2,
                ents: c_ents.as_ptr(),
                cov,
                blks: ptr::without_provenance(prefix as usize),
                ..CDiskOpArg::default()
            };
            self.call_op(DD_OP_FORMAT_PAGE, &mut arg)
        })
    }

    fn cleanup_on_error(&mut self, created: &[u32]) {
        self.head_page = ptr::null();
        let mut arg = CDiskOpArg {
            blks: created.as_ptr(),
            i32_a: created.len() as c_int,
            ..CDiskOpArg::default()
        };
        let _ = self.call_op(DD_OP_CLEANUP_ERR, &mut arg);
    }
}

/// Runs the full `disk_dir_add` state machine in `#![forbid(unsafe_code)]` Rust.
///
/// # Safety
/// `rel`, `blks`, `parts`, `alloc_blks`, `head_out`, and `err` must be valid pointers.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_disk_dir_add(
    ctx: *mut c_void,
    rel: *mut c_void,
    op_fn: DiskOpFn,
    part_id: u32,
    is_index: bool,
    dh: u32,
    blks: *const u32,
    parts: *const CSiftColDeltaBatch,
    n: c_int,
    alloc_blks: *const u32,
    nalloc: c_int,
    has_capture: bool,
    tail_blk: u32,
    head_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let count = n.max(0) as usize;
        // SAFETY: caller guarantees `blks`, `parts`, and `alloc_blks` are readable for their counts.
        let (blk_slice, part_slice, allocs) = unsafe {
            (
                opt_slice(blks, count),
                opt_slice(parts, count),
                opt_slice(alloc_blks, nalloc.max(0) as usize),
            )
        };
        let summaries: Vec<BatchDirSummary> = blk_slice
            .iter()
            .zip(part_slice.iter())
            .map(|(&blkno, b)| BatchDirSummary {
                blkno,
                nentries: b.nentries,
                dir_flags: b.dir_flags,
                page_flags: b.page_flags,
                part_gen: b.part_gen,
                granule_lo: b.granule_lo,
                granule_hi: b.granule_hi,
                attnum_bloom: b.attnum_bloom,
            })
            .collect();
        let mut host = PgDiskDirHost {
            ctx,
            rel,
            part_id,
            blks,
            parts,
            n: count,
            op_fn,
            head_page: ptr::null(),
            acov: ptr::null_mut(),
            ancov: 0,
        };
        let res = disk_ops::run_disk_dir_add(
            &mut host,
            part_id,
            is_index,
            dh,
            &summaries,
            allocs,
            has_capture,
            tail_blk,
        )?;
        let mut rec_arg = CDiskOpArg {
            blk: dh,
            flag_a: res.tail_committed,
            flag_b: res.replaced_head,
            blks: res.created_blks.as_ptr(),
            i32_a: res.created_blks.len() as c_int,
            ..CDiskOpArg::default()
        };
        host.call_op(DD_OP_RECORD_RESULT, &mut rec_arg)?;
        // SAFETY: `head_out` is writable.
        unsafe { *head_out = res.new_head };
        Ok(())
    })
}

/// Checks whether a promoted directory page fits CDDIR v2 format.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_cddir_promote_fits_v2(npages: c_int, ncov: u32) -> bool {
    disk_ops::promote_fits_v2(npages.max(0) as usize, ncov as usize)
}

/// Initializes a CDDIR v2 page payload in safe Rust (caller seals page after).
///
/// # Safety
/// `page` must point to an 8192-byte writable page.
pub unsafe extern "C" fn sift_rs_cddir_cov_page_init_payload(
    page: *mut c_char,
    next_dir_blk: u32,
    pages_before: u32,
    part_id: u32,
) {
    // SAFETY: `page` points to an 8192-byte writable page when non-null.
    let buf = unsafe { opt_slice_mut(page.cast::<u8>(), SIFT_RS_BLCKSZ) };
    disk_ops::init_v2_dir_page_payload(buf, next_dir_blk, pages_before, part_id);
}
