use super::BLCKSZ;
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
use sift_host::SiftError;
pub use sift_pg_base::abi::engine::{CSortRun, CSortRunCur, CSortRunSet};
use sift_pg_base::guard::{opt_slice, opt_slice_mut, write_error};
use sift_pg_base::pg::check_interrupts;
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
    fn begin(set: *mut CSortRunSet) -> Result<Self, SiftError> {
        unsafe {
            let cxt = (&*set).cxt;
            let file = sift_r3_host_srun_buffile_create(cxt)?;
            let blk_raw = match sift_r3_host_srun_alloc_in(cxt, BLCKSZ) {
                Ok(p) => p,
                Err(e) => {
                    sift_r3_host_srun_buffile_close_quiet(file);
                    return Err(e);
                }
            };
            let capfence = 16u32;
            let fence_raw = match sift_r3_host_srun_alloc_in(
                cxt.cast(),
                (capfence as usize) * core::mem::size_of::<u64>(),
            ) {
                Ok(p) => p,
                Err(e) => {
                    sift_r3_host_srun_buffile_close_quiet(file);
                    sift_r3_host_pfree(blk_raw.cast());
                    return Err(e);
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
    fn flush(&mut self) -> Result<(), SiftError> {
        let used = self.used as usize;
        unsafe {
            sift_pg_base::zero::zero_slice(self.blk.add(used), BLCKSZ - used);
            sift_r3_host_srun_buffile_write(self.file, self.blk, BLCKSZ)?;
        }
        self.used = 0;
        Ok(())
    }
    fn put(&mut self, rec: *const u8) -> Result<(), SiftError> {
        unsafe {
            let (cxt, recsz) = {
                let set = &*self.set;
                (set.cxt, set.recsz)
            };
            if self.used == 0 {
                if self.run.nblocks == self.capfence {
                    let next_cap = self.capfence * 2;
                    let grown = sift_r3_host_srun_repalloc_huge(
                        cxt.cast(),
                        self.run.fence.cast(),
                        (next_cap as usize) * core::mem::size_of::<u64>(),
                    )?;
                    self.capfence = next_cap;
                    self.run.fence = grown.cast::<u64>();
                }
                let fences = opt_slice_mut(self.run.fence, self.capfence as usize);
                fences[self.run.nblocks as usize] = rec_key(rec);
                self.run.nblocks += 1;
            }
            sift_pg_base::guard::copy_opt(rec, self.blk.add(self.used as usize), recsz as usize);
            self.used += recsz;
            self.run.n += 1;
            if self.used as usize == BLCKSZ {
                return self.flush();
            }
            Ok(())
        }
    }
    fn finish(mut self) -> Result<CSortRun, SiftError> {
        if self.used > 0
            && let Err(e) = self.flush()
        {
            self.abort();
            return Err(e);
        }
        if let Err(e) = unsafe { sift_r3_host_srun_buffile_seek_block(self.file, 0) } {
            self.abort();
            return Err(e);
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
unsafe fn cur_init(
    c: *mut CSortRunCur,
    run: *const CSortRun,
    recsz: u32,
    cxt: *mut sift_abi::HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        let blk = sift_r3_host_srun_alloc_in(cxt.cast(), BLCKSZ)?;
        *c = CSortRunCur {
            run,
            recsz,
            pos: 0,
            blkno: -1,
            blk: blk.cast::<u8>(),
        };
        Ok(())
    }
}
pub unsafe fn sift_rs_r3_srun_cur_init(
    c: *mut CSortRunCur,
    run: *const CSortRun,
    recsz: u32,
    cxt: *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { cur_init(c, run, recsz, cxt) } {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { write_error(err, &e) },
    }
}
unsafe fn cur_peek(c: &mut CSortRunCur) -> Result<*const u8, SiftError> {
    unsafe {
        let run = &*c.run;
        if c.pos >= run.n {
            return Ok(core::ptr::null());
        }
        let per = (BLCKSZ as u64) / u64::from(c.recsz);
        let b = (c.pos / per) as i64;
        if b != c.blkno {
            sift_r3_host_srun_buffile_seek_block(run.file, b)?;
            sift_r3_host_srun_buffile_read_exact(run.file, c.blk, BLCKSZ)?;
            c.blkno = b;
        }
        let off = ((c.pos % per) as usize) * (c.recsz as usize);
        Ok(c.blk.add(off))
    }
}
pub unsafe fn sift_rs_r3_srun_cur_peek(
    c: *mut CSortRunCur,
    out_rec: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { cur_peek(&mut *c) } {
        Ok(rec) => {
            unsafe { *out_rec = rec.cast() };
            SiftStatus::Ok
        }
        Err(e) => unsafe { write_error(err, &e) },
    }
}
pub unsafe fn sift_rs_r3_srun_cur_chunk(
    c: *mut CSortRunCur,
    out_n: *mut u32,
    out_rec: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res: Result<(), SiftError> = (|| unsafe {
        let cur = &mut *c;
        let rec = cur_peek(cur)?;
        if rec.is_null() {
            *out_rec = core::ptr::null();
            return Ok(());
        }
        let (run, per) = (&*cur.run, (BLCKSZ as u64) / u64::from(cur.recsz));
        let n = (per - cur.pos % per).min(run.n - cur.pos) as u32;
        cur.pos += u64::from(n);
        *out_n = n;
        *out_rec = rec.cast();
        Ok(())
    })();
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { write_error(err, &e) },
    }
}
fn run_start_block(r: &CSortRun, lo: u64) -> u32 {
    let fences = unsafe { sift_pg_base::guard::opt_slice(r.fence, r.nblocks as usize) };
    (fences.partition_point(|&f| f < lo) as u32).saturating_sub(1)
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
fn merge_last(s: *mut CSortRunSet) -> Result<(), SiftError> {
    unsafe {
        let (cxt, recsz, a_ptr, b_ptr, resowner_ptr) = {
            let set = &mut *s;
            let n = set.nruns as usize;
            (
                set.cxt,
                set.recsz,
                set.runs.add(n - 2),
                set.runs.add(n - 1),
                &raw mut set.resowner,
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
        cur_init(&mut ca, a_ptr, recsz, cxt.cast())?;
        if let Err(e) = cur_init(&mut cb, b_ptr, recsz, cxt.cast()) {
            sift_r3_host_pfree(ca.blk.cast());
            return Err(e);
        }
        let old_owner = match sift_r3_host_srun_resowner_enter(resowner_ptr) {
            Ok(o) => o,
            Err(e) => {
                sift_r3_host_pfree(ca.blk.cast());
                sift_r3_host_pfree(cb.blk.cast());
                return Err(e);
            }
        };
        let merged = (|| -> Result<CSortRun, SiftError> {
            let mut w = RunWriter::begin(s)?;
            let run_body = (|| -> Result<(), SiftError> {
                sift_r3_host_srun_test_phase(true)?;
                let mut ra = cur_peek(&mut ca)?;
                let mut rb = cur_peek(&mut cb)?;
                while !ra.is_null() || !rb.is_null() {
                    let take_a = rb.is_null() || (!ra.is_null() && rec_key(ra) <= rec_key(rb));
                    let (cur, rec) = if take_a {
                        (&mut ca, &mut ra)
                    } else {
                        (&mut cb, &mut rb)
                    };
                    w.put(*rec)?;
                    cur.pos += 1;
                    *rec = cur_peek(cur)?;
                    check_interrupts()?;
                }
                Ok(())
            })();
            if let Err(e) = run_body {
                w.abort();
                return Err(e);
            }
            w.finish()
        })();
        sift_r3_host_srun_resowner_leave(old_owner);
        sift_r3_host_pfree(ca.blk.cast());
        sift_r3_host_pfree(cb.blk.cast());
        let out = merged?;
        run_close(&mut *a_ptr);
        run_close(&mut *b_ptr);
        *a_ptr = out;
        (&mut *s).nruns -= 1;
        Ok(())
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
        let (recsz, resowner_ptr) = {
            let set = &mut *s;
            if set.nruns == set.capruns {
                let next_cap = (set.capruns * 2).max(8);
                let grown = match sift_r3_host_srun_repalloc_huge(
                    set.cxt.cast(),
                    set.runs.cast(),
                    (next_cap as usize) * core::mem::size_of::<CSortRun>(),
                ) {
                    Ok(p) => p,
                    Err(e) => return write_error(err, &e),
                };
                set.capruns = next_cap;
                set.runs = grown.cast::<CSortRun>();
            }
            (set.recsz as usize, &raw mut set.resowner)
        };
        let old_owner = match sift_r3_host_srun_resowner_enter(resowner_ptr) {
            Ok(o) => o,
            Err(e) => return write_error(err, &e),
        };
        let res = (|| -> Result<CSortRun, SiftError> {
            let mut w = RunWriter::begin(s)?;
            if let Err(e) = sift_r3_host_srun_test_phase(false) {
                w.abort();
                return Err(e);
            }
            let base = recs.cast::<u8>();
            for i in 0..(n as usize) {
                if let Err(e) = w.put(base.add(i * recsz)) {
                    w.abort();
                    return Err(e);
                }
            }
            w.finish()
        })();
        sift_r3_host_srun_resowner_leave(old_owner);
        let out = match res {
            Ok(r) => r,
            Err(e) => return write_error(err, &e),
        };
        {
            let set = &mut *s;
            let idx = set.nruns as usize;
            let runs = opt_slice_mut(set.runs, set.capruns as usize);
            runs[idx] = out;
            set.nruns += 1;
        }
        loop {
            let should_merge = {
                let set = &*s;
                if set.nruns < 2 {
                    false
                } else {
                    let runs = opt_slice(set.runs, set.nruns as usize);
                    let nr = runs.len();
                    runs[nr - 2].n <= 2 * runs[nr - 1].n
                }
            };
            if !should_merge {
                break;
            }
            if let Err(e) = merge_last(s) {
                return write_error(err, &e);
            }
        }
        SiftStatus::Ok
    }
}
pub unsafe extern "C" fn sift_srun_reset(s: *mut CSortRunSet) {
    unsafe {
        let set = &mut *s;
        let (n, owner) = (set.nruns as usize, set.resowner);
        set.nruns = 0;
        set.resowner = core::ptr::null_mut();
        for run in opt_slice_mut(set.runs, n) {
            run_close(run);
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
    let res: Result<(), SiftError> = (|| unsafe {
        let set = &*s;
        let (recsz, cxt) = (set.recsz, set.cxt);
        let runs = opt_slice(set.runs, set.nruns as usize);
        let (out_slot, n_slot, cap_slot) = (&mut *out, &mut *n, &mut *cap);
        for r in runs {
            if r.n == 0 || *r.fence > hi {
                continue;
            }
            let r_ptr: *const CSortRun = r;
            let mut c = CSortRunCur {
                run: core::ptr::null(),
                recsz: 0,
                pos: 0,
                blkno: -1,
                blk: core::ptr::null_mut(),
            };
            cur_init(&mut c, r_ptr, recsz, cxt.cast())?;
            sift_srun_cur_seek(&mut c, r_ptr, lo);
            let res: Result<(), SiftError> = (|| {
                loop {
                    let rec = cur_peek(&mut c)?;
                    if rec.is_null() {
                        break;
                    }
                    let k = rec_key(rec);
                    if k > hi {
                        break;
                    }
                    if k >= lo {
                        if *n_slot == *cap_slot {
                            let next_cap = (*cap_slot * 2).max(16);
                            let bytes = (next_cap as usize) * (recsz as usize);
                            let grown = if out_slot.is_null() {
                                sift_r3_host_srun_alloc_in(cxt, bytes)?
                            } else {
                                sift_r3_host_srun_repalloc_huge(
                                    cxt.cast(),
                                    (*out_slot).cast(),
                                    bytes,
                                )?
                            };
                            *cap_slot = next_cap;
                            *out_slot = grown.cast();
                        }
                        let dst = out_slot
                            .cast::<u8>()
                            .add((*n_slot as usize) * (recsz as usize));
                        sift_pg_base::guard::copy_opt(rec, dst, recsz as usize);
                        *n_slot += 1;
                    }
                    c.pos += 1;
                }
                Ok(())
            })();
            sift_r3_host_pfree(c.blk.cast());
            res?;
        }
        Ok(())
    })();
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { write_error(err, &e) },
    }
}
