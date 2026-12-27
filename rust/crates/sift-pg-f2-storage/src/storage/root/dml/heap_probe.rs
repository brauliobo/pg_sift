//! Format 2 validation heap probe (replaces `src/host_pg/f2_root_pg_heap_probe.c`).

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::probe_write::{
    PendDelRecC, ProbeDeadHitC, ProbeEntryC, probe_same_tid_end, probe_stream_next_span,
};
use sift_host::SiftError;

use crate::f2::storage::common::{check_eb, err_from_buf, pg_rs_call_out};
use crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try;
use crate::guard::opt_slice;

#[repr(C)]
struct HpStreamStateC {
    entries: *const ProbeEntryC,
    n: c_int,
    pos: c_int,
}

pub type DeadBatchFn = unsafe extern "C" fn(*mut c_void, *const ProbeDeadHitC, c_int);

#[derive(Copy, Clone, Default, Debug)]
pub struct ProbeStatsAccum {
    pub vm_pages_read: u64,
    pub heap_pages_read: u64,
    pub batches: u64,
    pub tids_offered: u64,
    pub tids_vm_skipped: u64,
    pub tids_probed: u64,
    pub dead_found: u64,
    pub vm_cache_overflow_skips: u64,
}

thread_local! {
    static LAST_PROBE_STATS: RefCell<ProbeStatsAccum> = RefCell::new(ProbeStatsAccum::default());
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CProbeStatsOut {
    pub vm_pages_read: i64,
    pub heap_pages_read: i64,
    pub batches: i64,
    pub tids_offered: i64,
    pub tids_vm_skipped: i64,
    pub tids_probed: i64,
    pub dead_found: i64,
    pub vm_cache_overflow_skips: i64,
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_f2s3_probe_stats_rs(reset: bool, out: *mut CProbeStatsOut) {
    LAST_PROBE_STATS.with(|c| {
        let mut s = c.borrow_mut();
        unsafe {
            *out = CProbeStatsOut {
                vm_pages_read: s.vm_pages_read as i64,
                heap_pages_read: s.heap_pages_read as i64,
                batches: s.batches as i64,
                tids_offered: s.tids_offered as i64,
                tids_vm_skipped: s.tids_vm_skipped as i64,
                tids_probed: s.tids_probed as i64,
                dead_found: s.dead_found as i64,
                vm_cache_overflow_skips: s.vm_cache_overflow_skips as i64,
            };
        }
        if reset {
            *s = ProbeStatsAccum::default();
        }
    });
}

#[derive(Debug)]
pub struct HeapVisibilityProbe {
    pub heap: *mut HostRel,
    pub sift_table: bool,
    pub oldest: u32,
    pub vm_heap_blocks: u32,
    pub vm_nheap_blocks: u32,
    pub vm_ptr: *mut c_void,
    pub ordered: *mut c_void,
    pub packed: Vec<u64>,
    pub max_packed: usize,
    pub entries: Vec<ProbeEntryC>,
    pub max_entries: usize,
    pub hit_max: usize,
    pub apply: DeadBatchFn,
    pub apply_arg: *mut c_void,
    pub ordered_pending: bool,
    pub vm_pages_start: u64,
    pub heap_pages: u64,
    pub batches: u64,
    pub tids_offered: u64,
    pub tids_vm_skipped: u64,
    pub tids_probed: u64,
    pub dead_found: u64,
    pub vm_overflow_skips: u64,
}

use crate::storage::root::dml::prims::sift_f2s3_hp_apply_batch_try;
use crate::storage::root::dml::prims::sift_f2s3_hp_begin_try;
use crate::storage::root::dml::prims::sift_f2s3_hp_build_gate_21_try;
use crate::storage::root::dml::prims::sift_f2s3_hp_end;
use crate::storage::root::dml::prims::sift_f2s3_hp_ended_try;
use crate::storage::root::dml::prims::sift_f2s3_hp_release_buf;
use crate::storage::root::dml::prims::sift_f2s3_hp_row_gone_try;
use crate::storage::root::dml::prims::sift_f2s3_hp_tuplesort_next_try;
use crate::storage::root::dml::prims::sift_f2s3_hp_tuplesort_put_try;
use crate::storage::root::dml::prims::sift_f2s3_hp_tuplesort_reset_try;
use crate::storage::root::dml::prims::sift_f2s3_hp_tuplesort_sort_try;
use crate::storage::root::dml::prims::sift_f2s3_hp_vm_check_try;
use crate::storage::root::dml::prims::sift_f2s3_hp_vm_contains;

/// Rust-side stream span callback invoked by C `read_stream_next_buffer` during `sift_f2s3_hp_read_sorted_try`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_hp_stream_next_rs(
    entries: *const ProbeEntryC,
    n: c_int,
    pos_inout: *mut c_int,
    start_out: *mut c_int,
    count_out: *mut c_int,
) -> u32 {
    let len = usize::try_from(n).unwrap_or(0);
    let sl = unsafe { opt_slice(entries, len) };
    let pos = usize::try_from(unsafe { *pos_inout }).unwrap_or(len);
    if let Some((blk, start, count)) = probe_stream_next_span(sl, pos) {
        unsafe {
            *pos_inout = (start + count) as c_int;
            sift_pg_base::guard::write_opt(start_out, start as c_int);
            sift_pg_base::guard::write_opt(count_out, count as c_int);
        }
        blk
    } else {
        INVALID_BLOCK_NUMBER
    }
}

/// Rust-side same-TID grouping helper invoked by C `sift_f2s3_hp_read_sorted_try`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_hp_same_tid_end_rs(
    entries: *const ProbeEntryC,
    start: c_int,
    limit: c_int,
) -> c_int {
    let lim = usize::try_from(limit).unwrap_or(0);
    let st = usize::try_from(start).unwrap_or(lim);
    let sl = unsafe { opt_slice(entries, lim) };
    probe_same_tid_end(sl, st, lim) as c_int
}

