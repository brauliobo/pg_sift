//! Rust cutover of `src/core/sortruns.c`.

pub(crate) use crate::r3_core_ffi::crt::cache_prog::sift_r3_host_pfree;
pub(crate) use crate::r3_core_ffi::crt::io_meta::{
    sift_r3_host_srun_alloc_in, sift_r3_host_srun_buffile_close_quiet,
    sift_r3_host_srun_buffile_create, sift_r3_host_srun_buffile_read_exact,
    sift_r3_host_srun_buffile_seek_block, sift_r3_host_srun_buffile_write,
    sift_r3_host_srun_repalloc_huge, sift_r3_host_srun_resowner_enter,
    sift_r3_host_srun_resowner_leave, sift_r3_host_srun_resowner_release,
    sift_r3_host_srun_test_phase,
};
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};

use super::{BLCKSZ, sift_r3_host_check_interrupts};
use crate::r3_f1_ws_ffi::scan::check_status;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CSortRun {
    pub file: *mut c_void,
    pub n: u64,
    pub fence: *mut u64,
    pub nblocks: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CSortRunSet {
    pub cxt: *mut c_void,
    pub resowner: *mut c_void,
    pub recsz: u32,
    pub runs: *mut CSortRun,
    pub nruns: u32,
    pub capruns: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CSortRunCur {
    pub run: *const CSortRun,
    pub recsz: u32,
    pub pos: u64,
    pub blkno: i64,
    pub blk: *mut u8,
}

struct RunWriter {
    set: *mut CSortRunSet,
    file: *mut c_void,
    blk: *mut u8,
    used: u32,
    capfence: u32,
    run: CSortRun,
}

#[inline]
unsafe fn rec_key(rec: *const u8) -> u64 {
    // SAFETY: every sort-run record starts with an 8-byte key.
    unsafe { core::ptr::read_unaligned(rec.cast::<u64>()) }
}

fn run_close(r: &mut CSortRun) {
    let f = r.file;
    let fence = r.fence;
    r.file = core::ptr::null_mut();
    r.fence = core::ptr::null_mut();
    // SAFETY: closes temp file quietly and frees fence array.
    unsafe {
        sift_r3_host_srun_buffile_close_quiet(f);
        if !fence.is_null() {
            sift_r3_host_pfree(fence.cast::<c_void>());
        }
    }
}

impl RunWriter {
    fn begin(set: *mut CSortRunSet, err: *mut SiftErrBuf) -> Result<Self, SiftStatus> {
        // SAFETY: `set` is valid.
        let cxt = unsafe { (*set).cxt };
        let mut file: *mut c_void = core::ptr::null_mut();
        // SAFETY: creates temp BufFile in `cxt` inside `SIFT_HOST_TRY`.
        check_status(unsafe { sift_r3_host_srun_buffile_create(cxt, &mut file, err) })?;
        let mut blk_raw: *mut c_void = core::ptr::null_mut();
        // SAFETY: allocates BLCKSZ page buffer in `cxt`.
        let st = unsafe { sift_r3_host_srun_alloc_in(cxt, BLCKSZ, &mut blk_raw, err) };
        if st != SiftStatus::Ok {
            // SAFETY: cleans up temp file on error.
            unsafe { sift_r3_host_srun_buffile_close_quiet(file) };
            return Err(st);
        }
        let capfence = 16u32;
        let mut fence_raw: *mut c_void = core::ptr::null_mut();
        // SAFETY: allocates initial fence array in `cxt`.
        let st = unsafe {
            sift_r3_host_srun_alloc_in(
                cxt,
                (capfence as usize) * core::mem::size_of::<u64>(),
                &mut fence_raw,
                err,
            )
        };
        if st != SiftStatus::Ok {
            // SAFETY: cleans up temp file and blk buffer on error.
            unsafe {
                sift_r3_host_srun_buffile_close_quiet(file);
                sift_r3_host_pfree(blk_raw);
            }
            return Err(st);
        }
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

    fn flush(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        let used = self.used as usize;
        // SAFETY: zero-pads tail of `BLCKSZ` buffer and writes full block to BufFile.
        unsafe {
            core::ptr::write_bytes(self.blk.add(used), 0, BLCKSZ - used);
            st_try!(sift_r3_host_srun_buffile_write(
                self.file, self.blk, BLCKSZ, err
            ));
        }
        self.used = 0;
        SiftStatus::Ok
    }

    fn put(&mut self, rec: *const u8, err: *mut SiftErrBuf) -> SiftStatus {
        // SAFETY: `self.set` is valid.
        let (cxt, recsz) = unsafe { ((*self.set).cxt, (*self.set).recsz) };
        if self.used == 0 {
            if self.run.nblocks == self.capfence {
                let next_cap = self.capfence * 2;
                let mut grown: *mut c_void = core::ptr::null_mut();
                // SAFETY: grows fence array in `cxt` inside `SIFT_HOST_TRY`.
                st_try!(unsafe {
                    sift_r3_host_srun_repalloc_huge(
                        cxt,
                        self.run.fence.cast::<c_void>(),
                        (next_cap as usize) * core::mem::size_of::<u64>(),
                        &mut grown,
                        err,
                    )
                });
                self.capfence = next_cap;
                self.run.fence = grown.cast::<u64>();
            }
            // SAFETY: `nblocks < capfence` and `rec` holds a valid record.
            unsafe {
                *self.run.fence.add(self.run.nblocks as usize) = rec_key(rec);
            }
            self.run.nblocks += 1;
        }
        // SAFETY: `used + recsz <= BLCKSZ` because `BLCKSZ % recsz == 0`.
        unsafe {
            core::ptr::copy_nonoverlapping(rec, self.blk.add(self.used as usize), recsz as usize);
        }
        self.used += recsz;
        self.run.n += 1;
        if self.used as usize == BLCKSZ {
            return self.flush(err);
        }
        SiftStatus::Ok
    }

    fn finish(mut self, err: *mut SiftErrBuf) -> Result<CSortRun, SiftStatus> {
        if self.used > 0 {
            let st = self.flush(err);
            if st != SiftStatus::Ok {
                self.abort();
                return Err(st);
            }
        }
        // Flush dirty BufFile tail now so a later close during abort cannot raise temp_file_limit.
        // SAFETY: seeks to block 0 inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_r3_host_srun_buffile_seek_block(self.file, 0, err) };
        if st != SiftStatus::Ok {
            self.abort();
            return Err(st);
        }
        // SAFETY: frees scratch block buffer.
        unsafe { sift_r3_host_pfree(self.blk.cast::<c_void>()) };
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
            // SAFETY: frees scratch block buffer.
            unsafe { sift_r3_host_pfree(self.blk.cast::<c_void>()) };
            self.blk = core::ptr::null_mut();
        }
    }
}

/// Replaces `sift_srun_init` from `src/core/sortruns.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srun_init(s: *mut CSortRunSet, cxt: *mut c_void, recsz: u32) {
    debug_assert!(BLCKSZ.is_multiple_of(recsz as usize) && recsz >= 8);
    // SAFETY: `s` is valid writable `SiftSortRunSet`.
    unsafe {
        *s = CSortRunSet {
            cxt,
            resowner: core::ptr::null_mut(),
            recsz,
            runs: core::ptr::null_mut(),
            nruns: 0,
            capruns: 0,
        };
    }
}

/// Fallible Rust core of `sift_srun_cur_init`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_srun_cur_init(
    c: *mut CSortRunCur,
    run: *const CSortRun,
    recsz: u32,
    cxt: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut blk: *mut c_void = core::ptr::null_mut();
    // SAFETY: allocates `BLCKSZ` cursor buffer in `cxt`.
    st_try!(unsafe { sift_r3_host_srun_alloc_in(cxt, BLCKSZ, &mut blk, err) });
    // SAFETY: `c` is valid writable `SiftSortRunCur`.
    unsafe {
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

/// Fallible Rust core of `sift_srun_cur_peek`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_srun_cur_peek(
    c: *mut CSortRunCur,
    out_rec: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `c` and `c->run` are valid.
    let cur = unsafe { &mut *c };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let run = unsafe { &*cur.run };
    if cur.pos >= run.n {
        // SAFETY: `out_rec` is writable.
        unsafe { *out_rec = core::ptr::null() };
        return SiftStatus::Ok;
    }
    let per = (BLCKSZ as u64) / u64::from(cur.recsz);
    let b = (cur.pos / per) as i64;
    if b != cur.blkno {
        // SAFETY: seeks and reads block `b` inside `SIFT_HOST_TRY`.
        st_try!(unsafe { sift_r3_host_srun_buffile_seek_block(run.file, b, err) });
        // SAFETY: reads `BLCKSZ` bytes into `cur.blk`.
        st_try!(unsafe { sift_r3_host_srun_buffile_read_exact(run.file, cur.blk, BLCKSZ, err) });
        cur.blkno = b;
    }
    let off = ((cur.pos % per) as usize) * (cur.recsz as usize);
    // SAFETY: `off + recsz <= BLCKSZ` and `out_rec` is writable.
    unsafe { *out_rec = cur.blk.add(off).cast::<c_void>() };
    SiftStatus::Ok
}

/// Replaces `sift_srun_cur_next` from `src/core/sortruns.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srun_cur_next(c: *mut CSortRunCur) {
    // SAFETY: `c` is valid.
    unsafe { (*c).pos += 1 };
}

