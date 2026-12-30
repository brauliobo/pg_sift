use crate::f2::scope::common::check_interrupts;
use crate::f2::scope::unnest::dict_map::dict_fill_slot_inner;
use crate::f2::scope::unnest::par_gen::{
    UnParPlan, UnParWorker, build_par_plan, par_gen_fill, par_gen_fold,
};
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::{par_elem_keep, par_fold_slot, par_next_batch, par_redo};
use crate::host::{
    sift_gather_width, sift_par_group_create, sift_par_pool_threads, sift_par_unnest_shape,
    sift_rs_par_run,
};
use crate::shared::{
    CParCfg, CParOps, CSiftAggSpec, CSiftF2ElemStream, CSiftParGroupHooks, CSiftParWordShape,
    CSiftVec,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SVEC_DICT32, SVEC_STRVIEW};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::unnest::parallel_streams::{
    ParThreadsFitArgs, copy_bits_shifted, copy_valid_bits, par_threads_fit,
};
use sift_pg_agg_exec::par::group_p2::sift_par_group_ops;
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::runtime::shm_par::CShmErr;
use sift_vec::VEC_WORDS;
use std::sync::Arc;
pub mod gen_types;
mod slot;
pub use slot::UnParSlotFull;
use slot::*;
struct UnParState {
    u: *mut CUnRun,
    spec: *const CSiftAggSpec,
    g: *mut c_void,
    sh: CSiftParWordShape,
    plan: Option<UnParPlan>,
    gw: Vec<UnParWorker>,
    un: *mut c_void,
    sink: *mut c_void,
    grp: *mut c_void,
    ncols: usize,
    nel: usize,
    eused: u32,
    left: bool,
    estr: u64,
    types: [u32; MAX_UNNEST_COLUMNS + MAX_UNNEST_ELEMENTS],
    widths: [usize; MAX_UNNEST_COLUMNS + MAX_UNNEST_ELEMENTS],
    nslots: usize,
    slots: Vec<Box<UnParSlotFull>>,
    slot_snaps: Vec<[Option<Arc<DictSnap>>; MAX_UNNEST_ELEMENTS]>,
    cur_snap: [Option<Arc<DictSnap>>; MAX_UNNEST_ELEMENTS],
    seq: Vec<u32>,
    nbatch: u32,
    cursor: UnCursor,
    folded: Vec<u8>,
    err: *mut SiftErrBuf,
    cb_status: SiftStatus,
}
impl UnParState {
    fn snap_acquire(&mut self, c: usize, src: *const CSiftGranuleDict) -> Arc<DictSnap> {
        let s = unsafe { &*src };
        if let Some(cur) = &self.cur_snap[c] {
            if cur.src_dict == src && cur.src_bytes == s.bytes && cur.src_n == s.n {
                return Arc::clone(cur);
            }
        }
        let off = unsafe { sift_pg_base::guard::opt_slice(s.off, (s.n as usize) + 1) }.to_vec();
        let nbytes = off[s.n as usize] as usize;
        let bytes = if nbytes > 0 {
            unsafe { crate::guard::opt_slice(s.bytes.cast::<u8>(), nbytes) }.to_vec()
        } else {
            vec![0u8; 1]
        };
        let mut snap = Box::new(DictSnap {
            src_dict: src,
            src_bytes: s.bytes,
            src_n: s.n,
            off,
            bytes,
            c_dict: CSiftGranuleDict {
                n: s.n,
                off: ptr::null(),
                bytes: ptr::null(),
                gcx_gen: 0,
                part: false,
            },
        });
        snap.c_dict.off = snap.off.as_ptr();
        snap.c_dict.bytes = snap.bytes.as_ptr().cast();
        let arc = Arc::from(snap);
        self.cur_snap[c] = Some(Arc::clone(&arc));
        arc
    }
    fn element_bytes(&self, es: &CSiftF2ElemStream, elem: u32) -> usize {
        let mut bytes = 0usize;
        let mut bits = self.estr;
        while bits != 0 {
            let c = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            if es.child_type[c] == SVEC_DICT32 && !es.child_dict[c].is_null() {
                continue;
            }
            let v = CSiftVec {
                data: es.child_data[c].cast_mut().cast(),
                valid: es.child_valid[c].cast_mut(),
                sel: ptr::null_mut(),
                len: 0,
                all_valid: false,
                dense: true,
                r#type: self.types[self.ncols + c],
                scale: 0,
                dict: ptr::null(),
                nan: ptr::null(),
                typid: 0,
                typlen: 0,
                typbyval: false,
            };
            bytes += string_bytes(&v, elem);
        }
        bytes
    }
    fn next_chunk(&mut self, chunk: &mut UnChunk) -> bool {
        let b = unsafe { &*self.cursor.batch };
        let es = unsafe { &*b.elem.cast::<CSiftF2ElemStream>() };
        let n = u32::from(b.n);
        let mut bytes = 0usize;
        let mut progress = false;
        *chunk = UnChunk {
            first: self.cursor.elem,
            end: self.cursor.elem,
            mask: [0u64; VEC_WORDS],
        };
        while self.cursor.parent < n {
            let row = self.cursor.parent;
            let end = unsafe { *es.layout.offsets.add((row + 1) as usize) };
            let selected = bit_ptr(self.cursor.mask.as_ptr(), row);
            let valid = bit_ptr(es.doc_valid, row);
            let mut row_bytes = 0usize;
            let mut hit = false;
            if selected {
                for c in 0..self.ncols {
                    row_bytes += string_bytes(unsafe { &*self.cursor.cols.add(c) }, row);
                }
            }
            if progress && bytes + row_bytes > CHUNK_STR_BYTES {
                break;
            }
            bytes += row_bytes;
            while self.cursor.elem < end && self.cursor.elem - chunk.first < SIFT_UN_CHUNK_ELEMS {
                let len = self.element_bytes(es, self.cursor.elem);
                if progress && bytes + len > CHUNK_STR_BYTES {
                    break;
                }
                bytes += len;
                hit |= selected && valid && bit_ptr(self.cursor.keep, self.cursor.elem);
                self.cursor.elem += 1;
                progress = true;
            }
            self.cursor.hit |= hit;
            if hit || (selected && self.left && self.cursor.elem == end && !self.cursor.hit) {
                chunk.mask[(row / 64) as usize] |= 1u64 << (row % 64);
            }
            if self.cursor.elem != end {
                break;
            }
            self.cursor.hit = false;
            progress = true;
            self.cursor.parent += 1;
        }
        chunk.end = self.cursor.elem;
        progress
    }
    fn read_chunk(&mut self, chunk: &mut UnChunk) -> bool {
        while self.cursor.batch.is_null() || !self.next_chunk(chunk) {
            let u = unsafe { &mut *self.u };
            match unsafe {
                par_next_batch(
                    u,
                    &mut self.cursor.batch,
                    &mut self.cursor.cols,
                    &mut self.cursor.mask,
                )
            } {
                Ok(true) => {}
                Ok(false) => return false,
                Err(e) => {
                    self.cb_status = crate::status_of(self.err, Err(e));
                    return false;
                }
            }
            let b = unsafe { &*self.cursor.batch };
            match unsafe { par_elem_keep(u, b) } {
                Ok(kp) => self.cursor.keep = kp,
                Err(e) => {
                    self.cb_status = crate::status_of(self.err, Err(e));
                    return false;
                }
            }
            let es = unsafe { &*b.elem.cast::<CSiftF2ElemStream>() };
            self.cursor.parent = 0;
            self.cursor.elem = unsafe { *es.layout.offsets };
            self.cursor.hit = false;
        }
        true
    }
    fn slot_fill(&mut self, slot_idx: usize, chunk: &UnChunk) {
        unsafe {
            let b = &*self.cursor.batch;
            let es = &*b.elem.cast::<CSiftF2ElemStream>();
            let n = u32::from(b.n);
            let first = chunk.first;
            let nelems = chunk.end - first;
            let words = (n as usize).div_ceil(64);
            let mut new_snaps: [Option<Arc<DictSnap>>; MAX_UNNEST_ELEMENTS] =
                core::array::from_fn(|_| None);
            for c in 0..self.nel {
                if ((self.eused >> c) & 1) == 0 {
                    continue;
                }
                if es.child_type[c] == SVEC_DICT32
                    && !es.child_dict[c].is_null()
                    && self.types[self.ncols + c] == SVEC_STRVIEW
                {
                    new_snaps[c] = Some(self.snap_acquire(c, es.child_dict[c]));
                }
            }
            self.slot_snaps[slot_idx] = new_snaps;
            let sl = &mut *self.slots[slot_idx];
            MemoryContextReset(sl.base.strings.cast());
            sl.base.n = n;
            sl.base.nelems = nelems;
            for i in 0..=(n as usize) {
                let off = *es.layout.offsets.add(i);
                sl.base.offsets[i] = off.clamp(first, chunk.end) - first;
            }
            for i in 0..(n as usize) {
                sl.base.lengths[i] = sl.base.offsets[i + 1] - sl.base.offsets[i];
            }
            for k in 0..=words {
                sl.base.block_off[k] = sl.base.offsets[(k * 64).min(n as usize)];
            }
            sl.base.mask[..words].copy_from_slice(&chunk.mask[..words]);
            sl.base.mask[words..].fill(0);
            if !es.doc_valid.is_null() {
                sift_pg_base::guard::copy_opt(es.doc_valid, sl.base.doc_valid.as_mut_ptr(), words);
            }
            sl.base.emask = if !self.cursor.keep.is_null() {
                sl.base.ebits
            } else {
                ptr::null()
            };
            for (i, src_col) in sift_pg_base::guard::opt_slice(self.cursor.cols, self.ncols)
                .iter()
                .enumerate()
            {
                let w = self.widths[i];
                sift_pg_base::guard::copy_opt(
                    src_col.data.cast::<u8>(),
                    sl.base.data[i].cast::<u8>(),
                    (n as usize) * w,
                );
                sl.base.col[i] = CSiftVec {
                    data: sl.base.data[i].cast(),
                    valid: sl.base.valid[i],
                    sel: ptr::null_mut(),
                    len: n as u16,
                    all_valid: false,
                    dense: true,
                    r#type: self.types[i],
                    scale: 0,
                    dict: ptr::null(),
                    nan: ptr::null(),
                    typid: 0,
                    typlen: 0,
                    typbyval: false,
                };
                let dst_words = (n as usize).div_ceil(64) + 1;
                let dst_sl = sift_pg_base::guard::opt_slice_mut(sl.base.valid[i], dst_words);
                let src_sl = if src_col.valid.is_null() {
                    None
                } else {
                    Some(crate::guard::opt_slice(
                        src_col.valid,
                        (n as usize).div_ceil(64),
                    ))
                };
                copy_valid_bits(dst_sl, src_sl, src_col.all_valid, 0, n as usize);
            }
            for c in 0..self.nel {
                if ((self.eused >> c) & 1) == 0 {
                    continue;
                }
                let type_id = self.types[self.ncols + c];
                let dict_ptr = self.slot_snaps[slot_idx][c]
                    .as_ref()
                    .map_or(ptr::null(), |s| ptr::addr_of!(s.c_dict));
                fill_slot_elem_vec(
                    sl,
                    c,
                    es.child_data[c].cast(),
                    first as usize,
                    nelems as usize,
                    self.widths[self.ncols + c],
                    type_id,
                    dict_ptr.cast(),
                );
                let dst_words = (nelems as usize).div_ceil(64) + 1;
                let dst_sl = sift_pg_base::guard::opt_slice_mut(sl.base.evalid[c], dst_words);
                let src_sl = if es.child_valid[c].is_null() {
                    None
                } else {
                    let total = (first as usize + nelems as usize).div_ceil(64);
                    Some(crate::guard::opt_slice(es.child_valid[c], total))
                };
                copy_valid_bits(dst_sl, src_sl, false, first as usize, nelems as usize);
            }
            let mut at = ptr::null_mut::<u8>();
            let mut left = 0usize;
            for i in 0..self.ncols {
                let st = own_strings(
                    sl.base.strings.cast(),
                    &mut at,
                    &mut left,
                    &mut sl.base.col[i],
                    n as usize,
                    sl.base.mask.as_ptr(),
                    self.err,
                );
                if st != SiftStatus::Ok {
                    self.cb_status = st;
                    return;
                }
            }
            for c in 0..self.nel {
                if ((self.eused >> c) & 1) != 0 {
                    let st = own_strings(
                        sl.base.strings.cast(),
                        &mut at,
                        &mut left,
                        &mut sl.base.elem[c],
                        nelems as usize,
                        ptr::null(),
                        self.err,
                    );
                    if st != SiftStatus::Ok {
                        self.cb_status = st;
                        return;
                    }
                }
            }
            if !self.cursor.keep.is_null() && nelems > 0 && !sl.base.ebits.is_null() {
                let dst_words = (nelems as usize).div_ceil(64) + 1;
                let total = (first as usize + nelems as usize).div_ceil(64);
                let dst_sl = crate::guard::opt_slice_mut(sl.base.ebits, dst_words);
                let src_sl = crate::guard::opt_slice(self.cursor.keep, total);
                copy_bits_shifted(dst_sl, src_sl, first as usize, nelems as usize);
            }
            if self.plan.is_some() {
                let u = &mut *self.u;
                let st = crate::status_of(self.err, dict_fill_slot_inner(u, b, sl, first, nelems));
                if st != SiftStatus::Ok {
                    self.cb_status = st;
                }
            }
        }
    }
    fn mark_folded(&mut self, seq: u32, on: bool) {
        let idx = (seq >> 3) as usize;
        if idx >= self.folded.len() {
            let nl = (self.folded.len() * 2).max(1024).max(idx + 1);
            self.folded.resize(nl, 0);
        }
        if on {
            self.folded[idx] |= 1u8 << (seq & 7);
        } else {
            self.folded[idx] &= !(1u8 << (seq & 7));
        }
    }
    fn was_folded(&self, seq: u32) -> bool {
        if seq >= self.nbatch {
            return true;
        }
        let idx = (seq >> 3) as usize;
        idx < self.folded.len() && ((self.folded[idx] >> (seq & 7)) & 1) != 0
    }
}
unsafe extern "C" fn grp_fill_cb(
    ctx: *mut c_void,
    worker: i32,
    lo: u32,
    _hi: u32,
    _scratch: *mut crate::shared::CSiftArena,
    out: *mut crate::shared::CSiftParGroupBatch,
    err: *mut crate::shared::CSiftErr,
) -> bool {
    sift_pg_base::ffi_catch_or!(false, {
    unsafe {
        let r = &mut *ctx.cast::<UnParState>();
        let sl = &r.slots[(lo as usize) % r.nslots];
        if let Some(plan) = &r.plan {
            let w = &mut r.gw[worker as usize];
            par_gen_fill(plan, r.left, w, sl, out, err.cast())
        } else {
            sift_par_unnest_batch(
                r.un.cast(),
                worker,
                (&raw const sl.base).cast(),
                err.cast(),
                out.cast(),
            )
        }
    }
})
}
unsafe extern "C" fn grp_emit_cb(
    ctx: *mut c_void,
    worker: i32,
    row: *const crate::shared::CSiftParGroupRow,
) {
    unsafe {
        let r = &*ctx.cast::<UnParState>();
        sift_agg_gsink_emit(r.sink, worker, row.cast());
    }
}
unsafe extern "C" fn op_feed_cb(ctx: *mut c_void, item: u32) -> bool {
    sift_pg_base::ffi_catch_or!(false, {
    let r = unsafe { &mut *ctx.cast::<UnParState>() };
    if r.cb_status != SiftStatus::Ok {
        return false;
    }
    let (at, mut chunk) = ((item as usize) % r.nslots, UnChunk::default());
    if !r.read_chunk(&mut chunk) {
        return false;
    }
    r.slot_fill(at, &chunk);
    if r.cb_status != SiftStatus::Ok {
        return false;
    }
    let seq = r.nbatch;
    r.nbatch = r.nbatch.wrapping_add(1);
    r.seq[at] = seq;
    r.mark_folded(seq, true);
    true
})
}
unsafe extern "C" fn op_release_cb(ctx: *mut c_void, item: u32) {
    sift_pg_base::ffi_catch_or!((), {
    let r = unsafe { &mut *ctx.cast::<UnParState>() };
    let at = (item as usize) % r.nslots;
    for c in 0..r.nel {
        r.slot_snaps[at][c] = None;
    }
})
}
unsafe extern "C" fn op_fallback_cb(ctx: *mut c_void, item: u32) {
    sift_pg_base::ffi_catch_or!((), {
    unsafe {
        let r = &mut *ctx.cast::<UnParState>();
        let at = (item as usize) % r.nslots;
        let seq = r.seq[at];
        r.mark_folded(seq, false);
        slot_materialize_dict(&mut r.slots[at]);
        let u = &mut *r.u;
        let st = crate::status_of(r.err, par_fold_slot(u, &r.slots[at]));
        if st != SiftStatus::Ok {
            r.cb_status = st;
        }
    }
})
}
unsafe extern "C" fn op_phase1_cb(
    ctx: *mut c_void,
    t: i32,
    lo: u32,
    hi: u32,
    sc: *mut sift_pg_core::sys::runtime::shm_par::CShmArena,
    d: *mut u32,
    e: *mut CShmErr,
) -> bool {
    unsafe {
        let r = &*ctx.cast::<UnParState>();
        (sift_par_group_ops.phase1.unwrap_unchecked())(r.grp, t, lo, hi, sc.cast(), d, e.cast())
    }
}
unsafe extern "C" fn op_prepare_cb(ctx: *mut c_void, t: i32, e: *mut CShmErr) -> bool {
    unsafe {
        let r = &*ctx.cast::<UnParState>();
        (sift_par_group_ops.prepare.unwrap_unchecked())(r.grp, t, e.cast())
    }
}
unsafe extern "C" fn op_seal_cb(ctx: *mut c_void, np: *mut u32, e: *mut CShmErr) -> bool {
    unsafe {
        let r = &*ctx.cast::<UnParState>();
        (sift_par_group_ops.seal.unwrap_unchecked())(r.grp, np, e.cast())
    }
}
unsafe extern "C" fn op_phase2_cb(
    ctx: *mut c_void,
    t: i32,
    p: u32,
    w: *mut sift_pg_core::sys::runtime::shm_par::CShmArena,
    e: *mut CShmErr,
) -> bool {
    unsafe {
        let r = &*ctx.cast::<UnParState>();
        (sift_par_group_ops.phase2.unwrap_unchecked())(r.grp, t, p, w.cast(), e.cast())
    }
}
unsafe extern "C" fn op_finish_cb(ctx: *mut c_void) {
    unsafe {
        let r = &*ctx.cast::<UnParState>();
        (sift_par_group_ops.finish.unwrap_unchecked())(r.grp);
    }
}
unsafe extern "C" fn op_ovf_cb(_ctx: *mut c_void, _l: *const crate::shared::CParRange, _n: u32) {}
unsafe extern "C" fn par_fold_cb(ctx: *mut c_void, row: *const c_void) {
    unsafe {
        let r = &*ctx.cast::<UnParState>();
        if let Some(plan) = &r.plan {
            par_gen_fold(r.g, &r.sh, plan, row.cast());
        } else {
            sift_agg_pin_fold_words(r.g, r.spec, (&raw const r.sh).cast(), row);
        }
    }
}
fn log_par_done(nbatch: u32, nthreads: i32, kept: bool) {
    let msg = format!(
        "sift agg unnest: {} batches on {} threads, {}",
        nbatch,
        nthreads,
        if kept {
            "folded by the threads"
        } else {
            "the groups outgrew the stream: folded by the scan"
        }
    );
    unsafe { crate::c::sift_host_log(sift_abi::SIFT_LOG_DEBUG1, msg.as_ptr(), msg.len()) };
}
pub(crate) unsafe fn agg_unnest_par_inner(
    u: &mut CUnRun,
    spec_p: *const CSiftAggSpec,
    g: *mut c_void,
    eused: u32,
    ran_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        unsafe {
            *ran_out = false;
            let ncols = u.ncols.max(0) as usize;
            let nel = u.nel.max(0) as usize;
            let avail = sift_par_pool_threads();
            let (pipe, x) = (&*u.pipe, &*u.x);
            let mut has_lazy = false;
            for d in 0..(x.ndims.max(0) as usize) {
                if !pipe.dim[d].is_null() && !(*pipe.dim[d]).lazy.is_null() {
                    has_lazy = true;
                }
            }
            if avail < 2 || ncols > MAX_UNNEST_COLUMNS || nel > MAX_UNNEST_ELEMENTS || has_lazy {
                return SiftStatus::Ok;
            }
            let mut sh: CSiftParWordShape = FromZeros::new_zeroed();
            let plain_ok = sift_par_unnest_shape(spec_p, &raw mut sh);
            let (plan, sh_nk, sh_nsum, sh_strs) = if plain_ok {
                (None, i32::from(sh.gs.nk), sh.nsum, u64::from(sh.gs.strs))
            } else {
                match build_par_plan(u as *const CUnRun, &mut sh) {
                    Some(p) => (
                        Some(p.clone()),
                        p.nk.max(1) as i32,
                        p.nsum as i32,
                        p.strs_mask,
                    ),
                    None => return SiftStatus::Ok,
                }
            };
            let (mut wm_kb, mut hm_b, mut ef) = (0, 0, false);
            u_pg_globals(&mut wm_kb, &mut hm_b, &mut ef);
            let mut types = [0u32; MAX_UNNEST_COLUMNS + MAX_UNNEST_ELEMENTS];
            let mut widths = [0usize; MAX_UNNEST_COLUMNS + MAX_UNNEST_ELEMENTS];
            for i in 0..(ncols + nel) {
                types[i] = *pipe.r#type.add(i);
                widths[i] = sift_gather_width(types[i]);
            }
            let Some((nthreads, state_bytes, sink_bytes)) = par_threads_fit(ParThreadsFitArgs {
                nthreads: avail,
                work_mem_kb: wm_kb,
                nk: sh_nk,
                nsum: sh_nsum,
                strs_mask: sh_strs,
                col_widths: &widths[..ncols],
                elem_widths: &widths[ncols..ncols + nel],
                eused,
                un_par_slot_size: size_of::<UnParSlotFull>(),
            }) else {
                return SiftStatus::Ok;
            };
            let mut estr = 0u64;
            for c in 0..nel {
                if ((eused >> c) & 1) != 0 && types[ncols + c] == SVEC_STRVIEW {
                    estr |= 1u64 << c;
                }
            }
            let nslots = (2 * nthreads) as usize;
            let mut gw = Vec::new();
            if let Some(p) = &plan {
                gw.reserve(nthreads as usize);
                for _ in 0..nthreads {
                    gw.push(UnParWorker::new(p.nk, p.nsum, p.strs_mask));
                }
            }
            let pg_cx =
                sift_f2agg_mcxt_create(ptr::null_mut(), c"sift agg unnest run".as_ptr(), err);
            if pg_cx.is_null() {
                return status_from_err(err);
            }
            let mut slots = Vec::with_capacity(nslots);
            for _ in 0..nslots {
                match alloc_slot(pg_cx, ncols, nel, eused, &types, err) {
                    Ok(sl) => slots.push(sl),
                    Err(st) => {
                        MemoryContextDelete(pg_cx);
                        return st;
                    }
                }
            }
            let left = x.elem.left;
            let plan_active = plan.is_some();
            let (mut un_ptr, mut sink_ptr) = (ptr::null_mut(), ptr::null_mut());
            let mut ar_ptr = ptr::null_mut();
            let st = crate::status_of(
                err,
                u_pg_par_setup(
                    pg_cx,
                    (&raw const sh).cast(),
                    u.pipe,
                    plan_active,
                    nthreads,
                    ncols as i32,
                    nel as i32,
                    eused,
                    left,
                    state_bytes,
                    sink_bytes,
                    &mut un_ptr,
                    &mut sink_ptr,
                    &mut ar_ptr,
                ),
            );
            if st != SiftStatus::Ok {
                MemoryContextDelete(pg_cx);
                return st;
            }
            let mut state = Box::new(UnParState {
                u: u as *mut CUnRun,
                spec: spec_p,
                g,
                sh,
                plan,
                gw,
                un: un_ptr,
                sink: sink_ptr,
                grp: ptr::null_mut(),
                ncols,
                nel,
                eused,
                left,
                estr,
                types,
                widths,
                nslots,
                slots,
                slot_snaps: vec![core::array::from_fn(|_| None); nslots],
                cur_snap: core::array::from_fn(|_| None),
                seq: vec![0u32; nslots],
                nbatch: 0,
                cursor: UnCursor::default(),
                folded: Vec::new(),
                err,
                cb_status: SiftStatus::Ok,
            });
            let ctx_ptr = (&raw mut *state).cast::<c_void>();
            let hooks = CSiftParGroupHooks {
                fill: Some(grp_fill_cb),
                emit: Some(grp_emit_cb),
                overflow: None,
                arg: ctx_ptr,
            };
            let mut perr: CShmErr = FromZeros::new_zeroed();
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pg_cx);
            state.grp = sift_par_group_create(
                ar_ptr.cast(),
                &state.sh.gs,
                false,
                u64::MAX,
                &hooks,
                (&raw mut perr).cast(),
            )
            .cast();
            drop(_mcxt);
            if state.grp.is_null() {
                MemoryContextDelete(pg_cx);
                return SiftStatus::Ok;
            }
            let cfg = CParCfg {
                mode: 1, // SIFT_PAR_RING
                nthreads: nthreads as u32,
                items: 0,
                ring_slots: nslots as u32,
            };
            let ops = CParOps {
                feed_slot: Some(op_feed_cb),
                release_slot: Some(op_release_cb),
                may_feed: None,
                release_emits: false,
                fallback_item: Some(op_fallback_cb),
                phase1: Some(op_phase1_cb),
                prepare: Some(op_prepare_cb),
                seal: Some(op_seal_cb),
                phase2: Some(op_phase2_cb),
                finish: Some(op_finish_cb),
                overflow_drain: Some(op_ovf_cb),
            };
            let (mut done, mut rethrow) = (false, false);
            let mut werr: CShmErr = FromZeros::new_zeroed();
            let st = sift_rs_par_run(
                &cfg,
                &ops,
                ctx_ptr,
                ar_ptr.cast(),
                &mut done,
                &mut rethrow,
                &mut werr,
                err,
            );
            if st != SiftStatus::Ok || state.cb_status != SiftStatus::Ok {
                let out_st = if st != SiftStatus::Ok {
                    st
                } else {
                    state.cb_status
                };
                log_par_done(state.nbatch, nthreads, false);
                MemoryContextDelete(pg_cx);
                return out_st;
            }
            if rethrow {
                let rst = crate::status_of(
                    err,
                    u_pg_err_rethrow(u.host.cast(), (&raw const werr).cast()),
                );
                log_par_done(state.nbatch, nthreads, false);
                MemoryContextDelete(pg_cx);
                return rst;
            }
            let mut kept = false;
            let st = crate::status_of(
                err,
                u_pg_gsink_finish(state.sink, done, par_fold_cb, ctx_ptr, &mut kept),
            );
            if st != SiftStatus::Ok {
                log_par_done(state.nbatch, nthreads, false);
                MemoryContextDelete(pg_cx);
                return st;
            }
            if !kept {
                if let Err(ist) = check_interrupts(err) {
                    log_par_done(state.nbatch, nthreads, false);
                    MemoryContextDelete(pg_cx);
                    return ist;
                }
                let rst = crate::status_of(err, par_redo(u));
                if rst != SiftStatus::Ok {
                    log_par_done(state.nbatch, nthreads, false);
                    MemoryContextDelete(pg_cx);
                    return rst;
                }
                state.cursor = UnCursor::default();
                let (mut seq, mut chunk) = (0u32, UnChunk::default());
                while state.read_chunk(&mut chunk) {
                    let was = state.was_folded(seq);
                    seq = seq.wrapping_add(1);
                    if !was {
                        continue;
                    }
                    state.slot_fill(0, &chunk);
                    if state.cb_status != SiftStatus::Ok {
                        break;
                    }
                    slot_materialize_dict(&mut state.slots[0]);
                    let fst = crate::status_of(err, par_fold_slot(u, &state.slots[0]));
                    if fst != SiftStatus::Ok {
                        state.cb_status = fst;
                        break;
                    }
                }
                if state.cb_status != SiftStatus::Ok {
                    log_par_done(state.nbatch, nthreads, false);
                    MemoryContextDelete(pg_cx);
                    return state.cb_status;
                }
            }
            log_par_done(state.nbatch, nthreads, kept);
            MemoryContextDelete(pg_cx);
            *ran_out = true;
            SiftStatus::Ok
        }
    })
}
