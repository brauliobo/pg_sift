//! `SIFT_HOST_TRY`-guarded Format 1 LATERAL unnest setup, cube/count extraction and source reads.

use crate::abi::pg_req::{ParallelJson, ParallelPlanner, RootMemory, RootPage};
use crate::leaf::pg;
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_pg_base::pg_leaf;

use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;

use super::{UnnestColumn, UnnestLayout};

use crate::abi::src::SiftAggInputC;

use crate::core::ctest::SiftColPredC;
use crate::core::store_card::SiftSrcLayoutC;
use crate::engine::pg_cal_key::SiftAggPgItemC;
use crate::engine::pg_preagg_pred::{sift_f1_zone_tests_preds, zone_tests_impl};
use crate::engine::pg_unnest::{
    ELEM_EACH, ELEM_EACH_TEXT, ELEM_MEMBERS, ELEM_PATH, ELEM_UNNEST, F1UnnestArmMap, INNER_VARNO,
    SAGG_C_F64, SAGG_COUNT_STAR, SAGG_E_ELEMS_TEXT, SAGG_E_RECORDSET, SAGG_SRC_ATTR,
    SIFT_AGG_XCMPS, SIFT_AGG_XELEM_COLS, SIFT_AGG_XFLAG_VATT, SIFT_COLOP_ISNULL, SIFT_COLOP_LT,
    SIFT_VEC_LEN, SIFT_VEC_WORDS, SVD_PG_EXPR, SiftColPruneC, UnRun, new_unrun_zeroed, un_add_col,
    un_bq_col_tramp, un_cnt_offer_tramp, un_col_idx_tramp, un_col_index_impl, un_col_vec_type,
    un_cube_offer_tramp, un_heap_att, un_heap_column, un_heap_expr, un_reads_batch, un_scan,
    un_test_col_tramp, un_vec_type,
};
use crate::engine::unnest_driver::{UnCountBindInC, UnCubeBindInC};
use crate::engine::{
    sift_agg_col_is_flag, sift_agg_elem_fn_tests_only, sift_agg_ext_stream,
    sift_agg_ext_stream_array, sift_agg_ext_stream_names, sift_agg_key_bin_ptr, sift_agg_spec_nvec,
    sift_agg_vec_takes_nan, sift_agg_xdim_key_is_col,
};
use crate::execution_kernels::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use crate::execution_kernels::unnest_plan_ffi::{sift_agg_elem_int_bits, sift_agg_elem_read_type};
use crate::host::sift_agg_class;
use crate::host::sift_agg_elem_null_cast_raises;
use crate::host::sift_agg_star_joins_none;
use crate::host::{sift_agg_elem_leaf_pred, sift_agg_ext_required_elems};
use crate::root::pg_callbacks::{
    cur_mcxt, list_len, list_nth_ptr, mcxt_delete, mcxt_switch, palloc_cur,
};
use crate::store_ops::elem::{sift_f1_elem_spec, sift_f1_image_spec};
use crate::store_ops::zone::sift_f1_spec_scan;
use sift_pg_agg_exec::compat::agg_core_b_ffi::pipe_exec::sift_agg_key_takes_nan;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_agg_exec::host::sift_agg_vec_col;
use sift_pg_agg_exec::host::sift_agg_xdim_key_col;
use sift_pg_agg_exec::shared::plan_node_misc::CSiftAggExec;

#[repr(C)]
struct PlanStateHeadC {
    _tag: i32,
    _pad: i32,
    _plan: *mut c_void,
    state: *mut c_void,
}

unsafe extern "C" fn drop_vec<T>(p: *mut c_void) {
    if !p.is_null() {
        unsafe { drop(Box::from_raw(p.cast::<Vec<T>>())) };
    }
}

unsafe fn register_vec<T>(mut values: Vec<T>) -> Result<*mut T, SiftError> {
    let data = values.as_mut_ptr();
    let raw = Box::into_raw(Box::new(values));
    unsafe { crate::col::pg_prim::register_box_drop(cur_mcxt(), raw, drop_vec::<T>)? };
    Ok(data)
}

