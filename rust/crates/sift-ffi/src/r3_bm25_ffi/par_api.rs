//! Direct C-ABI entrypoints for parallel BM25 scan/rank coordination
//! (replaces `sift_par_*` in `src/bm25/bridge/eval_par_host.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_engine::query_api::check_r3;
use crate::r3_bm25_ffi::host::{r3_host_alloc, r3_host_mcxt_current, r3_host_pfree, set_err};
use crate::r3_bm25_ffi::rank_abi::CSiftParHit;
use crate::tbc_rest_ffi::bm25_eval_par::{
    sift_rs_par_cas_claim, sift_rs_par_estimate, sift_rs_par_morsel_size, sift_rs_par_next_range,
    sift_rs_par_next_task, sift_rs_par_next_units, sift_rs_par_units_claimed,
};

use sift_abi::format::SIFT_OFFMASK_WORDS;

const LATE: c_int = -1;
const SIFT_PAR_STREAM_CHUNK: usize = 512;

/// C-ABI mirror of `SiftPar` in `src/bm25/parallel.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPar {
    pub sh: *mut c_void,
    pub area: *mut c_void,
    pub slot: c_int,
}

/// C-ABI mirror of `SiftFilterSB` in `src/core/filter.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftFilterSB {
    pub sb: u32,
    pub row: u32,
    pub pages: [u64; 4],
    pub lossy: [u64; 4],
}

/// C-ABI mirror of `SiftFilter` in `src/core/filter.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftFilter {
    pub sb: *mut CSiftFilterSB,
    pub nsb: i64,
    pub row: *mut [u64; SIFT_OFFMASK_WORDS],
    pub nrow: i64,
    pub exact_pages: i64,
    pub lossy_pages: i64,
    pub tuples: i64,
    pub mcxt: *mut c_void,
    pub capsb: i64,
    pub caprow: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct ParFilterHdr {
    nsb: i64,
    nrow: i64,
    exact_pages: i64,
    lossy_pages: i64,
    tuples: i64,
}

/// C-ABI callback matching `SiftParNextFn` in `src/bm25/parallel.h`.
pub type SiftParNextCb =
    Option<unsafe extern "C" fn(*mut c_void, *mut CSiftParHit, c_int) -> c_int>;
/// C-ABI callback matching `SiftParEmitFn` in `src/bm25/parallel.h`.
pub type SiftParEmitCb = Option<unsafe extern "C" fn(*mut c_void, *const CSiftParHit) -> bool>;

use crate::r3_bm25_ffi::host_ops::par_ops::{
    r3_par_atomic_ptr, r3_par_attach_raw, r3_par_call_emit_try, r3_par_call_next_try,
    r3_par_claim_wbuf_raw, r3_par_dsa_alloc_try, r3_par_filter_publish_raw, r3_par_filter_wait_raw,
    r3_par_finish_raw, r3_par_get_bind_raw, r3_par_init_raw, r3_par_nattached, r3_par_nplanned,
    r3_par_nslots, r3_par_range_ptrs, r3_par_reinit_free, r3_par_set_bind_try, r3_par_slot_info,
    r3_par_slot_layout, r3_par_slot_publish_try, r3_par_stream_alloc_slot_try,
    r3_par_stream_consume_chunk, r3_par_stream_is_done, r3_par_stream_mark_eof,
    r3_par_stream_publish_chunk, r3_par_stream_set_done, r3_par_stream_wait_consumed,
    r3_par_stream_wait_ready, r3_par_theta_load, r3_par_theta_raise, r3_par_units_attach_raw,
    r3_par_units_grow_try, r3_par_units_publish_raw,
};