unsafe fn flush_hits(
    hits: &mut Vec<ProbeDeadHitC>,
    apply: DeadBatchFn,
    arg: *mut c_void,
    eb: &mut SiftErrBuf,
) -> Result<(), SiftError> {
    if hits.is_empty() {
        return Ok(());
    }
    let st =
        unsafe { sift_f2s3_hp_apply_batch_try(apply, arg, hits.as_ptr(), hits.len() as c_int, eb) };
    check_eb(st, eb)?;
    hits.clear();
    Ok(())
}

impl HeapVisibilityProbe {
    pub(crate) fn vm_ptr_const(&self) -> *const c_void {
        self.vm_ptr
    }

    pub unsafe fn new(
        heap: *mut HostRel,
        skip_visible: bool,
        apply: DeadBatchFn,
        apply_arg: *mut c_void,
    ) -> Result<Self, SiftError> {
        let mut sift_table = false;
        let mut oldest = 0u32;
        let mut vm_ptr = ptr::null_mut();
        let mut vm_heap_blocks = 0u32;
        let mut vm_nheap_blocks = 0u32;
        let mut ordered = ptr::null_mut();
        let mut max_entries = 1usize;
        let mut max_packed = 0usize;
        let mut hit_max = 64usize;
        let mut vm_pages_start = 0u64;
        let mut eb = SiftErrBuf::zeroed();
        let st = unsafe {
            sift_f2s3_hp_begin_try(
                heap,
                skip_visible,
                &mut sift_table,
                &mut oldest,
                &mut vm_ptr,
                &mut vm_heap_blocks,
                &mut vm_nheap_blocks,
                &mut ordered,
                &mut max_entries,
                &mut max_packed,
                &mut hit_max,
                &mut vm_pages_start,
                &mut eb,
            )
        };
        check_eb(st, &eb)?;
        Ok(Self {
            heap,
            sift_table,
            oldest,
            vm_heap_blocks,
            vm_nheap_blocks,
            vm_ptr,
            ordered,
            packed: Vec::new(),
            max_packed,
            entries: Vec::new(),
            max_entries,
            hit_max,
            apply,
            apply_arg,
            ordered_pending: false,
            vm_pages_start,
            heap_pages: 0,
            batches: 0,
            tids_offered: 0,
            tids_vm_skipped: 0,
            tids_probed: 0,
            dead_found: 0,
            vm_overflow_skips: 0,
        })
    }

    pub unsafe fn add(&mut self, tid: u64, part_slot: u16) -> Result<(), SiftError> {
        let packed = (tid << 16) | u64::from(part_slot);
        self.tids_offered += 1;
        if !unsafe { sift_f2s3_hp_vm_contains(self.vm_ptr, (tid >> 16) as u32) } {
            self.tids_vm_skipped += 1;
            return Ok(());
        }
        self.ordered_pending = true;
        if !self.ordered.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            let val = (packed ^ (1u64 << 63)) as i64;
            let st = unsafe { sift_f2s3_hp_tuplesort_put_try(self.ordered, val, &mut eb) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        } else {
            if self.packed.capacity() < self.max_packed && self.packed.is_empty() {
                self.packed.reserve_exact(self.max_packed);
            }
            self.packed.push(packed);
            if self.packed.len() >= self.max_packed {
                unsafe { self.flush()? };
            }
        }
        Ok(())
    }

