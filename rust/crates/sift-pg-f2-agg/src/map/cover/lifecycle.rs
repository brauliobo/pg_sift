use crate::common::{err_failed, err_status, finish_out, host_alloc_in};
use crate::consts::SAGG_SRC_DIM;
pub(crate) use crate::leaf::ops::{sift_pg_map_mem_init_validation, sift_pg_map_sink_is_scope};
use crate::leaf::trampolines::sift_derived_list_close_mvcc_cache;
use crate::map::abi::{CMapPreagg, CMapTwoExtPlan, CMapUnRun, SIFT_AGG_MAX_KEYS};
use crate::map::bind::{map_list_lookup_init_rs, map_open_stored_rs, sift_agg_elem_eval_cols};
use crate::map::contract::{
    map_preagg_spec_ok_rs, sift_pg_map_elem_eval_open, sift_pg_map_elem_filter_only,
};
use crate::map::dim::{
    map_dim_close_rs, map_dim_init_rs, map_notnull_col_rs, sift_pg_map_list_nth,
};
use crate::map::emit::{
    MemoryContextDelete, sift_f2agg_mcxt_create, sift_pg_map_derived_list_release,
    sift_pg_map_list_len,
};
use crate::map_helpers::map_spec_nvec;
use crate::preagg::elem_month::plan::sift_agg_preagg_star_vec_type;
use crate::source::totals::CAggAcc;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SAGG_COUNT_ROWS;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_agg_exec::{CSiftStrView, CSiftVec};
use sift_pg_base::abi::consts::SAGG_J_RANGE_SMALL;
use sift_pg_f2_storage::storage::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use sift_vec::{VEC_LEN, VEC_WORDS};
unsafe extern "C" {
    fn sift_derived_list_close_validations(validations: *mut c_void);
}
#[inline]
unsafe fn sift_agg_key_generic(spec: *const CSiftAggSpec, key: *const CSiftAggCol) -> bool {
    unsafe { sift_pg_agg_plan::plan::node::datum::sift_agg_key_generic(spec, key) }
}
#[inline]
unsafe fn sift_preagg_stored_close(stored: *mut c_void) {
    unsafe { crate::preagg::core::source_ledger::sift_preagg_stored_close(stored.cast()) };
}
pub unsafe fn sift_rs_map_preagg_begin(
    u: *mut CMapUnRun,
    out: *mut *mut CMapPreagg,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut res: *mut CMapPreagg = ptr::null_mut();
        let _ = {
            let _f = || {
                if u.is_null() {
                    return Ok(());
                }
                {
                    let ur = &mut *u;
                    let spec = ur.spec;
                    let (sr, pipe) = (&*spec, &*ur.pipe);
                    if ur.where_empty
                        || (!pipe.sink.is_null() && !sift_pg_map_sink_is_scope(pipe.sink))
                        || !pipe.rows.is_null()
                        || (!(*ur.x).r#where.is_null() && !ur.where_preds)
                    {
                        return Ok(());
                    }
                    let nn_col = map_notnull_col_rs(&*spec);
                    let eev = if nn_col < 0 { ur.eev } else { ptr::null_mut() };
                    let mut list_ext: CMapTwoExtPlan = core::mem::zeroed();
                    let (mut is_list_lookup, mut dims) = (false, 0u64);
                    if !map_preagg_spec_ok_rs(spec, eev, &mut dims, err) {
                        return_on_error!(err, Ok(()));
                        if !map_list_lookup_init_rs(u, spec, eev, &mut dims, &mut list_ext, err)
                            || err_failed(err)
                        {
                            return Ok(());
                        }
                        is_list_lookup = true;
                    }
                    let mut common_mask = !0u32;
                    for s in 0..(sr.nsets.max(0) as usize) {
                        common_mask &= *sr.set_mask.add(s);
                    }
                    let m = host_alloc_in(
                        ptr::null_mut::<HostMemCtx>(),
                        size_of::<CMapPreagg>(),
                        8,
                        true,
                    )
                    .cast::<CMapPreagg>();
                    if m.is_null() {
                        return Ok(());
                    }
                    let mr = &mut *m;
                    mr.u = u;
                    mr.spec = spec;
                    mr.dims = dims;
                    mr.fonly = if is_list_lookup {
                        0
                    } else {
                        sift_pg_map_elem_filter_only(&*spec, eev)
                    };
                    mr.eev = eev;
                    mr.nn_col = nn_col;
                    mr.range_dim = -1;
                    mr.range_leaf = -1;
                    mr.month_key_idx = -1;
                    mr.month_leaf = -1;
                    if is_list_lookup {
                        let le = host_alloc_in(
                            ptr::null_mut::<HostMemCtx>(),
                            size_of::<CMapTwoExtPlan>(),
                            8,
                            false,
                        )
                        .cast::<CMapTwoExtPlan>();
                        if le.is_null() {
                            crate::common::host_free_ptr(m);
                            return Ok(());
                        }
                        *le = list_ext;
                        mr.list_ext = le;
                        if !(*le).mapped_elem_quals.is_null() {
                            mr.mapped_eev =
                                sift_pg_map_elem_eval_open((*le).mapped_elem_quals, err);
                            return_on_error!(err, Ok(()));
                            mr.mapped_eev_cols = sift_agg_elem_eval_cols(mr.mapped_eev);
                        }
                        sift_pg_map_mem_init_validation(mr.validation_mem.as_mut_ptr().cast(), err);
                        return_on_error!(err, Ok(()));
                        mr.list_bind.u = u.cast();
                        mr.list_bind.ext = le.cast();
                        mr.list_bind.cache_cx = crate::map::fold::sift_pg_map_chunk_cx(m.cast());
                        mr.list_bind.validation_mem = mr.validation_mem.as_mut_ptr().cast();
                    }
                    for j in 0..(sr.naggs.max(0) as usize) {
                        if (*sr.agg.add(j)).kind == SAGG_COUNT_ROWS {
                            mr.has_count_rows = true;
                        }
                    }
                    for d in 0..((*ur.x).ndims.max(0) as usize) {
                        if (*ur.x).dim[d].mode == SAGG_J_RANGE_SMALL {
                            mr.range_dim = d as c_int;
                            let fslot = pipe.fslot[d][0] as usize;
                            mr.range_leaf = (*ur.cols.add(fslot)).leaf;
                            break;
                        }
                    }
                    let nkeys = sr.nkeys.clamp(0, SIFT_AGG_MAX_KEYS as c_int) as usize;
                    for (i, k) in sift_pg_base::guard::opt_slice(sr.key, nkeys)
                        .iter()
                        .enumerate()
                    {
                        mr.rpay[i] = if mr.range_dim >= 0
                            && k.derive == 0
                            && k.src == SAGG_SRC_DIM
                            && k.dim == mr.range_dim
                        {
                            k.slot
                        } else {
                            -1
                        };
                        mr.dist_rpay[i] = if sr.nsets == 0 || ((common_mask >> i) & 1) != 0 {
                            mr.rpay[i]
                        } else {
                            -1
                        };
                        if mr.rpay[i] >= 0 && mr.has_count_rows && sift_agg_key_generic(spec, k) {
                            crate::common::host_free_ptr(m);
                            return Ok(());
                        }
                    }
                    if !map_dim_init_rs(m, err) || err_failed(err) {
                        if !mr.list_ext.is_null() {
                            (crate::host().sift_mem_end)(mr.validation_mem.as_mut_ptr().cast());
                        }
                        map_dim_close_rs(m);
                        crate::common::host_free_ptr(m);
                        return Ok(());
                    }
                    let nkeys_alloc = nkeys.max(1);
                    let nvec_alloc = map_spec_nvec(&*spec).max(1);
                    mr.keyvec =
                        host_alloc_in(ptr::null_mut::<HostMemCtx>(), nkeys_alloc * 8, 8, true)
                            .cast::<*mut CSiftVec>();
                    mr.argvec =
                        host_alloc_in(ptr::null_mut::<HostMemCtx>(), nvec_alloc * 8, 8, true)
                            .cast::<*mut CSiftVec>();
                    if mr.range_dim >= 0 {
                        let dim = pipe.dim[mr.range_dim as usize];
                        for i in 0..nkeys {
                            if mr.rpay[i] >= 0 {
                                let vt = sift_agg_preagg_star_vec_type(dim.cast(), mr.rpay[i]);
                                let w = sift_pg_agg_exec::gather::sift_gather_width(vt);
                                mr.rvalid[i] = host_alloc_in(
                                    ptr::null_mut::<HostMemCtx>(),
                                    VEC_WORDS * 8,
                                    8,
                                    true,
                                )
                                .cast::<u64>();
                                let data = host_alloc_in(
                                    ptr::null_mut::<HostMemCtx>(),
                                    VEC_LEN * w + SIFT_VEC_PAD,
                                    SIFT_VEC_ALIGN,
                                    false,
                                );
                                mr.rvec[i] = crate::common::make_sift_vec(
                                    data,
                                    mr.rvalid[i],
                                    0,
                                    false,
                                    true,
                                    vt,
                                    ptr::null(),
                                );
                            }
                        }
                    }
                    if ur.ps.npred > 0 {
                        let m_cx = crate::map::fold::sift_pg_map_chunk_cx(m.cast());
                        mr.psets =
                            crate::source::pred::set::sift_f2_pred_sets_new(m_cx, ur.ps.npred)
                                .cast();
                    }
                    let elem_w = size_of::<CSiftStrView>().max(size_of::<i64>());
                    let nel = ur.nel.clamp(0, 16) as usize;
                    for c in 0..nel {
                        let data = host_alloc_in(
                            ptr::null_mut::<HostMemCtx>(),
                            VEC_LEN * elem_w + SIFT_VEC_PAD,
                            SIFT_VEC_ALIGN,
                            false,
                        );
                        let valid = host_alloc_in(
                            ptr::null_mut::<HostMemCtx>(),
                            (VEC_WORDS + 1) * 8,
                            8,
                            true,
                        )
                        .cast::<u64>();
                        mr.ev[c] = crate::common::make_sift_vec(
                            data,
                            valid,
                            0,
                            false,
                            true,
                            ur.st[0].etype[c],
                            ptr::null(),
                        );
                    }
                    let dv_data = host_alloc_in(
                        ptr::null_mut::<HostMemCtx>(),
                        VEC_LEN * elem_w + SIFT_VEC_PAD,
                        SIFT_VEC_ALIGN,
                        false,
                    );
                    mr.dv = crate::common::make_sift_vec(
                        dv_data,
                        ptr::null_mut(),
                        0,
                        true,
                        true,
                        0,
                        ptr::null(),
                    );
                    let naggs_alloc = (sr.naggs.max(1)) as usize;
                    mr.acc = host_alloc_in(
                        ptr::null_mut::<HostMemCtx>(),
                        VEC_LEN * naggs_alloc * size_of::<CAggAcc>(),
                        8,
                        false,
                    )
                    .cast::<CAggAcc>();
                    mr.dist_aggs =
                        host_alloc_in(ptr::null_mut::<HostMemCtx>(), naggs_alloc * 4, 4, false)
                            .cast::<c_int>();
                    mr.dist_seen =
                        host_alloc_in(ptr::null_mut::<HostMemCtx>(), naggs_alloc, 1, false)
                            .cast::<bool>();
                    mr.pcx = sift_f2agg_mcxt_create(
                        ptr::null_mut(),
                        c"sift agg map preagg part".as_ptr(),
                        err,
                    )
                    .cast();
                    mr.bcx = sift_f2agg_mcxt_create(
                        ptr::null_mut(),
                        c"sift agg map preagg binding".as_ptr(),
                        err,
                    )
                    .cast();
                    mr.payload_cx = sift_f2agg_mcxt_create(
                        ptr::null_mut(),
                        c"sift agg map preagg payload".as_ptr(),
                        err,
                    )
                    .cast();
                    mr.gcx = sift_f2agg_mcxt_create(
                        ptr::null_mut(),
                        c"sift agg map preagg granule".as_ptr(),
                        err,
                    )
                    .cast();
                    return_on_error!(err, Ok(()));
                    map_open_stored_rs(m, err);
                    if !err_failed(err) {
                        res = m;
                    }
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        finish_out(out, err, res)
    }
}
pub unsafe fn sift_rs_map_preagg_end(m: *mut CMapPreagg, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let _ = {
            let _f = || {
                if m.is_null() {
                    return Ok(());
                }
                {
                    let mr = &mut *m;
                    crate::preagg::core::sift_preagg_report_misses(mr.misses.as_ptr().cast());
                    sift_pg_map_derived_list_release(&mut mr.cur_derived);
                    for i in 0..(mr.part_cache_n.max(0) as usize) {
                        let ce = &mut *mr.part_cache.add(i);
                        sift_pg_map_derived_list_release(&mut ce.derived);
                    }
                    if !mr.list_ext.is_null() {
                        sift_derived_list_close_validations(mr.list_bind.validations);
                        sift_derived_list_close_mvcc_cache(mr.list_bind.mvcc_cache);
                        (crate::host().sift_mem_end)(mr.validation_mem.as_mut_ptr().cast());
                    }
                    let nstored = sift_pg_map_list_len(mr.stored.cast());
                    for i in 0..nstored {
                        sift_preagg_stored_close(sift_pg_map_list_nth(mr.stored.cast(), i));
                    }
                    map_dim_close_rs(m);
                    MemoryContextDelete(mr.pcx.cast());
                    MemoryContextDelete(mr.bcx);
                    MemoryContextDelete(mr.payload_cx);
                    MemoryContextDelete(mr.gcx.cast());
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        err_status(err)
    }
}
