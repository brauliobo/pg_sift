pub(super) use crate::abi::consts::INDEX_MAX_KEYS;
pub(super) use crate::f2::consts::SIFT_POINT_MAX_VALUES;
use crate::f2::scope::unnest::run::abi::*;
use crate::shared::{CColDef, SiftColPred};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COL_CMP_IN;
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::root::col::abi::SiftColValue;
use sift_scope_plan::or_keys::{Arm, Disjunction, Restriction};

crate::scope::leaf::pg_safe_fns! {
pub(super) fn where_key(
    host: &sift_abi::HostRel,
    store: Option<&sift_pg_table::types::CSiftF2Store>,
    es: Option<&sift_abi::PgExecutorState>,
    q: Option<&PgNode>,
    bq: bool,
) -> Result<Option<ScanKeyData>, SiftError> {
    let store_p = store.map_or(ptr::null(), ptr::from_ref);
    {
        let mut k: ScanKeyData = FromZeros::new_zeroed();
        let mut qi = CUNodeInfo::default();
        u_pg_node_unpack(q, false, &mut qi);
        if qi.kind == UN_NODE_NULLTEST {
            if qi.b1 {
                return Ok(None);
            }
            let att = u_pg_att_map(host, store, qi.p1.as_ref(), bq);
            if att == 0 {
                return Ok(None);
            }
            k.sk_attno = att;
            k.sk_flags = UN_SK_ISNULL | if qi.i1 == UN_NT_IS_NULL { UN_SK_SEARCHNULL } else { UN_SK_SEARCHNOTNULL };
            return Ok(Some(k));
        }
        let saop = qi.kind == UN_NODE_SAOP;
        if !saop && qi.kind != UN_NODE_OPEXPR {
            return Ok(None);
        }
        if (saop && !qi.b1) || qi.i1 != 2 {
            return Ok(None);
        }
        let mut opno = qi.oid;
        let coll = if saop { qi.oid2 } else { qi.i2 as u32 };
        let a0 = sift_r3_pg_list_nth(qi.p1.cast::<PgList>().as_ref(), 0).as_ptr();
        let a1 = sift_r3_pg_list_nth(qi.p1.cast::<PgList>().as_ref(), 1).as_ptr();
        let mut rhs = a1;
        let mut att = u_pg_att_map(host, store, a0.as_ref(), bq);
        if !saop && att == 0 {
            att = u_pg_att_map(host, store, a1.as_ref(), bq);
            if att != 0 {
                let comm = u_pg_commutator(opno)?;
                u_pg_op_strategy(host.as_ptr(), store_p, att, opno)?;
                if comm == 0 {
                    return Ok(None);
                }
                opno = comm;
                rhs = a0;
            }
        }
        if att == 0 {
            return Ok(None);
        }
        let Some((rt, rv, rn)) = u_pg_eval_rhs(es, rhs.as_ref())? else {
            return Ok(None);
        };
        let strat = u_pg_op_strategy(host.as_ptr(), store_p, att, opno)?;
        if strat == 0 {
            return Ok(None);
        }
        k.sk_attno = att;
        k.sk_strategy = strat as u16;
        k.sk_subtype = rt;
        k.sk_collation = coll;
        k.sk_argument = rv;
        k.sk_flags = (if saop { UN_SK_SEARCHARRAY } else { 0 }) | (if rn { UN_SK_ISNULL } else { 0 });
        if bq && (k.sk_flags & UN_SK_SEARCHARRAY) != 0 && (k.sk_flags & UN_SK_ISNULL) == 0 {
            let nitems = u_pg_array_len(rv)?;
            let (mut wm_kb, mut hm, mut ef) = (0, 0, false);
            u_pg_globals(&mut wm_kb, &mut hm, &mut ef);
            let pv_lim = crate::c::sift_host_limit_get(c"point_values".as_ptr(), SIFT_POINT_MAX_VALUES) as usize;
            let mem_lim = ((wm_kb as usize) * 1024 / 4) / size_of::<SiftColValue>();
            if nitems > pv_lim.min(mem_lim) {
                return Ok(None);
            }
        }
        Ok(Some(k))
    }
}
}
fn flatten_bool(n: Option<&PgNode>, want_op: c_int, out: &mut Vec<*const c_void>, lim: usize) -> bool {
    let n_p: *const c_void = n.map_or(ptr::null(), |p| p.as_ptr().cast());
    unsafe {
        let mut ni = CUNodeInfo::default();
        u_pg_node_unpack(n, true, &mut ni);
        if ni.kind == UN_NODE_BOOLEXPR && ni.i1 == want_op {
            for a in list_iter_ptr::<c_void>(ni.p1.cast()) {
                if !flatten_bool(a.cast::<PgNode>().as_ref(), want_op, out, lim) {
                    return false;
                }
            }
            return true;
        }
        out.push(n_p);
        out.len() <= lim
    }
}
#[derive(Default)]
pub(super) struct OrKeys {
    pub count: usize,
    pub empty: bool,
    pub exact: bool,
}

