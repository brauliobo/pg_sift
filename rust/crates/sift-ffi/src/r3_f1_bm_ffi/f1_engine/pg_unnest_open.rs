//! `SIFT_HOST_TRY`-guarded Format 1 LATERAL unnest setup, cube/count extraction,
//! and source open/next/close ops (`sift_cpg_un_op` cases 1..=9).

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg_core::plan::star_run_exports::sift_agg_star_joins_none;
use crate::agg_core_b_ffi::pipe_exec::sift_agg_key_takes_nan;
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::flip2_f1::ctest::SiftColPredC;
use crate::flip2_f1::store_card::SiftSrcLayoutC;
use crate::ile_ffi::host_spec::sift_agg_xdim_key_col;
use crate::plan_pg_ffi::sift_agg_class;
use crate::r3_aex_ffi::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use crate::r3_aex_ffi::unnest_plan_ffi::{sift_agg_elem_int_bits, sift_agg_elem_read_type};
use crate::r3_apv_ffi::pipe_ffi::exports::sift_agg_vec_col;
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_f1_bm_ffi::check_host_st;
use crate::r3_f1_bm_ffi::f1_engine::pg_cal_key::SiftAggPgItemC;
use crate::r3_f1_bm_ffi::f1_engine::pg_preagg_pred::{sift_f1_zone_tests_preds, zone_tests_impl};
use crate::r3_f1_bm_ffi::f1_engine::pg_unnest::{
    F1UnnestArmMap, INNER_VAR, SAGG_C_F64, SAGG_COUNT_STAR, SAGG_E_EACH, SAGG_E_EACH_TEXT,
    SAGG_E_ELEMS_TEXT, SAGG_E_MEMBERS, SAGG_E_PATH, SAGG_E_RECORDSET, SAGG_E_UNNEST, SAGG_SRC_ATTR,
    SIFT_AGG_XCMPS, SIFT_AGG_XELEM_COLS, SIFT_AGG_XFLAG_VATT, SIFT_COLOP_ISNULL, SIFT_COLOP_LT,
    SIFT_VEC_LEN, SIFT_VEC_WORDS, SVD_PG_EXPR, SiftColPruneC, UnRun, new_unrun_zeroed, un_add_col,
    un_bq_col_tramp, un_cnt_offer_tramp, un_col_idx_tramp, un_col_index_impl, un_col_vec_type,
    un_cube_offer_tramp, un_heap_att, un_heap_column, un_heap_expr, un_reads_batch, un_scan,
    un_test_col_tramp, un_vec_type,
};
use crate::r3_f1_bm_ffi::f1_engine::unnest_driver::{UnCountBindInC, UnCubeBindInC};
use crate::r3_f1_bm_ffi::f1_engine::{
    sift_agg_col_is_flag, sift_agg_elem_fn_tests_only, sift_agg_ext_stream,
    sift_agg_ext_stream_array, sift_agg_ext_stream_names, sift_agg_key_bin_ptr, sift_agg_spec_nvec,
    sift_agg_vec_takes_nan, sift_agg_xdim_key_is_col,
};
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, f1a2_try};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    call3, call3_infallible, cur_mcxt, list_len, list_nth_ptr, mcxt_delete, mcxt_switch, palloc_cur,
};
use crate::r3_f1_ws_ffi::abi::SiftF1ElemSpecC;
use crate::r3_f1_ws_ffi::abi_src::SiftAggInputC;
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1, call1_infallible, status_from_res};
use crate::r3_f1_ws_ffi::store_ops_elem::{sift_f1_elem_spec, sift_f1_image_spec};
use crate::r3_f1_ws_ffi::store_ops_zone::sift_f1_spec_scan;
use crate::unnest_pg::abi::{CSiftUnColumn, CSiftUnLayout};
use crate::unnest_pg::test_eval::{sift_agg_elem_leaf_pred, sift_agg_ext_required_elems};
use crate::unnest_pg::unnest_a::sift_agg_elem_null_cast_raises;

#[repr(C)]
struct SiftAggExecHeadC {
    heap_qual: *mut c_void,
    ps: *mut c_void,
}

#[repr(C)]
struct PlanStateHeadC {
    _tag: i32,
    _pad: i32,
    _plan: *mut c_void,
    state: *mut c_void,
}

#[repr(C)]
pub(super) struct SiftAggPipeHeadC {
    pub group: *mut c_void,
}

unsafe extern "C" fn drop_unrun_vec(p: *mut c_void) {
    if !p.is_null() {
        unsafe { drop(Box::from_raw(p.cast::<Vec<UnRun>>())) };
    }
}

unsafe extern "C" fn drop_armmap_vec(p: *mut c_void) {
    if !p.is_null() {
        unsafe { drop(Box::from_raw(p.cast::<Vec<F1UnnestArmMap>>())) };
    }
}

