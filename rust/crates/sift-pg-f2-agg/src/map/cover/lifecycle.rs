use crate::common::call_eb;
use crate::common::{err_status, finish_out};
use crate::consts::SAGG_SRC_DIM;
pub(crate) use crate::leaf::ops::{sift_pg_map_mem_init_validation, sift_pg_map_sink_is_scope};
use crate::leaf::trampolines::sift_derived_list_close_mvcc_cache;
use crate::map::abi::{CMapPreagg, CSiftTwoExtPlan, CUnRun, SIFT_AGG_MAX_KEYS};
use crate::map::bind::{map_list_lookup_init_rs, map_open_stored_rs, sift_agg_elem_eval_cols};
use crate::map::contract::{map_preagg_spec_ok_rs, sift_pg_map_elem_eval_open, sift_pg_map_elem_filter_only};
use crate::map::dim::{map_dim_close_rs, map_dim_init_rs, map_notnull_col_rs};
use crate::map::emit::{MemoryContextDelete, sift_f2agg_mcxt_create, sift_pg_map_derived_list_release};
use crate::map::run::MapRun;
use crate::preagg::core::misses::Misses;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::agg::SAGG_COUNT_ROWS;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_agg_exec::{CSiftStrView, CSiftVec};
use sift_pg_base::abi::consts::SAGG_J_RANGE_SMALL;
use sift_pg_base::pg::mem::palloc_aligned_in_checked;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_f2_storage::storage::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use sift_vec::{VEC_LEN, VEC_WORDS};
#[inline]
unsafe fn sift_agg_key_generic(spec: *const CSiftAggSpec, key: *const CSiftAggCol) -> bool {
    unsafe { sift_pg_agg_plan::plan::node::datum::sift_agg_key_generic(spec, key) }
}
#[inline]
unsafe fn sift_preagg_stored_close(stored: *mut sift_abi::handles::SiftPreaggStored) {
    unsafe { crate::preagg::core::source_ledger::sift_preagg_stored_close(stored.cast()) };
}
pub unsafe fn sift_rs_map_preagg_begin(
    run: *mut sift_abi::handles::UnRun,
    out: *mut *mut sift_abi::handles::SiftAggMapPreagg,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (u, mut res) = (run.cast::<CUnRun>(), ptr::null_mut::<CMapPreagg<'_>>());
    let _ = {
        let _f = || {
            if u.is_null() {
                return Ok(());
            }
            unsafe {
                let ur = &*u;
                let run = MapRun::new(u);
                let spec = ur.spec;
                let sr = run.spec();
                let pipe = &*ur.pipe;
                if ur.where_empty
                    || (!pipe.sink.is_null() && !sift_pg_map_sink_is_scope(pipe.sink))
                    || !pipe.rows.is_null()
                    || (!run.ext().r#where.is_null() && !ur.where_preds)
                {
                    return Ok(());
                }
                let nn_col = map_notnull_col_rs(&*spec);
                let eev = if nn_col < 0 { ur.eev } else { ptr::null_mut() };
                let mut list_ext: CSiftTwoExtPlan = sift_pg_base::zero::FromZeros::new_zeroed();
                let mut is_list_lookup = false;
                let mut dims = 0u64;
                if !map_preagg_spec_ok_rs(spec, eev, &mut dims)? {
                    if !map_list_lookup_init_rs(u, spec, eev, &mut dims, &mut list_ext)? {
                        return Ok(());
                    }
                    is_list_lookup = true;
                }
                let m = palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), size_of::<CMapPreagg<'_>>(), 8, true)?
                    .cast::<CMapPreagg<'_>>();
                let run: &MapRun<'_> = McxtRef::from_raw(ptr::null_mut()).alloc(run)?;
                (&raw mut (*m).run).write(run);
                (&raw mut (*m).misses).write(Misses::default());
                let mr = &mut *m;
                mr.dims = dims;
                mr.fonly = if is_list_lookup { 0 } else { sift_pg_map_elem_filter_only(spec, eev) };
                mr.eev = eev;
                mr.nn_col = nn_col;
                mr.range_dim = -1;
                mr.range_leaf = -1;
                mr.month_key_idx = -1;
                mr.month_leaf = -1;
                if is_list_lookup {
                    let le = palloc_aligned_in_checked(
                        ptr::null_mut::<HostMemCtx>(),
                        size_of::<CSiftTwoExtPlan>(),
                        8,
                        false,
                    )?
                    .cast::<CSiftTwoExtPlan>();
                    *le = list_ext;
                    mr.list_ext = le;
                    if !(*le).mapped_elem_quals.is_null() {
                        mr.mapped_eev = sift_pg_map_elem_eval_open((*le).mapped_elem_quals.cast())?;
                        mr.mapped_eev_cols = sift_agg_elem_eval_cols(mr.mapped_eev);
                    }
                    sift_pg_map_mem_init_validation(&raw mut mr.validation_mem)?;
                    mr.list_bind.u = u.cast();
                    mr.list_bind.ext = le.cast();
                    mr.list_bind.cache_cx = crate::leaf::ops::sift_pg_map_chunk_cx(ptr::from_mut(mr).cast());
                    mr.list_bind.validation_mem = (&raw mut mr.validation_mem).cast();
                }
                for j in 0..sr.calls.len() {
                    if sr.calls[j].kind == SAGG_COUNT_ROWS {
                        mr.has_count_rows = true;
                    }
                }
                for d in 0..(run.ext().ndims.max(0) as usize) {
                    if run.ext().dim[d].mode == SAGG_J_RANGE_SMALL {
                        mr.range_dim = d as c_int;
                        let fslot = pipe.fslot[d][0] as usize;
                        mr.range_leaf = run.cols()[fslot].leaf;
                        break;
                    }
                }
                let nkeys = sr.keys.count().clamp(0, SIFT_AGG_MAX_KEYS as c_int) as usize;
                for (i, k) in sr.keys[..nkeys].iter().enumerate() {
                    mr.rpay[i] = if mr.range_dim >= 0 && k.derive == 0 && k.src == SAGG_SRC_DIM && k.dim == mr.range_dim
                    {
                        k.slot
                    } else {
                        -1
                    };
                    mr.dist_rpay[i] = if ((run.common_keys() >> i) & 1) != 0 { mr.rpay[i] } else { -1 };
                    if mr.rpay[i] >= 0 && mr.has_count_rows && sift_agg_key_generic(spec, k) {
                        crate::common::host_free_ptr(m);
                        return Ok(());
                    }
                }
                let dims_open = map_dim_init_rs(mr);
                if !matches!(dims_open, Ok(true)) {
                    if !mr.list_ext.is_null() {
                        (crate::host().sift_mem_end)(&raw mut mr.validation_mem);
                    }
                    map_dim_close_rs(mr);
                    crate::common::host_free_ptr(m);
                    return dims_open.map(drop);
                }
                let nkeys_alloc = nkeys.max(1);
                let nvec_alloc = (*spec).vectors().max(1);
                mr.keyvec = palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), nkeys_alloc * 8, 8, true)?
                    .cast::<*mut CSiftVec>();
                mr.argvec = palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), nvec_alloc * 8, 8, true)?
                    .cast::<*mut CSiftVec>();
                if mr.range_dim >= 0 {
                    let dim = mr.run.dim(mr.range_dim);
                    for i in 0..nkeys {
                        if let Ok(pay) = usize::try_from(mr.rpay[i]) {
                            let vt = dim.pay_vec_type(pay);
                            let w = sift_pg_agg_exec::gather::sift_gather_width(vt);
                            mr.rvalid[i] =
                                palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), VEC_WORDS * 8, 8, true)?
                                    .cast::<u64>();
                            let data = palloc_aligned_in_checked(
                                ptr::null_mut::<HostMemCtx>(),
                                VEC_LEN * w + SIFT_VEC_PAD,
                                SIFT_VEC_ALIGN,
                                false,
                            )?;
                            mr.rvec[i] = crate::common::make_sift_vec(
                                data.cast(),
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
                if run.npred() > 0 {
                    let m_cx = crate::leaf::ops::sift_pg_map_chunk_cx(ptr::from_mut(mr).cast());
                    mr.psets = crate::source::pred::set::sift_f2_pred_sets_new(m_cx, run.npred()).cast();
                }
                let elem_w = size_of::<CSiftStrView>().max(size_of::<i64>());
                let nel = run.nel().clamp(0, 16) as usize;
                for c in 0..nel {
                    let data = palloc_aligned_in_checked(
                        ptr::null_mut::<HostMemCtx>(),
                        VEC_LEN * elem_w + SIFT_VEC_PAD,
                        SIFT_VEC_ALIGN,
                        false,
                    )?;
                    let valid = palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), (VEC_WORDS + 1) * 8, 8, true)?
                        .cast::<u64>();
                    mr.ev[c] = crate::common::make_sift_vec(
                        data.cast(),
                        valid,
                        0,
                        false,
                        true,
                        ur.st[0].etype[c],
                        ptr::null(),
                    );
                }
                let dv_data = palloc_aligned_in_checked(
                    ptr::null_mut::<HostMemCtx>(),
                    VEC_LEN * elem_w + SIFT_VEC_PAD,
                    SIFT_VEC_ALIGN,
                    false,
                )?;
                mr.dv = crate::common::make_sift_vec(dv_data.cast(), ptr::null_mut(), 0, true, true, 0, ptr::null());
                let naggs_alloc = (sr.calls.count().max(1)) as usize;
                mr.acc = palloc_aligned_in_checked(
                    ptr::null_mut::<HostMemCtx>(),
                    VEC_LEN * naggs_alloc * size_of::<Acc>(),
                    8,
                    false,
                )?
                .cast::<Acc>();
                mr.dist_aggs = palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), naggs_alloc * 4, 4, false)?
                    .cast::<c_int>();
                mr.dist_seen =
                    palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), naggs_alloc, 1, false)?.cast::<bool>();
                let context =
                    |name: &core::ffi::CStr| call_eb(|eb| sift_f2agg_mcxt_create(ptr::null_mut(), name.as_ptr(), eb));
                mr.pcx = context(c"sift agg map preagg part")?.cast();
                mr.bcx = context(c"sift agg map preagg binding")?.cast();
                mr.payload_cx = context(c"sift agg map preagg payload")?.cast();
                mr.gcx = context(c"sift agg map preagg granule")?.cast();
                map_open_stored_rs(mr)?;
                res = m;
            }
            Ok(())
        };
        unsafe { crate::guard::run_ffi(err, _f) }
    };
    unsafe { finish_out(out, err, res.cast()) }
}
pub unsafe fn sift_rs_map_preagg_end(
    map: *mut sift_abi::handles::SiftAggMapPreagg,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let m = map.cast::<CMapPreagg<'_>>();
    let _ = {
        let _f = || {
            if m.is_null() {
                return Ok(());
            }
            unsafe {
                let mr = &mut *m;
                let mut res = mr.misses.report();
                sift_pg_map_derived_list_release(&mut mr.cur_derived);
                for i in 0..(mr.part_cache_n.max(0) as usize) {
                    let ce = &mut *mr.part_cache.add(i);
                    sift_pg_map_derived_list_release(&mut ce.derived);
                }
                if !mr.list_ext.is_null() {
                    let closing = crate::two::fill::derived::close_validations_rs(mr.list_bind.validations.cast());
                    res = crate::common::closed(res, closing);
                    sift_derived_list_close_mvcc_cache(mr.list_bind.mvcc_cache.cast());
                    (crate::host().sift_mem_end)(&raw mut mr.validation_mem);
                }
                for st in sift_pg_base::pg::ast::list_iter_ptr::<core::ffi::c_void>(mr.stored.cast()) {
                    sift_preagg_stored_close(st.cast());
                }
                map_dim_close_rs(mr);
                MemoryContextDelete(mr.pcx.cast());
                MemoryContextDelete(mr.bcx);
                MemoryContextDelete(mr.payload_cx);
                MemoryContextDelete(mr.gcx.cast());
                res
            }
        };
        unsafe { crate::guard::run_ffi(err, _f) }
    };
    err_status(err)
}