#[inline]
fn par_hit_before(a: &CSiftParHit, b: &CSiftParHit) -> bool {
    if a.score != b.score {
        a.score > b.score
    } else {
        a.key < b.key
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_par_estimate(nworkers: c_int) -> usize {
    let mut off: usize = 0;
    let mut sz: usize = 0;
    // SAFETY: reads host `offsetof(SiftParShared, slot)` and `sizeof(SiftParSlot)`.
    unsafe { r3_par_slot_layout(&mut off, &mut sz) };
    sift_rs_par_estimate(off, sz, nworkers)
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_init(sh: *mut c_void, nworkers: c_int, nsb: u32) {
    let morsel = sift_rs_par_morsel_size(i64::from(nsb), nworkers + 1);
    // SAFETY: initializes host `SiftParShared` sync primitives.
    unsafe { r3_par_init_raw(sh, nworkers, nsb, morsel) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_reinit(
    sh: *mut c_void,
    area: *mut c_void,
    nworkers: c_int,
    nsb: u32,
) {
    // SAFETY: frees existing DSA pointers and reinitializes `sh`.
    unsafe {
        r3_par_reinit_free(sh, area);
        sift_par_init(sh, nworkers, nsb);
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_set_bind(
    sh: *mut c_void,
    area: *mut c_void,
    data: *const c_void,
    len: usize,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates DSA buffer and copies bind payload.
    let st = unsafe { r3_par_set_bind_try(sh, area, data, len, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_get_bind(par: *const CSiftPar, len: *mut usize) -> *const c_void {
    // SAFETY: delegates to host DSA address lookup.
    unsafe { r3_par_get_bind_raw(par, len) }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_attach(par: *mut CSiftPar) {
    // SAFETY: claims participant slot under spinlock and verifies bound.
    unsafe {
        let slot = r3_par_attach_raw(par);
        if slot >= r3_par_nslots((*par).sh) {
            let mut eb = SiftErrBuf::zeroed();
            let st = set_err(
                &mut eb,
                SiftStatus::ErrInvariant,
                "sift: more parallel participants than planned",
            );
            check_r3(st, &eb);
        }
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_next_range(arg: *mut c_void, lo: *mut u32, hi: *mut u32) -> bool {
    let par = arg.cast::<CSiftPar>();
    let mut next_ptr: *const c_void = ptr::null();
    let mut morsel: u32 = 0;
    let mut nsb: u32 = 0;
    // SAFETY: delegates atomic morsel claim to Rust.
    unsafe {
        r3_par_range_ptrs((*par).sh, &mut next_ptr, &mut morsel, &mut nsb);
        sift_rs_par_next_range(next_ptr.cast(), morsel, nsb, lo, hi)
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_units_claim(par: *mut CSiftPar) -> bool {
    // SAFETY: atomic CAS on `units_state`.
    unsafe { sift_rs_par_cas_claim(r3_par_atomic_ptr((*par).sh, 1).cast()) }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_next_units(
    par: *mut CSiftPar,
    nunit: i64,
    lo: *mut i64,
    hi: *mut i64,
) -> bool {
    // SAFETY: atomic morsel claim on `next`.
    unsafe {
        (*par).slot != LATE
            && sift_rs_par_next_units(
                r3_par_atomic_ptr((*par).sh, 0).cast(),
                r3_par_nplanned((*par).sh),
                nunit,
                lo,
                hi,
            )
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_next_task(
    par: *mut CSiftPar,
    ntasks: i64,
    task: *mut i64,
) -> bool {
    // SAFETY: atomic task claim on `next`.
    unsafe {
        (*par).slot != LATE
            && sift_rs_par_next_task(r3_par_atomic_ptr((*par).sh, 0).cast(), ntasks, task)
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_units_claimed(par: *const CSiftPar, nunit: i64) -> i64 {
    // SAFETY: reads claimed units count.
    unsafe {
        sift_rs_par_units_claimed(
            r3_par_atomic_ptr((*par).sh, 0).cast(),
            r3_par_nplanned((*par).sh),
            nunit,
        )
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_filter_claim(par: *mut CSiftPar) -> bool {
    // SAFETY: atomic CAS on `filter_state`.
    unsafe { sift_rs_par_cas_claim(r3_par_atomic_ptr((*par).sh, 2).cast()) }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_theta(par: *const CSiftPar) -> f32 {
    // SAFETY: loads atomic theta bound.
    unsafe { r3_par_theta_load((*par).sh) }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_raise_theta(par: *mut CSiftPar, theta: f32) {
    // SAFETY: raises atomic theta bound monotonically.
    unsafe {
        if theta > r3_par_theta_load((*par).sh) {
            r3_par_theta_raise((*par).sh, theta);
        }
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_units_grow(
    par: *mut CSiftPar,
    ncur: i64,
    ncap: i64,
    width: usize,
) -> *mut c_void {
    let mut out: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: grows shared DSA units array.
    let st = unsafe { r3_par_units_grow_try(par, ncur, ncap, width, &mut out, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    out
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_units_publish(par: *mut CSiftPar, nunit: i64) {
    // SAFETY: publishes units and broadcasts CV.
    unsafe { r3_par_units_publish_raw(par, nunit) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_units_attach(par: *mut CSiftPar, nunit: *mut i64) -> *mut c_void {
    // SAFETY: sleeps on CV until units ready and returns DSA address.
    unsafe { r3_par_units_attach_raw(par, nunit) }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_claim_wbuf(par: *mut CSiftPar) -> bool {
    // SAFETY: claims write-buffer scoring slot under spinlock.
    unsafe { r3_par_claim_wbuf_raw(par) }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_filter_publish(par: *mut CSiftPar, f: *const CSiftFilter) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: serializes `SiftFilter` into DSA and broadcasts CV.
    unsafe {
        let sbbytes = ((*f).nsb as usize) * size_of::<CSiftFilterSB>();
        let rowbytes = ((*f).nrow as usize) * size_of::<[u64; SIFT_OFFMASK_WORDS]>();
        let hdr = ParFilterHdr {
            nsb: (*f).nsb,
            nrow: (*f).nrow,
            exact_pages: (*f).exact_pages,
            lossy_pages: (*f).lossy_pages,
            tuples: (*f).tuples,
        };
        let mut dp: u64 = 0;
        let mut dst_raw: *mut c_void = ptr::null_mut();
        let st = r3_par_dsa_alloc_try(
            (*par).area,
            size_of::<ParFilterHdr>() + sbbytes + rowbytes,
            &mut dp,
            &mut dst_raw,
            &mut eb,
        );
        check_r3(st, &eb);
        let dst = dst_raw.cast::<u8>();
        ptr::copy_nonoverlapping(
            (&raw const hdr).cast::<u8>(),
            dst,
            size_of::<ParFilterHdr>(),
        );
        if sbbytes > 0 {
            ptr::copy_nonoverlapping(
                (*f).sb.cast::<u8>(),
                dst.add(size_of::<ParFilterHdr>()),
                sbbytes,
            );
        }
        if rowbytes > 0 {
            ptr::copy_nonoverlapping(
                (*f).row.cast::<u8>(),
                dst.add(size_of::<ParFilterHdr>() + sbbytes),
                rowbytes,
            );
        }
        r3_par_filter_publish_raw(par, dp);
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_filter_attach(
    par: *mut CSiftPar,
    mcxt: *mut c_void,
) -> *mut CSiftFilter {
    let mut raw: *mut c_void = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates `CSiftFilter` view pointing into shared DSA buffer.
    unsafe {
        check_r3(
            r3_host_alloc(
                mcxt,
                size_of::<CSiftFilter>(),
                true,
                false,
                &mut raw,
                &mut eb,
            ),
            &eb,
        );
        let f = raw.cast::<CSiftFilter>();
        let hdr = r3_par_filter_wait_raw(par).cast::<ParFilterHdr>();
        let sb_ptr = hdr.add(1).cast::<CSiftFilterSB>().cast_mut();
        (*f).sb = sb_ptr;
        (*f).nsb = (*hdr).nsb;
        (*f).capsb = (*hdr).nsb;
        (*f).row = sb_ptr
            .add((*hdr).nsb as usize)
            .cast::<[u64; SIFT_OFFMASK_WORDS]>();
        (*f).nrow = (*hdr).nrow;
        (*f).caprow = (*hdr).nrow;
        (*f).exact_pages = (*hdr).exact_pages;
        (*f).lossy_pages = (*hdr).lossy_pages;
        (*f).tuples = (*hdr).tuples;
        f
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_publish(par: *mut CSiftPar, hits: *const CSiftParHit, n: i64) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: publishes `hits[..n]` into participant's DSA slot.
    let st = unsafe {
        if (*par).slot == LATE {
            SiftStatus::Ok
        } else {
            r3_par_slot_publish_try(par, hits, n, &mut eb)
        }
    };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_finish(par: *mut CSiftPar) -> bool {
    // SAFETY: increments finished count and claims emitter role if last.
    unsafe { (*par).slot != LATE && r3_par_finish_raw(par, false) }
}

pub(crate) unsafe fn par_collect_status(
    par: *mut CSiftPar,
    n_out: *mut i64,
    hits_out: *mut *mut CSiftParHit,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: collects all published hits into a single host-allocated array.
    unsafe {
        let natt = r3_par_nattached((*par).sh);
        let mut total: i64 = 0;
        for i in 0..natt {
            let mut nh: i64 = 0;
            let mut strm = false;
            let mut addr: *const CSiftParHit = ptr::null();
            r3_par_slot_info(par, i, &mut nh, &mut strm, &mut addr);
            total += nh;
        }
        let mut raw: *mut c_void = ptr::null_mut();
        let st = r3_host_alloc(
            r3_host_mcxt_current(),
            (total.max(1) as usize) * size_of::<CSiftParHit>(),
            false,
            true,
            &mut raw,
            eb,
        );
        if st != SiftStatus::Ok {
            return st;
        }
        let all = raw.cast::<CSiftParHit>();
        let mut off: i64 = 0;
        for i in 0..natt {
            let mut nh: i64 = 0;
            let mut strm = false;
            let mut addr: *const CSiftParHit = ptr::null();
            r3_par_slot_info(par, i, &mut nh, &mut strm, &mut addr);
            if nh > 0 {
                ptr::copy_nonoverlapping(addr, all.add(off as usize), nh as usize);
                off += nh;
            }
        }
        *n_out = off;
        *hits_out = all;
        SiftStatus::Ok
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_collect(par: *mut CSiftPar, n: *mut i64) -> *mut CSiftParHit {
    let mut hits: *mut CSiftParHit = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe { par_collect_status(par, n, &mut hits, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    hits
}

pub(crate) unsafe fn par_stream_finish_status(
    par: *mut CSiftPar,
    next: SiftParNextCb,
    arg: *mut c_void,
    emitter_out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: non-emitter workers stream bounded hit chunks through DSA to the emitter.
    unsafe {
        if (*par).slot == LATE {
            *emitter_out = false;
            return SiftStatus::Ok;
        }
        let last = r3_par_finish_raw(par, true);
        if last {
            *emitter_out = true;
            return SiftStatus::Ok;
        }
        let mut buf: *mut CSiftParHit = ptr::null_mut();
        let st = r3_par_stream_alloc_slot_try(
            par,
            SIFT_PAR_STREAM_CHUNK * size_of::<CSiftParHit>(),
            &mut buf,
            eb,
        );
        if st != SiftStatus::Ok {
            return st;
        }
        let sh = (*par).sh;
        let slot = (*par).slot;
        loop {
            if r3_par_stream_is_done(sh) {
                r3_par_stream_mark_eof(sh, slot);
                break;
            }
            let mut n: c_int = 0;
            let nst =
                r3_par_call_next_try(next, arg, buf, SIFT_PAR_STREAM_CHUNK as c_int, &mut n, eb);
            if nst != SiftStatus::Ok {
                r3_par_stream_mark_eof(sh, slot);
                return nst;
            }
            if !r3_par_stream_publish_chunk(sh, slot, n) || n == 0 {
                break;
            }
            r3_par_stream_wait_consumed(sh, slot);
        }
        *emitter_out = false;
        SiftStatus::Ok
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_stream_finish(
    par: *mut CSiftPar,
    next: SiftParNextCb,
    arg: *mut c_void,
) -> bool {
    let mut emitter = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to status helper.
    let st = unsafe { par_stream_finish_status(par, next, arg, &mut emitter, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
    emitter
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_needs_stream(par: *const CSiftPar, max_hits: i64) -> bool {
    // SAFETY: checks whether any slot is streaming or total published hits exceed `max_hits`.
    unsafe {
        let natt = r3_par_nattached((*par).sh);
        let mut total: i64 = 0;
        for i in 0..natt {
            let mut nh: i64 = 0;
            let mut strm = false;
            let mut addr: *const CSiftParHit = ptr::null();
            r3_par_slot_info(par, i, &mut nh, &mut strm, &mut addr);
            if strm {
                return true;
            }
            total += nh;
        }
        total > max_hits
    }
}

struct ParMergeSrc {
    kind: u8,
    slot: c_int,
    buf: *const CSiftParHit,
    pos: i64,
    n: i64,
}

unsafe fn par_src_refill(
    par: *mut CSiftPar,
    src: &mut ParMergeSrc,
    self_next: SiftParNextCb,
    self_arg: *mut c_void,
    self_buf: *mut CSiftParHit,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if src.pos < src.n {
        return Ok(true);
    }
    if src.kind == 0 {
        let mut n: c_int = 0;
        // SAFETY: invokes local producer callback.
        let st = unsafe {
            r3_par_call_next_try(
                self_next,
                self_arg,
                self_buf,
                SIFT_PAR_STREAM_CHUNK as c_int,
                &mut n,
                eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        src.n = i64::from(n);
        src.buf = self_buf;
        src.pos = 0;
        return Ok(src.n > 0);
    }
    if src.kind == 2 {
        return Ok(false);
    }
    // SAFETY: marks previous chunk consumed and waits for next chunk from worker slot.
    unsafe {
        if src.n > 0 {
            r3_par_stream_consume_chunk((*par).sh, src.slot);
            src.n = 0;
        }
        let mut buf: *const CSiftParHit = ptr::null();
        let mut n: i64 = 0;
        if !r3_par_stream_wait_ready(par, src.slot, &mut buf, &mut n) {
            return Ok(false);
        }
        src.buf = buf;
        src.n = n;
        src.pos = 0;
        Ok(n > 0)
    }
}

unsafe fn heap_sift_down(heap: &mut [usize], mut i: usize, srcs: &[ParMergeSrc]) {
    let n = heap.len();
    loop {
        let l = 2 * i + 1;
        if l >= n {
            break;
        }
        let r = l + 1;
        let mut best = l;
        if r < n {
            // SAFETY: all active heap sources have `pos < n` and valid `buf`.
            let (hr, hl) = unsafe {
                (
                    &*srcs[heap[r]].buf.add(srcs[heap[r]].pos as usize),
                    &*srcs[heap[l]].buf.add(srcs[heap[l]].pos as usize),
                )
            };
            if par_hit_before(hr, hl) {
                best = r;
            }
        }
        // SAFETY: `i` and `best` have valid front hits.
        let (hb, hi) = unsafe {
            (
                &*srcs[heap[best]].buf.add(srcs[heap[best]].pos as usize),
                &*srcs[heap[i]].buf.add(srcs[heap[i]].pos as usize),
            )
        };
        if !par_hit_before(hb, hi) {
            break;
        }
        heap.swap(i, best);
        i = best;
    }
}

pub(crate) unsafe fn par_merge_stream_status(
    par: *mut CSiftPar,
    self_next: SiftParNextCb,
    self_arg: *mut c_void,
    emit: SiftParEmitCb,
    emit_arg: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: k-way heap merge across streaming and published slots.
    unsafe {
        let natt = r3_par_nattached((*par).sh).max(0) as usize;
        let mut self_buf_raw: *mut c_void = ptr::null_mut();
        if self_next.is_some() {
            let st = r3_host_alloc(
                r3_host_mcxt_current(),
                SIFT_PAR_STREAM_CHUNK * size_of::<CSiftParHit>(),
                false,
                false,
                &mut self_buf_raw,
                eb,
            );
            if st != SiftStatus::Ok {
                return st;
            }
        }
        let self_buf = self_buf_raw.cast::<CSiftParHit>();
        let mut srcs: Vec<ParMergeSrc> = Vec::with_capacity(natt);
        let mut heap: Vec<usize> = Vec::with_capacity(natt);
        let mut status = SiftStatus::Ok;
        for i in 0..natt {
            let mut nh: i64 = 0;
            let mut strm = false;
            let mut addr: *const CSiftParHit = ptr::null();
            r3_par_slot_info(par, i as c_int, &mut nh, &mut strm, &mut addr);
            let mut src = if (i as c_int) == (*par).slot && self_next.is_some() {
                ParMergeSrc {
                    kind: 0,
                    slot: i as c_int,
                    buf: ptr::null(),
                    pos: 0,
                    n: 0,
                }
            } else if strm {
                ParMergeSrc {
                    kind: 1,
                    slot: i as c_int,
                    buf: ptr::null(),
                    pos: 0,
                    n: 0,
                }
            } else {
                ParMergeSrc {
                    kind: 2,
                    slot: i as c_int,
                    buf: if nh > 0 { addr } else { ptr::null() },
                    pos: 0,
                    n: nh,
                }
            };
            match par_src_refill(par, &mut src, self_next, self_arg, self_buf, eb) {
                Ok(true) => {
                    srcs.push(src);
                    heap.push(i);
                }
                Ok(false) => srcs.push(src),
                Err(st) => {
                    status = st;
                    break;
                }
            }
        }
        if status == SiftStatus::Ok {
            let mut idx = heap.len() / 2;
            while idx > 0 {
                idx -= 1;
                heap_sift_down(&mut heap, idx, &srcs);
            }
            while !heap.is_empty() {
                let top = heap[0];
                let h = *srcs[top].buf.add(srcs[top].pos as usize);
                srcs[top].pos += 1;
                let mut keep = false;
                let est = r3_par_call_emit_try(emit, emit_arg, &h, &mut keep, eb);
                if est != SiftStatus::Ok {
                    status = est;
                    break;
                }
                if !keep {
                    break;
                }
                match par_src_refill(par, &mut srcs[top], self_next, self_arg, self_buf, eb) {
                    Ok(true) => heap_sift_down(&mut heap, 0, &srcs),
                    Ok(false) => {
                        let last = heap.pop().unwrap_or(0);
                        if !heap.is_empty() {
                            heap[0] = last;
                            heap_sift_down(&mut heap, 0, &srcs);
                        }
                    }
                    Err(st) => {
                        status = st;
                        break;
                    }
                }
            }
        }
        r3_par_stream_set_done((*par).sh);
        if !self_buf_raw.is_null() {
            r3_host_pfree(self_buf_raw);
        }
        status
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_merge_stream(
    par: *mut CSiftPar,
    self_next: SiftParNextCb,
    self_arg: *mut c_void,
    emit: SiftParEmitCb,
    emit_arg: *mut c_void,
) {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to zero-Drop-on-exit status helper.
    let st = unsafe { par_merge_stream_status(par, self_next, self_arg, emit, emit_arg, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_r3(st, &eb) };
}
