//! Rust-owned `unnest/where` (`in_dim_keys`, `nn_elem`, `or_zone_test`, `parse_quals`,
//! `where_preds`, `elem_preds`), eliminating `pg_where.c` completely.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::{ptr, slice};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::merge_lookup::sorted_has_i64;

use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::rows::pre_vet_add;
use crate::host::sift_col_preds_keep;
use crate::host::sift_r3_rs_f2_store_bind_quals;
use crate::host::sift_r3_rs_f2_store_compile_quals;
use crate::host::sift_rs_col_key_preds;
use crate::host::sift_star_push;
use crate::shared::CSiftColSchema;
use crate::shared::CSiftF2PullSpec;
use crate::shared::CSiftStarDim;
use crate::shared::CSiftStoreQuals;
use crate::shared::SSC_INT;
use crate::shared::SiftColPred;
use sift_pg_base::abi::consts_shared::SSC_STR;
use sift_pg_core::sys::root::col::abi::SiftColValue;

use sift_abi::col::{SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE};

use crate::abi::consts::SSP_EXACT;

/// Rust-internal `sift_f2_unnest_in_dim_keys` (called directly by `preagg_dist::verify`).
///
/// # Safety
/// `in_pred` and `dim` must be valid pointers.
pub unsafe fn sift_f2_unnest_in_dim_keys(in_pred: *const c_void, dim: *const c_void) -> bool {
    if in_pred.is_null() || dim.is_null() {
        return false;
    }
    let ip = unsafe { &*in_pred.cast::<SiftColPred>() };
    if ip.nvals <= 0 || ip.vals.is_null() {
        return false;
    }
    // SAFETY: direct Rust `sift_star_push`.
    let push = unsafe { sift_star_push(dim.cast(), 0) };
    if push.kind != SSP_EXACT || push.nkeys == 0 || push.keys.is_null() {
        return false;
    }
    let psl = unsafe { slice::from_raw_parts(push.keys, push.nkeys as usize) };
    for i in 0..(ip.nvals as usize) {
        let v = unsafe { (*ip.vals.add(i)).v.i };
        if !sorted_has_i64(psl, v) {
            return false;
        }
    }
    true
}

/// Direct live export of `sift_f2_unnest_nn_elem` (called by `two_preagg_spine.c`, `two_scope/pg_bridge.c`).
///
/// # Safety
/// `q` may be null or a valid PG `Node *`.
pub unsafe fn sift_f2_unnest_nn_elem(q: *const c_void, ecol: i32) -> bool {
    let mut nt = CUNodeInfo::default();
    // SAFETY: strips `RelabelType` and unpacks `NullTest`.
    unsafe { u_pg_node_unpack(q, true, &mut nt) };
    if nt.kind != UN_NODE_NULLTEST || nt.b1 || nt.i1 != UN_NT_IS_NOT_NULL {
        return false;
    }
    let mut vi = CUNodeInfo::default();
    unsafe { u_pg_node_unpack(nt.p1, true, &mut vi) };
    vi.kind == UN_NODE_VAR && vi.i1 == UN_INDEX_VAR && vi.i2 == UN_VATT_ELEM + ecol
}

mod or_keys;
use or_keys::*;

