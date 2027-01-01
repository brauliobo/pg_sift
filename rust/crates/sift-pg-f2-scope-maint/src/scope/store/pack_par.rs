use super::{CScopePlaneSpan, MAX_ALLOC_SIZE, SEC_SCOPE_COW_CHUNK};
use crate::c::sift_host_interrupt_pending;
use crate::cube::abi::Section;
use crate::cube::out::ScopeOut;
use crate::scope::store::chunk::pack::sift_scope_chunk_planes;
use crate::scope::store::chunk::tree_types::{CScopeChunkReader, CScopeSubChunk, SubIndexPatch};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
pub(crate) use sift_abi::format::SIFT_CC_ALG_ZSTD;
use sift_f2_scope_store::chunk_wire::{SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_SUB_PLANES};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;
use sift_pg_base::colz;
use sift_pg_base::guard::opt_slice;
pub(crate) const SIFT_SCOPE_PACK_WINDOW_MAX: usize = 64 << 20;
pub(crate) use super::pg_leaf::{
    sift_f2b_hook_log_pub_live, sift_pg_pack_budget as sift_f2b_hook_pack_budget,
    sift_pg_pack_threads as sift_f2b_hook_pack_threads, sift_pg_par_pool_run as sift_f2b_hook_par_pool_run,
};
#[derive(Copy, Clone, Default)]
pub(crate) struct PackedSub {
    pub(crate) len: u32,
    pub(crate) clen: u32,
    pub(crate) crc: u32,
    pub(crate) planes: bool,
    pub(crate) reused: bool,
}
impl PackedSub {
    pub(crate) fn payload<'a>(&self, i: usize, slots: &'a [u8], cap: usize, raw: &'a [u8]) -> &'a [u8] {
        if self.clen != 0 {
            &slots[i * cap..][..self.clen as usize]
        } else {
            &raw[i * SIFT_SCOPE_CHUNK_BYTES..][..self.len as usize]
        }
    }
    pub(crate) fn planes_flag(&self) -> u32 {
        if self.clen != 0 && self.planes { SIFT_SCOPE_SUB_PLANES } else { 0 }
    }
}
pub(crate) struct PackQueue {
    next: AtomicU32,
    stop: AtomicBool,
    check_irq: AtomicBool,
}
impl PackQueue {
    pub(crate) fn new() -> Self {
        Self { next: AtomicU32::new(0), stop: AtomicBool::new(false), check_irq: AtomicBool::new(true) }
    }
    #[inline]
    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
    #[inline]
    pub(crate) fn next(&self, n: u32, thread: i32) -> Option<u32> {
        if self.stop.load(Ordering::Relaxed) {
            return None;
        }
        if thread == 0 && self.check_irq.load(Ordering::Relaxed) && sift_host_interrupt_pending() {
            self.stop.store(true, Ordering::Relaxed);
            return None;
        }
        let i = self.next.fetch_add(1, Ordering::Relaxed);
        (i < n).then_some(i)
    }
    /// Runs a parallel pack queue until all `total` items are completed.
    /// Non-fatal PostgreSQL interrupts (e.g. sinval catchup from concurrent DDL)
    /// set `InterruptPending` without failing `check_interrupts()`; resuming from
    /// `next` guarantees no sub-chunk is emitted unpacked with zeroed CRC/metadata.
    pub(crate) unsafe fn run<F: Fn(i32, u32)>(&self, total: u32, nthreads: i32, work: F) -> Result<(), SiftError> {
        struct PackQueueRunCtx<'a, F> {
            queue: &'a PackQueue,
            total: u32,
            work: &'a F,
        }
        unsafe extern "C" fn stop_cb<F>(arg: *mut c_void) {
            let ctx = unsafe { &*arg.cast::<PackQueueRunCtx<'_, F>>() };
            ctx.queue.stop();
        }
        unsafe extern "C" fn loop_cb<F: Fn(i32, u32)>(thread: i32, arg: *mut c_void) {
            let ctx = unsafe { &*arg.cast::<PackQueueRunCtx<'_, F>>() };
            sift_pg_base::ffi_catch_keep!(
                (),
                while let Some(i) = ctx.queue.next(ctx.total, thread) {
                    (ctx.work)(thread, i);
                }
            );
        }
        let ctx = PackQueueRunCtx { queue: self, total, work: &work };
        let arg = core::ptr::from_ref(&ctx) as *mut core::ffi::c_void;
        self.next.store(0, Ordering::Relaxed);
        self.check_irq.store(true, Ordering::Relaxed);
        loop {
            self.stop.store(false, Ordering::Relaxed);
            if nthreads <= 1 {
                unsafe { loop_cb::<F>(0, arg) };
            } else {
                unsafe {
                    sift_f2b_hook_par_pool_run(nthreads, loop_cb::<F>, stop_cb::<F>, arg)?;
                }
            }
            crate::pg::check_interrupts()?;
            if self.next.load(Ordering::Relaxed) >= total {
                return Ok(());
            }
            // If interrupts are held off, InterruptPending remains set after
            // check_interrupts(); disable early-stop so remaining items finish.
            if sift_host_interrupt_pending() {
                self.check_irq.store(false, Ordering::Relaxed);
            }
        }
    }
}
pub(crate) struct PackWindow {
    pub(crate) raw: *const u8,
    pub(crate) start: u64,
    pub(crate) len: u32,
    pub(crate) nsub: u32,
    pub(crate) spans: *const CScopePlaneSpan,
    pub(crate) nspans: u32,
    pub(crate) old_idx: *const CScopeSubChunk,
    pub(crate) old_nsub: u32,
    pub(crate) base_sub: u32,
    pub(crate) old_raw_len: u64,
    pub(crate) old_blob_len: u64,
    pub(crate) slots: *mut u8,
    pub(crate) cap: usize,
    pub(crate) planes: *mut u8,
    pub(crate) level: i32,
    pub(crate) subs: *mut PackedSub,
    pub(crate) queue: PackQueue,
}
fn pack_one(w: &PackWindow, thread: i32, i: u32) {
    unsafe {
        let chunk_b = SIFT_SCOPE_CHUNK_BYTES as u32;
        let off = i * chunk_b;
        let len = chunk_b.min(w.len - off);
        let raw_ptr = w.raw.add(off as usize);
        let raw_slice = sift_pg_base::guard::opt_slice(raw_ptr, len as usize);
        let crc = crc32c(raw_slice);
        if !w.old_idx.is_null() {
            let g = w.base_sub + i;
            if g < w.old_nsub {
                let oent = *w.old_idx.add(g as usize);
                let old_sub_off = u64::from(g) * u64::from(chunk_b);
                let old_sub_raw = if old_sub_off < w.old_raw_len {
                    u64::from(chunk_b).min(w.old_raw_len - old_sub_off) as u32
                } else {
                    0
                };
                let old_packed = oent.len & !SIFT_SCOPE_SUB_PLANES;
                if (oent.len & SIFT_SCOPE_SUB_PLANES) == 0
                    && old_sub_raw == len
                    && oent.crc == crc
                    && old_packed > 0
                    && old_packed <= len
                    && oent.off <= w.old_blob_len
                    && u64::from(old_packed) <= w.old_blob_len - oent.off
                {
                    *w.subs.add(i as usize) = PackedSub { len, clen: old_packed, crc, planes: false, reused: true };
                    return;
                }
            }
        }
        let planes_ptr =
            if w.planes.is_null() { ptr::null_mut() } else { w.planes.add((thread as usize) * SIFT_SCOPE_CHUNK_BYTES) };
        let transposed = w.nspans > 0 && {
            sift_scope_chunk_planes(
                planes_ptr,
                raw_ptr,
                w.start + u64::from(off),
                len,
                opt_slice(w.spans, w.nspans as usize),
                w.nspans,
                true,
            )
        };
        let src_ptr = if transposed { planes_ptr.cast_const() } else { raw_ptr };
        let (src, slot) = (crate::guard::opt_slice(src_ptr, len as usize), w.slots.add(i as usize * w.cap));
        let slot = crate::guard::opt_slice_mut(slot, w.cap);
        let out_clen = colz::shrink(SIFT_CC_ALG_ZSTD, w.level, src, slot).map_or(0, |len| len as u32);
        *w.subs.add(i as usize) = PackedSub { len, clen: out_clen, crc, planes: transposed, reused: false };
    }
}
pub(crate) fn pack_slots(count: u32, cap: usize, planes: bool) -> u32 {
    let budget = sift_f2b_hook_pack_budget().min(SIFT_SCOPE_PACK_WINDOW_MAX);
    let slot = cap + size_of::<PackedSub>() + SIFT_SCOPE_CHUNK_BYTES * if planes { 2 } else { 1 };
    (count as usize).min((budget / slot).max(1)) as u32
}
pub(crate) fn run_pack_window(w: &PackWindow, nthreads: i32) -> Result<(), SiftError> {
    unsafe { w.queue.run(w.nsub, nthreads, |thread, i| pack_one(w, thread, i)) }
}
/// Appends one packed unit that a later summary can refer to.
pub(crate) fn append_unit(out: &mut dyn ScopeOut, bytes: &[u8]) -> Result<(), SiftError> {
    if bytes.is_empty() {
        return Ok(());
    }
    let off = out.len();
    out.append(bytes)?;
    out.mark(off, bytes.len() as u64, SEC_SCOPE_COW_CHUNK)
}
/// Refers to the unit of `old_ctree` at `old_off`, or copies it through `copy`.
pub(crate) unsafe fn reuse_unit(
    out: &mut dyn ScopeOut,
    old_ctree: *mut CScopeChunkReader,
    old_off: u64,
    copy: &mut [u8],
) -> Result<(), SiftError> {
    if copy.is_empty() || out.mark_reused(old_off, copy.len() as u64, SEC_SCOPE_COW_CHUNK)? {
        return Ok(());
    }
    let len = copy.len() as u64;
    unsafe { super::pg_leaf::ctree_packed_read(old_ctree.cast(), old_off, len, copy.as_mut_ptr().cast()) }?;
    append_unit(out, copy)
}
/// Where a packed stream starts and ends, and the index to write once the output is complete.
#[derive(Default)]
pub(crate) struct PackedSubs {
    pub(crate) off: u64,
    pub(crate) len: u64,
    pub(crate) patch: Option<SubIndexPatch>,
}
#[derive(Default)]
pub(crate) struct PackScratch {
    raw: Vec<u8>,
    slots: Vec<u8>,
    planes: Vec<u8>,
    subs: Vec<PackedSub>,
}
impl PackScratch {
    fn ensure(&mut self, wsubs: usize, cap: usize, planes_bytes: usize) {
        let raw_len = wsubs * SIFT_SCOPE_CHUNK_BYTES;
        if self.raw.len() < raw_len {
            self.raw.resize(raw_len, 0);
        }
        let slots_len = wsubs * cap;
        if self.slots.len() < slots_len {
            self.slots.resize(slots_len, 0);
        }
        if planes_bytes > 0 && self.planes.len() < planes_bytes {
            self.planes.resize(planes_bytes, 0);
        }
        if self.subs.len() < wsubs {
            self.subs.resize(wsubs, PackedSub::default());
        }
    }
}
/// Packs `raw_len` bytes as independent units of one chunk each, after an index that the caller writes later.
pub(crate) fn pack_subs(
    raw_obj: Section<'_>,
    start: u64,
    raw_len: u64,
    spans: &[CScopePlaneSpan],
    level: i32,
    out: &mut dyn ScopeOut,
    raw_crc_out: Option<&mut u32>,
    scratch: &mut PackScratch,
) -> Result<PackedSubs, SiftError> {
    let chunk_b = SIFT_SCOPE_CHUNK_BYTES as u64;
    let nsub = sub_count(raw_len)?;
    let cap = colz::bound(SIFT_CC_ALG_ZSTD, SIFT_SCOPE_CHUNK_BYTES).max(SIFT_SCOPE_CHUNK_BYTES);
    let wsubs = pack_slots(nsub.max(1), cap, !spans.is_empty());
    let nthreads = sift_f2b_hook_pack_threads(wsubs);
    let mut index = vec![CScopeSubChunk::default(); nsub as usize];
    let planes_bytes = if spans.is_empty() { 0 } else { (nthreads.max(1) as usize) * SIFT_SCOPE_CHUNK_BYTES };
    scratch.ensure(wsubs as usize, cap, planes_bytes);
    let want_full_crc = raw_crc_out.is_some() && nsub > 1;
    let mut crc_state = !0u32;
    let base_off = out.len();
    out.put(&nsub)?;
    let idx_off = out.len();
    out.put_all(&index)?;
    let planes_ptr = if spans.is_empty() { ptr::null_mut() } else { scratch.planes.as_mut_ptr() };
    for first in (0..nsub).step_by(wsubs as usize) {
        crate::pg::check_interrupts()?;
        let off = u64::from(first) * chunk_b;
        let len = (u64::from(wsubs) * chunk_b).min(raw_len - off) as u32;
        raw_obj.read_into(start + off, &mut scratch.raw[..len as usize])?;
        if want_full_crc {
            crc_state = sift_simd::agg::crc32c_update(crc_state, &scratch.raw[..len as usize]);
        }
        let wnsub = wsubs.min(nsub - first);
        let w = PackWindow {
            raw: scratch.raw.as_ptr(),
            start: start + off,
            len,
            nsub: wnsub,
            spans: spans.as_ptr(),
            nspans: spans.len() as u32,
            old_idx: ptr::null(),
            old_nsub: 0,
            base_sub: 0,
            old_raw_len: 0,
            old_blob_len: 0,
            slots: scratch.slots.as_mut_ptr(),
            cap,
            planes: planes_ptr,
            level,
            subs: scratch.subs.as_mut_ptr(),
            queue: PackQueue::new(),
        };
        run_pack_window(&w, nthreads.min(wnsub as i32))?;
        for (i, sub) in scratch.subs.iter().enumerate().take(wnsub as usize) {
            let payload = sub.payload(i, &scratch.slots, cap, &scratch.raw);
            index[(first as usize) + i] = CScopeSubChunk {
                off: out.len() - base_off,
                len: payload.len() as u32 | sub.planes_flag(),
                crc: sub.crc,
            };
            out.append(payload)?;
        }
    }
    if let Some(raw_crc) = raw_crc_out {
        *raw_crc = match index.as_slice() {
            [] => crc32c(&[]),
            [only] => only.crc,
            _ => !crc_state,
        };
    }
    sift_f2b_hook_log_pub_live();
    let patch = (nsub > 0).then_some(SubIndexPatch { idx_off, index });
    Ok(PackedSubs { off: base_off, len: out.len() - base_off, patch })
}
pub(crate) fn sub_count(raw_len: u64) -> Result<u32, SiftError> {
    let nsub = raw_len.div_ceil(SIFT_SCOPE_CHUNK_BYTES as u64);
    if nsub > (MAX_ALLOC_SIZE / size_of::<CScopeSubChunk>()) as u64 {
        return Err(SiftError::limit(
            "scope summary packed section exceeds sub-chunk limit",
            "Use fewer keys per member or cluster the scope.",
        ));
    }
    Ok(nsub as u32)
}
/// [`pack_subs`] into memory, with its index in place.
pub(crate) fn pack_subs_vec(
    raw_obj: Section<'_>,
    start: u64,
    raw_len: u64,
    spans: &[CScopePlaneSpan],
    level: i32,
) -> Result<Vec<u8>, SiftError> {
    let mut blob = Vec::new();
    let packed = pack_subs(raw_obj, start, raw_len, spans, level, &mut blob, None, &mut PackScratch::default())?;
    if let Some(patch) = packed.patch {
        patch.write_to(&mut blob)?;
    }
    Ok(blob)
}
pub(crate) fn sift_scope_pack_par_ready(nitems: u32) -> bool {
    sift_f2b_hook_pack_threads(nitems) >= 2
}

#[derive(Copy, Clone, Default)]
pub(crate) struct PackedOptSub {
    pub(crate) crc: u32,
    pub(crate) clen: u32,
    pub(crate) compressed: bool,
}

#[derive(Copy, Clone)]
pub(crate) struct OptPackItem {
    pub(crate) ent_idx: usize,
    pub(crate) raw_off: usize,
    pub(crate) raw_len: u32,
}

pub(crate) struct OptPackBatch {
    raw: Vec<u8>,
    slots: Vec<u8>,
    subs: Vec<PackedOptSub>,
    items: Vec<OptPackItem>,
    cap: usize,
    max_slots: usize,
    nthreads: i32,
}

impl OptPackBatch {
    pub(crate) fn new(total_ents: u32, max_block_bytes: usize) -> Self {
        let cap = colz::bound(SIFT_CC_ALG_ZSTD, max_block_bytes).max(max_block_bytes);
        let budget = sift_f2b_hook_pack_budget().min(SIFT_SCOPE_PACK_WINDOW_MAX);
        let meta = size_of::<PackedOptSub>() + size_of::<OptPackItem>();
        let wsubs = sift_f2_scope_store::chunk_wire::opt_pack_window_slots(
            total_ents.max(1),
            budget,
            max_block_bytes,
            cap,
            meta,
        );
        let nthreads = sift_f2b_hook_pack_threads(wsubs);
        Self {
            raw: Vec::new(),
            slots: Vec::new(),
            subs: Vec::new(),
            items: Vec::with_capacity(wsubs as usize),
            cap,
            max_slots: wsubs as usize,
            nthreads,
        }
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    #[inline]
    pub(crate) fn is_full(&self) -> bool {
        self.items.len() >= self.max_slots
    }

    pub(crate) fn push_read(
        &mut self,
        raw_obj: Section<'_>,
        abs_off: u64,
        ent_idx: usize,
        raw_len: u32,
    ) -> Result<(), SiftError> {
        let raw_off = self.raw.len();
        self.raw.resize(raw_off + raw_len as usize, 0);
        raw_obj.read_into(abs_off, &mut self.raw[raw_off..raw_off + raw_len as usize])?;
        self.items.push(OptPackItem { ent_idx, raw_off, raw_len });
        Ok(())
    }

    pub(crate) fn flush<S, E>(&mut self, level: i32, skip_compress: S, mut emit: E) -> Result<(), SiftError>
    where
        S: Fn(usize, u32, u32) -> bool + Sync,
        E: FnMut(usize, &[u8], Option<&[u8]>, PackedOptSub) -> Result<(), SiftError>,
    {
        if self.items.is_empty() {
            return Ok(());
        }
        let n = self.items.len();
        let slots_len = n * self.cap;
        if self.slots.len() < slots_len {
            self.slots.resize(slots_len, 0);
        }
        if self.subs.len() < n {
            self.subs.resize(n, PackedOptSub::default());
        }
        let raw_ptr = self.raw.as_ptr();
        let items_ptr = self.items.as_ptr();
        let slots_ptr = self.slots.as_mut_ptr();
        let subs_ptr = self.subs.as_mut_ptr();
        let cap = self.cap;
        let queue = PackQueue::new();
        let workers = self.nthreads.min(n as i32);
        unsafe {
            queue.run(n as u32, workers, |_thread, k| {
                let ku = k as usize;
                let item = *items_ptr.add(ku);
                let rlen = item.raw_len as usize;
                let rptr = raw_ptr.add(item.raw_off);
                let crc = crc32c(opt_slice(rptr, rlen));
                if skip_compress(item.ent_idx, item.raw_len, crc) {
                    *subs_ptr.add(ku) = PackedOptSub { crc, clen: 0, compressed: false };
                    return;
                }
                let slot = crate::guard::opt_slice_mut(slots_ptr.add(ku * cap), cap);
                let raw = crate::guard::opt_slice(rptr, rlen);
                let out_clen = colz::shrink(SIFT_CC_ALG_ZSTD, level, raw, slot).map_or(0, |len| len as u32);
                *subs_ptr.add(ku) = PackedOptSub { crc, clen: out_clen, compressed: true };
            })?;
        }
        for k in 0..n {
            let item = self.items[k];
            let sub = self.subs[k];
            let raw_sl = &self.raw[item.raw_off..item.raw_off + item.raw_len as usize];
            let comp_sl = (sub.compressed && sub.clen > 0).then(|| &self.slots[k * cap..k * cap + sub.clen as usize]);
            emit(item.ent_idx, raw_sl, comp_sl, sub)?;
        }
        self.items.clear();
        self.raw.clear();
        Ok(())
    }
}

pub(crate) fn compress_opt_block_zstd<'a>(raw: &[u8], level: i32, buf: &'a mut Vec<u8>) -> Option<&'a [u8]> {
    let bound = colz::bound(SIFT_CC_ALG_ZSTD, raw.len()).max(raw.len());
    if buf.len() < bound {
        buf.resize(bound, 0);
    }
    colz::shrink(SIFT_CC_ALG_ZSTD, level, raw, &mut buf[..bound]).map(|len| &buf[..len])
}
