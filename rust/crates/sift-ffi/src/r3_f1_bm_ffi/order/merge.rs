//! Format 1 key-cut streaming merge (`src/col/f1/order/order.c` part 2: `sift_colk_merge`).

use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::batch::{sift_cbatch_create, sift_cbatch_release, sift_cbatch_reset};
use crate::flip2_f1::batch_unit::sift_cbatch_reserve;
use crate::r3_f1_bm_ffi::abi::{
    SiftMemTrackerC, sift_r3_mcxt_delete, sift_r3_mcxt_reset, sift_r3_mcxt_switch,
    sift_r3_mem_assert_within,
};
use crate::r3_f1_bm_ffi::order::sort::{
    colsort_begin_impl, colsort_done_impl, colsort_end_impl, colsort_next_impl, colsort_put_impl,
};
use crate::r3_f1_bm_ffi::order::{
    BoundKeyC, OrderCtxC, RowRefC, SIFT_SLICE_SLACK_PCT, SiftColWindowC, cut_rows, ref_cmp,
    sort_refs,
};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::dict::cseg_dict_release_impl;
use crate::r3_f1_bm_ffi::seg::maint::decode_unit_impl;
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_cseg_live_rows;
use crate::r3_f1_bm_ffi::seg_write::ColSegWriter as SiftColSegWriterC;

