use super::{CScopePlaneSpan, CSiftScopeSection, MAX_ALLOC_SIZE, SEC_SCOPE_COW_CHUNK, host_palloc};
use crate::c::{sift_host_colz_bound, sift_host_interrupt_pending, sift_host_zstd_compress};
use crate::scope::store::chunk::pack::sift_scope_chunk_planes;
use crate::scope::store::chunk::part_pack::sift_f2b_hook_write_mark;
use crate::scope::store::chunk::planes_io::sift_f2b_hook_write_meta;
use crate::scope::store::chunk::tree_types::{
    CScopeChunkReader, CScopeSubChunk, CScopeSubIndexPatch,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
pub(crate) use sift_abi::format::SIFT_CC_ALG_ZSTD;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_scope_store::chunk_wire::{SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_SUB_PLANES};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
pub(crate) const SIFT_SCOPE_PACK_WINDOW_MAX: usize = 64 << 20;
pub(crate) use super::pg_leaf::{
    sift_f2b_hook_log_pub_live, sift_pg_pack_budget as sift_f2b_hook_pack_budget,
    sift_pg_pack_threads as sift_f2b_hook_pack_threads,
    sift_pg_par_pool_run as sift_f2b_hook_par_pool_run,
};
#[inline]
pub(crate) fn par_raw_read(
    s: *const CSiftScopeSection,
    off: u64,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    if dst.is_empty() {
        return Ok(());
    }
    let sec = unsafe { &*s };
    if !sec.p.is_null() {
        unsafe {
            sift_pg_base::guard::copy_opt(sec.p.add(off as usize), dst.as_mut_ptr(), dst.len())
        };
        return Ok(());
    }
    unsafe { super::read_section_into(s, off, dst.len() as u64, dst.as_mut_ptr().cast()) }
}
#[derive(Copy, Clone, Default)]
pub(crate) struct PackedSub {
    pub(crate) len: u32,
    pub(crate) clen: u32,
    pub(crate) crc: u32,
    pub(crate) planes: bool,
    pub(crate) reused: bool,
}
impl PackedSub {
    pub(crate) fn payload<'a>(
        &self,
        i: usize,
        slots: &'a [u8],
        cap: usize,
        raw: &'a [u8],
    ) -> &'a [u8] {
        if self.clen != 0 {
            &slots[i * cap..][..self.clen as usize]
        } else {
            &raw[i * SIFT_SCOPE_CHUNK_BYTES..][..self.len as usize]
        }
    }
}
pub(crate) struct PackQueue {
    next: AtomicU32,
    stop: AtomicBool,
    check_irq: AtomicBool,
}
impl PackQueue {
    pub(crate) fn new() -> Self {
        Self {
            next: AtomicU32::new(0),
            stop: AtomicBool::new(false),
            check_irq: AtomicBool::new(true),
        }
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
        if thread == 0
            && self.check_irq.load(Ordering::Relaxed)
            && unsafe { sift_host_interrupt_pending() }
        {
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
    pub(crate) unsafe fn run<F: Fn(i32, u32)>(
        &self,
        total: u32,
        nthreads: i32,
        work: F,
    ) -> Result<(), SiftError> {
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
            while let Some(i) = ctx.queue.next(ctx.total, thread) {
                (ctx.work)(thread, i);
            }
        }
        let ctx = PackQueueRunCtx {
            queue: self,
            total,
            work: &work,
        };
        let arg = core::ptr::from_ref(&ctx).cast_mut().cast();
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
            if unsafe { sift_host_interrupt_pending() } {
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
                    *w.subs.add(i as usize) = PackedSub {
                        len,
                        clen: old_packed,
                        crc,
                        planes: false,
                        reused: true,
                    };
                    return;
                }
            }
        }
        let planes_ptr = if w.planes.is_null() {
            ptr::null_mut()
        } else {
            w.planes.add((thread as usize) * SIFT_SCOPE_CHUNK_BYTES)
        };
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
        let src_ptr = if transposed {
            planes_ptr.cast_const()
        } else {
            raw_ptr
        };
        let mut clen = 0usize;
        let mut eb = SiftErrBuf::default();
        let zst = sift_host_zstd_compress(
            src_ptr,
            len as usize,
            w.level,
            w.slots.add((i as usize) * w.cap),
            w.cap,
            &mut clen,
            &mut eb,
        );
        let out_clen = if zst == SiftStatus::Ok && clen > 0 && clen < len as usize {
            clen as u32
        } else {
            0
        };
        *w.subs.add(i as usize) = PackedSub {
            len,
            clen: out_clen,
            crc,
            planes: transposed,
            reused: false,
        };
    }
}
pub(crate) fn pack_slots(count: u32, cap: usize, planes: bool) -> u32 {
    let budget = sift_f2b_hook_pack_budget().min(SIFT_SCOPE_PACK_WINDOW_MAX);
    let slot = cap + size_of::<PackedSub>() + SIFT_SCOPE_CHUNK_BYTES * if planes { 2 } else { 1 };
    (count as usize).min((budget / slot).max(1)) as u32
}
pub(crate) fn run_pack_window(w: &PackWindow, nthreads: i32) -> Result<(), SiftError> {
    unsafe {
        w.queue
            .run(w.nsub, nthreads, |thread, i| pack_one(w, thread, i))
    }
}
pub(crate) fn emit_sub(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    base_off: u64,
    old_ctree: *mut CScopeChunkReader,
    old_off: u64,
    src: *const u8,
    fallback_buf: *mut u8,
    take: u32,
    flags: u32,
    crc: u32,
) -> Result<CScopeSubChunk, SiftError> {
    let (mut sub_abs_off, mut has_mark, mut has_mark_reused, mut _rr) = (0u64, false, false, false);
    unsafe {
        sift_f2b_hook_write_meta(
            out,
            &mut sub_abs_off,
            &mut has_mark,
            &mut has_mark_reused,
            &mut _rr,
        );
    }
    if !old_ctree.is_null()
        && has_mark_reused
        && take > 0
        && super::scope_write_try_mark_reused(out, old_off, u64::from(take), SEC_SCOPE_COW_CHUNK)?
    {
        return Ok(CScopeSubChunk {
            off: sub_abs_off - base_off,
            len: take | flags,
            crc,
        });
    }
    let mut write_src = src;
    if write_src.is_null() && !old_ctree.is_null() && take > 0 {
        unsafe {
            crate::scope::store::pg_leaf::ctree_packed_read(
                old_ctree.cast(),
                old_off,
                u64::from(take),
                fallback_buf.cast(),
            )
        }?;
        write_src = fallback_buf.cast_const();
    }
    if take > 0 {
        unsafe { super::write_scope_data(out, write_src.cast(), u64::from(take)) }?;
        if has_mark {
            unsafe {
                sift_f2b_hook_write_mark(out, sub_abs_off, u64::from(take), SEC_SCOPE_COW_CHUNK)
            }?;
        }
    }
    Ok(CScopeSubChunk {
        off: sub_abs_off - base_off,
        len: take | flags,
        crc,
    })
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
pub(crate) fn pack_subs_core_with_scratch(
    raw_obj: *const CSiftScopeSection,
    start: u64,
    raw_len: u64,
    spans: *const CScopePlaneSpan,
    nspans: u32,
    level: i32,
    mut vec_out: Option<&mut Vec<u8>>,
    wr_out: *mut crate::cube::abi::SiftScopeWriteC,
    raw_crc_out: *mut u32,
    patch: *mut CScopeSubIndexPatch,
    scratch: &mut PackScratch,
) -> Result<u64, SiftError> {
    unsafe {
        let chunk_b = SIFT_SCOPE_CHUNK_BYTES as u64;
        let nsub64 = if raw_len == 0 {
            0
        } else {
            raw_len.div_ceil(chunk_b)
        };
        if nsub64 > (MAX_ALLOC_SIZE / size_of::<CScopeSubChunk>()) as u64 {
            return Err(SiftError::limit(
                "scope summary packed section exceeds sub-chunk limit",
                "Use fewer keys per member or cluster the scope.",
            ));
        }
        let nsub = nsub64 as u32;
        let cap = sift_host_colz_bound(SIFT_CC_ALG_ZSTD, SIFT_SCOPE_CHUNK_BYTES)
            .max(SIFT_SCOPE_CHUNK_BYTES);
        let wsubs = pack_slots(nsub.max(1), cap, nspans > 0);
        let nthreads = sift_f2b_hook_pack_threads(wsubs);
        let idx_bytes = (nsub.max(1) as usize) * size_of::<CScopeSubChunk>();
        let index_ptr = host_palloc(idx_bytes, true)?.cast::<CScopeSubChunk>();
        let index = sift_pg_base::guard::opt_slice_mut(index_ptr, nsub.max(1) as usize);
        let planes_bytes = if nspans > 0 {
            (nthreads.max(1) as usize) * SIFT_SCOPE_CHUNK_BYTES
        } else {
            0
        };
        scratch.ensure(wsubs as usize, cap, planes_bytes);
        let want_full_crc = !raw_crc_out.is_null() && nsub > 1;
        let mut crc_state = !0u32;
        let (base_off, idx_off): (u64, u64);
        let mut si_len = 0u64;
        if !wr_out.is_null() {
            let (cur, _, _, _) = super::scope_write_meta(wr_out);
            base_off = cur;
            super::write_scope_data(wr_out, (&raw const nsub).cast(), 4)?;
            idx_off = base_off + 4;
            if nsub > 0 {
                super::write_scope_data(
                    wr_out,
                    index_ptr.cast(),
                    u64::from(nsub) * (size_of::<CScopeSubChunk>() as u64),
                )?;
            }
        } else {
            base_off = 0;
            let init_bytes = 4u64 + u64::from(nsub) * (size_of::<CScopeSubChunk>() as u64);
            if init_bytes >= MAX_ALLOC_SIZE as u64 {
                return Err(SiftError::limit(
                    "scope summary packed blob exceeds 1 GiB limit",
                    "Use fewer keys per member or cluster the scope.",
                ));
            }
            if let Some(v) = vec_out.as_deref_mut() {
                v.clear();
                v.extend_from_slice(&nsub.to_ne_bytes());
                v.resize(init_bytes as usize, 0);
            }
            idx_off = 4;
            si_len = init_bytes;
        }
        let planes_ptr = if nspans > 0 {
            scratch.planes.as_mut_ptr()
        } else {
            ptr::null_mut()
        };
        let mut first = 0u32;
        while first < nsub {
            crate::pg::check_interrupts()?;
            let off = u64::from(first) * chunk_b;
            let len = (u64::from(wsubs) * chunk_b).min(raw_len - off) as u32;
            par_raw_read(raw_obj, start + off, &mut scratch.raw[..len as usize])?;
            if want_full_crc {
                crc_state = sift_simd::agg::crc32c_update(crc_state, &scratch.raw[..len as usize]);
            }
            let wnsub = wsubs.min(nsub - first);
            let w = PackWindow {
                raw: scratch.raw.as_ptr(),
                start: start + off,
                len,
                nsub: wnsub,
                spans,
                nspans,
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
                let take = payload.len() as u32;
                let sub_off = if !wr_out.is_null() {
                    let (cur, _, _, _) = super::scope_write_meta(wr_out);
                    cur - base_off
                } else {
                    si_len
                };
                index[(first as usize) + i] = CScopeSubChunk {
                    off: sub_off,
                    len: take
                        | if sub.clen != 0 && sub.planes {
                            SIFT_SCOPE_SUB_PLANES
                        } else {
                            0
                        },
                    crc: sub.crc,
                };
                if !wr_out.is_null() {
                    super::scope_write_bytes(wr_out, payload)?;
                } else {
                    if si_len + u64::from(take) >= MAX_ALLOC_SIZE as u64 {
                        return Err(SiftError::limit(
                            "scope summary packed blob exceeds 1 GiB limit",
                            "Use fewer keys per member or cluster the scope.",
                        ));
                    }
                    if let Some(v) = vec_out.as_deref_mut() {
                        v.extend_from_slice(payload);
                    }
                    si_len += u64::from(take);
                }
            }
            first += wsubs;
        }
        if !raw_crc_out.is_null() {
            let crc_val = if nsub == 1 {
                index[0].crc
            } else if nsub == 0 {
                crc32c(&[])
            } else {
                !crc_state
            };
            *raw_crc_out = crc_val;
        }
        sift_f2b_hook_log_pub_live();
        if !wr_out.is_null() {
            if nsub > 0 {
                *patch = CScopeSubIndexPatch {
                    idx_off,
                    nsub,
                    pad: 0,
                    index: index_ptr,
                };
            } else {
                *patch = CScopeSubIndexPatch::default();
                super::host_pfree(index_ptr);
            }
            let (end_len, _, _, _) = super::scope_write_meta(wr_out);
            return Ok(end_len - base_off);
        }
        if nsub > 0
            && let Some(v) = vec_out.as_deref_mut()
        {
            let ib = (nsub as usize) * size_of::<CScopeSubChunk>();
            let src = sift_pg_base::guard::opt_slice(index_ptr.cast::<u8>(), ib);
            v[(idx_off as usize)..(idx_off as usize) + ib].copy_from_slice(src);
        }
        super::host_pfree(index_ptr);
        Ok(si_len)
    }
}
pub(crate) fn pack_subs_core(
    raw_obj: *const CSiftScopeSection,
    start: u64,
    raw_len: u64,
    spans: *const CScopePlaneSpan,
    nspans: u32,
    level: i32,
    vec_out: Option<&mut Vec<u8>>,
    wr_out: *mut crate::cube::abi::SiftScopeWriteC,
    raw_crc_out: *mut u32,
    patch: *mut CScopeSubIndexPatch,
) -> Result<u64, SiftError> {
    let mut scratch = PackScratch::default();
    pack_subs_core_with_scratch(
        raw_obj,
        start,
        raw_len,
        spans,
        nspans,
        level,
        vec_out,
        wr_out,
        raw_crc_out,
        patch,
        &mut scratch,
    )
}
pub(crate) fn sift_rs_f2b_pack_subs_to_with_scratch(
    raw_obj: *const CSiftScopeSection,
    start: u64,
    raw_len: u64,
    spans: *const CScopePlaneSpan,
    nspans: u32,
    level: i32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    raw_crc_out: *mut u32,
    patch: &mut CScopeSubIndexPatch,
    plen_out: &mut u64,
    scratch: &mut PackScratch,
) -> Result<(), sift_host::SiftError> {
    let plen = pack_subs_core_with_scratch(
        raw_obj,
        start,
        raw_len,
        spans,
        nspans,
        level,
        None,
        out,
        raw_crc_out,
        patch,
        scratch,
    )?;
    *plen_out = plen;
    Ok(())
}
pub(crate) fn sift_rs_f2b_pack_subs_to(
    raw_obj: *const CSiftScopeSection,
    start: u64,
    raw_len: u64,
    spans: *const CScopePlaneSpan,
    nspans: u32,
    level: i32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    raw_crc_out: *mut u32,
    patch: &mut CScopeSubIndexPatch,
    plen_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    let mut scratch = PackScratch::default();
    sift_rs_f2b_pack_subs_to_with_scratch(
        raw_obj,
        start,
        raw_len,
        spans,
        nspans,
        level,
        out,
        raw_crc_out,
        patch,
        plen_out,
        &mut scratch,
    )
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
        let cap =
            unsafe { sift_host_colz_bound(SIFT_CC_ALG_ZSTD, max_block_bytes) }.max(max_block_bytes);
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
        raw_obj: *const CSiftScopeSection,
        abs_off: u64,
        ent_idx: usize,
        raw_len: u32,
    ) -> Result<(), SiftError> {
        let raw_off = self.raw.len();
        self.raw.resize(raw_off + raw_len as usize, 0);
        par_raw_read(
            raw_obj,
            abs_off,
            &mut self.raw[raw_off..raw_off + raw_len as usize],
        )?;
        self.items.push(OptPackItem {
            ent_idx,
            raw_off,
            raw_len,
        });
        Ok(())
    }

    pub(crate) fn flush<S, E>(
        &mut self,
        level: i32,
        skip_compress: S,
        mut emit: E,
    ) -> Result<(), SiftError>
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
                    *subs_ptr.add(ku) = PackedOptSub {
                        crc,
                        clen: 0,
                        compressed: false,
                    };
                    return;
                }
                let mut clen = 0usize;
                let mut eb = SiftErrBuf::default();
                let zst = sift_host_zstd_compress(
                    rptr,
                    rlen,
                    level,
                    slots_ptr.add(ku * cap),
                    cap,
                    &mut clen,
                    &mut eb,
                );
                let out_clen = if zst == SiftStatus::Ok && clen > 0 && clen < rlen {
                    clen as u32
                } else {
                    0
                };
                *subs_ptr.add(ku) = PackedOptSub {
                    crc,
                    clen: out_clen,
                    compressed: true,
                };
            })?;
        }
        for k in 0..n {
            let item = self.items[k];
            let sub = self.subs[k];
            let raw_sl = &self.raw[item.raw_off..item.raw_off + item.raw_len as usize];
            let comp_sl = (sub.compressed && sub.clen > 0)
                .then(|| &self.slots[k * cap..k * cap + sub.clen as usize]);
            emit(item.ent_idx, raw_sl, comp_sl, sub)?;
        }
        self.items.clear();
        self.raw.clear();
        Ok(())
    }
}

pub(crate) fn compress_opt_block_zstd<'a>(
    raw: &[u8],
    level: i32,
    buf: &'a mut Vec<u8>,
) -> Option<&'a [u8]> {
    let bound = unsafe { sift_host_colz_bound(SIFT_CC_ALG_ZSTD, raw.len()) }.max(raw.len());
    if buf.len() < bound {
        buf.resize(bound, 0);
    }
    let mut clen = 0usize;
    let mut eb = SiftErrBuf::default();
    let zst = unsafe {
        sift_host_zstd_compress(
            raw.as_ptr(),
            raw.len(),
            level,
            buf.as_mut_ptr(),
            bound,
            &mut clen,
            &mut eb,
        )
    };
    (zst == SiftStatus::Ok && clen > 0 && clen < raw.len()).then_some(&buf[..clen])
}
