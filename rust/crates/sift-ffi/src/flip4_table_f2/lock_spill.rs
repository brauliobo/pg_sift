//! Thin C-ABI FFI shim for `src/table/f2/lock/spill.c` (`sift_esc_eff_caps`,
//! `sift_esc_allow_rel_whole`, and BufFile spill runs).
//!
//! Escalation cap calculation, spill record comparison/deduplication/filtering,
//! and min-cursor selection live in `#![forbid(unsafe_code)]`
//! `sift_table_f2::lock::spill`.

use core::cell::RefCell;
use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_shm::RelFileLocator;
use sift_table_f2::lock::SIFT_ROWLOCK_ESCALATE_AT;
use sift_table_f2::lock::spill::{
    self, SIFT_SPILL_BATCH, SIFT_SPILL_MAX_RUNS, SIFT_SPILL_READ_BUF, TouchedSpillRec,
};

use crate::am_table_ffi::host_helpers::host_limit;
use crate::ffi_guard;

use super::{CSiftTouched, host_err};
use crate::flip4_table_f2::host_call;
use crate::guard::opt_slice;

impl From<CSiftTouched> for TouchedSpillRec {
    #[inline]
    fn from(r: CSiftTouched) -> Self {
        Self {
            key: r.key,
            part_id: r.part_id,
            xid: r.xid,
            subxid: r.subxid,
        }
    }
}

impl From<TouchedSpillRec> for CSiftTouched {
    #[inline]
    fn from(r: TouchedSpillRec) -> Self {
        Self {
            key: r.key,
            part_id: r.part_id,
            xid: r.xid,
            subxid: r.subxid,
        }
    }
}

#[derive(Copy, Clone, Debug)]
struct SpillRun {
    file: *mut c_void,
    nrecs: u32,
}

#[derive(Default, Debug)]
struct SpillState {
    runs: Vec<SpillRun>,
}

thread_local! {
    static SPILL: RefCell<SpillState> = RefCell::new(SpillState::default());
}

