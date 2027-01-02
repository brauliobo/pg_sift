use crate::abi::consts::SSP_EXACT;
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::rows::pre_vet_add;
use crate::host::{
    sift_col_preds_keep, sift_r3_rs_f2_store_bind_quals, sift_r3_rs_f2_store_compile_quals, sift_rs_col_key_preds,
    sift_star_push,
};
use crate::shared::{CSiftColSchema, CSiftF2PullSpec, CSiftStarDim, CSiftStoreQuals, SSC_INT, SiftColPred};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_abi::col::{SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::merge_lookup::sorted_has_i64;
use sift_host::SiftError;
use sift_pg_agg_exec::vexpr::host::equal_by_bytes;
use sift_pg_base::abi::consts_shared::SSC_STR;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::col::abi::SiftColValue;

pub unsafe fn sift_f2_unnest_in_dim_keys(in_pred: Option<&SiftColPred>, dim: *const c_void) -> bool {
    let Some(ip) = in_pred else {
        return false;
    };
    if dim.is_null() {
        return false;
    }

    if ip.nvals <= 0 || ip.vals.is_null() {
        return false;
    }
    unsafe {
        let push = sift_star_push(dim.cast(), 0);
        if push.kind != SSP_EXACT || push.nkeys == 0 || push.keys.is_null() {
            return false;
        }
        let psl = crate::guard::opt_slice(push.keys, push.nkeys as usize);
        crate::guard::opt_slice(ip.vals, ip.nvals as usize).iter().all(|v| sorted_has_i64(psl, v.v.i))
    }
}

pub unsafe fn sift_f2_unnest_nn_elem(q: *const PgNode, ecol: i32) -> bool {
    unsafe {
        let mut nt = CUNodeInfo::default();
        u_pg_node_unpack(q.as_ref(), true, &mut nt);
        if nt.kind != UN_NODE_NULLTEST || nt.b1 || nt.i1 != UN_NT_IS_NOT_NULL {
            return false;
        }
        let mut vi = CUNodeInfo::default();
        u_pg_node_unpack(nt.p1.cast::<PgNode>().as_ref(), true, &mut vi);
        vi.kind == UN_NODE_VAR && vi.i1 == UN_INDEX_VAR && vi.i2 == UN_VATT_ELEM + ecol
    }
}

mod or_keys;
use or_keys::*;

pub(crate) struct ParsedQuals {
    pub preds: *const SiftColPred,
    pub count: i32,
    pub state: u32,
    vqual_exact: *mut c_void,
}

impl ParsedQuals {
    const EMPTY: Self = Self { preds: ptr::null(), count: 0, state: UN_QUALS_EMPTY, vqual_exact: ptr::null_mut() };
}

crate::scope::leaf::pg_safe_fns! {
pub(crate) fn parse_quals_ctx(
    host: &sift_abi::HostRel,
    mut u_opt: Option<&mut CUnRun>,
    r: &CUnLeaves,
    where_list: Option<&PgList>,
    star: &[ScanKeyData],
) -> Result<ParsedQuals, SiftError> {
    let where_list = where_list.map_or(ptr::null(), |p| p.as_ptr().cast_const());
    {
        let (es, vqual, vqp) = match u_opt.as_deref() {
            Some(u) => (u_pg_where_estate(u).as_ref(), (*u.spec).vqual, (*u.spec).vqual_prune_n),
            None => (None, ptr::null_mut(), 0),
        };
        let (_store_io, td, _hdrless, natts_raw) = pg_rel_meta_query(host, None, false)?;
        let natts = natts_raw.max(1) as usize;
        let wlen = if where_list.is_null() {
            0
        } else {
            sift_r3_pg_list_len(where_list.cast::<PgList>().as_ref()).max(0) as usize
        };
        let vq_len_all =
            if vqual.is_null() { 0 } else { sift_r3_pg_list_len(vqual.cast::<PgList>().as_ref()).max(0) as usize };
        let vql = vq_len_all.min(vqp.max(0) as usize);
        let ns = star.len();
        let cap = (ns + (wlen + vql) * natts).max(1);
        let mut keys: Vec<ScanKeyData> = vec![FromZeros::new_zeroed(); cap];
        let mut jpreds: Vec<SiftColPred> = Vec::new();
        let mut vqc: *mut c_void = ptr::null_mut();
        let mut all_ex = true;
        let mut n = ns;
        let mut pvg = 0i32;
        keys[..ns].copy_from_slice(star);
        let sch = &*r.schema;
        let cur_cx = u_pg_mcxt_ctx(None, 1);
        for q in list_iter_ptr::<c_void>(where_list.cast()) {
            if let Some(key) = where_key(host, None, es, q.cast::<PgNode>().as_ref(), false)? {
                keys[n] = key;
                n += 1;
                continue;
            }
            let mut qi = CUNodeInfo::default();
            u_pg_node_unpack(q.cast::<PgNode>().as_ref(), false, &mut qi);
            if qi.kind == UN_NODE_OPEXPR && qi.i1 == 2 {
                let a0 = sift_r3_pg_list_nth(qi.p1.cast::<PgList>().as_ref(), 0).as_ptr();
                let mut vi = CUNodeInfo::default();
                u_pg_node_unpack(a0.cast::<PgNode>().as_ref(), false, &mut vi);
                let lf = vi.i2 - UN_VATT_JTEXT;
                if vi.kind == UN_NODE_VAR && lf >= 0 && lf < sch.ncols_raw() && vi.oid == UN_OID_TEXT {
                    let rhs = u_pg_eval_rhs(es, qi.p2.as_ref())?;
                    let d = &sch.cols()[lf as usize];
                    let is_wide = d.r#type == UN_COLT_NUMERIC && d.scale > 18;
                    if let Some((UN_OID_TEXT, rv, false)) = rhs
                        && d.parent < 0
                        && d.lane == 0
                        && !is_wide
                        && d.kind == UN_COLK_SCALAR
                        && d.store == UN_COLS_STR
                        && d.r#type == UN_COLT_TEXT
                        && equal_by_bytes(qi.i2 as u32)?
                        && u_pg_text_strategy(qi.oid)? == c_int::from(UN_BT_EQUAL_STRAT)
                    {
                        let vp = pg_alloc_slice::<SiftColValue>(ptr::null_mut(), 1, true)?;
                        u_pg_key_value_text(rv, &mut *vp)?;
                        let mut jp: SiftColPred = FromZeros::new_zeroed();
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
                let mut ok_arr: [ScanKeyData; INDEX_MAX_KEYS] = FromZeros::new_zeroed();
                let OrKeys { count: nor, empty, exact } =
                    where_or_keys(host, None, es, q.cast::<PgNode>().as_ref(), false, &mut ok_arr, None)?;
                if empty {
                    return Ok(ParsedQuals::EMPTY);
                }
                if !exact {
                    all_ex = false;
                }
                keys[n..n + nor].copy_from_slice(&ok_arr[..nor]);
                n += nor;
            } else {
                all_ex = false;
            }
        }
        for q in list_iter_ptr::<c_void>(vqual.cast()).take(vql) {
            if let Some(key) = where_key(host, None, es, q.cast::<PgNode>().as_ref(), true)? {
                keys[n] = key;
                let kn = &keys[n];
                if let Some(u) = u_opt.as_deref_mut() {
                    if (kn.sk_flags & UN_SK_SEARCHNULL) != 0
                        || ((kn.sk_flags & (UN_SK_ISNULL | UN_SK_SEARCHNOTNULL)) == 0
                            && kn.sk_strategy == UN_BT_EQUAL_STRAT)
                    {
                        pre_vet_add(u, r, kn, false, &mut pvg)?;
                    }
                }
                let mut qi = CUNodeInfo::default();
                u_pg_node_unpack(q.cast::<PgNode>().as_ref(), false, &mut qi);
                if qi.kind == UN_NODE_SAOP && kn.sk_strategy == UN_BT_EQUAL_STRAT {
                    vqc = crate::scope::leaf::call_host_init(vqc, |out, err| {
                        *out = sift_r3_pg_list_append_in(cur_cx, (*out).cast(), q, err).cast();
                        if (*err).status != 0 { status_from_err(err) } else { SiftStatus::Ok }
                    })?;
                } else {
                    all_ex = false;
                }
                n += 1;
            } else {
                let mut qi = CUNodeInfo::default();
                u_pg_node_unpack(q.cast::<PgNode>().as_ref(), false, &mut qi);
                if qi.kind == UN_NODE_BOOLEXPR && qi.i1 == UN_BOOL_OR {
                    let mut ok_arr: [ScanKeyData; INDEX_MAX_KEYS] = FromZeros::new_zeroed();
                    let mut on_arr = [false; INDEX_MAX_KEYS];
                    let OrKeys { count: nor, empty, exact } = where_or_keys(
                        host,
                        None,
                        es,
                        q.cast::<PgNode>().as_ref(),
                        true,
                        &mut ok_arr,
                        Some(&mut on_arr),
                    )?;
                    if empty {
                        return Ok(ParsedQuals::EMPTY);
                    }
                    for k in 0..nor {
                        if let Some(u) = u_opt.as_deref_mut() {
                            pre_vet_add(u, r, &ok_arr[k], on_arr[k], &mut pvg)?;
                        }
                        if !on_arr[k] && n < cap {
                            if !exact {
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
        let preds = pg_alloc_slice::<SiftColPred>(ptr::null_mut(), (n + nj).max(1), false)?;
        let mut ck = make_col_keys(sch, r.first, td, false, false);
        if n > 0 {
            let mut kp_ok = false;
            sift_pg_base::guard::call_host(|err| {
                sift_rs_col_key_preds(keys.as_ptr().cast(), n as c_int, &mut ck, preds, &mut kp_ok, err)
            })?;
            if !kp_ok {
                return Ok(ParsedQuals::EMPTY);
            }
        }
        let kept = if n > 0 { sift_col_preds_keep(preds, n as c_int) as usize } else { 0 };
        crate::guard::opt_slice_mut(preds, (n + nj).max(1))[kept..kept + nj].copy_from_slice(&jpreds);
        let accepted = !ck.recheck && kept == n;
        Ok(ParsedQuals {
            preds,
            count: (kept + nj) as c_int,
            state: if accepted && all_ex { UN_QUALS_EXACT } else { UN_QUALS_PARTIAL },
            vqual_exact: if accepted { vqc } else { ptr::null_mut() },
        })
    }
}

pub(crate) fn where_preds_inner(
    u: &mut CUnRun,
    r: &CUnLeaves,
    star: &[ScanKeyData],
    ps: &mut CSiftF2PullSpec,
    state_out: &mut u32,
) -> Result<(), SiftError> {
            if u.table {
            let (store, ..) = u_pg_rel_meta(&*u.host, None, true)?;
            let cur_cx = u_pg_mcxt_ctx(None, 1);
            let mut q = CSiftStoreQuals::default();
            let (x_where, jsonqual) = ((*u.x).r#where, (*u.spec).jsonqual);
            sift_r3_rs_f2_store_compile_quals(u.host.cast(), store, x_where.cast(), jsonqual, cur_cx, &mut q)?;
            if q.nrt > 0 && !u.econtext.is_null() {
                sift_r3_rs_f2_store_bind_quals(u.host.cast(), store, &mut q, u.econtext)?;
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
            return Ok(());
        }
        let where_list = (*u.x).r#where.cast::<PgList>().as_ref();
        let host = &*u.host;
        let parsed = parse_quals_ctx(host, Some(u), r, where_list, star)?;
        ps.pred = parsed.preds.cast();
        ps.npred = parsed.count;
        u.vqual_exact = parsed.vqual_exact.cast();
        *state_out = parsed.state;
        Ok(())

}

pub(crate) fn elem_preds_inner(
    u: &mut CUnRun,
    r: &CUnLeaves,
    mut star: Option<&mut c_void>,
    ps: &mut CSiftF2PullSpec,
) -> Result<(), SiftError> {
    {
        const MAX_P: usize = UN_STAR_MAX_DIMS * UN_STAR_MAX_KEYS;
        let mut elem = [0i32; MAX_P];
        let mut dim: [*const CSiftStarDim; MAX_P] = [ptr::null(); MAX_P];
        let mut key = [0i32; MAX_P];
        let mut push: [CSiftStarPush; MAX_P] = FromZeros::new_zeroed();
        let mut eqs = ptr::null();
        let mut npush = 0i32;
        u_pg_elem_pushes(&*u.x, star.as_deref_mut(), &mut eqs, &mut elem, &mut dim, &mut key, &mut push, &mut npush)?;
        let neqs = if eqs.is_null() { 0 } else { sift_r3_pg_list_len(eqs.cast::<PgList>().as_ref()).max(0) as usize };
        let n = npush.max(0) as usize;
        let preds_cap = (neqs + 2 * n).max(1);
        let preds = pg_alloc_slice::<SiftColPred>(ptr::null_mut(), preds_cap, false)?;
        let preds_sl = crate::guard::opt_slice_mut(preds, preds_cap);
        let eqv = if neqs > 0 { pg_alloc_slice::<SiftColValue>(ptr::null_mut(), neqs, true)? } else { ptr::null_mut() };
        let eqv_sl = crate::guard::opt_slice_mut(eqv, neqs);
        let mut m = 0usize;
        for o in list_iter_ptr::<c_void>(eqs.cast()) {
            let mut add = 0i32;
            u_pg_elem_leaf_pred(&*u.st[0].el, &*o, &mut preds_sl[m], &mut eqv_sl[m], &mut add)?;
            m += add.max(0) as usize;
        }
        let (x, sch) = (&*u.x, &*r.schema);
        let sch_cols = sch.cols();
        let pv_lim = crate::c::sift_host_limit_get(c"point_values".as_ptr(), SIFT_POINT_MAX_VALUES) as u32;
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
            let def = &sch_cols[lf as usize];
            let type_ok = if cls == SSC_INT {
                def.r#type == UN_COLT_INT2 || def.r#type == UN_COLT_INT4 || def.r#type == UN_COLT_INT8
            } else {
                cls == SSC_STR && def.r#type == UN_COLT_TEXT
            };
            if !type_ok {
                continue;
            }
            let nkeys = push[i].nkeys as usize;
            let vcnt = nkeys.max(2);
            let vals = pg_alloc_slice::<SiftColValue>(ptr::null_mut(), vcnt, true)?;
            let vals_sl = crate::guard::opt_slice_mut(vals, vcnt);
            if is_in {
                let pkeys = crate::guard::opt_slice(push[i].keys, nkeys);
                let prows = crate::guard::opt_slice(push[i].rows, nkeys);
                let dcol = crate::guard::opt_slice(dp.col[ki], dp.nrows as usize);
                let dlen = crate::guard::opt_slice(dp.len[ki], dp.nrows as usize);
                for (v, dst) in vals_sl[..nkeys].iter_mut().enumerate() {
                    if cls == SSC_INT {
                        dst.v.i = if !pkeys.is_empty() { pkeys[v] } else { dcol[prows[v] as usize] as i64 };
                    } else {
                        let r_idx = prows[v] as usize;
                        dst.v.s = dp.arena.add(dcol[r_idx] as usize);
                        dst.len = dlen[r_idx];
                    }
                }
                let mut pr: SiftColPred = FromZeros::new_zeroed();
                pr.col = lf;
                pr.op = SIFT_COL_CMP_IN;
                pr.nvals = push[i].nkeys as c_int;
                pr.vals = vals;
                preds_sl[m] = pr;
                m += 1;
            } else {
                vals_sl[0].v.i = push[i].lo;
                vals_sl[1].v.i = push[i].hi;
                let mut p1: SiftColPred = FromZeros::new_zeroed();
                p1.col = lf;
                p1.op = SIFT_COL_CMP_GE;
                p1.nvals = 1;
                p1.vals = &raw mut vals_sl[0];
                let mut p2: SiftColPred = FromZeros::new_zeroed();
                p2.col = lf;
                p2.op = SIFT_COL_CMP_LE;
                p2.nvals = 1;
                p2.vals = &raw mut vals_sl[1];
                preds_sl[m] = p1;
                preds_sl[m + 1] = p2;
                m += 2;
            }
            if !leaves.contains(&lf) {
                leaves.push(lf);
            }
        }
        ps.nelem_pred = m as c_int;
        ps.elem_pred = preds.cast();
        if !leaves.is_empty() && let Some(star) = star {
            sift_agg_star_add_key_filters(&mut *ptr::from_mut(star).cast(), leaves.len() as u32);
        }
        Ok(())
    }
}
}

#[derive(Debug)]
pub struct SiftRsAggOrZoneTestArgs<'a0, 'a1> {
    pub host: *mut c_void,
    pub store: *const sift_pg_table::types::CSiftF2Store,
    pub schema: *const CSiftColSchema,
    pub first: *const i32,
    pub estate: Option<&'a0 sift_abi::PgExecutorState>,
    pub or_expr: *const c_void,
    pub out: *mut CSiftColPrune,
    pub ok_out: &'a0 mut bool,
    pub err: &'a1 mut SiftErrBuf,
}

pub fn sift_rs_agg_or_zone_test(
    SiftRsAggOrZoneTestArgs { host, store, schema, first, estate, or_expr, out, ok_out, err }: SiftRsAggOrZoneTestArgs<
        '_,
        '_,
    >,
) -> SiftStatus {
    sift_pg_base::ffi_guard!(err, {
        unsafe {
            let sch = &*schema.cast::<CSiftColSchema>();
            let mut keys: [ScanKeyData; INDEX_MAX_KEYS] = FromZeros::new_zeroed();
            let OrKeys { count: n, empty, .. } = where_or_keys(
                &*host.cast(),
                store.as_ref(),
                estate,
                or_expr.cast::<PgNode>().as_ref(),
                true,
                &mut keys,
                None,
            )?;
            let zone = if empty {
                or_empty_zone(sch.cols())?
            } else if n == 0 {
                None
            } else {
                let preds = pg_alloc_slice::<SiftColPred>(ptr::null_mut(), n, false)?;
                let (_store_io, td, hdrless, _natts) = pg_rel_meta_query(&*host.cast(), store.as_ref(), false)?;
                let mut ck = make_col_keys(sch, first, td, !store.is_null(), !store.is_null() && hdrless);
                let mut kp_ok = false;
                sift_pg_base::guard::call_host(|err| {
                    sift_rs_col_key_preds(keys.as_ptr().cast(), n as c_int, &mut ck, preds, &mut kp_ok, err)
                })?;
                if !kp_ok {
                    or_empty_zone(sch.cols())?
                } else {
                    let kept = sift_col_preds_keep(preds, n as c_int);
                    (kept != 0).then(|| CSiftColPrune { preds: preds.cast(), npreds: kept, ..FromZeros::new_zeroed() })
                }
            };
            *ok_out = zone.is_some();
            if let Some(zone) = zone {
                *out = zone;
            }
        }
        Ok(())
    })
}
