use super::{BLCKSZ, sift_r3_host_check_interrupts};
pub(crate) use crate::crt::host::cache_prog::sift_r3_host_pfree;
pub(crate) use crate::crt::host::io_meta::{
    sift_r3_host_srun_alloc_in, sift_r3_host_srun_buffile_close_quiet,
    sift_r3_host_srun_buffile_create, sift_r3_host_srun_buffile_read_exact,
    sift_r3_host_srun_buffile_seek_block, sift_r3_host_srun_buffile_write,
    sift_r3_host_srun_repalloc_huge, sift_r3_host_srun_resowner_enter,
    sift_r3_host_srun_resowner_leave, sift_r3_host_srun_resowner_release,
    sift_r3_host_srun_test_phase,
};
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
pub use sift_pg_base::abi::engine::{CSortRun, CSortRunCur, CSortRunSet};
struct RunWriter {
    set: *mut CSortRunSet,
    file: *mut sift_abi::HostBufFile,
    blk: *mut u8,
    used: u32,
    capfence: u32,
    run: CSortRun,
}
#[inline]
unsafe fn rec_key(rec: *const u8) -> u64 {
    unsafe { core::ptr::read_unaligned(rec.cast::<u64>()) }
}
fn run_close(r: &mut CSortRun) {
    let (f, fence) = (r.file, r.fence);
    r.file = core::ptr::null_mut();
    r.fence = core::ptr::null_mut();
    unsafe {
        sift_r3_host_srun_buffile_close_quiet(f);
        if !fence.is_null() {
            sift_r3_host_pfree(fence.cast());
        }
    }
}
impl RunWriter {
    fn begin(set: *mut CSortRunSet, err: *mut SiftErrBuf) -> Result<Self, SiftStatus> {
        unsafe {
            let cxt = (*set).cxt;
            let file = sift_r3_host_srun_buffile_create(cxt, &mut *err)?;
            let blk_raw = match sift_r3_host_srun_alloc_in(cxt, BLCKSZ, &mut *err) {
                Ok(p) => p,
                Err(st) => {
                    sift_r3_host_srun_buffile_close_quiet(file);
                    return Err(st);
                }
            };
            let capfence = 16u32;
            let fence_raw = match sift_r3_host_srun_alloc_in(
                cxt.cast(),
                (capfence as usize) * core::mem::size_of::<u64>(),
                &mut *err,
            ) {
                Ok(p) => p,
                Err(st) => {
                    sift_r3_host_srun_buffile_close_quiet(file);
                    sift_r3_host_pfree(blk_raw.cast());
                    return Err(st);
                }
            };
            Ok(Self {
                set,
                file,
                blk: blk_raw.cast::<u8>(),
                used: 0,
                capfence,
                run: CSortRun {
                    file: core::ptr::null_mut(),
                    n: 0,
                    fence: fence_raw.cast::<u64>(),
                    nblocks: 0,
                },
            })
        }
    }
    fn flush(&mut self, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
        let used = self.used as usize;
        unsafe {
            sift_pg_base::zero::zero_slice(self.blk.add(used), BLCKSZ - used);
            sift_r3_host_srun_buffile_write(self.file, self.blk, BLCKSZ, err)?;
        }
        self.used = 0;
        Ok(())
    }
    fn put(&mut self, rec: *const u8, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
        unsafe {
            let (cxt, recsz) = ((*self.set).cxt, (*self.set).recsz);
            if self.used == 0 {
                if self.run.nblocks == self.capfence {
                    let next_cap = self.capfence * 2;
                    let grown = sift_r3_host_srun_repalloc_huge(
                        cxt.cast(),
                        self.run.fence.cast(),
                        (next_cap as usize) * core::mem::size_of::<u64>(),
                        err,
                    )?;
                    self.capfence = next_cap;
                    self.run.fence = grown.cast::<u64>();
                }
                *self.run.fence.add(self.run.nblocks as usize) = rec_key(rec);
                self.run.nblocks += 1;
            }
            core::ptr::copy_nonoverlapping(rec, self.blk.add(self.used as usize), recsz as usize);
            self.used += recsz;
            self.run.n += 1;
            if self.used as usize == BLCKSZ {
                return self.flush(err);
            }
            Ok(())
        }
    }
    fn finish(mut self, err: *mut SiftErrBuf) -> Result<CSortRun, SiftStatus> {
        if self.used > 0
            && let Err(st) = self.flush(err)
        {
            self.abort();
            return Err(st);
        }
        if let Err(st) = unsafe { sift_r3_host_srun_buffile_seek_block(self.file, 0, err) } {
            self.abort();
            return Err(st);
        }
        unsafe { sift_r3_host_pfree(self.blk.cast()) };
        self.blk = core::ptr::null_mut();
        let mut r = self.run;
        r.file = self.file;
        self.file = core::ptr::null_mut();
        self.run.fence = core::ptr::null_mut();
        Ok(r)
    }
    fn abort(mut self) {
        self.run.file = self.file;
        self.file = core::ptr::null_mut();
        run_close(&mut self.run);
        if !self.blk.is_null() {
            unsafe { sift_r3_host_pfree(self.blk.cast()) };
            self.blk = core::ptr::null_mut();
        }
    }
}
pub unsafe fn sift_srun_init(s: *mut CSortRunSet, cxt: *mut sift_abi::HostMemCtx, recsz: u32) {
    debug_assert!(BLCKSZ.is_multiple_of(recsz as usize) && recsz >= 8);
    unsafe {
        *s = CSortRunSet {
            cxt: cxt.cast(),
            resowner: core::ptr::null_mut(),
            recsz,
            runs: core::ptr::null_mut(),
            nruns: 0,
            capruns: 0,
        };
    }
}
pub unsafe fn sift_rs_r3_srun_cur_init(
    c: *mut CSortRunCur,
    run: *const CSortRun,
    recsz: u32,
    cxt: *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let blk = match sift_r3_host_srun_alloc_in(cxt.cast(), BLCKSZ, &mut *err) {
            Ok(p) => p,
            Err(st) => return st,
        };
        *c = CSortRunCur {
            run,
            recsz,
            pos: 0,
            blkno: -1,
            blk: blk.cast::<u8>(),
        };
    }
    SiftStatus::Ok
}
pub unsafe fn sift_rs_r3_srun_cur_peek(
    c: *mut CSortRunCur,
    out_rec: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cur = &mut *c;
        let run = &*cur.run;
        if cur.pos >= run.n {
            *out_rec = core::ptr::null();
            return SiftStatus::Ok;
        }
        let per = (BLCKSZ as u64) / u64::from(cur.recsz);
        let b = (cur.pos / per) as i64;
        if b != cur.blkno {
            if let Err(st) = sift_r3_host_srun_buffile_seek_block(run.file, b, err).and_then(|()| {
                sift_r3_host_srun_buffile_read_exact(run.file, cur.blk, BLCKSZ, &mut *err)
            }) {
                return st;
            }
            cur.blkno = b;
        }
        let off = ((cur.pos % per) as usize) * (cur.recsz as usize);
        *out_rec = cur.blk.add(off).cast();
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_r3_srun_cur_chunk(
    c: *mut CSortRunCur,
    out_n: *mut u32,
    out_rec: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut rec = core::ptr::null();
        st_try!(sift_rs_r3_srun_cur_peek(c, &mut rec, err));
        if rec.is_null() {
            *out_rec = core::ptr::null();
            return SiftStatus::Ok;
        }
        let cur = &mut *c;
        let (run, per) = (&*cur.run, (BLCKSZ as u64) / u64::from(cur.recsz));
        let n = (per - cur.pos % per).min(run.n - cur.pos) as u32;
        cur.pos += u64::from(n);
        *out_n = n;
        *out_rec = rec;
        SiftStatus::Ok
    }
}
fn run_start_block(r: &CSortRun, lo: u64) -> u32 {
    let (mut l, mut h) = (0u32, r.nblocks);
    while l < h {
        let mid = l + (h - l) / 2;
        if unsafe { *r.fence.add(mid as usize) } < lo {
            l = mid + 1;
        } else {
            h = mid;
        }
    }
    l.saturating_sub(1)
}
pub unsafe fn sift_srun_cur_seek(c: *mut CSortRunCur, run: *const CSortRun, lo: u64) {
    unsafe {
        let cur = &mut *c;
        let r = &*run;
        cur.run = run;
        cur.pos = u64::from(run_start_block(r, lo)) * ((BLCKSZ as u64) / u64::from(cur.recsz));
        cur.blkno = -1;
    }
}
fn merge_last(s: *mut CSortRunSet, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let (cxt, recsz, a_ptr, b_ptr) = {
            let n = (*s).nruns as usize;
            (
                (*s).cxt,
                (*s).recsz,
                (*s).runs.add(n - 2),
                (*s).runs.add(n - 1),
            )
        };
        let mut ca = CSortRunCur {
            run: core::ptr::null(),
            recsz: 0,
            pos: 0,
            blkno: -1,
            blk: core::ptr::null_mut(),
        };
        let mut cb = ca;
        st_try!(sift_rs_r3_srun_cur_init(
            &mut ca,
            a_ptr,
            recsz,
            cxt.cast(),
            err
        ));
        let st = sift_rs_r3_srun_cur_init(&mut cb, b_ptr, recsz, cxt.cast(), err);
        if st != SiftStatus::Ok {
            sift_r3_host_pfree(ca.blk.cast());
            return st;
        }
        let old_owner = match sift_r3_host_srun_resowner_enter(&raw mut (*s).resowner, err) {
            Ok(o) => o,
            Err(st) => {
                sift_r3_host_pfree(ca.blk.cast());
                sift_r3_host_pfree(cb.blk.cast());
                return st;
            }
        };
        let merged = (|| -> Result<CSortRun, SiftStatus> {
            let mut w = RunWriter::begin(s, err)?;
            if let Err(st_p) = sift_r3_host_srun_test_phase(true, err) {
                w.abort();
                return Err(st_p);
            }
            let (mut ra, mut rb) = (core::ptr::null(), core::ptr::null());
            let st_a = sift_rs_r3_srun_cur_peek(&mut ca, &mut ra, err);
            if st_a != SiftStatus::Ok {
                w.abort();
                return Err(st_a);
            }
            let st_b = sift_rs_r3_srun_cur_peek(&mut cb, &mut rb, err);
            if st_b != SiftStatus::Ok {
                w.abort();
                return Err(st_b);
            }
            while !ra.is_null() || !rb.is_null() {
                let take_a = rb.is_null()
                    || (!ra.is_null() && rec_key(ra.cast::<u8>()) <= rec_key(rb.cast::<u8>()));
                let (cur, rec) = if take_a {
                    (&mut ca, &mut ra)
                } else {
                    (&mut cb, &mut rb)
                };
                if let Err(st_w) = w.put((*rec).cast::<u8>(), err) {
                    w.abort();
                    return Err(st_w);
                }
                cur.pos += 1;
                let st_n = sift_rs_r3_srun_cur_peek(cur, rec, err);
                if st_n != SiftStatus::Ok {
                    w.abort();
                    return Err(st_n);
                }
                let st_ci = sift_r3_host_check_interrupts(err);
                if st_ci != SiftStatus::Ok {
                    w.abort();
                    return Err(st_ci);
                }
            }
            w.finish(err)
        })();
        sift_r3_host_srun_resowner_leave(old_owner);
        sift_r3_host_pfree(ca.blk.cast());
        sift_r3_host_pfree(cb.blk.cast());
        match merged {
            Ok(out) => {
                run_close(&mut *a_ptr);
                run_close(&mut *b_ptr);
                *a_ptr = out;
                (*s).nruns -= 1;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub unsafe fn sift_rs_r3_srun_add(
    s: *mut CSortRunSet,
    recs: *const c_void,
    n: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if n == 0 {
            return SiftStatus::Ok;
        }
        if (*s).nruns == (*s).capruns {
            let next_cap = ((*s).capruns * 2).max(8);
            let grown = match sift_r3_host_srun_repalloc_huge(
                (*s).cxt.cast(),
                (*s).runs.cast(),
                (next_cap as usize) * core::mem::size_of::<CSortRun>(),
                err,
            ) {
                Ok(p) => p,
                Err(st) => return st,
            };
            (*s).capruns = next_cap;
            (*s).runs = grown.cast::<CSortRun>();
        }
        let old_owner = match sift_r3_host_srun_resowner_enter(&raw mut (*s).resowner, &mut *err) {
            Ok(o) => o,
            Err(st) => return st,
        };
        let recsz = (*s).recsz as usize;
        let res = (|| -> Result<CSortRun, SiftStatus> {
            let mut w = RunWriter::begin(s, err)?;
            if let Err(st_p) = sift_r3_host_srun_test_phase(false, &mut *err) {
                w.abort();
                return Err(st_p);
            }
            let base = recs.cast::<u8>();
            for i in 0..(n as usize) {
                if let Err(st_w) = w.put(base.add(i * recsz), err) {
                    w.abort();
                    return Err(st_w);
                }
            }
            w.finish(err)
        })();
        sift_r3_host_srun_resowner_leave(old_owner);
        let out = match res {
            Ok(r) => r,
            Err(st) => return st,
        };
        let idx = (*s).nruns as usize;
        *(*s).runs.add(idx) = out;
        (*s).nruns += 1;
        loop {
            if (*s).nruns < 2 {
                break;
            }
            let nr = (*s).nruns as usize;
            let older = (*(*s).runs.add(nr - 2)).n;
            let newer = (*(*s).runs.add(nr - 1)).n;
            if older > 2 * newer {
                break;
            }
            st_try!(merge_last(s, &mut *err));
        }
        SiftStatus::Ok
    }
}
pub unsafe extern "C" fn sift_srun_reset(s: *mut CSortRunSet) {
    unsafe {
        let (n, owner) = ((*s).nruns as usize, (*s).resowner);
        (*s).nruns = 0;
        (*s).resowner = core::ptr::null_mut();
        for i in 0..n {
            run_close(&mut *(*s).runs.add(i));
        }
        if !owner.is_null() {
            sift_r3_host_srun_resowner_release(owner.cast());
        }
    }
}
pub unsafe fn sift_rs_r3_srun_range(
    s: *const CSortRunSet,
    lo: u64,
    hi: u64,
    out: *mut *mut c_void,
    n: *mut u32,
    cap: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (nruns, recsz, cxt, runs) = ((*s).nruns as usize, (*s).recsz, (*s).cxt, (*s).runs);
        for i in 0..nruns {
            let r_ptr = runs.add(i);
            let r = &*r_ptr;
            if r.n == 0 || *r.fence > hi {
                continue;
            }
            let mut c = CSortRunCur {
                run: core::ptr::null(),
                recsz: 0,
                pos: 0,
                blkno: -1,
                blk: core::ptr::null_mut(),
            };
            st_try!(sift_rs_r3_srun_cur_init(
                &mut c,
                r_ptr,
                recsz,
                cxt.cast(),
                err
            ));
            sift_srun_cur_seek(&mut c, r_ptr, lo);
            let res = (|| -> SiftStatus {
                loop {
                    let mut rec = core::ptr::null();
                    st_try!(sift_rs_r3_srun_cur_peek(&mut c, &mut rec, err));
                    if rec.is_null() {
                        break;
                    }
                    let k = rec_key(rec.cast::<u8>());
                    if k > hi {
                        break;
                    }
                    if k >= lo {
                        if *n == *cap {
                            let next_cap = (*cap * 2).max(16);
                            let bytes = (next_cap as usize) * (recsz as usize);
                            let grown = match if (*out).is_null() {
                                sift_r3_host_srun_alloc_in(cxt, bytes, &mut *err)
                            } else {
                                sift_r3_host_srun_repalloc_huge(
                                    cxt.cast(),
                                    (*out).cast(),
                                    bytes,
                                    err,
                                )
                            } {
                                Ok(p) => p,
                                Err(st) => return st,
                            };
                            *cap = next_cap;
                            *out = grown.cast();
                        }
                        let dst = (*out).cast::<u8>().add((*n as usize) * (recsz as usize));
                        core::ptr::copy_nonoverlapping(rec.cast::<u8>(), dst, recsz as usize);
                        *n += 1;
                    }
                    c.pos += 1;
                }
                SiftStatus::Ok
            })();
            sift_r3_host_pfree(c.blk.cast());
            sift_pg_base::try_status!(res);
        }
        SiftStatus::Ok
    }
}
