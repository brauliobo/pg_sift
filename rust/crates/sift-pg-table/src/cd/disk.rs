use crate::cd::compact::CSiftColDeltaBatch;
use crate::cd::dir_cov::CSiftColDeltaDirEntry;
use crate::cd::dir_cov_pg::CSiftCdCoverage;
use crate::cd::dir_io::{
    SiftRsCddirCovChunkTakeArgs, sift_rs_cddir_cov_batches_extract, sift_rs_cddir_cov_chunk_take,
    sift_rs_cddir_parts_summary,
};
use crate::cd::point::sift_rs_col_delta_index_pages;
pub use crate::cd::xlog::{CSiftXlCddirAppend, CSiftXlCddirNewHdr};
use crate::common::host_err;
use crate::host_helpers::host_free;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_table_f2::col_delta::dir_cov::{
    self, DIR_ENTRY_SIZE, DIR_HDR_SIZE, DirHdr, PAGE_DATA_OFF,
};
use sift_table_f2::col_delta::disk;
use sift_table_f2::col_delta::disk::{
    BatchDirSummary, DirEntryItem, DirHeadSnapshot, DiskDirHost, XlCddirAppendRec, XlCddirNewHdrRec,
};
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
pub type DiskOpFn = unsafe fn(
    ctx: *mut c_void,
    op: c_int,
    arg: *mut CDiskOpArg,
    err: *mut SiftErrBuf,
) -> SiftStatus;
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(i32)]
enum CdDiskOp {
    LockHead = 1,
    UnlockHead = 2,
    TestFault = 3,
    AppendInpl = 4,
    AppendUnpub = 5,
    AllocMeta = 6,
    ReserveGens = 7,
    LockTail = 8,
    UnlockTail = 9,
    WriteOvfTail = 10,
    FormatPage = 11,
    CleanupErr = 12,
    RecordResult = 13,
}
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
    rel: *mut HostRel,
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
            unsafe { host_free(self.acov) };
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
        let mut eb = SiftErrBuf::default();
        let st = unsafe { (self.op_fn)(self.ctx, op, arg, &mut eb) };
        self.check(st, &eb)
    }
    fn extract_cov_range(
        &self,
        at: usize,
        len: usize,
        first_ord: u32,
    ) -> Result<(*mut CSiftCdCoverage, u32), SiftError> {
        let mut cov = ptr::null_mut();
        let mut ncov = 0u32;
        let mut eb = SiftErrBuf::default();
        let st = unsafe {
            crate::guard::run_ffi(&mut eb, || {
                sift_rs_cddir_cov_batches_extract(
                    self.rel,
                    self.blks.add(at),
                    self.parts.add(at),
                    len as i32,
                    first_ord,
                    &mut ncov,
                    &mut cov,
                )
            })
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
            unsafe { host_free(cov) };
        }
        res
    }
}
impl DiskDirHost for PgDiskDirHost {
    fn index_pages(&mut self, head_blk: u32, n: usize) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        let st = unsafe {
            sift_rs_col_delta_index_pages(self.rel, self.part_id, head_blk, n as i32, &mut eb)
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
        self.call_op(CdDiskOp::LockHead as i32, &mut arg)?;
        self.head_page = arg.page_out;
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
        let page = unsafe { opt_slice(self.head_page.cast::<u8>(), SIFT_RS_BLCKSZ) };
        Ok(dir_cov::cov_page_room(page, fit as i32, ncov))
    }
    fn unlock_head(&mut self) {
        self.head_page = ptr::null();
        let mut arg = CDiskOpArg::default();
        let _ = self.call_op(CdDiskOp::UnlockHead as i32, &mut arg);
    }
    fn parts_summary(&mut self, at: usize, len: usize) -> (u64, u64, u16) {
        let (mut lo, mut hi, mut tb) = (0u64, 0u64, 0u16);
        unsafe {
            sift_rs_cddir_parts_summary(self.parts.add(at), len as i32, &mut lo, &mut hi, &mut tb);
        }
        (lo, hi, tb)
    }
    fn test_fault_commit(&mut self) -> Result<(), SiftError> {
        let mut arg = CDiskOpArg {
            i32_a: 0,
            ..CDiskOpArg::default()
        };
        self.call_op(CdDiskOp::TestFault as i32, &mut arg)
    }
    fn test_fault_ovf_split(&mut self) -> Result<(), SiftError> {
        let mut arg = CDiskOpArg {
            i32_a: 1,
            ..CDiskOpArg::default()
        };
        self.call_op(CdDiskOp::TestFault as i32, &mut arg)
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
        self.call_op(CdDiskOp::AppendInpl as i32, &mut arg)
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
            i32_a: c_ents.len() as i32,
            flag_a: v2,
            cov: self.acov,
            u32_a: self.ancov,
            u32_b: prev_total,
            u64_a: lo,
            u64_b: hi,
            ..CDiskOpArg::default()
        };
        self.head_page = ptr::null();
        self.call_op(CdDiskOp::AppendUnpub as i32, &mut arg)
    }
    fn copy_cow_entries(
        &mut self,
        old_nentries: usize,
        add_ents: &[DirEntryItem],
    ) -> Result<Vec<DirEntryItem>, SiftError> {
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
        let mut cov = ptr::null_mut();
        let mut ncov = 0u32;
        let mut tk: c_int = 1;
        let mut eb = SiftErrBuf::default();
        let st = unsafe {
            let (blks, parts) = (self.blks.add(at), self.parts.add(at));
            let s = sift_rs_cddir_cov_chunk_take(SiftRsCddirCovChunkTakeArgs {
                rel: self.rel,
                blks,
                parts,
                n: rem as i32,
                first_ord,
                cov_out: &mut cov,
                ncov_out: &mut ncov,
                take_out: &mut tk,
                err: &mut eb,
            });
            if !cov.is_null() {
                host_free(cov);
            }
            s
        };
        self.check(st, &eb)?;
        Ok(tk.max(1) as usize)
    }
    fn alloc_meta_page(&mut self) -> Result<u32, SiftError> {
        let mut arg = CDiskOpArg::default();
        self.call_op(CdDiskOp::AllocMeta as i32, &mut arg)?;
        Ok(arg.blk)
    }
    fn reserve_gens(&mut self, count: u32) -> Result<u64, SiftError> {
        let mut arg = CDiskOpArg {
            u32_a: count,
            ..CDiskOpArg::default()
        };
        self.call_op(CdDiskOp::ReserveGens as i32, &mut arg)?;
        Ok(arg.u64_a)
    }
    fn lock_tail(&mut self) -> Result<(), SiftError> {
        let mut arg = CDiskOpArg::default();
        self.call_op(CdDiskOp::LockTail as i32, &mut arg)
    }
    fn unlock_tail(&mut self) {
        let mut arg = CDiskOpArg::default();
        let _ = self.call_op(CdDiskOp::UnlockTail as i32, &mut arg);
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
                self.call_op(CdDiskOp::WriteOvfTail as i32, &mut arg)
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
                i32_a: c_ents.len() as i32,
                flag_a: v2,
                ents: c_ents.as_ptr(),
                cov,
                blks: ptr::without_provenance(prefix as usize),
                ..CDiskOpArg::default()
            };
            self.call_op(CdDiskOp::FormatPage as i32, &mut arg)
        })
    }
    fn cleanup_on_error(&mut self, created: &[u32]) {
        self.head_page = ptr::null();
        let mut arg = CDiskOpArg {
            blks: created.as_ptr(),
            i32_a: created.len() as i32,
            ..CDiskOpArg::default()
        };
        let _ = self.call_op(CdDiskOp::CleanupErr as i32, &mut arg);
    }
}
#[derive(Debug)]
pub struct SiftRsDiskDirAddArgs<'a0, 'a1> {
    pub ctx: *mut c_void,
    pub rel: *mut HostRel,
    pub op_fn: DiskOpFn,
    pub part_id: u32,
    pub is_index: bool,
    pub dh: u32,
    pub blks: *const u32,
    pub parts: *const CSiftColDeltaBatch,
    pub n: c_int,
    pub alloc_blks: &'a0 [u32],
    pub has_capture: bool,
    pub tail_blk: u32,
    pub head_out: &'a1 mut u32,
}
pub unsafe fn sift_rs_disk_dir_add(
    SiftRsDiskDirAddArgs {
        ctx,
        rel,
        op_fn,
        part_id,
        is_index,
        dh,
        blks,
        parts,
        n,
        alloc_blks,
        has_capture,
        tail_blk,
        head_out,
    }: SiftRsDiskDirAddArgs<'_, '_>,
) -> Result<(), SiftError> {
    let count = n.max(0) as usize;
    let (blk_slice, part_slice, allocs) =
        unsafe { (opt_slice(blks, count), opt_slice(parts, count), alloc_blks) };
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
    let res = disk::run_disk_dir_add(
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
        i32_a: res.created_blks.len() as i32,
        ..CDiskOpArg::default()
    };
    host.call_op(CdDiskOp::RecordResult as i32, &mut rec_arg)?;
    *head_out = res.new_head;
    Ok(())
}
pub fn sift_rs_cddir_promote_fits_v2(npages: c_int, ncov: u32) -> bool {
    disk::promote_fits_v2(npages.max(0) as usize, ncov as usize)
}
pub unsafe fn sift_rs_cddir_cov_page_init_payload(
    page: *mut c_char,
    next_dir_blk: u32,
    pages_before: u32,
    part_id: u32,
) {
    let buf = unsafe { opt_slice_mut(page.cast::<u8>(), SIFT_RS_BLCKSZ) };
    disk::init_v2_dir_page_payload(buf, next_dir_blk, pages_before, part_id);
}
