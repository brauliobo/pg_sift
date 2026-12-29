use crate::common::CSiftTouched;
use crate::host_helpers::host_limit;
use crate::leaf::{CSiftF2PgIo, lock_op};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_shm::RelFileLocator;
use sift_table_f2::lock::SIFT_ROWLOCK_ESCALATE_AT;
use sift_table_f2::lock::spill::{
    self, SIFT_SPILL_BATCH, SIFT_SPILL_MAX_RUNS, SIFT_SPILL_READ_BUF, TouchedSpillRec,
};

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
    file: *mut sift_abi::HostBufFile,
    nrecs: u32,
}
#[derive(Default, Debug)]
struct SpillState {
    runs: Vec<SpillRun>,
}
sift_pg_base::pg_backend_local! {
    static SPILL: RefCell<SpillState> = RefCell::new(SpillState::default());
}

fn spill_close_file(file: *mut sift_abi::HostBufFile) {
    let _ = lock_op(
        5,
        &mut CSiftF2PgIo {
            p1: file.cast(),
            ..Default::default()
        },
    );
}

pub fn sift_rs_esc_eff_caps(
    base_rel_cap: u32,
    mode: c_int,
    backend_cache_kb: c_int,
    temp_file_limit: c_int,
    part_cap: &mut u32,
    rel_cap: &mut u32,
) {
    let lim = host_limit(c"rowlock_escalate_at", SIFT_ROWLOCK_ESCALATE_AT as i64) as u32;
    let (pc, rc) = spill::esc_eff_caps(lim, base_rel_cap, mode, backend_cache_kb, temp_file_limit);
    *part_cap = pc;
    *rel_cap = rc;
}
pub fn sift_rowlock_spill_can_write() -> bool {
    SPILL.with(|cell| cell.borrow().runs.len() < SIFT_SPILL_MAX_RUNS)
}
pub fn sift_rowlock_spill_has_runs() -> bool {
    SPILL.with(|cell| !cell.borrow().runs.is_empty())
}
pub unsafe fn sift_rs_rowlock_spill_write_run(
    recs: *const CSiftTouched,
    n: u32,
) -> Result<(), SiftError> {
    unsafe {
        if n == 0 || recs.is_null() || !sift_rowlock_spill_can_write() {
            return Ok(());
        }
        let mut sorted: Vec<TouchedSpillRec> = opt_slice(recs, n as usize)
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
        let mut io = CSiftF2PgIo {
            cp0: c_sorted.as_ptr().cast(),
            u0: (c_sorted.len() * size_of::<CSiftTouched>()) as u64,
            ..Default::default()
        };
        lock_op(1, &mut io)?;
        let bf: *mut sift_abi::HostBufFile = io.p1.cast();
        let stored = SPILL.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.runs.len() < SIFT_SPILL_MAX_RUNS {
                st.runs.push(SpillRun {
                    file: bf,
                    nrecs: c_sorted.len() as u32,
                });
                true
            } else {
                false
            }
        });
        if !stored && !bf.is_null() {
            spill_close_file(bf);
        }
        Ok(())
    }
}

