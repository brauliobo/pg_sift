//! Rust migration of the setup half of `src/col/f2/agg/scan.c` (part 2):
//! `setup_derived`, `setup_pipe`, and `planned_col_slots`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_abi::agg::SVEC_I64;
use sift_f2_agg::scan::plan::AGG_DCAP_BLOCK;
use sift_f2_agg::scan::plan::AGG_DCAP_FILTER;
use sift_vec::VEC_LEN;

use crate::common::{err_failed, host_alloc_in};
use crate::scan::fill::CAggDerived;
use crate::scan::fill::CAggScan;
use crate::scan::fill::SIFT_VEC_ALIGN;
use crate::scan::fill::SIFT_VEC_PAD;
use crate::scan::fill::pg_scan::sift_pg_scan_setup_op;
use crate::scan::fill::scan::setup::NO_VEC;
use crate::scan::fill::scan::setup::SAGG_SRC_ATTR;
use crate::scan::fill::scan::setup::SIFT_AGG_MAX_COLS;
use crate::scan::fill::scan::setup::SIFT_COL_MAX_LANES;
use crate::scan::fill::scan::setup::SIZEOF_SIFT_I256;
use crate::scan::fill::scan::setup::SVD_NUM_EXPR;
use crate::scan::fill::scan::setup::SVD_PG_EXPR;
use crate::scan::fill::scan::setup::col_for;
use crate::scan::fill::scan::setup::col_slots;
use crate::scan::fill::scan::setup::sift_agg_derive_vec_type;
use crate::scan::fill::scan::setup::sift_agg_key_takes_nan;
use crate::scan::fill::scan::setup::sift_agg_spec_pg_inputs;
use crate::scan::fill::scan::setup::sift_agg_xdim_key_col;
use crate::scan::fill::scan::setup::slot_of;
use crate::scan::fill::scan::setup::spec_nvec;
use crate::scan::fill::scan::setup::vec_takes_nan;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggPipe;
use sift_pg_agg_exec::expr_str::{CSiftAggCol, sift_vx_out_init_sized};
use sift_pg_agg_exec::{CSiftStrView, CSiftVec};
use sift_pg_agg_plan::plan::abi::scope::CSiftScopeWeights;
use sift_pg_agg_plan::plan::expr::numeric::sift_vn_prefix_of;
use sift_pg_agg_plan::plan::node::pipe::exports::{sift_agg_pipe_take_emit, sift_agg_vec_col};

pub(crate) unsafe fn setup_derived(
    s: *mut CAggScan,
    first: *const c_int,
    headerless: bool,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `s` and `s.spec` are valid.
    unsafe {
        let spec = &*(*s).spec;
        let nd = spec.nderive.max(0) as usize;
        (*s).derived = host_alloc_in(
            ptr::null_mut(),
            nd.max(1) * size_of::<CAggDerived>(),
            8,
            true,
        )
        .cast::<CAggDerived>();
        if (*s).derived.is_null() {
            return;
        }
        for k in 0..nd {
            let dv = &mut *(*s).derived.add(k);
            (*s).nderived += 1;
            let d = ptr::addr_of!(spec.derive[k]);
            dv.d = d.cast();
            for j in 0..k {
                if !dv.prefix.is_null() {
                    break;
                }
                if sift_vn_prefix_of(ptr::addr_of!(spec.derive[j]), d) {
                    dv.prefix = (*s).derived.add(j);
                }
            }
            let dr = &*d;
            let is_sl = !sift_pg_scan_setup_op(
                12,
                (*s).spec.cast(),
                d.cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                err,
            )
            .is_null();
            return_on_error!(err);
            let carries_nan = dr.kind == SVD_NUM_EXPR;
            if !is_sl {
                let dcap = if dr.kind == SVD_PG_EXPR && spec.ext.is_null() {
                    AGG_DCAP_FILTER
                } else {
                    AGG_DCAP_BLOCK
                };
                let col = col_for(
                    s,
                    first,
                    dr.src,
                    false,
                    dcap,
                    dr.kind == SVD_PG_EXPR || carries_nan,
                    0,
                    headerless,
                    err,
                );
                return_on_error!(err);
                dv.src = ptr::addr_of!((*col).vec);
            }
            for i in 0..(dr.ncond.max(0) as usize) {
                let col = col_for(
                    s,
                    first,
                    dr.cond[i],
                    false,
                    AGG_DCAP_BLOCK,
                    carries_nan,
                    0,
                    headerless,
                    err,
                );
                return_on_error!(err);
                dv.cond[i] = ptr::addr_of!((*col).vec);
            }
            let esz = if dr.kind == SVD_NUM_EXPR {
                SIZEOF_SIFT_I256
            } else {
                size_of::<CSiftStrView>()
            };
            sift_vx_out_init_sized(ptr::addr_of_mut!(dv.out_vec).cast(), ptr::null_mut(), esz);
        }
        for i in 0..(spec.nkeys.max(0) as usize) {
            let drv = (*spec.key.add(i)).derive;
            if drv > 0 {
                *(*s).keyvec.add(i) =
                    ptr::addr_of_mut!((*(*s).derived.add((drv - 1) as usize)).out_vec);
            }
        }
        for j in 0..(spec.naggs.max(0) as usize) {
            let drv = (*spec.agg.add(j)).arg.derive;
            if drv > 0 {
                *(*s).argvec.add(j) =
                    ptr::addr_of_mut!((*(*s).derived.add((drv - 1) as usize)).out_vec);
            }
        }
    }
}

