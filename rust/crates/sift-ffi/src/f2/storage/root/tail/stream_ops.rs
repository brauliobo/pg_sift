//! Rust-owned source streaming and manifest relist loops for `f2_tail_ffi`.

use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftPartitionEntry;

use crate::f2_fsm_manifest_ffi::manifest_batch_ffi::sift_rs_mf_batch_put;
use crate::f2_fsm_manifest_ffi::mf_io::{CSiftSourceCursor, CSiftSourcePage};
use crate::f2_fsm_manifest_ffi::mf_rt_aux::{
    sift_source_begin, sift_source_close, source_next_inner,
};
use crate::f2_fsm_manifest_ffi::mf_rt_owners::{
    batch_begin_inner, batch_publish_inner, sift_manifest_batch_end,
};
use crate::f2_fsm_manifest_ffi::mf_rt_read::find_key_ver_inner;
use crate::f2d_storage_ffi::abi::pg_free;
use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartitionEntry};
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::guard::{host_try, run_ffi};
use crate::r3_f2_pc_ffi::pg_alloc_cur;

struct SourceGuard {
    cur: CSiftSourceCursor,
    highest: u32,
}

impl SourceGuard {
    fn begin(e: *const SiftPartitionEntry) -> Self {
        let mut cur: CSiftSourceCursor = unsafe { zeroed() };
        unsafe { sift_source_begin(&mut cur, e) };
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
        let reads = self.cur.reads as c_int;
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

struct RelistGuard {
    rel: *mut c_void,
    batch: *mut c_void,
    epoch: bool,
    active: bool,
}

impl Drop for RelistGuard {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            if !self.batch.is_null() {
                unsafe { sift_manifest_batch_end(self.batch) };
            }
            let mut c = F2rCall::new();
            c.i[0] = 1;
            c.p[0] = self.rel;
            c.b[0] = self.epoch;
            unsafe { c.jt_void(102) };
        }
    }
}

pub unsafe fn sift_f2s3_tail_mf_stream_partlist_try(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    offset: c_int,
    max_parts: c_int,
    parts_out: *mut *mut CSiftPartDesc,
    n_out: *mut c_int,
    highest_out: *mut u32,
    reads_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            *parts_out = ptr::null_mut();
            *n_out = 0;
            *highest_out = 0;
            *reads_out = 0;
            let rem = if (*e).nparts > offset.max(0) as u32 {
                ((*e).nparts - offset.max(0) as u32) as c_int
            } else {
                0
            };
            let mut cap = max_parts.min(rem).max(0) as usize;
            let mut parts: *mut CSiftPartDesc = if cap > 0 {
                pg_alloc_cur(cap * size_of::<CSiftPartDesc>(), false)?.cast()
            } else {
                ptr::null_mut()
            };
            let mut n: usize = 0;
            let mut guard = SourceGuard::begin(e.cast());
            let mut blk = guard.cur.next;
            let mut page: CSiftSourcePage = zeroed();
            while source_next_inner(rel, e.cast(), &mut guard.cur, &mut page)? {
                if blk != INVALID_BLOCK_NUMBER {
                    guard.highest = guard.highest.max(blk);
                }
                for i in 0..(page.n as usize) {
                    if ((page.first + i as u32) as c_int) < offset || (n as c_int) >= max_parts {
                        continue;
                    }
                    if n == cap {
                        let new_cap = (max_parts as usize).min((cap * 2).max(1));
                        let new_buf: *mut CSiftPartDesc =
                            pg_alloc_cur(new_cap * size_of::<CSiftPartDesc>(), false)?.cast();
                        if !parts.is_null() && n > 0 {
                            ptr::copy_nonoverlapping(parts, new_buf, n);
                            pg_free(parts.cast());
                        }
                        parts = new_buf;
                        cap = new_cap;
                    }
                    ptr::copy_nonoverlapping(
                        (&raw const page.parts[i]).cast::<CSiftPartDesc>(),
                        parts.add(n),
                        1,
                    );
                    n += 1;
                }
                blk = guard.next_blk();
            }
            let (hi, reads) = guard.finish();
            *parts_out = parts;
            *n_out = n as c_int;
            *highest_out = hi;
            *reads_out = reads;
            Ok(())
        })
    }
}

