use crate::common::host_alloc_in;
use crate::scan::fill::scan::setup::{
    NO_VEC, SAGG_SRC_ATTR, SIFT_AGG_MAX_COLS, SIFT_COL_MAX_LANES, SIZEOF_SIFT_I256, SVD_NUM_EXPR,
    SVD_PG_EXPR, col_for, col_slots, sift_agg_derive_vec_type, sift_agg_key_takes_nan,
    sift_agg_spec_pg_inputs, sift_agg_xdim_key_col, slot_of, spec_nvec, vec_takes_nan,
};
use crate::scan::fill::{CAggDerived, CAggScan, SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SVEC_I64;
use sift_f2_agg::scan::plan::{AGG_DCAP_BLOCK, AGG_DCAP_FILTER};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggPipe;
use sift_pg_agg_exec::expr_str::{CSiftAggCol, sift_vx_out_init_sized};
use sift_pg_agg_exec::{CSiftStrView, CSiftVec};
use sift_pg_agg_plan::plan::abi::scope::CSiftScopeWeights;
use sift_pg_agg_plan::plan::expr::numeric::sift_vn_prefix_of;
use sift_pg_agg_plan::plan::node::pipe::exports::{sift_agg_pipe_take_emit, sift_agg_vec_col};
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::leaf;
use sift_vec::VEC_LEN;
pub(crate) unsafe fn setup_derived(
    s: *mut CAggScan,
    first: *const c_int,
    headerless: bool,
) -> Result<(), SiftError> {
    unsafe {
        let sr = &mut *s;
        let spec = &*sr.spec;
        let nd = spec.nderive.max(0) as usize;
        sr.derived = host_alloc_in(
            ptr::null_mut(),
            nd.max(1) * size_of::<CAggDerived>(),
            8,
            true,
        )
        .cast::<CAggDerived>();
        if sr.derived.is_null() {
            return Ok(());
        }
        for k in 0..nd {
            let dv = &mut *sr.derived.add(k);
            sr.nderived += 1;
            let d = ptr::addr_of!(spec.derive[k]);
            dv.d = d.cast();
            for j in 0..k {
                if !dv.prefix.is_null() {
                    break;
                }
                if sift_vn_prefix_of(ptr::addr_of!(spec.derive[j]), d) {
                    dv.prefix = sr.derived.add(j);
                }
            }
            let dr = &*d;
            let mut is_sl = false;
            pg_try(|eb| {
                leaf::preaggregate::agg_pgexpr_sourceless(
                    crate::common::host_arg(sr.spec),
                    crate::common::host_arg(d),
                    &mut is_sl,
                    eb,
                )
            })?;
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
                )?;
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
                )?;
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
                *sr.keyvec.add(i) =
                    ptr::addr_of_mut!((*sr.derived.add((drv - 1) as usize)).out_vec);
            }
        }
        for j in 0..(spec.naggs.max(0) as usize) {
            let drv = (*spec.agg.add(j)).arg.derive;
            if drv > 0 {
                *sr.argvec.add(j) =
                    ptr::addr_of_mut!((*sr.derived.add((drv - 1) as usize)).out_vec);
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn setup_pipe(
    s: *mut CAggScan,
    first: *const c_int,
    star: *mut c_void,
    headerless: bool,
) -> Result<(), SiftError> {
    unsafe {
        let sr = &mut *s;
        let spec = &*sr.spec;
        let x = &*spec.ext;
        let nbin = sr.ncols + sr.nderived;
        let nfact = nbin + sr.nbins + c_int::from(!sr.rows.is_null());
        let mut types = vec![0u32; nfact.max(1) as usize];
        for i in 0..(sr.ncols.max(0) as usize) {
            types[i] = (*sr.cols.add(i)).vec.r#type;
        }
        for k in 0..(sr.nderived.max(0) as usize) {
            types[sr.ncols as usize + k] =
                sift_agg_derive_vec_type(spec, (*sr.derived.add(k)).d.cast());
        }
        for b in 0..(sr.nbins.max(0) as usize) {
            types[nbin as usize + b] = SVEC_I64;
        }
        if !sr.rows.is_null() {
            types[(nfact - 1) as usize] = SVEC_I64;
            sr.tidvec.data = host_alloc_in(
                ptr::null_mut(),
                VEC_LEN * size_of::<u64>() + SIFT_VEC_PAD,
                SIFT_VEC_ALIGN,
                false,
            )
            .cast();
        }
        let mut pipe: *mut c_void = crate::common::host_arg(sr.spec);
        pg_try(|eb| {
            leaf::preaggregate::agg_pipe_new(
                &mut pipe,
                crate::common::host_arg(types.as_ptr()),
                sr.group,
                sr.rows,
                star,
                nfact,
                eb,
            )
        })?;
        if pipe.is_null() {
            return Ok(());
        }
        sr.pipe = pipe;
        sift_agg_pipe_take_emit(
            pipe.cast(),
            ptr::addr_of_mut!(sr.emit).cast(),
            ptr::addr_of_mut!(sr.emit_arg),
        );
        let pr = &mut *pipe.cast::<CSiftAggPipe>();
        for d in 0..(x.ndims.max(0) as usize) {
            let xd = &x.dim[d];
            for k in 0..(xd.nkeys.max(0) as usize) {
                if xd.kx[k] == 0 {
                    let key = sift_agg_xdim_key_col(ptr::from_ref(xd).cast(), k as i32);
                    pr.fslot[d][k] = slot_of(s, first, &key, false, headerless)?;
                }
            }
        }
        for i in 0..(x.nrcol.max(0) as usize) {
            pr.rslot[i] = slot_of(s, first, &x.rcol[i], false, headerless)?;
        }
        for i in 0..(spec.nkeys.max(0) as usize) {
            let takes = sift_agg_key_takes_nan(spec, i as i32);
            *pr.key_slot.add(i) = slot_of(s, first, &*spec.key.add(i), takes, headerless)?;
        }
        for b in 0..(sr.nbins.max(0) as usize) {
            *pr.key_slot.add((*sr.bins.add(b)).key as usize) = nbin + b as i32;
        }
        for v in 0..spec_nvec(spec) {
            let vc = sift_agg_vec_col(spec, v as i32);
            *pr.arg_slot.add(v) = if vc.is_null() {
                -1
            } else {
                slot_of(s, first, &*vc, vec_takes_nan(spec, v as i32), headerless)?
            };
        }
        sr.fact = host_alloc_in(
            ptr::null_mut(),
            (nfact.max(1) as usize) * size_of::<*const CSiftVec>(),
            8,
            false,
        )
        .cast::<*const CSiftVec>();
        for i in 0..(sr.ncols.max(0) as usize) {
            let ci = &*sr.cols.add(i);
            *sr.fact.add(i) = if ci.lane {
                ptr::addr_of!(NO_VEC.0)
            } else {
                ptr::addr_of!(ci.vec)
            };
        }
        for k in 0..(sr.nderived.max(0) as usize) {
            *sr.fact.add(sr.ncols as usize + k) = ptr::addr_of!((*sr.derived.add(k)).out_vec);
        }
        for b in 0..(sr.nbins.max(0) as usize) {
            *sr.fact.add(nbin as usize + b) = ptr::addr_of!((*sr.bins.add(b)).vec);
        }
        if !sr.rows.is_null() {
            *sr.fact.add((nfact - 1) as usize) = ptr::addr_of!(sr.tidvec);
        }
        Ok(())
    }
}
pub(crate) unsafe fn planned_col_slots(
    s: &CAggScan,
    first: *const c_int,
) -> Result<c_int, SiftError> {
    unsafe {
        let spec = &*s.spec;
        let x = spec.ext;
        let nvec = spec_nvec(spec);
        let mut n: c_int = 0;
        for i in 0..(spec.nkeys.max(0) as usize) {
            n += col_slots(s, first, &*spec.key.add(i))?;
        }
        for v in 0..nvec {
            let vc = sift_agg_vec_col(spec, v as i32);
            if !vc.is_null() {
                n += col_slots(s, first, &*vc)?;
            }
        }
        if !spec.scope_weights.is_null() {
            let sw = &*spec.scope_weights.cast::<CSiftScopeWeights>();
            let sc: CSiftAggCol = *ptr::from_ref(&sw.col).cast::<CSiftAggCol>();
            n += col_slots(s, first, &sc)?;
        }
        for k in 0..(spec.nderive.max(0) as usize) {
            let d = &spec.derive[k];
            let mut is_sl = false;
            pg_try(|eb| {
                leaf::preaggregate::agg_pgexpr_sourceless(
                    crate::common::host_arg(s.spec),
                    crate::common::host_arg(ptr::from_ref(d)),
                    &mut is_sl,
                    eb,
                )
            })?;
            if !is_sl {
                n += col_slots(s, first, &d.src)?;
            }
            for i in 0..(d.ncond.max(0) as usize) {
                n += col_slots(s, first, &d.cond[i])?;
            }
        }
        n += sift_agg_spec_pg_inputs(spec) * SIFT_COL_MAX_LANES as i32;
        if !x.is_null() {
            let xr = &*x;
            for d in 0..(xr.ndims.max(0) as usize) {
                let xd = &xr.dim[d];
                for k in 0..(xd.nkeys.max(0) as usize) {
                    if xd.kx[k] == 0 && xd.fsrc[k] == SAGG_SRC_ATTR {
                        let key = sift_agg_xdim_key_col(ptr::from_ref(xd).cast(), k as i32);
                        n += col_slots(s, first, &key)?;
                    }
                }
            }
            for i in 0..(xr.nrcol.max(0) as usize) {
                if xr.rcol[i].src == SAGG_SRC_ATTR && xr.rcol[i].derive == 0 {
                    n += col_slots(s, first, &xr.rcol[i])?;
                }
            }
        }
        if !spec.vqual.is_null() {
            n += (SIFT_AGG_MAX_COLS * SIFT_COL_MAX_LANES) as i32;
        }
        Ok(n.max(1))
    }
}
