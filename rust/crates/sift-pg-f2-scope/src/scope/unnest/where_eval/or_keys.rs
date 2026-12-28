pub(super) use crate::abi::consts::INDEX_MAX_KEYS;
pub(super) use crate::f2::consts::SIFT_POINT_MAX_VALUES;
use crate::f2::scope::unnest::run::abi::*;
use crate::shared::{CSiftColSchema, SiftColPred};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COL_CMP_IN;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::col::abi::SiftColValue;
pub(super) unsafe fn eval_rhs_node(
    es: *mut c_void,
    rhs: *const c_void,
    typid: &mut u32,
    val: &mut usize,
    isnull: &mut bool,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        let mut ni = CUNodeInfo::default();
        u_pg_node_unpack(rhs, true, &mut ni);
        if ni.kind == UN_NODE_CONST {
            *typid = ni.oid;
            *val = ni.val;
            *isnull = ni.b1;
            *ok_out = true;
            return SiftStatus::Ok;
        }
        if ni.kind == UN_NODE_PARAM && !es.is_null() {
            return u_pg_eval_param(es, rhs, typid, val, isnull, ok_out, err);
        }
        SiftStatus::Ok
    }
}
pub(super) struct WhereKeyArgs<'a0, 'a1> {
    pub(super) host: *mut c_void,
    pub(super) store: *const sift_pg_table::types::CSiftF2Store,
    pub(super) es: *mut c_void,
    pub(super) q: *const c_void,
    pub(super) bq: bool,
    pub(super) k: &'a0 mut CScanKeyData,
    pub(super) ok_out: &'a1 mut bool,
    pub(super) err: *mut SiftErrBuf,
}
pub(super) unsafe fn where_key(
    WhereKeyArgs {
        host,
        store,
        es,
        q,
        bq,
        k,
        ok_out,
        err,
    }: WhereKeyArgs<'_, '_>,
) -> SiftStatus {
    *ok_out = false;
    let mut qi = CUNodeInfo::default();
    unsafe { u_pg_node_unpack(q, false, &mut qi) };
    if qi.kind == UN_NODE_NULLTEST {
        if qi.b1 {
            return SiftStatus::Ok;
        }
        let mut arg_i = CUNodeInfo::default();
        unsafe { u_pg_node_unpack(qi.p1, true, &mut arg_i) };
        if arg_i.kind != UN_NODE_VAR
            || (bq && (arg_i.i1 != UN_BQ_RELID || !arg_i.b1))
            || arg_i.i2 < 1
        {
            return SiftStatus::Ok;
        }
        let att = unsafe { u_pg_att_map(host, store, arg_i.i2, bq) };
        if att == 0 {
            return SiftStatus::Ok;
        }
        *k = FromZeros::new_zeroed();
        k.sk_attno = att;
        k.sk_flags = UN_SK_ISNULL
            | if qi.i1 == UN_NT_IS_NULL {
                UN_SK_SEARCHNULL
            } else {
                UN_SK_SEARCHNOTNULL
            };
        *ok_out = true;
        return SiftStatus::Ok;
    }
    let saop = qi.kind == UN_NODE_SAOP;
    if !saop && qi.kind != UN_NODE_OPEXPR {
        return SiftStatus::Ok;
    }
    if (saop && !qi.b1) || qi.i1 != 2 {
        return SiftStatus::Ok;
    }
    let mut opno = qi.oid;
    let coll = if saop { qi.oid2 } else { qi.i2 as u32 };
    let (a0, a1) = unsafe {
        (
            sift_r3_pg_list_nth(qi.p1.cast(), 0),
            sift_r3_pg_list_nth(qi.p1.cast(), 1),
        )
    };
    let arg: *const c_void = a0;
    let mut rhs: *const c_void = a1;
    let mut att = {
        let mut t = CUNodeInfo::default();
        unsafe { u_pg_node_unpack(arg, true, &mut t) };
        if t.kind == UN_NODE_VAR && (!bq || (t.i1 == UN_BQ_RELID && t.b1)) && t.i2 >= 1 {
            unsafe { u_pg_att_map(host, store, t.i2, bq) }
        } else {
            0
        }
    };
    if !saop && att == 0 {
        let mut t = CUNodeInfo::default();
        unsafe { u_pg_node_unpack(rhs, true, &mut t) };
        let ratt = if t.kind == UN_NODE_VAR && (!bq || (t.i1 == UN_BQ_RELID && t.b1)) && t.i2 >= 1 {
            unsafe { u_pg_att_map(host, store, t.i2, bq) }
        } else {
            0
        };
        if ratt != 0 {
            let mut comm = 0u32;
            let mut ig = 0i32;
            crate::try_status!(unsafe {
                u_pg_op_strategy(UPgOpStrategyArgs {
                    host,
                    store,
                    att: ratt,
                    opno,
                    text_def: false,
                    comm_out: &mut comm,
                    strat_out: &mut ig,
                    err,
                })
            });
            if comm == 0 {
                return SiftStatus::Ok;
            }
            opno = comm;
            rhs = a0;
            att = ratt;
        }
    }
    if att == 0 {
        return SiftStatus::Ok;
    }
    let mut rt = 0u32;
    let mut rv = 0usize;
    let mut rn = false;
    let mut rhs_ok = false;
    crate::try_status!(unsafe {
        eval_rhs_node(es, rhs, &mut rt, &mut rv, &mut rn, &mut rhs_ok, err)
    });
    if !rhs_ok {
        return SiftStatus::Ok;
    }
    let mut strat = 0i32;
    crate::try_status!(unsafe {
        u_pg_op_strategy(UPgOpStrategyArgs {
            host,
            store,
            att,
            opno,
            text_def: false,
            comm_out: ptr::null_mut(),
            strat_out: &mut strat,
            err,
        })
    });
    if strat == 0 {
        return SiftStatus::Ok;
    }
    *k = FromZeros::new_zeroed();
    k.sk_attno = att;
    k.sk_strategy = strat as i16;
    k.sk_subtype = rt;
    k.sk_collation = coll;
    k.sk_argument = rv;
    k.sk_flags = (if saop { UN_SK_SEARCHARRAY } else { 0 }) | (if rn { UN_SK_ISNULL } else { 0 });
    if bq && (k.sk_flags & UN_SK_SEARCHARRAY) != 0 && (k.sk_flags & UN_SK_ISNULL) == 0 {
        let mut nitems = 0i32;
        let (mut et, mut vp, mut np, mut ao, mut at) = (0, ptr::null_mut(), ptr::null_mut(), 0, 0);
        crate::try_status!(unsafe {
            u_pg_where_array_ops(UPgWhereArrayOpsArgs {
                mode: 2,
                arr_in: rv,
                elemtype: 0,
                vals_in: ptr::null_mut(),
                nvals_in: 0,
                et_out: &mut et,
                vals_out: &mut vp,
                nulls_out: &mut np,
                n_out: &mut nitems,
                arr_out: &mut ao,
                at_out: &mut at,
                err,
            })
        });
        let (mut wm_kb, mut hm, mut ef) = (0, 0, false);
        u_pg_globals(&mut wm_kb, &mut hm, &mut ef);
        let pv_lim = unsafe {
            crate::c::sift_host_limit_get(c"point_values".as_ptr(), SIFT_POINT_MAX_VALUES)
        } as usize;
        let mem_lim = ((wm_kb as usize) * 1024 / 4) / size_of::<SiftColValue>();
        if (nitems as usize) > pv_lim.min(mem_lim) {
            return SiftStatus::Ok;
        }
    }
    *ok_out = true;
    SiftStatus::Ok
}
unsafe fn flatten_bool(
    n: *const c_void,
    want_op: c_int,
    out: &mut Vec<*const c_void>,
    lim: usize,
) -> bool {
    unsafe {
        let mut ni = CUNodeInfo::default();
        u_pg_node_unpack(n, true, &mut ni);
        if ni.kind == UN_NODE_BOOLEXPR && ni.i1 == want_op {
            for i in 0..ni.i2 {
                let a = sift_r3_pg_list_nth(ni.p1.cast(), i);
                if !flatten_bool(a, want_op, out, lim) {
                    return false;
                }
            }
            return true;
        }
        out.push(n);
        out.len() <= lim
    }
}
#[derive(Default, Clone)]
struct OrAttr {
    elemtype: u32,
    collid: u32,
    vals: Vec<usize>,
    active: bool,
    allow_null: bool,
}
pub(super) struct WhereOrKeysArgs<'a1, 'a2, 'a3, 'a4> {
    pub(super) allow_null: Option<&'a1 mut [bool; INDEX_MAX_KEYS]>,
    pub(super) empty_out: &'a2 mut bool,
    pub(super) exact_out: Option<&'a3 mut bool>,
    pub(super) nout_out: &'a4 mut usize,
    pub(super) err: *mut SiftErrBuf,
}
impl<'a1, 'a2, 'a3, 'a4> WhereOrKeysArgs<'a1, 'a2, 'a3, 'a4> {
    #[inline(always)]
    pub(super) fn new(
        allow_null: Option<&'a1 mut [bool; INDEX_MAX_KEYS]>,
        empty_out: &'a2 mut bool,
        exact_out: Option<&'a3 mut bool>,
        nout_out: &'a4 mut usize,
        err: *mut SiftErrBuf,
    ) -> Self {
        Self {
            allow_null,
            empty_out,
            exact_out,
            nout_out,
            err,
        }
    }
}