/// Safe non-longjmping BufFile host operations supplied by `src/host_pg/table_f2_pg.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSpillHostOps {
    pub create_and_write: unsafe extern "C" fn(
        data: *const CSiftTouched,
        n: u32,
        file_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub append: unsafe extern "C" fn(
        file_slot: *mut *mut c_void,
        data: *const CSiftTouched,
        n: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub seek_start: unsafe extern "C" fn(
        file: *mut c_void,
        aborting: bool,
        ok_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub read_recs: unsafe extern "C" fn(
        file: *mut c_void,
        dst: *mut CSiftTouched,
        want: u32,
        aborting: bool,
        got_out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub close_file: unsafe extern "C" fn(file: *mut c_void),
    pub release_env: unsafe extern "C" fn(),
    pub invoke_batch: unsafe extern "C" fn(
        fn_ptr: unsafe extern "C" fn(*const CSiftTouched, u32, *mut c_void),
        recs: *const CSiftTouched,
        n: u32,
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
}

/// Computes effective per-partition and per-relation tier-1 row-lock caps.
///
/// # Safety
/// `part_cap` and `rel_cap` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_esc_eff_caps(
    base_rel_cap: u32,
    mode: c_int,
    backend_cache_kb: c_int,
    temp_file_limit: c_int,
    part_cap: *mut u32,
    rel_cap: *mut u32,
) {
    let lim = host_limit(c"rowlock_escalate_at", SIFT_ROWLOCK_ESCALATE_AT as i64) as u32;
    let (pc, rc) = spill::esc_eff_caps(lim, base_rel_cap, mode, backend_cache_kb, temp_file_limit);
    // SAFETY: caller guarantees non-null output pointers are writable.
    unsafe {
        if !part_cap.is_null() {
            *part_cap = pc;
        }
        if !rel_cap.is_null() {
            *rel_cap = rc;
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rowlock_spill_can_write() -> bool {
    SPILL.with(|cell| cell.borrow().runs.len() < SIFT_SPILL_MAX_RUNS)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rowlock_spill_has_runs() -> bool {
    SPILL.with(|cell| !cell.borrow().runs.is_empty())
}

/// Sorts, deduplicates, and writes a touched-row spill run through `ops`.
///
/// # Safety
/// `recs` must have `n` readable elements; `ops` must be valid; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_rowlock_spill_write_run(
    recs: *const CSiftTouched,
    n: u32,
    ops: *const CSpillHostOps,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if n == 0 || recs.is_null() || ops.is_null() || !sift_rowlock_spill_can_write() {
            return Ok(());
        }
        // SAFETY: caller guarantees `ops` is valid and `recs` has `n` readable elements.
        let (host, raw_recs) = unsafe { (*ops, opt_slice(recs, n as usize)) };
        let mut sorted: Vec<TouchedSpillRec> = raw_recs
            .iter()
            .copied()
            .map(TouchedSpillRec::from)
            .collect();
        let uniq = spill::sort_dedup_spill_recs(&mut sorted);
        let c_sorted: Vec<CSiftTouched> = sorted
            .into_iter()
            .take(uniq)
            .map(CSiftTouched::from)
            .collect();
        let mut bf: *mut c_void = core::ptr::null_mut();
        // SAFETY: `create_and_write` wraps PG BufFile I/O in `SIFT_HOST_TRY`.
        host_call(|eb| unsafe {
            (host.create_and_write)(c_sorted.as_ptr(), c_sorted.len() as u32, &mut bf, eb)
        })?;
        let stored = SPILL.with(|cell| {
            let mut st_ref = cell.borrow_mut();
            if st_ref.runs.len() < SIFT_SPILL_MAX_RUNS {
                st_ref.runs.push(SpillRun {
                    file: bf,
                    nrecs: c_sorted.len() as u32,
                });
                true
            } else {
                false
            }
        });
        if !stored && !bf.is_null() {
            // SAFETY: closes unused BufFile handle.
            unsafe { (host.close_file)(bf) };
        }
        Ok(())
    })
}

struct SpillCursor {
    file: *mut c_void,
    buf: [TouchedSpillRec; SIFT_SPILL_READ_BUF],
    pos: usize,
    len: usize,
    rem: u32,
    eof: bool,
}

impl SpillCursor {
    fn new(run: SpillRun) -> Self {
        Self {
            file: run.file,
            buf: [TouchedSpillRec::default(); SIFT_SPILL_READ_BUF],
            pos: 0,
            len: 0,
            rem: run.nrecs,
            eof: false,
        }
    }

    fn refill(&mut self, host: &CSpillHostOps, aborting: bool) -> Result<bool, SiftError> {
        if self.rem == 0 {
            self.eof = true;
            self.pos = 0;
            self.len = 0;
            return Ok(true);
        }
        let want = self.rem.min(SIFT_SPILL_READ_BUF as u32);
        let mut raw = [CSiftTouched::default(); SIFT_SPILL_READ_BUF];
        let mut got = 0u32;
        let mut local_eb = SiftErrBuf::zeroed();
        // SAFETY: `read_recs` wraps PG BufFile read in `SIFT_HOST_TRY`.
        let st = unsafe {
            (host.read_recs)(
                self.file,
                raw.as_mut_ptr(),
                want,
                aborting,
                &mut got,
                &mut local_eb,
            )
        };
        if st != SiftStatus::Ok {
            return if aborting {
                Ok(false)
            } else {
                Err(host_err(st, &local_eb))
            };
        }
        let n = (got as usize).min(SIFT_SPILL_READ_BUF);
        for (dst, &src) in self.buf.iter_mut().zip(raw.iter()).take(n) {
            *dst = TouchedSpillRec::from(src);
        }
        self.len = n;
        self.pos = 0;
        if self.len == 0 {
            self.eof = true;
            self.rem = 0;
        } else {
            self.rem -= got;
        }
        Ok(true)
    }
}

fn init_cursors(
    runs: &[SpillRun],
    host: &CSpillHostOps,
    aborting: bool,
) -> Result<(Vec<SpillCursor>, bool), SiftError> {
    let mut cursors: Vec<SpillCursor> = runs.iter().copied().map(SpillCursor::new).collect();
    for c in &mut cursors {
        let mut seek_ok = false;
        let mut local_eb = SiftErrBuf::zeroed();
        // SAFETY: `seek_start` wraps `BufFileSeek` in `SIFT_HOST_TRY`.
        let st = unsafe { (host.seek_start)(c.file, aborting, &mut seek_ok, &mut local_eb) };
        if st != SiftStatus::Ok {
            return if aborting {
                Ok((cursors, false))
            } else {
                Err(host_err(st, &local_eb))
            };
        }
        if !seek_ok || !c.refill(host, aborting)? {
            return Ok((cursors, false));
        }
    }
    Ok((cursors, true))
}

fn next_merged_key(
    cursors: &mut [SpillCursor],
    host: &CSpillHostOps,
    aborting: bool,
    prev: &mut Option<TouchedSpillRec>,
) -> Result<Option<(bool, TouchedSpillRec)>, SiftError> {
    loop {
        let Some(b) = spill::pick_min_spill_cursor(cursors, |c| c.eof, |c| &c.buf[c.pos]) else {
            return Ok(None);
        };
        let rec = cursors[b].buf[cursors[b].pos];
        cursors[b].pos += 1;
        if cursors[b].pos >= cursors[b].len && !cursors[b].refill(host, aborting)? {
            return Ok(Some((false, rec)));
        }
        if prev.is_none_or(|p| !spill::spill_same_key(&rec, &p)) {
            *prev = Some(rec);
            return Ok(Some((true, rec)));
        }
    }
}

fn dispatch_batch(
    host: &CSpillHostOps,
    fn_ptr: unsafe extern "C" fn(*const CSiftTouched, u32, *mut c_void),
    arg: *mut c_void,
    batch: &mut Vec<CSiftTouched>,
    aborting: bool,
) -> Result<bool, SiftError> {
    if batch.is_empty() {
        return Ok(true);
    }
    let mut local_eb = SiftErrBuf::zeroed();
    // SAFETY: `invoke_batch` wraps callback in `SIFT_HOST_TRY`.
    let st = unsafe {
        (host.invoke_batch)(
            fn_ptr,
            batch.as_ptr(),
            batch.len() as u32,
            arg,
            &mut local_eb,
        )
    };
    batch.clear();
    if st != SiftStatus::Ok {
        return if aborting {
            Ok(false)
        } else {
            Err(host_err(st, &local_eb))
        };
    }
    Ok(true)
}

fn append_keep(
    host: &CSpillHostOps,
    keep_bf: &mut *mut c_void,
    keep_buf: &mut Vec<CSiftTouched>,
    keep_nrecs: &mut u32,
) -> Result<(), SiftError> {
    if keep_buf.is_empty() {
        return Ok(());
    }
    // SAFETY: `append` wraps `BufFileWrite` in `SIFT_HOST_TRY`.
    host_call(|eb| unsafe {
        (host.append)(keep_bf, keep_buf.as_ptr(), keep_buf.len() as u32, eb)
    })?;
    *keep_nrecs += keep_buf.len() as u32;
    keep_buf.clear();
    Ok(())
}

/// K-way merges all spilled runs, invoking `fn_ptr` in batches of `SIFT_SPILL_BATCH`.
///
/// # Safety
/// `loc` may be null; `ops` and `ok_out` must be valid; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_rowlock_spill_merge_batches(
    loc: *const RelFileLocator,
    part_id: u64,
    subxid: u32,
    aborting: bool,
    fn_ptr: unsafe extern "C" fn(*const CSiftTouched, u32, *mut c_void),
    arg: *mut c_void,
    ops: *const CSpillHostOps,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let runs: Vec<SpillRun> = SPILL.with(|cell| cell.borrow().runs.clone());
        if runs.is_empty() {
            if !ok_out.is_null() {
                // SAFETY: caller guarantees `ok_out` is writable.
                unsafe { *ok_out = true };
            }
            return Ok(());
        }
        // SAFETY: caller guarantees `ops` is valid and `loc` is null or readable.
        let (host, filter_loc) = unsafe { (*ops, loc.as_ref().copied()) };
        let (mut cursors, mut ok) = init_cursors(&runs, &host, aborting)?;
        let mut batch = Vec::with_capacity(SIFT_SPILL_BATCH);
        let mut prev = None;
        while ok {
            match next_merged_key(&mut cursors, &host, aborting, &mut prev)? {
                Some((false, _)) => ok = false,
                Some((true, rec)) => {
                    if spill::spill_rec_matches(&rec, filter_loc, part_id, subxid) {
                        if batch.len() >= SIFT_SPILL_BATCH {
                            ok = dispatch_batch(&host, fn_ptr, arg, &mut batch, aborting)?;
                        }
                        if ok {
                            batch.push(CSiftTouched::from(rec));
                        }
                    }
                }
                None => break,
            }
        }
        if ok {
            ok = dispatch_batch(&host, fn_ptr, arg, &mut batch, aborting)?;
        }
        if !ok_out.is_null() {
            // SAFETY: caller guarantees `ok_out` is writable.
            unsafe { *ok_out = ok };
        }
        Ok(())
    })
}

/// K-way merges runs, dispatching matching records to `fn_ptr` and compacting
/// non-matching records into a single retained spill run.
///
/// # Safety
/// `loc` may be null; `ops` must be valid; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_rowlock_spill_consume_batches(
    loc: *const RelFileLocator,
    part_id: u64,
    subxid: u32,
    fn_ptr: unsafe extern "C" fn(*const CSiftTouched, u32, *mut c_void),
    arg: *mut c_void,
    ops: *const CSpillHostOps,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let runs: Vec<SpillRun> = SPILL.with(|cell| cell.borrow().runs.clone());
        if runs.is_empty() {
            return Ok(());
        }
        // SAFETY: caller guarantees `ops` is valid and `loc` is null or readable.
        let (host, filter_loc) = unsafe { (*ops, loc.as_ref().copied()) };
        let mut keep_bf: *mut c_void = core::ptr::null_mut();
        let mut keep_nrecs = 0u32;

        let res: Result<(), SiftError> = (|| {
            let (mut cursors, _) = init_cursors(&runs, &host, false)?;
            let mut batch = Vec::with_capacity(SIFT_SPILL_BATCH);
            let mut keep_buf = Vec::with_capacity(SIFT_SPILL_READ_BUF);
            let mut prev = None;
            while let Some((_, rec)) = next_merged_key(&mut cursors, &host, false, &mut prev)? {
                if spill::spill_rec_matches(&rec, filter_loc, part_id, subxid) {
                    if batch.len() >= SIFT_SPILL_BATCH {
                        let _ = dispatch_batch(&host, fn_ptr, arg, &mut batch, false)?;
                    }
                    batch.push(CSiftTouched::from(rec));
                } else {
                    keep_buf.push(CSiftTouched::from(rec));
                    if keep_buf.len() >= SIFT_SPILL_READ_BUF {
                        append_keep(&host, &mut keep_bf, &mut keep_buf, &mut keep_nrecs)?;
                    }
                }
            }
            let _ = dispatch_batch(&host, fn_ptr, arg, &mut batch, false)?;
            append_keep(&host, &mut keep_bf, &mut keep_buf, &mut keep_nrecs)?;
            Ok(())
        })();

        if let Err(e) = res {
            if !keep_bf.is_null() {
                // SAFETY: closes partially written keep file on error.
                unsafe { (host.close_file)(keep_bf) };
            }
            return Err(e);
        }
        if keep_nrecs == 0 {
            // SAFETY: `ops` is valid.
            unsafe { sift_rs_rowlock_spill_reset(ops) };
        } else {
            for r in &runs {
                if !r.file.is_null() {
                    // SAFETY: closes superseded spill run file.
                    unsafe { (host.close_file)(r.file) };
                }
            }
            SPILL.with(|cell| {
                let mut st_ref = cell.borrow_mut();
                st_ref.runs.clear();
                st_ref.runs.push(SpillRun {
                    file: keep_bf,
                    nrecs: keep_nrecs,
                });
            });
        }
        Ok(())
    })
}

/// Closes all open spill runs and releases the spill resource owner/context.
///
/// # Safety
/// `ops` must be a valid `CSpillHostOps` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_rowlock_spill_reset(ops: *const CSpillHostOps) {
    let runs = SPILL.with(|cell| {
        let mut st_ref = cell.borrow_mut();
        core::mem::take(&mut st_ref.runs)
    });
    // SAFETY: caller passes a valid `CSpillHostOps` pointer.
    unsafe {
        if let Some(host) = ops.as_ref() {
            for r in runs {
                if !r.file.is_null() {
                    (host.close_file)(r.file);
                }
            }
            (host.release_env)();
        }
    }
}
