//! Format 1 key-cut streaming merge (`src/col/f1/order/order.c` part 2: `sift_colk_merge`).

use crate::common::host_out;
use crate::pg::mcxt::host_mcxt_reset;
use crate::seg::seg_core_exports::cseg_live_rows;
use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_host::SiftError;

use crate::abi::bm::{
    SiftMemTrackerC, sift_r3_mcxt_delete, sift_r3_mcxt_reset, sift_r3_mcxt_switch,
};
use crate::bm25::SiftSegEntry;
use crate::core::SiftColBatchC;
use crate::core::batch::{sift_cbatch_create, sift_cbatch_release, sift_cbatch_reset};
use crate::core::batch_unit::sift_cbatch_reserve;
use crate::order::sort::{
    colsort_begin_impl, colsort_done_impl, colsort_end_impl, colsort_next_impl, colsort_put_impl,
};
use crate::order::{
    BoundKeyC, OrderCtxC, RowRefC, SIFT_SLICE_SLACK_PCT, SiftColWindowC, cut_rows, ref_cmp,
    sort_refs,
};
use crate::seg::SiftColSegmentC;
use crate::seg::dict::cseg_dict_release_impl;
use crate::seg::maint::decode_unit_impl;
use crate::seg_write::ColSegWriter as SiftColSegWriterC;
use crate::table::col::api::SiftColSchema;

const SORT_CHUNK_ROWS: u32 = 4096;

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_test_cut_sort_cut: i64;
    #[cfg(feature = "testing")]
    static mut sift_test_col_merge_eager: bool;
}

