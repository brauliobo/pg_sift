//! Run initialization (`unnest_open_run_inner`) for `unnest/run`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg_exec_f2_ffi::{CSiftVec, SVEC_DICT32, SVEC_F64, SVEC_I64};
use crate::agg1_exec_ffi::group_summary::sift_agg_group_exec_budget;
use crate::f2e_f2agg_ffi::colstat::sift_agg_vis_open;
use crate::flip5_agg_exec::filter_eval::sift_clause_reads;
use crate::r3_aex_ffi::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use crate::r3_aex_ffi::unnest_plan_ffi::{sift_agg_elem_int_bits, sift_agg_elem_read_type};
use crate::r3_core_ffi::memtrack::sift_rs_r3_mem_init;
use crate::r3_f2as_ffi::agg_small::{CSiftF2PullCol, CSiftF2PullMask};
use crate::r3_f2as_ffi::sink_ext_slice::{CSiftF2PullGroup, CSiftF2PullSpec};
use crate::r3_f2su_ffi::unnest_dict_map::dict_open_inner;
use crate::r3_f2su_ffi::unnest_run::abi::*;
use crate::r3_f2su_ffi::unnest_run::cols::{col_index, nan_col, setup_cols};
use crate::r3_f2su_ffi::unnest_run::rows::setup_bq;
use crate::r3_f2su_ffi::unnest_run::{elem_col_in_distinct, sift_f2_unnest_scope_sink};
use crate::r3_f2su_ffi::unnest_where::{elem_preds_inner, where_preds_inner};

struct FactCbArg<'a> {
    u: *mut CUnRun,
    r: &'a CUnLeaves,
    err: *mut SiftErrBuf,
    st: SiftStatus,
}

