//! Rust parallel BM25 IPC orchestration replacing `src/host_pg/bm25_host_par.c`.
//!
//! Uses only flat SpinLock / ConditionVariable / DSA / SiftAtomicBound leaf
//! primitives via `sift_bm25_host_op(50, ...)`, keeping all shared-state layout,
//! slot state transitions, and CV sleep loops in Rust.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};

use super::{call_op, call_op_ok};
use crate::r3_bm25_ffi::par_api::{CSiftPar, SiftParEmitCb, SiftParNextCb};
use crate::r3_bm25_ffi::rank_abi::CSiftParHit;

const PAR_LATE: c_int = -1;
const SIFT_PAR_FILTER_NONE: u32 = 0;
const SIFT_PAR_FILTER_READY: u32 = 2;

#[repr(C)]
#[derive(Copy, Clone)]
struct ParPlanHead {
    nplanned: c_int,
    nslots: c_int,
    nsb: u32,
    morsel: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct ParMutexTail {
    nattached: c_int,
    nfinished: c_int,
    emitter_taken: bool,
    wbuf_taken: bool,
    stream_done: bool,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct ParUnitsPair {
    units: u64,
    units_n: i64,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct ParBindPair {
    bind: u64,
    bind_len: usize,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct ParSlot {
    hits: u64,
    nhits: i64,
    streaming: bool,
    ready: bool,
    eof: bool,
}

struct ParLayout {
    slot_off: usize,
    slot_size: usize,
    filter_bm_off: usize,
    nattached_off: usize,
    units_off: usize,
    bind_off: usize,
    next: *mut c_void,
    theta: *mut c_void,
    filter_state: *mut c_void,
    filter_cv: *mut c_void,
    mutex: *mut c_void,
    stream_cv: *mut c_void,
    units_state: *mut c_void,
    units_cv: *mut c_void,
}

#[inline]
unsafe fn par_layout(sh: *mut c_void) -> ParLayout {
    let c = unsafe { call_op_ok(50, 0, |c| c.p[0] = sh) };
    ParLayout {
        slot_off: c.u[0] as usize,
        slot_size: c.u[1] as usize,
        filter_bm_off: c.u[2] as usize,
        nattached_off: c.u[3] as usize,
        units_off: c.u[4] as usize,
        bind_off: c.u[5] as usize,
        next: c.p[0],
        theta: c.p[1],
        filter_state: c.p[2],
        filter_cv: c.p[3],
        mutex: c.p[4],
        stream_cv: c.p[5],
        units_state: c.p[6],
        units_cv: c.p[7],
    }
}

#[inline]
unsafe fn spin_op(lock: *mut c_void, sub: i64) {
    let _ = unsafe {
        call_op_ok(50, 1, |c| {
            c.p[0] = lock;
            c.i[1] = sub;
        })
    };
}

#[inline]
unsafe fn dsa_alloc_try(
    area: *mut c_void,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> Result<(u64, *mut c_void), SiftStatus> {
    let (st, c) = unsafe {
        call_op(
            50,
            2,
            |c| {
                c.p[0] = area;
                c.i[1] = 0;
                c.u[0] = bytes as u64;
            },
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok((c.u[1], c.p[1]))
}

#[inline]
unsafe fn dsa_addr(area: *mut c_void, dp: u64) -> *mut c_void {
    if dp == 0 {
        return ptr::null_mut();
    }
    unsafe {
        call_op_ok(50, 2, |c| {
            c.p[0] = area;
            c.i[1] = 1;
            c.u[0] = dp;
        })
    }
    .p[1]
}

#[inline]
unsafe fn dsa_free(area: *mut c_void, dp: u64) {
    if dp != 0 {
        let _ = unsafe {
            call_op_ok(50, 2, |c| {
                c.p[0] = area;
                c.i[1] = 2;
                c.u[0] = dp;
            })
        };
    }
}

#[inline]
unsafe fn par_slot_ptr(sh: *mut c_void, lay: &ParLayout, idx: c_int) -> *mut ParSlot {
    unsafe {
        sh.cast::<u8>()
            .add(lay.slot_off + (idx as usize) * lay.slot_size)
            .cast::<ParSlot>()
    }
}

#[inline]
unsafe fn par_tail_ptr(sh: *mut c_void, lay: &ParLayout) -> *mut ParMutexTail {
    unsafe { sh.cast::<u8>().add(lay.nattached_off).cast() }
}

#[inline]
unsafe fn par_units_ptr(sh: *mut c_void, lay: &ParLayout) -> *mut ParUnitsPair {
    unsafe { sh.cast::<u8>().add(lay.units_off).cast() }
}

#[inline]
unsafe fn par_bind_ptr(sh: *mut c_void, lay: &ParLayout) -> *mut ParBindPair {
    unsafe { sh.cast::<u8>().add(lay.bind_off).cast() }
}

#[inline]
unsafe fn par_filter_bm_ptr(sh: *mut c_void, lay: &ParLayout) -> *mut u64 {
    unsafe { sh.cast::<u8>().add(lay.filter_bm_off).cast() }
}

pub(crate) unsafe fn r3_par_slot_layout(offset_out: *mut usize, size_out: *mut usize) {
    let lay = unsafe { par_layout(ptr::null_mut()) };
    unsafe {
        *offset_out = lay.slot_off;
        *size_out = lay.slot_size;
    }
}

pub(crate) unsafe fn r3_par_init_raw(sh: *mut c_void, nworkers: c_int, nsb: u32, morsel: u32) {
    let lay = unsafe { par_layout(sh) };
    let nslots = nworkers + 1;
    unsafe {
        let head = sh.cast::<ParPlanHead>();
        (*head).nplanned = nslots;
        (*head).nslots = nslots;
        (*head).nsb = nsb;
        (*head).morsel = morsel;
        (*lay.next.cast::<AtomicU64>()).store(0, Ordering::Relaxed);
        let _ = call_op_ok(50, 3, |c| {
            c.p[0] = lay.theta;
            c.i[1] = 0;
            c.f[0] = f64::NEG_INFINITY;
        });
        (*lay.filter_state.cast::<AtomicU32>()).store(SIFT_PAR_FILTER_NONE, Ordering::Relaxed);
        spin_op(lay.filter_cv, 3);
        *par_filter_bm_ptr(sh, &lay) = 0;
        spin_op(lay.mutex, 0);
        *par_tail_ptr(sh, &lay) = ParMutexTail {
            nattached: 0,
            nfinished: 0,
            emitter_taken: false,
            wbuf_taken: false,
            stream_done: false,
        };
        spin_op(lay.stream_cv, 3);
        (*lay.units_state.cast::<AtomicU32>()).store(SIFT_PAR_FILTER_NONE, Ordering::Relaxed);
        spin_op(lay.units_cv, 3);
        *par_units_ptr(sh, &lay) = ParUnitsPair {
            units: 0,
            units_n: 0,
        };
        *par_bind_ptr(sh, &lay) = ParBindPair {
            bind: 0,
            bind_len: 0,
        };
        ptr::write_bytes(
            sh.cast::<u8>().add(lay.slot_off),
            0,
            (nslots as usize) * lay.slot_size,
        );
    }
}

pub(crate) unsafe fn r3_par_reinit_free(sh: *mut c_void, area: *mut c_void) {
    let lay = unsafe { par_layout(sh) };
    let nslots = unsafe { (*sh.cast::<ParPlanHead>()).nslots };
    unsafe {
        for i in 0..nslots {
            let dp = (*par_slot_ptr(sh, &lay, i)).hits;
            dsa_free(area, dp);
        }
        dsa_free(area, (*par_bind_ptr(sh, &lay)).bind);
        dsa_free(area, *par_filter_bm_ptr(sh, &lay));
        dsa_free(area, (*par_units_ptr(sh, &lay)).units);
    }
}

pub(crate) unsafe fn r3_par_set_bind_try(
    sh: *mut c_void,
    area: *mut c_void,
    data: *const c_void,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let lay = unsafe { par_layout(sh) };
    let (dp, addr) = match unsafe { dsa_alloc_try(area, len, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    unsafe {
        let bp = par_bind_ptr(sh, &lay);
        (*bp).bind = dp;
        (*bp).bind_len = len;
        if len > 0 {
            ptr::copy_nonoverlapping(data.cast::<u8>(), addr.cast::<u8>(), len);
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_par_get_bind_raw(
    par: *const CSiftPar,
    len_out: *mut usize,
) -> *const c_void {
    unsafe {
        let sh = (*par).sh;
        let lay = par_layout(sh);
        let bp = *par_bind_ptr(sh, &lay);
        *len_out = bp.bind_len;
        dsa_addr((*par).area, bp.bind)
    }
}

pub(crate) unsafe fn r3_par_attach_raw(par: *mut CSiftPar) -> c_int {
    unsafe {
        let sh = (*par).sh;
        let lay = par_layout(sh);
        let tail = par_tail_ptr(sh, &lay);
        spin_op(lay.mutex, 1);
        let slot = if (*tail).emitter_taken {
            PAR_LATE
        } else {
            let s = (*tail).nattached;
            (*tail).nattached += 1;
            s
        };
        spin_op(lay.mutex, 2);
        (*par).slot = slot;
        slot
    }
}

#[inline]
pub(crate) unsafe fn r3_par_nslots(sh: *const c_void) -> c_int {
    unsafe { (*sh.cast::<ParPlanHead>()).nslots }
}

#[inline]
pub(crate) unsafe fn r3_par_nplanned(sh: *const c_void) -> c_int {
    unsafe { (*sh.cast::<ParPlanHead>()).nplanned }
}

pub(crate) unsafe fn r3_par_range_ptrs(
    sh: *mut c_void,
    next_out: *mut *const c_void,
    morsel_out: *mut u32,
    nsb_out: *mut u32,
) {
    let lay = unsafe { par_layout(sh) };
    unsafe {
        let h = *sh.cast::<ParPlanHead>();
        *next_out = lay.next;
        *morsel_out = h.morsel;
        *nsb_out = h.nsb;
    }
}

pub(crate) unsafe fn r3_par_atomic_ptr(sh: *mut c_void, which: c_int) -> *const c_void {
    let lay = unsafe { par_layout(sh) };
    match which {
        0 => lay.next,
        1 => lay.units_state,
        _ => lay.filter_state,
    }
}

pub(crate) unsafe fn r3_par_theta_load(sh: *const c_void) -> f32 {
    let lay = unsafe { par_layout(sh.cast_mut()) };
    let c = unsafe {
        call_op_ok(50, 3, |c| {
            c.p[0] = lay.theta;
            c.i[1] = 1;
        })
    };
    c.f[0] as f32
}

pub(crate) unsafe fn r3_par_theta_raise(sh: *mut c_void, theta: f32) {
    let lay = unsafe { par_layout(sh) };
    let _ = unsafe {
        call_op_ok(50, 3, |c| {
            c.p[0] = lay.theta;
            c.i[1] = 2;
            c.f[0] = f64::from(theta);
        })
    };
}

pub(crate) unsafe fn r3_par_units_grow_try(
    par: *mut CSiftPar,
    ncur: i64,
    ncap: i64,
    width: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sh = unsafe { (*par).sh };
    let area = unsafe { (*par).area };
    let lay = unsafe { par_layout(sh) };
    let bytes = (ncap as usize).saturating_mul(width);
    let (dp, dst) = match unsafe { dsa_alloc_try(area, bytes, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    unsafe {
        let up = par_units_ptr(sh, &lay);
        let old = (*up).units;
        if old != 0 {
            if ncur > 0 {
                let src = dsa_addr(area, old);
                ptr::copy_nonoverlapping(
                    src.cast::<u8>(),
                    dst.cast::<u8>(),
                    (ncur as usize) * width,
                );
            }
            dsa_free(area, old);
        }
        (*up).units = dp;
        *out = dst;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_par_units_publish_raw(par: *mut CSiftPar, nunit: i64) {
    unsafe {
        let sh = (*par).sh;
        let lay = par_layout(sh);
        (*par_units_ptr(sh, &lay)).units_n = nunit;
        (*lay.units_state.cast::<AtomicU32>()).store(SIFT_PAR_FILTER_READY, Ordering::SeqCst);
        spin_op(lay.units_cv, 7);
    }
}

pub(crate) unsafe fn r3_par_units_attach_raw(
    par: *mut CSiftPar,
    nunit_out: *mut i64,
) -> *mut c_void {
    unsafe {
        let sh = (*par).sh;
        let lay = par_layout(sh);
        spin_op(lay.units_cv, 4);
        while (*lay.units_state.cast::<AtomicU32>()).load(Ordering::SeqCst) != SIFT_PAR_FILTER_READY
        {
            spin_op(lay.units_cv, 5);
        }
        spin_op(lay.units_cv, 6);
        let up = *par_units_ptr(sh, &lay);
        *nunit_out = up.units_n;
        if up.units_n > 0 {
            dsa_addr((*par).area, up.units)
        } else {
            ptr::null_mut()
        }
    }
}

pub(crate) unsafe fn r3_par_claim_wbuf_raw(par: *mut CSiftPar) -> bool {
    unsafe {
        let sh = (*par).sh;
        let lay = par_layout(sh);
        let tail = par_tail_ptr(sh, &lay);
        spin_op(lay.mutex, 1);
        let mine = !(*tail).wbuf_taken;
        (*tail).wbuf_taken = true;
        spin_op(lay.mutex, 2);
        mine
    }
}

pub(crate) unsafe fn r3_par_dsa_alloc_try(
    area: *mut c_void,
    bytes: usize,
    dp_out: *mut u64,
    addr_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { dsa_alloc_try(area, bytes, err) } {
        Ok((dp, addr)) => {
            unsafe {
                *dp_out = dp;
                *addr_out = addr;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_par_filter_publish_raw(par: *mut CSiftPar, dp: u64) {
    unsafe {
        let sh = (*par).sh;
        let lay = par_layout(sh);
        *par_filter_bm_ptr(sh, &lay) = dp;
        (*lay.filter_state.cast::<AtomicU32>()).store(SIFT_PAR_FILTER_READY, Ordering::SeqCst);
        spin_op(lay.filter_cv, 7);
    }
}

pub(crate) unsafe fn r3_par_filter_wait_raw(par: *mut CSiftPar) -> *const c_void {
    unsafe {
        let sh = (*par).sh;
        let lay = par_layout(sh);
        let st = &*lay.filter_state.cast::<AtomicU32>();
        spin_op(lay.filter_cv, 4);
        loop {
            if st.load(Ordering::SeqCst) == SIFT_PAR_FILTER_READY {
                break;
            }
            spin_op(lay.filter_cv, 5);
        }
        spin_op(lay.filter_cv, 6);
        dsa_addr((*par).area, *par_filter_bm_ptr(sh, &lay))
    }
}

pub(crate) unsafe fn r3_par_slot_publish_try(
    par: *mut CSiftPar,
    hits: *const CSiftParHit,
    n: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sh = (*par).sh;
        let lay = par_layout(sh);
        let slot = par_slot_ptr(sh, &lay, (*par).slot);
        if n > 0 {
            let bytes = (n as usize) * size_of::<CSiftParHit>();
            let (dp, addr) = match dsa_alloc_try((*par).area, bytes, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
            ptr::copy_nonoverlapping(hits.cast::<u8>(), addr.cast::<u8>(), bytes);
            (*slot).hits = dp;
        }
        (*slot).nhits = n;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_par_finish_raw(par: *mut CSiftPar, streaming: bool) -> bool {
    unsafe {
        let sh = (*par).sh;
        let lay = par_layout(sh);
        let tail = par_tail_ptr(sh, &lay);
        let slot = par_slot_ptr(sh, &lay, (*par).slot);
        spin_op(lay.mutex, 1);
        (*tail).nfinished += 1;
        let last = (*tail).nfinished == (*tail).nattached && !(*tail).emitter_taken;
        (*tail).emitter_taken |= last;
        if streaming {
            (*slot).streaming = !last;
            (*slot).ready = false;
            (*slot).eof = last;
        }
        spin_op(lay.mutex, 2);
        last
    }
}

pub(crate) unsafe fn r3_par_nattached(sh: *const c_void) -> c_int {
    unsafe {
        let lay = par_layout(sh.cast_mut());
        (*par_tail_ptr(sh.cast_mut(), &lay)).nattached
    }
}

pub(crate) unsafe fn r3_par_slot_info(
    par: *const CSiftPar,
    idx: c_int,
    nhits_out: *mut i64,
    streaming_out: *mut bool,
    addr_out: *mut *const CSiftParHit,
) {
    unsafe {
        let sh = (*par).sh;
        let lay = par_layout(sh);
        let sl = *par_slot_ptr(sh, &lay, idx);
        *nhits_out = sl.nhits;
        *streaming_out = sl.streaming;
        *addr_out = if sl.nhits > 0 && sl.hits != 0 {
            dsa_addr((*par).area, sl.hits).cast()
        } else {
            ptr::null()
        };
    }
}

pub(crate) unsafe fn r3_par_stream_alloc_slot_try(
    par: *mut CSiftPar,
    bytes: usize,
    addr_out: *mut *mut CSiftParHit,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sh = (*par).sh;
        let lay = par_layout(sh);
        let (dp, addr) = match dsa_alloc_try((*par).area, bytes, err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        (*par_slot_ptr(sh, &lay, (*par).slot)).hits = dp;
        *addr_out = addr.cast();
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_par_stream_is_done(sh: *mut c_void) -> bool {
    unsafe {
        let lay = par_layout(sh);
        spin_op(lay.mutex, 1);
        let done = (*par_tail_ptr(sh, &lay)).stream_done;
        spin_op(lay.mutex, 2);
        done
    }
}

pub(crate) unsafe fn r3_par_stream_mark_eof(sh: *mut c_void, slot_idx: c_int) {
    unsafe {
        let lay = par_layout(sh);
        let slot = par_slot_ptr(sh, &lay, slot_idx);
        spin_op(lay.mutex, 1);
        (*slot).eof = true;
        (*slot).ready = false;
        spin_op(lay.mutex, 2);
        spin_op(lay.stream_cv, 7);
    }
}

pub(crate) unsafe fn r3_par_stream_publish_chunk(
    sh: *mut c_void,
    slot_idx: c_int,
    n: c_int,
) -> bool {
    unsafe {
        let lay = par_layout(sh);
        let tail = par_tail_ptr(sh, &lay);
        let slot = par_slot_ptr(sh, &lay, slot_idx);
        spin_op(lay.mutex, 1);
        let done = (*tail).stream_done;
        if done {
            (*slot).eof = true;
            (*slot).ready = false;
        } else {
            (*slot).nhits = i64::from(n);
            (*slot).ready = n > 0;
            (*slot).eof = n == 0;
        }
        spin_op(lay.mutex, 2);
        spin_op(lay.stream_cv, 7);
        !done
    }
}

pub(crate) unsafe fn r3_par_stream_wait_consumed(sh: *mut c_void, slot_idx: c_int) {
    unsafe {
        let lay = par_layout(sh);
        let tail = par_tail_ptr(sh, &lay);
        let slot = par_slot_ptr(sh, &lay, slot_idx);
        spin_op(lay.stream_cv, 4);
        loop {
            spin_op(lay.mutex, 1);
            let done = !(*slot).ready || (*tail).stream_done;
            spin_op(lay.mutex, 2);
            if done {
                break;
            }
            spin_op(lay.stream_cv, 5);
        }
        spin_op(lay.stream_cv, 6);
    }
}

pub(crate) unsafe fn r3_par_stream_consume_chunk(sh: *mut c_void, slot_idx: c_int) {
    unsafe {
        let lay = par_layout(sh);
        let slot = par_slot_ptr(sh, &lay, slot_idx);
        spin_op(lay.mutex, 1);
        (*slot).ready = false;
        spin_op(lay.mutex, 2);
        spin_op(lay.stream_cv, 7);
    }
}

pub(crate) unsafe fn r3_par_stream_wait_ready(
    par: *mut CSiftPar,
    slot_idx: c_int,
    buf_out: *mut *const CSiftParHit,
    n_out: *mut i64,
) -> bool {
    unsafe {
        let sh = (*par).sh;
        let lay = par_layout(sh);
        let slot = par_slot_ptr(sh, &lay, slot_idx);
        spin_op(lay.stream_cv, 4);
        let ready = loop {
            spin_op(lay.mutex, 1);
            let r = (*slot).ready;
            let e = (*slot).eof;
            spin_op(lay.mutex, 2);
            if r || e {
                break r;
            }
            spin_op(lay.stream_cv, 5);
        };
        spin_op(lay.stream_cv, 6);
        if !ready {
            return false;
        }
        *buf_out = dsa_addr((*par).area, (*slot).hits).cast();
        *n_out = (*slot).nhits;
        true
    }
}

pub(crate) unsafe fn r3_par_stream_set_done(sh: *mut c_void) {
    unsafe {
        let lay = par_layout(sh);
        spin_op(lay.mutex, 1);
        (*par_tail_ptr(sh, &lay)).stream_done = true;
        spin_op(lay.mutex, 2);
        spin_op(lay.stream_cv, 7);
    }
}

pub(crate) unsafe fn r3_par_call_next_try(
    cb: SiftParNextCb,
    arg: *mut c_void,
    buf: *mut CSiftParHit,
    max: c_int,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let Some(f) = cb else {
        unsafe { *n_out = 0 };
        return SiftStatus::Ok;
    };
    let (st, c) = unsafe {
        super::host_call(
            50,
            4,
            &[f as *mut c_void, arg, buf.cast()],
            &[i64::from(max)],
            &[],
            &[],
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *n_out = c.i[2] as c_int };
    }
    st
}

pub(crate) unsafe fn r3_par_call_emit_try(
    cb: SiftParEmitCb,
    arg: *mut c_void,
    hit: *const CSiftParHit,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let Some(f) = cb else {
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    };
    unsafe {
        super::host_call_bool(
            50,
            5,
            &[f as *mut c_void, arg, hit.cast_mut().cast()],
            &[],
            &[],
            &[],
            ok_out,
            err,
        )
    }
}