/// Fallible Rust core of `sift_srun_cur_chunk`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_srun_cur_chunk(
    c: *mut CSortRunCur,
    out_n: *mut u32,
    out_rec: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rec: *const c_void = core::ptr::null();
    // SAFETY: peeks current record.
    st_try!(unsafe { sift_rs_r3_srun_cur_peek(c, &mut rec, err) });
    if rec.is_null() {
        // SAFETY: `out_rec` is writable.
        unsafe { *out_rec = core::ptr::null() };
        return SiftStatus::Ok;
    }
    // SAFETY: `c` and `c->run` are valid.
    let cur = unsafe { &mut *c };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let run = unsafe { &*cur.run };
    let per = (BLCKSZ as u64) / u64::from(cur.recsz);
    let n = (per - cur.pos % per).min(run.n - cur.pos) as u32;
    cur.pos += u64::from(n);
    // SAFETY: `out_n` and `out_rec` are writable.
    unsafe {
        *out_n = n;
        *out_rec = rec;
    }
    SiftStatus::Ok
}

fn run_start_block(r: &CSortRun, lo: u64) -> u32 {
    let mut l = 0u32;
    let mut h = r.nblocks;
    while l < h {
        let mid = l + (h - l) / 2;
        // SAFETY: `mid < r.nblocks`.
        if unsafe { *r.fence.add(mid as usize) } < lo {
            l = mid + 1;
        } else {
            h = mid;
        }
    }
    l.saturating_sub(1)
}

