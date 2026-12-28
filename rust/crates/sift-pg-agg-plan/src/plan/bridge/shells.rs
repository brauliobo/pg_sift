use crate::c::sift_host_free;
use crate::hooks::pg_alloc_in;
use crate::plan::abi::star::{
    CSiftStarProbe, CSiftStarPush, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS, SSP_NONE,
};
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::pg::planner::Request;
use crate::plan::bridge::support::err_internal;
use crate::plan::join::asof::{
    CSiftAsofHit, CSiftAsofSpec, CSiftAsofStream, SIFT_ASOF_ACT_DONE, SIFT_ASOF_ACT_ERR_DIM_ORDER,
    SIFT_ASOF_ACT_ERR_FACT_ORDER, SIFT_ASOF_ACT_NEED_RETAIN, sift_rs_asof_probe_begin,
    sift_rs_asof_probe_step,
};
use crate::plan::join::grace::GraceJoinHandle;
use crate::plan::star::exec::{sift_rs_star_dim_finish, sift_rs_star_dim_free_buffers};
use crate::plan::star::intersect::{
    CSiftStarIntersectOut, CSiftStarXDimMeta, SiftRsStarIntersectPushesArgs,
    sift_rs_star_intersect_empty, sift_rs_star_intersect_pushes,
};
use crate::plan::star::probe_batch::sift_rs_star_probe;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::acc_par_wordsink::SAGG_SRC_ATTR;
use sift_pg_agg_abi::agg::CSiftAggXDim;
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_base::pg::frame::global as pg_global;
pub const F_ARRAY_LENGTH: u32 = 2176;
pub const F_CARDINALITY: u32 = 3179;
pub use crate::abi::consts::INDEX_MAX_KEYS;
pub use crate::abi::consts::SAGG_E_ELEMS_TEXT;
pub use crate::abi::consts::SIFT_AGG_JHELD_VATT;
pub use crate::plan::consts::{SAGG_E_UNNEST, SIFT_AGG_JVIRT_SPAN};
pub use crate::plan::star::run::CSiftStarIntersectIn;
/// Mirror of private `SiftGraceJoin` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGraceJoin {
    pub rs: *mut GraceJoinHandle,
    pub owned: *mut c_void,
    pub match_fn: *const c_void,
    pub match_ctx: *mut c_void,
}
pub use crate::plan::abi::join::CSiftAggElemRte;
pub use sift_pg_agg_exec::abi::spec::CSiftAggXElem;
pub use sift_pg_agg_exec::unnest::leaf::CSiftAggLeaves;
/* ---- Direct Rust spill / gj_bits / numeric-wire leaf helpers (replaces host_spill externs) ---- */
pub unsafe fn spill_create(
    cx: *mut HostMemCtx,
    nparts: u32,
    out: *mut *mut sift_abi::PgNode,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = sift_pg_base::req!(planner::SpillCreate; value0: u64::from(nparts));
    a.arg0 = cx.cast();
    let st = unsafe { a.call(err) };
    if let Some(slot) = unsafe { out.as_mut() } {
        *slot = if st.is_ok() {
            core::ptr::with_exposed_provenance_mut(a.value0 as usize)
        } else {
            ptr::null_mut()
        };
    }
    st
}
pub unsafe fn spill_put(
    s: *mut sift_abi::PgNode,
    part: u32,
    tag: u64,
    bytes: *const u8,
    len: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = planner::SpillPut::default();
    a.arg0 = s;
    a.arg1 = bytes.cast_mut().cast();
    a.value0 = u64::from(part);
    a.value1 = tag;
    a.value2 = u64::from(len);
    unsafe { a.call(err) }
}
pub unsafe fn spill_rewind(
    s: *mut sift_abi::PgNode,
    part: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = planner::SpillRewind::default();
    a.arg0 = s;
    a.value0 = u64::from(part);
    unsafe { a.call(err) }
}
#[derive(Debug)]
pub struct SpillGetArgs<'a0> {
    pub s: *mut sift_abi::PgNode,
    pub part: u32,
    pub tag: *mut u64,
    pub buf: *mut *mut u8,
    pub cap: *mut u32,
    pub len: *mut u32,
    pub got: &'a0 mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn spill_get(
    SpillGetArgs {
        s,
        part,
        tag,
        buf,
        cap,
        len,
        got,
        err,
    }: SpillGetArgs<'_>,
) -> SiftStatus {
    let mut a = sift_pg_base::req!(planner::SpillGet; arg0: s, arg1: tag.cast(), arg2: buf.cast(), arg3: cap.cast(), arg4: len.cast(), value0: u64::from(part));
    let st = unsafe { a.call(err) };

    *got = st.is_ok() && a.value0 != 0;

    st
}
pub unsafe fn spill_drop(s: *mut sift_abi::PgNode, part: u32) {
    let mut a = planner::SpillDrop::default();
    let mut eb = SiftErrBuf::default();
    a.arg0 = s;
    a.value0 = u64::from(part);
    let _ = unsafe { a.call(&mut eb) };
}
pub unsafe fn spill_free(s: *mut sift_abi::PgNode) {
    let mut a = planner::SpillFree::default();
    let mut eb = SiftErrBuf::default();
    a.arg0 = s;
    let _ = unsafe { a.call(&mut eb) };
}
pub unsafe fn gj_bits_open(
    cx: *mut HostMemCtx,
    out: *mut *mut sift_abi::PgNode,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = planner::GjBitsOpen::default();
        a.arg0 = cx.cast();
        let st = a.call(err);
        if !out.is_null() {
            *out = if st.is_ok() {
                core::ptr::with_exposed_provenance_mut(a.value0 as usize)
            } else {
                ptr::null_mut()
            };
        }
        st
    }
}
pub unsafe fn gj_bits_get(
    b: *mut sift_abi::PgNode,
    ord: u64,
    val: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = planner::GjBitsGet::default();
    a.arg0 = b;
    a.value0 = ord;
    let st = unsafe { a.call(err) };

    *val = st.is_ok() && a.value0 != 0;

    st
}
pub unsafe fn gj_bits_set(b: *mut sift_abi::PgNode, ord: u64, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = planner::GjBitsSet::default();
    a.arg0 = b;
    a.value0 = ord;
    unsafe { a.call(err) }
}
pub unsafe fn gj_bits_close(b: *mut sift_abi::PgNode) {
    let mut a = planner::GjBitsClose::default();
    let mut eb = SiftErrBuf::default();
    a.arg0 = b;
    let _ = unsafe { a.call(&mut eb) };
}
pub unsafe fn probe_numeric_wire(
    v: *const sift_abi::PgNode,
    r: u32,
    is_nan: bool,
    p_out: *mut *const c_char,
    len_out: *mut u32,
    wire_out: *mut *mut sift_abi::PgNode,
) -> bool {
    let mut a = planner::AggNumericNan::default();
    let mut eb = SiftErrBuf::default();
    a.arg0 = v.cast_mut();
    a.value0 = u64::from(r);
    a.value1 = u64::from(is_nan);
    let ok = unsafe { a.call(&mut eb) }.is_ok();
    unsafe {
        *wire_out = if ok { a.arg1 } else { ptr::null_mut() };
        *p_out = if ok { a.arg2.cast() } else { ptr::null() };
        *len_out = if ok { a.value2 as u32 } else { 0 };
    }
    ok
}
/* ---- Hybrid B-Agg drivers ---- */
pub fn hybrid_b_loop(
    run: *mut sift_abi::PgNode,
    chunk_sub: i64,
    src_fn: *const sift_abi::PgNode,
    src_arg: *mut sift_abi::PgNode,
    reads_score: bool,
    fold: *const sift_abi::PgNode,
    fold_arg: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let mut chunks = 0u64;
    loop {
        let mut a = planner::HybridChunk::default();
        a.variant = chunk_sub;
        a.arg0 = run;
        a.arg1 = src_fn.cast_mut();
        a.arg2 = src_arg;
        a.value0 = u64::from(reads_score);
        a.execute()?;
        if a.value0 == 0 {
            break;
        }
        let mut e = planner::HybridBEmit::default();
        e.arg0 = run;
        e.arg1 = fold.cast_mut();
        e.arg2 = fold_arg;
        e.execute()?;
        chunks += 1;
    }
    Ok(chunks)
}
pub unsafe extern "C" fn sift_hybrid_agg_b(
    run: *mut sift_abi::handles::SiftHybridRun,
    hits: *const c_void,
    hits_arg: *mut c_void,
    reads_score: bool,
    fold: *const c_void,
    fold_arg: *mut c_void,
) -> u64 {
    let mut out = 0u64;
    crate::plan::bridge::support::pg_call(|| {
        out = hybrid_b_loop(
            run.cast(),
            0,
            hits.cast(),
            hits_arg.cast(),
            reads_score,
            fold.cast(),
            fold_arg.cast(),
        )?;
        Ok(())
    });
    out
}
pub unsafe extern "C" fn sift_hybrid_agg_b_pages(
    run: *mut sift_abi::handles::SiftHybridRun,
    pages: *const c_void,
    pages_arg: *mut c_void,
    fold: *const c_void,
    fold_arg: *mut c_void,
) -> u64 {
    let mut out = 0u64;
    crate::plan::bridge::support::pg_call(|| {
        out = hybrid_b_loop(
            run.cast(),
            1,
            pages.cast(),
            pages_arg.cast(),
            false,
            fold.cast(),
            fold_arg.cast(),
        )?;
        Ok(())
    });
    out
}
/* ---- ASOF join stream driver ---- */
pub unsafe extern "C" fn sift_asof_open(
    cx: *mut sift_abi::HostMemCtx,
    spec: CSiftAsofSpec,
    next: *const c_void,
    retain: *const c_void,
    ctx: *mut c_void,
) -> *mut CSiftAsofStream {
    let mut out = ptr::null_mut();
    crate::plan::bridge::support::pg_call(|| {
        let s =
            pg_alloc_in(cx.cast(), size_of::<CSiftAsofStream>(), true)?.cast::<CSiftAsofStream>();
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
pub unsafe extern "C" fn sift_asof_probe(
    s: *mut CSiftAsofStream,
    key: i64,
    key_null: bool,
    ts: i64,
    ts_null: bool,
) -> CSiftAsofHit {
    unsafe {
        let mut hit = CSiftAsofHit::default();
        crate::plan::bridge::support::pg_call(|| {
            let act = sift_rs_asof_probe_begin(&mut *s, key, key_null, ts, ts_null, &mut hit);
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
                let step = sift_rs_asof_probe_step(&mut *s, key, ts, &mut hit, &mut retain_tag);
                if step == SIFT_ASOF_ACT_DONE {
                    return Ok(());
                }
                if step == SIFT_ASOF_ACT_ERR_DIM_ORDER {
                    return Err(err_internal(
                        "asof join: the dim rows are not in the order of (k, ts)",
                    ));
                }
                if step == SIFT_ASOF_ACT_NEED_RETAIN {
                    let mut a = planner::SiftAsofRetain::default();
                    a.arg0 = (*s).retain.cast_mut().cast();
                    a.arg1 = (*s).ctx.cast();
                    a.value0 = retain_tag;
                    a.execute()?;
                    continue;
                }
                let mut a = planner::SiftAsofNext::default();
                a.arg0 = (*s).next.cast_mut().cast();
                a.arg1 = (*s).ctx.cast();
                a.arg2 = (&raw mut (*s).b).cast();
                a.execute()?;
                if a.value0 == 0 {
                    (*s).eof = true;
                    (*s).b.n = 0;
                }
                (*s).pos = 0;
            }
        });
        hit
    }
}
pub unsafe extern "C" fn sift_asof_close(s: *mut CSiftAsofStream) {
    unsafe { sift_host_free(s) };
}
/* ---- Star join engine shells ---- */
pub unsafe extern "C" fn sift_star_dim_finish(d: *mut CSiftStarDim) {
    unsafe { pg_global::call(|eb| sift_rs_star_dim_finish(d, eb)) };
}
pub unsafe extern "C" fn sift_star_dim_free(d: *mut CSiftStarDim) {
    unsafe {
        let lazy = (*d).lazy;
        if !lazy.is_null() {
            pg_global::call(|eb| {
                let mut a = planner::StarLazyClose::default();
                a.arg0 = lazy.cast();
                a.call(eb)
            });
            (*d).lazy = ptr::null_mut();
        }
        sift_rs_star_dim_free_buffers(d);
    }
}
pub unsafe extern "C" fn sift_star_probe(
    d: *const CSiftStarDim,
    p: *const CSiftStarProbe,
    match_out: *mut u32,
) -> u32 {
    unsafe {
        if !(*d).lazy.is_null() {
            let mut n = 0u32;
            pg_global::call(|eb| {
                let mut a = planner::StarLazyProbe::default();
                a.arg0 = d.cast_mut().cast();
                a.arg1 = p.cast_mut().cast();
                a.arg2 = match_out.cast();
                let st = a.call(eb);
                if st.is_ok() {
                    n = a.value0 as u32;
                }
                st
            });
            return n;
        }
        sift_rs_star_probe(&*d, &*p, match_out)
    }
}
pub unsafe fn extract_xdim_meta(
    in_p: *const CSiftStarIntersectIn,
    meta: &mut [CSiftStarXDimMeta; SIFT_STAR_MAX_DIMS],
    has_found: &mut [bool; SIFT_STAR_MAX_DIMS],
) -> c_int {
    unsafe {
        let (x, found) = (&*(*in_p).x, (*in_p).found);
        let ndims = (x.ndims as usize).min(SIFT_STAR_MAX_DIMS);
        for d in 0..ndims {
            let xd = &x.dim[d];
            has_found[d] = !(*found.add(d)).is_null();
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
    let ndims = unsafe { extract_xdim_meta(in_p, &mut meta, &mut has_found) };
    (ndims, meta, has_found)
}
pub unsafe extern "C" fn sift_star_intersect_empty(in_p: *const CSiftStarIntersectIn) -> bool {
    unsafe {
        let (ndims, meta, has_found) = collect_xdim_meta(in_p);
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
    unsafe {
        let mut count = 0;
        crate::plan::bridge::support::pg_call(|| {
            let (ndims, meta, has_found) = collect_xdim_meta(in_p);
            let mut raw: [CSiftStarIntersectOut; SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS] =
                core::mem::zeroed();
            let inp = &*in_p;
            let nraw = sift_rs_star_intersect_pushes(SiftRsStarIntersectPushesArgs {
                ndims,
                xdim_ptr: meta.as_ptr(),
                dim_ptr: inp.dim,
                have_ptr: inp.have,
                pushes_ptr: inp.pushes,
                has_found_ptr: has_found.as_ptr(),
                budget: inp.budget,
                src,
                fit,
                out: raw.as_mut_ptr(),
            });
            let mut n = 0usize;
            for item in raw.iter().take(nraw.max(0) as usize) {
                let di = item.dim_idx as usize;
                let k = item.key_idx as usize;
                let xd = &(*inp.x).dim[di];
                let dm = inp.dim.add(di);
                let mut out_p = item.push;
                if fit {
                    let mut a = planner::FitPush::default();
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
                n += 1;
            }
            count = n as c_int;
            Ok(())
        });
        count
    }
}
pub use crate::plan::bridge::shells_spill::*;
