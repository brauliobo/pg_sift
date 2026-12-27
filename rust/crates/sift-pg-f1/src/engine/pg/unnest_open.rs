//! `SIFT_HOST_TRY`-guarded Format 1 LATERAL unnest setup, cube/count extraction and source reads.

use crate::abi::pg_req::{ParallelJson, ParallelPlanner, RootMemory, RootPage};
use crate::leaf::pg;
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_pg_base::pg_leaf;

use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;

use crate::engine::UnnestColumn;
use crate::engine::UnnestLayout;

use crate::abi::src::SiftAggInputC;

use crate::core::ctest::SiftColPredC;
use crate::core::store_card::SiftSrcLayoutC;
use crate::engine::pg::cal_key::SiftAggPgItemC;
use crate::engine::pg::preagg_pred::sift_f1_zone_tests_preds;
use crate::engine::pg::preagg_pred::zone_tests_impl;
use crate::engine::pg::unnest::ELEM_EACH;
use crate::engine::pg::unnest::ELEM_EACH_TEXT;
use crate::engine::pg::unnest::ELEM_MEMBERS;
use crate::engine::pg::unnest::ELEM_PATH;
use crate::engine::pg::unnest::ELEM_UNNEST;
use crate::engine::pg::unnest::F1UnnestArmMap;
use crate::engine::pg::unnest::INNER_VARNO;
use crate::engine::pg::unnest::SAGG_C_F64;
use crate::engine::pg::unnest::SAGG_COUNT_STAR;
use crate::engine::pg::unnest::SAGG_E_ELEMS_TEXT;
use crate::engine::pg::unnest::SAGG_E_RECORDSET;
use crate::engine::pg::unnest::SAGG_SRC_ATTR;
use crate::engine::pg::unnest::SIFT_AGG_XCMPS;
use crate::engine::pg::unnest::SIFT_AGG_XELEM_COLS;
use crate::engine::pg::unnest::SIFT_AGG_XFLAG_VATT;
use crate::engine::pg::unnest::SIFT_COL_CMP_ISNULL;
use crate::engine::pg::unnest::SIFT_COL_CMP_LT;
use crate::engine::pg::unnest::SIFT_VEC_LEN;
use crate::engine::pg::unnest::SIFT_VEC_WORDS;
use crate::engine::pg::unnest::SVD_PG_EXPR;
use crate::engine::pg::unnest::SiftColPruneC;
use crate::engine::pg::unnest::UnRun;
use crate::engine::pg::unnest::new_unrun_zeroed;
use crate::engine::pg::unnest::un_add_col;
use crate::engine::pg::unnest::un_bq_col_tramp;
use crate::engine::pg::unnest::un_cnt_offer_tramp;
use crate::engine::pg::unnest::un_col_idx_tramp;
use crate::engine::pg::unnest::un_col_index_impl;
use crate::engine::pg::unnest::un_col_vec_type;
use crate::engine::pg::unnest::un_cube_offer_tramp;
use crate::engine::pg::unnest::un_heap_att;
use crate::engine::pg::unnest::un_heap_column;
use crate::engine::pg::unnest::un_heap_expr;
use crate::engine::pg::unnest::un_reads_batch;
use crate::engine::pg::unnest::un_scan;
use crate::engine::pg::unnest::un_test_col_tramp;
use crate::engine::pg::unnest::un_vec_type;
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
use crate::store_run::elem::sift_f1_elem_spec;
use crate::store_run::elem::sift_f1_image_spec;
use crate::store_run::zone::sift_f1_spec_scan;
use sift_pg_agg_exec::compat::agg_core_b_ffi::pipe_exec::sift_agg_key_takes_nan;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_agg_exec::host::sift_agg_vec_col;
use sift_pg_agg_exec::host::sift_agg_xdim_key_col;
use sift_pg_agg_exec::shared::plan::node_exec::CSiftAggExec;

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

fn register_vec<T>(mut values: Vec<T>) -> Result<*mut T, SiftError> {
    let data = values.as_mut_ptr();
    let raw = Box::into_raw(Box::new(values));
    unsafe { crate::col::pg_prim::register_box_drop(cur_mcxt(), raw, drop_vec::<T>)? };
    Ok(data)
}