pub(super) unsafe fn allocate_runs(n: usize) -> Result<*mut UnRun, SiftError> {
    let runs = (0..n.max(1)).map(|_| new_unrun_zeroed()).collect();
    unsafe { register_vec(runs) }
}

pub(super) unsafe fn allocate_maps(n: usize) -> Result<*mut F1UnnestArmMap, SiftError> {
    let maps = (0..n)
        .map(|_| unsafe { MaybeUninit::<F1UnnestArmMap>::zeroed().assume_init() })
        .collect();
    unsafe { register_vec(maps) }
}

pub(super) unsafe fn open_core(
    u: &mut UnRun,
    spec_p: *mut CSiftAggSpec,
    g: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    stats: *mut CSiftAggScanStats,
    star: *mut c_void,
) -> Result<(*mut c_void, *mut HostMemCtx, bool), SiftError> {
    let spec = unsafe { &*spec_p };
    let host = if spec.is_table { heap } else { index };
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
    let mut rbcx = pg_leaf!(RootMemory; i32s_0: 0, p0: unsafe { cur_mcxt() }.cast(), p1: c"sift f1 unnest heap rows".as_ptr().cast_mut().cast(), b1: true);
    unsafe { rbcx.try_call()? };
    u.bcx = rbcx.p2.cast();
    u.pidx = unsafe { palloc_cur(SIFT_VEC_LEN * size_of::<u32>(), false)? }.cast();
    u.eidx = unsafe { palloc_cur(SIFT_VEC_LEN * size_of::<u32>(), false)? }.cast();
    (u.heap_slot, u.estate) = unsafe { open_heap_slot(heap)? };
    let mut res_es = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 5, p0: u.estate);
    unsafe { res_es.try_call()? };
    let old = unsafe { mcxt_switch(res_es.p1.cast()) };
    let mut rex =
        pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 8, p0: spec_p.cast(), b1: true);
    let ec_res = unsafe { rex.try_call() };
    unsafe { mcxt_switch(old) };
    ec_res?;
    u.econtext = rex.p1;
    let mut rpv = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 0, p0: x.heap_where);
    unsafe { rpv.try_call()? };
    for i in 0..unsafe { list_len(rpv.p1) } {
        let v = unsafe { list_nth_ptr(rpv.p1, i) };
        let vi = unsafe { pg::inspect_node(v) }.unwrap_or_default();
        un_heap_att(u, vi.8 as i16);
    }
    if !spec.exec.is_null() {
        u.hqual = unsafe { (*spec.exec.cast::<CSiftAggExec>()).heap_qual };
    }
    for s in 0..u.nst as usize {
        let el = unsafe { sift_agg_ext_stream(spec.ext, s as c_int) };
        let elr = unsafe { &*el };
        let arr = unsafe { sift_agg_ext_stream_array(spec.ext, s as c_int) };
        u.st[s].el = el;
        for k in 0..elr.ncols as usize {
            u.st[s].etype[k] = un_vec_type(unsafe { sift_agg_class(elr.col_type[k]) });
        }
        if elr.r#fn == ELEM_UNNEST {
            u.st[s].typlen = 0;
        } else if !sift_agg_elem_fn_tests_only(elr.r#fn) {
            let names = unsafe { sift_agg_ext_stream_names(spec.ext, s as c_int) };
            let mut rrf = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 1, p0: unsafe { cur_mcxt() }.cast(), p1: el.cast_mut().cast(), p2: names, b0: true, b4: s == 0 && !x.late_where.is_null());
            unsafe { rrf.try_call()? };
            u.st[s].rec = rrf.p2;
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
        let mut rlp = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 1, p0: x.late_probe, p1: x.late_where, p2: u.estate, p3: u.st[0].rec, b1: true);
        unsafe { rlp.try_call()? };
        u.probe = rlp.p2;
    }
    let mut rlpv = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 0, p0: x.late_probe);
    unsafe { rlpv.try_call()? };
    for i in 0..unsafe { list_len(rlpv.p1) } {
        let v = unsafe { list_nth_ptr(rlpv.p1, i) };
        let vi = unsafe { pg::inspect_node(v) }.unwrap_or_default();
        if vi.7 != INNER_VARNO as i32 {
            un_heap_att(u, vi.8 as i16);
        }
    }
    for (i, k) in unsafe { sift_pg_base::guard::opt_slice(spec.key, spec.nkeys as usize) }
        .iter()
        .enumerate()
    {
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
            if unsafe { sift_agg_xdim_key_is_col(dim, k as c_int) } && dim.fsrc[k] == SAGG_SRC_ATTR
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
            let mut it: SiftAggPgItemC = unsafe { MaybeUninit::zeroed().assume_init() };
            let mut ri = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 0, p0: spec_p.cast(), p1: ptr::from_ref(d).cast_mut().cast(), p2: ptr::from_mut(&mut it).cast());
            unsafe { ri.try_call()? };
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
            let mut outer: CSiftAggCol = unsafe { MaybeUninit::zeroed().assume_init() };
            outer.attno = tk.cmp[j].outer;
            outer.typid = tk.cmp[j].outer_type;
            u.outer_slot[k * SIFT_AGG_XCMPS + j] = unsafe { un_col_index_impl(u, &outer, false)? };
        }
    }
    if !x.r#where.is_null() {
        let mut rcb = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 10, p0: unsafe { cur_mcxt() }.cast(), p1: x.r#where, p2: spec_p.cast(), p3: u.where_clause.as_mut_ptr().cast(), b1: true);
        unsafe { rcb.try_call()? };
        u.has_where = true;
        if !rcb.b0 {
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
        let mut ree = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 1, p0: unsafe { cur_mcxt() }.cast(), p1: x.elem_where, b2: true);
        unsafe { ree.try_call()? };
        u.eev = ree.p2;
    }
    if !spec.vqual.is_null() {
        let mut inp: SiftAggInputC = unsafe { MaybeUninit::zeroed().assume_init() };
        let mut rini = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 5, p0: ptr::from_mut(&mut inp).cast(), p1: host.cast(), b0: spec.is_table, b1: !spec.is_table);
        unsafe { rini.try_call()? };
        let mut rbq = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 1, p0: unsafe { cur_mcxt() }.cast(), p1: spec.vqual, p2: ptr::from_mut(&mut inp).cast(), p3: ptr::from_mut(u).cast(), p4: spec.exec, p5: un_bq_col_tramp as *mut c_void, b3: spec.vqual_ordered);
        unsafe { rbq.try_call()? };
        u.bq = rbq.p2;
    }
    if u.ntests > 0 {
        let mut rrt = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 8, p0: unsafe { cur_mcxt() }.cast(), p1: spec_p.cast(), b0: true);
        unsafe { rrt.try_call()? };
        u.tests = rrt.p1;
        let mut rpb = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 8, p0: spec.ext.cast());
        unsafe { rpb.try_call()? };
        u.path_bounds = rpb.p1;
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
            u.flag_data[k] = unsafe { palloc_cur(SIFT_VEC_LEN * size_of::<i64>(), true)? }.cast();
            u.flag_valid[k] =
                unsafe { palloc_cur(SIFT_VEC_WORDS * size_of::<u64>(), true)? }.cast();
        }
        if !u.tests.is_null() {
            let mut rbd = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 7, p0: u.tests, p1: star, p2: ptr::from_mut(u).cast(), p3: un_test_col_tramp as *mut c_void, b1: true);
            unsafe { rbd.try_call()? };
        }
    }
    let cols_v: Vec<UnnestColumn> = (0..u.ncols as usize)
        .map(|i| UnnestColumn {
            r#type: un_col_vec_type(&u.cols[i]),
            month: u.cols[i].month,
            nan_refused: u.cols[i].nan_refused,
        })
        .collect();
    let layout = UnnestLayout {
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
    let mut rsu = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 6, p0: ptr::addr_of_mut!(u.em).cast(), p1: ptr::from_ref(&layout).cast_mut().cast(), p2: g, p3: star, b0: true);
    unsafe { rsu.try_call()? };
    u.pipe = u.em.pipe;
    u.row_slot = u.em.row_slot;

    let mut rlay = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: host.cast(), b0: spec.is_table);
    unsafe { rlay.try_call()? };
    let lay = rlay.p3.cast::<SiftSrcLayoutC>();
    let mut rini = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 5, p0: ptr::addr_of_mut!(u.r#in).cast(), p1: host.cast(), b0: spec.is_table, b1: !spec.is_table);
    unsafe { rini.try_call()? };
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
            typ[k] = un_vec_type(unsafe { sift_agg_class(sift_agg_elem_read_type(el, k as c_int)) })
                as c_int;
        }
        leaf.copy_from_slice(&el.col_leaf);
        u.has_elems &= if el.image != 0 {
            unsafe { sift_f1_image_spec(lay, el.group_leaf, el.image, typ[0], &mut u.espec[s]) }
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
        u.espec[s].objects = el.r#fn == SAGG_E_RECORDSET || el.r#fn == ELEM_PATH;
        u.espec[s].null_arrays = el.r#fn == ELEM_UNNEST;
        u.espec[s].none_is_null = el.r#fn != ELEM_PATH;
        for k in 0..el.ncols as usize {
            u.espec[s].child_int_bits[k] = unsafe { sift_agg_elem_int_bits(el, k as c_int) } as u8;
            u.espec[s].child_null_raises[k] =
                unsafe { sift_agg_elem_null_cast_raises(el, k as c_int) };
        }
    }
    if u.has_elems && !spec.is_table {
        let mut calls = false;
        let eqs = unsafe { sift_agg_ext_required_elems(spec.ext, 0, &mut calls) };
        let neqs = unsafe { list_len(eqs) } as usize;
        let preds = unsafe { palloc_cur(neqs.max(1) * size_of::<SiftColPredC>(), true)? }
            .cast::<SiftColPredC>();
        let vals = unsafe {
            palloc_cur(
                (neqs + 1) * size_of::<crate::table::col::dict::SiftColValueC>(),
                true,
            )?
        }
        .cast::<crate::table::col::dict::SiftColValueC>();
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
            let held =
                unsafe { palloc_cur(2 * size_of::<SiftColPredC>(), true)? }.cast::<SiftColPredC>();
            let kids = unsafe { palloc_cur(3 * size_of::<SiftColPruneC>(), true)? }
                .cast::<SiftColPruneC>();
            let z =
                unsafe { palloc_cur(size_of::<SiftColPruneC>(), true)? }.cast::<SiftColPruneC>();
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
                *z = make_prune(true, if calls { 3 } else { 2 }, kids, ptr::null(), 0);
                u.elems = z;
            }
        }
    }

    let joins_none = !star.is_null() && unsafe { sift_agg_star_joins_none(star.cast()) };
    Ok((host.cast(), unsafe { cur_mcxt() }, joins_none))
}