pub(super) unsafe fn un_op_open(op: c_int, c: *mut CpgCall, eb: *mut SiftErrBuf) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let c = unsafe { &mut *c };
            match op {
                1 => {
                    let n = if c.i[0] > 0 {
                        c.i[0] as usize
                    } else {
                        unsafe {
                            (*c.p[0]
                                .cast::<crate::plan_pg_ffi::plan_fuse_scope::CSiftAggFuseCohort>())
                            .narms as usize
                        }
                    };
                    c.i[0] = n as i64;
                    let mut runs: Vec<UnRun> = (0..n.max(1)).map(|_| new_unrun_zeroed()).collect();
                    let runs_ptr = runs.as_mut_ptr();
                    let raw_runs = Box::into_raw(Box::new(runs));
                    let cx = unsafe { cur_mcxt() };
                    let mut eb2 = SiftErrBuf::zeroed();
                    let mut drop_slot = ptr::null_mut();
                    check_host_st(
                        unsafe {
                            crate::r3_col_ffi::pg_prim::sift_cpg_mcxt_register_drop(
                                cx,
                                raw_runs.cast(),
                                drop_unrun_vec,
                                &mut drop_slot,
                                &mut eb2,
                            )
                        },
                        &eb2,
                    )?;
                    c.p[0] = runs_ptr.cast();
                    if n > 0 && c.p[1].is_null() {
                        let mut maps: Vec<F1UnnestArmMap> = (0..n)
                            .map(|_| unsafe {
                                MaybeUninit::<F1UnnestArmMap>::zeroed().assume_init()
                            })
                            .collect();
                        let maps_ptr = maps.as_mut_ptr();
                        let raw_maps = Box::into_raw(Box::new(maps));
                        let mut map_slot = ptr::null_mut();
                        check_host_st(
                            unsafe {
                                crate::r3_col_ffi::pg_prim::sift_cpg_mcxt_register_drop(
                                    cx,
                                    raw_maps.cast(),
                                    drop_armmap_vec,
                                    &mut map_slot,
                                    &mut eb2,
                                )
                            },
                            &eb2,
                        )?;
                        c.p[1] = maps_ptr.cast();
                        c.p[2] = unsafe { palloc_cur(size_of::<SiftAggInputC>(), true)? }.cast();
                        c.p[3] = unsafe { palloc_cur(size_of::<SiftF1ElemSpecC>(), true)? }.cast();
                    }
                }
                2 => {
                    let u = unsafe { &mut *c.p[0].cast::<UnRun>() };
                    let spec_p = c.p[1].cast::<CSiftAggSpec>();
                    let spec = unsafe { &*spec_p };
                    let g = c.p[2];
                    let (heap, index) = (c.p[3], c.p[4]);
                    let host = if spec.is_table { heap } else { index };
                    let stats = c.p[5].cast::<CSiftAggScanStats>();
                    let star = c.u[0] as usize as *mut c_void;
                    let x = unsafe { &*spec.ext };
                    *u = new_unrun_zeroed();
                    u.spec = spec_p;
                    u.star = star;
                    u.x = spec.ext;
                    u.index = index;
                    u.stats = stats;
                    u.nel = x.elem.ncols;
                    u.ntests = x.ntests;
                    u.nst = 1 + x.nstreams;
                    let mut rbcx = SiftF1APgReq::sub(0)
                        .p(0, unsafe { cur_mcxt() }.cast())
                        .p(1, c"sift f1 unnest heap rows".as_ptr().cast_mut().cast())
                        .b(1, true);
                    unsafe { call3(10, &mut rbcx)? };
                    u.bcx = rbcx.p[2].cast();
                    u.pidx = unsafe { palloc_cur(SIFT_VEC_LEN * size_of::<u32>(), false)? }.cast();
                    u.eidx = unsafe { palloc_cur(SIFT_VEC_LEN * size_of::<u32>(), false)? }.cast();
                    let mut rhs = SiftF1APgReq::sub(0).i(1, 5).p(0, heap).b(1, true);
                    unsafe { f1a2_try(2, &mut rhs)? };
                    u.heap_slot = rhs.p[1];
                    let mut res_st = SiftF1APgReq::sub(1).i(1, 1).i(2, 0).p(0, u.heap_slot);
                    unsafe { call1(3, &mut res_st)? };
                    u.estate = res_st.p[1];
                    let mut res_es = SiftF1APgReq::sub(0).i(1, 2).i(2, 5).p(0, u.estate);
                    unsafe { f1a2_try(2, &mut res_es)? };
                    let old = unsafe { mcxt_switch(res_es.p[1].cast()) };
                    let mut rex = SiftF1APgReq::sub(1)
                        .i(1, 2)
                        .i(2, 8)
                        .p(0, spec_p.cast())
                        .b(1, true);
                    let ec_res = unsafe { f1a2_try(3, &mut rex) };
                    unsafe { mcxt_switch(old) };
                    ec_res?;
                    u.econtext = rex.p[1];
                    let mut rpv = SiftF1APgReq::sub(1).i(1, 2).i(2, 0).p(0, x.heap_where);
                    unsafe { f1a2_try(3, &mut rpv)? };
                    for i in 0..unsafe { list_len(rpv.p[1]) } {
                        let v = unsafe { list_nth_ptr(rpv.p[1], i) };
                        let mut vi = SiftF1APgReq::sub(1).i(1, 0).p(0, v);
                        unsafe { call1_infallible(1, &mut vi) };
                        un_heap_att(u, vi.i32s[4] as i16);
                    }
                    if !spec.exec.is_null() {
                        u.hqual = unsafe { (*spec.exec.cast::<SiftAggExecHeadC>()).heap_qual };
                    }
                    for s in 0..u.nst as usize {
                        let el = unsafe { sift_agg_ext_stream(spec.ext, s as c_int) };
                        let elr = unsafe { &*el };
                        let arr = unsafe { sift_agg_ext_stream_array(spec.ext, s as c_int) };
                        u.st[s].el = el;
                        for k in 0..elr.ncols as usize {
                            u.st[s].etype[k] =
                                un_vec_type(unsafe { sift_agg_class(elr.col_type[k]) });
                        }
                        if elr.r#fn == SAGG_E_UNNEST {
                            u.st[s].typlen = 0;
                        } else if !sift_agg_elem_fn_tests_only(elr.r#fn) {
                            let names = unsafe { sift_agg_ext_stream_names(spec.ext, s as c_int) };
                            let mut rrf = SiftF1APgReq::sub(1)
                                .i(1, 2)
                                .i(2, 1)
                                .p(0, unsafe { cur_mcxt() }.cast())
                                .p(1, el.cast_mut().cast())
                                .p(2, names)
                                .b(0, true)
                                .b(4, s == 0 && !x.late_where.is_null());
                            unsafe { f1a2_try(3, &mut rrf)? };
                            u.st[s].rec = rrf.p[2];
                        }
                        if !arr.is_null() {
                            u.st[s].arr = unsafe { un_heap_expr(u, arr)? };
                        } else {
                            let ha = unsafe { un_heap_column(u, elr.attno)? };
                            u.st[s].heap_att = ha;
                            un_heap_att(u, ha);
                        }
                    }
                    if !u.st[0].rec.is_null() {
                        let mut rlp = SiftF1APgReq::sub(1)
                            .i(1, 2)
                            .i(2, 1)
                            .p(0, x.late_probe)
                            .p(1, x.late_where)
                            .p(2, u.estate)
                            .p(3, u.st[0].rec)
                            .b(1, true);
                        unsafe { f1a2_try(3, &mut rlp)? };
                        u.probe = rlp.p[2];
                    }
                    let mut rlpv = SiftF1APgReq::sub(1).i(1, 2).i(2, 0).p(0, x.late_probe);
                    unsafe { f1a2_try(3, &mut rlpv)? };
                    for i in 0..unsafe { list_len(rlpv.p[1]) } {
                        let v = unsafe { list_nth_ptr(rlpv.p[1], i) };
                        let mut vi = SiftF1APgReq::sub(1).i(1, 0).p(0, v);
                        unsafe { call1_infallible(1, &mut vi) };
                        if vi.i32s[3] != INNER_VAR as i32 {
                            un_heap_att(u, vi.i32s[4] as i16);
                        }
                    }
                    for i in 0..spec.nkeys as usize {
                        let k = unsafe { &*spec.key.add(i) };
                        if un_reads_batch(k) {
                            let has_bin = !sift_agg_key_bin_ptr(spec, i as c_int).is_null();
                            let tnan = unsafe { sift_agg_key_takes_nan(spec_p.cast(), i as c_int) };
                            unsafe { un_add_col(u, k, has_bin, tnan)? };
                        }
                    }
                    let nv = unsafe { sift_agg_spec_nvec(spec_p.cast()) };
                    for v in 0..nv {
                        let vc = unsafe { sift_agg_vec_col(spec_p.cast(), v) };
                        if !vc.is_null() && un_reads_batch(unsafe { &*vc }) {
                            let tnan = unsafe { sift_agg_vec_takes_nan(spec_p.cast(), v) };
                            unsafe { un_add_col(u, &*vc, false, tnan)? };
                        }
                    }
                    for d in 0..x.ndims as usize {
                        let dim = &x.dim[d];
                        for k in 0..dim.nkeys as usize {
                            if unsafe { sift_agg_xdim_key_is_col(dim, k as c_int) }
                                && dim.fsrc[k] == SAGG_SRC_ATTR
                            {
                                let kc = unsafe { sift_agg_xdim_key_col(dim, k as c_int) };
                                unsafe { un_add_col(u, &kc, false, false)? };
                            }
                        }
                    }
                    for i in 0..x.nrcol as usize {
                        let rc = &x.rcol[i];
                        if un_reads_batch(rc) {
                            unsafe { un_add_col(u, rc, false, false)? };
                        }
                    }
                    for k in 0..spec.nderive as usize {
                        let d = &spec.derive[k];
                        if d.kind == SVD_PG_EXPR {
                            let mut it: SiftAggPgItemC =
                                unsafe { MaybeUninit::zeroed().assume_init() };
                            let mut ri = SiftF1APgReq::sub(1)
                                .i(1, 1)
                                .i(2, 0)
                                .p(0, spec_p.cast())
                                .p(1, ptr::from_ref(d).cast_mut().cast())
                                .p(2, ptr::from_mut(&mut it).cast());
                            unsafe { f1a2_try(3, &mut ri)? };
                            for j in 0..it.nin as usize {
                                if un_reads_batch(&it.col[j]) {
                                    unsafe { un_add_col(u, &it.col[j], false, true)? };
                                }
                            }
                            continue;
                        }
                        for j in 0..=(d.ncond as usize) {
                            let dc = if j == 0 { &d.src } else { &d.cond[j - 1] };
                            if un_reads_batch(dc) {
                                unsafe { un_add_col(u, dc, false, false)? };
                            }
                        }
                    }
                    if !x.r#where.is_null() {
                        for i in 0..spec.nfcols as usize {
                            let fc = &spec.fcol[i];
                            if un_reads_batch(fc) {
                                unsafe { un_add_col(u, fc, false, true)? };
                            }
                        }
                    }
                    for k in 0..u.ntests as usize {
                        let tk = &x.test[k];
                        for j in 0..tk.ncmps as usize {
                            let mut outer: CSiftAggCol =
                                unsafe { MaybeUninit::zeroed().assume_init() };
                            outer.attno = tk.cmp[j].outer;
                            outer.typid = tk.cmp[j].outer_type;
                            u.outer_slot[k * SIFT_AGG_XCMPS + j] =
                                unsafe { un_col_index_impl(u, &outer, false)? };
                        }
                    }
                    if !x.r#where.is_null() {
                        let mut rcb = SiftF1APgReq::sub(1)
                            .i(1, 2)
                            .i(2, 10)
                            .p(0, unsafe { cur_mcxt() }.cast())
                            .p(1, x.r#where)
                            .p(2, spec_p.cast())
                            .p(3, u.where_clause.as_mut_ptr().cast())
                            .b(1, true);
                        unsafe { f1a2_try(3, &mut rcb)? };
                        u.has_where = true;
                        if !rcb.b[0] {
                            return Err(SiftError::Invariant {
                                msg: "the WHERE clause of the aggregate scan of an unnest compiled when it was planned".into(),
                            });
                        }
                        let nf = spec.nfcols.max(1) as usize;
                        u.wvecs = vec![ptr::null_mut(); nf];
                        u.wcol = vec![-1; nf];
                        for i in 0..spec.nfcols as usize {
                            let fc = &spec.fcol[i];
                            u.wcol[i] = if un_reads_batch(fc) {
                                unsafe { un_col_index_impl(u, fc, false)? }
                            } else {
                                -1
                            };
                            if sift_agg_col_is_flag(fc) {
                                let k = (fc.attno - SIFT_AGG_XFLAG_VATT) as usize;
                                u.flag_where[k] = true;
                                u.where_flags = true;
                                u.wvecs[i] = ptr::addr_of_mut!(u.flagv[k]);
                            }
                        }
                    }
                    if !x.elem_where.is_null() {
                        let mut ree = SiftF1APgReq::sub(1)
                            .i(1, 2)
                            .i(2, 1)
                            .p(0, unsafe { cur_mcxt() }.cast())
                            .p(1, x.elem_where)
                            .b(2, true);
                        unsafe { f1a2_try(3, &mut ree)? };
                        u.eev = ree.p[2];
                    }
                    if !spec.vqual.is_null() {
                        let mut inp: SiftAggInputC = unsafe { MaybeUninit::zeroed().assume_init() };
                        let mut rini = SiftF1APgReq::sub(1)
                            .i(1, 0)
                            .i(2, 5)
                            .p(0, ptr::from_mut(&mut inp).cast())
                            .p(1, host)
                            .b(0, spec.is_table)
                            .b(1, !spec.is_table);
                        unsafe { f1a2_try(3, &mut rini)? };
                        let mut rbq = SiftF1APgReq::sub(1)
                            .i(1, 2)
                            .i(2, 1)
                            .p(0, unsafe { cur_mcxt() }.cast())
                            .p(1, spec.vqual)
                            .p(2, ptr::from_mut(&mut inp).cast())
                            .p(3, ptr::from_mut(u).cast())
                            .p(4, spec.exec)
                            .p(5, un_bq_col_tramp as usize as *mut c_void)
                            .b(3, spec.vqual_ordered);
                        unsafe { f1a2_try(3, &mut rbq)? };
                        u.bq = rbq.p[2];
                    }
                    if u.ntests > 0 {
                        let mut rrt = SiftF1APgReq::sub(1)
                            .i(1, 2)
                            .i(2, 8)
                            .p(0, unsafe { cur_mcxt() }.cast())
                            .p(1, spec_p.cast())
                            .b(0, true);
                        unsafe { f1a2_try(3, &mut rrt)? };
                        u.tests = rrt.p[1];
                        let mut rpb = SiftF1APgReq::sub(1).i(1, 2).i(2, 8).p(0, spec.ext.cast());
                        unsafe { f1a2_try(3, &mut rpb)? };
                        u.path_bounds = rpb.p[1];
                        let ntq = unsafe { list_len(x.test_quals) } as usize;
                        for k in 0..ntq {
                            let tq = unsafe { list_nth_ptr(x.test_quals, k as i32) };
                            let tk = &x.test[k];
                            for j in 0..tk.ncmps as usize {
                                let ha = unsafe { un_heap_column(u, tk.cmp[j].outer)? };
                                u.outer_att[k * SIFT_AGG_XCMPS + j] = ha;
                                un_heap_att(u, ha);
                            }
                            let snd = unsafe { list_nth_ptr(tq, 1) };
                            if !snd.is_null() {
                                let e0 = unsafe { list_nth_ptr(snd, 0) };
                                u.heap_test[k] = unsafe { un_heap_expr(u, e0)? };
                            }
                            u.flag_data[k] =
                                unsafe { palloc_cur(SIFT_VEC_LEN * size_of::<i64>(), true)? }
                                    .cast();
                            u.flag_valid[k] =
                                unsafe { palloc_cur(SIFT_VEC_WORDS * size_of::<u64>(), true)? }
                                    .cast();
                        }
                        if !u.tests.is_null() {
                            let mut rbd = SiftF1APgReq::sub(1)
                                .i(1, 2)
                                .i(2, 7)
                                .p(0, u.tests)
                                .p(1, star)
                                .p(2, ptr::from_mut(u).cast())
                                .p(3, un_test_col_tramp as usize as *mut c_void)
                                .b(1, true);
                            unsafe { f1a2_try(3, &mut rbd)? };
                        }
                    }
                    let cols_v: Vec<CSiftUnColumn> = (0..u.ncols as usize)
                        .map(|i| CSiftUnColumn {
                            r#type: un_col_vec_type(&u.cols[i]),
                            month: u.cols[i].month,
                            nan_refused: u.cols[i].nan_refused,
                        })
                        .collect();
                    let layout = CSiftUnLayout {
                        cols: cols_v.as_ptr(),
                        etype: u.st[0].etype.as_ptr(),
                        ndims: if x.elem.semi { x.ndims } else { x.nmain },
                        index: Some(un_col_idx_tramp),
                        arg: ptr::from_mut(u).cast(),
                    };
                    u.em.spec = spec_p;
                    u.em.obs = ptr::addr_of_mut!(u.obs);
                    u.em.ncols = u.ncols;
                    u.em.eused = u.eused.as_mut_ptr();
                    u.em.flag_used = u.flag_used.as_mut_ptr();
                    u.em.flagv = u.flagv.as_ptr().cast();
                    u.em.pidx = u.pidx;
                    u.em.eidx = u.eidx;
                    u.em.probe = u.probe;
                    u.em.econtext = u.econtext;
                    let mut rsu = SiftF1APgReq::sub(1)
                        .i(1, 2)
                        .i(2, 6)
                        .p(0, ptr::addr_of_mut!(u.em).cast())
                        .p(1, ptr::from_ref(&layout).cast_mut().cast())
                        .p(2, g)
                        .p(3, star)
                        .b(0, true);
                    unsafe { f1a2_try(3, &mut rsu)? };
                    u.pipe = u.em.pipe;
                    u.row_slot = u.em.row_slot;

                    let mut rlay = SiftF1APgReq::sub(1)
                        .i(1, 0)
                        .i(2, 1)
                        .p(0, host)
                        .b(0, spec.is_table);
                    unsafe { f1a2_try(2, &mut rlay)? };
                    let lay = rlay.p[3].cast::<SiftSrcLayoutC>();
                    let mut rini = SiftF1APgReq::sub(1)
                        .i(1, 0)
                        .i(2, 5)
                        .p(0, ptr::addr_of_mut!(u.r#in).cast())
                        .p(1, host)
                        .b(0, spec.is_table)
                        .b(1, !spec.is_table);
                    unsafe { f1a2_try(3, &mut rini)? };
                    for i in 0..u.ncols as usize {
                        u.r#in.col[i] = unsafe { MaybeUninit::zeroed().assume_init() };
                        u.r#in.col[i].attno = u.cols[i].attno as i16;
                        u.r#in.col[i].typid = u.cols[i].typid;
                        u.r#in.col[i].scale = u.cols[i].scale as i16;
                        u.r#in.col[i].r#type = un_col_vec_type(&u.cols[i]) as c_int;
                    }
                    u.r#in.ncols = u.ncols;
                    u.has_elems = true;
                    for s in 0..u.nst as usize {
                        let el = unsafe { &*u.st[s].el };
                        let mut typ = [0i32; SIFT_AGG_XELEM_COLS];
                        let mut leaf = [0i32; SIFT_AGG_XELEM_COLS];
                        for k in 0..el.ncols as usize {
                            typ[k] = un_vec_type(unsafe {
                                sift_agg_class(sift_agg_elem_read_type(el, k as c_int))
                            }) as c_int;
                        }
                        leaf.copy_from_slice(&el.col_leaf);
                        u.has_elems &= if el.image != 0 {
                            unsafe {
                                sift_f1_image_spec(
                                    lay,
                                    el.group_leaf,
                                    el.image,
                                    typ[0],
                                    &mut u.espec[s],
                                )
                            }
                        } else {
                            unsafe {
                                sift_f1_elem_spec(
                                    lay,
                                    el.group_leaf,
                                    el.ncols,
                                    leaf.as_ptr(),
                                    typ.as_ptr(),
                                    el.col_kind.as_ptr(),
                                    &mut u.espec[s],
                                )
                            }
                        };
                        u.espec[s].objects = el.r#fn == SAGG_E_RECORDSET || el.r#fn == SAGG_E_PATH;
                        u.espec[s].null_arrays = el.r#fn == SAGG_E_UNNEST;
                        u.espec[s].none_is_null = el.r#fn != SAGG_E_PATH;
                        for k in 0..el.ncols as usize {
                            u.espec[s].child_int_bits[k] =
                                unsafe { sift_agg_elem_int_bits(el, k as c_int) } as u8;
                            u.espec[s].child_null_raises[k] =
                                unsafe { sift_agg_elem_null_cast_raises(el, k as c_int) };
                        }
                    }
                    if u.has_elems && !spec.is_table {
                        let mut calls = false;
                        let eqs = unsafe { sift_agg_ext_required_elems(spec.ext, 0, &mut calls) };
                        let neqs = unsafe { list_len(eqs) } as usize;
                        let preds =
                            unsafe { palloc_cur(neqs.max(1) * size_of::<SiftColPredC>(), true)? }
                                .cast::<SiftColPredC>();
                        let vals = unsafe {
                            palloc_cur(
                                (neqs + 1)
                                    * size_of::<crate::am_table_ffi::f1_dict::SiftColValueC>(),
                                true,
                            )?
                        }
                        .cast::<crate::am_table_ffi::f1_dict::SiftColValueC>();
                        let mut n = 0usize;
                        for i in 0..neqs {
                            let o = unsafe { list_nth_ptr(eqs, i as i32) };
                            if unsafe {
                                sift_agg_elem_leaf_pred(
                                    ptr::addr_of!(x.elem),
                                    o,
                                    preds.add(n).cast(),
                                    vals.add(n).cast(),
                                )
                            } {
                                n += 1;
                            }
                        }
                        if n > 0 {
                            let held = unsafe { palloc_cur(2 * size_of::<SiftColPredC>(), true)? }
                                .cast::<SiftColPredC>();
                            let kids = unsafe { palloc_cur(3 * size_of::<SiftColPruneC>(), true)? }
                                .cast::<SiftColPruneC>();
                            let z = unsafe { palloc_cur(size_of::<SiftColPruneC>(), true)? }
                                .cast::<SiftColPruneC>();
                            unsafe {
                                (*held.add(0)).col = x.elem.group_leaf;
                                (*held.add(0)).op = SIFT_COLOP_LT as c_int;
                                (*held.add(0)).nvals = 1;
                                (*held.add(0)).vals = vals.add(n).cast();
                                (*held.add(1)).col = x.elem.group_leaf;
                                (*held.add(1)).op = SIFT_COLOP_ISNULL as c_int;
                                let make_prune = |any: bool,
                                                  nkids: c_int,
                                                  kids: *const SiftColPruneC,
                                                  preds: *const SiftColPredC,
                                                  npreds: c_int|
                                 -> SiftColPruneC {
                                    let mut p: SiftColPruneC = MaybeUninit::zeroed().assume_init();
                                    p.any = any;
                                    p.nkids = nkids;
                                    p.kids = kids;
                                    p.preds = preds;
                                    p.npreds = npreds;
                                    p
                                };
                                *kids.add(0) = make_prune(false, 0, ptr::null(), preds, n as c_int);
                                *kids.add(1) = make_prune(false, 0, ptr::null(), held.add(0), 1);
                                *kids.add(2) = make_prune(false, 0, ptr::null(), held.add(1), 1);
                                *z = make_prune(
                                    true,
                                    if calls { 3 } else { 2 },
                                    kids,
                                    ptr::null(),
                                    0,
                                );
                                u.elems = z;
                            }
                        }
                    }
                    c.p[0] = host;
                    c.p[1] = unsafe { cur_mcxt() }.cast();
                    c.b[0] = !star.is_null() && unsafe { sift_agg_star_joins_none(star.cast()) };
                }
                3 => {
                    let u = unsafe { &mut *c.p[0].cast::<UnRun>() };
                    let host = c.p[1];
                    let bi = unsafe { &mut *c.p[2].cast::<UnCubeBindInC>() };
                    let x = unsafe { &*u.x };
                    let fn_k = x.elem.r#fn;
                    let mut dims = 0u64;
                    c.b[0] = false;
                    let ok_fn = matches!(
                        fn_k,
                        SAGG_E_RECORDSET
                            | SAGG_E_ELEMS_TEXT
                            | SAGG_E_MEMBERS
                            | SAGG_E_EACH
                            | SAGG_E_EACH_TEXT
                    );
                    if u.has_elems && x.ndims == 0 && u.espec[0].image == 0 && ok_fn {
                        let mut rco = SiftF1APgReq::sub(1)
                            .i(1, 2)
                            .i(2, 10)
                            .p(0, u.spec.cast_mut().cast())
                            .p(1, u.eev)
                            .b(1, false);
                        unsafe { f1a2_try(3, &mut rco)? };
                        if rco.b[0] {
                            dims = rco.u64s[0];
                            let zt = if x.heap_where.is_null() {
                                ptr::null_mut()
                            } else {
                                let mut rlay = SiftF1APgReq::sub(1)
                                    .i(1, 0)
                                    .i(2, 1)
                                    .p(0, host)
                                    .b(0, unsafe { (*u.spec).is_table });
                                unsafe { f1a2_try(2, &mut rlay)? };
                                unsafe { zone_tests_impl(host, rlay.p[3].cast(), x.heap_where)? }
                            };
                            if x.heap_where.is_null() || !zt.is_null() {
                                let spec = unsafe { &*u.spec };
                                let naggs = spec.naggs;
                                let na = naggs.max(1) as usize;
                                let ak = unsafe { palloc_cur(na * size_of::<c_int>(), false)? }
                                    .cast::<c_int>();
                                let as_p = unsafe { palloc_cur(na * size_of::<c_int>(), false)? }
                                    .cast::<c_int>();
                                let al = unsafe { palloc_cur(na * size_of::<c_int>(), false)? }
                                    .cast::<c_int>();
                                let af = unsafe { palloc_cur(na * size_of::<bool>(), false)? }
                                    .cast::<bool>();
                                for j in 0..naggs as usize {
                                    let ag = unsafe { &*spec.agg.add(j) };
                                    unsafe {
                                        *ak.add(j) = ag.kind as c_int;
                                        *as_p.add(j) = ag.arg.src as c_int;
                                        *al.add(j) = ag.arg.slot;
                                        *af.add(j) =
                                            sift_agg_class(ag.arg.typid) as u32 == SAGG_C_F64;
                                    }
                                }
                                let mut nzp = 0;
                                let rp = unsafe { sift_f1_zone_tests_preds(zt, &mut nzp) };
                                *bi = UnCubeBindInC {
                                    u: c.p[0],
                                    group: unsafe { (*u.pipe.cast::<SiftAggPipeHeadC>()).group },
                                    stats: u.stats.cast(),
                                    list: u.espec[0].group_leaf,
                                    nel: u.nel,
                                    dims,
                                    col_leaf: [0; SIFT_AGG_XELEM_COLS],
                                    etype: [0; SIFT_AGG_XELEM_COLS],
                                    naggs,
                                    agg_kind: ak,
                                    agg_src: as_p,
                                    agg_slot: al,
                                    agg_is_f64: af,
                                    row_preds: rp,
                                    nrow_preds: nzp,
                                    offer_tramp: un_cube_offer_tramp,
                                };
                                for e in 0..u.nel as usize {
                                    bi.col_leaf[e] = x.elem.col_leaf[e];
                                    bi.etype[e] = u.st[0].etype[e] as c_int;
                                }
                                c.b[0] = true;
                            }
                        }
                    }
                }
                4 => {
                    unsafe { (*c.p[0].cast::<UnRun>()).cube = c.p[1] };
                }
                5 => {
                    let u = unsafe { &*c.p[0].cast::<UnRun>() };
                    let bi = unsafe { &mut *c.p[1].cast::<UnCountBindInC>() };
                    let spec = unsafe { &*u.spec };
                    let x = unsafe { &*u.x };
                    c.b[0] = false;
                    if spec.nkeys == 0
                        && spec.naggs == 1
                        && unsafe { (*spec.agg).kind } == SAGG_COUNT_STAR
                        && unsafe { (*spec.agg).fclause } == 0
                        && spec.nsets == 0
                        && spec.nfilters == 0
                        && spec.nfuncs == 0
                        && spec.text_queries.is_null()
                        && spec.jsonqual.is_null()
                        && spec.vqual.is_null()
                        && spec.pgexpr.is_null()
                        && spec.indexqual.is_null()
                        && !spec.rows
                        && !spec.is_table
                        && !spec.tid_range
                        && u.has_elems
                        && x.row_tests
                        && x.ndims == 0
                        && x.nrcol == 0
                        && x.resid.is_null()
                        && x.nstreams == 0
                        && x.r#where.is_null()
                        && x.elem_where.is_null()
                        && x.ntests == 1
                        && x.test[0].need == 1
                        && x.test[0].ncmps == 0
                    {
                        let mut calls = false;
                        let tq0 = unsafe { list_nth_ptr(x.test_quals, 0) };
                        let parts = unsafe { list_nth_ptr(tq0, 0) };
                        let eqs = unsafe { sift_agg_ext_required_elems(u.x, 0, &mut calls) };
                        let pred = unsafe { palloc_cur(size_of::<SiftColPredC>(), true)? }
                            .cast::<SiftColPredC>();
                        let val = unsafe {
                            palloc_cur(
                                size_of::<crate::am_table_ffi::f1_dict::SiftColValueC>(),
                                true,
                            )?
                        };
                        if unsafe { list_len(parts) } == 1
                            && unsafe { list_len(list_nth_ptr(parts, 0)) } == 1
                            && unsafe { list_len(eqs) } == 1
                            && unsafe {
                                sift_agg_elem_leaf_pred(
                                    ptr::addr_of!(x.elem),
                                    list_nth_ptr(eqs, 0),
                                    pred.cast(),
                                    val.cast(),
                                )
                            }
                        {
                            *bi = UnCountBindInC {
                                group: unsafe { (*u.pipe.cast::<SiftAggPipeHeadC>()).group },
                                stats: u.stats.cast(),
                                pred_ptr: pred.cast(),
                                offer_tramp: un_cnt_offer_tramp,
                            };
                            c.b[0] = true;
                        }
                    }
                }
                6 => {
                    let u = unsafe { &mut *c.p[0].cast::<UnRun>() };
                    let (heap, index, keys, snap, range) = (c.p[1], c.p[2], c.p[3], c.p[4], c.p[5]);
                    let spec = unsafe { &*u.spec };
                    let host = if spec.is_table { heap } else { index };
                    let mut scan = un_scan(u, range.cast());
                    let cand = unsafe { palloc_cur(4096, true)? }.cast::<c_void>();
                    let mut vx: *mut c_void = ptr::null_mut();
                    let mut probe = u.r#in;
                    let estate = if !spec.exec.is_null() {
                        let ps = unsafe { (*spec.exec.cast::<SiftAggExecHeadC>()).ps };
                        if !ps.is_null() {
                            unsafe { (*ps.cast::<PlanStateHeadC>()).state }
                        } else {
                            ptr::null_mut()
                        }
                    } else {
                        ptr::null_mut()
                    };
                    if !estate.is_null() {
                        let mut rb = SiftF1APgReq::sub(1)
                            .i(1, 0)
                            .i(2, 5)
                            .p(0, ptr::from_mut(&mut probe).cast())
                            .p(1, estate);
                        unsafe { f1a2_try(3, &mut rb)? };
                    }
                    let mut stored: *mut c_void = ptr::null_mut();
                    let wl = unsafe { (*u.x).r#where };
                    for i in 0..unsafe { list_len(wl) } {
                        let q = unsafe { list_nth_ptr(wl, i) };
                        let mut rrv = SiftF1APgReq::sub(0).i(1, 0).i(2, 3).p(0, q).p(1, host);
                        unsafe { f1a2_try(2, &mut rrv)? };
                        if !rrv.b[0] {
                            let mut ra = SiftF1APgReq::sub(3).i(1, 1).i(2, 4).p(0, stored).p(1, q);
                            unsafe { call1(1, &mut ra)? };
                            stored = ra.p[2];
                        }
                    }
                    let mut rhq = SiftF1APgReq::sub(0)
                        .i(1, 3)
                        .i(2, 3)
                        .p(0, host)
                        .p(1, stored)
                        .b(1, true);
                    let mut rsq = SiftF1APgReq::sub(0)
                        .i(1, 3)
                        .i(2, 3)
                        .p(0, host)
                        .p(1, keys)
                        .i(3, c.i[0] as i32)
                        .b(0, true);
                    unsafe {
                        f1a2_try(3, &mut rhq)?;
                        f1a2_try(3, &mut rsq)?;
                    }
                    let mut rcat = SiftF1APgReq::sub(3)
                        .i(1, 1)
                        .i(2, 9)
                        .p(0, rhq.p[2])
                        .p(1, rsq.p[2]);
                    unsafe { call1(1, &mut rcat)? };
                    if !rcat.p[2].is_null() {
                        let mut rvq = SiftF1APgReq::sub(1)
                            .i(1, 0)
                            .i(2, 4)
                            .p(0, unsafe { cur_mcxt() }.cast())
                            .p(1, rcat.p[2])
                            .p(2, estate)
                            .p(3, ptr::from_mut(&mut probe).cast())
                            .p(4, cand);
                        unsafe { f1a2_try(3, &mut rvq)? };
                        if rvq.b[0] {
                            u.r#in = probe;
                            vx = cand;
                        }
                    }
                    scan.cube = u.cube;
                    scan.elems = u.elems.cast();
                    scan = unsafe { sift_f1_spec_scan(&scan, u.spec.cast()) };
                    let mut rso = SiftF1APgReq::sub(0)
                        .i(1, 1)
                        .i(2, 4)
                        .p(0, unsafe { cur_mcxt() }.cast())
                        .p(1, snap)
                        .p(2, ptr::addr_of_mut!(u.r#in).cast())
                        .p(3, vx)
                        .p(4, ptr::from_mut(&mut scan).cast());
                    unsafe { f1a2_try(3, &mut rso)? };
                    u.src = rso.p[2];
                    c.p[0] = u.src;
                    c.b[0] = u.has_elems;
                }
                7 => {
                    let has_elems = c.b[0];
                    let mut rnx = SiftF1APgReq::sub(0)
                        .i(1, 1)
                        .i(2, 5)
                        .p(0, c.p[0])
                        .p(1, c.p[1])
                        .b(0, true);
                    unsafe { f1a2_try(3, &mut rnx)? };
                    let got = rnx.b[1];
                    c.b[0] = got;
                    c.p[2] = if got && has_elems {
                        let mut rel = SiftF1APgReq::sub(0).i(1, 1).i(2, 6).p(0, c.p[0]);
                        unsafe { f1a2_try(3, &mut rel)? };
                        rel.p[2]
                    } else {
                        ptr::null_mut()
                    };
                }
                8 => {
                    let u_p = c.p[0].cast::<UnRun>();
                    let src = c.p[1];
                    if c.b[0] && !u_p.is_null() {
                        let mut grans = [0u64; 3];
                        let mut rg = SiftF1APgReq::sub(0)
                            .i(1, 1)
                            .i(2, 5)
                            .p(0, src)
                            .p(1, grans.as_mut_ptr().cast())
                            .b(2, true);
                        unsafe { f1a2_try(3, &mut rg)? };
                        let st = unsafe { &mut *(*u_p).stats };
                        st.grans += grans[0];
                        st.grans_pruned_zone += grans[1];
                        st.grans_pruned_skip += grans[2];
                    }
                    let mut rcl = SiftF1APgReq::sub(0).i(1, 1).i(2, 5).p(0, src).b(1, true);
                    unsafe { f1a2_try(3, &mut rcl)? };
                    if !u_p.is_null() {
                        unsafe { (*u_p).src = ptr::null_mut() };
                    }
                }
                9 => {
                    let u = unsafe { &mut *c.p[0].cast::<UnRun>() };
                    if !u.star.is_null() {
                        let mut r = SiftF1APgReq::sub(1)
                            .i(1, 2)
                            .i(2, 9)
                            .p(0, u.star)
                            .p(1, u.pipe)
                            .b(0, true);
                        unsafe { f1a2_try(3, &mut r)? };
                    } else {
                        let mut r = SiftF1APgReq::sub(1).i(1, 2).i(2, 9).p(0, u.pipe).b(1, true);
                        unsafe { f1a2_try(3, &mut r)? };
                    }
                    let mut rsl = SiftF1APgReq::sub(7).p(0, u.heap_slot).b(1, true);
                    let mut rec = SiftF1APgReq::sub(0).i(1, 2).i(2, 2).p(0, u.econtext);
                    let mut res = SiftF1APgReq::sub(1).i(1, 1).i(2, 2).p(0, u.estate);
                    unsafe {
                        call3_infallible(20, &mut rsl);
                        let _ = f1a2_try(2, &mut rec);
                        call1_infallible(3, &mut res);
                        mcxt_delete(u.bcx);
                    }
                }
                _ => {}
            }
            Ok(())
        })(),
        eb,
    )
}
