//! Rust replacements for `plan_agg2_shells.c` and `plan_agg2_spill_shells.c`:
//! Hybrid B-agg drivers, ASOF join stream driver, Star dim/probe/intersect shells,
//! Grace hash join shells, Star radix shells, and Unnest `jsonb_array_elements_text`
//! / array-length AST rewrites.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::hooks::pg_alloc_in;
use crate::plan::abi::star::{
    CSiftStarProbe, CSiftStarPush, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS, SSP_NONE,
};
use crate::plan::join::asof::{
    CSiftAsofHit, CSiftAsofSpec, CSiftAsofStream, SIFT_ASOF_ACT_DONE, SIFT_ASOF_ACT_ERR_DIM_ORDER,
    SIFT_ASOF_ACT_ERR_FACT_ORDER, SIFT_ASOF_ACT_NEED_RETAIN, sift_rs_asof_probe_begin,
    sift_rs_asof_probe_step,
};
use crate::plan::join::grace::GraceJoinHandle;
use crate::plan::star::exec::{sift_rs_star_dim_finish, sift_rs_star_dim_free_buffers};
use crate::plan::star::intersect::{
    CSiftStarIntersectOut, CSiftStarXDimMeta, sift_rs_star_intersect_empty,
    sift_rs_star_intersect_pushes,
};
use crate::plan::star::probe_batch::sift_rs_star_probe;
use sift_pg_agg_abi::acc_par_wordsink::SAGG_SRC_ATTR;
use sift_pg_agg_abi::agg::CSiftAggXDim;
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_base::pg::frame::pg_rs_call;

use crate::plan::bridge::pg_common::planner_pg::Request;
use crate::plan::bridge::pg_common::{err_internal, planner_pg};

pub const F_ARRAY_LENGTH: u32 = 2176;
pub const F_CARDINALITY: u32 = 3179;
#[allow(unused_imports)]
pub use crate::abi::consts::INDEX_MAX_KEYS;
#[allow(unused_imports)]
pub use crate::abi::consts::SAGG_E_ELEMS_TEXT;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_AGG_JHELD_VATT;
pub use crate::plan::consts::SAGG_E_UNNEST;
pub use crate::plan::consts::SIFT_AGG_JVIRT_SPAN;

pub use crate::plan::star::run::CSiftStarIntersectIn;

/// Mirror of private `SiftGraceJoin` (`src/agg/join/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGraceJoin {
    pub rs: *mut GraceJoinHandle,
    pub owned: *mut c_void,
    pub match_fn: *const c_void,
    pub match_ctx: *mut c_void,
}

pub use sift_pg_agg_exec::unnest::leaf::CSiftAggLeaves;

pub use crate::plan::abi::join::CSiftAggElemRte;

pub use sift_pg_agg_exec::abi::spec::CSiftAggXElem;

/* ---- Direct Rust spill / gj_bits / numeric-wire leaf helpers (replaces host_spill externs) ---- */

pub unsafe fn spill_create(
    cx: *mut HostMemCtx,
    nparts: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = planner_pg::SpillCreate {
        value0: u64::from(nparts),
        ..Default::default()
    };
    a.arg0 = cx.cast();
    let st = unsafe { a.call(err) };
    // SAFETY: caller guarantees `out` is null or writable.
    if let Some(slot) = unsafe { out.as_mut() } {
        *slot = if st.is_ok() {
            a.value0 as usize as *mut c_void
        } else {
            ptr::null_mut()
        };
    }
    st
}

pub unsafe fn spill_put(
    s: *mut c_void,
    part: u32,
    tag: u64,
    bytes: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = planner_pg::SpillPut::default();

    a.arg0 = s;
    a.arg1 = bytes.cast_mut().cast();
    a.value0 = u64::from(part);
    a.value1 = tag;
    a.value2 = u64::from(len);
    unsafe { a.call(err) }
}