pub(super) unsafe fn extract_cube(
    u: &mut UnRun,
    host: *mut c_void,
) -> Result<Option<UnCubeBindInC>, SiftError> {
    let x = unsafe { &*u.x };
    let fn_k = x.elem.r#fn;

    let ok_fn = matches!(
        fn_k,
        SAGG_E_RECORDSET | SAGG_E_ELEMS_TEXT | ELEM_MEMBERS | ELEM_EACH | ELEM_EACH_TEXT
    );
    if u.has_elems && x.ndims == 0 && u.espec[0].image == 0 && ok_fn {
        let mut rco = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 10, p0: u.spec.cast_mut().cast(), p1: u.eev, b1: false);
        unsafe { rco.try_call()? };
        if rco.b0 {
            let dims = rco.u64s_0;
            let zt = if x.heap_where.is_null() {
                ptr::null_mut()
            } else {
                let mut rlay = pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: host, b0: unsafe { (*u.spec).is_table });
                unsafe { rlay.try_call()? };
                unsafe { zone_tests_impl(host, rlay.p3.cast(), x.heap_where)? }
            };
            if x.heap_where.is_null() || !zt.is_null() {
                let spec = unsafe { &*u.spec };
                let naggs = spec.naggs;
                let na = naggs.max(1) as usize;
                let ak = unsafe { palloc_cur(na * size_of::<c_int>(), false)? }.cast::<c_int>();
                let as_p = unsafe { palloc_cur(na * size_of::<c_int>(), false)? }.cast::<c_int>();
                let al = unsafe { palloc_cur(na * size_of::<c_int>(), false)? }.cast::<c_int>();
                let af = unsafe { palloc_cur(na * size_of::<bool>(), false)? }.cast::<bool>();
                for (j, ag) in unsafe { sift_pg_base::guard::opt_slice(spec.agg, naggs as usize) }
                    .iter()
                    .enumerate()
                {
                    unsafe {
                        *ak.add(j) = ag.kind as c_int;
                        *as_p.add(j) = ag.arg.src as c_int;
                        *al.add(j) = ag.arg.slot;
                        *af.add(j) = sift_agg_class(ag.arg.typid) as u32 == SAGG_C_F64;
                    }
                }
                let mut nzp = 0;
                let rp = unsafe { sift_f1_zone_tests_preds(zt, &mut nzp) };
                let mut bi = UnCubeBindInC {
                    u: ptr::from_mut(u).cast(),
                    pipe: u.pipe.cast(),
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
                return Ok(Some(bi));
            }
        }
    }
    Ok(None)
}

