use crate::f2::scope::unnest::dict_map::dict_open_inner;
use crate::f2::scope::unnest::format1::Format1Source;
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::{col_index, nan_col, setup_cols};
use crate::f2::scope::unnest::run::rows::setup_bq;
use crate::f2::scope::unnest::run::{elem_col_in_distinct, sift_f2_unnest_scope_sink};
use crate::f2::scope::unnest::where_eval::{elem_preds_inner, where_preds_inner};
use crate::host::{
    sift_agg_elem_int_bits, sift_agg_elem_read_type, sift_agg_group_exec_budget, sift_agg_vis_open, sift_clause_reads,
    sift_rs_r3_mem_init,
};
use crate::shared::{
    CSiftAggScanStats, CSiftAggSpec, CSiftF2PullCol, CSiftF2PullGroup, CSiftF2PullMask, CSiftF2PullSpec, CSiftVec,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::PgList;
use sift_abi::agg::{SVEC_DICT32, SVEC_F64, SVEC_I64};
use sift_abi::{HostRel, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::zero::FromZeros;
use sift_vec::{VEC_LEN, VEC_WORDS};

struct FactCbArg<'a> {
    u: *mut CUnRun,
    r: &'a CUnLeaves,
    err: Option<SiftError>,
}

unsafe extern "C" fn fact_index_cb(arg: *mut c_void, col: *const CSiftAggCol, mo: bool) -> c_int {
    unsafe {
        let fa = &mut *arg.cast::<FactCbArg<'_>>();
        if fa.err.is_some() {
            return 0;
        }
        match col_index(&mut *fa.u, fa.r, &*col, mo) {
            Ok(idx) => idx,
            Err(e) => {
                fa.err = Some(e);
                0
            }
        }
    }
}

pub(crate) unsafe fn unnest_open_run_inner(
    u: &mut CUnRun,
    spec_p: *const CSiftAggSpec,
    g: *mut c_void,
    rows: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut sift_pg_sys::pg::ScanKeyData,
    nkeys: i32,
    snap: *mut sift_abi::HostSnap,
    stats: *mut CSiftAggScanStats,
    star: *mut c_void,
    format1: bool,
) -> Result<(), SiftError> {
    unsafe {
        *u = sift_pg_base::zero::FromZeros::new_zeroed();
        u.host = if !index.is_null() { index.cast() } else { heap.cast() };
        u.table = index.is_null();
        u.snap = snap;
        u.star = star;
        u.rows = rows;
        u.budget = sift_agg_group_exec_budget(g.cast::<sift_pg_agg_exec::group::abi::CSiftAggGroup>().as_ref()).cast();
        u.cov_date_col = -1;
        let r = if format1 {
            u.format1 = Format1Source::new(&*u.host, u.table, &*snap)?;
            CUnLeaves { schema: ptr::null(), first: ptr::null(), key_leaf: ptr::null() }
        } else {
            u_pg_host_leaves(u.host.cast(), u.table)?
        };
        let format1 = u.format1;
        u.spec = spec_p;
        let spec = &*spec_p;
        let x = &*spec.ext;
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
                let rt = sift_agg_elem_read_type(el, c as c_int);
                let d32 = format1.is_null()
                    && s == 0
                    && ((c == 0 && (el.r#fn == UN_E_EACH || el.r#fn == UN_E_EACH_TEXT || el.r#fn == UN_E_OBJECT_KEYS))
                        || (el.r#fn == UN_E_MEMBERS
                            && el.col_leaf[c] >= 0
                            && el.col_valid_type[c] == 0
                            && crate::host::agg_class_of_oid(rt) == UN_CLS_TEXT
                            && !elem_col_in_distinct(spec, c as c_int)));
                st.etype[c] = if c as c_int == ord {
                    SVEC_I64
                } else if el.col_type[c] == UN_OID_NUMERIC {
                    SVEC_DATUM
                } else {
                    vec_type_of_cls(crate::host::agg_class_of_oid(el.col_type[c]))
                };
                if el.col_leaf[c] == UN_ORD_LEAF {
                    continue;
                }
                let nc = st.nchild as usize;
                st.child_slot[nc] = c as c_int;
                st.ctype[nc] = if d32 { SVEC_DICT32 } else { vec_type_of_cls(crate::host::agg_class_of_oid(rt)) };
                st.nchild += 1;
            }
            st.heap_att =
                if s == 0 { u_pg_heap_attno(u.host.cast::<c_void>().as_ref(), u.table, x.elem.attno) } else { 0 };
            if el.r#fn == UN_E_UNNEST {
                u_pg_type_meta(el.r#type, &mut st.typlen, &mut st.typbyval, &mut st.typalign)?;
            } else if el.r#fn != UN_E_PATH {
                let names = if s == 0 {
                    x.elem_names.cast()
                } else if !x.stream_names.is_null() {
                    sift_r3_pg_list_nth(x.stream_names.cast::<PgList>().as_ref(), (s - 1) as c_int).as_ptr()
                } else {
                    ptr::null_mut()
                };
                u_pg_prep_in_estate(
                    None,
                    0,
                    Some(&*(el as *const crate::shared::CSiftAggXElem).cast::<c_void>()),
                    names.as_ref(),
                    None,
                    &mut st.rec,
                )?;
            }
        }
        let cur_cx = u_pg_mcxt_ctx(None, 1);
        u.bcx = crate::scope::leaf::call_host_init(ptr::null_mut(), |out, err| {
            let cx = sift_f2agg_mcxt_create(ptr::null_mut(), c"sift agg unnest batch".as_ptr(), err);
            if cx.is_null() {
                status_from_err(err)
            } else {
                *out = cx;
                SiftStatus::Ok
            }
        })?;
        sift_pg_base::guard::call_host(|err| {
            sift_rs_r3_mem_init(u.rmt.as_mut_ptr().cast(), c"agg_unnest_heap_row".as_ptr(), cur_cx, true, 0, 1, 1, err)
        })?;
        let rmt_root = un_rmt_root_cx(u);
        u.ccx = crate::scope::leaf::call_host_init(ptr::null_mut(), |out, err| {
            let cx = sift_f2agg_mcxt_create(rmt_root, c"sift agg unnest heap chunk".as_ptr(), err);
            if cx.is_null() {
                status_from_err(err)
            } else {
                *out = cx;
                SiftStatus::Ok
            }
        })?;
        if !x.heap_where.is_null() || !x.elem_array.is_null() || u.ntests > 0 || !u.st[0].rec.is_null() {
            u_pg_estate_open(u, &*heap)?;
            for s in 0..(u.nst as usize) {
                let arr_expr = if s == 0 {
                    if !x.elem_array.is_null() {
                        sift_r3_pg_list_nth(x.elem_array.cast::<PgList>().as_ref(), 0).as_ptr()
                    } else {
                        ptr::null_mut()
                    }
                } else if !x.stream_arrays.is_null() {
                    sift_r3_pg_list_nth(x.stream_arrays.cast::<PgList>().as_ref(), (s - 1) as c_int).as_ptr()
                } else {
                    ptr::null_mut()
                };
                if !arr_expr.is_null() {
                    let mut arr = ptr::null_mut();
                    u_pg_prep_in_estate(
                        u.estate.cast::<sift_abi::PgExplainState>().as_ref(),
                        1,
                        arr_expr.as_ref(),
                        None,
                        None,
                        &mut arr,
                    )?;
                    u.st[s].arr = arr.cast();
                }
            }
            if !u.st[0].rec.is_null() {
                u_pg_prep_in_estate(
                    u.estate.cast::<sift_abi::PgExplainState>().as_ref(),
                    2,
                    x.late_probe.cast::<c_void>().as_ref(),
                    x.late_where.cast::<c_void>().as_ref(),
                    u.st[0].rec.as_ref(),
                    &mut u.probe,
                )?;
            }
        }
        u.pidx = pg_alloc_slice::<u32>(ptr::null_mut(), VEC_LEN, false)?;
        u.eidx = pg_alloc_slice::<u32>(ptr::null_mut(), VEC_LEN, false)?;
        setup_cols(u, &r)?;
        if !x.r#where.is_null() {
            u.has_where = true;
            let mut ok_b = false;
            u_pg_clause_bind(x.r#where.cast::<PgList>().as_ref(), spec, &mut u.r#where, &mut ok_b)?;
            let nf = spec.nfcols.max(1) as usize;
            u.wvecs = pg_alloc_slice::<*mut CSiftVec>(ptr::null_mut(), nf, true)?;
            u.wcol = pg_alloc_slice::<c_int>(ptr::null_mut(), nf, false)?;
            for i in 0..(spec.nfcols.max(0) as usize) {
                let fc = &spec.fcol[i];
                let fl = col_is_flag(fc);
                let wc = if fc.src == UN_SRC_ATTR && fc.derive == 0 && !fl { col_index(u, &r, fc, false)? } else { -1 };
                *u.wcol.add(i) = wc;
                u.where_flags |= fl && sift_clause_reads(&u.r#where, i as c_int);
                if fl {
                    let fk = (fc.attno - UN_VATT_XFLAG) as usize;
                    u.flag_used[fk] = true;
                    *u.wvecs.add(i) = &raw mut u.flagv[fk];
                }
            }
        }
        if !x.elem_where.is_null() {
            u_pg_elem_eval_open(&*x.elem_where.cast(), &mut u.eev)?;
        }
        if u.ntests > 0 {
            u.path_bounds = sift_agg_unnest_path_bounds(x).cast();
            for (k, tq) in list_iter_ptr::<c_void>(x.test_quals.cast()).take(u.ntests.max(0) as usize).enumerate() {
                for c in 0..(x.test[k].ncmps.max(0) as usize) {
                    u.outer_att[k * UN_XCMPS + c] =
                        u_pg_heap_attno(u.host.cast::<c_void>().as_ref(), u.table, x.test[k].cmp[c].outer);
                }
                let second = sift_r3_pg_list_nth(tq.cast::<PgList>().as_ref(), 1).as_ptr();
                if !second.is_null() && sift_r3_pg_list_len(second.cast::<PgList>().as_ref()) > 0 {
                    let expr = sift_r3_pg_list_nth(second.cast::<PgList>().as_ref(), 0).as_ptr();
                    u_pg_prep_in_estate(
                        u.estate.cast::<sift_abi::PgExplainState>().as_ref(),
                        1,
                        expr.as_ref(),
                        None,
                        None,
                        &mut u.heap_test[k],
                    )?;
                }
                u.flag_data[k] = pg_alloc_slice::<i64>(ptr::null_mut(), VEC_LEN, true)?;
                u.flag_valid[k] = pg_alloc_slice::<u64>(ptr::null_mut(), VEC_WORDS, true)?;
            }
        }
        setup_bq(u, &r)?;
        {
            let mut un_cols: Vec<CSiftUnColumn> = Vec::with_capacity(u.ncols.max(1) as usize);
            for (i, &c) in sift_pg_base::guard::opt_slice(u.cols, u.ncols as usize).iter().enumerate() {
                un_cols.push(CSiftUnColumn {
                    r#type: match format1.as_ref() {
                        Some(source) => source.columns()[i].r#type as u32,
                        None if c.mask > 0 => SVEC_I64,
                        None => vec_type_of_cls(c.cls),
                    },
                    month: c.month,
                    nan_refused: c.nan_refused,
                });
            }
            let mut fcb = FactCbArg { u: u as *mut CUnRun, r: &r, err: None };
            let lay = CSiftUnLayout {
                cols: un_cols.as_ptr(),
                etype: u.st[0].etype.as_ptr(),
                ndims: if x.elem.semi { x.ndims } else { x.nmain },
                index: Some(fact_index_cb),
                arg: (&raw mut fcb).cast(),
            };
            u.em = FromZeros::new_zeroed();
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
            u_pg_un_setup(&mut u.em, &lay, g.as_ref(), star.as_ref())?;
            if let Some(e) = fcb.err {
                return Err(e);
            }
            u.pipe = u.em.pipe.cast();
            u.row_slot = u.em.row_slot;
            if !spec.scope_weights.is_null() {
                (*u.pipe).sink = (sift_f2_unnest_scope_sink as *const u8).cast();
                (*u.pipe).sink_arg = core::ptr::from_mut(u).cast();
            }
        }
        if format1.is_null() {
            dict_open_inner(u)?;
        }
        let nc = u.ncols.max(1) as usize;
        u.fv = pg_alloc_slice::<CSiftVec>(ptr::null_mut(), nc, true)?;
        u.jdata = pg_alloc_slice::<*mut c_void>(ptr::null_mut(), nc, true)?;
        u.jvalid = pg_alloc_slice::<*mut u64>(ptr::null_mut(), nc, true)?;
        u.pcol = pg_alloc_slice::<c_int>(ptr::null_mut(), nc, true)?;
        let pcol = crate::guard::opt_slice_mut(u.pcol, nc);
        let jdata = crate::guard::opt_slice_mut(u.jdata, nc);
        let jvalid = crate::guard::opt_slice_mut(u.jvalid, nc);
        for (i, c) in crate::guard::opt_slice(u.cols, u.ncols as usize).iter().enumerate() {
            pcol[i] = i as c_int;
            if c.json || c.mask > 0 {
                jdata[i] = pg_alloc_rs(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    VEC_LEN * size_of::<crate::shared::CSiftStrView>() + UN_VEC_PAD,
                    UN_VEC_ALIGN,
                    false,
                )?
                .cast();
                jvalid[i] = pg_alloc_slice::<u64>(ptr::null_mut(), VEC_WORDS, true)?;
            }
        }
        u_pg_vet_begin(&mut u.vet, heap.as_ref(), snap.as_ref(), stats.as_mut())?;
        sift_agg_vis_open(
            u.vis.as_mut_ptr().cast(),
            (&raw mut u.vet).cast(),
            if format1.is_null() { index.as_ref() } else { None },
        );
        {
            let mut ps: CSiftF2PullSpec = FromZeros::new_zeroed();
            ps.ncols = u.ncols;
            ps.nmasks = u.nmasks;
            ps.ngroups = u.nst;
            if u.ncols > 0 {
                ps.col = pg_alloc_slice::<CSiftF2PullCol>(ptr::null_mut(), u.ncols as usize, true)?;
            }
            if u.nmasks > 0 {
                ps.mask = pg_alloc_slice::<CSiftF2PullMask>(ptr::null_mut(), u.nmasks as usize, true)?;
            }
            let tot_g = (u.nst + u.nmaps) as usize;
            if tot_g > 0 {
                ps.group = pg_alloc_slice::<CSiftF2PullGroup>(ptr::null_mut(), tot_g, true)?;
            }
            for (i, &c) in sift_pg_base::guard::opt_slice(u.cols, u.ncols as usize).iter().enumerate() {
                let input = format1.as_ref().map(|source| source.columns()[i]);
                let vt = if let Some(input) = input {
                    input.r#type as u32
                } else if !c.member {
                    vec_type_of_cls(c.cls)
                } else if c.map > 0 || c.length || c.ileaf {
                    SVEC_I64
                } else {
                    SVEC_F64
                };
                crate::guard::opt_slice_mut(ps.col, u.ncols as usize)[i] = CSiftF2PullCol {
                    leaf: c.leaf,
                    vec_type: vt,
                    scale: input.map_or(0, |input| input.scale),
                    kind: false,
                    null_raises: false,
                    jtype: c.jtype,
                    jbase: c.jbase,
                    int_bits: 0,
                    nan: nan_col(&c),
                };
                if c.mask > 0 {
                    crate::guard::opt_slice_mut(ps.mask, u.nmasks as usize)[(c.mask - 1) as usize].leaf = c.leaf;
                }
            }
            for s in 0..(u.nst as usize) {
                let st = &u.st[s];
                let el = &*st.el;
                let mut grp: CSiftF2PullGroup = FromZeros::new_zeroed();
                grp.leaf = el.group_leaf;
                grp.image = el.image;
                grp.absent_empty = el.r#fn != UN_E_PATH;
                if !format1.is_null() {
                    grp.objects = matches!(el.r#fn, UN_E_RECORDSET | UN_E_PATH);
                    grp.null_arrays = el.r#fn == UN_E_UNNEST;
                }
                grp.nchild = st.nchild;
                for pc in 0..(st.nchild as usize) {
                    let c = st.child_slot[pc] as usize;
                    grp.child[pc] = CSiftF2PullCol {
                        leaf: el.col_leaf[c],
                        vec_type: st.ctype[pc],
                        scale: 0,
                        kind: el.col_kind[c],
                        null_raises: sift_agg_elem_null_cast_raises(&*st.el, c as c_int),
                        jtype: false,
                        jbase: 0,
                        int_bits: sift_agg_elem_int_bits(st.el.as_ref(), c as c_int) as u8,
                        nan: false,
                    };
                }
                crate::guard::opt_slice_mut(ps.group, tot_g)[s] = grp;
            }
            for &mp in sift_pg_base::guard::opt_slice(u.map, u.nmaps as usize) {
                let mut grp: CSiftF2PullGroup = FromZeros::new_zeroed();
                grp.leaf = mp.group;
                grp.nchild = 2;
                grp.child[0].leaf = mp.key;
                grp.child[0].vec_type = SVEC_DICT32;
                grp.child[1].leaf = mp.value;
                grp.child[1].vec_type = SVEC_F64;
                let idx = ps.ngroups as usize;
                ps.ngroups += 1;
                crate::guard::opt_slice_mut(ps.group, tot_g)[idx] = grp;
            }
            u.ps = ps;
        }
        if !format1.is_null() {
            return Ok(());
        }
        let (mut qs, mut ps_copy) = (UN_QUALS_PARTIAL, u.ps);
        where_preds_inner(u, &r, crate::guard::opt_slice(keys, nkeys.max(0) as usize), &mut ps_copy, &mut qs)?;
        u.ps = ps_copy;
        u.where_preds = qs == UN_QUALS_EXACT;
        u.where_empty = qs == UN_QUALS_EMPTY;
        if !u.where_empty {
            let (mut nz, mut z) = (0i32, ptr::null());
            u_pg_zone_tests(
                spec,
                u.host.cast::<c_void>().as_ref(),
                u.star.as_ref(),
                &mut nz,
                u.stats.as_mut(),
                &mut z,
            )?;
            if nz > 0 {
                u.ps.zones = z;
                u.ps.nzones = nz;
            }
        }
        let mut ps_copy = u.ps;
        elem_preds_inner(u, &r, star.as_mut(), &mut ps_copy)?;
        u.ps = ps_copy;
        Ok(())
    }
}