pub unsafe fn spill_rewind(s: *mut c_void, part: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = planner_pg::SpillRewind::default();

    a.arg0 = s;
    a.value0 = u64::from(part);
    unsafe { a.call(err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn spill_get(
    s: *mut c_void,
    part: u32,
    tag: *mut u64,
    buf: *mut *mut u8,
    cap: *mut u32,
    len: *mut u32,
    got: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = planner_pg::SpillGet {
        arg0: s,
        arg1: tag.cast(),
        arg2: buf.cast(),
        arg3: cap.cast(),
        arg4: len.cast(),
        value0: u64::from(part),
        ..Default::default()
    };
    let st = unsafe { a.call(err) };
    if !got.is_null() {
        // SAFETY: `got` is writable.
        unsafe { *got = st.is_ok() && a.value0 != 0 };
    }
    st
}

pub unsafe fn spill_drop(s: *mut c_void, part: u32) {
    let mut a = planner_pg::SpillDrop::default();
    let mut eb = SiftErrBuf::zeroed();

    a.arg0 = s;
    a.value0 = u64::from(part);
    // SAFETY: best-effort cleanup inside `SIFT_HOST_TRY`.
    let _ = unsafe { a.call(&mut eb) };
}

pub unsafe fn spill_free(s: *mut c_void) {
    let mut a = planner_pg::SpillFree::default();
    let mut eb = SiftErrBuf::zeroed();

    a.arg0 = s;
    // SAFETY: best-effort cleanup inside `SIFT_HOST_TRY`.
    let _ = unsafe { a.call(&mut eb) };
}

pub unsafe fn gj_bits_open(
    cx: *mut HostMemCtx,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = planner_pg::GjBitsOpen::default();

    a.arg0 = cx.cast();
    let st = unsafe { a.call(err) };
    if !out.is_null() {
        // SAFETY: `out` is writable.
        unsafe {
            *out = if st.is_ok() {
                a.value0 as usize as *mut c_void
            } else {
                ptr::null_mut()
            }
        };
    }
    st
}

pub unsafe fn gj_bits_get(
    b: *mut c_void,
    ord: u64,
    val: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = planner_pg::GjBitsGet::default();

    a.arg0 = b;
    a.value0 = ord;
    let st = unsafe { a.call(err) };
    if !val.is_null() {
        // SAFETY: `val` is writable.
        unsafe { *val = st.is_ok() && a.value0 != 0 };
    }
    st
}

pub unsafe fn gj_bits_set(b: *mut c_void, ord: u64, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = planner_pg::GjBitsSet::default();

    a.arg0 = b;
    a.value0 = ord;
    unsafe { a.call(err) }
}

pub unsafe fn gj_bits_close(b: *mut c_void) {
    let mut a = planner_pg::GjBitsClose::default();
    let mut eb = SiftErrBuf::zeroed();

    a.arg0 = b;
    // SAFETY: best-effort cleanup inside `SIFT_HOST_TRY`.
    let _ = unsafe { a.call(&mut eb) };
}

pub unsafe fn probe_numeric_wire(
    v: *const c_void,
    r: u32,
    is_nan: bool,
    p_out: *mut *const c_char,
    len_out: *mut u32,
    wire_out: *mut *mut c_void,
) -> bool {
    let mut a = planner_pg::AggNumericNan::default();
    let mut eb = SiftErrBuf::zeroed();
    a.arg0 = v.cast_mut();
    a.value0 = u64::from(r);
    a.value1 = u64::from(is_nan);
    let ok = unsafe { a.call(&mut eb) }.is_ok();
    // SAFETY: caller provides writable out pointers.
    unsafe {
        *wire_out = if ok { a.arg1 } else { ptr::null_mut() };
        *p_out = if ok { a.arg2.cast() } else { ptr::null() };
        *len_out = if ok { a.value2 as u32 } else { 0 };
    }
    ok
}

/* ---- Hybrid B-Agg drivers ---- */

pub fn hybrid_b_loop(
    run: *mut c_void,
    chunk_sub: i64,
    src_fn: *const c_void,
    src_arg: *mut c_void,
    reads_score: bool,
    fold: *const c_void,
    fold_arg: *mut c_void,
) -> Result<u64, SiftError> {
    let mut chunks = 0u64;
    loop {
        let mut a = planner_pg::HybridChunk::default();
        a.variant = chunk_sub;
        a.arg0 = run;
        a.arg1 = src_fn.cast_mut();
        a.arg2 = src_arg;
        a.value0 = u64::from(reads_score);
        a.execute()?;
        if a.value0 == 0 {
            break;
        }
        let mut e = planner_pg::HybridBEmit::default();

        e.arg0 = run;
        e.arg1 = fold.cast_mut();
        e.arg2 = fold_arg;
        e.execute()?;
        chunks += 1;
    }
    Ok(chunks)
}

pub unsafe extern "C" fn sift_hybrid_agg_b(
    run: *mut c_void,
    hits: *const c_void,
    hits_arg: *mut c_void,
    reads_score: bool,
    fold: *const c_void,
    fold_arg: *mut c_void,
) -> u64 {
    let mut out = 0u64;
    crate::plan::bridge::pg_common::pg_call(|| {
        out = hybrid_b_loop(run, 0, hits, hits_arg, reads_score, fold, fold_arg)?;
        Ok(())
    });
    out
}

pub unsafe extern "C" fn sift_hybrid_agg_b_pages(
    run: *mut c_void,
    pages: *const c_void,
    pages_arg: *mut c_void,
    fold: *const c_void,
    fold_arg: *mut c_void,
) -> u64 {
    let mut out = 0u64;
    crate::plan::bridge::pg_common::pg_call(|| {
        out = hybrid_b_loop(run, 1, pages, pages_arg, false, fold, fold_arg)?;
        Ok(())
    });
    out
}

/* ---- ASOF join stream driver ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_asof_open(
    cx: *mut c_void,
    spec: CSiftAsofSpec,
    next: *const c_void,
    retain: *const c_void,
    ctx: *mut c_void,
) -> *mut CSiftAsofStream {
    let mut out = ptr::null_mut();
    crate::plan::bridge::pg_common::pg_call(|| {
        let s =
            pg_alloc_in(cx.cast(), size_of::<CSiftAsofStream>(), true)?.cast::<CSiftAsofStream>();
        // SAFETY: `s` is freshly zero-allocated in `cx`.
        unsafe {
            (*s).spec = spec;
            (*s).next = next;
            (*s).retain = retain;
            (*s).ctx = ctx;
        }
        out = s;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_asof_probe(
    s: *mut CSiftAsofStream,
    key: i64,
    key_null: bool,
    ts: i64,
    ts_null: bool,
) -> CSiftAsofHit {
    let mut hit = CSiftAsofHit::default();
    crate::plan::bridge::pg_common::pg_call(|| {
        // SAFETY: `s` and `&mut hit` are valid.
        let act = unsafe { sift_rs_asof_probe_begin(s, key, key_null, ts, ts_null, &mut hit) };
        if act == SIFT_ASOF_ACT_ERR_FACT_ORDER {
            return Err(err_internal(
                "asof join: the fact rows are not in the order of (k, ts); use sift_asof_match_arrays",
            ));
        }
        if act == SIFT_ASOF_ACT_DONE {
            return Ok(());
        }
        loop {
            let mut retain_tag = 0u64;
            // SAFETY: `s`, `&mut hit`, and `&mut retain_tag` are valid.
            let step = unsafe { sift_rs_asof_probe_step(s, key, ts, &mut hit, &mut retain_tag) };
            if step == SIFT_ASOF_ACT_DONE {
                return Ok(());
            }
            if step == SIFT_ASOF_ACT_ERR_DIM_ORDER {
                return Err(err_internal(
                    "asof join: the dim rows are not in the order of (k, ts)",
                ));
            }
            if step == SIFT_ASOF_ACT_NEED_RETAIN {
                let mut a = planner_pg::SiftAsofRetain::default();

                // SAFETY: `s` is valid.
                unsafe {
                    a.arg0 = (*s).retain.cast_mut();
                    a.arg1 = (*s).ctx;
                }
                a.value0 = retain_tag;
                a.execute()?;
                continue;
            }
            let mut a = planner_pg::SiftAsofNext::default();

            // SAFETY: `s` is valid.
            unsafe {
                a.arg0 = (*s).next.cast_mut();
                a.arg1 = (*s).ctx;
                a.arg2 = (&raw mut (*s).b).cast();
            }
            a.execute()?;
            // SAFETY: `s` is valid.
            unsafe {
                if a.value0 == 0 {
                    (*s).eof = true;
                    (*s).b.n = 0;
                }
                (*s).pos = 0;
            }
        }
    });
    hit
}

pub unsafe extern "C" fn sift_asof_close(s: *mut CSiftAsofStream) {
    // SAFETY: `s` was allocated in PG MemoryContext.
    unsafe { sift_host_free(s) };
}

/* ---- Star join engine shells ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_dim_finish(d: *mut CSiftStarDim) {
    // SAFETY: `pg_rs_call` catches non-Ok status and raises in PG.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_star_dim_finish(d, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_dim_free(d: *mut CSiftStarDim) {
    // SAFETY: `d` is valid.
    let lazy = unsafe { (*d).lazy };
    if !lazy.is_null() {
        // SAFETY: no Drop locals live across `pg_rs_call`.
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                let mut a = planner_pg::StarLazyClose::default();

                a.arg0 = lazy;
                a.call(eb)
            });
            (*d).lazy = ptr::null_mut();
        }
    }
    // SAFETY: `d` is valid.
    unsafe { sift_rs_star_dim_free_buffers(d) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_probe(
    d: *const CSiftStarDim,
    p: *const CSiftStarProbe,
    match_out: *mut u32,
) -> u32 {
    // SAFETY: `d` is valid.
    if !unsafe { (*d).lazy }.is_null() {
        let mut n = 0u32;
        // SAFETY: no Drop locals live across `pg_rs_call`.
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                let mut a = planner_pg::StarLazyProbe::default();

                a.arg0 = d.cast_mut().cast();
                a.arg1 = p.cast_mut().cast();
                a.arg2 = match_out.cast();
                let st = a.call(eb);
                if st.is_ok() {
                    n = a.value0 as u32;
                }
                st
            });
        }
        return n;
    }
    // SAFETY: `d`, `p`, `match_out` are valid.
    unsafe { sift_rs_star_probe(d, p, match_out) }
}

pub unsafe fn extract_xdim_meta(
    in_p: *const CSiftStarIntersectIn,
    meta: &mut [CSiftStarXDimMeta; SIFT_STAR_MAX_DIMS],
    has_found: &mut [bool; SIFT_STAR_MAX_DIMS],
) -> c_int {
    // SAFETY: `in_p` and `(*in_p).x` are valid.
    let (x, found) = unsafe { (&*(*in_p).x, (*in_p).found) };
    let ndims = (x.ndims as usize).min(SIFT_STAR_MAX_DIMS);
    for d in 0..ndims {
        let xd = &x.dim[d];
        // SAFETY: `found` has `ndims` entries.
        has_found[d] = !unsafe { *found.add(d) }.is_null();
        meta[d].mode = xd.mode;
        meta[d].nkeys = xd.nkeys;
        let nk = (xd.nkeys as usize).min(SIFT_STAR_MAX_KEYS);
        for k in 0..nk {
            meta[d].kx[k] = xd.kx[k];
            meta[d].fsrc[k] = xd.fsrc[k];
            meta[d].fatt[k] = xd.fatt[k];
            meta[d].fdim[k] = xd.fdim[k];
            meta[d].fslot[k] = xd.fslot[k];
            meta[d].ftype[k] = xd.ftype[k];
            meta[d].ktype[k] = xd.ktype[k];
        }
    }
    ndims as c_int
}

pub unsafe fn collect_xdim_meta(
    in_p: *const CSiftStarIntersectIn,
) -> (
    c_int,
    [CSiftStarXDimMeta; SIFT_STAR_MAX_DIMS],
    [bool; SIFT_STAR_MAX_DIMS],
) {
    let mut meta = [CSiftStarXDimMeta {
        mode: 0,
        nkeys: 0,
        kx: [0; SIFT_STAR_MAX_KEYS],
        fsrc: [0; SIFT_STAR_MAX_KEYS],
        fatt: [0; SIFT_STAR_MAX_KEYS],
        fdim: [0; SIFT_STAR_MAX_KEYS],
        fslot: [0; SIFT_STAR_MAX_KEYS],
        ftype: [0; SIFT_STAR_MAX_KEYS],
        ktype: [0; SIFT_STAR_MAX_KEYS],
    }; SIFT_STAR_MAX_DIMS];
    let mut has_found = [false; SIFT_STAR_MAX_DIMS];
    // SAFETY: `in_p` is valid.
    let ndims = unsafe { extract_xdim_meta(in_p, &mut meta, &mut has_found) };
    (ndims, meta, has_found)
}

pub unsafe extern "C" fn sift_star_intersect_empty(in_p: *const CSiftStarIntersectIn) -> bool {
    // SAFETY: `in_p` is valid.
    let (ndims, meta, has_found) = unsafe { collect_xdim_meta(in_p) };
    // SAFETY: `in_p` fields are valid for `ndims`.
    unsafe {
        let inp = &*in_p;
        sift_rs_star_intersect_empty(
            ndims,
            meta.as_ptr(),
            inp.dim,
            inp.have,
            inp.pushes,
            has_found.as_ptr(),
            inp.budget,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_star_intersect_pushes(
    in_p: *const CSiftStarIntersectIn,
    src: u32,
    fit: bool,
    slot: *mut c_int,
    xdim: *mut *const CSiftAggXDim,
    dim: *mut *const CSiftStarDim,
    key: *mut c_int,
    push: *mut CSiftStarPush,
) -> c_int {
    let mut count = 0;
    crate::plan::bridge::pg_common::pg_call(|| {
        // SAFETY: `in_p` is valid.
        let (ndims, meta, has_found) = unsafe { collect_xdim_meta(in_p) };
        // SAFETY: `CSiftStarIntersectOut` is POD.
        let mut raw: [CSiftStarIntersectOut; SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS] =
            unsafe { core::mem::zeroed() };
        // SAFETY: `in_p` is valid.
        let inp = unsafe { &*in_p };
        // SAFETY: buffers are properly sized.
        let nraw = unsafe {
            sift_rs_star_intersect_pushes(
                ndims,
                meta.as_ptr(),
                inp.dim,
                inp.have,
                inp.pushes,
                has_found.as_ptr(),
                inp.budget,
                src,
                fit,
                raw.as_mut_ptr(),
            )
        };
        let mut n = 0usize;
        for item in raw.iter().take(nraw.max(0) as usize) {
            let di = item.dim_idx as usize;
            let k = item.key_idx as usize;
            // SAFETY: `di < ndims`.
            let xd = unsafe { &(*inp.x).dim[di] };
            // SAFETY: `di < ndims`.
            let dm = unsafe { inp.dim.add(di) };
            let mut out_p = item.push;
            if fit {
                let mut a = planner_pg::FitPush::default();
                a.variant = if item.used { 4 } else { 5 };
                a.number1 = item.key_idx as i64;
                a.arg0 = (xd as *const CSiftAggXDim).cast_mut().cast();
                a.arg1 = dm.cast_mut().cast();
                if item.used {
                    a.arg2 = (&raw const item.push).cast_mut().cast();
                    a.arg3 = (&raw mut out_p).cast();
                } else {
                    a.arg2 = (&raw mut out_p).cast();
                }
                a.execute()?;
                if a.value0 == 0 {
                    continue;
                }
            } else if out_p.kind == SSP_NONE {
                continue;
            }
            // SAFETY: caller provides output arrays of sufficient size.
            unsafe {
                *slot.add(n) = if src == SAGG_SRC_ATTR {
                    xd.fatt[k]
                } else {
                    xd.fslot[k]
                };
                if !xdim.is_null() {
                    *xdim.add(n) = xd;
                }
                *dim.add(n) = dm;
                *key.add(n) = item.key_idx;
                *push.add(n) = out_p;
            }
            n += 1;
        }
        count = n as c_int;
        Ok(())
    });
    count
}

pub use crate::plan::bridge::shells_spill::*;
