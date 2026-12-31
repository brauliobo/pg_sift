use super::bsort::{BSORT_PHASE_READ_RANDOM_ROW, BlockSort, BsRandHdr, BsRandPos, CSiftBlockSort, bsort_mut};
use super::bsort_merge::resize_row_buffer;
use super::host::{phase_visit, sift_apc_bsort_clear_slot, sift_apc_bsort_store_slot};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::bytes::Record;
use sift_abi::{HostSlot, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::write_error;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{SpillPos, check_interrupts};
use sift_planner::sort_layout::BSORT_LEN_MASK;

#[derive(Copy, Clone)]
enum RowRef {
    Arena(usize, usize),
    Merge(usize, usize),
    Out(usize),
}

impl BlockSort {
    fn read_random_row(&mut self) -> Result<usize, SiftError> {
        phase_visit(BSORT_PHASE_READ_RANDOM_ROW);
        let rf = self.rand_file.as_ref().ok_or_else(|| SiftError::invariant("missing random file"))?;
        rf.seek(SpillPos { part: self.rpos.last_fileno, at: self.rpos.last_offset })?;
        let hdr: BsRandHdr = rf.read_one()?;
        self.rpos.prev_fileno = hdr.prev_fileno;
        self.rpos.prev_offset = hdr.prev_offset;
        let len = hdr.len as usize;
        resize_row_buffer(&mut self.out_buf, len);
        let rf = self.rand_file.as_ref().ok_or_else(|| SiftError::invariant("missing random file"))?;
        if len > 0 {
            rf.read(&mut self.out_buf[..len])?;
        }
        self.stats.read += BsRandHdr::LEN as u64 + u64::from(hdr.len);
        let next = rf.position()?;
        (self.rpos.next_fileno, self.rpos.next_offset) = (next.part, next.at);
        Ok(len)
    }

    fn next_row_dir(&mut self, forward: bool) -> Result<Option<RowRef>, SiftError> {
        if self.bound == 0 || self.total_rows == 0 {
            return Ok(None);
        }
        if self.nruns() == 0 && self.rand_file.is_none() {
            let nrows = self.entries.len() as u64;
            if forward {
                if self.rpos.idx >= nrows {
                    self.rpos.eof = true;
                    return Ok(None);
                }
                let e = self.entries[self.rpos.idx as usize];
                self.rpos.idx += 1;
                return Ok(Some(RowRef::Arena(e.off as usize, (e.len_flags & BSORT_LEN_MASK) as usize)));
            }
            if self.rpos.idx == 0 {
                return Ok(None);
            }
            if self.rpos.eof {
                self.rpos.eof = false;
            } else {
                self.rpos.idx -= 1;
                if self.rpos.idx == 0 {
                    return Ok(None);
                }
            }
            let e = self.entries[(self.rpos.idx - 1) as usize];
            return Ok(Some(RowRef::Arena(e.off as usize, (e.len_flags & BSORT_LEN_MASK) as usize)));
        }
        if self.rand_file.is_some() {
            if forward {
                if self.rpos.idx >= self.total_rows {
                    self.rpos.eof = true;
                    return Ok(None);
                }
                self.rpos.last_fileno = self.rpos.next_fileno;
                self.rpos.last_offset = self.rpos.next_offset;
                self.rpos.idx += 1;
            } else if self.rpos.idx == 0 {
                return Ok(None);
            } else if self.rpos.eof {
                self.rpos.eof = false;
            } else {
                self.rpos.idx -= 1;
                if self.rpos.idx == 0 {
                    self.rpos.next_fileno = 0;
                    self.rpos.next_offset = 0;
                    return Ok(None);
                }
                self.rpos.last_fileno = self.rpos.prev_fileno;
                self.rpos.last_offset = self.rpos.prev_offset;
            }
            return Ok(Some(RowRef::Out(self.read_random_row()?)));
        }
        if self.bound > 0 && self.emitted >= (self.bound as u64) {
            return Ok(None);
        }
        let Some((idx, lf, _k0)) = self.heap_next_row()? else {
            return Ok(None);
        };
        self.emitted += 1;
        Ok(Some(RowRef::Merge(idx, (lf & BSORT_LEN_MASK) as usize)))
    }

    pub(super) fn next_raw(&mut self) -> Result<Option<&[u8]>, SiftError> {
        let Some(r) = self.next_row_dir(true)? else {
            return Ok(None);
        };
        Ok(Some(match r {
            RowRef::Arena(off, len) => &self.arena[off..off + len],
            RowRef::Merge(idx, len) => &self.mruns[idx].cur_row[..len],
            RowRef::Out(len) => &self.out_buf[..len],
        }))
    }

    pub(super) unsafe fn get_slot(&mut self, forward: bool, slot: *mut HostSlot) -> Result<bool, SiftError> {
        // SAFETY: caller provides a valid `slot`; `self.out_buf` holds an aligned MinimalTuple.
        unsafe {
            sift_apc_bsort_clear_slot(slot);
            let Some(r) = self.next_row_dir(forward)? else {
                return Ok(false);
            };
            match r {
                RowRef::Out(_) => {}
                RowRef::Arena(off, len) => {
                    resize_row_buffer(&mut self.out_buf, len);
                    self.out_buf[..len].copy_from_slice(&self.arena[off..off + len]);
                }
                RowRef::Merge(idx, len) => {
                    resize_row_buffer(&mut self.out_buf, len);
                    self.out_buf[..len].copy_from_slice(&self.mruns[idx].cur_row[..len]);
                }
            }
            sift_apc_bsort_store_slot(slot, self.out_buf.as_ptr());
        }
        Ok(true)
    }

    pub(super) fn skip(&mut self, n: i64) -> Result<bool, SiftError> {
        if n <= 0 {
            return Ok(true);
        }
        if self.nruns() == 0 && self.rand_file.is_none() {
            let nrows = self.entries.len() as u64;
            if self.rpos.idx.saturating_add(n as u64) > nrows {
                self.rpos.idx = nrows;
                self.rpos.eof = true;
                return Ok(false);
            }
            self.rpos.idx += n as u64;
            return Ok(true);
        }
        for _ in 0..n {
            check_interrupts()?;
            if self.next_row_dir(true)?.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn rescan(&mut self) -> Result<(), SiftError> {
        self.emitted = 0;
        self.rpos = BsRandPos::default();
        if self.nruns() == 0 || self.rand_file.is_some() {
            return Ok(());
        }
        self.heap_free_runs();
        if let Some(tape) = self.tape.as_ref() {
            tape.headers.rewind()?;
        }
        self.heap_init_runs(self.nruns() as u32)
    }

    pub(super) fn mark(&mut self) {
        self.rmark = self.rpos;
    }

    pub(super) fn restore(&mut self) {
        self.rpos = self.rmark;
    }
}

pub unsafe fn sift_rs_bsort_next_raw(
    s: *mut CSiftBlockSort,
    out: *mut *const u8,
    out_len: *mut u32,
    has_row_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides a live `s` and writable output pointers.
    unsafe {
        match bsort_mut(s).and_then(BlockSort::next_raw) {
            Ok(Some(row)) => {
                *out = row.as_ptr();
                *out_len = row.len() as u32;
                *has_row_out = true;
                SiftStatus::Ok
            }
            Ok(None) => {
                *has_row_out = false;
                SiftStatus::Ok
            }
            Err(e) => write_error(err, &e),
        }
    }
}

pub unsafe fn sift_rs_bsort_get_slot(
    s: *mut CSiftBlockSort,
    forward: bool,
    slot: *mut HostSlot,
    has_row_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides a live `s` and valid `slot`.
    unsafe {
        match bsort_mut(s).and_then(|sr| sr.get_slot(forward, slot)) {
            Ok(has) => {
                *has_row_out = has;
                SiftStatus::Ok
            }
            Err(e) => write_error(err, &e),
        }
    }
}

pub unsafe fn sift_rs_bsort_skip(
    s: *mut CSiftBlockSort,
    n: i64,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller provides a live `s`.
    unsafe {
        match bsort_mut(s).and_then(|sr| sr.skip(n)) {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(e) => write_error(err, &e),
        }
    }
}

pub unsafe fn sift_rs_bsort_rescan(s: *mut CSiftBlockSort, err: &mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller provides a live `s`.
    unsafe {
        match bsort_mut(s).and_then(BlockSort::rescan) {
            Ok(()) => SiftStatus::Ok,
            Err(e) => write_error(err, &e),
        }
    }
}

pub unsafe extern "C" fn sift_bsort_mark(s: *mut CSiftBlockSort) {
    // SAFETY: caller provides a live `s`.
    if let Ok(sr) = unsafe { bsort_mut(s) } {
        sr.mark();
    }
}

pub unsafe extern "C" fn sift_bsort_restore(s: *mut CSiftBlockSort) {
    // SAFETY: caller provides a live `s`.
    if let Ok(sr) = unsafe { bsort_mut(s) } {
        sr.restore();
    }
}

pub(crate) unsafe fn bsort_next_raw_impl(s: *mut CSiftBlockSort) -> Result<Option<(*const u8, u32)>, SiftError> {
    // SAFETY: caller provides live `s`.
    Ok(unsafe { bsort_mut(s) }?.next_raw()?.map(|row| (row.as_ptr(), row.len() as u32)))
}

pub(crate) unsafe fn bsort_get_slot_impl(
    s: *mut CSiftBlockSort,
    forward: bool,
    slot: *mut HostSlot,
) -> Result<bool, SiftError> {
    // SAFETY: caller provides live `s` and valid `slot`.
    unsafe { bsort_mut(s)?.get_slot(forward, slot) }
}

pub(crate) unsafe fn bsort_skip_impl(s: *mut CSiftBlockSort, n: i64) -> Result<bool, SiftError> {
    // SAFETY: caller provides live `s`.
    unsafe { bsort_mut(s) }?.skip(n)
}

pub unsafe extern "C" fn sift_bsort_begin_raw(
    parent: *mut sift_abi::HostMemCtx,
    budget: u64,
    bound: i64,
    random_access: bool,
    parallel_safe: bool,
    cmp: Option<super::bsort::SiftBsRawCmp>,
    cmp_arg: *mut c_void,
) -> *mut CSiftBlockSort {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            super::bsort::sift_rs_bsort_begin_raw(super::bsort::SiftRsBsortBeginRawArgs {
                parent: parent.cast(),
                budget,
                bound,
                random_access,
                parallel_safe,
                cmp,
                cmp_arg: cmp_arg.cast(),
                out,
            })
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_bsort_begin_tuple(
    parent: *mut sift_abi::HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
    nkeys: c_int,
    attnos: *const i16,
    sortops: *const u32,
    collations: *const u32,
    nulls_first: *const bool,
    budget: u64,
    bound: i64,
    random_access: bool,
) -> *mut CSiftBlockSort {
    let mut out = ptr::null_mut();
    // SAFETY: C entrypoint; forwards validated arguments to `sift_rs_bsort_begin_tuple`.
    unsafe {
        pg_global::call(|eb| {
            super::bsort::sift_rs_bsort_begin_tuple(
                parent.cast(),
                desc.cast(),
                nkeys,
                attnos,
                sortops,
                collations,
                nulls_first,
                budget,
                bound,
                random_access,
                &mut out,
                eb,
            )
        });
    }
    out
}

pub unsafe extern "C" fn sift_bsort_put_raw(s: *mut CSiftBlockSort, k0: u64, data: *const u8, len: u32) {
    // SAFETY: C entrypoint; forwards validated arguments to `sift_rs_bsort_put_raw`.
    unsafe { pg_global::call(|eb| super::bsort::sift_rs_bsort_put_raw(s, k0, data, len, eb)) };
}

pub unsafe extern "C" fn sift_bsort_put_slot(s: *mut CSiftBlockSort, slot: *mut HostSlot) {
    // SAFETY: C entrypoint; forwards validated arguments to `sift_rs_bsort_put_slot`.
    unsafe { pg_global::call(|eb| super::bsort::sift_rs_bsort_put_slot(s, slot, eb)) };
}

pub unsafe extern "C" fn sift_bsort_finish(s: *mut CSiftBlockSort) {
    // SAFETY: C entrypoint; forwards validated `s` to `sift_rs_bsort_finish`.
    unsafe { pg_global::call(|eb| super::bsort::sift_rs_bsort_finish(s, eb)) };
}

pub unsafe extern "C" fn sift_bsort_next_raw(s: *mut CSiftBlockSort, out: *mut *const u8, out_len: *mut u32) -> bool {
    let mut has = false;
    // SAFETY: C entrypoint; forwards validated pointers to `sift_rs_bsort_next_raw`.
    unsafe { pg_global::call(|eb| sift_rs_bsort_next_raw(s, out, out_len, &mut has, eb)) };
    has
}

pub unsafe extern "C" fn sift_bsort_get_slot(s: *mut CSiftBlockSort, forward: bool, slot: *mut HostSlot) -> bool {
    let mut has = false;
    // SAFETY: C entrypoint; forwards validated `s` and `slot` to `sift_rs_bsort_get_slot`.
    unsafe { pg_global::call(|eb| sift_rs_bsort_get_slot(s, forward, slot, &mut has, eb)) };
    has
}

pub unsafe extern "C" fn sift_bsort_skip(s: *mut CSiftBlockSort, n: i64) -> bool {
    let mut ok = false;
    // SAFETY: C entrypoint; forwards validated `s` to `sift_rs_bsort_skip`.
    unsafe { pg_global::call(|eb| sift_rs_bsort_skip(s, n, &mut ok, eb)) };
    ok
}

pub unsafe extern "C" fn sift_bsort_rescan(s: *mut CSiftBlockSort) {
    // SAFETY: C entrypoint; forwards validated `s` to `sift_rs_bsort_rescan`.
    unsafe { pg_global::call(|eb| sift_rs_bsort_rescan(s, eb)) };
}