use crate::leaf::segment_callbacks::{
    sift_r3_ord_batch_add_from, sift_r3_ord_first_unit, sift_r3_ord_slice_bounds,
    sift_r3_ord_unit_head,
};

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
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            let mut eb = SiftErrBuf::zeroed();
            loop {
                let prev = self.inputs_vec[idx].chunk;
                let cur = self.chunk_get();
                let b = self.chunks[cur].b;
                sift_cbatch_reset(b, 0);
                let old = sift_r3_mcxt_switch(self.scratch);
                let res = (|| -> Result<(), SiftError> {
                    let inp = &mut self.inputs_vec[idx];
                    if inp.sorted {
                        (*b).keyed = true;
                        (*b).unsorted = true;

                        while (*b).nrows < SORT_CHUNK_ROWS && colsort_next_impl(self.sorter, b)? {}
                        if (*b).nrows == 0 {
                            colsort_end_impl(self.sorter)?;
                            self.sorter = ptr::null_mut();
                        }
                    } else if inp.keyed {
                        if let Some(ref lo) = self.lo
                            && inp.bounded
                            && prev.is_none()
                        {
                            let fu = sift_r3_ord_first_unit(&self.ctx, inp.seg, lo)?;
                            inp.next_unit = fu;
                        }
                        let nsb = (*inp.seg).nsb;
                        while (*b).nrows == 0 && inp.next_unit < nsb {
                            let u = inp.next_unit;
                            inp.next_unit += 1;
                            let nr = (*(*inp.seg).sbdir.add(u as usize)).nrows;
                            sift_cbatch_reserve(b, nr);

                            decode_unit_impl(
                                inp.seg,
                                u,
                                b,
                                ptr::null(),
                                ptr::null(),
                                0,
                                self.freeze,
                                self.freeze_arg,
                            )?;
                        }
                    } else {
                        let one = sift_cbatch_create(self.cx, self.ctx.schema);

                        (*b).keyed = true;
                        (*b).unsorted = true;

                        let live_rows = cseg_live_rows(inp.seg)?;
                        sift_cbatch_reserve(b, live_rows as u32);
                        let nsb = (*inp.seg).nsb;
                        while inp.next_unit < nsb {
                            let u = inp.next_unit;
                            inp.next_unit += 1;

                            decode_unit_impl(
                                inp.seg,
                                u,
                                one,
                                ptr::null(),
                                ptr::null(),
                                0,
                                self.freeze,
                                self.freeze_arg,
                            )?;
                            let nr = (*one).nrows;
                            for r in 0..nr {
                                sift_r3_ord_batch_add_from(b, one, r)?;
                            }
                            host_mcxt_reset(self.scratch)?;
                        }
                        crate::table::host_helpers::host_free(one);
                    }
                    Ok(())
                })();
                sift_r3_mcxt_switch(old);
                let _ = sift_r3_mcxt_reset(self.scratch, &mut eb);
                res?;

                let nr = (*b).nrows as usize;
                self.inputs_vec[idx].chunk = Some(cur);
                self.inputs_vec[idx].pos = 0;
                if !self.tracker.is_null() {
                    crate::leaf::segment_callbacks::mem_assert_within(self.tracker)?;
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
                        sort_refs(&mut self.inputs_vec[idx].ord, &ctx);
                    }
                    if self.inputs_vec[idx].keyed
                        && let Some(pidx) = prev
                        && (*self.chunks[pidx].b).nrows > 0
                    {
                        let pb = self.chunks[pidx].b;
                        let last = RowRefC {
                            b: pb,
                            r: (*pb).nrows - 1,
                            chunk: 0,
                        };
                        if ref_cmp(&last, &self.inputs_vec[idx].ord[0], &self.ctx)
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
                        && sift_r3_ord_bound_cmp(
                            &self.ctx,
                            inp.ord[inp.pos].b,
                            inp.ord[inp.pos].r,
                            lo,
                        ) < 0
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
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            let mut eb = SiftErrBuf::zeroed();
            for idx in 0..self.inputs_vec.len() {
                if self.inputs_vec[idx].keyed || self.inputs_vec[idx].sorted {
                    continue;
                }
                let one = sift_cbatch_create(self.cx, self.ctx.schema);
                let nsb = (*self.inputs_vec[idx].seg).nsb;
                while self.inputs_vec[idx].next_unit < nsb {
                    let u = self.inputs_vec[idx].next_unit;
                    self.inputs_vec[idx].next_unit += 1;
                    let old = sift_r3_mcxt_switch(self.scratch);
                    let res = (|| -> Result<(), SiftError> {
                        decode_unit_impl(
                            self.inputs_vec[idx].seg,
                            u,
                            one,
                            ptr::null(),
                            ptr::null(),
                            0,
                            self.freeze,
                            self.freeze_arg,
                        )?;
                        let nr = (*one).nrows;
                        let bounded = self.inputs_vec[idx].bounded;
                        for r in 0..nr {
                            if !bounded || self.in_window(one, r) {
                                colsort_put_impl(self.sorter, one, r)?;
                            } else {
                                #[cfg(feature = "testing")]
                                {
                                    sift_test_cut_sort_cut += 1;
                                }
                            }
                        }
                        Ok(())
                    })();
                    sift_r3_mcxt_switch(old);
                    let _ = sift_r3_mcxt_reset(self.scratch, &mut eb);
                    res?;
                }
                self.inputs_vec[idx].done = true;
                crate::table::host_helpers::host_free(one);
            }
            colsort_done_impl(self.sorter)
        }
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
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            if let Some(ref lo) = self.lo
                && self.inputs_vec[idx].bounded
            {
                let fu = sift_r3_ord_first_unit(&self.ctx, self.inputs_vec[idx].seg, lo)?;
                self.inputs_vec[idx].next_unit = fu;
            }
            if self.inputs_vec[idx].next_unit >= (*self.inputs_vec[idx].seg).nsb {
                self.inputs_vec[idx].done = true;
                return Ok(());
            }
            let mut head = BoundKeyC::default();

            sift_r3_ord_unit_head(
                &self.ctx,
                self.inputs_vec[idx].seg,
                self.inputs_vec[idx].next_unit,
                &mut head,
            )?;
            self.inputs_vec[idx].head = head;
            if let Some(ref hi) = self.hi
                && self.inputs_vec[idx].bounded
                && sift_r3_ord_bound_order(&head, hi) >= 0
            {
                self.inputs_vec[idx].done = true;
                return Ok(());
            }
            let pos = self.wait.len();
            self.wait.push(idx);
            self.wait_sift_up(pos);
            Ok(())
        }
    }

    unsafe fn wake_inputs(&mut self) -> Result<(), SiftError> {
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            while !self.wait.is_empty() {
                let idx = self.wait[0];
                if !self.heap.is_empty() {
                    let top = &self.inputs_vec[self.heap[0]];
                    let next = &top.ord[top.pos];
                    if sift_r3_ord_bound_cmp(&self.ctx, next.b, next.r, &self.inputs_vec[idx].head)
                        < 0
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
                self.load_chunk(idx)?;
                if !self.inputs_vec[idx].done {
                    let pos = self.heap.len();
                    self.heap.push(idx);
                    self.heap_sift_up(pos);
                }
            }
            Ok(())
        }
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
        // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
        unsafe {
            if !self.started {
                self.started = true;
                if !self.sorter.is_null() && !self.presorted {
                    self.sort_fill()?;
                }
                for idx in 0..self.inputs_vec.len() {
                    if self.inputs_vec[idx].done {
                        continue;
                    }
                    if self.merge_lazy(idx) {
                        self.wait_add(idx)?;
                        continue;
                    }
                    self.load_chunk(idx)?;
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
                self.wake_inputs()?;
                if self.heap.is_empty() {
                    return Ok(None);
                }
                let bidx = self.heap[0];
                let inp = &self.inputs_vec[bidx];
                let within = match self.hi {
                    None => true,
                    Some(ref hi) => {
                        !inp.bounded
                            || sift_r3_ord_bound_cmp(
                                &self.ctx,
                                inp.ord[inp.pos].b,
                                inp.ord[inp.pos].r,
                                hi,
                            ) < 0
                    }
                };
                if within {
                    break bidx;
                }
                if let Some(ch) = self.inputs_vec[bidx].chunk {
                    self.chunks[ch].held = false;
                    self.chunk_free(ch);
                }
                cseg_dict_release_impl(self.inputs_vec[bidx].seg)?;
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
                self.load_chunk(best_idx)?;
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
    cutfn: Option<crate::order::ColCutFnRs>,
    cutarg: *mut c_void,
    slice: c_int,
    nslices: c_int,
    unit_base: u32,
    stream: *const bool,
    win: *const SiftColWindowC,
    sorted: *mut c_void,
    inputs: *mut SiftMemTrackerC,
) -> Result<c_int, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ctx = OrderCtxC {
            schema,
            leaf,
            nleaf,
        };

        let mut eb = SiftErrBuf::zeroed();
        let scratch = host_out(ptr::null_mut(), |scratch, eb| {
            crate::abi::ws::allocset_create(cx, c"sift_col merge unit".as_ptr(), scratch, eb)
        })?;
        let res = (|| -> Result<c_int, SiftError> {
            let n_usize = n as usize;
            let mut inputs_vec = Vec::with_capacity(n_usize + 1);
            for i in 0..n_usize {
                let bounded = if !win.is_null() {
                    *(*win).bounded.add(i)
                } else {
                    true
                };
                inputs_vec.push(MergeIn {
                    seg: *seg.add(i),
                    seg_gen: (*ent.add(i)).seg_gen,
                    keyed: *stream.add(i),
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
                let wr = &*win;
                if wr.has_lo {
                    let mut bk = BoundKeyC::default();
                    sift_r3_ord_bound_unpack(&ctx, wr.lo.as_ptr(), &mut bk);
                    lo = Some(bk);
                }
                if wr.has_hi {
                    let mut bk = BoundKeyC::default();
                    sift_r3_ord_bound_unpack(&ctx, wr.hi.as_ptr(), &mut bk);
                    hi = Some(bk);
                }
            }
            if nslices > 1 {
                let mut nb = 0u64;
                let bk: *mut BoundKeyC = host_out(ptr::null_mut(), |output, err| {
                    sift_r3_ord_slice_bounds(&ctx, seg, n, &mut nb, output, err)
                })?;
                if nb == 0 {
                    return Ok(0);
                }
                if slice > 0 {
                    let p = sift_r3_ord_slice_bound(bk, nb, slice, nslices, SIFT_SLICE_SLACK_PCT);
                    lo = Some(*p);
                }
                if slice < nslices - 1 {
                    let p =
                        sift_r3_ord_slice_bound(bk, nb, slice + 1, nslices, SIFT_SLICE_SLACK_PCT);
                    hi = Some(*p);
                }
            }
            let mut loose = 0u64;
            for i in 0..n_usize {
                if !*stream.add(i) {
                    let lr = cseg_live_rows(*seg.add(i))?;
                    loose += lr;
                }
            }
            let budget = memory_kb.saturating_mul(1024);
            let row_bytes = sift_r3_ord_row_bytes(schema);
            let mut sorter = ptr::null_mut();
            let mut presorted = false;
            if !sorted.is_null() || loose.saturating_mul(row_bytes) > budget {
                sorter = if !sorted.is_null() {
                    sorted
                } else {
                    let wk = (memory_kb / 2).min(i32::MAX as u64) as c_int;
                    colsort_begin_impl(schema, leaf, nleaf, wk)?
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
        })();
        let _ = sift_r3_mcxt_delete(scratch, &mut eb);
        res
    }
}

/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_colk_merge(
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
    out: &mut c_int,
) -> Result<(), SiftError> {
    let units = unsafe {
        colk_merge_rs(
            w, ent, seg, n, freeze, freeze_arg, schema, leaf, nleaf, unit_rows, memory_kb, cx,
            None, cutarg, slice, nslices, unit_base, stream, win, sorted, inputs,
        )?
    };
    *out = units;
    Ok(())
}

#[inline]
unsafe fn sift_r3_ord_bound_unpack(ctx: *const OrderCtxC, b: *const u8, bk: *mut BoundKeyC) {
    // SAFETY: caller upholds `sift_colk_bound_unpack` contract.
    unsafe { crate::core::order_bound::sift_colk_bound_unpack(ctx, b.cast(), bk) }
}
#[inline]
unsafe fn sift_r3_ord_bound_cmp(
    ctx: *const OrderCtxC,
    b: *const SiftColBatchC,
    r: u32,
    bk: *const BoundKeyC,
) -> c_int {
    // SAFETY: caller upholds `sift_colk_bound_cmp` contract.
    unsafe { crate::core::order_bound::sift_colk_bound_cmp(ctx, b, r, bk) }
}
#[inline]
unsafe fn sift_r3_ord_bound_order(a: *const BoundKeyC, b: *const BoundKeyC) -> c_int {
    // SAFETY: caller upholds `sift_colk_bound_order` contract.
    unsafe { crate::core::order_bound::sift_colk_bound_order(a.cast(), b.cast()) }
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
        crate::core::order_bound::sift_colk_slice_bound(
            bk,
            n,
            j,
            nslices,
            slack_pct,
            core::ptr::null_mut(),
        )
    }
}
#[inline]
unsafe fn sift_r3_ord_row_bytes(schema: *const SiftColSchema) -> u64 {
    // SAFETY: caller upholds `sift_colk_row_bytes` contract.
    unsafe { crate::core::order_bound::sift_colk_row_bytes(schema) }
}
