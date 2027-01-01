use super::key_rels::{Rel, clauses};
use super::keys_src::*;
use super::native;
use crate::abi::consts::{
    ACCESS_SHARE_LOCK, INDEX_MAX_KEYS, RELKIND_MATVIEW, RELKIND_RELATION, RTE_RELATION, RTE_RESULT,
};
use crate::guard::opt_slice;
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::ile::pg::{
    TAG_CONST, TAG_VAR, expr_type, list_first, list_len, list_nth, node_tag, nodes_equal, opexpr_binary, u64_ptr,
};
use crate::ile_pg_entry;
use crate::plan::bridge::ast_helpers::plain_var;
use crate::plan::consts::SIFT_AGG_UNIQUE_KEYS;
use core::ffi::{c_int, c_void};
use core::{mem, ptr};
use sift_abi::PgList;
use sift_abi::pg::BTEQUAL_STRATEGY_NUMBER;
use sift_host::SiftError;
use sift_pg_base::pg::ast::{list_iter_oid, list_iter_ptr};
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::exprs;
use sift_pg_base::pg::planner;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg as sys;
/* ---- 2. unique_key ---- */
pub fn att_not_null_impl(relid: u32, att: c_int) -> Result<bool, SiftError> {
    native::notnull_bool(u64::from(relid), att as i64 as u64)
}
pub unsafe fn sift_agg_var_nonnull(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRel,
    v: *const sift_pg_sys::pg::Var,
) -> bool {
    let rel: *const sift_abi::PgNode = rel.cast();
    let v: *const sift_abi::PgNode = v.cast();
    ile_pg_entry!(false, {
        if v.is_null() {
            return Ok(false);
        }
        let vv = pg_fields::var_info(v.cast());
        let vno = (vv & 0xffff) as u32;
        let vatt = ((vv >> 16) & 0xffff) as i16;
        let vlup = ((vv >> 32) & 0xffff) as u32;
        let nul_empty = (vv >> 48) != 0;
        if vlup != 0 || vatt <= 0 || !nul_empty {
            return Ok(false);
        }
        let rte = native::rte_ptr(root as *mut _, u64::from(vno))?;
        let rfl = native_ast::rte_flags(rte.cast())?;
        let relid = pg_fields::relid(rte.cast()) as u32;
        if (rfl & 0xff) as u32 == RTE_RELATION
            && ((rfl >> 16) & 1) == 0
            && matches!(((rfl >> 8) & 0xff) as u32, RELKIND_RELATION | RELKIND_MATVIEW)
            && att_not_null_impl(relid, c_int::from(vatt))?
            && native::relation_bool(11, u64::from(relid), i64::from(vatt) as u64)?
        {
            return Ok(true);
        }
        if !rel.is_null() {
            let br = u64_ptr::<c_void>(native::rel_info_raw(rel as *mut _)?[6]);
            for item in unsafe { list_iter_ptr::<sift_abi::PgNode>((br).cast()) } {
                let cl = native::restriction_raw(item)?[0];
                // SAFETY: the restriction keeps its clause.
                let nnv = planner::strict_vars(unsafe { planner::live(crate::pg::node_ptr(cl))? })?;
                if native::change_bool(nnv, 6, v.cast_mut(), 0)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    })
}
fn ukey_is(
    key: &CSiftAggKey,
    varno: u32,
    attno: i16,
    expr: *const sift_abi::PgNode,
    opf: u32,
    coll: u32,
) -> Result<bool, SiftError> {
    let e = pg_fields::strip(key.expr.cast());
    if e.is_null() {
        return Ok(false);
    }
    let matched = if attno != 0 {
        if node_tag(e) != TAG_VAR {
            false
        } else {
            let vv = pg_fields::var_info(e.cast());
            (vv & 0xffff) as u32 == varno && ((vv >> 16) & 0xffff) as i16 == attno
        }
    } else {
        let pe = pg_fields::strip(expr.cast());
        node_tag(e) != TAG_VAR && nodes_equal(e, pe)?
    };
    if !matched {
        return Ok(false);
    }
    Ok(key.opno != 0
        && native_ast::strategy(u32::from(key.opno), u32::from(opf))? as i32 == BTEQUAL_STRATEGY_NUMBER
        && (coll == 0 || key.collid == coll || native_ast::deterministic(u32::from(key.collid))? != 0))
}
pub fn unique_index_on(
    relid: u32,
    varno: u32,
    nkey: usize,
    nord: usize,
    keys: &[CSiftAggKey],
    quals: *const PgList,
    max_keys: i32,
) -> Result<bool, SiftError> {
    let rel = native::close_ptr(0, u64::from(relid), ACCESS_SHARE_LOCK as u64)?;
    let ixs = native::relation_ptr(2, rel, 0)?;
    let mut found = false;
    for i_item in unsafe { list_iter_oid(ixs.cast()) } {
        let ioid = u64::from(i_item);
        let idx = native::close_ptr(2, ioid, ACCESS_SHARE_LOCK as u64)?;
        let im = native::relation_raw(15, idx, 0)?;
        let fl = im[0];
        let nkeyatts = im[1] as i32;
        let pred = native::relation_ptr(3, idx, 0)?;
        if !pred.is_null() {
            leaf::change_vars(pred, 1, u64::from(varno))?;
        }
        let usable = (fl & 1) != 0
            && (fl & 2) != 0
            && (fl & 4) != 0
            && (fl & 8) != 0
            && nkeyatts > 0
            && nkeyatts <= max_keys
            && (fl & 32) != 0
            && (pred.is_null()
                || unsafe { planner::implies(PgListRef::from_raw(quals.cast()), PgListRef::from_raw(pred.cast()))? });
        if usable {
            let exprs = native::relation_ptr(4, idx, 0)?;
            if !exprs.is_null() {
                leaf::change_vars(exprs, 1, u64::from(varno))?;
            }
            let nulls_not_dist = (fl & 16) != 0;
            let indrelid = im[7] as u32;
            let (ik, opfs, colls) = unsafe {
                let n = nkeyatts as usize;
                (
                    opt_slice(u64_ptr::<i16>(im[4]), n),
                    opt_slice(u64_ptr::<u32>(im[5]), n),
                    opt_slice(u64_ptr::<u32>(im[6]), n),
                )
            };
            let mut ec_idx = 0i32;
            let mut ok = true;
            for n in 0..(nkeyatts as usize) {
                let attno = ik[n];
                let e = if attno == 0 { list_nth(exprs, ec_idx) } else { ptr::null_mut() };
                let lim = (nkey + nord).min(keys.len());
                let mut k = lim;
                for (i, key) in keys[..lim].iter().enumerate() {
                    if ukey_is(key, varno, attno, e, opfs[n], colls[n])? {
                        k = i;
                        break;
                    }
                }
                if k == lim
                    || ((k >= nkey || keys[k].null_safe)
                        && (attno == 0 || (!nulls_not_dist && !att_not_null_impl(indrelid, c_int::from(attno))?)))
                {
                    ok = false;
                    break;
                }
                if attno == 0 {
                    ec_idx += 1;
                }
            }
            found = ok;
        }
        leaf::close_index(idx, ACCESS_SHARE_LOCK as u64)?;
        if found {
            break;
        }
    }
    crate::plan::host::pg::free_list(ixs)?;
    leaf::close_table(rel, ACCESS_SHARE_LOCK as u64)?;
    Ok(found)
}
pub unsafe extern "C" fn sift_agg_unique_key(
    relid: u32,
    varno: u32,
    nkey: c_int,
    nord: c_int,
    keys: *const CSiftAggKey,
) -> bool {
    ile_pg_entry!(false, {
        let tot = (nkey.max(0) + nord.max(0)) as usize;
        let ks = unsafe { opt_slice(keys, tot) };
        unique_index_on(
            relid,
            varno,
            nkey.max(0) as usize,
            nord.max(0) as usize,
            ks,
            ptr::null(),
            INDEX_MAX_KEYS as i32,
        )
    })
}
pub unsafe extern "C" fn sift_agg_unique_column(relid: u32, attno: i16, opno: u32) -> bool {
    ile_pg_entry!(false, {
        let v = native::var_ptr(1, i64::from(attno) as u64, 0, -1i32 as i64 as u64, 0, 0)?;
        let k = [CSiftAggKey { expr: v.cast(), opno, collid: 0, null_safe: true }];
        unique_index_on(relid, 1, 1, 0, &k, ptr::null(), 1)
    })
}
pub fn unique_key_under(relid: u32, varno: u32, keys: &[CSiftAggKey], quals: *const PgList) -> Result<bool, SiftError> {
    let mut all = keys[..keys.len().min(SIFT_AGG_UNIQUE_KEYS)].to_vec();
    for op in unsafe { list_iter_ptr::<sift_abi::PgNode>((quals).cast()) } {
        let Some((a0, a1, mut opno, ic)) = opexpr_binary(op) else {
            continue;
        };
        let mut e = pg_fields::strip(a0.cast());
        let mut c = pg_fields::strip(a1.cast());
        if !e.is_null() && node_tag(e) == TAG_CONST {
            mem::swap(&mut e, &mut c);
            opno = native_ast::commutator(u32::from(opno))? as u32;
        }
        if all.len() < SIFT_AGG_UNIQUE_KEYS
            && !c.is_null()
            && node_tag(c) == TAG_CONST
            && (pg_fields::const_info(c.cast()) >> 32) == 0
            && opno != 0
            && !e.is_null()
            && node_tag(e) != TAG_CONST
            && native_ast::volatile(e.cast())? == 0
        {
            all.push(CSiftAggKey { expr: e.cast(), opno, collid: ic, null_safe: false });
        }
    }
    unique_index_on(relid, varno, all.len(), 0, &all, quals, INDEX_MAX_KEYS as i32)
}

fn unique_index(index: PgRef<'_, sys::IndexOptInfo>) -> bool {
    index.unique() && index.immediate() && !index.hypothetical() && index.nkeycolumns() > 0
}

pub fn rel_unique_on_impl(rel: Rel<'_>, keys: &[CSiftAggKey]) -> Result<bool, SiftError> {
    let restrictions = rel.baserestrictinfo();
    let mut pinned = Vec::new();
    for item in clauses(restrictions) {
        let Some(op) = item.clause().and_then(PgRef::cast::<sys::OpExpr>) else { continue };
        let args = op.args();
        if args.len() != 2 {
            continue;
        }
        let (Some(a), Some(b)) = (args.get(0), args.get(1)) else { continue };
        let (var, value, opno) = if let Some(var) = plain_var(a) {
            (var, b, op.opno())
        } else if let Some(var) = plain_var(b) {
            (var, a, native_ast::commutator(op.opno())? as u32)
        } else {
            continue;
        };
        if opno != 0
            && var.varno() as u32 == rel.relid()
            && var.varattno() > 0
            && (value.cast::<sys::Const>().is_some_and(|c| !c.constisnull())
                || value.cast::<sys::Param>().is_some_and(|p| p.paramkind() == sys::ParamKind::PARAM_EXTERN))
        {
            pinned.push((var.varattno(), opno, op.inputcollid()));
        }
    }
    let mut actual = None;
    'indexes: for index in rel.indexlist().of::<sys::IndexOptInfo>().filter(|ix| unique_index(*ix)) {
        if !index.indpred().is_empty() {
            let filters = match actual {
                Some(list) => list,
                None => {
                    let items = clauses(restrictions)
                        .filter(|c| !c.pseudoconstant())
                        .filter_map(PgRef::clause)
                        .collect::<Vec<_>>();
                    let list = exprs::list_of(&items)?;
                    actual = Some(list);
                    list
                }
            };
            if !planner::implies(filters, index.indpred())? {
                continue;
            }
        }
        let Some(owner) = index.rel() else { continue };
        let mut expressions = index.indexprs().iter();
        let fields = index.key_columns().iter().zip(index.key_opfamilies().iter()).zip(index.key_collations().iter());
        for ((att, family), coll) in fields {
            let att = att as i16;
            let expr = if att == 0 { expressions.next().flatten() } else { None };
            let mut matched = false;
            for key in keys {
                if ukey_is(
                    key,
                    owner.relid(),
                    att,
                    expr.map_or(ptr::null(), |e| e.as_ptr().cast_const().cast()),
                    family,
                    coll,
                )? && (!key.null_safe
                    || index.nullsnotdistinct()
                    || (att > 0 && rel.notnullattnums().contains(att as u32)))
                {
                    matched = true;
                    break;
                }
            }
            if !matched && expr.is_none() {
                for &(column, op, collation) in &pinned {
                    if column == att
                        && native_ast::strategy(op, family)? as i32 == BTEQUAL_STRATEGY_NUMBER
                        && (collation == 0 || collation == coll || native_ast::deterministic(collation)? != 0)
                    {
                        matched = true;
                        break;
                    }
                }
            }
            if !matched {
                continue 'indexes;
            }
        }
        return Ok(true);
    }
    Ok(false)
}
pub unsafe fn sift_agg_rel_unique_on(
    rel: *const c_void,
    n: c_int,
    keys: *const CSiftAggKey,
) -> Result<bool, sift_host::SiftError> {
    let ks = unsafe { opt_slice(keys, n.max(0) as usize) };
    rel_unique_on_impl(unsafe { planner::live(rel)? }, ks)
}
pub fn query_one_row_at_most_impl(q: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let fl = native_ast::query_flags(q.cast());
    if ((fl >> 9) & 1) != 0
        || ((fl >> 7) & 1) != 0
        || ((fl >> 10) & 1) != 0
        || ((fl >> 2) & 1) != 0
        || ((fl >> 13) & 1) != 0
    {
        return Ok(false);
    }
    let rt = pg_fields::rtable(q.cast()).cast::<c_void>();
    if list_len(rt.cast_const().cast()) == 1 {
        let r0 = list_first(rt.cast_const().cast());
        if (native_ast::rte_flags(r0.cast())? & 0xff) as u32 == RTE_RESULT {
            return Ok(true);
        }
    }
    if ((fl >> 3) & 1) != 0 {
        return Ok(pg_fields::groups(q.cast()).is_null());
    }
    let quals = u64_ptr::<sift_abi::PgNode>(native_ast::quals(q.cast()));
    if !pg_fields::groups(q.cast()).is_null()
        || !pg_fields::distinct(q.cast()).is_null()
        || ((fl >> 1) & 1) == 0
        || list_len(rt.cast_const().cast()) != 1
        || quals.is_null()
    {
        return Ok(false);
    }
    let t = list_first(rt.cast_const().cast());
    let rfl = native_ast::rte_flags(t.cast())?;
    if (rfl & 0xff) as u32 != RTE_RELATION || ((rfl >> 8) & 0xff) as u32 != RELKIND_RELATION {
        return Ok(false);
    }
    let relid = pg_fields::relid(t.cast()) as u32;
    let qlist = if node_tag(quals.cast_const().cast()) == crate::ile::pg::TAG_LIST {
        quals
    } else {
        u64_ptr::<sift_abi::PgNode>(native_ast::implicit(quals.cast())?)
    };
    let mut keys: Vec<CSiftAggKey> = Vec::new();
    for cl in unsafe { list_iter_ptr::<sift_abi::PgNode>((qlist).cast()) } {
        let Some((a0, a1, _, _)) = opexpr_binary(cl) else {
            continue;
        };
        let mut l = pg_fields::strip(a0.cast());
        let mut r = pg_fields::strip(a1.cast());
        if node_tag(r) == TAG_VAR {
            mem::swap(&mut l, &mut r);
        }
        if node_tag(l) != TAG_VAR || node_tag(r) != TAG_CONST || keys.len() >= 64 {
            continue;
        }
        let vv = pg_fields::var_info(l.cast());
        let vatt = ((vv >> 16) & 0xffff) as i16;
        let vlup = ((vv >> 32) & 0xffff) as u32;
        let vt = pg_fields::var_type(l.cast()) as u32;
        let opno = pg_fields::operator(cl.cast()) as u32;
        let eq_opr = native::type_cache_raw(u64::from(vt))?[5] as u32;
        if vlup != 0
            || vatt < 1
            || (pg_fields::const_info(r.cast()) >> 32) != 0
            || eq_opr != opno
            || expr_type(r)? != vt
        {
            continue;
        }
        let ic = pg_fields::op_collation(cl.cast()) as u32;
        keys.push(CSiftAggKey { expr: l.cast(), opno, collid: ic, null_safe: false });
    }
    Ok(!keys.is_empty() && unique_index_on(relid, 1, keys.len(), 0, &keys, ptr::null(), INDEX_MAX_KEYS as i32)?)
}
pub unsafe fn sift_agg_rel_unique_in_bound(
    rel: *const c_void,
    max_rows: *mut u32,
) -> Result<bool, sift_host::SiftError> {
    let rel: Rel<'_> = unsafe { planner::live(rel)? };
    if !rel.indexlist().of::<sys::IndexOptInfo>().any(unique_index) {
        return Ok(false);
    }
    let mut best = None;
    for item in clauses(rel.baserestrictinfo()) {
        let Some(op) = item.clause().and_then(PgRef::cast::<sys::ScalarArrayOpExpr>) else { continue };
        let args = op.args();
        if !op.use_or() || args.len() != 2 {
            continue;
        }
        let (Some(left), Some(array)) = (args.get(0), args.get(1).and_then(PgRef::cast::<sys::Const>)) else {
            continue;
        };
        let key =
            CSiftAggKey { expr: left.as_ptr().cast(), opno: op.opno(), collid: op.inputcollid(), null_safe: false };
        if !rel_unique_on_impl(rel, &[key])? {
            continue;
        }
        if max_rows.is_null() {
            return Ok(true);
        }
        let count = match array.value() {
            Some(value) => unsafe { super::inset::array_count(value as u64)? as u32 },
            None => 0,
        };
        best = Some(count.min(best.unwrap_or(u32::MAX)));
    }
    let Some(count) = best else { return Ok(false) };
    unsafe { *max_rows = count };
    Ok(true)
}