#[allow(clippy::too_many_arguments)]
unsafe fn parse_quals_ctx(
    host: *mut c_void,
    mut u_opt: Option<&mut CUnRun>,
    es: *mut c_void,
    r: &CUnLeaves,
    where_list: *const c_void,
    vqual: *const c_void,
    vqp: c_int,
    star: *mut CScanKeyData,
    nstar: c_int,
    po: *mut *const SiftColPred,
    npo: &mut c_int,
    vqe: Option<&mut *mut c_void>,
    state_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (_store_io, td, _hdrless, natts_raw) =
            match pg_rel_meta_query(host, ptr::null(), false, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
        let natts = natts_raw.max(1) as usize;
        let wlen = if where_list.is_null() {
            0
        } else {
            sift_r3_pg_list_len(where_list.cast()).max(0) as usize
        };
        let vq_len_all = if vqual.is_null() {
            0
        } else {
            sift_r3_pg_list_len(vqual.cast()).max(0) as usize
        };
        let vql = vq_len_all.min(vqp.max(0) as usize);
        let ns = nstar.max(0) as usize;
        let cap = (ns + (wlen + vql) * natts).max(1);
        let mut keys: Vec<CScanKeyData> = vec![core::mem::zeroed(); cap];
        let mut jpreds: Vec<SiftColPred> = Vec::new();
        let mut vqc: *mut c_void = ptr::null_mut();
        let mut all_ex = true;
        let mut n = 0usize;
        let mut pvg = 0i32;
        if ns > 0 && !star.is_null() {
            let s_sl = slice::from_raw_parts(star, ns);
            keys[..ns].copy_from_slice(s_sl);
            n = ns;
        }
        let sch = &*r.schema;
        let cur_cx = u_pg_mcxt_ctx(ptr::null_mut(), 1);
        for wi in 0..wlen {
            let q = sift_r3_pg_list_nth(where_list.cast(), wi as c_int);
            let mut wk_ok = false;
            crate::try_status!(where_key(
                host,
                ptr::null(),
                es,
                q,
                false,
                &mut keys[n],
                &mut wk_ok,
                err,
            ));
            if wk_ok {
                n += 1;
                continue;
            }
            let mut qi = CUNodeInfo::default();
            u_pg_node_unpack(q, false, &mut qi);
            if qi.kind == UN_NODE_OPEXPR && qi.i1 == 2 {
                let a0 = sift_r3_pg_list_nth(qi.p1.cast(), 0);
                let mut vi = CUNodeInfo::default();
                u_pg_node_unpack(a0, false, &mut vi);
                let lf = vi.i2 - UN_VATT_JTEXT;
                if vi.kind == UN_NODE_VAR && lf >= 0 && lf < sch.ncols && vi.oid == UN_OID_TEXT {
                    let mut rt = 0u32;
                    let mut rv = 0usize;
                    let mut rn = false;
                    let mut rok = false;
                    crate::try_status!(eval_rhs_node(
                        es, qi.p2, &mut rt, &mut rv, &mut rn, &mut rok, err
                    ));
                    let d = &*sch.cols.add(lf as usize);
                    let is_wide = d.r#type == UN_COLT_NUMERIC && d.scale > 18;
                    let mut strat = 0i32;
                    if rok
                        && !rn
                        && rt == UN_OID_TEXT
                        && d.parent < 0
                        && d.lane == 0
                        && !is_wide
                        && d.kind == UN_COLK_SCALAR
                        && d.store == UN_COLS_STR
                        && d.r#type == UN_COLT_TEXT
                        && sift_text_bytes_equal(qi.i2 as u32)
                    {
                        crate::try_status!(u_pg_op_strategy(
                            host,
                            ptr::null(),
                            0,
                            qi.oid,
                            true,
                            ptr::null_mut(),
                            &mut strat,
                            err,
                        ));
                    }
                    if strat == c_int::from(UN_BT_EQUAL_STRAT) {
                        let vp = match pg_alloc_slice::<SiftColValue>(ptr::null_mut(), 1, true, err)
                        {
                            Ok(p) => p,
                            Err(st) => return st,
                        };
                        crate::try_status!(u_pg_key_value_text(rv, vp, err));
                        let mut jp: SiftColPred = core::mem::zeroed();
                        jp.col = lf;
                        jp.op = SIFT_COL_CMP_EQ;
                        jp.nvals = 1;
                        jp.vals = vp;
                        jp.collid = qi.i2 as u32;
                        jpreds.push(jp);
                        continue;
                    }
                }
                all_ex = false;
            } else if qi.kind == UN_NODE_BOOLEXPR && qi.i1 == UN_BOOL_OR {
                let mut ok_arr: [CScanKeyData; INDEX_MAX_KEYS] = core::mem::zeroed();
                let mut oe = false;
                let mut ox = false;
                let mut nor = 0usize;
                crate::try_status!(where_or_keys(
                    host,
                    ptr::null(),
                    es,
                    q,
                    false,
                    &mut ok_arr,
                    None,
                    &mut oe,
                    Some(&mut ox),
                    &mut nor,
                    err,
                ));
                if oe {
                    {
                        *npo = 0;
                        *po = ptr::null();
                    }
                    *state_out = UN_QUALS_EMPTY;
                    return SiftStatus::Ok;
                }
                if !ox {
                    all_ex = false;
                }
                keys[n..n + nor].copy_from_slice(&ok_arr[..nor]);
                n += nor;
            } else {
                all_ex = false;
            }
        }
        for vqi in 0..vql {
            let q = sift_r3_pg_list_nth(vqual.cast(), vqi as c_int);
            let mut wk_ok = false;
            crate::try_status!(where_key(
                host,
                ptr::null(),
                es,
                q,
                true,
                &mut keys[n],
                &mut wk_ok,
                err,
            ));
            if wk_ok {
                let kn = &keys[n];
                if let Some(u) = u_opt.as_deref_mut() {
                    if (kn.sk_flags & UN_SK_SEARCHNULL) != 0
                        || ((kn.sk_flags & (UN_SK_ISNULL | UN_SK_SEARCHNOTNULL)) == 0
                            && kn.sk_strategy == UN_BT_EQUAL_STRAT)
                    {
                        crate::try_status!(pre_vet_add(u, r, kn, false, &mut pvg, err));
                    }
                }
                let mut qi = CUNodeInfo::default();
                u_pg_node_unpack(q, false, &mut qi);
                if qi.kind == UN_NODE_SAOP && kn.sk_strategy == UN_BT_EQUAL_STRAT {
                    vqc = sift_r3_pg_list_append_in(cur_cx, vqc.cast(), q, err).cast();
                    if (*err).status != 0 {
                        return status_from_err(err);
                    }
                } else {
                    all_ex = false;
                }
                n += 1;
            } else {
                let mut qi = CUNodeInfo::default();
                u_pg_node_unpack(q, false, &mut qi);
                if qi.kind == UN_NODE_BOOLEXPR && qi.i1 == UN_BOOL_OR {
                    let mut ok_arr: [CScanKeyData; INDEX_MAX_KEYS] = core::mem::zeroed();
                    let mut on_arr = [false; INDEX_MAX_KEYS];
                    let mut oe = false;
                    let mut ox = false;
                    let mut nor = 0usize;
                    crate::try_status!(where_or_keys(
                        host,
                        ptr::null(),
                        es,
                        q,
                        true,
                        &mut ok_arr,
                        Some(&mut on_arr),
                        &mut oe,
                        Some(&mut ox),
                        &mut nor,
                        err,
                    ));
                    if oe {
                        {
                            *npo = 0;
                            *po = ptr::null();
                        }
                        *state_out = UN_QUALS_EMPTY;
                        return SiftStatus::Ok;
                    }
                    for k in 0..nor {
                        if let Some(u) = u_opt.as_deref_mut() {
                            crate::try_status!(pre_vet_add(
                                u, r, &ok_arr[k], on_arr[k], &mut pvg, err
                            ));
                        }
                        if !on_arr[k] && n < cap {
                            if !ox {
                                all_ex = false;
                            }
                            keys[n] = ok_arr[k];
                            n += 1;
                        }
                    }
                }
            }
        }
        let nj = jpreds.len();
        let preds = u_pg_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            (n + nj).max(1) * size_of::<SiftColPred>(),
            0,
            false,
            err,
        )
        .cast::<SiftColPred>();
        if preds.is_null() {
            return status_from_err(err);
        }
        let mut ck = make_col_keys(sch, r.first, td, false, false);
        if n > 0 {
            let mut kp_ok = false;
            crate::try_status!(sift_rs_col_key_preds(
                keys.as_ptr().cast(),
                n as c_int,
                &mut ck,
                preds,
                &mut kp_ok,
                err,
            ));
            if !kp_ok {
                {
                    *npo = 0;
                    *po = ptr::null();
                }
                *state_out = UN_QUALS_EMPTY;
                return SiftStatus::Ok;
            }
        }
        let kept = if n > 0 {
            (sift_col_preds_keep(preds, n as c_int)) as usize
        } else {
            0
        };
        for (i, jp) in jpreds.iter().enumerate() {
            *preds.add(kept + i) = *jp;
        }

        *npo = (kept + nj) as c_int;
        *po = preds;

        if !ck.recheck && kept == n {
            if let Some(vp) = vqe {
                *vp = vqc;
            }
            if all_ex {
                *state_out = UN_QUALS_EXACT;
                return SiftStatus::Ok;
            }
        }
        *state_out = UN_QUALS_PARTIAL;
        SiftStatus::Ok
    }
}