pub unsafe fn sift_f2s3_tail_mf_relist_try(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    version: u64,
    committed_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            *committed_out = false;
            let mut bc = F2rCall::new();
            bc.i[0] = 0;
            bc.p[0] = rel;
            host_try(|eb| bc.jt(102, eb))?;
            let key_sig = bc.u[0] as u32;
            let mut guard = RelistGuard {
                rel,
                batch: ptr::null_mut(),
                epoch: bc.b[0],
                active: true,
            };
            let (cur_ver, now) = find_key_ver_inner(rel, Some(&(*e).key_lo), true)?;
            if now.part_id == (*e).part_id && now.key_lo == (*e).key_lo && cur_ver == version {
                guard.batch = batch_begin_inner(rel, &now, version, key_sig)?;
                let mut sguard = SourceGuard::begin(&now);
                let mut page: CSiftSourcePage = zeroed();
                while source_next_inner(rel, &now, &mut sguard.cur, &mut page)? {
                    for i in 0..(page.n as usize) {
                        let part = &page.parts[i];
                        host_try(|eb| sift_rs_mf_batch_put(guard.batch, part, eb))?;
                    }
                }
                drop(sguard);
                let mut comm = false;
                let _ = batch_publish_inner(guard.batch, &mut comm)?;
                *committed_out = comm;
            }
            drop(guard);
            Ok(())
        })
    }
}

pub unsafe fn tail_dv_copy_rs(
    rel: *mut c_void,
    from: *const crate::f2d_storage_ffi::abi::CExtent,
    to: *const crate::f2d_storage_ffi::abi::CExtent,
    n: c_int,
    dv_gen: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::f2_fsm_manifest_ffi::mf_io::SIFT_PART_ID_ANY;
    use crate::f2_fsm_manifest_ffi::pg_io::{
        BUFFER_LOCK_SHARE, PgBuf, sift_f2_pg_newlog_write_try, sift_f2_pg_page_expect_try,
    };
    use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SiftPageType};
    const DV_HDR_BYTES: usize = 72;
    unsafe {
        run_ffi(err, || {
            for idx in (0..n).rev() {
                let te = *to.add(idx as usize);
                let fe = *from.add(idx as usize);
                let nb = te.nblocks as usize;
                let mut blks = vec![0u32; nb];
                let mut imgs = vec![0u8; nb * BLCKSZ];
                for j in 0..nb {
                    blks[j] = te.start + j as u32;
                    let sblk = fe.start + j as u32;
                    let pb = PgBuf::read(rel, sblk, BUFFER_LOCK_SHARE)?;
                    let dst = imgs.as_mut_ptr().add(j * BLCKSZ);
                    ptr::copy_nonoverlapping(pb.page, dst, BLCKSZ);
                    drop(pb);
                    host_try(|eb| {
                        sift_f2_pg_page_expect_try(
                            rel,
                            dst,
                            sblk,
                            SiftPageType::Delvec as u16,
                            dv_gen,
                            SIFT_PART_ID_ANY as u32,
                            eb,
                        )
                    })?;
                    if idx == 0 && n > 1 && j == 0 {
                        ptr::copy_nonoverlapping(
                            to.add(1).cast::<u8>(),
                            dst.add(SIFT_PAGE_DATA_OFFSET + DV_HDR_BYTES),
                            ((n - 1) as usize) * size_of::<crate::f2d_storage_ffi::abi::CExtent>(),
                        );
                    }
                }
                host_try(|eb| {
                    sift_f2_pg_newlog_write_try(rel, blks.as_ptr(), imgs.as_ptr(), nb as c_int, eb)
                })?;
            }
            Ok(())
        })
    }
}
