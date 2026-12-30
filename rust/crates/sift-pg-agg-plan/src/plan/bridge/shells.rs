use crate::c::sift_host_free;
use crate::guard::call_host;
use crate::hooks::pg_alloc_in;
use crate::plan::abi::star::{
    CSiftStarProbe, CSiftStarPush, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS, SSP_NONE,
};
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::support::err_internal;
use crate::plan::bridge::support::output_slots;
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
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_agg_abi::acc_par_wordsink::SAGG_SRC_ATTR;
use sift_pg_agg_abi::agg::CSiftAggXDim;
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_base::pg::frame::global as pg_global;
pub const F_ARRAY_LENGTH: u32 = 2176;
pub const F_CARDINALITY: u32 = 3179;
pub use crate::abi::consts::{INDEX_MAX_KEYS, SAGG_E_ELEMS_TEXT, SIFT_AGG_JHELD_VATT};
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
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_agg_exec::abi::handles::sift_spill_create(cx.cast(), nparts).cast()
        })
    }
}
pub unsafe fn spill_put(
    s: *mut sift_abi::PgNode,
    part: u32,
    tag: u64,
    bytes: *const u8,
    len: u32,
) -> Result<(), SiftError> {
    planner::call_host(|e| unsafe {
        planner::sift_pg_plan_spill_put(
            s,
            bytes as *mut sift_abi::PgNode,
            u64::from(part),
            tag,
            u64::from(len),
            e,
        )
    })
}
pub unsafe fn spill_rewind(s: *mut sift_abi::PgNode, part: u32) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_agg_exec::abi::handles::sift_spill_rewind(s.cast(), part);
        })
    }
}
pub unsafe fn spill_get(
    s: *mut sift_abi::PgNode,
    part: u32,
    tag: *mut u64,
    buf: *mut *mut u8,
    cap: *mut u32,
    len: *mut u32,
) -> Result<bool, SiftError> {
    let mut v = u64::from(part);
    planner::call_host(|e| unsafe {
        planner::sift_pg_plan_spill_get(
            s,
            tag.cast(),
            buf.cast(),
            cap.cast(),
            len.cast(),
            &raw mut v,
            e,
        )
    })?;
    Ok(v != 0)
}
pub unsafe fn spill_drop(s: *mut sift_abi::PgNode, part: u32) {
    let _ = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_agg_exec::abi::handles::sift_spill_drop(s.cast(), part);
        })
    };
}
pub unsafe fn spill_free(s: *mut sift_abi::PgNode) {
    let _ = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_agg_exec::abi::handles::sift_spill_free(s.cast());
        })
    };
}
pub unsafe fn gj_bits_open(cx: *mut HostMemCtx) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::ile::util::sift_gj_bits_open(cx.cast())) }
}
pub unsafe fn gj_bits_get(b: *mut sift_abi::PgNode, ord: u64) -> Result<bool, SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::ile::util::sift_gj_bits_get(b, ord)) }
}
pub unsafe fn gj_bits_set(b: *mut sift_abi::PgNode, ord: u64) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::ile::util::sift_gj_bits_set(b, ord);
        })
    }
}
pub unsafe fn gj_bits_close(b: *mut sift_abi::PgNode) {
    let _ = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::ile::util::sift_gj_bits_close(b);
        })
    };
}
pub unsafe fn probe_numeric_wire(
    v: *const sift_abi::PgNode,
    r: u32,
    is_nan: bool,
    p_out: *mut *const c_char,
    len_out: *mut u32,
    wire_out: *mut *mut sift_abi::PgNode,
) -> bool {
    let (mut a1, mut a2, mut v2) = (ptr::null_mut(), ptr::null_mut(), 0);
    let ok = call_host(|eb| unsafe {
        planner::sift_pg_plan_agg_numeric_nan(
            v.cast_mut(),
            &raw mut a1,
            &raw mut a2,
            u64::from(r),
            u64::from(is_nan),
            &raw mut v2,
            eb,
        )
    })
    .is_ok();
    unsafe {
        *wire_out = if ok { a1 } else { ptr::null_mut() };
        *p_out = if ok { a2.cast() } else { ptr::null() };
        *len_out = if ok { v2 as u32 } else { 0 };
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
        let mut more = u64::from(reads_score);
        call_host(|e| unsafe {
            if chunk_sub == 0 {
                planner::sift_pg_plan_hybrid_b_chunk(
                    run,
                    src_fn.cast_mut(),
                    src_arg,
                    &raw mut more,
                    e,
                )
            } else {
                planner::sift_pg_plan_hybrid_b_chunk_pages(
                    run,
                    src_fn.cast_mut(),
                    src_arg,
                    &raw mut more,
                    e,
                )
            }
        })?;
        if more == 0 {
            break;
        }
        call_host(|e| unsafe {
            planner::sift_pg_plan_hybrid_b_emit(run, fold.cast_mut(), fold_arg, e)
        })?;
        chunks += 1;
    }
    Ok(chunks)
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
            let s = &mut *s;
            s.spec = spec;
            s.next = next;
            s.retain = retain;
            s.ctx = ctx;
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
                let stream = &mut *s;
                if step == SIFT_ASOF_ACT_NEED_RETAIN {
                    let (retain, ctx) = (stream.retain, stream.ctx);
                    call_host(|e| {
                        planner::sift_pg_plan_sift_asof_retain(
                            retain as *mut sift_abi::PgNode,
                            ctx.cast(),
                            retain_tag,
                            e,
                        )
                    })?;
                    continue;
                }
                let (next, ctx, batch) = (stream.next, stream.ctx, &raw mut stream.b);
                let mut more = 0u64;
                call_host(|e| {
                    planner::sift_pg_plan_sift_asof_next(
                        next as *mut sift_abi::PgNode,
                        ctx.cast(),
                        batch.cast(),
                        &raw mut more,
                        e,
                    )
                })?;
                let s = &mut *s;
                if more == 0 {
                    s.eof = true;
                    s.b.n = 0;
                }
                s.pos = 0;
            }
        });
        hit
    }
}
pub unsafe fn sift_asof_close(s: *mut CSiftAsofStream) {
    unsafe { sift_host_free(s) };
}
/* ---- Star join engine shells ---- */
pub unsafe extern "C" fn sift_star_dim_finish(d: *mut CSiftStarDim) {
    unsafe { pg_global::call(|eb| sift_rs_star_dim_finish(d, eb)) };
}
pub unsafe extern "C" fn sift_star_dim_free(d: *mut CSiftStarDim) {
    unsafe {
        let lazy = (&*d).lazy;
        if !lazy.is_null() {
            crate::plan::star::lazy::exec::sift_star_lazy_close(lazy.cast());
            (&mut *d).lazy = ptr::null_mut();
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
        if !(&*d).lazy.is_null() {
            return crate::plan::star::host::sift_star_lazy_probe(
                d.cast_mut(),
                p.cast_mut(),
                match_out.cast(),
            );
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
        let input = &*in_p;
        let x = &*input.x;
        let ndims = (x.ndims as usize).min(SIFT_STAR_MAX_DIMS);
        for (d, found) in sift_pg_base::guard::opt_slice(input.found, ndims)
            .iter()
            .enumerate()
        {
            let xd = &x.dim[d];
            has_found[d] = !found.is_null();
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
pub unsafe fn sift_star_intersect_empty(in_p: *const CSiftStarIntersectIn) -> bool {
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
                sift_pg_base::zero::FromZeros::new_zeroed();
            let inp = &*in_p;
            let nraw = sift_rs_star_intersect_pushes(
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
            );
            let capacity = nraw.max(0) as usize;
            let slots = output_slots(slot, capacity);
            let dims = output_slots(dim, capacity);
            let keys = output_slots(key, capacity);
            let pushes = output_slots(push, capacity);
            let xdims = output_slots(xdim, capacity);
            let mut n = 0usize;
            for item in raw.iter().take(capacity) {
                let di = item.dim_idx as usize;
                let k = item.key_idx as usize;
                let x = &*inp.x;
                let xd = &x.dim[di];
                let dm = inp.dim.add(di);
                let mut out_p = item.push;
                if fit {
                    let mut ok_v = 0;
                    planner::call_host(|e| {
                        let a0 = (xd as *const CSiftAggXDim) as *mut sift_abi::PgNode;
                        let a1 = dm as *mut sift_abi::PgNode;
                        if item.used {
                            planner::sift_pg_plan_agg_star_fit_raw_push(
                                a0,
                                a1,
                                (&raw const item.push) as *mut sift_abi::PgNode,
                                (&raw mut out_p).cast(),
                                item.key_idx as i64,
                                &raw mut ok_v,
                                e,
                            )
                        } else {
                            planner::sift_pg_plan_agg_star_fit_push(
                                a0,
                                a1,
                                (&raw mut out_p).cast(),
                                item.key_idx as i64,
                                &raw mut ok_v,
                                e,
                            )
                        }
                    })?;
                    if ok_v == 0 {
                        continue;
                    }
                } else if out_p.kind == SSP_NONE {
                    continue;
                }
                slots[n].write(if src == SAGG_SRC_ATTR {
                    xd.fatt[k]
                } else {
                    xd.fslot[k]
                });
                if !xdims.is_empty() {
                    xdims[n].write(xd);
                }
                dims[n].write(dm);
                keys[n].write(item.key_idx);
                pushes[n].write(out_p);
                n += 1;
            }
            count = n as c_int;
            Ok(())
        });
        count
    }
}
pub use crate::plan::bridge::shells_spill::*;
