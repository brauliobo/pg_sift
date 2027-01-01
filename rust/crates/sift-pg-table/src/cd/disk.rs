use crate::cd::compact::CSiftColDeltaBatch;
use crate::cd::dir_cov::CSiftColDeltaDirEntry;
use crate::cd::dir_cov_pg::CSiftCdCoverage;
use crate::cd::dir_io::{sift_rs_cddir_cov_batches_extract, sift_rs_cddir_cov_chunk_take, sift_rs_cddir_parts_summary};
use crate::cd::point::sift_rs_col_delta_index_pages;
pub use crate::cd::xlog::{CSiftXlCddirAppend, CSiftXlCddirNewHdr};

use crate::leaf::cd_disk::{DirPageGenSpec, DiskDirCtx, fmt_dir_pg_gen};
use core::ffi::c_int;

use sift_abi::HostRel;
use sift_host::SiftError;

use sift_table_f2::col_delta::dir_cov::{self, DIR_ENTRY_SIZE, DIR_HDR_SIZE, DirHdr, PAGE_DATA_OFF};
use sift_table_f2::col_delta::disk;
use sift_table_f2::col_delta::disk::{
    BatchDirSummary, DirEntryItem, DirHeadSnapshot, DiskDirHost, XlCddirAppendRec, XlCddirNewHdrRec,
};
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
struct PgDiskDirHost<'a> {
    ctx: DiskDirCtx<'a>,
    part_id: u32,
    blks: &'a [u32],
    parts: &'a [CSiftColDeltaBatch],
    acov: Vec<CSiftCdCoverage>,
}
impl PgDiskDirHost<'_> {
    fn extract_cov_range(&self, at: usize, len: usize, first_ord: u32) -> Result<Vec<CSiftCdCoverage>, SiftError> {
        unsafe {
            sift_rs_cddir_cov_batches_extract(
                self.ctx.rel,
                &self.blks[at..at + len],
                &self.parts[at..at + len],
                first_ord,
            )
        }
    }
    fn run_cov_op(
        &mut self,
        at: usize,
        len: usize,
        first_ord: u32,
        v2: bool,
        f: impl FnOnce(&mut DiskDirCtx<'_>, &[CSiftCdCoverage]) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let cov = if v2 { self.extract_cov_range(at, len, first_ord)? } else { Vec::new() };
        f(&mut self.ctx, &cov)
    }
}
impl DiskDirHost for PgDiskDirHost<'_> {
    fn index_pages(&mut self, head_blk: u32, n: usize) -> Result<(), SiftError> {
        sift_rs_col_delta_index_pages(self.ctx.rel, self.part_id, head_blk, n as i32)
    }
    fn lock_and_check_head(
        &mut self,
        dh: u32,
        share_lock: bool,
        _n: usize,
    ) -> Result<(DirHeadSnapshot, bool), SiftError> {
        let page = self.ctx.lock_head(dh, share_lock)?;
        let hdr = DirHdr::decode_le(&page[PAGE_DATA_OFF..]);
        let is_v2 = dir_cov::page_is_v2(page);
        let prefix = if (hdr.flags & 1) != 0 { hdr.chain_mask } else { u32::MAX };
        Ok((DirHeadSnapshot { hdr, is_v2, prefix, room_ok: false }, true))
    }
    fn check_v2_room(&mut self, fit: usize, total_delta: u32) -> Result<bool, SiftError> {
        self.acov = self.extract_cov_range(0, self.parts.len(), total_delta)?;
        let ncov = self.acov.len() as u32;
        let page = self.ctx.page()?;
        Ok(dir_cov::cov_page_room(page, fit as i32, ncov))
    }
    fn unlock_head(&mut self) {
        self.ctx.unlock_head();
    }
    fn parts_summary(&mut self, at: usize, len: usize) -> (u64, u64, u16) {
        let slice = &self.parts[at..at + len];
        sift_rs_cddir_parts_summary(slice)
    }
    fn test_fault_commit(&mut self) -> Result<(), SiftError> {
        crate::leaf::cd_check_dsm_fail(c"col_delta_dir_commit")?;
        crate::leaf::cd_check_dsm_fail(c"manifest_held")
    }
    fn test_fault_ovf_split(&mut self) -> Result<(), SiftError> {
        crate::leaf::cd_check_dsm_fail(c"cddir_ovf_split")
    }
    fn append_inpl_fast(&mut self, xl: &XlCddirAppendRec, ents: &[DirEntryItem], _v2: bool) -> Result<(), SiftError> {
        let c_ents: Vec<CSiftColDeltaDirEntry> = ents.iter().map(to_c_entry).collect();
        let c_xl = to_c_xl(xl);
        self.ctx.append(&c_xl, &c_ents, &self.acov)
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
        self.ctx.append_unpublished(&c_ents, v2.then_some(self.acov.as_slice()), prev_total, lo, hi)
    }
    fn copy_cow_entries(
        &mut self,
        old_nentries: usize,
        add_ents: &[DirEntryItem],
    ) -> Result<Vec<DirEntryItem>, SiftError> {
        let page = self.ctx.page()?;
        let start = PAGE_DATA_OFF + DIR_HDR_SIZE;
        let mut out = Vec::with_capacity(old_nentries + add_ents.len());
        for i in 0..old_nentries {
            let off = start + i * DIR_ENTRY_SIZE;
            out.push(DirEntryItem::decode_le(&page[off..off + DIR_ENTRY_SIZE]));
        }
        out.extend_from_slice(add_ents);
        Ok(out)
    }
    fn cov_chunk_take(&mut self, at: usize, rem: usize, first_ord: u32) -> Result<usize, SiftError> {
        unsafe {
            sift_rs_cddir_cov_chunk_take(self.ctx.rel, &self.blks[at..at + rem], &self.parts[at..at + rem], first_ord)
        }
    }
    fn alloc_meta_page(&mut self) -> Result<u32, SiftError> {
        Ok(self.ctx.alloc_meta())
    }
    fn reserve_gens(&mut self, count: u32) -> Result<u64, SiftError> {
        Ok(self.ctx.reserve_gens(count))
    }
    fn lock_tail(&mut self) -> Result<(), SiftError> {
        self.ctx.lock_tail()
    }
    fn unlock_tail(&mut self) {
        self.ctx.unlock_tail();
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
        self.run_cov_op(at, ents.len(), xl.prev_total_delta_pages, v2, |ctx, cov| {
            ctx.commit_tail(blk, &c_xl, &c_nh, &c_ents, cov)
        })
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
        self.run_cov_op(at, ents.len(), pages_before, v2, |ctx, cov| {
            fmt_dir_pg_gen(DirPageGenSpec {
                rel: ctx.rel,
                pid: ctx.pid,
                blk,
                gen_id,
                next: next_dir_blk,
                pb: pages_before,
                pfx: prefix,
                entries: &c_ents,
                v2,
                coverage: cov,
                lo,
                hi,
            })
        })
    }
    fn cleanup_on_error(&mut self, created: &[u32]) {
        self.ctx.cleanup(created);
    }
}
#[derive(Debug)]
pub struct DiskDirAddReq<'a> {
    pub rel: &'a HostRel,
    pub part_id: u32,
    pub is_index: bool,
    pub dh: u32,
    pub blks: &'a [u32],
    pub parts: &'a [CSiftColDeltaBatch],
    pub alloc_blks: &'a [u32],
    pub has_capture: bool,
    pub tail_blk: u32,
}
pub fn sift_rs_disk_dir_add(
    DiskDirAddReq { rel, part_id, is_index, dh, blks, parts, alloc_blks, has_capture, tail_blk }: DiskDirAddReq<'_>,
) -> Result<disk::DiskDirAddResult, SiftError> {
    let summaries: Vec<BatchDirSummary> = blks
        .iter()
        .zip(parts)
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
    let mut host =
        PgDiskDirHost { ctx: DiskDirCtx::new(rel, part_id, tail_blk), part_id, blks, parts, acov: Vec::new() };
    disk::run_disk_dir_add(&mut host, part_id, is_index, dh, &summaries, alloc_blks, has_capture, tail_blk)
}
pub fn sift_rs_cddir_promote_fits_v2(npages: c_int, ncov: u32) -> bool {
    disk::promote_fits_v2(npages.max(0) as usize, ncov as usize)
}