pub(super) unsafe fn where_or_keys(
    host: *mut c_void,
    store: *const sift_pg_table::types::CSiftF2Store,
    es: *mut c_void,
    or_expr: *const c_void,
    bq: bool,
    out: &mut [CScanKeyData; INDEX_MAX_KEYS],
    WhereOrKeysArgs {
        mut allow_null,
        empty_out,
        mut exact_out,
        nout_out,
        err,
    }: WhereOrKeysArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        *empty_out = false;
        *nout_out = 0;
        if let Some(ex) = exact_out.as_deref_mut() {
            *ex = false;
        }
        let mut store_io = store;
        let mut natts = 0i32;
        crate::try_status!(u_pg_rel_meta(
            host,
            &mut store_io,
            false,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut natts,
            err,
        ));
        let lim = crate::c::sift_host_limit_get(c"point_values".as_ptr(), SIFT_POINT_MAX_VALUES)
            .max(1) as usize;
        let mut oi = CUNodeInfo::default();
        u_pg_node_unpack(or_expr, false, &mut oi);
        if natts <= 0
            || (natts as usize) > INDEX_MAX_KEYS
            || oi.p1.is_null()
            || t_pg_node_pred(or_expr, ptr::null(), 7)
        {
            return SiftStatus::Ok;
        }
        let mut arms: Vec<*const c_void> = Vec::new();
        if !flatten_bool(or_expr, UN_BOOL_OR, &mut arms, lim) {
            return SiftStatus::Ok;
        }
        let na = natts as usize;
        let mut cands: Vec<OrAttr> = vec![OrAttr::default(); na];
        let mut have = false;
        let mut all_es = true;
        let mut all_ex = true;
        for arm in arms {
            let mut terms: Vec<*const c_void> = Vec::new();
            let mut att: Vec<OrAttr> = vec![OrAttr::default(); na];
            let mut a_empty = false;
            let mut a_safe = true;
            let mut a_exact;
            if !flatten_bool(arm, UN_BOOL_AND, &mut terms, lim) {
                a_safe = false;
                a_exact = false;
            } else {
                a_exact = terms.len() == 1;
                for t in terms {
                    let mut ti = CUNodeInfo::default();
                    u_pg_node_unpack(t, true, &mut ti);
                    if t.is_null() {
                        a_safe = false;
                        a_exact = false;
                        continue;
                    }
                    if ti.kind == UN_NODE_CONST {
                        if ti.oid == UN_OID_BOOL && (ti.b1 || ti.val == 0) {
                            a_empty = true;
                        } else {
                            a_exact = false;
                        }
                        continue;
                    }
                    let mut k: CScanKeyData = FromZeros::new_zeroed();
                    let mut wk_ok = false;
                    crate::try_status!(where_key(WhereKeyArgs {
                        host,
                        store,
                        es,
                        q: t,
                        bq,
                        k: &mut k,
                        ok_out: &mut wk_ok,
                        err
                    }));
                    if !wk_ok {
                        a_safe = false;
                        a_exact = false;
                        continue;
                    }
                    let s = &mut att[(k.sk_attno - 1) as usize];
                    if (k.sk_flags & UN_SK_SEARCHNULL) != 0 {
                        if s.active && !s.allow_null {
                            a_empty = true;
                        } else if !s.active {
                            s.active = true;
                            s.allow_null = true;
                        }
                    } else if (k.sk_flags & UN_SK_SEARCHNOTNULL) != 0 {
                        if s.active && s.allow_null {
                            a_empty = true;
                        }
                        a_exact = false;
                    } else if (k.sk_flags & UN_SK_ISNULL) != 0 {
                        a_empty = true;
                    } else if k.sk_strategy != UN_BT_EQUAL_STRAT {
                        if s.active && s.allow_null {
                            a_empty = true;
                        }
                        a_exact = false;
                    } else if (k.sk_flags & UN_SK_SEARCHARRAY) != 0 {
                        let mut et = 0u32;
                        let mut el_p = ptr::null_mut();
                        let mut nl_p = ptr::null_mut();
                        let mut n_el = 0i32;
                        let (mut ao, mut at) = (0usize, 0u32);
                        crate::try_status!(u_pg_where_array_ops(UPgWhereArrayOpsArgs {
                            mode: 0,
                            arr_in: k.sk_argument,
                            elemtype: 0,
                            vals_in: ptr::null_mut(),
                            nvals_in: 0,
                            et_out: &mut et,
                            vals_out: &mut el_p,
                            nulls_out: &mut nl_p,
                            n_out: &mut n_el,
                            arr_out: &mut ao,
                            at_out: &mut at,
                            err
                        }));
                        let mut vals = Vec::new();
                        for j in 0..(n_el.max(0) as usize) {
                            if !*nl_p.add(j) {
                                vals.push(*el_p.add(j));
                            }
                        }
                        if vals.is_empty() || (s.active && s.allow_null) {
                            a_empty = true;
                        } else if vals.len() <= lim && (!s.active || vals.len() < s.vals.len()) {
                            *s = OrAttr {
                                elemtype: et,
                                collid: k.sk_collation,
                                vals,
                                active: true,
                                allow_null: false,
                            };
                        }
                    } else if s.active && s.allow_null {
                        a_empty = true;
                    } else if !s.active || 1 < s.vals.len() {
                        *s = OrAttr {
                            elemtype: k.sk_subtype,
                            collid: k.sk_collation,
                            vals: vec![k.sk_argument],
                            active: true,
                            allow_null: false,
                        };
                    }
                }
            }
            if a_empty {
                all_es &= a_safe;
                all_ex &= a_safe;
                continue;
            }
            all_es = false;
            all_ex &= a_exact;
            if !have {
                for i in 0..na {
                    if att[i].active {
                        let ok = att[i].vals.len() <= lim;
                        cands[i] = OrAttr {
                            elemtype: att[i].elemtype,
                            collid: att[i].collid,
                            vals: if ok { att[i].vals.clone() } else { Vec::new() },
                            active: ok,
                            allow_null: att[i].allow_null,
                        };
                    }
                }
                have = true;
            } else {
                let mut any = false;
                for i in 0..na {
                    if !cands[i].active {
                        continue;
                    }
                    if !att[i].active {
                        cands[i].active = false;
                        continue;
                    }
                    cands[i].allow_null |= att[i].allow_null;
                    if !att[i].vals.is_empty() {
                        if cands[i].vals.is_empty() {
                            cands[i].elemtype = att[i].elemtype;
                            cands[i].collid = att[i].collid;
                        } else if att[i].elemtype != cands[i].elemtype
                            || att[i].collid != cands[i].collid
                        {
                            cands[i].active = false;
                            continue;
                        }
                        if cands[i].vals.len() + att[i].vals.len() > lim {
                            cands[i].active = false;
                            continue;
                        }
                        cands[i].vals.extend_from_slice(&att[i].vals);
                    }
                    any = true;
                }
                if !any {
                    return SiftStatus::Ok;
                }
            }
        }
        if !have {
            *empty_out = all_es;
            return SiftStatus::Ok;
        }
        let mut nout = 0usize;
        for (i, c) in cands.iter_mut().enumerate() {
            if !c.active {
                continue;
            }
            if c.vals.is_empty() {
                if !c.allow_null {
                    continue;
                }
                if let Some(an) = allow_null.as_deref_mut() {
                    an[nout] = false;
                }
                let mut k: CScanKeyData = FromZeros::new_zeroed();
                k.sk_attno = (i + 1) as i16;
                k.sk_flags = UN_SK_ISNULL | UN_SK_SEARCHNULL;
                out[nout] = k;
                nout += 1;
                continue;
            }
            if c.allow_null && allow_null.is_none() {
                continue;
            }
            if c.vals.len() == 1 {
                if let Some(an) = allow_null.as_deref_mut() {
                    an[nout] = c.allow_null;
                }
                let mut k: CScanKeyData = FromZeros::new_zeroed();
                k.sk_attno = (i + 1) as i16;
                k.sk_strategy = UN_BT_EQUAL_STRAT;
                k.sk_subtype = c.elemtype;
                k.sk_collation = c.collid;
                k.sk_argument = c.vals[0];
                out[nout] = k;
                nout += 1;
            } else {
                let mut arr_d = 0usize;
                let mut at = 0u32;
                let (mut et, mut vp, mut np, mut no) = (0, ptr::null_mut(), ptr::null_mut(), 0);
                crate::try_status!(u_pg_where_array_ops(UPgWhereArrayOpsArgs {
                    mode: 1,
                    arr_in: 0,
                    elemtype: c.elemtype,
                    vals_in: c.vals.as_mut_ptr(),
                    nvals_in: c.vals.len() as i32,
                    et_out: &mut et,
                    vals_out: &mut vp,
                    nulls_out: &mut np,
                    n_out: &mut no,
                    arr_out: &mut arr_d,
                    at_out: &mut at,
                    err
                }));
                if at == 0 {
                    continue;
                }
                if let Some(an) = allow_null.as_deref_mut() {
                    an[nout] = c.allow_null;
                }
                let mut k: CScanKeyData = FromZeros::new_zeroed();
                k.sk_attno = (i + 1) as i16;
                k.sk_strategy = UN_BT_EQUAL_STRAT;
                k.sk_subtype = at;
                k.sk_collation = c.collid;
                k.sk_argument = arr_d;
                k.sk_flags = UN_SK_SEARCHARRAY;
                out[nout] = k;
                nout += 1;
            }
        }
        if let Some(ex) = exact_out.as_deref_mut() {
            *ex = all_ex && nout == 1;
        }
        *nout_out = nout;
        SiftStatus::Ok
    }
}
pub(super) unsafe fn or_empty_zone(
    sch: &CSiftColSchema,
    out: *mut CSiftColPrune,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    for (i, d) in unsafe { sift_pg_base::guard::opt_slice(sch.cols, sch.ncols as usize) }
        .iter()
        .enumerate()
    {
        let is_wide = d.r#type == UN_COLT_NUMERIC && d.scale > 18;
        if d.parent < 0 && d.lane == 0 && d.store == UN_COLS_INT && !is_wide {
            let p = match unsafe { pg_alloc_slice::<SiftColPred>(ptr::null_mut(), 1, true, err) } {
                Ok(p) => p,
                Err(st) => return st,
            };
            unsafe {
                (*p).col = i as i32;
                (*p).op = SIFT_COL_CMP_IN;
                *out = FromZeros::new_zeroed();
                (*out).preds = p.cast();
                (*out).npreds = 1;
            }
            *ok_out = true;
            return SiftStatus::Ok;
        }
    }
    *ok_out = false;
    SiftStatus::Ok
}
