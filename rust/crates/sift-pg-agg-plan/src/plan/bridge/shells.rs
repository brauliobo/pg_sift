use crate::c::sift_host_free;
use crate::guard::{call_host, opt_slice};
use crate::hooks::pg_alloc_in;
use crate::pg::NodeOpt;
use crate::plan::abi::star::{CSiftStarProbe, CSiftStarPush, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS, SSP_NONE};
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::support::{err_internal, output_slots};
use crate::plan::join::asof::{
    CSiftAsofHit, CSiftAsofSpec, CSiftAsofStream, SIFT_ASOF_ACT_DONE, SIFT_ASOF_ACT_ERR_DIM_ORDER,
    SIFT_ASOF_ACT_ERR_FACT_ORDER, SIFT_ASOF_ACT_NEED_RETAIN, sift_rs_asof_probe_step,
};
use crate::plan::join::grace::GraceJoinHandle;
use crate::plan::star::exec::{sift_rs_star_dim_finish, sift_rs_star_dim_free_buffers};
use crate::plan::star::intersect::{
    CSiftStarIntersectOut, CSiftStarXDimMeta, StarIntersect, sift_rs_star_intersect_empty,
    sift_rs_star_intersect_pushes,
};
use crate::plan::star::probe_batch::sift_rs_star_probe;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::acc_par_wordsink::SAGG_SRC_ATTR;
use sift_pg_agg_abi::agg::CSiftAggXDim;
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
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
pub unsafe fn gj_bits_open(cx: McxtRef<'_>) -> Result<*mut PgNode, SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| crate::ile::util::sift_gj_bits_open(PgRef::from_raw(cx.as_ptr().cast())))
    }
}
pub unsafe fn gj_bits_get(b: NodeOpt<'_>, ord: u64) -> Result<bool, SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::ile::util::sift_gj_bits_get(b, ord)) }
}
pub unsafe fn gj_bits_set(b: NodeOpt<'_>, ord: u64) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::ile::util::sift_gj_bits_set(b, ord);
        })
    }
}
pub unsafe fn gj_bits_close(b: *mut PgNode) {
    let _ = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::ile::util::sift_gj_bits_close(b);
        })
    };
}
pub unsafe fn probe_numeric_wire(
    v: NodeOpt<'_>,
    r: u32,
    is_nan: bool,
    p_out: *mut *const c_char,
    len_out: *mut u32,
    wire_out: *mut *mut PgNode,
) -> bool {
    let (mut a1, mut a2, mut v2) = (ptr::null_mut(), ptr::null_mut(), 0);
    unsafe {
        let ok = call_host(|eb| {
            planner::sift_pg_plan_agg_numeric_nan(
                v.as_ptr(),
                &raw mut a1,
                &raw mut a2,
                u64::from(r),
                u64::from(is_nan),
                &raw mut v2,
                eb,
            )
        })
        .is_ok();
        *wire_out = if ok { a1 } else { ptr::null_mut() };
        *p_out = if ok { a2.cast() } else { ptr::null() };
        *len_out = if ok { v2 as u32 } else { 0 };
        ok
    }
}
/* ---- Hybrid B-Agg drivers ---- */
pub fn hybrid_b_loop(
    run: *mut PgNode,
    chunk_sub: i64,
    src_fn: *const PgNode,
    src_arg: *mut PgNode,
    reads_score: bool,
    fold: *const PgNode,
    fold_arg: *mut PgNode,
) -> Result<u64, SiftError> {
    let mut chunks = 0u64;
    unsafe {
        loop {
            let mut more = u64::from(reads_score);
            call_host(|e| {
                if chunk_sub == 0 {
                    planner::sift_pg_plan_hybrid_b_chunk(run, src_fn.cast_mut(), src_arg, &raw mut more, e)
                } else {
                    planner::sift_pg_plan_hybrid_b_chunk_pages(run, src_fn.cast_mut(), src_arg, &raw mut more, e)
                }
            })?;
            if more == 0 {
                break;
            }
            call_host(|e| planner::sift_pg_plan_hybrid_b_emit(run, fold.cast_mut(), fold_arg, e))?;
            chunks += 1;
        }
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
        let s = pg_alloc_in(cx.cast(), size_of::<CSiftAsofStream>(), true)?.cast::<CSiftAsofStream>();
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
            let act;
            (act, hit) = (&mut *s).begin_probe(key, key_null, ts, ts_null);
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
                    return Err(err_internal("asof join: the dim rows are not in the order of (k, ts)"));
                }
                let stream = &mut *s;
                if step == SIFT_ASOF_ACT_NEED_RETAIN {
                    let (retain, ctx) = (stream.retain, stream.ctx);
                    call_host(|e| {
                        planner::sift_pg_plan_sift_asof_retain(retain as *mut PgNode, ctx.cast(), retain_tag, e)
                    })?;
                    continue;
                }
                let (next, ctx, batch) = (stream.next, stream.ctx, &raw mut stream.b);
                let mut more = 0u64;
                call_host(|e| {
                    planner::sift_pg_plan_sift_asof_next(
                        next as *mut PgNode,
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
    unsafe { pg_global::result(|| sift_rs_star_dim_finish(&mut *d)) };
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
pub unsafe extern "C" fn sift_star_probe(d: *const CSiftStarDim, p: *const CSiftStarProbe, match_out: *mut u32) -> u32 {
    unsafe {
        if !(&*d).lazy.is_null() {
            return crate::plan::star::host::sift_star_lazy_probe(d.cast_mut(), p.cast_mut(), match_out.cast());
        }
        sift_rs_star_probe(&*d, &*p, crate::guard::opt_slice_mut(match_out.cast(), usize::from((*p).n)))
    }
}
/// # Safety
/// `input` holds one dimension, flag and lookup pointer for each dimension of `input.x`.
unsafe fn with_intersect<T>(input: &CSiftStarIntersectIn, f: impl FnOnce(StarIntersect<'_>) -> T) -> T {
    unsafe {
        let x = &*input.x;
        let nd = (x.ndims.max(0) as usize).min(SIFT_STAR_MAX_DIMS);
        let mut meta = [CSiftStarXDimMeta::default(); SIFT_STAR_MAX_DIMS];
        for (meta, xd) in meta.iter_mut().zip(&x.dim[..nd]) {
            let nk = (xd.nkeys as usize).min(SIFT_STAR_MAX_KEYS);
            (meta.mode, meta.nkeys) = (xd.mode, xd.nkeys);
            meta.kx[..nk].copy_from_slice(&xd.kx[..nk]);
            meta.fsrc[..nk].copy_from_slice(&xd.fsrc[..nk]);
            meta.fatt[..nk].copy_from_slice(&xd.fatt[..nk]);
            meta.fdim[..nk].copy_from_slice(&xd.fdim[..nk]);
            meta.fslot[..nk].copy_from_slice(&xd.fslot[..nk]);
            meta.ftype[..nk].copy_from_slice(&xd.ftype[..nk]);
            meta.ktype[..nk].copy_from_slice(&xd.ktype[..nk]);
        }
        let mut has_found = [false; SIFT_STAR_MAX_DIMS];
        for (has, found) in has_found.iter_mut().zip(opt_slice(input.found, nd)) {
            *has = !found.is_null();
        }
        f(StarIntersect {
            xdim: &meta[..nd],
            dim: opt_slice(input.dim, nd),
            have: opt_slice(input.have, nd),
            pushes: opt_slice(input.pushes, nd),
            has_found: &has_found[..nd],
            budget: input.budget,
        })
    }
}
/// # Safety
/// As for `with_intersect`; the dimensions own their columns.
pub unsafe fn sift_star_intersect_empty(input: &CSiftStarIntersectIn) -> bool {
    unsafe { with_intersect(input, |inp| sift_rs_star_intersect_empty(inp)) }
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
            let mut raw: [CSiftStarIntersectOut; SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS] = FromZeros::new_zeroed();
            let inp = &*in_p;
            let nraw = with_intersect(inp, |input| sift_rs_star_intersect_pushes(input, src, fit, &mut raw));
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
                        let a0 = (xd as *const CSiftAggXDim) as *mut PgNode;
                        let a1 = dm as *mut PgNode;
                        if item.used {
                            planner::sift_pg_plan_agg_star_fit_raw_push(
                                a0,
                                a1,
                                (&raw const item.push) as *mut PgNode,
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
                slots[n].write(if src == SAGG_SRC_ATTR { xd.fatt[k] } else { xd.fslot[k] });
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