pub(crate) unsafe fn setup_pipe(
    s: *mut CAggScan,
    first: *const c_int,
    star: *mut c_void,
    headerless: bool,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `s`, `s.spec`, `s.spec.ext` are valid.
    unsafe {
        let spec = &*(*s).spec;
        let x = &*spec.ext;
        let nbin = (*s).ncols + (*s).nderived;
        let nfact = nbin + (*s).nbins + c_int::from(!(*s).rows.is_null());
        let mut types = vec![0u32; nfact.max(1) as usize];
        for i in 0..((*s).ncols.max(0) as usize) {
            types[i] = (*(*s).cols.add(i)).vec.r#type;
        }
        for k in 0..((*s).nderived.max(0) as usize) {
            types[(*s).ncols as usize + k] =
                sift_agg_derive_vec_type(spec, (*(*s).derived.add(k)).d.cast());
        }
        for b in 0..((*s).nbins.max(0) as usize) {
            types[nbin as usize + b] = SVEC_I64;
        }
        if !(*s).rows.is_null() {
            types[(nfact - 1) as usize] = SVEC_I64;
            (*s).tidvec.data = host_alloc_in(
                ptr::null_mut(),
                VEC_LEN * size_of::<u64>() + SIFT_VEC_PAD,
                SIFT_VEC_ALIGN,
                false,
            );
        }
        let pipe = sift_pg_scan_setup_op(
            3,
            (*s).spec.cast(),
            types.as_ptr().cast(),
            (*s).group,
            (*s).rows,
            star,
            nfact,
            err,
        );
        if err_failed(err) || pipe.is_null() {
            return;
        }
        (*s).pipe = pipe;
        sift_agg_pipe_take_emit(
            pipe.cast(),
            ptr::addr_of_mut!((*s).emit).cast(),
            ptr::addr_of_mut!((*s).emit_arg),
        );
        let pr = &mut *pipe.cast::<CSiftAggPipe>();
        for d in 0..(x.ndims.max(0) as usize) {
            let xd = &x.dim[d];
            for k in 0..(xd.nkeys.max(0) as usize) {
                if xd.kx[k] == 0 {
                    let key = sift_agg_xdim_key_col(ptr::from_ref(xd).cast(), k as c_int);
                    pr.fslot[d][k] = slot_of(s, first, &key, false, headerless, err);
                    return_on_error!(err);
                }
            }
        }
        for i in 0..(x.nrcol.max(0) as usize) {
            pr.rslot[i] = slot_of(s, first, &x.rcol[i], false, headerless, err);
            return_on_error!(err);
        }
        for i in 0..(spec.nkeys.max(0) as usize) {
            let takes = sift_agg_key_takes_nan(spec, i as c_int);
            *pr.key_slot.add(i) = slot_of(s, first, &*spec.key.add(i), takes, headerless, err);
            return_on_error!(err);
        }
        for b in 0..((*s).nbins.max(0) as usize) {
            *pr.key_slot.add((*(*s).bins.add(b)).key as usize) = nbin + b as c_int;
        }
        for v in 0..spec_nvec(spec) {
            let vc = sift_agg_vec_col(spec, v as c_int);
            *pr.arg_slot.add(v) = if vc.is_null() {
                -1
            } else {
                slot_of(
                    s,
                    first,
                    &*vc,
                    vec_takes_nan(spec, v as c_int),
                    headerless,
                    err,
                )
            };
            return_on_error!(err);
        }
        (*s).fact = host_alloc_in(
            ptr::null_mut(),
            (nfact.max(1) as usize) * size_of::<*const CSiftVec>(),
            8,
            false,
        )
        .cast::<*const CSiftVec>();
        for i in 0..((*s).ncols.max(0) as usize) {
            let ci = &*(*s).cols.add(i);
            *(*s).fact.add(i) = if ci.lane {
                ptr::addr_of!(NO_VEC.0)
            } else {
                ptr::addr_of!(ci.vec)
            };
        }
        for k in 0..((*s).nderived.max(0) as usize) {
            *(*s).fact.add((*s).ncols as usize + k) = ptr::addr_of!((*(*s).derived.add(k)).out_vec);
        }
        for b in 0..((*s).nbins.max(0) as usize) {
            *(*s).fact.add(nbin as usize + b) = ptr::addr_of!((*(*s).bins.add(b)).vec);
        }
        if !(*s).rows.is_null() {
            *(*s).fact.add((nfact - 1) as usize) = ptr::addr_of!((*s).tidvec);
        }
    }
}