/// Replaces `sift_srun_cur_seek` from `src/core/sortruns.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srun_cur_seek(c: *mut CSortRunCur, run: *const CSortRun, lo: u64) {
    // SAFETY: `c` and `run` are valid.
    unsafe {
        let cur = &mut *c;
        let r = &*run;
        cur.run = run;
        cur.pos = u64::from(run_start_block(r, lo)) * ((BLCKSZ as u64) / u64::from(cur.recsz));
        cur.blkno = -1;
    }
}

fn merge_last(s: *mut CSortRunSet, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `s` has at least 2 runs.
    let (cxt, recsz, a_ptr, b_ptr) = unsafe {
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
    // SAFETY: initializes both cursors.
    st_try!(unsafe { sift_rs_r3_srun_cur_init(&mut ca, a_ptr, recsz, cxt, err) });
    // SAFETY: initializes cursor B.
    let st = unsafe { sift_rs_r3_srun_cur_init(&mut cb, b_ptr, recsz, cxt, err) };
    if st != SiftStatus::Ok {
        // SAFETY: frees cursor A buffer on error.
        unsafe { sift_r3_host_pfree(ca.blk.cast::<c_void>()) };
        return st;
    }

    let mut old_owner: *mut c_void = core::ptr::null_mut();
    // SAFETY: switches `CurrentResourceOwner` to `s->resowner`.
    let st =
        unsafe { sift_r3_host_srun_resowner_enter(&raw mut (*s).resowner, &mut old_owner, err) };
    if st != SiftStatus::Ok {
        // SAFETY: frees cursor buffers.
        unsafe {
            sift_r3_host_pfree(ca.blk.cast::<c_void>());
            sift_r3_host_pfree(cb.blk.cast::<c_void>());
        }
        return st;
    }

    let merged = (|| -> Result<CSortRun, SiftStatus> {
        let mut w = RunWriter::begin(s, err)?;
        // SAFETY: test phase wait hook.
        let st_p = unsafe { sift_r3_host_srun_test_phase(true, err) };
        if st_p != SiftStatus::Ok {
            w.abort();
            return Err(st_p);
        }
        let mut ra: *const c_void = core::ptr::null();
        let mut rb: *const c_void = core::ptr::null();
        // SAFETY: peeks initial records.
        let st_a = unsafe { sift_rs_r3_srun_cur_peek(&mut ca, &mut ra, err) };
        if st_a != SiftStatus::Ok {
            w.abort();
            return Err(st_a);
        }
        // SAFETY: peeks initial record B.
        let st_b = unsafe { sift_rs_r3_srun_cur_peek(&mut cb, &mut rb, err) };
        if st_b != SiftStatus::Ok {
            w.abort();
            return Err(st_b);
        }
        while !ra.is_null() || !rb.is_null() {
            // SAFETY: compares keys of non-null records.
            let take_a = rb.is_null()
                || (!ra.is_null()
                    && unsafe { rec_key(ra.cast::<u8>()) <= rec_key(rb.cast::<u8>()) });
            let (cur, rec) = if take_a {
                (&mut ca, &mut ra)
            } else {
                (&mut cb, &mut rb)
            };
            let st_w = w.put((*rec).cast::<u8>(), err);
            if st_w != SiftStatus::Ok {
                w.abort();
                return Err(st_w);
            }
            cur.pos += 1;
            // SAFETY: peeks next record from active cursor.
            let st_n = unsafe { sift_rs_r3_srun_cur_peek(cur, rec, err) };
            if st_n != SiftStatus::Ok {
                w.abort();
                return Err(st_n);
            }
            // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
            let st_ci = unsafe { sift_r3_host_check_interrupts(err) };
            if st_ci != SiftStatus::Ok {
                w.abort();
                return Err(st_ci);
            }
        }
        w.finish(err)
    })();

    // SAFETY: always restores `CurrentResourceOwner` and frees cursor buffers.
    unsafe {
        sift_r3_host_srun_resowner_leave(old_owner);
        sift_r3_host_pfree(ca.blk.cast::<c_void>());
        sift_r3_host_pfree(cb.blk.cast::<c_void>());
    }

    match merged {
        Ok(out) => {
            // SAFETY: closes merged input runs and replaces `a` with `out`.
            unsafe {
                run_close(&mut *a_ptr);
                run_close(&mut *b_ptr);
                *a_ptr = out;
                (*s).nruns -= 1;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// Fallible Rust core of `sift_srun_add`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_srun_add(
    s: *mut CSortRunSet,
    recs: *const c_void,
    n: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if n == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: `s` is valid.
    unsafe {
        if (*s).nruns == (*s).capruns {
            let next_cap = ((*s).capruns * 2).max(8);
            let mut grown: *mut c_void = core::ptr::null_mut();
            st_try!(sift_r3_host_srun_repalloc_huge(
                (*s).cxt,
                (*s).runs.cast::<c_void>(),
                (next_cap as usize) * core::mem::size_of::<CSortRun>(),
                &mut grown,
                err,
            ));
            (*s).capruns = next_cap;
            (*s).runs = grown.cast::<CSortRun>();
        }
    }

    let mut old_owner: *mut c_void = core::ptr::null_mut();
    // SAFETY: switches `CurrentResourceOwner`.
    crate::try_status!(unsafe {
        sift_r3_host_srun_resowner_enter(&raw mut (*s).resowner, &mut old_owner, err)
    });

    // SAFETY: `s` is valid.
    let recsz = unsafe { (*s).recsz as usize };
    let res = (|| -> Result<CSortRun, SiftStatus> {
        let mut w = RunWriter::begin(s, err)?;
        // SAFETY: test phase wait hook.
        let st_p = unsafe { sift_r3_host_srun_test_phase(false, err) };
        if st_p != SiftStatus::Ok {
            w.abort();
            return Err(st_p);
        }
        let base = recs.cast::<u8>();
        for i in 0..(n as usize) {
            // SAFETY: `recs` holds `n` records of `recsz` bytes.
            let st_w = w.put(unsafe { base.add(i * recsz) }, err);
            if st_w != SiftStatus::Ok {
                w.abort();
                return Err(st_w);
            }
        }
        w.finish(err)
    })();

    // SAFETY: always restores `CurrentResourceOwner`.
    unsafe { sift_r3_host_srun_resowner_leave(old_owner) };
    let out = match res {
        Ok(r) => r,
        Err(st) => return st,
    };

    // SAFETY: appends new run and applies geometric merge policy.
    unsafe {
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
            st_try!(merge_last(s, err));
        }
    }
    SiftStatus::Ok
}

/// Replaces `sift_srun_reset` from `src/core/sortruns.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_srun_reset(s: *mut CSortRunSet) {
    // SAFETY: `s` is valid.
    unsafe {
        let n = (*s).nruns as usize;
        let owner = (*s).resowner;
        (*s).nruns = 0;
        (*s).resowner = core::ptr::null_mut();
        for i in 0..n {
            run_close(&mut *(*s).runs.add(i));
        }
        if !owner.is_null() {
            sift_r3_host_srun_resowner_release(owner);
        }
    }
}

/// Fallible Rust core of `sift_srun_range`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_srun_range(
    s: *const CSortRunSet,
    lo: u64,
    hi: u64,
    out: *mut *mut c_void,
    n: *mut u32,
    cap: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s` is valid.
    let (nruns, recsz, cxt, runs) =
        unsafe { ((*s).nruns as usize, (*s).recsz, (*s).cxt, (*s).runs) };
    for i in 0..nruns {
        // SAFETY: `runs[i]` is valid.
        let r_ptr = unsafe { runs.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let r = unsafe { &*r_ptr };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if r.n == 0 || unsafe { *r.fence } > hi {
            continue;
        }
        let mut c = CSortRunCur {
            run: core::ptr::null(),
            recsz: 0,
            pos: 0,
            blkno: -1,
            blk: core::ptr::null_mut(),
        };
        // SAFETY: initializes cursor.
        st_try!(unsafe { sift_rs_r3_srun_cur_init(&mut c, r_ptr, recsz, cxt, err) });
        // SAFETY: seeks cursor to `lo`.
        unsafe { sift_srun_cur_seek(&mut c, r_ptr, lo) };
        let res = (|| -> SiftStatus {
            loop {
                let mut rec: *const c_void = core::ptr::null();
                // SAFETY: peeks record.
                st_try!(unsafe { sift_rs_r3_srun_cur_peek(&mut c, &mut rec, err) });
                if rec.is_null() {
                    break;
                }
                // SAFETY: reads key.
                let k = unsafe { rec_key(rec.cast::<u8>()) };
                if k > hi {
                    break;
                }
                if k >= lo {
                    // SAFETY: grows output array if needed and copies record.
                    unsafe {
                        if *n == *cap {
                            let next_cap = (*cap * 2).max(16);
                            let mut grown: *mut c_void = core::ptr::null_mut();
                            let bytes = (next_cap as usize) * (recsz as usize);
                            st_try!(if (*out).is_null() {
                                sift_r3_host_srun_alloc_in(cxt, bytes, &mut grown, err)
                            } else {
                                sift_r3_host_srun_repalloc_huge(cxt, *out, bytes, &mut grown, err)
                            });
                            *cap = next_cap;
                            *out = grown;
                        }
                        let dst = (*out).cast::<u8>().add((*n as usize) * (recsz as usize));
                        core::ptr::copy_nonoverlapping(rec.cast::<u8>(), dst, recsz as usize);
                        *n += 1;
                    }
                }
                c.pos += 1;
            }
            SiftStatus::Ok
        })();
        // SAFETY: always frees cursor buffer.
        unsafe { sift_r3_host_pfree(c.blk.cast::<c_void>()) };
        if res != SiftStatus::Ok {
            return res;
        }
    }
    SiftStatus::Ok
}
