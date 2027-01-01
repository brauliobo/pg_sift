use super::prims::CTailList;
use crate::f2::manifest::batch::ManifestBatch;
use crate::f2::manifest::mf::io::{CSiftSourceCursor, CSiftSourcePage};
use crate::f2::manifest::mf::rt_parts::{sift_source_begin, sift_source_close, source_next_inner};
use crate::f2::manifest::mf::rt_read::find_key_ver_inner;
use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::abi::structs::{CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::pg_alloc_cur;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_pg_base::zero::FromZeros;
struct SourceGuard {
    cur: CSiftSourceCursor,
    highest: u32,
}
impl SourceGuard {
    fn begin(e: &SiftPartitionEntry) -> Self {
        let mut cur: CSiftSourceCursor = FromZeros::new_zeroed();
        sift_source_begin(&mut cur, e);
        Self { cur, highest: 0 }
    }
    fn next_blk(&self) -> u32 {
        if self.cur.next != INVALID_BLOCK_NUMBER {
            self.cur.next
        } else if self.cur.add > 0 {
            self.cur.deltas[(self.cur.add - 1) as usize].block
        } else {
            INVALID_BLOCK_NUMBER
        }
    }
    fn finish(mut self) -> (u32, c_int) {
        let mut hi = self.highest;
        for i in 0..(self.cur.depth as usize) {
            hi = hi.max(self.cur.deltas[i].block);
        }
        let reads = self.cur.reads as i32;
        unsafe { sift_source_close(&mut self.cur) };
        self.cur.image = ptr::null_mut();
        (hi, reads)
    }
}
impl Drop for SourceGuard {
    fn drop(&mut self) {
        unsafe { sift_source_close(&mut self.cur) };
    }
}
struct RelistGuard<'a> {
    rel: &'a HostRel,
    batch: Option<ManifestBatch<'a>>,
    epoch: bool,
}
impl Drop for RelistGuard<'_> {
    fn drop(&mut self) {
        if let Some(batch) = &self.batch {
            batch.give_back();
        }
        unsafe { sift_tail_relist_end(self.rel.as_ptr(), self.epoch) };
    }
}

pub unsafe fn sift_f2s3_tail_mf_stream_partlist_try(
    rel: &HostRel,
    e: &CSiftPartitionEntry,
    offset: c_int,
    max_parts: c_int,
    list: &mut CTailList,
) -> Result<c_int, sift_host::SiftError> {
    unsafe {
        let rem = if e.nparts > offset.max(0) as u32 { (e.nparts - offset.max(0) as u32) as i32 } else { 0 };
        let mut cap = max_parts.min(rem).max(0) as usize;
        let mut parts: *mut CSiftPartDesc =
            if cap > 0 { pg_alloc_cur(cap * size_of::<CSiftPartDesc>(), false)?.cast() } else { ptr::null_mut() };
        let mut n = 0usize;
        let mut guard = SourceGuard::begin(&*core::ptr::from_ref(e).cast());
        let mut blk = guard.cur.next;
        let mut page: CSiftSourcePage = FromZeros::new_zeroed();
        while source_next_inner(rel, &*core::ptr::from_ref(e).cast(), &mut guard.cur, &mut page)? {
            if blk != INVALID_BLOCK_NUMBER {
                guard.highest = guard.highest.max(blk);
            }
            for i in 0..(page.n as usize) {
                if ((page.first + i as u32) as i32) < offset || (n as i32) >= max_parts {
                    continue;
                }
                if n == cap {
                    let new_cap = (max_parts as usize).min((cap * 2).max(1));
                    let new_buf: *mut CSiftPartDesc = pg_alloc_cur(new_cap * size_of::<CSiftPartDesc>(), false)?.cast();
                    if !parts.is_null() && n > 0 {
                        sift_pg_base::guard::copy_opt(parts, new_buf, n);
                        pg_free(parts);
                    }
                    parts = new_buf;
                    cap = new_cap;
                }
                sift_pg_base::guard::copy_opt((&raw const page.parts[i]).cast::<CSiftPartDesc>(), parts.add(n), 1);
                n += 1;
            }
            blk = guard.next_blk();
        }
        let (hi, reads) = guard.finish();
        list.parts = parts;
        list.nparts = n as i32;
        list.highest = hi;
        Ok(reads)
    }
}
pub unsafe fn sift_f2s3_tail_mf_relist_try(
    rel: &HostRel,
    e: &CSiftPartitionEntry,
    version: u64,
    key_sig: u32,
    committed_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *committed_out = false;
        let epoch =
            sift_pg_base::guard::host_out(false, |output, eb| sift_tail_relist_begin(rel.as_ptr(), output, eb))?;
        let mut guard = RelistGuard { rel, batch: None, epoch };
        let (cur_ver, now) = find_key_ver_inner(rel, Some(&e.key_lo), true)?;
        if now.part_id == e.part_id && now.key_lo == e.key_lo && cur_ver == version {
            let batch = guard.batch.insert(ManifestBatch::begin(rel, &now, version, key_sig)?);
            let mut sguard = SourceGuard::begin(&now);
            let mut page: CSiftSourcePage = FromZeros::new_zeroed();
            while source_next_inner(rel, &now, &mut sguard.cur, &mut page)? {
                for i in 0..(page.n as usize) {
                    batch.put(&page.parts[i])?;
                }
            }
            drop(sguard);
            *committed_out = batch.publish()?;
        }
        drop(guard);
        Ok(())
    }
}
pub unsafe fn tail_dv_copy_rs(
    rel: &HostRel,
    from: &[CExtent],
    to: &[CExtent],
    dv_gen: u64,
) -> Result<(), sift_host::SiftError> {
    use crate::f2::manifest::edit::{Lock, PgBuf};
    use crate::f2::manifest::mf::io::SIFT_PART_ID_ANY;
    use crate::f2::manifest::pg_io::{sift_f2_pg_newlog_write, sift_f2_pg_page_expect_try};
    use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SiftPageType};
    const DV_HDR_BYTES: usize = 72;
    unsafe {
        for (idx, te) in to.iter().enumerate().rev() {
            let fe = from[idx];
            let nb = te.nblocks as usize;
            let mut blks = vec![0u32; nb];
            let mut imgs = vec![0u8; nb * BLCKSZ];
            for j in 0..nb {
                blks[j] = te.start + j as u32;
                let sblk = fe.start + j as u32;
                let image = &mut imgs[j * BLCKSZ..][..BLCKSZ];
                image.copy_from_slice(&**PgBuf::read(rel, sblk, Lock::Share)?.page());
                let dst = image.as_mut_ptr();
                sift_f2_pg_page_expect_try(
                    rel.as_ptr(),
                    dst,
                    sblk,
                    SiftPageType::Delvec as u16,
                    dv_gen,
                    SIFT_PART_ID_ANY,
                )?;
                if idx == 0 && to.len() > 1 && j == 0 {
                    sift_pg_base::guard::copy_opt(
                        to[1..].as_ptr().cast::<u8>(),
                        dst.add(SIFT_PAGE_DATA_OFFSET + DV_HDR_BYTES),
                        size_of_val(&to[1..]),
                    );
                }
            }
            sift_f2_pg_newlog_write(rel, &blks, &imgs)?;
        }
        Ok(())
    }
}
sift_pg_base::pg_extern! {
    fn sift_tail_relist_begin(rel: *mut sift_abi::HostRel, epoch: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_tail_relist_end(rel: *mut sift_abi::HostRel, epoch: bool);
}