pub(super) unsafe fn extract_count(u: &mut UnRun) -> Result<Option<UnCountBindInC>, SiftError> {
    let spec = unsafe { &*u.spec };
    let x = unsafe { &*u.x };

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
        let pred = unsafe { palloc_cur(size_of::<SiftColPredC>(), true)? }.cast::<SiftColPredC>();
        let val = unsafe { palloc_cur(size_of::<crate::table::col::dict::SiftColValueC>(), true)? };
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
            let bi = UnCountBindInC {
                pipe: u.pipe.cast(),
                stats: u.stats.cast(),
                pred_ptr: pred.cast(),
                offer_tramp: un_cnt_offer_tramp,
            };
            return Ok(Some(bi));
        }
    }
    Ok(None)
}

pub(super) unsafe fn open_source(
    u: &mut UnRun,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    snap: *mut c_void,
    range: *const c_void,
    nkeys: c_int,
) -> Result<(*mut c_void, bool), SiftError> {
    let spec = unsafe { &*u.spec };
    let host = if spec.is_table { heap } else { index };
    let mut scan = un_scan(u, range.cast());
    let cand = unsafe { palloc_cur(crate::consts::SIFT_AGG_VEXPR_BYTES, true)? }.cast::<c_void>();
    let mut vx: *mut c_void = ptr::null_mut();
    let mut probe = u.r#in;
    let estate = if !spec.exec.is_null() {
        let ps = unsafe { (*spec.exec.cast::<CSiftAggExec>()).ps };
        if !ps.is_null() {
            unsafe { (*ps.cast::<PlanStateHeadC>()).state }
        } else {
            ptr::null_mut()
        }
    } else {
        ptr::null_mut()
    };
    if !estate.is_null() {
        let mut rb = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 5, p0: ptr::from_mut(&mut probe).cast(), p1: estate);
        unsafe { rb.try_call()? };
    }
    let mut stored: *mut c_void = ptr::null_mut();
    let wl = unsafe { (*u.x).r#where };
    for i in 0..unsafe { list_len(wl) } {
        let q = unsafe { list_nth_ptr(wl, i) };
        let mut rrv =
            pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 0, i32s_2: 3, p0: q, p1: host.cast());
        unsafe { rrv.try_call()? };
        if !rrv.b0 {
            let ra = unsafe { pg::scan_lappend(stored, q) }?;
            stored = ra;
        }
    }
    let mut rhq = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 3, p0: host.cast(), p1: stored, b1: true);
    let mut rsq = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 3, p0: host.cast(), p1: keys, i32s_3: nkeys, b0: true);
    unsafe {
        rhq.try_call()?;
        rsq.try_call()?;
    }
    let rcat = unsafe { pg::list_concat(rhq.p2, rsq.p2) }?;
    if !rcat.is_null() {
        let mut rvq = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 4, p0: unsafe { cur_mcxt() }.cast(), p1: rcat, p2: estate, p3: ptr::from_mut(&mut probe).cast(), p4: cand);
        unsafe { rvq.try_call()? };
        if rvq.b0 {
            u.r#in = probe;
            vx = cand;
        }
    }
    scan.cube = u.cube;
    scan.elems = u.elems.cast();
    scan = unsafe { sift_f1_spec_scan(&scan, u.spec.cast()) };
    let mut rso = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 4, p0: unsafe { cur_mcxt() }.cast(), p1: snap, p2: ptr::addr_of_mut!(u.r#in).cast(), p3: vx, p4: ptr::from_mut(&mut scan).cast());
    unsafe { rso.try_call()? };
    u.src = rso.p2;

    Ok((u.src, u.has_elems))
}