pub(crate) fn allocate_runs(n: usize) -> Result<*mut UnRun, SiftError> {
    let runs = (0..n.max(1)).map(|_| new_unrun_zeroed()).collect();
    register_vec(runs)
}

pub(crate) fn allocate_maps(n: usize) -> Result<*mut F1UnnestArmMap, SiftError> {
    let maps = (0..n)
        .map(|_| unsafe { MaybeUninit::<F1UnnestArmMap>::zeroed().assume_init() })
        .collect();
    register_vec(maps)
}

pub(crate) unsafe fn open_core(
    u: &mut UnRun,
    spec_p: *mut CSiftAggSpec,
    g: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    stats: *mut CSiftAggScanStats,
    star: *mut c_void,
) -> Result<(*mut c_void, *mut HostMemCtx, bool), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let spec = &*spec_p;
        let host = if spec.is_table { heap } else { index };
        let x = &*spec.ext;
        *u = new_unrun_zeroed();
        u.spec = spec_p;
        u.star = star;
        u.x = spec.ext;
        u.index = index;
        u.stats = stats;
        u.nel = x.elem.ncols;
        u.ntests = x.ntests;
        u.nst = 1 + x.nstreams;
        let rbcx = pg_leaf!(RootMemory; i32s_0: 0, p0:  cur_mcxt() , p1: c"sift f1 unnest heap rows".as_ptr().cast_mut(), b1: true).try_run()?;
        u.bcx = rbcx.p2.cast();
        u.pidx = palloc_cur(SIFT_VEC_LEN * size_of::<u32>(), false)?.cast();
        u.eidx = palloc_cur(SIFT_VEC_LEN * size_of::<u32>(), false)?.cast();
        (u.heap_slot, u.estate) = open_heap_slot(heap)?;
        let res_es =
            pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 2, i32s_2: 5, p0: u.estate).try_run()?;
        let old = mcxt_switch(res_es.p1.cast());
        let mut rex = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 8, p0: spec_p, b1: true);
        let ec_res = rex.try_call();
        mcxt_switch(old);
        ec_res?;
        u.econtext = rex.p1.cast();
        let rpv =
            pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 0, p0: x.heap_where).try_run()?;
        for i in 0..list_len(rpv.p1.cast()) {
            let v = list_nth_ptr(rpv.p1.cast(), i);
            let vi = pg::inspect_node(v).unwrap_or_default();
            un_heap_att(u, vi.8 as i16);
        }
        if !spec.exec.is_null() {
            u.hqual = (*spec.exec.cast::<CSiftAggExec>()).heap_qual;
        }
        for s in 0..u.nst as usize {
            let el = sift_agg_ext_stream(spec.ext, s as c_int);
            let elr = &*el;
            let arr = sift_agg_ext_stream_array(spec.ext, s as c_int);
            u.st[s].el = el;
            for k in 0..elr.ncols as usize {
                u.st[s].etype[k] = un_vec_type(sift_agg_class(elr.col_type[k]));
            }
            if elr.r#fn == ELEM_UNNEST {
                u.st[s].typlen = 0;
            } else if !sift_agg_elem_fn_tests_only(elr.r#fn) {
                let names = sift_agg_ext_stream_names(spec.ext, s as c_int);
                let rrf = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 1, p0:  cur_mcxt() , p1: el.cast_mut(), p2: names, b0: true, b4: s == 0 && !x.late_where.is_null()).try_run()?;
                u.st[s].rec = rrf.p2;
            }
            if !arr.is_null() {
                u.st[s].arr = un_heap_expr(u, arr)?;
            } else {
                let ha = un_heap_column(u, elr.attno)?;
                u.st[s].heap_att = ha;
                un_heap_att(u, ha);
            }
        }
        if !u.st[0].rec.is_null() {
            let rlp = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 1, p0: x.late_probe, p1: x.late_where, p2: u.estate, p3: u.st[0].rec, b1: true).try_run()?;
            u.probe = rlp.p2;
        }
        let rlpv =
            pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 0, p0: x.late_probe).try_run()?;
        for i in 0..list_len(rlpv.p1.cast()) {
            let v = list_nth_ptr(rlpv.p1.cast(), i);
            let vi = pg::inspect_node(v).unwrap_or_default();
            if vi.7 != INNER_VARNO as i32 {
                un_heap_att(u, vi.8 as i16);
            }
        }
        for (i, k) in sift_pg_base::guard::opt_slice(spec.key, spec.nkeys as usize)
            .iter()
            .enumerate()
        {
            if un_reads_batch(k) {
                let has_bin = !sift_agg_key_bin_ptr(spec, i as c_int).is_null();
                let tnan = sift_agg_key_takes_nan(spec_p, i as c_int);
                un_add_col(u, k, has_bin, tnan)?;
            }
        }
        let nv = sift_agg_spec_nvec(spec_p);
        for v in 0..nv {
            let vc = sift_agg_vec_col(spec_p, v);
            if !vc.is_null() && un_reads_batch(&*vc) {
                let tnan = sift_agg_vec_takes_nan(spec_p, v);
                un_add_col(u, &*vc, false, tnan)?;
            }
        }
        for d in 0..x.ndims as usize {
            let dim = &x.dim[d];
            for k in 0..dim.nkeys as usize {
                if sift_agg_xdim_key_is_col(dim, k as c_int) && dim.fsrc[k] == SAGG_SRC_ATTR {
                    let kc = sift_agg_xdim_key_col(dim, k as c_int);
                    un_add_col(u, &kc, false, false)?;
                }
            }
        }
        for i in 0..x.nrcol as usize {
            let rc = &x.rcol[i];
            if un_reads_batch(rc) {
                un_add_col(u, rc, false, false)?;
            }
        }
        for k in 0..spec.nderive as usize {
            let d = &spec.derive[k];
            if d.kind == SVD_PG_EXPR {
                let mut it: SiftAggPgItemC = MaybeUninit::zeroed().assume_init();
                let _ri = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 1, i32s_2: 0, p0: spec_p, p1: ptr::from_ref(d).cast_mut(), p2: ptr::from_mut(&mut it)).try_run()?;
                for j in 0..it.nin as usize {
                    if un_reads_batch(&it.col[j]) {
                        un_add_col(u, &it.col[j], false, true)?;
                    }
                }
                continue;
            }
            for j in 0..=(d.ncond as usize) {
                let dc = if j == 0 { &d.src } else { &d.cond[j - 1] };
                if un_reads_batch(dc) {
                    un_add_col(u, dc, false, false)?;
                }
            }
        }
        if !x.r#where.is_null() {
            for i in 0..spec.nfcols as usize {
                let fc = &spec.fcol[i];
                if un_reads_batch(fc) {
                    un_add_col(u, fc, false, true)?;
                }
            }
        }
        for k in 0..u.ntests as usize {
            let tk = &x.test[k];
            for j in 0..tk.ncmps as usize {
                let mut outer: CSiftAggCol = MaybeUninit::zeroed().assume_init();
                outer.attno = tk.cmp[j].outer;
                outer.typid = tk.cmp[j].outer_type;
                u.outer_slot[k * SIFT_AGG_XCMPS + j] = un_col_index_impl(u, &outer, false)?;
            }
        }
        if !x.r#where.is_null() {
            let rcb = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 10, p0:  cur_mcxt() , p1: x.r#where, p2: spec_p, p3: u.where_clause.as_mut_ptr(), b1: true).try_run()?;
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
                    un_col_index_impl(u, fc, false)?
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
            let ree = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 1, p0:  cur_mcxt() , p1: x.elem_where, b2: true).try_run()?;
            u.eev = ree.p2;
        }
        if !spec.vqual.is_null() {
            let mut inp: SiftAggInputC = MaybeUninit::zeroed().assume_init();
            let _rini = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 5, p0: ptr::from_mut(&mut inp), p1: host, b0: spec.is_table, b1: !spec.is_table).try_run()?;
            let rbq = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 1, p0:  cur_mcxt() , p1: spec.vqual, p2: ptr::from_mut(&mut inp), p3: ptr::from_mut(u), p4: spec.exec, p5: un_bq_col_tramp as *mut c_void, b3: spec.vqual_ordered).try_run()?;
            u.bq = rbq.p2;
        }
        if u.ntests > 0 {
            let rrt = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 8, p0:  cur_mcxt() , p1: spec_p, b0: true).try_run()?;
            u.tests = rrt.p1;
            let rpb =
                pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 8, p0: spec.ext).try_run()?;
            u.path_bounds = rpb.p1;
            let ntq = list_len(x.test_quals.cast()) as usize;
            for k in 0..ntq {
                let tq = list_nth_ptr(x.test_quals.cast(), k as i32);
                let tk = &x.test[k];
                for j in 0..tk.ncmps as usize {
                    let ha = un_heap_column(u, tk.cmp[j].outer)?;
                    u.outer_att[k * SIFT_AGG_XCMPS + j] = ha;
                    un_heap_att(u, ha);
                }
                let snd = list_nth_ptr(tq.cast(), 1);
                if !snd.is_null() {
                    let e0 = list_nth_ptr(snd.cast(), 0);
                    u.heap_test[k] = un_heap_expr(u, e0)?;
                }
                u.flag_data[k] = palloc_cur(SIFT_VEC_LEN * size_of::<i64>(), true)?.cast();
                u.flag_valid[k] = palloc_cur(SIFT_VEC_WORDS * size_of::<u64>(), true)?.cast();
            }
            if !u.tests.is_null() {
                let _rbd = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 7, p0: u.tests, p1: star, p2: ptr::from_mut(u), p3: un_test_col_tramp as *mut c_void, b1: true).try_run()?;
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
        let _rsu = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 6, p0: ptr::addr_of_mut!(u.em), p1: ptr::from_ref(&layout).cast_mut(), p2: g, p3: star, b0: true).try_run()?;
        u.pipe = u.em.pipe;
        u.row_slot = u.em.row_slot;

        let mut rlay =
            pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: host, b0: spec.is_table);
        rlay.try_call()?;
        let lay = rlay.p3.cast::<SiftSrcLayoutC>();
        let _rini = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 5, p0: ptr::addr_of_mut!(u.r#in), p1: host, b0: spec.is_table, b1: !spec.is_table).try_run()?;
        for i in 0..u.ncols as usize {
            u.r#in.col[i] = MaybeUninit::zeroed().assume_init();
            u.r#in.col[i].attno = u.cols[i].attno as i16;
            u.r#in.col[i].typid = u.cols[i].typid;
            u.r#in.col[i].scale = u.cols[i].scale as i16;
            u.r#in.col[i].r#type = un_col_vec_type(&u.cols[i]) as c_int;
        }
        u.r#in.ncols = u.ncols;
        u.has_elems = true;
        for s in 0..u.nst as usize {
            let el = &*u.st[s].el;
            let mut typ = [0i32; SIFT_AGG_XELEM_COLS];
            let mut leaf = [0i32; SIFT_AGG_XELEM_COLS];
            for k in 0..el.ncols as usize {
                typ[k] =
                    un_vec_type(sift_agg_class(sift_agg_elem_read_type(el, k as c_int))) as c_int;
            }
            leaf.copy_from_slice(&el.col_leaf);
            u.has_elems &= if el.image != 0 {
                sift_f1_image_spec(lay, el.group_leaf, el.image, typ[0], &mut u.espec[s])
            } else {
                sift_f1_elem_spec(
                    lay,
                    el.group_leaf,
                    el.ncols,
                    leaf.as_ptr(),
                    typ.as_ptr(),
                    el.col_kind.as_ptr(),
                    &mut u.espec[s],
                )
            };
            u.espec[s].objects = el.r#fn == SAGG_E_RECORDSET || el.r#fn == ELEM_PATH;
            u.espec[s].null_arrays = el.r#fn == ELEM_UNNEST;
            u.espec[s].none_is_null = el.r#fn != ELEM_PATH;
            for k in 0..el.ncols as usize {
                u.espec[s].child_int_bits[k] = sift_agg_elem_int_bits(el, k as c_int) as u8;
                u.espec[s].child_null_raises[k] = sift_agg_elem_null_cast_raises(el, k as c_int);
            }
        }
        if u.has_elems && !spec.is_table {
            let mut calls = false;
            let eqs = sift_agg_ext_required_elems(spec.ext, 0, &mut calls);
            let neqs = list_len(eqs.cast()) as usize;
            let preds =
                palloc_cur(neqs.max(1) * size_of::<SiftColPredC>(), true)?.cast::<SiftColPredC>();
            let vals = palloc_cur(
                (neqs + 1) * size_of::<crate::table::col::dict::SiftColValueC>(),
                true,
            )?
            .cast::<crate::table::col::dict::SiftColValueC>();
            let mut n = 0usize;
            for i in 0..neqs {
                let o = list_nth_ptr(eqs.cast(), i as i32);
                if sift_agg_elem_leaf_pred(
                    ptr::addr_of!(x.elem),
                    o,
                    preds.add(n).cast(),
                    vals.add(n).cast(),
                ) {
                    n += 1;
                }
            }
            if n > 0 {
                let held = palloc_cur(2 * size_of::<SiftColPredC>(), true)?.cast::<SiftColPredC>();
                let kids =
                    palloc_cur(3 * size_of::<SiftColPruneC>(), true)?.cast::<SiftColPruneC>();
                let z = palloc_cur(size_of::<SiftColPruneC>(), true)?.cast::<SiftColPruneC>();
                {
                    (*held.add(0)).col = x.elem.group_leaf;
                    (*held.add(0)).op = SIFT_COL_CMP_LT as c_int;
                    (*held.add(0)).nvals = 1;
                    (*held.add(0)).vals = vals.add(n);
                    (*held.add(1)).col = x.elem.group_leaf;
                    (*held.add(1)).op = SIFT_COL_CMP_ISNULL as c_int;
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

        let joins_none = !star.is_null() && sift_agg_star_joins_none(star);
        Ok((host.cast(), cur_mcxt(), joins_none))
    }
}

pub(crate) unsafe fn extract_cube(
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
        // SAFETY: caller upholds PG leaf call invariants.
        let rco = unsafe {
            pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 10, p0: u.spec.cast_mut(), p1: u.eev, b1: false).try_run()?
        };
        if rco.b0 {
            let dims = rco.u64s_0;
            let zt = if x.heap_where.is_null() {
                ptr::null_mut()
            } else {
                // SAFETY: caller upholds PG leaf call invariants.
                let rlay = unsafe {
                    pg_leaf!(ParallelPlanner; i32s_0: 1, i32s_1: 0, i32s_2: 1, p0: host, b0:  (*u.spec).is_table ).try_run()?
                };
                unsafe { zone_tests_impl(host, rlay.p3.cast(), x.heap_where.cast())? }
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

pub(crate) fn extract_count(u: &mut UnRun) -> Result<Option<UnCountBindInC>, SiftError> {
    let (spec, x) = unsafe { (&*u.spec, &*u.x) };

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
        let tq0 = unsafe { list_nth_ptr(x.test_quals.cast(), 0) };
        let parts = unsafe { list_nth_ptr(tq0.cast(), 0) };
        let eqs = unsafe { sift_agg_ext_required_elems(u.x, 0, &mut calls) };
        let pred = unsafe { palloc_cur(size_of::<SiftColPredC>(), true)? }.cast::<SiftColPredC>();
        let val = unsafe { palloc_cur(size_of::<crate::table::col::dict::SiftColValueC>(), true)? };
        if unsafe { list_len(parts.cast()) } == 1
            && unsafe { list_len(list_nth_ptr(parts.cast(), 0).cast()) } == 1
            && unsafe { list_len(eqs.cast()) } == 1
            && unsafe {
                sift_agg_elem_leaf_pred(
                    ptr::addr_of!(x.elem),
                    list_nth_ptr(eqs.cast(), 0),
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

pub(crate) unsafe fn open_source(
    u: &mut UnRun,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    snap: *mut sift_abi::HostSnap,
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
        // SAFETY: caller upholds PG leaf call invariants.
        let _rb = unsafe {
            pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 5, p0: ptr::from_mut(&mut probe), p1: estate).try_run()?
        };
    }
    let mut stored: *mut c_void = ptr::null_mut();
    let wl = unsafe { (*u.x).r#where };
    for i in 0..unsafe { list_len(wl.cast()) } {
        let q = unsafe { list_nth_ptr(wl.cast(), i) };
        // SAFETY: caller upholds PG leaf call invariants.
        let rrv = unsafe {
            pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 0, i32s_2: 3, p0: q, p1: host).try_run()?
        };
        if !rrv.b0 {
            let ra = unsafe { pg::scan_lappend(stored, q) }?;
            stored = ra;
        }
    }
    let mut rhq =
        pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 3, p0: host, p1: stored, b1: true);
    let mut rsq = pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 3, i32s_2: 3, p0: host, p1: keys, i32s_3: nkeys, b0: true);
    unsafe {
        rhq.try_call()?;
        rsq.try_call()?;
    }
    let rcat = unsafe { pg::list_concat(rhq.p2, rsq.p2) }?;
    if !rcat.is_null() {
        // SAFETY: caller upholds PG leaf call invariants.
        let rvq = unsafe {
            pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 0, i32s_2: 4, p0:  cur_mcxt() , p1: rcat, p2: estate, p3: ptr::from_mut(&mut probe), p4: cand).try_run()?
        };
        if rvq.b0 {
            u.r#in = probe;
            vx = cand.cast();
        }
    }
    scan.cube = u.cube;
    scan.elems = u.elems;
    scan = unsafe { sift_f1_spec_scan(&scan, u.spec.cast()) };
    // SAFETY: caller upholds PG leaf call invariants.
    let rso = unsafe {
        pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 4, p0:  cur_mcxt() , p1: snap, p2: ptr::addr_of_mut!(u.r#in), p3: vx, p4: ptr::from_mut(&mut scan)).try_run()?
    };
    u.src = rso.p2;

    Ok((u.src, u.has_elems))
}

pub(crate) unsafe fn next_batch(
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
        // SAFETY: caller upholds PG leaf call invariants.
        let rel =
            unsafe { pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 6, p0: src).try_run()? };
        rel.p2
    } else {
        ptr::null_mut()
    };
    Ok(Some(elements))
}

pub(crate) unsafe fn close_source(u_p: *mut UnRun, src: *mut c_void) -> Result<(), SiftError> {
    if !u_p.is_null() {
        let mut grans = crate::abi::ws::SiftAggGranCountsC::default();
        // SAFETY: caller upholds PG leaf call invariants.
        let _rg = unsafe {
            pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 5, p0: src, p1: (&raw mut grans), b2: true).try_run()?
        };
        let st = unsafe { &mut *(*u_p).stats };
        st.grans += grans.read;
        st.grans_pruned_zone += grans.pruned_zone;
        st.grans_pruned_skip += grans.pruned_skip;
    }
    // SAFETY: caller upholds PG leaf call invariants.
    let _rcl = unsafe {
        pg_leaf!(ParallelJson; i32s_0: 0, i32s_1: 1, i32s_2: 5, p0: src, b1: true).try_run()?
    };
    if !u_p.is_null() {
        unsafe { (*u_p).src = ptr::null_mut() };
    }
    Ok(())
}

pub(crate) fn close_run(u: &mut UnRun) -> Result<(), SiftError> {
    if !u.star.is_null() {
        let mut r = pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 9, p0: u.star, p1: u.pipe, b0: true);
        unsafe { r.try_call()? };
    } else {
        // SAFETY: caller upholds PG leaf call invariants.
        let _r = unsafe {
            pg_leaf!(ParallelJson; i32s_0: 1, i32s_1: 2, i32s_2: 9, p0: u.pipe, b1: true)
                .try_run()?
        };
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

unsafe fn open_heap_slot(
    heap: *mut HostRel,
) -> Result<(*mut c_void, *mut sift_abi::PgExecutorState), SiftError> {
    // SAFETY: caller upholds PG leaf call invariants.
    let rhs =
        unsafe { pg_leaf!(ParallelPlanner; i32s_0: 0, i32s_1: 5, p0: heap, b1: true).try_run()? };
    let slot = rhs.p1;
    let res_st = unsafe { pg::create_executor_state(slot) }?;
    Ok((slot, res_st.0.cast()))
}