/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn where_preds_inner(
    u: &mut CUnRun,
    r: &CUnLeaves,
    star: *mut c_void,
    nstar: i32,
    ps: &mut CSiftF2PullSpec,
    state_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if u.table {
            let mut store = ptr::null();
            crate::try_status!(u_pg_rel_meta(
                u.host,
                &mut store,
                true,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            ));
            let cur_cx = u_pg_mcxt_ctx(ptr::null_mut(), 1);
            let mut q: CSiftStoreQuals = core::mem::zeroed();
            let (x_where, jsonqual) = ((*u.x).r#where, (*u.spec).jsonqual);
            crate::try_status!(sift_r3_rs_f2_store_compile_quals(
                u.host.cast(),
                store,
                x_where,
                jsonqual,
                cur_cx,
                &mut q,
                err,
            ));
            if q.nrt > 0 && !u.econtext.is_null() {
                crate::try_status!(sift_r3_rs_f2_store_bind_quals(
                    u.host.cast(),
                    store,
                    &mut q,
                    u.econtext,
                    err
                ));
            }
            ps.pred = q.preds.cast();
            ps.npred = q.npreds;
            *state_out = if !q.possible {
                UN_QUALS_EMPTY
            } else if q.recheck {
                UN_QUALS_PARTIAL
            } else {
                UN_QUALS_EXACT
            };
            return SiftStatus::Ok;
        }
        let es = u_pg_where_estate(u);
        let host = u.host;
        let (x_where, vqual, vqp) = ((*u.x).r#where, (*u.spec).vqual, (*u.spec).vqual_prune_n);
        let mut pred_p = ptr::null();
        let mut npred = 0i32;
        let mut vqe = ptr::null_mut();
        crate::try_status!(parse_quals_ctx(
            host,
            Some(u),
            es,
            r,
            x_where,
            vqual,
            vqp,
            star.cast(),
            nstar,
            &mut pred_p,
            &mut npred,
            Some(&mut vqe),
            state_out,
            err,
        ));
        ps.pred = pred_p.cast();
        ps.npred = npred;
        u.vqual_exact = vqe;
        SiftStatus::Ok
    }
}

/// # Safety
/// All pointers must be valid (`star` may be null).
pub(crate) unsafe fn elem_preds_inner(
    u: &mut CUnRun,
    r: &CUnLeaves,
    star: *mut c_void,
    ps: &mut CSiftF2PullSpec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        const MAX_P: usize = UN_STAR_MAX_DIMS * UN_STAR_MAX_KEYS;
        let mut elem = [0i32; MAX_P];
        let mut dim: [*const CSiftStarDim; MAX_P] = [ptr::null(); MAX_P];
        let mut key = [0i32; MAX_P];
        let mut push: [CSiftStarPush; MAX_P] = core::mem::zeroed();
        let mut eqs = ptr::null();
        let mut npush = 0i32;
        crate::try_status!(u_pg_elem_pushes(
            u.x,
            star,
            &mut eqs,
            elem.as_mut_ptr(),
            dim.as_mut_ptr(),
            key.as_mut_ptr(),
            push.as_mut_ptr(),
            &mut npush,
            err,
        ));
        let neqs = if eqs.is_null() {
            0
        } else {
            sift_r3_pg_list_len(eqs.cast()).max(0) as usize
        };
        let n = npush.max(0) as usize;
        let preds = u_pg_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            (neqs + 2 * n).max(1) * size_of::<SiftColPred>(),
            0,
            false,
            err,
        )
        .cast::<SiftColPred>();
        let eqv = if neqs > 0 {
            u_pg_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                neqs * size_of::<SiftColValue>(),
                0,
                true,
                err,
            )
            .cast::<SiftColValue>()
        } else {
            ptr::null_mut()
        };
        if preds.is_null() || (neqs > 0 && eqv.is_null()) {
            return status_from_err(err);
        }
        let mut m = 0usize;
        for i in 0..neqs {
            let o = sift_r3_pg_list_nth(eqs.cast(), i as c_int);
            let mut add = 0i32;
            crate::try_status!(u_pg_elem_leaf_pred(
                u.st[0].el,
                o,
                preds.add(m),
                eqv.add(m),
                &mut add,
                err
            ));
            m += add.max(0) as usize;
        }
        let (x, sch) = (&*u.x, &*r.schema);
        let pv_lim =
            crate::c_host::sift_host_limit_get(c"point_values".as_ptr(), SIFT_POINT_MAX_VALUES)
                as u32;
        let mut leaves: Vec<c_int> = Vec::new();
        for i in 0..n {
            let ei = elem[i] as usize;
            let lf = x.elem.col_leaf[ei];
            let dp = &*dim[i];
            let ki = key[i] as usize;
            let cls = dp.shape.kcls[ki];
            let is_in = push[i].kind == SSP_EXACT && (cls != SSC_INT || push[i].nkeys <= pv_lim);
            if lf < 0 || x.elem.col_kind[ei] || push[i].empty {
                continue;
            }
            let def = &*sch.cols.add(lf as usize);
            let type_ok = if cls == SSC_INT {
                def.r#type == UN_COLT_INT2
                    || def.r#type == UN_COLT_INT4
                    || def.r#type == UN_COLT_INT8
            } else {
                cls == SSC_STR && def.r#type == UN_COLT_TEXT
            };
            if !type_ok {
                continue;
            }
            let vcnt = push[i].nkeys.max(2) as usize;
            let vals = u_pg_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                vcnt * size_of::<SiftColValue>(),
                0,
                true,
                err,
            )
            .cast::<SiftColValue>();
            if vals.is_null() {
                return status_from_err(err);
            }
            if is_in {
                for v in 0..(push[i].nkeys as usize) {
                    let dst = &mut *vals.add(v);
                    if cls == SSC_INT {
                        dst.v.i = if !push[i].keys.is_null() {
                            *push[i].keys.add(v)
                        } else {
                            let r_idx = *push[i].rows.add(v) as usize;
                            *dp.col[ki].add(r_idx) as i64
                        };
                    } else {
                        let r_idx = *push[i].rows.add(v) as usize;
                        let off = *dp.col[ki].add(r_idx) as usize;
                        dst.v.s = dp.arena.add(off);
                        dst.len = *dp.len[ki].add(r_idx);
                    }
                }
                let mut pr: SiftColPred = core::mem::zeroed();
                pr.col = lf;
                pr.op = SIFT_COL_CMP_IN;
                pr.nvals = push[i].nkeys as c_int;
                pr.vals = vals;
                *preds.add(m) = pr;
                m += 1;
            } else {
                (*vals).v.i = push[i].lo;
                (*vals.add(1)).v.i = push[i].hi;
                let mut p1: SiftColPred = core::mem::zeroed();
                p1.col = lf;
                p1.op = SIFT_COL_CMP_GE;
                p1.nvals = 1;
                p1.vals = vals;
                let mut p2: SiftColPred = core::mem::zeroed();
                p2.col = lf;
                p2.op = SIFT_COL_CMP_LE;
                p2.nvals = 1;
                p2.vals = vals.add(1);
                *preds.add(m) = p1;
                *preds.add(m + 1) = p2;

                m += 2;
            }
            if !leaves.contains(&lf) {
                leaves.push(lf);
            }
        }
        ps.nelem_pred = m as c_int;
        ps.elem_pred = preds.cast();
        if !leaves.is_empty() && !star.is_null() {
            sift_agg_star_add_key_filters(star, leaves.len() as u32);
        }
        SiftStatus::Ok
    }
}