pub(super) unsafe fn next_batch(
    src: *mut c_void,
    batch: *mut c_void,
    has_elems: bool,
) -> Result<Option<*mut c_void>, SiftError> {
    let mut rnx =
        pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 5, p0: src, p1: batch, b0: true);
    unsafe { rnx.try_call()? };
    if !rnx.b1 {
        return Ok(None);
    }

    let elements = if has_elems {
        let mut rel = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 6, p0: src);
        unsafe { rel.try_call()? };
        rel.p2
    } else {
        ptr::null_mut()
    };
    Ok(Some(elements))
}

pub(super) unsafe fn close_source(u_p: *mut UnRun, src: *mut c_void) -> Result<(), SiftError> {
    if !u_p.is_null() {
        let mut grans = crate::abi::ws::SiftAggGranCountsC::default();
        let mut rg = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 5, p0: src, p1: (&raw mut grans).cast(), b2: true);
        unsafe { rg.try_call()? };
        let st = unsafe { &mut *(*u_p).stats };
        st.grans += grans.read;
        st.grans_pruned_zone += grans.pruned_zone;
        st.grans_pruned_skip += grans.pruned_skip;
    }
    let mut rcl = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 5, p0: src, b1: true);
    unsafe { rcl.try_call()? };
    if !u_p.is_null() {
        unsafe { (*u_p).src = ptr::null_mut() };
    }
    Ok(())
}

pub(super) unsafe fn close_run(u: &mut UnRun) -> Result<(), SiftError> {
    if !u.star.is_null() {
        let mut r = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 9, p0: u.star, p1: u.pipe, b0: true);
        unsafe { r.try_call()? };
    } else {
        let mut r = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 9, p0: u.pipe, b1: true);
        unsafe { r.try_call()? };
    }
    let mut rsl = pg_leaf!(RootPage; i32s_0: 7, p0: u.heap_slot, b1: true);
    let mut rec = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 2, p0: u.econtext);

    unsafe {
        let _ = rsl.try_call();
        let _ = rec.try_call();
        {
            let _ = pg::scan_free_executor_state(u.estate);
        };
        mcxt_delete(u.bcx);
    }
    Ok(())
}

unsafe fn open_heap_slot(heap: *mut HostRel) -> Result<(*mut c_void, *mut c_void), SiftError> {
    let mut rhs = pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 5, p0: heap.cast(), b1: true);
    unsafe { rhs.try_call()? };
    let slot = rhs.p1;
    let res_st = unsafe { pg::create_executor_state(slot) }?;
    Ok((slot, res_st.0))
}
