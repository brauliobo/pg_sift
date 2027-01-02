use crate::scan::fill::array::ScanArray;
use crate::scan::fill::scan::setup::{
    NO_VEC, SAGG_SRC_ATTR, SIFT_AGG_MAX_COLS, SIFT_COL_MAX_LANES, SIZEOF_SIFT_I256, SVD_NUM_EXPR, SVD_PG_EXPR, col_for,
    col_slots, sift_agg_derive_vec_type, sift_agg_key_takes_nan, sift_agg_spec_pg_inputs, sift_agg_xdim_key_col,
    slot_of,
};
use crate::scan::fill::{CAggDerived, CAggScan, SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SVEC_I64;
use sift_f2_agg::scan::plan::{AGG_DCAP_BLOCK, AGG_DCAP_FILTER};
use sift_host::SiftError;
use sift_pg_agg_exec::common::vec_takes_nan;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggPipe;
use sift_pg_agg_exec::expr_str::sift_vx_out_init_sized;
use sift_pg_agg_exec::{CSiftStrView, CSiftVec, CSiftVecParts};
use sift_pg_agg_plan::plan::expr::numeric::sift_vn_prefix_of;
use sift_pg_agg_plan::plan::node::pipe::exports::{sift_agg_pipe_take_emit, sift_agg_vec_col};
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::mem::palloc_aligned_in_checked;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::leaf;
use sift_vec::VEC_LEN;
pub(crate) fn setup_derived(sr: &mut CAggScan<'_>, headerless: bool) -> Result<(), SiftError> {
    unsafe {
        let spec = &*sr.spec;
        let nd = spec.nderive.max(0) as usize;
        sr.derived = ScanArray::with_capacity_in(
            McxtRef::from_raw(sr.cx.as_ref().map_or(core::ptr::null_mut(), |c| c.mcxt().as_ptr())),
            nd,
        )?;
        for k in 0..nd {
            let dv: *mut CAggDerived = sr.derived.push(FromZeros::new_zeroed())?;
            let dv = &mut *dv;
            let d = ptr::addr_of!(spec.derive[k]);
            dv.d = d.cast();
            for j in 0..k {
                if !dv.prefix.is_null() {
                    break;
                }
                if sift_vn_prefix_of(ptr::addr_of!(spec.derive[j]), d) {
                    dv.prefix = ptr::from_mut(&mut sr.derived[j]);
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
                let dcap = if dr.kind == SVD_PG_EXPR && spec.ext.is_null() { AGG_DCAP_FILTER } else { AGG_DCAP_BLOCK };
                let col_idx = col_for(sr, dr.src, false, dcap, dr.kind == SVD_PG_EXPR || carries_nan, 0, headerless)?;
                dv.src = ptr::addr_of!(sr.cols[col_idx].vec);
            }
            for i in 0..(dr.ncond.max(0) as usize) {
                let col_idx = col_for(sr, dr.cond[i], false, AGG_DCAP_BLOCK, carries_nan, 0, headerless)?;
                dv.cond[i] = ptr::addr_of!(sr.cols[col_idx].vec);
            }
            let esz = if dr.kind == SVD_NUM_EXPR { SIZEOF_SIFT_I256 } else { size_of::<CSiftStrView>() };
            sift_vx_out_init_sized(ptr::addr_of_mut!(dv.out_vec).cast(), McxtRef::from_raw(ptr::null_mut()), esz)?;
        }
        for (slot, key) in sr.keyvec.iter_mut().zip(&*spec.keys) {
            if key.derive > 0 {
                *slot = &raw mut sr.derived[(key.derive - 1) as usize].out_vec;
            }
        }
        for (slot, call) in sr.argvec.iter_mut().zip(&*spec.calls) {
            if call.arg.derive > 0 {
                *slot = &raw mut sr.derived[(call.arg.derive - 1) as usize].out_vec;
            }
        }
        Ok(())
    }
}
pub(crate) fn setup_pipe(sr: &mut CAggScan<'_>, headerless: bool) -> Result<(), SiftError> {
    unsafe {
        let spec = &*sr.spec;
        let x = &*spec.ext;
        let nbin = sr.cols.count() + sr.derived.count();
        let nfact = nbin + sr.bins.count() + c_int::from(sr.rows.is_some());
        let mut types = vec![0u32; nfact.max(1) as usize];
        for (ty, ci) in types.iter_mut().zip(&*sr.cols) {
            *ty = ci.vec.ty();
        }
        for (ty, dv) in types[sr.cols.len()..].iter_mut().zip(&*sr.derived) {
            *ty = sift_agg_derive_vec_type(ptr::from_ref(spec).cast(), dv.d.cast());
        }
        types[nbin as usize..][..sr.bins.len()].fill(SVEC_I64);
        if sr.rows.is_some() {
            types[(nfact - 1) as usize] = SVEC_I64;
            sr.tidvec = CSiftVec::from_parts(CSiftVecParts {
                data: palloc_aligned_in_checked(
                    ptr::null_mut(),
                    VEC_LEN * size_of::<u64>() + SIFT_VEC_PAD,
                    SIFT_VEC_ALIGN,
                    false,
                )?
                .cast(),
                ..sr.tidvec.parts()
            })?;
        }
        let mut pipe: *mut c_void = crate::common::host_arg(sr.spec);
        pg_try(|eb| {
            leaf::preaggregate::agg_pipe_new(
                &mut pipe,
                crate::common::host_arg(types.as_ptr()),
                sr.group.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(),
                sr.rows.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(),
                sr.star.map_or(core::ptr::null_mut(), |h| h.as_ptr()).cast(),
                nfact,
                eb,
            )
        })?;
        if pipe.is_null() {
            return Ok(());
        }
        sr.pipe = core::ptr::NonNull::new(pipe.cast());
        sift_agg_pipe_take_emit(pipe.cast(), ptr::addr_of_mut!(sr.emit).cast(), ptr::addr_of_mut!(sr.emit_arg));
        let pr = &mut *pipe.cast::<CSiftAggPipe>();
        for d in 0..(x.ndims.max(0) as usize) {
            let xd = &x.dim[d];
            for k in 0..(xd.nkeys.max(0) as usize) {
                if xd.kx[k] == 0 {
                    let key = sift_agg_xdim_key_col(ptr::from_ref(xd).cast(), k as i32);
                    pr.fslot[d][k] = slot_of(sr, &key, false, headerless)?;
                }
            }
        }
        for i in 0..(x.nrcol.max(0) as usize) {
            pr.rslot[i] = slot_of(sr, &x.rcol[i], false, headerless)?;
        }
        let key_slots = sift_pg_base::guard::opt_slice_mut(pr.key_slot, spec.keys.len());
        for (dst, key) in key_slots.iter_mut().zip(&*spec.keys).enumerate().map(|(i, (d, k))| (d, (i, k))) {
            let takes = sift_agg_key_takes_nan(spec, key.0 as i32);
            *dst = slot_of(sr, key.1, takes, headerless)?;
        }
        for (slot, bn) in (nbin..).zip(&*sr.bins) {
            key_slots[bn.key as usize] = slot;
        }
        for (v, dst) in sift_pg_base::guard::opt_slice_mut(pr.arg_slot, spec.vectors()).iter_mut().enumerate() {
            let vc = sift_agg_vec_col(spec, v as i32);
            *dst = if vc.is_null() { -1 } else { slot_of(sr, &*vc, vec_takes_nan(spec, v as i32), headerless)? };
        }
        sr.fact = ScanArray::with_capacity_in(
            McxtRef::from_raw(sr.cx.as_ref().map_or(core::ptr::null_mut(), |c| c.mcxt().as_ptr())),
            nfact as usize,
        )?;
        let cols = sr.cols.iter().map(|c| if c.lane { &raw const NO_VEC.0 } else { &raw const c.vec });
        let derived = sr.derived.iter().map(|d| &raw const d.out_vec);
        let bins = sr.bins.iter().map(|b| &raw const b.vec);
        let addresses = (sr.rows.is_some()).then_some(&raw const sr.tidvec);
        for vector in cols.chain(derived).chain(bins).chain(addresses) {
            sr.fact.push(vector)?;
        }
        Ok(())
    }
}
pub(crate) fn planned_col_slots(s: &CAggScan<'_>) -> Result<c_int, SiftError> {
    unsafe {
        let spec = &*s.spec;
        let x = spec.ext;
        let nvec = spec.vectors();
        let mut n: c_int = 0;
        for i in 0..spec.keys.len() {
            n += col_slots(s, &spec.keys[i])?;
        }
        for v in 0..nvec {
            let vc = sift_agg_vec_col(spec, v as i32);
            if !vc.is_null() {
                n += col_slots(s, &*vc)?;
            }
        }
        if let Some(sw) = spec.scope_weights.as_ref() {
            n += col_slots(s, &sw.col)?;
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
                n += col_slots(s, &d.src)?;
            }
            for i in 0..(d.ncond.max(0) as usize) {
                n += col_slots(s, &d.cond[i])?;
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
                        n += col_slots(s, &key)?;
                    }
                }
            }
            for i in 0..(xr.nrcol.max(0) as usize) {
                if xr.rcol[i].src == SAGG_SRC_ATTR && xr.rcol[i].derive == 0 {
                    n += col_slots(s, &xr.rcol[i])?;
                }
            }
        }
        if !spec.vqual.is_null() {
            n += (SIFT_AGG_MAX_COLS * SIFT_COL_MAX_LANES) as i32;
        }
        Ok(n.max(1))
    }
}