struct SpillCursor {
    file: *mut sift_abi::HostBufFile,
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
    fn refill(&mut self, aborting: bool) -> Result<bool, SiftError> {
        if self.rem == 0 {
            self.eof = true;
            self.pos = 0;
            self.len = 0;
            return Ok(true);
        }
        let want = self.rem.min(SIFT_SPILL_READ_BUF as u32);
        let mut raw = [CSiftTouched::default(); SIFT_SPILL_READ_BUF];
        let mut io = CSiftF2PgIo {
            p1: self.file.cast(),
            p2: raw.as_mut_ptr().cast(),
            u0: (want as u64) * (size_of::<CSiftTouched>() as u64),
            b0: aborting,
            ..Default::default()
        };
        if let Err(e) = lock_op(4, &mut io) {
            return if aborting { Ok(false) } else { Err(e) };
        }
        let got = (io.u1 / (size_of::<CSiftTouched>() as u64)) as u32;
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

fn init_cursors(runs: &[SpillRun], aborting: bool) -> Result<(Vec<SpillCursor>, bool), SiftError> {
    let mut cursors: Vec<SpillCursor> = runs.iter().copied().map(SpillCursor::new).collect();
    for c in &mut cursors {
        let mut io = CSiftF2PgIo {
            p1: c.file.cast(),
            b0: aborting,
            b1: true,
            ..Default::default()
        };
        if let Err(e) = lock_op(3, &mut io) {
            return if aborting {
                Ok((cursors, false))
            } else {
                Err(e)
            };
        }
        if !io.b1 || !c.refill(aborting)? {
            return Ok((cursors, false));
        }
    }
    Ok((cursors, true))
}

fn next_merged_key(
    cursors: &mut [SpillCursor],
    aborting: bool,
    prev: &mut Option<TouchedSpillRec>,
) -> Result<Option<(bool, TouchedSpillRec)>, SiftError> {
    loop {
        let Some(b) = spill::pick_min_spill_cursor(cursors, |c| c.eof, |c| &c.buf[c.pos]) else {
            return Ok(None);
        };
        let rec = cursors[b].buf[cursors[b].pos];
        cursors[b].pos += 1;
        if cursors[b].pos >= cursors[b].len && !cursors[b].refill(aborting)? {
            return Ok(Some((false, rec)));
        }
        if prev.is_none_or(|p| !spill::spill_same_key(&rec, &p)) {
            *prev = Some(rec);
            return Ok(Some((true, rec)));
        }
    }
}

fn dispatch_batch(
    fn_ptr: unsafe extern "C" fn(*const CSiftTouched, u32, *mut c_void),
    arg: *mut c_void,
    batch: &mut Vec<CSiftTouched>,
    aborting: bool,
) -> Result<bool, SiftError> {
    if batch.is_empty() {
        return Ok(true);
    }
    let res = unsafe {
        sift_pg_base::pg::pg_try_call(|| fn_ptr(batch.as_ptr(), batch.len() as u32, arg))
    };
    batch.clear();
    match res {
        Ok(()) => Ok(true),
        Err(_) if aborting => Ok(false),
        Err(e) => Err(e),
    }
}

fn append_keep(
    keep_bf: &mut *mut sift_abi::HostBufFile,
    keep_buf: &mut Vec<CSiftTouched>,
    keep_nrecs: &mut u32,
) -> Result<(), SiftError> {
    if keep_buf.is_empty() {
        return Ok(());
    }
    let mut io = CSiftF2PgIo {
        p1: core::ptr::from_mut(keep_bf).cast(),
        cp0: keep_buf.as_ptr().cast(),
        u0: (keep_buf.len() * size_of::<CSiftTouched>()) as u64,
        ..Default::default()
    };
    lock_op(2, &mut io)?;
    *keep_nrecs += keep_buf.len() as u32;
    keep_buf.clear();
    Ok(())
}

pub unsafe fn sift_rs_rowlock_spill_merge_batches(
    loc: *const RelFileLocator,
    part_id: u64,
    subxid: u32,
    aborting: bool,
    fn_ptr: unsafe extern "C" fn(*const CSiftTouched, u32, *mut c_void),
    arg: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        let runs: Vec<SpillRun> = SPILL.with(|cell| cell.borrow().runs.clone());
        if runs.is_empty() {
            return Ok(true);
        }
        let filter_loc = loc.as_ref().copied();
        let (mut cursors, mut ok) = init_cursors(&runs, aborting)?;
        let mut batch = Vec::with_capacity(SIFT_SPILL_BATCH);
        let mut prev = None;
        while ok {
            match next_merged_key(&mut cursors, aborting, &mut prev)? {
                Some((false, _)) => ok = false,
                Some((true, rec)) => {
                    if spill::spill_rec_matches(&rec, filter_loc, part_id, subxid) {
                        if batch.len() >= SIFT_SPILL_BATCH {
                            ok = dispatch_batch(fn_ptr, arg, &mut batch, aborting)?;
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
            ok = dispatch_batch(fn_ptr, arg, &mut batch, aborting)?;
        }
        Ok(ok)
    }
}

pub unsafe fn sift_rs_rowlock_spill_consume_batches(
    loc: *const RelFileLocator,
    part_id: u64,
    subxid: u32,
    fn_ptr: unsafe extern "C" fn(*const CSiftTouched, u32, *mut c_void),
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let runs: Vec<SpillRun> = SPILL.with(|cell| cell.borrow().runs.clone());
        if runs.is_empty() {
            return Ok(());
        }
        let filter_loc = loc.as_ref().copied();
        let (mut keep_bf, mut keep_nrecs) = (core::ptr::null_mut(), 0u32);
        let res: Result<(), SiftError> = (|| {
            let (mut cursors, _) = init_cursors(&runs, false)?;
            let mut batch = Vec::with_capacity(SIFT_SPILL_BATCH);
            let mut keep_buf = Vec::with_capacity(SIFT_SPILL_READ_BUF);
            let mut prev = None;
            while let Some((_, rec)) = next_merged_key(&mut cursors, false, &mut prev)? {
                if spill::spill_rec_matches(&rec, filter_loc, part_id, subxid) {
                    if batch.len() >= SIFT_SPILL_BATCH {
                        let _ = dispatch_batch(fn_ptr, arg, &mut batch, false)?;
                    }
                    batch.push(CSiftTouched::from(rec));
                } else {
                    keep_buf.push(CSiftTouched::from(rec));
                    if keep_buf.len() >= SIFT_SPILL_READ_BUF {
                        append_keep(&mut keep_bf, &mut keep_buf, &mut keep_nrecs)?;
                    }
                }
            }
            let _ = dispatch_batch(fn_ptr, arg, &mut batch, false)?;
            append_keep(&mut keep_bf, &mut keep_buf, &mut keep_nrecs)?;
            Ok(())
        })();
        if let Err(e) = res {
            if !keep_bf.is_null() {
                spill_close_file(keep_bf);
            }
            return Err(e);
        }
        if keep_nrecs == 0 {
            sift_rs_rowlock_spill_reset();
        } else {
            for r in &runs {
                if !r.file.is_null() {
                    spill_close_file(r.file);
                }
            }
            SPILL.with(|cell| {
                let mut st = cell.borrow_mut();
                st.runs.clear();
                st.runs.push(SpillRun {
                    file: keep_bf,
                    nrecs: keep_nrecs,
                });
            });
        }
        Ok(())
    }
}

pub fn sift_rs_rowlock_spill_reset() {
    let runs = SPILL.with(|cell| core::mem::take(&mut cell.borrow_mut().runs));
    for r in runs {
        if !r.file.is_null() {
            spill_close_file(r.file);
        }
    }
    let _ = lock_op(6, &mut CSiftF2PgIo::default());
}