unsafe extern "C" fn fact_index_cb(arg: *mut c_void, col: *const CSiftAggCol, mo: bool) -> c_int {
    // SAFETY: `arg` points to `FactCbArg`.
    let fa = unsafe { &mut *arg.cast::<FactCbArg<'_>>() };
    if fa.st != SiftStatus::Ok {
        return 0;
    }
    let mut idx = 0i32;
    fa.st = unsafe { col_index(&mut *fa.u, fa.r, &*col, mo, &mut idx, fa.err) };
    idx
}

/// # Safety
/// All pointers must be valid (`index`, `g`, `rows`, `keys`, `star` may be null where allowed).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn unnest_open_run_inner(
    u: &mut CUnRun,
    spec_p: *const CSiftAggSpec,
    g: *mut c_void,
    rows: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
    keys: *mut c_void,
    nkeys: i32,
    snap: *mut c_void,
    stats: *mut CSiftAggScanStats,
    star: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-init `u`.
    unsafe { ptr::write_bytes(u as *mut CUnRun, 0, 1) };
    u.host = if !index.is_null() { index } else { heap };
    u.table = index.is_null();
    u.snap = snap;
    u.star = star;
    u.rows = rows;
    // SAFETY: direct Rust `sift_agg_group_exec_budget`.
    u.budget = unsafe { sift_agg_group_exec_budget(g) }.cast();
    u.cov_date_col = -1;
    let mut r = CUnLeaves {
        schema: ptr::null(),
        first: ptr::null(),
        key_leaf: ptr::null(),
    };
    crate::try_status!(unsafe { u_pg_host_leaves(u.host, u.table, &mut r, err) });
    u.spec = spec_p;
    // SAFETY: `spec_p` and `spec.ext` are valid.
    let spec = unsafe { &*spec_p };
    let x = unsafe { &*spec.ext };
    u.x = spec.ext;
    u.stats = stats;
    u.nel = x.elem.ncols;
    u.ntests = x.ntests;
    u.nst = 1 + x.nstreams;
    for s in 0..(u.nst as usize) {
        let el = ext_stream(x, s);
        let st = &mut u.st[s];
        st.el = el;
        st.nchild = 0;
        let ord = elem_ord_slot(el);
        for c in 0..(el.ncols as usize) {
            // SAFETY: direct Rust `sift_agg_elem_read_type`.
            let rt = unsafe { sift_agg_elem_read_type(el, c as c_int) };
            let d32 = s == 0
                && ((c == 0
                    && (el.r#fn == UN_E_EACH
                        || el.r#fn == UN_E_EACH_TEXT
                        || el.r#fn == UN_E_OBJECT_KEYS))
                    || (el.r#fn == UN_E_MEMBERS
                        && el.col_leaf[c] >= 0
                        && el.col_valid_type[c] == 0
                        && crate::agg1_exec_ffi::agg_class_of_oid(rt) == UN_CLS_TEXT
                        && !elem_col_in_distinct(spec, c as c_int)));
            st.etype[c] = if c as c_int == ord {
                SVEC_I64
            } else if el.col_type[c] == UN_OID_NUMERIC {
                7 // SVEC_DATUM
            } else {
                vec_type_of_cls(crate::agg1_exec_ffi::agg_class_of_oid(el.col_type[c]))
            };
            if el.col_leaf[c] == UN_ORD_LEAF {
                continue;
            }
            let nc = st.nchild as usize;
            st.child_slot[nc] = c as c_int;
            st.ctype[nc] = if d32 {
                SVEC_DICT32
            } else {
                vec_type_of_cls(crate::agg1_exec_ffi::agg_class_of_oid(rt))
            };
            st.nchild += 1;
        }
        st.heap_att = if s == 0 {
            unsafe { u_pg_heap_attno(u.host, u.table, x.elem.attno) }
        } else {
            0
        };
        if el.r#fn == UN_E_UNNEST {
            crate::try_status!(unsafe {
                u_pg_type_meta(
                    el.r#type,
                    &mut st.typlen,
                    &mut st.typbyval,
                    &mut st.typalign,
                    err,
                )
            });
        } else if el.r#fn != UN_E_PATH {
            let names = if s == 0 {
                x.elem_names
            } else if !x.stream_names.is_null() {
                unsafe { sift_r3_pg_list_nth(x.stream_names, (s - 1) as c_int) }
            } else {
                ptr::null_mut()
            };
            crate::try_status!(unsafe {
                u_pg_prep_in_estate(
                    ptr::null_mut(),
                    0,
                    (el as *const crate::r3_aex_ffi::agg_abi::CSiftAggXElem)
                        .cast_mut()
                        .cast(),
                    names,
                    ptr::null_mut(),
                    &mut st.rec,
                    err,
                )
            });
        }
    }
    // SAFETY: creates batch mcxt, rmt, ccx.
    let cur_cx = unsafe { u_pg_mcxt_ctx(ptr::null_mut(), 1) };
    u.bcx =
        unsafe { sift_f2agg_mcxt_create(ptr::null_mut(), c"sift agg unnest batch".as_ptr(), err) };
    if u.bcx.is_null() {
        return status_from_err(err);
    }
    crate::try_status!(unsafe {
        sift_rs_r3_mem_init(
            u.rmt.as_mut_ptr().cast(),
            c"agg_unnest_heap_row".as_ptr(),
            cur_cx.cast(),
            true,
            0, // SIFT_BUDGET_WORK_MEM
            1,
            1,
            err,
        )
    });
    let rmt_root = unsafe { un_rmt_root_cx(u) };
    u.ccx =
        unsafe { sift_f2agg_mcxt_create(rmt_root, c"sift agg unnest heap chunk".as_ptr(), err) };
    if u.ccx.is_null() {
        return status_from_err(err);
    }
    if !x.heap_where.is_null() || !x.elem_array.is_null() || u.ntests > 0 || !u.st[0].rec.is_null()
    {
        crate::try_status!(unsafe { u_pg_estate_open(u, heap, err) });
        for s in 0..(u.nst as usize) {
            let arr_expr = if s == 0 {
                if !x.elem_array.is_null() {
                    unsafe { sift_r3_pg_list_nth(x.elem_array, 0) }
                } else {
                    ptr::null_mut()
                }
            } else if !x.stream_arrays.is_null() {
                unsafe { sift_r3_pg_list_nth(x.stream_arrays, (s - 1) as c_int) }
            } else {
                ptr::null_mut()
            };
            if !arr_expr.is_null() {
                crate::try_status!(unsafe {
                    u_pg_prep_in_estate(
                        u.estate,
                        1,
                        arr_expr,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        &mut u.st[s].arr,
                        err,
                    )
                });
            }
        }
        if !u.st[0].rec.is_null() {
            // SAFETY: `SiftAggRecFn.need_val` — set via late_probe_open or check offset.
            if !x.late_where.is_null() {
                // SAFETY: `SiftAggRecFn` field `need_val` checked below via `u_pg_prep_in_estate`!
                // Wait: let's set `need_val` in `u_pg_prep_in_estate` op 2!
            }
            crate::try_status!(unsafe {
                u_pg_prep_in_estate(
                    u.estate,
                    2,
                    x.late_probe,
                    x.late_where,
                    u.st[0].rec,
                    &mut u.probe,
                    err,
                )
            });
        }
    }
    u.pidx = match unsafe { pg_alloc_slice::<u32>(ptr::null_mut(), VEC_LEN, false, err) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    u.eidx = match unsafe { pg_alloc_slice::<u32>(ptr::null_mut(), VEC_LEN, false, err) } {
        Ok(p) => p,
        Err(st) => return st,
    };
    crate::try_status!(unsafe { setup_cols(u, &r, err) });
    if !x.r#where.is_null() {
        u.has_where = true;
        let mut ok_b = false;
        crate::try_status!(unsafe {
            u_pg_clause_bind(x.r#where, spec_p, &mut u.r#where, &mut ok_b, err)
        });
        let nf = spec.nfcols.max(1) as usize;
        u.wvecs = match unsafe { pg_alloc_slice::<*mut CSiftVec>(ptr::null_mut(), nf, true, err) } {
            Ok(p) => p,
            Err(st) => return st,
        };
        u.wcol = match unsafe { pg_alloc_slice::<c_int>(ptr::null_mut(), nf, false, err) } {
            Ok(p) => p,
            Err(st) => return st,
        };
        for i in 0..(spec.nfcols.max(0) as usize) {
            let fc = &spec.fcol[i];
            let fl = col_is_flag(fc);
            let wc = if fc.src == UN_SRC_ATTR && fc.derive == 0 && !fl {
                let mut ci = 0i32;
                crate::try_status!(unsafe { col_index(u, &r, fc, false, &mut ci, err) });
                ci
            } else {
                -1
            };
            unsafe { *u.wcol.add(i) = wc };
            // SAFETY: direct Rust `sift_clause_reads`.
            u.where_flags |= fl && unsafe { sift_clause_reads(&u.r#where, i as c_int) };
            if fl {
                let fk = (fc.attno - UN_VATT_XFLAG) as usize;
                u.flag_used[fk] = true;
                unsafe { *u.wvecs.add(i) = &raw mut u.flagv[fk] };
            }
        }
    }
    if !x.elem_where.is_null() {
        crate::try_status!(unsafe { u_pg_elem_eval_open(x.elem_where, &mut u.eev, err) });
    }
    if u.ntests > 0 {
        u.path_bounds = unsafe { sift_agg_unnest_path_bounds(x) };
        let tq_len = unsafe { sift_r3_pg_list_len(x.test_quals) }.min(u.ntests);
        for k in 0..(tq_len as usize) {
            for c in 0..(x.test[k].ncmps.max(0) as usize) {
                u.outer_att[k * UN_XCMPS + c] =
                    unsafe { u_pg_heap_attno(u.host, u.table, x.test[k].cmp[c].outer) };
            }
            let tq = unsafe { sift_r3_pg_list_nth(x.test_quals, k as c_int) };
            let second = unsafe { sift_r3_pg_list_nth(tq, 1) };
            if !second.is_null() && unsafe { sift_r3_pg_list_len(second) } > 0 {
                let expr = unsafe { sift_r3_pg_list_nth(second, 0) };
                crate::try_status!(unsafe {
                    u_pg_prep_in_estate(
                        u.estate,
                        1,
                        expr,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        &mut u.heap_test[k],
                        err,
                    )
                });
            }
            u.flag_data[k] = unsafe {
                u_pg_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    VEC_LEN * size_of::<i64>(),
                    0,
                    true,
                    err,
                )
            }
            .cast();
            u.flag_valid[k] = unsafe {
                u_pg_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    VEC_WORDS * size_of::<u64>(),
                    0,
                    true,
                    err,
                )
            }
            .cast();
            if u.flag_data[k].is_null() || u.flag_valid[k].is_null() {
                return status_from_err(err);
            }
        }
    }
    crate::try_status!(unsafe { setup_bq(u, &r, err) });
    {
        let mut un_cols: Vec<CSiftUnColumn> = Vec::with_capacity(u.ncols.max(1) as usize);
        for i in 0..(u.ncols as usize) {
            let c = unsafe { *u.cols.add(i) };
            un_cols.push(CSiftUnColumn {
                r#type: if c.mask > 0 {
                    SVEC_I64
                } else {
                    vec_type_of_cls(c.cls)
                },
                month: c.month,
                nan_refused: c.nan_refused,
                _pad: [0; 2],
            });
        }
        let mut fcb = FactCbArg {
            u: u as *mut CUnRun,
            r: &r,
            err,
            st: SiftStatus::Ok,
        };
        let lay = CSiftUnLayout {
            cols: un_cols.as_ptr(),
            etype: u.st[0].etype.as_ptr(),
            nmain: if x.elem.semi { x.ndims } else { x.nmain },
            _pad: [0; 4],
            fact: fact_index_cb,
            arg: (&raw mut fcb).cast(),
        };
        // SAFETY: zero-init `u.em` and set input fields.
        unsafe {
            u.em = core::mem::zeroed();
            u.em.spec = spec_p;
            u.em.rows = rows;
            u.em.obs = &raw mut u.obs;
            u.em.ncols = u.ncols;
            u.em.eused = u.eused.as_mut_ptr();
            u.em.flag_used = u.flag_used.as_mut_ptr();
            u.em.flagv = u.flagv.as_ptr();
            u.em.tidv = &raw const u.tidv;
            u.em.pidx = u.pidx;
            u.em.eidx = u.eidx;
            u.em.probe = u.probe;
            u.em.econtext = u.econtext;
        }
        crate::try_status!(unsafe { u_pg_un_setup(&mut u.em, &lay, g, star, err) });
        if fcb.st != SiftStatus::Ok {
            return fcb.st;
        }
        u.pipe = u.em.pipe.cast();
        u.row_slot = u.em.row_slot;
        if !spec.scope_weights.is_null() {
            unsafe {
                (*u.pipe).sink = sift_f2_unnest_scope_sink as *const c_void;
                (*u.pipe).sink_arg = (u as *mut CUnRun).cast();
            }
        }
    }
    crate::try_status!(unsafe { dict_open_inner(u, err) });
    let nc = u.ncols.max(1) as usize;
    let alloc_z = |sz: usize| -> Result<*mut c_void, SiftStatus> {
        let p = unsafe { u_pg_alloc(ptr::null_mut(), ptr::null_mut(), 0, sz, 0, true, err) };
        if p.is_null() {
            Err(status_from_err(err))
        } else {
            Ok(p)
        }
    };
    let (fv, jdata, jvalid, pcol) = match (
        alloc_z(nc * size_of::<CSiftVec>()),
        alloc_z(nc * size_of::<*mut c_void>()),
        alloc_z(nc * size_of::<*mut u64>()),
        alloc_z(nc * size_of::<c_int>()),
    ) {
        (Ok(a), Ok(b), Ok(c), Ok(d)) => (a, b, c, d),
        (Err(s), _, _, _) | (_, Err(s), _, _) | (_, _, Err(s), _) | (_, _, _, Err(s)) => return s,
    };
    u.fv = fv.cast();
    u.jdata = jdata.cast();
    u.jvalid = jvalid.cast();
    u.pcol = pcol.cast();
    for i in 0..(u.ncols as usize) {
        unsafe { *u.pcol.add(i) = i as c_int };
        let c = unsafe { *u.cols.add(i) };
        if c.json || c.mask > 0 {
            let jd = unsafe {
                u_pg_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    VEC_LEN * size_of::<crate::agg_exec_f2_ffi::CSiftStrView>() + UN_VEC_PAD,
                    UN_VEC_ALIGN,
                    false,
                    err,
                )
            };
            let jv = unsafe {
                u_pg_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    VEC_WORDS * size_of::<u64>(),
                    0,
                    true,
                    err,
                )
            };
            if jd.is_null() || jv.is_null() {
                return status_from_err(err);
            }
            unsafe {
                *u.jdata.add(i) = jd;
                *u.jvalid.add(i) = jv.cast();
            }
        }
    }
    crate::try_status!(unsafe {
        u_pg_vet_begin(u.vet.as_mut_ptr().cast(), heap, snap, stats, err)
    });
    // SAFETY: direct Rust `sift_agg_vis_open`.
    unsafe { sift_agg_vis_open(u.vis.as_mut_ptr().cast(), u.vet.as_mut_ptr().cast(), index) };
    {
        // SAFETY: zero-init `SiftF2PullSpec`.
        let mut ps: CSiftF2PullSpec = unsafe { core::mem::zeroed() };
        ps.ncols = u.ncols;
        ps.nmasks = u.nmasks;
        ps.ngroups = u.nst;
        if u.ncols > 0 {
            ps.col = match unsafe {
                pg_alloc_slice::<CSiftF2PullCol>(ptr::null_mut(), u.ncols as usize, true, err)
            } {
                Ok(p) => p,
                Err(st) => return st,
            };
        }
        if u.nmasks > 0 {
            ps.mask = match unsafe {
                pg_alloc_slice::<CSiftF2PullMask>(ptr::null_mut(), u.nmasks as usize, true, err)
            } {
                Ok(p) => p,
                Err(st) => return st,
            };
        }
        let tot_g = (u.nst + u.nmaps) as usize;
        if tot_g > 0 {
            ps.group = match unsafe {
                pg_alloc_slice::<CSiftF2PullGroup>(ptr::null_mut(), tot_g, true, err)
            } {
                Ok(p) => p,
                Err(st) => return st,
            };
        }
        for i in 0..(u.ncols as usize) {
            let c = unsafe { *u.cols.add(i) };
            let vt = if !c.member {
                vec_type_of_cls(c.cls)
            } else if c.map > 0 || c.length || c.ileaf {
                SVEC_I64
            } else {
                SVEC_F64
            };
            unsafe {
                *ps.col.add(i) = CSiftF2PullCol {
                    leaf: c.leaf,
                    vec_type: vt,
                    scale: 0,
                    kind: false,
                    null_raises: false,
                    jtype: c.jtype,
                    jbase: c.jbase,
                    int_bits: 0,
                    nan: nan_col(&c),
                };
                if c.mask > 0 {
                    (*ps.mask.add((c.mask - 1) as usize)).leaf = c.leaf;
                }
            }
        }
        for s in 0..(u.nst as usize) {
            let st = &u.st[s];
            let el = unsafe { &*st.el };
            let mut grp: CSiftF2PullGroup = unsafe { core::mem::zeroed() };
            grp.leaf = el.group_leaf;
            grp.image = el.image;
            grp.absent_empty = el.r#fn != UN_E_PATH;
            grp.nchild = st.nchild;
            for pc in 0..(st.nchild as usize) {
                let c = st.child_slot[pc] as usize;
                grp.child[pc] = CSiftF2PullCol {
                    leaf: el.col_leaf[c],
                    vec_type: st.ctype[pc],
                    scale: 0,
                    kind: el.col_kind[c],
                    null_raises: unsafe { sift_agg_elem_null_cast_raises(st.el, c as c_int) },
                    jtype: false,
                    jbase: 0,
                    int_bits: unsafe { sift_agg_elem_int_bits(st.el, c as c_int) } as u8,
                    nan: false,
                };
            }
            unsafe { *ps.group.add(s) = grp };
        }
        for m in 0..(u.nmaps as usize) {
            let mp = unsafe { *u.map.add(m) };
            let mut grp: CSiftF2PullGroup = unsafe { core::mem::zeroed() };
            grp.leaf = mp.group;
            grp.nchild = 2;
            grp.child[0].leaf = mp.key;
            grp.child[0].vec_type = SVEC_DICT32;
            grp.child[1].leaf = mp.value;
            grp.child[1].vec_type = SVEC_F64;
            let idx = ps.ngroups as usize;
            ps.ngroups += 1;
            unsafe { *ps.group.add(idx) = grp };
        }
        u.ps = ps;
    }
    let mut qs = UN_QUALS_PARTIAL;
    let mut ps_copy = u.ps;
    crate::try_status!(unsafe {
        where_preds_inner(u, &r, keys, nkeys, &mut ps_copy, &mut qs, err)
    });
    u.ps = ps_copy;
    u.where_preds = qs == UN_QUALS_EXACT;
    u.where_empty = qs == UN_QUALS_EMPTY;
    if !u.where_empty {
        let mut nz = 0i32;
        let mut z: *const CSiftColPrune = ptr::null();
        crate::try_status!(unsafe {
            u_pg_zone_tests(spec_p, u.host, u.star, &mut nz, u.stats, &mut z, err)
        });
        if nz > 0 {
            u.ps.zones = z.cast();
            u.ps.nzones = nz;
        }
    }
    let mut ps_copy = u.ps;
    crate::try_status!(unsafe { elem_preds_inner(u, &r, star, &mut ps_copy, err) });
    u.ps = ps_copy;
    SiftStatus::Ok
}