    unsafe fn read_sorted_batch(
        &mut self,
        boundary: c_int,
        next_block: u32,
    ) -> Result<c_int, SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        if self.sift_table {
            let st = unsafe { sift_f2s3_hp_build_gate_21_try(&mut eb) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            let keep = self.entries.len();
            let mut hits: Vec<ProbeDeadHitC> = Vec::new();
            let mut i = 0usize;
            while i < keep {
                let st = unsafe { sift_f2_pg_check_interrupts_try(&mut eb) };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                let tid = self.entries[i].tid;
                let next = probe_same_tid_end(&self.entries, i, keep);
                self.tids_probed += 1;
                let mut rec = PendDelRecC {
                    tid: 0,
                    xmax: 0,
                    cmax: 0,
                };
                let mut gone = false;
                let st = unsafe {
                    sift_f2s3_hp_row_gone_try(
                        self.heap,
                        self.oldest,
                        tid,
                        &mut rec,
                        &mut gone,
                        &mut eb,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                if gone {
                    self.push_dead_hits(&mut hits, i..next, rec, &mut eb)?;
                }
                i = next;
            }
            unsafe { flush_hits(&mut hits, self.apply, self.apply_arg, &mut eb)? };
            return Ok(0);
        }
        unsafe extern "C" fn hp_push_rec_cb(arg: *mut c_void, i0: u32, i1: u32, rec: PendDelRecC) {
            unsafe { (*arg.cast::<Vec<(u32, u32, PendDelRecC)>>()).push((i0, i1, rec)) };
        }

        let mut hits: Vec<ProbeDeadHitC> = Vec::new();
        let mut st_buf = HpStreamStateC {
            entries: self.entries.as_ptr(),
            n: self.entries.len() as c_int,
            pos: 0,
        };
        let mut rs_ptr = ptr::null_mut();
        let mut strategy = ptr::null_mut();
        let mut carried = 0;
        let st = unsafe {
            f2e_probe_open(
                self.heap,
                &mut st_buf,
                boundary,
                &mut rs_ptr,
                &mut strategy,
                &mut carried,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }

        let mut cur_bnd = boundary;
        let out_bnd: c_int;
        struct HpStreamDrop(*mut c_void, *mut c_void);
        impl Drop for HpStreamDrop {
            fn drop(&mut self) {
                unsafe { f2e_probe_close(self.0, self.1) };
            }
        }
        let _sd = HpStreamDrop(rs_ptr, strategy);
        let mut recs: Vec<(u32, u32, PendDelRecC)> = Vec::new();
        loop {
            recs.clear();
            let mut retained_out = 0;
            let mut remaining = 0;
            let mut pages = 0;
            let mut probed = 0;
            let mut found_out = false;
            let st = unsafe {
                f2e_probe_next(
                    self.heap,
                    &mut st_buf,
                    rs_ptr,
                    strategy,
                    (&raw mut recs).cast(),
                    hp_push_rec_cb,
                    cur_bnd,
                    carried,
                    self.oldest,
                    next_block,
                    &mut retained_out,
                    &mut remaining,
                    &mut pages,
                    &mut probed,
                    &mut found_out,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            cur_bnd = retained_out;
            carried = remaining;
            self.heap_pages += pages;
            self.tids_probed += probed;
            for &(i0, i1, rec) in &recs {
                self.push_dead_hits(&mut hits, (i0 as usize)..(i1 as usize), rec, &mut eb)?;
            }
            if !found_out {
                out_bnd = cur_bnd;
                break;
            }
        }
        drop(_sd);
        unsafe { flush_hits(&mut hits, self.apply, self.apply_arg, &mut eb)? };
        Ok(out_bnd)
    }

    fn push_dead_hits(
        &mut self,
        hits: &mut Vec<ProbeDeadHitC>,
        range: core::ops::Range<usize>,
        rec: PendDelRecC,
        eb: &mut SiftErrBuf,
    ) -> Result<(), SiftError> {
        for e in &self.entries[range] {
            hits.push(ProbeDeadHitC {
                part_slot: e.part_slot,
                pad: [0; 6],
                rec,
            });
            self.dead_found += 1;
            if hits.len() >= self.hit_max {
                unsafe { flush_hits(hits, self.apply, self.apply_arg, eb)? };
            }
        }
        Ok(())
    }

    pub unsafe fn flush(&mut self) -> Result<(), SiftError> {
        if !self.ordered_pending {
            return Ok(());
        }
        self.batches += 1;
        if self.entries.capacity() < self.max_entries {
            self.entries
                .reserve(self.max_entries - self.entries.capacity());
        }
        self.entries.clear();
        let mut eb = SiftErrBuf::zeroed();
        if !self.ordered.is_null() {
            let st = unsafe { sift_f2s3_hp_tuplesort_sort_try(self.ordered, &mut eb) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        } else {
            self.packed.sort_unstable();
        }
        let mut pos = 0usize;
        let mut boundary: c_int = 0;
        let mut vm_buf: c_int = 0;
        let mut last_block = INVALID_BLOCK_NUMBER;
        let mut visible = false;
        let res = (|| -> Result<(), SiftError> {
            loop {
                let packed = if !self.ordered.is_null() {
                    let mut has = false;
                    let mut val = 0i64;
                    let st = unsafe {
                        sift_f2s3_hp_tuplesort_next_try(self.ordered, &mut has, &mut val, &mut eb)
                    };
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &eb));
                    }
                    if !has {
                        break;
                    }
                    (val as u64) ^ (1u64 << 63)
                } else {
                    if pos >= self.packed.len() {
                        break;
                    }
                    let v = self.packed[pos];
                    pos += 1;
                    v
                };
                let st = unsafe { sift_f2_pg_check_interrupts_try(&mut eb) };
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                let tid = packed >> 16;
                let blk = (tid >> 16) as u32;
                if blk != last_block {
                    if blk >= self.vm_nheap_blocks && blk < self.vm_heap_blocks {
                        let st = unsafe {
                            sift_f2s3_hp_vm_check_try(
                                self.heap,
                                blk,
                                &mut vm_buf,
                                &mut visible,
                                &mut eb,
                            )
                        };
                        if st != SiftStatus::Ok {
                            return Err(err_from_buf(st, &eb));
                        }
                    } else {
                        visible = false;
                    }
                    last_block = blk;
                }
                if visible {
                    self.vm_overflow_skips += 1;
                    self.tids_vm_skipped += 1;
                    continue;
                }
                if self.entries.len() == self.max_entries {
                    boundary = unsafe { self.read_sorted_batch(boundary, blk)? };
                    self.entries.clear();
                }
                self.entries.push(ProbeEntryC {
                    tid,
                    part_slot: packed as u16,
                    pad: [0; 6],
                });
            }
            if !self.entries.is_empty() {
                boundary = unsafe { self.read_sorted_batch(boundary, INVALID_BLOCK_NUMBER)? };
                self.entries.clear();
            }
            Ok(())
        })();
        if boundary != 0 {
            unsafe { sift_f2s3_hp_release_buf(boundary) };
        }
        if vm_buf != 0 {
            unsafe { sift_f2s3_hp_release_buf(vm_buf) };
        }
        if !self.ordered.is_null() {
            let _ = unsafe { sift_f2s3_hp_tuplesort_reset_try(self.ordered, &mut eb) };
        }
        self.packed.clear();
        self.ordered_pending = false;
        res
    }

    pub unsafe fn end(mut self) {
        let freed_extra = self.packed.capacity() * size_of::<u64>()
            + self.entries.capacity() * size_of::<ProbeEntryC>();
        self.packed = Vec::new();
        self.entries = Vec::new();
        let mut vm_pages = 0u64;
        unsafe {
            sift_f2s3_hp_end(
                self.vm_ptr,
                self.ordered,
                self.vm_pages_start,
                self.heap_pages,
                self.batches,
                freed_extra,
                &mut vm_pages,
            );
        }
        LAST_PROBE_STATS.with(|c| {
            let mut s = c.borrow_mut();
            s.vm_pages_read += vm_pages;
            s.heap_pages_read += self.heap_pages;
            s.batches += self.batches;
            s.tids_offered += self.tids_offered;
            s.tids_vm_skipped += self.tids_vm_skipped;
            s.tids_probed += self.tids_probed;
            s.dead_found += self.dead_found;
            s.vm_cache_overflow_skips += self.vm_overflow_skips;
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_heap_probe_ended(
    heap: *mut HostRel,
    tid: u64,
    xmin: *mut u32,
    cmin: *mut u32,
    del: *mut PendDelRecC,
) -> bool {
    unsafe {
        pg_rs_call_out(heap, false, |out, eb| {
            sift_f2s3_hp_ended_try(heap, tid, xmin, cmin, del, out, eb)
        })
    }
}

unsafe extern "C" {
    fn f2e_probe_next(
        heap: *mut sift_abi::HostRel,
        state: *mut HpStreamStateC,
        stream: *mut c_void,
        strategy: *mut c_void,
        arg: *mut c_void,
        record: unsafe extern "C" fn(*mut c_void, u32, u32, PendDelRecC),
        boundary: i32,
        carried: i32,
        oldest: u32,
        next: u32,
        retained: *mut i32,
        remaining: *mut i32,
        pages: *mut u64,
        probed: *mut u64,
        found: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_probe_close(stream: *mut c_void, strategy: *mut c_void);
    fn f2e_probe_open(
        heap: *mut sift_abi::HostRel,
        state: *mut HpStreamStateC,
        boundary: i32,
        stream: *mut *mut c_void,
        strategy: *mut *mut c_void,
        carried: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
