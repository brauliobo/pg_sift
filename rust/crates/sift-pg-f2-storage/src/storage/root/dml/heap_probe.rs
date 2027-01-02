use crate::f2::storage::common::pg_rs_call_out;
use crate::f2::storage::root::pg_prims::sift_f2_pg_check_interrupts_try;
use crate::guard::opt_slice;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_part::probe_write::{PendDelRecC, ProbeDeadHitC, ProbeEntryC, probe_same_tid_end, probe_stream_next_span};
use sift_host::SiftError;
#[repr(C)]
struct HpStreamStateC {
    entries: *const ProbeEntryC,
    n: c_int,
    pos: c_int,
}
use super::write_host::WrApplyCtx;
pub use sift_f2_wire::root_dml_heap_probe_wire_types::ProbeStatsAccum;
sift_pg_base::pg_backend_local! {
    static LAST_PROBE_STATS: RefCell<ProbeStatsAccum> = RefCell::new(ProbeStatsAccum::default());
}
#[cfg(feature = "testing")]
pub(crate) fn sift_f2s3_probe_stats_rs(reset: bool) -> [i64; 8] {
    LAST_PROBE_STATS.with(|c| {
        let mut s = c.borrow_mut();
        let fields = [
            s.vm_pages_read as i64,
            s.heap_pages_read as i64,
            s.batches as i64,
            s.tids_offered as i64,
            s.tids_vm_skipped as i64,
            s.tids_probed as i64,
            s.dead_found as i64,
            s.vm_cache_overflow_skips as i64,
        ];
        if reset {
            *s = ProbeStatsAccum::default();
        }
        fields
    })
}
#[derive(Debug)]
pub struct HeapVisibilityProbe<'a> {
    heap: &'a HostRel,
    pub sift_table: bool,
    pub oldest: u32,
    pub vm_heap_blocks: u32,
    pub vm_nheap_blocks: u32,
    vm_ptr: *mut c_void,
    ordered: *mut c_void,
    pub packed: Vec<u64>,
    pub max_packed: usize,
    pub entries: Vec<ProbeEntryC>,
    pub max_entries: usize,
    pub hit_max: usize,
    pub(super) apply: WrApplyCtx<'a>,
    pub ordered_pending: bool,
    pub vm_pages_start: u64,
    pub heap_pages: u64,
    pub batches: u64,
    pub tids_offered: u64,
    pub tids_vm_skipped: u64,
    pub tids_probed: u64,
    pub dead_found: u64,
    pub vm_overflow_skips: u64,
    ended: bool,
}
use crate::storage::root::dml::prims::{
    PinnedBuf, sift_f2s3_hp_begin_try, sift_f2s3_hp_build_gate_21_try, sift_f2s3_hp_end, sift_f2s3_hp_ended_try,
    sift_f2s3_hp_row_gone_try, sift_f2s3_hp_tuplesort_next_try, sift_f2s3_hp_tuplesort_put_try,
    sift_f2s3_hp_tuplesort_reset_try, sift_f2s3_hp_vm_check_try, sift_f2s3_hp_vm_contains,
};
pub unsafe extern "C" fn sift_f2s3_hp_stream_next_rs(
    entries: *const ProbeEntryC,
    n: c_int,
    pos_inout: &mut c_int,
    start_out: Option<&mut c_int>,
    count_out: Option<&mut c_int>,
) -> u32 {
    let len = usize::try_from(n).unwrap_or(0);
    let sl = unsafe { opt_slice(entries, len) };
    let pos = usize::try_from(*pos_inout).unwrap_or(len);
    if let Some((blk, start, count)) = probe_stream_next_span(sl, pos) {
        *pos_inout = (start + count) as i32;
        if let Some(s) = start_out {
            *s = start as i32;
        }
        if let Some(c) = count_out {
            *c = count as i32;
        }
        blk
    } else {
        INVALID_BLOCK_NUMBER
    }
}
pub unsafe extern "C" fn sift_f2s3_hp_same_tid_end_rs(
    entries: *const ProbeEntryC,
    start: c_int,
    limit: c_int,
) -> c_int {
    let lim = usize::try_from(limit).unwrap_or(0);
    let st = usize::try_from(start).unwrap_or(lim);
    let sl = unsafe { opt_slice(entries, lim) };
    probe_same_tid_end(sl, st, lim) as i32
}
impl<'a> HeapVisibilityProbe<'a> {
    pub(super) fn new(heap: &'a HostRel, skip_visible: bool, apply: WrApplyCtx<'a>) -> Result<Self, SiftError> {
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
        unsafe {
            sift_pg_base::host_result!(sift_f2s3_hp_begin_try(
                heap.as_ptr(),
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
                &mut vm_pages_start
            ))
        }?;
        Ok(Self {
            heap,
            sift_table,
            oldest,
            vm_heap_blocks,
            vm_nheap_blocks,
            vm_ptr: vm_ptr.cast(),
            ordered: ordered.cast(),
            packed: Vec::new(),
            max_packed,
            entries: Vec::new(),
            max_entries,
            hit_max,
            apply,
            ordered_pending: false,
            vm_pages_start,
            heap_pages: 0,
            batches: 0,
            tids_offered: 0,
            tids_vm_skipped: 0,
            tids_probed: 0,
            dead_found: 0,
            vm_overflow_skips: 0,
            ended: false,
        })
    }
    pub(super) fn dirty_vm(&self) -> Option<&crate::storage::compact::vacuum_vm::CVmDirtySet> {
        unsafe { self.vm_ptr.cast::<crate::storage::compact::vacuum_vm::CVmDirtySet>().as_ref() }
    }
    pub fn add(&mut self, tid: u64, part_slot: u16) -> Result<(), SiftError> {
        let packed = (tid << 16) | u64::from(part_slot);
        self.tids_offered += 1;
        if let Some(ds) = self.dirty_vm()
            && !sift_f2s3_hp_vm_contains(ds, (tid >> 16) as u32)
        {
            self.tids_vm_skipped += 1;
            return Ok(());
        }
        self.ordered_pending = true;
        if !self.ordered.is_null() {
            let val = (packed ^ (1u64 << 63)) as i64;
            unsafe { sift_pg_base::host_result!(sift_f2s3_hp_tuplesort_put_try(self.ordered.cast(), val)) }?;
        } else {
            if self.packed.capacity() < self.max_packed && self.packed.is_empty() {
                self.packed.reserve_exact(self.max_packed);
            }
            self.packed.push(packed);
            if self.packed.len() >= self.max_packed {
                self.flush()?;
            }
        }
        Ok(())
    }
    fn read_sorted_batch(&mut self, boundary: c_int, next_block: u32) -> Result<c_int, SiftError> {
        if self.sift_table {
            unsafe { sift_pg_base::host_result!(sift_f2s3_hp_build_gate_21_try()) }?;
            let keep = self.entries.len();
            let mut hits: Vec<ProbeDeadHitC> = Vec::new();
            let mut i = 0usize;
            while keep > i {
                unsafe { sift_pg_base::host_result!(sift_f2_pg_check_interrupts_try()) }?;
                let tid = self.entries[i].tid;
                let next = probe_same_tid_end(&self.entries, i, keep);
                self.tids_probed += 1;
                let mut rec = PendDelRecC { tid: 0, xmax: 0, cmax: 0 };
                let mut gone = false;
                unsafe {
                    sift_pg_base::host_result!(sift_f2s3_hp_row_gone_try(
                        self.heap.as_ptr(),
                        self.oldest,
                        tid,
                        &mut rec,
                        &mut gone
                    ))
                }?;
                if gone {
                    self.push_dead_hits(&mut hits, i..next, rec)?;
                }
                i = next;
            }
            self.apply.flush(&mut hits)?;
            return Ok(0);
        }
        unsafe extern "C" fn hp_push_rec_cb(arg: *mut c_void, i0: u32, i1: u32, rec: PendDelRecC) {
            unsafe { (*arg.cast::<Vec<(u32, u32, PendDelRecC)>>()).push((i0, i1, rec)) };
        }
        let mut hits: Vec<ProbeDeadHitC> = Vec::new();
        let mut st_buf = HpStreamStateC { entries: self.entries.as_ptr(), n: self.entries.len() as i32, pos: 0 };
        let mut rs_ptr = ptr::null_mut();
        let mut strategy = ptr::null_mut();
        let mut carried = 0;
        unsafe {
            sift_pg_base::host_result!(f2e_probe_open(
                self.heap.as_ptr(),
                &mut st_buf,
                boundary,
                &mut rs_ptr,
                &mut strategy,
                &mut carried
            ))
        }?;
        let mut cur_bnd = boundary;
        let out_bnd: c_int;
        struct HpStreamDrop(*mut c_void, *mut c_void);
        impl Drop for HpStreamDrop {
            fn drop(&mut self) {
                unsafe { f2e_probe_close(self.0.cast(), self.1.cast()) };
            }
        }
        let _sd = HpStreamDrop(rs_ptr.cast(), strategy.cast());
        let mut recs: Vec<(u32, u32, PendDelRecC)> = Vec::new();
        loop {
            recs.clear();
            let mut retained_out = 0;
            let mut remaining = 0;
            let mut pages = 0;
            let mut probed = 0;
            let mut found_out = false;
            unsafe {
                sift_pg_base::host_result!(f2e_probe_next(
                    self.heap.as_ptr(),
                    &mut st_buf,
                    rs_ptr.cast(),
                    strategy.cast(),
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
                    &mut found_out
                ))
            }?;
            cur_bnd = retained_out;
            carried = remaining;
            self.heap_pages += pages;
            self.tids_probed += probed;
            for &(i0, i1, rec) in &recs {
                self.push_dead_hits(&mut hits, (i0 as usize)..(i1 as usize), rec)?;
            }
            if !found_out {
                out_bnd = cur_bnd;
                break;
            }
        }
        drop(_sd);
        self.apply.flush(&mut hits)?;
        Ok(out_bnd)
    }
    fn push_dead_hits(
        &mut self,
        hits: &mut Vec<ProbeDeadHitC>,
        range: core::ops::Range<usize>,
        rec: PendDelRecC,
    ) -> Result<(), SiftError> {
        for e in &self.entries[range] {
            hits.push(ProbeDeadHitC { part_slot: e.part_slot, pad: [0; 6], rec });
            self.dead_found += 1;
            if hits.len() >= self.hit_max {
                self.apply.flush(hits)?;
            }
        }
        Ok(())
    }
    pub fn flush(&mut self) -> Result<(), SiftError> {
        if !self.ordered_pending {
            return Ok(());
        }
        self.batches += 1;
        if self.entries.capacity() < self.max_entries {
            self.entries.reserve(self.max_entries - self.entries.capacity());
        }
        self.entries.clear();
        if !self.ordered.is_null() {
            unsafe { sift_pg_base::pg::tuplesort_performsort(&mut *self.ordered.cast()) }?;
        } else {
            self.packed.sort_unstable();
        }
        let mut pos = 0usize;
        let mut boundary = PinnedBuf::invalid();
        let mut vm_buf = PinnedBuf::invalid();
        let mut last_block = INVALID_BLOCK_NUMBER;
        let mut visible = false;
        let mut res = (|| -> Result<(), SiftError> {
            loop {
                let packed = if !self.ordered.is_null() {
                    let mut has = false;
                    let mut val = 0i64;
                    unsafe {
                        sift_pg_base::host_result!(sift_f2s3_hp_tuplesort_next_try(
                            self.ordered.cast(),
                            &mut has,
                            &mut val
                        ))
                    }?;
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
                unsafe { sift_pg_base::host_result!(sift_f2_pg_check_interrupts_try()) }?;
                let tid = packed >> 16;
                let blk = (tid >> 16) as u32;
                if blk != last_block {
                    if blk >= self.vm_nheap_blocks && blk < self.vm_heap_blocks {
                        unsafe {
                            sift_pg_base::host_result!(sift_f2s3_hp_vm_check_try(
                                self.heap.as_ptr(),
                                blk,
                                vm_buf.raw_mut(),
                                &mut visible
                            ))
                        }?;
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
                    let next_bnd = self.read_sorted_batch(boundary.raw(), blk)?;
                    boundary.set(next_bnd);
                    self.entries.clear();
                }
                self.entries.push(ProbeEntryC { tid, part_slot: packed as u16, pad: [0; 6] });
            }
            if !self.entries.is_empty() {
                let next_bnd = self.read_sorted_batch(boundary.raw(), INVALID_BLOCK_NUMBER)?;
                boundary.set(next_bnd);
                self.entries.clear();
            }
            Ok(())
        })();
        drop(boundary);
        drop(vm_buf);
        if !self.ordered.is_null() {
            let reset_res =
                unsafe { sift_pg_base::host_result!(sift_f2s3_hp_tuplesort_reset_try(self.ordered.cast())) };
            if res.is_ok() {
                res = reset_res;
            }
        }
        self.packed.clear();
        self.ordered_pending = false;
        res
    }
    fn finish(&mut self) {
        if self.ended {
            return;
        }
        self.ended = true;
        let freed_extra =
            self.packed.capacity() * size_of::<u64>() + self.entries.capacity() * size_of::<ProbeEntryC>();
        self.packed = Vec::new();
        self.entries = Vec::new();
        let mut vm_pages = 0u64;
        unsafe {
            sift_f2s3_hp_end(
                self.vm_ptr.cast(),
                self.ordered.cast(),
                self.vm_pages_start,
                self.heap_pages,
                self.batches,
                freed_extra,
                &mut vm_pages,
            );
        }
        self.vm_ptr = ptr::null_mut();
        self.ordered = ptr::null_mut();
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
    pub fn end(mut self) {
        self.finish();
    }
}
impl Drop for HeapVisibilityProbe<'_> {
    fn drop(&mut self) {
        self.finish();
    }
}
pub fn sift_heap_probe_ended(heap: &HostRel, tid: u64, xmin: &mut u32, cmin: &mut u32, del: &mut PendDelRecC) -> bool {
    unsafe {
        pg_rs_call_out(heap.as_ptr(), false, |out, eb| {
            sift_f2s3_hp_ended_try(heap.as_ptr(), tid, xmin, cmin, del, out, eb)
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
}
sift_pg_base::pg_extern! {
    fn f2e_probe_close(stream: *mut sift_abi::HostReadStream, strategy: *mut sift_pg_sys::pg::BufferAccessStrategyData);
    fn f2e_probe_open(heap: *mut sift_abi::HostRel, state: *mut HpStreamStateC, boundary: i32, stream: *mut *mut sift_abi::HostReadStream, strategy: *mut *mut sift_pg_sys::pg::BufferAccessStrategyData, carried: *mut i32, err: *mut SiftErrBuf) -> SiftStatus;
}