crate::scope::leaf::pg_safe_fns! {
pub(super) fn where_or_keys(
    host: &sift_abi::HostRel,
    store: Option<&sift_pg_table::types::CSiftF2Store>,
    es: Option<&sift_abi::PgExecutorState>,
    or_expr: Option<&PgNode>,
    bq: bool,
    out: &mut [ScanKeyData; INDEX_MAX_KEYS],
    mut allow_null: Option<&mut [bool; INDEX_MAX_KEYS]>,
) -> Result<OrKeys, SiftError> {
    let or_void = or_expr.map(|p| { &*p.as_ptr().cast::<c_void>() });
    {
        let (_, natts) = u_pg_rel_desc(host, store.is_some())?;
        let lim = crate::c::sift_host_limit_get(c"point_values".as_ptr(), SIFT_POINT_MAX_VALUES).max(1) as usize;
        let mut oi = CUNodeInfo::default();
        u_pg_node_unpack(or_expr, false, &mut oi);
        if natts <= 0 || (natts as usize) > INDEX_MAX_KEYS || oi.p1.is_null() || t_pg_node_pred(or_void, None, 7) {
            return Ok(OrKeys::default());
        }
        let mut arms: Vec<*const c_void> = Vec::new();
        if !flatten_bool(or_expr, UN_BOOL_OR, &mut arms, lim) {
            return Ok(OrKeys::default());
        }
        let mut plan = Disjunction::default();
        for arm in arms {
            let mut terms = Vec::new();
            let complete = flatten_bool(arm.cast::<PgNode>().as_ref(), UN_BOOL_AND, &mut terms, lim);
            let mut branch = Arm::new(natts as usize, lim, terms.len());
            if !complete {
                branch.unsupported();
            } else {
                for t in terms {
                    if t.is_null() {
                        branch.unsupported();
                        continue;
                    }
                    let mut ti = CUNodeInfo::default();
                    u_pg_node_unpack(t.cast::<PgNode>().as_ref(), true, &mut ti);
                    if ti.kind == UN_NODE_CONST {
                        branch.constant(ti.oid == UN_OID_BOOL && (ti.b1 || ti.val == 0));
                        continue;
                    }
                    let Some(k) = where_key(host, store, es, t.cast::<PgNode>().as_ref(), bq)? else {
                        branch.unsupported();
                        continue;
                    };
                    let restriction = if k.sk_flags & UN_SK_SEARCHNULL != 0 {
                        Restriction::Null
                    } else if k.sk_flags & UN_SK_SEARCHNOTNULL != 0 {
                        Restriction::NotNull
                    } else if k.sk_flags & UN_SK_ISNULL != 0 {
                        Restriction::NullComparison
                    } else if k.sk_strategy != UN_BT_EQUAL_STRAT {
                        Restriction::NotNull
                    } else {
                        let (elemtype, vals) = if k.sk_flags & UN_SK_SEARCHARRAY != 0 {
                            u_pg_array_values(k.sk_argument)?
                        } else {
                            (k.sk_subtype, vec![k.sk_argument])
                        };
                        Restriction::Equal { elemtype, collid: k.sk_collation, vals }
                    };
                    branch.restrict((k.sk_attno - 1) as usize, restriction);
                }
            }
            if !plan.include(branch) {
                return Ok(OrKeys::default());
            }
        }
        let Some(candidates) = plan.candidates else {
            return Ok(OrKeys { empty: plan.empty, ..OrKeys::default() });
        };
        let mut nout = 0usize;
        for (i, candidate) in candidates.into_iter().enumerate() {
            let Some(mut c) = candidate else { continue };
            let mut k: ScanKeyData = FromZeros::new_zeroed();
            k.sk_attno = (i + 1) as i16;
            let nullable = c.allow_null && !c.vals.is_empty();
            if nullable && allow_null.is_none() {
                continue;
            }
            if c.vals.is_empty() {
                k.sk_flags = UN_SK_ISNULL | UN_SK_SEARCHNULL;
            } else {
                k.sk_strategy = UN_BT_EQUAL_STRAT;
                k.sk_collation = c.collid;
                if c.vals.len() == 1 {
                    k.sk_subtype = c.elemtype;
                    k.sk_argument = c.vals[0];
                } else {
                    let Some((at, datum)) = u_pg_make_array(c.elemtype, &mut c.vals)? else {
                        continue;
                    };
                    k.sk_subtype = at;
                    k.sk_argument = datum;
                    k.sk_flags = UN_SK_SEARCHARRAY;
                }
            }
            if let Some(flags) = allow_null.as_deref_mut() {
                flags[nout] = nullable;
            }
            out[nout] = k;
            nout += 1;
        }
        Ok(OrKeys { count: nout, exact: plan.exact && nout == 1, empty: false })
    }
}
pub(super) fn or_empty_zone(cols: &[CColDef]) -> Result<Option<CSiftColPrune>, SiftError> {
    for (i, d) in cols.iter().enumerate() {
        let is_wide = d.r#type == UN_COLT_NUMERIC && d.scale > 18;
        if d.parent < 0 && d.lane == 0 && d.store == UN_COLS_INT && !is_wide {
            let p = { &mut *pg_alloc_slice::<SiftColPred>(ptr::null_mut(), 1, true)? };
            p.col = i as c_int;
            p.op = SIFT_COL_CMP_IN;
            return Ok(Some(CSiftColPrune { preds: ptr::from_mut(p).cast(), npreds: 1, ..FromZeros::new_zeroed() }));
        }
    }
    Ok(None)
}
}