const SORT_CHUNK_ROWS: u32 = 4096;

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_test_cut_sort_cut: i64;
    #[cfg(feature = "testing")]
    static mut sift_test_col_merge_eager: bool;

    fn sift_r3_ord_batch_add_from(
        dst: *mut SiftColBatchC,
        src: *const SiftColBatchC,
        r: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_ord_first_unit(
        ctx: *const OrderCtxC,
        seg: *mut SiftColSegmentC,
        lo: *const BoundKeyC,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_ord_unit_head(
        ctx: *const OrderCtxC,
        seg: *mut SiftColSegmentC,
        u: u32,
        bk: *mut BoundKeyC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_ord_slice_bounds(
        ctx: *const OrderCtxC,
        seg: *const *mut SiftColSegmentC,
        nseg: c_int,
        n_out: *mut u64,
        out: *mut *mut BoundKeyC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

struct MergeIn {
    seg: *mut SiftColSegmentC,
    seg_gen: u64,
    keyed: bool,
    next_unit: u32,
    chunk: Option<usize>,
    ord: Vec<RowRefC>,
    pos: usize,
    done: bool,
    bounded: bool,
    sorted: bool,
    head: BoundKeyC,
}

struct MergeChunk {
    b: *mut SiftColBatchC,
    pins: u32,
    held: bool,
    on_free: bool,
}

struct MergeSrc {
    chunks: Vec<MergeChunk>,
    free_list: Vec<usize>,
    inputs_vec: Vec<MergeIn>,
    ctx: OrderCtxC,
    freeze: *const c_void,
    freeze_arg: *mut c_void,
    scratch: *mut HostMemCtx,
    sorter: *mut c_void,
    presorted: bool,
    cx: *mut HostMemCtx,
    heap: Vec<usize>,
    wait: Vec<usize>,
    started: bool,
    lo: Option<BoundKeyC>,
    hi: Option<BoundKeyC>,
    tracker: *mut SiftMemTrackerC,
}

impl MergeSrc {
    fn chunk_free(&mut self, i: usize) {
        let ch = &mut self.chunks[i];
        if ch.pins != 0 || ch.held || ch.on_free {
            return;
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cbatch_release`.
        unsafe { sift_cbatch_release(ch.b) };
        ch.on_free = true;
        self.free_list.push(i);
    }

    fn chunk_get(&mut self) -> usize {
        if let Some(i) = self.free_list.pop() {
            self.chunks[i].on_free = false;
            return i;
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cbatch_create`.
        let b = unsafe { sift_cbatch_create(self.cx, self.ctx.schema) };
        let idx = self.chunks.len();
        self.chunks.push(MergeChunk {
            b,
            pins: 0,
            held: false,
            on_free: false,
        });
        idx
    }

    unsafe fn load_chunk(&mut self, idx: usize) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        loop {
            let prev = self.inputs_vec[idx].chunk;
            let cur = self.chunk_get();
            let b = self.chunks[cur].b;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cbatch_reset`.
            unsafe { sift_cbatch_reset(b, 0) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_switch`.
            let old = unsafe { sift_r3_mcxt_switch(self.scratch) };
            let res = (|| -> Result<(), SiftError> {
                let inp = &mut self.inputs_vec[idx];
                if inp.sorted {
                    // SAFETY: `b` is valid and non-null per caller contract.
                    unsafe {
                        (*b).keyed = true;
                        (*b).unsorted = true;
                    }
                    // SAFETY: `b` is valid and non-null per caller contract.
                    while unsafe { (*b).nrows } < SORT_CHUNK_ROWS
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `colsort_next_impl`.
                        && unsafe { colsort_next_impl(self.sorter, b)? }
                    {}
                    // SAFETY: `b` is valid and non-null per caller contract.
                    if unsafe { (*b).nrows } == 0 {
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `colsort_end_impl`.
                        unsafe { colsort_end_impl(self.sorter)? };
                        self.sorter = ptr::null_mut();
                    }
                } else if inp.keyed {
                    if let Some(ref lo) = self.lo
                        && inp.bounded
                        && prev.is_none()
                    {
                        let mut fu = 0u32;
                        crate::guard::host_try(|eb| {
                            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_first_unit`.
                            unsafe { sift_r3_ord_first_unit(&self.ctx, inp.seg, lo, &mut fu, eb) }
                        })?;
                        inp.next_unit = fu;
                    }
                    // SAFETY: `inp.seg` is valid and non-null per caller contract.
                    let nsb = unsafe { (*inp.seg).nsb };
                    // SAFETY: `b` is valid and non-null per caller contract.
                    while unsafe { (*b).nrows } == 0 && inp.next_unit < nsb {
                        let u = inp.next_unit;
                        inp.next_unit += 1;
                        // SAFETY: `inp.seg` is valid and non-null per caller contract.
                        let nr = unsafe { (*(*inp.seg).sbdir.add(u as usize)).nrows };
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cbatch_reserve`.
                        unsafe { sift_cbatch_reserve(b, nr) };
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `decode_unit_impl`, `null`.
                        unsafe {
                            decode_unit_impl(
                                inp.seg,
                                u,
                                b,
                                ptr::null(),
                                ptr::null(),
                                0,
                                self.freeze,
                                self.freeze_arg,
                            )?
                        };
                    }
                } else {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cbatch_create`.
                    let one = unsafe { sift_cbatch_create(self.cx, self.ctx.schema) };
                    // SAFETY: `b` is valid and non-null per caller contract.
                    unsafe {
                        (*b).keyed = true;
                        (*b).unsorted = true;
                    }
                    let mut live_rows = 0u64;
                    crate::guard::host_try(|eb| {
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_live_rows`.
                        unsafe { sift_rs_cseg_live_rows(inp.seg, &mut live_rows, eb) }
                    })?;
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cbatch_reserve`.
                    unsafe { sift_cbatch_reserve(b, live_rows as u32) };
                    // SAFETY: `inp.seg` is valid and non-null per caller contract.
                    let nsb = unsafe { (*inp.seg).nsb };
                    while inp.next_unit < nsb {
                        let u = inp.next_unit;
                        inp.next_unit += 1;
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `decode_unit_impl`, `null`.
                        unsafe {
                            decode_unit_impl(
                                inp.seg,
                                u,
                                one,
                                ptr::null(),
                                ptr::null(),
                                0,
                                self.freeze,
                                self.freeze_arg,
                            )?
                        };
                        // SAFETY: `one` is valid and non-null per caller contract.
                        let nr = unsafe { (*one).nrows };
                        for r in 0..nr {
                            crate::guard::host_try(|eb| {
                                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_batch_add_from`.
                                unsafe { sift_r3_ord_batch_add_from(b, one, r, eb) }
                            })?;
                        }
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_reset`.
                        crate::guard::host_try(|eb| unsafe {
                            sift_r3_mcxt_reset(self.scratch, eb)
                        })?;
                    }
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_free`.
                    unsafe { crate::am_table_ffi::host_helpers::host_free(one.cast()) };
                }
                Ok(())
            })();
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_switch`.
            unsafe { sift_r3_mcxt_switch(old) };
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_reset`.
            let _ = unsafe { sift_r3_mcxt_reset(self.scratch, &mut eb) };
            res?;

            // SAFETY: `b` is valid and non-null per caller contract.
            let nr = unsafe { (*b).nrows } as usize;
            self.inputs_vec[idx].chunk = Some(cur);
            self.inputs_vec[idx].pos = 0;
            if !self.tracker.is_null() {
                crate::guard::host_try(|eb| {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mem_assert_within`.
                    unsafe { sift_r3_mem_assert_within(self.tracker, eb) }
                })?;
            }
            if nr == 0 {
                self.inputs_vec[idx].done = true;
                self.inputs_vec[idx].ord.clear();
            } else {
                let ord = &mut self.inputs_vec[idx].ord;
                ord.clear();
                ord.reserve(nr);
                for r in 0..(nr as u32) {
                    ord.push(RowRefC {
                        b,
                        r,
                        chunk: cur as u32,
                    });
                }
                let is_sorted = self.inputs_vec[idx].sorted;
                if !is_sorted {
                    let ctx = self.ctx;
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sort_refs`.
                    unsafe { sort_refs(&mut self.inputs_vec[idx].ord, &ctx) };
                }
                if self.inputs_vec[idx].keyed
                    && let Some(pidx) = prev
                    // SAFETY: `self.chunks` is valid and within bounds per caller contract.
                    && unsafe { (*self.chunks[pidx].b).nrows } > 0
                {
                    let pb = self.chunks[pidx].b;
                    let last = RowRefC {
                        b: pb,
                        // SAFETY: `pb` is valid and non-null per caller contract.
                        r: unsafe { (*pb).nrows } - 1,
                        chunk: 0,
                    };
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `ref_cmp`.
                    if unsafe { ref_cmp(&last, &self.inputs_vec[idx].ord[0], &self.ctx) }
                        == Ordering::Greater
                    {
                        return Err(SiftError::CorruptData {
                            msg: format!(
                                "segment {} of a key_cut index is not in the order of the key",
                                self.inputs_vec[idx].seg_gen
                            ),
                            detail: "REINDEX the index.".to_owned(),
                        });
                    }
                }
            }
            self.chunks[cur].held = !self.inputs_vec[idx].done;
            self.chunk_free(cur);
            if let Some(pidx) = prev {
                self.chunks[pidx].held = false;
                self.chunk_free(pidx);
            }
            if let Some(ref lo) = self.lo
                && self.inputs_vec[idx].bounded
                && !self.inputs_vec[idx].done
            {
                let inp = &mut self.inputs_vec[idx];
                while inp.pos < inp.ord.len()
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_bound_cmp`.
                    && unsafe {
                        sift_r3_ord_bound_cmp(&self.ctx, inp.ord[inp.pos].b, inp.ord[inp.pos].r, lo)
                    } < 0
                {
                    inp.pos += 1;
                }
                if inp.pos == inp.ord.len() {
                    continue;
                }
            }
            return Ok(());
        }
    }

    unsafe fn in_window(&self, b: *const SiftColBatchC, r: u32) -> bool {
        let lo_ok = match self.lo {
            None => true,
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_bound_cmp`.
            Some(ref lo) => (unsafe { sift_r3_ord_bound_cmp(&self.ctx, b, r, lo) }) >= 0,
        };
        let hi_ok = match self.hi {
            None => true,
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_bound_cmp`.
            Some(ref hi) => (unsafe { sift_r3_ord_bound_cmp(&self.ctx, b, r, hi) }) < 0,
        };
        lo_ok && hi_ok
    }

    unsafe fn sort_fill(&mut self) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        for idx in 0..self.inputs_vec.len() {
            if self.inputs_vec[idx].keyed || self.inputs_vec[idx].sorted {
                continue;
            }
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_cbatch_create`.
            let one = unsafe { sift_cbatch_create(self.cx, self.ctx.schema) };
            // SAFETY: `self.inputs_vec` is valid and within bounds per caller contract.
            let nsb = unsafe { (*self.inputs_vec[idx].seg).nsb };
            while self.inputs_vec[idx].next_unit < nsb {
                let u = self.inputs_vec[idx].next_unit;
                self.inputs_vec[idx].next_unit += 1;
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_switch`.
                let old = unsafe { sift_r3_mcxt_switch(self.scratch) };
                let res = (|| -> Result<(), SiftError> {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `decode_unit_impl`, `null`.
                    unsafe {
                        decode_unit_impl(
                            self.inputs_vec[idx].seg,
                            u,
                            one,
                            ptr::null(),
                            ptr::null(),
                            0,
                            self.freeze,
                            self.freeze_arg,
                        )?
                    };
                    // SAFETY: `one` is valid and non-null per caller contract.
                    let nr = unsafe { (*one).nrows };
                    let bounded = self.inputs_vec[idx].bounded;
                    for r in 0..nr {
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `in_window`.
                        if !bounded || unsafe { self.in_window(one, r) } {
                            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `colsort_put_impl`.
                            unsafe { colsort_put_impl(self.sorter, one, r)? };
                        } else {
                            #[cfg(feature = "testing")]
                            // SAFETY: Caller guarantees raw pointer validity and FFI invariants.
                            unsafe {
                                sift_test_cut_sort_cut += 1;
                            }
                        }
                    }
                    Ok(())
                })();
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_switch`.
                unsafe { sift_r3_mcxt_switch(old) };
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_reset`.
                let _ = unsafe { sift_r3_mcxt_reset(self.scratch, &mut eb) };
                res?;
            }
            self.inputs_vec[idx].done = true;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `host_free`.
            unsafe { crate::am_table_ffi::host_helpers::host_free(one.cast()) };
        }
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `colsort_done_impl`.
        unsafe { colsort_done_impl(self.sorter) }
    }

    fn sift_up_with(buf: &mut [usize], mut i: usize, before: impl Fn(usize, usize) -> bool) {
        let x = buf[i];
        while i > 0 {
            let p = (i - 1) / 2;
            if !before(x, buf[p]) {
                break;
            }
            buf[i] = buf[p];
            i = p;
        }
        buf[i] = x;
    }

    fn sift_down_with(buf: &mut [usize], mut i: usize, before: impl Fn(usize, usize) -> bool) {
        let x = buf[i];
        let n = buf.len();
        loop {
            let mut c = 2 * i + 1;
            if c >= n {
                break;
            }
            if c + 1 < n && before(buf[c + 1], buf[c]) {
                c += 1;
            }
            if !before(buf[c], x) {
                break;
            }
            buf[i] = buf[c];
            i = c;
        }
        buf[i] = x;
    }

    fn heap_sift_up(&mut self, i: usize) {
        let inputs = &self.inputs_vec;
        let ctx = &self.ctx;
        Self::sift_up_with(&mut self.heap, i, |a, b| {
            Self::in_before_of(inputs, ctx, a, b)
        });
    }

    fn heap_sift_down(&mut self, i: usize) {
        let inputs = &self.inputs_vec;
        let ctx = &self.ctx;
        Self::sift_down_with(&mut self.heap, i, |a, b| {
            Self::in_before_of(inputs, ctx, a, b)
        });
    }

    fn in_before_of(inputs: &[MergeIn], ctx: &OrderCtxC, a: usize, b: usize) -> bool {
        let (ia, ib) = (&inputs[a], &inputs[b]);
        // SAFETY: `ia.pos` and `ib.pos` are in bounds.
        match unsafe { ref_cmp(&ia.ord[ia.pos], &ib.ord[ib.pos], ctx) } {
            Ordering::Less => true,
            Ordering::Equal => a < b,
            Ordering::Greater => false,
        }
    }

    fn wait_before_of(inputs: &[MergeIn], a: usize, b: usize) -> bool {
        // SAFETY: `inputs[a].head` and `inputs[b].head` are valid.
        let ord = unsafe { sift_r3_ord_bound_order(&inputs[a].head, &inputs[b].head) };
        if ord != 0 { ord < 0 } else { a < b }
    }

    fn wait_sift_up(&mut self, i: usize) {
        let inputs = &self.inputs_vec;
        Self::sift_up_with(&mut self.wait, i, |a, b| Self::wait_before_of(inputs, a, b));
    }

    fn wait_sift_down(&mut self, i: usize) {
        let inputs = &self.inputs_vec;
        Self::sift_down_with(&mut self.wait, i, |a, b| Self::wait_before_of(inputs, a, b));
    }

    unsafe fn wait_add(&mut self, idx: usize) -> Result<(), SiftError> {
        if let Some(ref lo) = self.lo
            && self.inputs_vec[idx].bounded
        {
            let mut fu = 0u32;
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_first_unit`.
                unsafe {
                    sift_r3_ord_first_unit(&self.ctx, self.inputs_vec[idx].seg, lo, &mut fu, eb)
                }
            })?;
            self.inputs_vec[idx].next_unit = fu;
        }
        // SAFETY: `self.inputs_vec` is valid and within bounds per caller contract.
        if self.inputs_vec[idx].next_unit >= unsafe { (*self.inputs_vec[idx].seg).nsb } {
            self.inputs_vec[idx].done = true;
            return Ok(());
        }
        let mut head = BoundKeyC::default();
        crate::guard::host_try(|eb| {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_unit_head`.
            unsafe {
                sift_r3_ord_unit_head(
                    &self.ctx,
                    self.inputs_vec[idx].seg,
                    self.inputs_vec[idx].next_unit,
                    &mut head,
                    eb,
                )
            }
        })?;
        self.inputs_vec[idx].head = head;
        if let Some(ref hi) = self.hi
            && self.inputs_vec[idx].bounded
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_bound_order`.
            && unsafe { sift_r3_ord_bound_order(&head, hi) } >= 0
        {
            self.inputs_vec[idx].done = true;
            return Ok(());
        }
        let pos = self.wait.len();
        self.wait.push(idx);
        self.wait_sift_up(pos);
        Ok(())
    }

    unsafe fn wake_inputs(&mut self) -> Result<(), SiftError> {
        while !self.wait.is_empty() {
            let idx = self.wait[0];
            if !self.heap.is_empty() {
                let top = &self.inputs_vec[self.heap[0]];
                let next = &top.ord[top.pos];
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_bound_cmp`.
                if unsafe {
                    sift_r3_ord_bound_cmp(&self.ctx, next.b, next.r, &self.inputs_vec[idx].head)
                } < 0
                {
                    return Ok(());
                }
            }
            if let Some(last) = self.wait.pop()
                && !self.wait.is_empty()
            {
                self.wait[0] = last;
                self.wait_sift_down(0);
            }
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `load_chunk`.
            unsafe { self.load_chunk(idx)? };
            if !self.inputs_vec[idx].done {
                let pos = self.heap.len();
                self.heap.push(idx);
                self.heap_sift_up(pos);
            }
        }
        Ok(())
    }

    fn merge_lazy(&self, idx: usize) -> bool {
        #[cfg(feature = "testing")]
        // SAFETY: `sift_test_col_merge_eager` is a single-threaded PostgreSQL backend global.
        if unsafe { sift_test_col_merge_eager } {
            return false;
        }
        let inp = &self.inputs_vec[idx];
        inp.keyed && !inp.sorted && self.ctx.nleaf > 0
    }

    unsafe fn next_row(&mut self) -> Result<Option<RowRefC>, SiftError> {
        if !self.started {
            self.started = true;
            if !self.sorter.is_null() && !self.presorted {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sort_fill`.
                unsafe { self.sort_fill()? };
            }
            for idx in 0..self.inputs_vec.len() {
                if self.inputs_vec[idx].done {
                    continue;
                }
                if self.merge_lazy(idx) {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `wait_add`.
                    unsafe { self.wait_add(idx)? };
                    continue;
                }
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `load_chunk`.
                unsafe { self.load_chunk(idx)? };
                if !self.inputs_vec[idx].done {
                    self.heap.push(idx);
                }
            }
            if self.heap.len() > 1 {
                for i in (0..self.heap.len() / 2).rev() {
                    self.heap_sift_down(i);
                }
            }
        }
        let best_idx = loop {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `wake_inputs`.
            unsafe { self.wake_inputs()? };
            if self.heap.is_empty() {
                return Ok(None);
            }
            let bidx = self.heap[0];
            let inp = &self.inputs_vec[bidx];
            let within = match self.hi {
                None => true,
                Some(ref hi) => {
                    !inp.bounded
                        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_bound_cmp`.
                        || unsafe {
                            sift_r3_ord_bound_cmp(
                                &self.ctx,
                                inp.ord[inp.pos].b,
                                inp.ord[inp.pos].r,
                                hi,
                            )
                        } < 0
                }
            };
            if within {
                break bidx;
            }
            if let Some(ch) = self.inputs_vec[bidx].chunk {
                self.chunks[ch].held = false;
                self.chunk_free(ch);
            }
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cseg_dict_release_impl`.
            unsafe { cseg_dict_release_impl(self.inputs_vec[bidx].seg)? };
            self.inputs_vec[bidx].done = true;
            if let Some(last) = self.heap.pop()
                && !self.heap.is_empty()
            {
                self.heap[0] = last;
                self.heap_sift_down(0);
            }
        };

        let r = {
            let inp = &mut self.inputs_vec[best_idx];
            let row = inp.ord[inp.pos];
            inp.pos += 1;
            row
        };
        self.chunks[r.chunk as usize].pins += 1;
        if self.inputs_vec[best_idx].pos == self.inputs_vec[best_idx].ord.len() {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `load_chunk`.
            unsafe { self.load_chunk(best_idx)? };
        }
        if self.inputs_vec[best_idx].done {
            if let Some(last) = self.heap.pop()
                && !self.heap.is_empty()
            {
                self.heap[0] = last;
                self.heap_sift_down(0);
            }
        } else if !self.heap.is_empty() {
            self.heap_sift_down(0);
        }
        Ok(Some(r))
    }

    fn done_rows(&mut self, refs: &[RowRefC]) {
        for r in refs {
            let ci = r.chunk as usize;
            self.chunks[ci].pins -= 1;
            self.chunk_free(ci);
        }
    }
}

/// Native Rust entrypoint for `sift_colk_merge` with a typed Rust cutter callback.
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn colk_merge_rs(
    w: *mut SiftColSegWriterC,
    ent: *const SiftSegEntry,
    seg: *const *mut SiftColSegmentC,
    n: c_int,
    freeze: *const c_void,
    freeze_arg: *mut c_void,
    schema: *const SiftColSchema,
    leaf: *const c_int,
    nleaf: c_int,
    unit_rows: u32,
    memory_kb: u64,
    cx: *mut HostMemCtx,
    cutfn: Option<crate::r3_f1_bm_ffi::order::ColCutFnRs>,
    cutarg: *mut c_void,
    slice: c_int,
    nslices: c_int,
    unit_base: u32,
    stream: *const bool,
    win: *const SiftColWindowC,
    sorted: *mut c_void,
    inputs: *mut SiftMemTrackerC,
) -> Result<c_int, SiftError> {
    let ctx = OrderCtxC {
        schema,
        leaf,
        nleaf,
        _pad: 0,
    };
    let mut scratch: *mut HostMemCtx = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    crate::guard::host_try(|eb| {
        // SAFETY: creates child AllocSet under `cx`.
        unsafe {
            crate::r3_f1_ws_ffi::abi::r3_a_allocset_create(
                cx,
                c"sift_col merge unit".as_ptr(),
                &mut scratch,
                eb,
            )
        }
    })?;
    let res = (|| -> Result<c_int, SiftError> {
        let n_usize = n as usize;
        let mut inputs_vec = Vec::with_capacity(n_usize + 1);
        for i in 0..n_usize {
            let bounded = if !win.is_null() {
                // SAFETY: `win` is valid and non-null per caller contract.
                unsafe { *(*win).bounded.add(i) }
            } else {
                true
            };
            inputs_vec.push(MergeIn {
                // SAFETY: `seg.add` is valid and within bounds per caller contract.
                seg: unsafe { *seg.add(i) },
                // SAFETY: `ent.add` is valid and within bounds per caller contract.
                seg_gen: unsafe { (*ent.add(i)).seg_gen },
                // SAFETY: `stream.add` is valid and within bounds per caller contract.
                keyed: unsafe { *stream.add(i) },
                next_unit: 0,
                chunk: None,
                ord: Vec::new(),
                pos: 0,
                done: false,
                bounded,
                sorted: false,
                head: BoundKeyC::default(),
            });
        }
        let mut lo: Option<BoundKeyC> = None;
        let mut hi: Option<BoundKeyC> = None;
        if !win.is_null() {
            // SAFETY: `win` is valid and properly aligned per caller contract.
            let wr = unsafe { &*win };
            if wr.has_lo {
                let mut bk = BoundKeyC::default();
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_bound_unpack`.
                unsafe { sift_r3_ord_bound_unpack(&ctx, wr.lo.as_ptr(), &mut bk) };
                lo = Some(bk);
            }
            if wr.has_hi {
                let mut bk = BoundKeyC::default();
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_bound_unpack`.
                unsafe { sift_r3_ord_bound_unpack(&ctx, wr.hi.as_ptr(), &mut bk) };
                hi = Some(bk);
            }
        }
        if nslices > 1 {
            let mut nb = 0u64;
            let mut bk: *mut BoundKeyC = ptr::null_mut();
            crate::guard::host_try(|eb| {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_slice_bounds`.
                unsafe { sift_r3_ord_slice_bounds(&ctx, seg, n, &mut nb, &mut bk, eb) }
            })?;
            if nb == 0 {
                return Ok(0);
            }
            if slice > 0 {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_slice_bound`.
                let p = unsafe {
                    sift_r3_ord_slice_bound(bk, nb, slice, nslices, SIFT_SLICE_SLACK_PCT)
                };
                // SAFETY: `p` is valid and within bounds per caller contract.
                lo = Some(unsafe { *p });
            }
            if slice < nslices - 1 {
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_slice_bound`.
                let p = unsafe {
                    sift_r3_ord_slice_bound(bk, nb, slice + 1, nslices, SIFT_SLICE_SLACK_PCT)
                };
                // SAFETY: `p` is valid and within bounds per caller contract.
                hi = Some(unsafe { *p });
            }
        }
        let mut loose = 0u64;
        for i in 0..n_usize {
            // SAFETY: `stream.add` is valid and within bounds per caller contract.
            if !unsafe { *stream.add(i) } {
                let mut lr = 0u64;
                crate::guard::host_try(|eb| {
                    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_rs_cseg_live_rows`.
                    unsafe { sift_rs_cseg_live_rows(*seg.add(i), &mut lr, eb) }
                })?;
                loose += lr;
            }
        }
        let budget = memory_kb.saturating_mul(1024);
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_ord_row_bytes`.
        let row_bytes = unsafe { sift_r3_ord_row_bytes(schema) };
        let mut sorter = ptr::null_mut();
        let mut presorted = false;
        if !sorted.is_null() || loose.saturating_mul(row_bytes) > budget {
            sorter = if !sorted.is_null() {
                sorted
            } else {
                let wk = (memory_kb / 2).min(i32::MAX as u64) as c_int;
                // SAFETY: Caller guarantees valid pointers and ABI preconditions for `colsort_begin_impl`.
                unsafe { colsort_begin_impl(schema, leaf, nleaf, wk)? }
            };
            presorted = !sorted.is_null();
            inputs_vec.push(MergeIn {
                seg: ptr::null_mut(),
                seg_gen: 0,
                keyed: false,
                next_unit: 0,
                chunk: None,
                ord: Vec::new(),
                pos: 0,
                done: false,
                bounded: false,
                sorted: true,
                head: BoundKeyC::default(),
            });
        }
        let mut m = MergeSrc {
            chunks: Vec::new(),
            free_list: Vec::new(),
            inputs_vec,
            ctx,
            freeze,
            freeze_arg,
            scratch,
            sorter,
            presorted,
            cx,
            heap: Vec::new(),
            wait: Vec::new(),
            started: false,
            lo,
            hi,
            tracker: inputs,
        };
        let m_ptr = &mut m as *mut MergeSrc;
        // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cut_rows`, `next_row`.
        unsafe {
            cut_rows(
                w,
                None,
                || (*m_ptr).next_row(),
                |refs| (*m_ptr).done_rows(refs),
                schema,
                &ctx,
                unit_rows,
                cx,
                cutfn,
                cutarg,
                unit_base,
            )
        }
    })();
    // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_r3_mcxt_delete`.
    let _ = unsafe { sift_r3_mcxt_delete(scratch, &mut eb) };
    res
}

/// FFI entrypoint for `sift_colk_merge` (null cutter callback).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_colk_merge(
    w: *mut SiftColSegWriterC,
    ent: *const SiftSegEntry,
    seg: *const *mut SiftColSegmentC,
    n: c_int,
    freeze: *const c_void,
    freeze_arg: *mut c_void,
    schema: *const SiftColSchema,
    leaf: *const c_int,
    nleaf: c_int,
    unit_rows: u32,
    memory_kb: u64,
    cx: *mut HostMemCtx,
    _cutfn: *const c_void,
    cutarg: *mut c_void,
    slice: c_int,
    nslices: c_int,
    unit_base: u32,
    stream: *const bool,
    win: *const SiftColWindowC,
    sorted: *mut c_void,
    inputs: *mut SiftMemTrackerC,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let units = unsafe {
            colk_merge_rs(
                w, ent, seg, n, freeze, freeze_arg, schema, leaf, nleaf, unit_rows, memory_kb, cx,
                None, cutarg, slice, nslices, unit_base, stream, win, sorted, inputs,
            )?
        };
        unsafe { *out = units };
        Ok(())
    })
}

#[inline]
unsafe fn sift_r3_ord_bound_unpack(ctx: *const OrderCtxC, b: *const u8, bk: *mut BoundKeyC) {
    // SAFETY: caller upholds `sift_colk_bound_unpack` contract.
    unsafe { crate::flip2_f1::order_bound::sift_colk_bound_unpack(ctx.cast(), b.cast(), bk.cast()) }
}
#[inline]
unsafe fn sift_r3_ord_bound_cmp(
    ctx: *const OrderCtxC,
    b: *const SiftColBatchC,
    r: u32,
    bk: *const BoundKeyC,
) -> c_int {
    // SAFETY: caller upholds `sift_colk_bound_cmp` contract.
    unsafe { crate::flip2_f1::order_bound::sift_colk_bound_cmp(ctx.cast(), b.cast(), r, bk.cast()) }
}
#[inline]
unsafe fn sift_r3_ord_bound_order(a: *const BoundKeyC, b: *const BoundKeyC) -> c_int {
    // SAFETY: caller upholds `sift_colk_bound_order` contract.
    unsafe { crate::flip2_f1::order_bound::sift_colk_bound_order(a.cast(), b.cast()) }
}
#[inline]
unsafe fn sift_r3_ord_slice_bound(
    bk: *const BoundKeyC,
    n: u64,
    j: c_int,
    nslices: c_int,
    slack_pct: u32,
) -> *const BoundKeyC {
    // SAFETY: caller upholds `sift_colk_slice_bound` contract.
    unsafe {
        crate::flip2_f1::order_bound::sift_colk_slice_bound(
            bk.cast(),
            n,
            j,
            nslices,
            slack_pct,
            core::ptr::null_mut(),
        )
        .cast()
    }
}
#[inline]
unsafe fn sift_r3_ord_row_bytes(schema: *const SiftColSchema) -> u64 {
    // SAFETY: caller upholds `sift_colk_row_bytes` contract.
    unsafe { crate::flip2_f1::order_bound::sift_colk_row_bytes(schema.cast()) }
}