pub(crate) unsafe fn planned_col_slots(
    s: &CAggScan,
    first: *const c_int,
    err: *mut SiftErrBuf,
) -> c_int {
    // SAFETY: `s` and `s.spec` are valid.
    unsafe {
        let spec = &*s.spec;
        let x = spec.ext;
        let nvec = spec_nvec(spec);
        let mut n: c_int = 0;
        for i in 0..(spec.nkeys.max(0) as usize) {
            n += col_slots(s, first, &*spec.key.add(i), err);
        }
        for v in 0..nvec {
            let vc = sift_agg_vec_col(spec, v as c_int);
            if !vc.is_null() {
                n += col_slots(s, first, &*vc, err);
            }
        }
        if !spec.scope_weights.is_null() {
            let sw = &*spec.scope_weights.cast::<CSiftScopeWeights>();
            let sc: CSiftAggCol = *ptr::from_ref(&sw.col).cast::<CSiftAggCol>();
            n += col_slots(s, first, &sc, err);
        }
        for k in 0..(spec.nderive.max(0) as usize) {
            let d = &spec.derive[k];
            let is_sl = !sift_pg_scan_setup_op(
                12,
                s.spec.cast(),
                ptr::from_ref(d).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                err,
            )
            .is_null();
            if !is_sl {
                n += col_slots(s, first, &d.src, err);
            }
            for i in 0..(d.ncond.max(0) as usize) {
                n += col_slots(s, first, &d.cond[i], err);
            }
        }
        n += sift_agg_spec_pg_inputs(spec) * SIFT_COL_MAX_LANES as c_int;
        if !x.is_null() {
            let xr = &*x;
            for d in 0..(xr.ndims.max(0) as usize) {
                let xd = &xr.dim[d];
                for k in 0..(xd.nkeys.max(0) as usize) {
                    if xd.kx[k] == 0 && xd.fsrc[k] == SAGG_SRC_ATTR {
                        let key = sift_agg_xdim_key_col(ptr::from_ref(xd).cast(), k as c_int);
                        n += col_slots(s, first, &key, err);
                    }
                }
            }
            for i in 0..(xr.nrcol.max(0) as usize) {
                if xr.rcol[i].src == SAGG_SRC_ATTR && xr.rcol[i].derive == 0 {
                    n += col_slots(s, first, &xr.rcol[i], err);
                }
            }
        }
        if !spec.vqual.is_null() {
            n += (SIFT_AGG_MAX_COLS * SIFT_COL_MAX_LANES) as c_int;
        }
        n.max(1)
    }
}
