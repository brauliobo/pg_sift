use crate::guard::opt_slice;
use crate::pg::NodeOpt;
use crate::plan::abi::star::{CSiftStarProbe, CSiftStarPush, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS, SSP_NONE};
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::support::output_slots;
use crate::plan::join::grace::GraceJoinHandle;
use crate::plan::star::exec::{sift_rs_star_dim_finish, sift_rs_star_dim_free_buffers};
use crate::plan::star::intersect::{
    CSiftStarIntersectOut, CSiftStarXDimMeta, StarIntersect, sift_rs_star_intersect_empty,
    sift_rs_star_intersect_pushes,
};
use crate::plan::star::probe_batch::sift_rs_star_probe;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::acc_par_wordsink::SAGG_SRC_ATTR;
use sift_pg_agg_abi::agg::CSiftAggXDim;
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtOps, McxtRef, PgOwned};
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
}
pub use crate::plan::abi::join::CSiftAggElemRte;
pub use sift_pg_agg_exec::abi::spec::CSiftAggXElem;
pub use sift_pg_agg_exec::unnest::leaf::CSiftAggLeaves;
/* ---- Direct Rust spill / gj_bits / numeric-wire leaf helpers (replaces host_spill externs) ---- */
type GjBits = Box<sift_pg_agg_exec::group::gj_bits::RsGjBits>;
pub unsafe fn gj_bits_open(cx: McxtRef<'_>) -> Result<*mut PgNode, SiftError> {
    cx.switch(|| Ok(cx.own(crate::hooks::sift_rs_gj_bits_open()?)?.as_opaque().cast()))
}
pub unsafe fn gj_bits_get(b: NodeOpt<'_>, ord: u64) -> Result<bool, SiftError> {
    // SAFETY: the frame keeps the owner live and serializes access to it.
    let mut owned = unsafe { PgOwned::<GjBits>::from_opaque(b.as_ptr().cast()) }?;
    owned.get().ok_or_else(|| SiftError::invariant("gj_bits already closed"))?.get(ord)
}
pub unsafe fn gj_bits_set(b: NodeOpt<'_>, ord: u64) -> Result<(), SiftError> {
    // SAFETY: the frame keeps the owner live and serializes access to it.
    let mut owned = unsafe { PgOwned::<GjBits>::from_opaque(b.as_ptr().cast()) }?;
    owned.get().ok_or_else(|| SiftError::invariant("gj_bits already closed"))?.set(ord)
}
pub unsafe fn gj_bits_close(b: *mut PgNode) {
    // SAFETY: the frame releases the owner once, after the final probe.
    if let Ok(owned) = unsafe { PgOwned::<GjBits>::from_opaque(b.cast()) } {
        drop(owned.take());
    }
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
        sift_rs_star_dim_free_buffers(&mut *d);
    }
}
pub unsafe extern "C" fn sift_star_probe(d: *const CSiftStarDim, p: *const CSiftStarProbe, match_out: *mut u32) -> u32 {
    unsafe {
        if !(&*d).lazy.is_null() {
            return crate::plan::star::host::sift_star_lazy_probe(
                &mut *d.cast_mut(),
                &*p,
                crate::guard::opt_slice_mut(match_out.cast(), usize::from((*p).n)),
            );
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
pub unsafe fn sift_star_intersect_pushes(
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
                                &mut ok_v,
                                e,
                            )
                        } else {
                            planner::sift_pg_plan_agg_star_fit_push(
                                a0,
                                a1,
                                (&raw mut out_p).cast(),
                                item.key_idx as i64,
                                &mut ok_v,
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