/* ---- Only the 2 external C entrypoints used by `zones.c` and `two_scope/pg_bridge.c` ---- */

/// # Safety
/// All pointers must be valid (`store` and `estate` may be null).
pub unsafe fn sift_rs_agg_or_zone_test(
    host: *mut c_void,
    store: *const sift_pg_table::types::CSiftF2Store,
    schema: *const c_void,
    first: *const i32,
    estate: *mut sift_abi::PgExecutorState,
    or_expr: *const c_void,
    out: *mut c_void,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let sch = &*schema.cast::<CSiftColSchema>();
        let out_p = out.cast::<CSiftColPrune>();
        let mut keys: [CScanKeyData; INDEX_MAX_KEYS] = core::mem::zeroed();
        let mut oe = false;
        let mut n = 0usize;
        crate::try_status!(where_or_keys(
            host,
            store,
            estate.cast(),
            or_expr,
            true,
            &mut keys,
            None,
            &mut oe,
            None,
            &mut n,
            err,
        ));
        if oe {
            let mut ok = false;
            crate::try_status!(or_empty_zone(sch, out_p, &mut ok, err));
            *ok_out = ok;
            return SiftStatus::Ok;
        }
        if n == 0 {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        let preds = u_pg_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            n * size_of::<SiftColPred>(),
            0,
            false,
            err,
        )
        .cast::<SiftColPred>();
        if preds.is_null() {
            return status_from_err(err);
        }
        let (_store_io, td, hdrless, _natts) = match pg_rel_meta_query(host, store, false, err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut ck = make_col_keys(
            sch,
            first,
            td,
            !store.is_null(),
            !store.is_null() && hdrless,
        );
        let mut kp_ok = false;
        crate::try_status!(sift_rs_col_key_preds(
            keys.as_ptr().cast(),
            n as c_int,
            &mut ck,
            preds,
            &mut kp_ok,
            err,
        ));
        if !kp_ok {
            let mut ok = false;
            crate::try_status!(or_empty_zone(sch, out_p, &mut ok, err));
            *ok_out = ok;
            return SiftStatus::Ok;
        }
        let kept = sift_col_preds_keep(preds, n as c_int);
        if kept == 0 {
            *ok_out = false;
            return SiftStatus::Ok;
        }

        *out_p = core::mem::zeroed();
        (*out_p).preds = preds.cast();
        (*out_p).npreds = kept;
        *ok_out = true;

        SiftStatus::Ok
    }
}

/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_unnest_parse_quals(
    host: *mut c_void,
    r: *const CUnLeaves,
    where_list: *const sift_abi::PgList,
    star: *mut c_void,
    nstar: i32,
    preds_out: *mut *const c_void,
    npred_out: *mut i32,
    state_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut st_val = UN_QUALS_PARTIAL;
    let st = unsafe {
        parse_quals_ctx(
            host,
            None,
            ptr::null_mut(),
            &*r,
            where_list.cast(),
            ptr::null(),
            0,
            star.cast(),
            nstar,
            preds_out.cast(),
            &mut *(npred_out),
            None,
            &mut st_val,
            err,
        )
    };
    *state_out = st_val;
    st
}
