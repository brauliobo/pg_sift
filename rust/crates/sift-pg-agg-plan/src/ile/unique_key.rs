use super::keys_src::*;
use super::native;
use crate::abi::consts::{ACCESS_SHARE_LOCK, INDEX_MAX_KEYS};
use crate::abi::consts::{
    PARAM_EXTERN, RELKIND_MATVIEW, RELKIND_RELATION, RTE_RELATION, RTE_RESULT,
};
use crate::guard::opt_slice;
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::ile::pg::{
    TAG_CONST, TAG_PARAM, TAG_SCALAR_ARRAY_OP, TAG_VAR, expr_type, index_opt_keys, list_len,
    list_nth, node_tag, nodes_equal, opexpr_binary, pg_free, u64_ptr,
};
use crate::ile_pg_entry;
use crate::plan::consts::SIFT_AGG_UNIQUE_KEYS;
use crate::plan::host::client;
use core::ffi::{c_int, c_void};
use core::mem;
use core::ptr;
use sift_abi::PgList;
use sift_abi::pg::BTEQUAL_STRATEGY_NUMBER;
use sift_host::SiftError;
use sift_pg_core::sys::crt::host_cb as native_ast;
/* ---- 2. unique_key ---- */
pub fn att_not_null_impl(relid: u32, att: c_int) -> Result<bool, SiftError> {
    native::notnull_bool(u64::from(relid), att as i64 as u64)
}
pub unsafe fn sift_agg_att_not_null(relid: u32, att: c_int) -> bool {
    ile_pg_entry!(false, { att_not_null_impl(relid, att) })
}
pub unsafe fn sift_agg_var_nonnull(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRel,
    v: *const sift_abi::handles::Var,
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
            && matches!(
                ((rfl >> 8) & 0xff) as u32,
                RELKIND_RELATION | RELKIND_MATVIEW
            )
            && att_not_null_impl(relid, c_int::from(vatt))?
            && native::relation_bool(11, u64::from(relid), i64::from(vatt) as u64)?
        {
            return Ok(true);
        }
        if !rel.is_null() {
            let br = u64_ptr::<c_void>(native::rel_info_raw(rel as *mut _)?[6]);
            for i in 0..list_len(br.cast_const().cast())? {
                let cl = native::restriction_raw(list_nth(br.cast_const().cast(), i)?)?[0];
                let nnv = native::scan_cost_ptr(9, cl, ptr::null_mut(), 0, 0, 0, 0)?;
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
        if node_tag(e)? != TAG_VAR {
            false
        } else {
            let vv = pg_fields::var_info(e.cast());
            (vv & 0xffff) as u32 == varno && ((vv >> 16) & 0xffff) as i16 == attno
        }
    } else {
        let pe = pg_fields::strip(expr.cast());
        node_tag(e)? != TAG_VAR && nodes_equal(e, pe)?
    };
    if !matched {
        return Ok(false);
    }
    Ok(key.opno != 0
        && native_ast::strategy(u32::from(key.opno), u32::from(opf))? as i32
            == BTEQUAL_STRATEGY_NUMBER
        && (coll == 0
            || key.collid == coll
            || native_ast::deterministic(u32::from(key.collid))? != 0))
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
    for i in 0..list_len(ixs)? {
        let ioid = client::list_oid(ixs.cast(), i as i64);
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
                || native::scan_cost_bool(8, pred, quals.cast_mut().cast(), 0, 0, 0, 0)?);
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
                let e = if attno == 0 {
                    list_nth(exprs, ec_idx)?
                } else {
                    ptr::null_mut()
                };
                let mut k = 0usize;
                let lim = (nkey + nord).min(keys.len());
                while k < lim && !ukey_is(&keys[k], varno, attno, e, opfs[n], colls[n])? {
                    k += 1;
                }
                if k == lim
                    || ((k >= nkey || keys[k].null_safe)
                        && (attno == 0
                            || (!nulls_not_dist
                                && !att_not_null_impl(indrelid, c_int::from(attno))?)))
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
        let k = [CSiftAggKey {
            expr: v.cast(),
            opno,
            collid: 0,
            null_safe: true,
        }];
        unique_index_on(relid, 1, 1, 0, &k, ptr::null(), 1)
    })
}
pub unsafe extern "C" fn sift_agg_unique_key_under(
    relid: u32,
    varno: u32,
    nkey: c_int,
    keys: *const CSiftAggKey,
    quals: *const PgList,
) -> bool {
    ile_pg_entry!(false, {
        let nk = (nkey.max(0) as usize).min(SIFT_AGG_UNIQUE_KEYS);
        let mut all = unsafe { opt_slice(keys, nk) }.to_vec();
        for i in 0..list_len(quals.cast())? {
            let op = list_nth(quals.cast(), i)?;
            let Some((a0, a1, mut opno, ic)) = opexpr_binary(op)? else {
                continue;
            };
            let mut e = pg_fields::strip(a0.cast());
            let mut c = pg_fields::strip(a1.cast());
            if !e.is_null() && node_tag(e)? == TAG_CONST {
                mem::swap(&mut e, &mut c);
                opno = native_ast::commutator(u32::from(opno))? as u32;
            }
            if all.len() < SIFT_AGG_UNIQUE_KEYS
                && !c.is_null()
                && node_tag(c)? == TAG_CONST
                && (pg_fields::const_info(c.cast()) >> 32) == 0
                && opno != 0
                && !e.is_null()
                && node_tag(e)? != TAG_CONST
                && native_ast::volatile(e.cast())? == 0
            {
                all.push(CSiftAggKey {
                    expr: e.cast(),
                    opno,
                    collid: ic,
                    null_safe: false,
                });
            }
        }
        unique_index_on(
            relid,
            varno,
            all.len(),
            0,
            &all,
            quals,
            INDEX_MAX_KEYS as i32,
        )
    })
}
pub fn rel_unique_on_impl(
    rel: *const sift_abi::PgNode,
    keys: &[CSiftAggKey],
) -> Result<bool, SiftError> {
    let rw = native::rel_info_raw(rel as *mut _)?;
    let relid = rw[0] as u32;
    let br = u64_ptr::<c_void>(rw[6]);
    let clauses = native::clauses_ptr(br as *mut _)?;
    let mut pinned: Vec<(i16, u32, u32)> = Vec::new();
    for i in 0..list_len(br.cast_const().cast())? {
        let cl = u64_ptr::<sift_abi::PgNode>(
            native::restriction_raw(list_nth(br.cast_const().cast(), i)?)?[0],
        );
        let Some((a0, a1, mut opno, ic)) = opexpr_binary(cl.cast_const().cast())? else {
            continue;
        };
        let mut v = native::plain_var_ptr(a0 as *mut _)?;
        let mut val = a1;
        if v.is_null() {
            v = native::plain_var_ptr(a1 as *mut _)?;
            val = a0;
            opno = native_ast::commutator(u32::from(opno))? as u32;
        }
        if !v.is_null() && opno != 0 {
            let vv = pg_fields::var_info(v.cast());
            let vno = (vv & 0xffff) as u32;
            let vatt = ((vv >> 16) & 0xffff) as i16;
            let val_ok = match node_tag(val)? {
                TAG_CONST => (pg_fields::const_info(val.cast()) >> 32) == 0,
                TAG_PARAM => (native_ast::param(val.cast()) & 0xff) as u32 == PARAM_EXTERN,
                _ => false,
            };
            if vno == relid && vatt > 0 && val_ok {
                pinned.push((vatt, opno, ic));
            }
        }
    }
    let ixs = u64_ptr::<c_void>(native::rel_paths_raw(rel as *mut _)?[0]);
    let nn_atts = native::join_path_raw(0, rel.cast_mut(), 0, 0, 0, 0, 0, 0, 0)?[1];
    for i in 0..list_len(ixs.cast_const().cast())? {
        let ix = list_nth(ixs.cast_const().cast(), i)?;
        let iw = native::join_path_raw(1, ix, 0, 0, 0, 0, 0, 0, 0)?;
        let fl = iw[0];
        let nk = iw[1] as usize;
        let pred = u64_ptr::<c_void>(iw[2]);
        let exprs = u64_ptr::<c_void>(iw[3]);
        if (fl & 1) == 0 || (fl & 2) == 0 || (fl & 4) != 0 || nk == 0 {
            continue;
        }
        if !pred.is_null() && !native::scan_cost_bool(8, pred, clauses, 0, 0, 0, 0)? {
            continue;
        }
        let nnd = (fl & 8) != 0;
        let ix_rel_id = native::rel_info_raw((iw[6]) as *mut _)?[0] as u32;
        let (opfs, colls, iks) = unsafe {
            (
                opt_slice(u64_ptr::<u32>(iw[4]), nk),
                opt_slice(u64_ptr::<u32>(iw[5]), nk),
                index_opt_keys(iw[7], nk),
            )
        };
        let (mut ec_idx, mut all_ok) = (0i32, true);
        for k in 0..nk {
            let att = iks[k] as i16;
            let e = if att == 0 {
                list_nth(exprs.cast_const().cast(), ec_idx)?
            } else {
                ptr::null_mut()
            };
            let mut ok = false;
            for key in keys {
                if ukey_is(key, ix_rel_id, att, e, opfs[k], colls[k])?
                    && (!key.null_safe
                        || nnd
                        || (att > 0 && native::bitmap_bool(nn_atts, 1, i64::from(att) as u64)?))
                {
                    ok = true;
                    break;
                }
            }
            if !ok && e.is_null() {
                for &(patt, pop, pcoll) in &pinned {
                    if patt == att
                        && native_ast::strategy(u32::from(pop), (u64::from(opfs[k])) as u32)? as i32
                            == BTEQUAL_STRATEGY_NUMBER
                        && (pcoll == 0
                            || pcoll == colls[k]
                            || native_ast::deterministic(u32::from(pcoll))? != 0)
                    {
                        ok = true;
                        break;
                    }
                }
            }
            if !ok {
                all_ok = false;
                break;
            }
            if !e.is_null() {
                ec_idx += 1;
            }
        }
        if all_ok {
            return Ok(true);
        }
    }
    Ok(false)
}
pub unsafe fn sift_agg_rel_unique_on(
    rel: *const c_void,
    n: c_int,
    keys: *const CSiftAggKey,
) -> Result<bool, sift_host::SiftError> {
    {
        let ks = unsafe { opt_slice(keys, n.max(0) as usize) };
        rel_unique_on_impl(rel.cast(), ks)
    }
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
    if list_len(rt.cast_const().cast())? == 1 {
        let r0 = list_nth(rt.cast_const().cast(), 0)?;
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
        || list_len(rt.cast_const().cast())? != 1
        || quals.is_null()
    {
        return Ok(false);
    }
    let t = list_nth(rt.cast_const().cast(), 0)?;
    let rfl = native_ast::rte_flags(t.cast())?;
    if (rfl & 0xff) as u32 != RTE_RELATION || ((rfl >> 8) & 0xff) as u32 != RELKIND_RELATION {
        return Ok(false);
    }
    let relid = pg_fields::relid(t.cast()) as u32;
    let qlist = if node_tag(quals.cast_const().cast())? == crate::ile::pg::TAG_LIST {
        quals
    } else {
        u64_ptr::<sift_abi::PgNode>(native_ast::implicit(quals.cast())?)
    };
    let mut keys: Vec<CSiftAggKey> = Vec::new();
    for i in 0..list_len(qlist.cast_const().cast())? {
        let cl = list_nth(qlist.cast_const().cast(), i)?;
        let Some((a0, a1, _, _)) = opexpr_binary(cl)? else {
            continue;
        };
        let mut l = pg_fields::strip(a0.cast());
        let mut r = pg_fields::strip(a1.cast());
        if node_tag(r)? == TAG_VAR {
            mem::swap(&mut l, &mut r);
        }
        if node_tag(l)? != TAG_VAR || node_tag(r)? != TAG_CONST || keys.len() >= 64 {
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
        keys.push(CSiftAggKey {
            expr: l.cast(),
            opno,
            collid: ic,
            null_safe: false,
        });
    }
    Ok(!keys.is_empty()
        && unique_index_on(
            relid,
            1,
            keys.len(),
            0,
            &keys,
            ptr::null(),
            INDEX_MAX_KEYS as i32,
        )?)
}
pub unsafe fn sift_agg_rel_unique_in_bound(
    rel: *const c_void,
    max_rows: *mut u32,
) -> Result<bool, sift_host::SiftError> {
    {
        let br = u64_ptr::<c_void>(native::rel_info_raw(rel as *mut _)?[6]);
        let ixs = u64_ptr::<c_void>(native::rel_paths_raw(rel as *mut _)?[0]);
        if br.is_null() || ixs.is_null() {
            return Ok(false);
        }
        let (mut ustate, mut found) = (0i32, false);
        let mut best = u32::MAX;
        for i in 0..list_len(br.cast_const().cast())? {
            let cl = u64_ptr::<c_void>(
                native::restriction_raw(list_nth(br.cast_const().cast(), i)?)?[0],
            );
            if node_tag(cl.cast_const().cast())? != TAG_SCALAR_ARRAY_OP {
                continue;
            }
            let s0 = native_ast::scalar_op(cl.cast());
            let args = u64_ptr::<sift_abi::PgNode>(native_ast::scalar_args(cl.cast()));
            if (s0 >> 32) == 0
                || list_len(args.cast_const().cast())? != 2
                || node_tag(list_nth(args.cast_const().cast(), 1)?)? != TAG_CONST
            {
                continue;
            }
            if ustate == 0 {
                ustate = -1;
                for j in 0..list_len(ixs.cast_const().cast())? {
                    let iw = native::join_path_raw(
                        1,
                        list_nth(ixs.cast_const().cast(), j)?,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                    )?;
                    if (iw[0] & 1) != 0 && (iw[0] & 2) != 0 && (iw[0] & 4) == 0 && iw[1] > 0 {
                        ustate = 1;
                        break;
                    }
                }
                if ustate < 0 {
                    return Ok(false);
                }
            }
            let key = [CSiftAggKey {
                expr: list_nth(args.cast_const().cast(), 0)?.cast(),
                opno: s0 as u32,
                collid: native_ast::scalar_collation(cl.cast()) as u32,
                null_safe: false,
            }];
            if !rel_unique_on_impl(rel.cast(), &key)? {
                continue;
            }
            if max_rows.is_null() {
                return Ok(true);
            }
            let c = list_nth(args.cast_const().cast(), 1)?;
            let n = if (pg_fields::const_info(c.cast()) >> 32) == 0 {
                let raw = leaf::constant_value(c)?;
                let aw = native::array_raw(raw)?;
                let cnt = leaf::array_length(aw[0])? as u32;
                if aw[1] != 0 {
                    pg_free(u64_ptr(aw[0]))?;
                }
                cnt
            } else {
                0
            };
            best = best.min(n);
            found = true;
        }
        if found {
            unsafe { *max_rows = best };
        }
        Ok(found)
    }
}
