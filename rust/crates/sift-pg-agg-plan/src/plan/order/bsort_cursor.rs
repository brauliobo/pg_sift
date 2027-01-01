use super::bsort::{BSORT_PHASE_READ_RANDOM_ROW, BlockSort, BsRandHdr, BsRandPos, CSiftBlockSort, bsort_mut};
use super::bsort_merge::resize_row_buffer;
use super::host::{phase_visit, sift_apc_bsort_clear_slot, sift_apc_bsort_store_slot};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostSlot;
use sift_abi::bytes::Record;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef, borrow::PgRef};
use sift_pg_base::pg::{SpillPos, check_interrupts};
use sift_pg_base::pg::{entry, frame::global as pg_global};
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

    pub fn next_raw(&mut self) -> Result<Option<&[u8]>, SiftError> {
        let Some(r) = self.next_row_dir(true)? else {
            return Ok(None);
        };
        Ok(Some(match r {
            RowRef::Arena(off, len) => &self.arena[off..off + len],
            RowRef::Merge(idx, len) => &self.mruns[idx].cur_row[..len],
            RowRef::Out(len) => &self.out_buf[..len],
        }))
    }

    pub unsafe fn get_slot(&mut self, forward: bool, slot: &HostSlot) -> Result<bool, SiftError> {
        // SAFETY: caller provides a valid `slot`; `self.out_buf` holds an aligned MinimalTuple.
        unsafe {
            sift_apc_bsort_clear_slot(slot.as_ptr());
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
            sift_apc_bsort_store_slot(slot.as_ptr(), self.out_buf.as_ptr());
        }
        Ok(true)
    }

    pub fn skip(&mut self, n: i64) -> Result<bool, SiftError> {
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

pub unsafe extern "C" fn sift_bsort_mark(s: *mut CSiftBlockSort) {
    unsafe {
        pg_global::result(|| {
            bsort_mut(PgRef::from_raw(s.cast()))?.mark();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_bsort_restore(s: *mut CSiftBlockSort) {
    unsafe {
        pg_global::result(|| {
            bsort_mut(PgRef::from_raw(s.cast()))?.restore();
            Ok(())
        })
    }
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
        entry::run(ptr::null_mut(), || {
            Ok(super::bsort::bsort_begin_raw_impl(
                McxtRef::from_raw(parent),
                budget,
                bound,
                random_access,
                parallel_safe,
                cmp,
                PgRef::from_raw(cmp_arg.cast()),
            )?
            .handle()
            .as_ptr()
            .cast())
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
    // SAFETY: the host supplies a live descriptor and key arrays for the duration of initialization.
    unsafe {
        entry::run(ptr::null_mut(), || {
            let n = usize::try_from(nkeys).map_err(|_| SiftError::invariant("negative block sort key count"))?;
            Ok(super::bsort::OwnedBlockSort::begin_tuple(
                McxtRef::from_raw(parent),
                &*desc,
                opt_slice(attnos, n),
                opt_slice(sortops, n),
                opt_slice(collations, n),
                opt_slice(nulls_first, n),
                budget,
                bound,
                random_access,
            )?
            .handle()
            .as_ptr()
            .cast())
        })
    }
}

pub unsafe extern "C" fn sift_bsort_put_raw(s: *mut CSiftBlockSort, k0: u64, data: *const u8, len: u32) {
    unsafe {
        pg_global::result(|| {
            bsort_mut(PgRef::from_raw(s.cast()))?.put_raw(k0, opt_slice(data, (len & BSORT_LEN_MASK) as usize))
        })
    }
}

pub unsafe extern "C" fn sift_bsort_put_slot(s: *mut CSiftBlockSort, slot: *mut HostSlot) {
    unsafe { pg_global::result(|| bsort_mut(PgRef::from_raw(s.cast()))?.put_slot(&*slot)) }
}

pub unsafe extern "C" fn sift_bsort_finish(s: *mut CSiftBlockSort) {
    unsafe { pg_global::result(|| bsort_mut(PgRef::from_raw(s.cast()))?.finish()) }
}

pub unsafe extern "C" fn sift_bsort_next_raw(s: *mut CSiftBlockSort, out: *mut *const u8, out_len: *mut u32) -> bool {
    unsafe {
        entry::run(ptr::null_mut(), || {
            let Some(row) = bsort_mut(PgRef::from_raw(s.cast()))?.next_raw()? else { return Ok(false) };
            *out = row.as_ptr();
            *out_len = row.len() as u32;
            Ok(true)
        })
    }
}
pub unsafe extern "C" fn sift_bsort_get_slot(s: *mut CSiftBlockSort, forward: bool, slot: *mut HostSlot) -> bool {
    unsafe { entry::run(ptr::null_mut(), || Ok(bsort_mut(PgRef::from_raw(s.cast()))?.get_slot(forward, &*slot)?)) }
}

pub unsafe extern "C" fn sift_bsort_skip(s: *mut CSiftBlockSort, n: i64) -> bool {
    unsafe { entry::run(ptr::null_mut(), || Ok(bsort_mut(PgRef::from_raw(s.cast()))?.skip(n)?)) }
}

pub unsafe extern "C" fn sift_bsort_rescan(s: *mut CSiftBlockSort) {
    unsafe { pg_global::result(|| bsort_mut(PgRef::from_raw(s.cast()))?.rescan()) }
}
